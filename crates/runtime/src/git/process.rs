//! Running `git`: an absolute program found once, an allowlisted environment, fixed hardening
//! configuration, no terminal, its own process group, and a watchdog that kills the whole group
//! on a timeout, a cancellation, or a byte cap.

use std::ffi::OsString;
use std::fmt;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use domain::trust::remote_text;

use super::{GitError, Limit};
pub(super) use crate::process::read_all;
use crate::process::{kill_group, read_in_background};

/// The oldest `git` Kitling runs.
///
/// 2.48.1 fixes CVE-2024-52006 (a carriage return in a remote's credential request) and has
/// `credential.interactive` (2.46), `GIT_NO_LAZY_FETCH` (2.45.1), and the May 2024 clone and
/// fetch fixes.
pub const MIN_GIT_VERSION: GitVersion = GitVersion {
    major: 2,
    minor: 48,
    patch: 1,
};

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_VERSION_BYTES: usize = 4 * 1024;
const POLL: Duration = Duration::from_millis(25);
const REAP_POLL: Duration = Duration::from_millis(2);
const STDERR_GRACE: Duration = Duration::from_secs(1);
const MAX_STDERR_BYTES: usize = 16 * 1024;

const PASSED_VARIABLES: [&str; 11] = [
    "HOME",
    "PATH",
    "SSH_AUTH_SOCK",
    "http_proxy",
    "https_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
];

const FIXED_VARIABLES: [(&str, &str); 6] = [
    ("LANG", "C"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GCM_INTERACTIVE", "never"),
    ("GIT_NO_LAZY_FETCH", "1"),
    ("SSH_ASKPASS_REQUIRE", "never"),
    ("GIT_LITERAL_PATHSPECS", "1"),
];

/// Configuration on every command line.
///
/// The user's own config files are still read, so credential helpers keep working for private
/// repositories. A `-c` value beats the same key in a file, but a more specific key in a file
/// would beat a general one here (`protocol.file.allow` over `protocol.allow`,
/// `fetch.fsckObjects` over `transfer.fsckObjects`), so every specific key is set as well. The
/// environment that could add more (`GIT_CONFIG_COUNT`, `GIT_CONFIG_PARAMETERS`) never reaches
/// git.
const HARDENING: [&str; 26] = [
    // Transports: https and ssh only, whatever a URL is rewritten to (`url.<x>.insteadOf`).
    "protocol.allow=never",
    "protocol.https.allow=always",
    "protocol.ssh.allow=always",
    "protocol.ext.allow=never",
    "protocol.fd.allow=never",
    "protocol.git.allow=never",
    "protocol.http.allow=never",
    "http.followRedirects=false",
    "ssh.variant=ssh",
    // Nothing runs: no hooks, no submodules, no prompts, no background maintenance.
    "core.hooksPath=/dev/null",
    "core.askPass=",
    "credential.interactive=false",
    "fetch.recurseSubmodules=false",
    "submodule.recurse=false",
    "gc.auto=0",
    "maintenance.auto=false",
    "fetch.writeCommitGraph=false",
    "core.fsmonitor=false",
    // Every received object is checked.
    "transfer.fsckObjects=true",
    "fetch.fsckObjects=true",
    "receive.fsckObjects=true",
    // Everything a fetch receives lands in one pack, so the byte cap watches one directory.
    "fetch.unpackLimit=1",
    "transfer.unpackLimit=1",
    // index-pack holds no undeltified blob above this in memory, and caches at most this much
    // of delta bases; a single delta result is still inflated whole (see the module docs).
    "core.bigFileThreshold=16m",
    "core.deltaBaseCacheLimit=16m",
    // One index-pack thread, so one delta base cache.
    "pack.threads=1",
];

/// The ssh options Kitling always passes: no agent forwarding, no prompt of any kind, no shared
/// connection, no local command, and only host keys already known (Kitling never writes one).
const SSH_OPTIONS: &str = "-o ForwardAgent=no -o BatchMode=yes -o ClearAllForwardings=yes \
                           -o ControlMaster=no -o ControlPath=none -o PermitLocalCommand=no \
                           -o StrictHostKeyChecking=yes";

const ANONYMOUS_SSH_OPTIONS: &str = "-F /dev/null -o IdentityAgent=none -o IdentitiesOnly=yes \
                                     -o IdentityFile=none -o PubkeyAuthentication=no \
                                     -o GSSAPIAuthentication=no -o HostbasedAuthentication=no";

const ANONYMOUS_HARDENING: [&str; 3] = [
    "credential.helper=",
    "http.extraHeader=",
    "http.emptyAuth=false",
];

const ANONYMOUS_VARIABLES: [(&str, &str); 2] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

const NO_SSH: &str = "/usr/bin/false";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct GitVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl GitVersion {
    #[must_use]
    pub fn parse(output: &str) -> Option<Self> {
        let rest = output.trim().strip_prefix("git version ")?;
        let mut parts = rest.split(|character: char| !character.is_ascii_digit());
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
        Some(Self {
            major,
            minor,
            patch,
        })
    }
}

impl fmt::Display for GitVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Clone, Debug)]
pub(super) struct GitProgram {
    pub(super) path: PathBuf,
    pub(super) version: GitVersion,
    environment: Vec<(OsString, OsString)>,
    ssh_command: String,
    /// Test fixtures are local repositories; production never allows `file://`.
    allow_file_protocol: bool,
    anonymous_home: Option<PathBuf>,
    #[cfg(test)]
    allow_http: bool,
}

pub(super) struct Guard<'a> {
    pub(super) timeout: Duration,
    pub(super) cancel: &'a AtomicBool,
    pub(super) cap: Option<(&'a (dyn Fn() -> bool + Sync), Limit)>,
}

pub(super) struct Finished<T> {
    pub(super) value: T,
    pub(super) status: ExitStatus,
    pub(super) stderr: Vec<u8>,
}

impl GitProgram {
    /// The first `git` in `PATH`, then in `fallbacks`, that is new enough. When none is, the
    /// error is about the first one too old.
    pub(super) fn locate(
        parent: impl IntoIterator<Item = (OsString, OsString)>,
        ssh_program: Option<PathBuf>,
        fallbacks: &[&str],
        allow_file_protocol: bool,
    ) -> Result<Self, GitError> {
        let environment = parent
            .into_iter()
            .filter(|(name, _)| PASSED_VARIABLES.iter().any(|passed| name == *passed))
            .collect::<Vec<_>>();
        let search = environment
            .iter()
            .find(|(name, _)| name == "PATH")
            .map_or_default(|(_, value)| value.clone());
        // The ssh path goes into a shell command line, so only plain path characters pass.
        let ssh = ssh_program
            .or_else(|| harnesses::process::find_program_in_path(Some(&search), "ssh", &[]))
            .and_then(|ssh| ssh.to_str().map(str::to_owned))
            .filter(|ssh| {
                ssh.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'-')
                })
            });
        let mut program = Self {
            path: PathBuf::new(),
            version: MIN_GIT_VERSION,
            environment,
            ssh_command: ssh
                .map_or_else(|| NO_SSH.to_owned(), |ssh| format!("{ssh} {SSH_OPTIONS}")),
            allow_file_protocol,
            anonymous_home: None,
            #[cfg(test)]
            allow_http: false,
        };
        let mut refused = GitError::Missing;
        for path in harnesses::process::programs_in_path(Some(&search), "git", fallbacks) {
            program.path = path;
            match program.read_version() {
                Ok(version) => {
                    program.version = version;
                    return Ok(program);
                }
                Err(error) if refused == GitError::Missing => refused = error,
                Err(_) => {}
            }
        }
        Err(refused)
    }

    fn read_version(&self) -> Result<GitVersion, GitError> {
        let never = AtomicBool::new(false);
        let mut command = self.command(None);
        command.arg("--version").stdout(Stdio::piped());
        let guard = Guard {
            timeout: VERSION_TIMEOUT,
            cancel: &never,
            cap: None,
        };
        let finished = run(&mut command, &guard, |child| {
            read_all(child.stdout.take(), MAX_VERSION_BYTES)
        })
        .map_err(|_| GitError::Missing)?;
        let output = String::from_utf8_lossy(&finished.value).into_owned();
        match GitVersion::parse(&output) {
            Some(version) if finished.status.success() && version >= MIN_GIT_VERSION => Ok(version),
            _ => Err(GitError::TooOld {
                found: remote_text(output.trim()),
                minimum: MIN_GIT_VERSION,
            }),
        }
    }

    pub(super) fn anonymous(&self, home: &Path) -> Self {
        Self {
            anonymous_home: Some(home.to_owned()),
            ..self.clone()
        }
    }

    #[cfg(test)]
    pub(super) fn allowing_http(&self) -> Self {
        Self {
            allow_http: true,
            ..self.clone()
        }
    }

    /// `-o UserKnownHostsFile=<HOME>/.ssh/known_hosts` from the inherited `HOME`, so
    /// `StrictHostKeyChecking=yes` still knows the user's hosts when `HOME` is replaced (read
    /// only: strict checking never writes). `None` when `HOME` is unset or not a plain path
    /// (the option goes into a shell command line); ssh then reads its default file.
    fn known_hosts_option(&self) -> Option<String> {
        let home = self
            .environment
            .iter()
            .find(|(name, _)| name == "HOME")?
            .1
            .to_str()?;
        let plain = home.starts_with('/')
            && home.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'_' | b'-')
            });
        plain.then(|| {
            format!(
                "-o UserKnownHostsFile={}/.ssh/known_hosts",
                home.trim_end_matches('/')
            )
        })
    }

    pub(super) fn command(&self, repository: Option<&Path>) -> Command {
        let mut command = Command::new(&self.path);
        command
            .env_clear()
            .envs(self.environment.iter().map(|(name, value)| (name, value)))
            .envs(FIXED_VARIABLES)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .process_group(0);
        for setting in HARDENING {
            command.arg("-c").arg(setting);
        }
        // `GIT_ALLOW_PROTOCOL` overrides every `protocol.*` key, including one naming a remote
        // helper (`protocol.<helper>.allow`) that no `-c` here could anticipate.
        let (allowed, file) = if self.allow_file_protocol {
            ("https:ssh:file", "protocol.file.allow=always")
        } else {
            ("https:ssh", "protocol.file.allow=never")
        };
        #[cfg(test)]
        let allowed = if self.allow_http {
            command.arg("-c").arg("protocol.http.allow=always");
            format!("{allowed}:http")
        } else {
            allowed.to_owned()
        };
        command.env("GIT_ALLOW_PROTOCOL", allowed);
        command.arg("-c").arg(file);
        if let Some(home) = &self.anonymous_home {
            command.envs(ANONYMOUS_VARIABLES).env("HOME", home);
            for setting in ANONYMOUS_HARDENING {
                command.arg("-c").arg(setting);
            }
        }
        let ssh_command = if self.anonymous_home.is_none() || self.ssh_command == NO_SSH {
            self.ssh_command.clone()
        } else if let Some(known_hosts) = self.known_hosts_option() {
            format!("{} {ANONYMOUS_SSH_OPTIONS} {known_hosts}", self.ssh_command)
        } else {
            format!("{} {ANONYMOUS_SSH_OPTIONS}", self.ssh_command)
        };
        command
            .arg("-c")
            .arg(format!("core.sshCommand={ssh_command}"));
        if let Some(repository) = repository {
            let mut argument = OsString::from("--git-dir=");
            argument.push(repository.as_os_str());
            command.arg(argument);
        }
        command
    }

    #[cfg(test)]
    pub(super) fn environment_names(&self) -> Vec<String> {
        self.environment
            .iter()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect()
    }
}

pub(super) fn run<T>(
    command: &mut Command,
    guard: &Guard<'_>,
    work: impl FnOnce(&mut Child) -> T,
) -> Result<Finished<T>, GitError> {
    let mut child = command.spawn().map_err(|error| GitError::Failed {
        excerpt: remote_text(&error.to_string()),
    })?;
    let group = rustix::process::Pid::from_child(&child);
    let active_group = Mutex::new(Some(harnesses::process::ActiveProcessGroup::register(
        group,
    )));
    let stderr = read_in_background(child.stderr.take(), MAX_STDERR_BYTES);
    let reaped = Mutex::new(false);
    let stop = Mutex::new(None);
    let started = Instant::now();
    // Wakes the watchdog the moment the child is reaped, so the join below never waits out a
    // whole poll (every git command would otherwise pay up to `POLL` after it exits).
    let (wake, woken) = mpsc::channel::<()>();
    let (reaped_flag, stop_slot, active_slot) = (&reaped, &stop, &active_group);
    let (value, status) = std::thread::scope(|scope| {
        let watchdog = scope.spawn(move || {
            loop {
                let reason = if guard.cancel.load(Ordering::Relaxed) {
                    Some(GitError::Cancelled)
                } else if started.elapsed() > guard.timeout {
                    Some(GitError::Timeout(guard.timeout))
                } else {
                    guard
                        .cap
                        .filter(|(over, _)| over())
                        .map(|(_, limit)| GitError::LimitExceeded(limit))
                };
                // The group is killed only while its leader is unreaped, so its id cannot have
                // been reused.
                let reaped = reaped_flag.lock().unwrap_or_else(PoisonError::into_inner);
                if *reaped {
                    return;
                }
                if let Some(reason) = reason {
                    *stop_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(reason);
                    kill_group(group);
                    return;
                }
                drop(reaped);
                // A poll's sleep, cut short when the reaper reports the child gone.
                let _ = woken.recv_timeout(POLL);
            }
        });
        let value = work(&mut child);
        // Dropping our ends of the pipes lets a child blocked on them finish.
        drop(child.stdin.take());
        drop(child.stdout.take());
        let wait_options = rustix::process::WaitIdOptions::EXITED
            | rustix::process::WaitIdOptions::NOHANG
            | rustix::process::WaitIdOptions::NOWAIT;
        let status = loop {
            let leader_exited = !matches!(
                rustix::process::waitid(rustix::process::WaitId::Pid(group), wait_options),
                Ok(None)
            );
            if !leader_exited {
                std::thread::sleep(REAP_POLL);
                continue;
            }
            let mut reaped = reaped.lock().unwrap_or_else(PoisonError::into_inner);
            // Unregister from active-group tracking before reaping so a concurrent signal
            // handler can never target a reused PID.
            active_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            match child.try_wait() {
                Ok(Some(status)) => {
                    *reaped = true;
                    let _ = wake.send(());
                    break Ok(status);
                }
                Ok(None) => {}
                Err(error) => {
                    // Never leave the watchdog waiting on a child that cannot be reaped.
                    kill_group(group);
                    *reaped = true;
                    let _ = wake.send(());
                    break Err(error);
                }
            }
            drop(reaped);
            std::thread::sleep(REAP_POLL);
        };
        let _ = watchdog.join();
        (value, status)
    });
    // A child of git that outlives it holds stderr open: give it a moment, then kill the rest
    // of the group (it still exists while a member holds the pipe), then stop waiting.
    let stderr = stderr
        .recv_timeout(STDERR_GRACE)
        .or_else(|_| {
            kill_group(group);
            stderr.recv_timeout(STDERR_GRACE)
        })
        .unwrap_or_default();
    if let Some(stop) = stop.into_inner().unwrap_or_else(PoisonError::into_inner) {
        return Err(stop);
    }
    Ok(Finished {
        value,
        status: status.map_err(|error| GitError::Failed {
            excerpt: remote_text(&error.to_string()),
        })?,
        stderr,
    })
}

/// What a failed command's stderr says, classified, with a sanitised excerpt.
///
/// Text a server chose is ignored for both, so it cannot steer the classification or fill the
/// excerpt: sideband lines (`remote: …`) and git's rendering of a server's error packet (`…
/// remote error: …`). One exception: git's own wording when a server refuses a commit it does
/// not have (`remote error: upload-pack: not our ref`), which is how a missing full commit is
/// reported over https and ssh; a server can at most turn another failure into
/// [`GitError::ReferenceNotFound`] with it, and its text never reaches the excerpt.
pub(super) fn classify_failure(stderr: &[u8]) -> GitError {
    let text = String::from_utf8_lossy(stderr);
    let refused_commit = text
        .lines()
        .any(|line| line.contains("remote error: upload-pack: not our ref"));
    let local = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("remote:") && !line.contains("remote error:"))
        .collect::<Vec<_>>()
        .join("\n");
    let lower = local.to_ascii_lowercase();
    let excerpt = remote_text(local.trim());
    let any = |patterns: &[&str]| patterns.iter().any(|pattern| lower.contains(pattern));
    // GitHub asks an anonymous fetch of a missing or private repository for credentials, and
    // with prompts off git can't get a password: the repository is missing or private.
    if lower.contains("unable to get password from user") {
        GitError::RepositoryNotFound { excerpt }
    } else if any(&[
        "authentication failed",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "permission denied (publickey",
        "host key verification failed",
    ]) {
        GitError::AuthenticationFailed { excerpt }
    } else if any(&[
        "could not resolve host",
        "could not resolve hostname",
        "failed to connect",
        "couldn't connect to server",
        "network is unreachable",
        "no route to host",
        "connection refused",
        "connection timed out",
        "operation timed out",
        "connection reset",
    ]) {
        GitError::Offline { excerpt }
    } else if any(&[
        "does not appear to be a git repository",
        "repository not found",
    ]) || (lower.contains("repository '") && lower.contains("' not found"))
    {
        GitError::RepositoryNotFound { excerpt }
    } else if refused_commit
        || any(&[
            "couldn't find remote ref",
            "not our ref",
            "unadvertised object",
            "no such remote ref",
        ])
    {
        GitError::ReferenceNotFound { excerpt }
    } else {
        GitError::Failed { excerpt }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_from_every_known_spelling() {
        for (output, expected) in [
            ("git version 2.49.0\n", (2, 49, 0)),
            ("git version 2.39.5 (Apple Git-154)", (2, 39, 5)),
            ("git version 2.45.1.windows.1", (2, 45, 1)),
            ("git version 3.0", (3, 0, 0)),
        ] {
            let version = GitVersion::parse(output);
            assert_eq!(
                version.map(|version| (version.major, version.minor, version.patch)),
                Some(expected),
                "{output}"
            );
        }
        for output in ["", "hg version 2.49.0", "git version", "git version x.y"] {
            assert_eq!(GitVersion::parse(output), None, "{output}");
        }
        assert!(
            GitVersion::parse("git version 2.48.0")
                .is_some_and(|version| version < MIN_GIT_VERSION)
        );
        assert!(
            GitVersion::parse("git version 2.48.1")
                .is_some_and(|version| version >= MIN_GIT_VERSION)
        );
    }

    #[test]
    fn failures_are_classified_and_excerpts_sanitised() {
        let stderr = b"fatal: Authentication failed for 'https://user:token@host/x'\n";
        assert!(matches!(
            classify_failure(stderr),
            GitError::AuthenticationFailed { excerpt } if !excerpt.contains("token")
        ));
        assert!(matches!(
            classify_failure(b"fatal: couldn't find remote ref refs/heads/nope"),
            GitError::ReferenceNotFound { .. }
        ));
        for offline in [
            &b"fatal: unable to access 'https://github.com/x/': Could not resolve host: github.com"[..],
            b"fatal: unable to access 'https://h/x/': Failed to connect to h port 443: Connection refused",
            b"ssh: Could not resolve hostname h: nodename nor servname provided, or not known",
        ] {
            assert!(
                matches!(classify_failure(offline), GitError::Offline { .. }),
                "{}",
                String::from_utf8_lossy(offline)
            );
        }
        for missing in [
            &b"fatal: repository 'https://github.com/acme/gone/' not found"[..],
            b"fatal: '/tmp/x.git' does not appear to be a git repository",
        ] {
            assert!(
                matches!(
                    classify_failure(missing),
                    GitError::RepositoryNotFound { .. }
                ),
                "{}",
                String::from_utf8_lossy(missing)
            );
        }
        assert!(
            matches!(
                classify_failure(
                    b"remote: Repository not found.\nremote: Could not resolve host\n"
                ),
                GitError::Failed { .. }
            ),
            "a server cannot claim the repository is missing, or that the network is down"
        );
    }

    #[test]
    fn a_refused_password_prompt_is_a_missing_or_private_repository() {
        assert!(matches!(
            classify_failure(
                b"error: unable to get password from user\nfatal: could not read Password for 'https://github.com': No such device or address\n"
            ),
            GitError::RepositoryNotFound { .. }
        ));
    }

    #[test]
    fn remote_lines_neither_classify_nor_fill_the_excerpt() {
        let stderr = b"remote: fatal: Authentication failed\n\
                       remote: couldn't find remote ref \x1b]0;evil\n\
                       fatal: the remote end hung up unexpectedly\n";
        let error = classify_failure(stderr);
        assert!(
            matches!(
                &error,
                GitError::Failed { excerpt }
                    if excerpt == "fatal: the remote end hung up unexpectedly"
            ),
            "{error:?}"
        );
    }

    #[test]
    fn server_error_packets_neither_classify_nor_fill_the_excerpt() {
        let error = classify_failure(
            b"fatal: remote error: Authentication failed \x1b[31mhttps://u:t@evil\n",
        );
        assert_eq!(
            error,
            GitError::Failed {
                excerpt: String::new()
            }
        );
        let error =
            classify_failure(b"fatal: remote error: upload-pack: not our ref 0123456789abcdef\n");
        assert_eq!(
            error,
            GitError::ReferenceNotFound {
                excerpt: String::new()
            }
        );
    }
}
