//! Shared child-process supervision primitives: isolated process groups, capped pipe reading,
//! kill-on-drop group guards, deadline execution, and safe absolute-path executable lookup.

use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{LazyLock, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use rustix::process::Pid;

/// How many bytes one read takes from a pipe.
const READ_CHUNK: usize = 8 * 1024;
/// How often [`run_with_deadline`] checks whether the child has exited.
const REAP_POLL: Duration = Duration::from_millis(5);
/// How long [`run_with_deadline`] waits for a pipe after the child exits before killing the
/// rest of its group (a grandchild may still hold the pipe open).
const PIPE_GRACE: Duration = Duration::from_secs(1);

/// Live process groups spawned through [`ChildGroup`] or registered via [`ActiveProcessGroup`],
/// so CLI signal handlers can terminate orphaned `process_group(0)` children before exit.
static ACTIVE_GROUPS: LazyLock<Mutex<Vec<Pid>>> = LazyLock::new(|| Mutex::new(Vec::new()));

/// Registers an active child process group and unregisters it on drop.
///
/// Callers with custom watchdogs (such as the hardened git fetch runner) can hold this guard
/// around an unreaped `process_group(0)` child so CLI SIGINT/SIGTERM cleanup reaches it too.
pub struct ActiveProcessGroup {
    pid: Pid,
    active: bool,
}

impl ActiveProcessGroup {
    #[must_use]
    pub fn register(pid: Pid) -> Self {
        ACTIVE_GROUPS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(pid);
        Self { pid, active: true }
    }

    pub fn unregister(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let mut groups = ACTIVE_GROUPS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(position) = groups.iter().position(|entry| *entry == self.pid) {
            groups.swap_remove(position);
        }
    }
}

impl Drop for ActiveProcessGroup {
    fn drop(&mut self) {
        self.unregister();
    }
}

/// Sends `SIGKILL` to every currently tracked active process group.
///
/// Intended for signal-handling cleanup before process exit so `process_group(0)` children cannot
/// outlive file locks (such as the git cache lock) when a CLI process is interrupted.
pub fn kill_active_process_groups() {
    let groups: Vec<Pid> = ACTIVE_GROUPS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    for pid in groups {
        kill_group(pid);
    }
}

/// Kills a whole process group (`SIGKILL`). Errors are ignored because the group may already have
/// exited.
pub fn kill_group(group: Pid) {
    let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
}

/// A child spawned in its own process group (`process_group(0)`).
///
/// Dropping it—whether after normal completion, timeout, early return, or panic—kills the entire
/// process group before reaping the leader so no descendant can outlive the caller.
pub struct ChildGroup {
    child: Child,
    reaped: bool,
    registration: ActiveProcessGroup,
}

impl ChildGroup {
    /// Spawns `command` in its own process group (`process_group(0)`).
    pub fn spawn(command: &mut Command) -> std::io::Result<Self> {
        let child = command.process_group(0).spawn()?;
        let pid = Pid::from_child(&child);
        Ok(Self {
            child,
            reaped: false,
            registration: ActiveProcessGroup::register(pid),
        })
    }

    /// Borrows the underlying [`Child`] handle (e.g. to take `stdin`/`stdout`/`stderr`).
    pub const fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// Whether the group leader has exited, without reaping it yet, so [`Self::finish`] can still
    /// kill the whole process group before the PID can be reused.
    #[must_use]
    pub fn leader_exited(&self) -> bool {
        let options = rustix::process::WaitIdOptions::EXITED
            | rustix::process::WaitIdOptions::NOHANG
            | rustix::process::WaitIdOptions::NOWAIT;
        !matches!(
            rustix::process::waitid(rustix::process::WaitId::Pid(self.pid()), options),
            Ok(None)
        )
    }

    /// Polls whether the group leader has exited without blocking.
    ///
    /// Unregisters from active-group tracking before reaping so a concurrent signal handler can
    /// never signal a reused PID.
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        if self.reaped || !self.leader_exited() {
            return Ok(None);
        }
        self.registration.unregister();
        if let Some(status) = self.child.try_wait()? {
            self.reaped = true;
            return Ok(Some(status));
        }
        Ok(None)
    }

    /// Reaps a leader that has already exited (`leader_exited() == true`) without sending a
    /// signal, unregistering from active-group tracking before reaping.
    pub fn wait_exited(&mut self) -> std::io::Result<ExitStatus> {
        self.registration.unregister();
        self.reaped = true;
        self.child.wait()
    }

    /// Kills the entire process group and reaps the leader if not already reaped.
    pub fn finish(&mut self) -> Option<ExitStatus> {
        if self.reaped {
            return None;
        }
        kill_group(self.pid());
        self.registration.unregister();
        self.reaped = true;
        self.child.wait().ok()
    }

    #[must_use]
    pub fn pid(&self) -> Pid {
        Pid::from_child(&self.child)
    }
}

impl Drop for ChildGroup {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// Drains `pipe`, keeping at most `limit` bytes and returning whether any bytes past `limit`
/// were discarded so callers that require complete output can fail closed.
#[must_use]
pub fn read_all_checked(pipe: Option<impl Read>, limit: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    let Some(mut pipe) = pipe else {
        return (kept, false);
    };
    let mut buffer = [0_u8; READ_CHUNK];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) | Err(_) => return (kept, truncated),
            Ok(read) => {
                let room = limit.saturating_sub(kept.len());
                if read > room {
                    truncated = true;
                }
                kept.extend_from_slice(&buffer[..read.min(room)]);
            }
        }
    }
}

/// Drains `pipe`, keeping at most `limit` bytes and discarding the rest so the writer never
/// stalls on a full pipe buffer.
#[must_use]
pub fn read_all(pipe: Option<impl Read>, limit: usize) -> Vec<u8> {
    read_all_checked(pipe, limit).0
}

/// Drains `pipe` on a background thread, keeping at most `limit` bytes.
#[must_use]
pub fn read_in_background(
    pipe: Option<impl Read + Send + 'static>,
    limit: usize,
) -> mpsc::Receiver<Vec<u8>> {
    let (done, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(read_all(pipe, limit));
    });
    receiver
}

fn read_in_background_checked(
    pipe: Option<impl Read + Send + 'static>,
    limit: usize,
) -> mpsc::Receiver<(Vec<u8>, bool)> {
    let (done, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(read_all_checked(pipe, limit));
    });
    receiver
}

/// A command that exited before its deadline, with at most the cap of each pipe.
#[derive(Debug)]
pub struct Bounded {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// Why [`run_with_deadline`] returned no exit status.
#[derive(Debug, thiserror::Error)]
pub enum BoundedError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("it did not finish within {} seconds", .0.as_secs())]
    Timeout(Duration),
}

/// Runs `command` in its own process group with null stdin and capped stdout and stderr, killing
/// the whole group and returning [`BoundedError::Timeout`] when it runs out of time.
///
/// The group leader is kept unreaped until both pipes drain so killing a pipe-holding grandchild
/// or handling a CLI signal can never target a reused PID.
pub fn run_with_deadline(
    command: &mut Command,
    deadline: Duration,
    limit: usize,
) -> Result<Bounded, BoundedError> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = ChildGroup::spawn(command)?;
    let pid = group.pid();
    let stdout = read_in_background_checked(group.child_mut().stdout.take(), limit);
    let stderr = read_in_background_checked(group.child_mut().stderr.take(), limit);
    let started = Instant::now();
    loop {
        if group.leader_exited() {
            break;
        }
        if started.elapsed() >= deadline {
            let _ = group.finish();
            return Err(BoundedError::Timeout(deadline));
        }
        std::thread::sleep(REAP_POLL);
    }
    let collect =
        |pipe: &mpsc::Receiver<(Vec<u8>, bool)>| -> Result<(Vec<u8>, bool), BoundedError> {
            pipe.recv_timeout(PIPE_GRACE)
                .or_else(|_| {
                    kill_group(pid);
                    pipe.recv_timeout(PIPE_GRACE)
                })
                .map_err(|_| {
                    BoundedError::Io(std::io::Error::other(
                        "command output pipe did not finish before grace period elapsed",
                    ))
                })
        };
    let (stdout, stdout_truncated) = collect(&stdout)?;
    let (stderr, stderr_truncated) = collect(&stderr)?;
    let status = group.wait_exited()?;
    Ok(Bounded {
        status,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
    })
}

/// Where a `git` newer than the system's is found when `PATH` is the short one of an app started
/// from the Dock.
pub const GIT_FALLBACK_BIN_DIRS: [&str; 3] = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"];

/// The first of [`programs_in_path`].
#[must_use]
pub fn find_program_in_path(
    search: Option<&OsStr>,
    name: &str,
    fallbacks: &[&str],
) -> Option<PathBuf> {
    programs_in_path(search, name, fallbacks).next()
}

/// Every executable `name` in absolute `PATH` entries, then in `fallbacks`.
///
/// Relative or empty `PATH` entries are ignored so untrusted working directories cannot hijack
/// command resolution.
pub fn programs_in_path(
    search: Option<&OsStr>,
    name: &str,
    fallbacks: &[&str],
) -> impl Iterator<Item = PathBuf> {
    let from_path = search.into_iter().flat_map(move |value| {
        std::env::split_paths(value)
            .filter(|directory| directory.is_absolute())
            .map(move |directory| directory.join(name))
    });
    let from_fallbacks = fallbacks
        .iter()
        .map(Path::new)
        .filter(|directory| directory.is_absolute())
        .map(move |directory| directory.join(name));
    from_path
        .chain(from_fallbacks)
        .filter(|candidate| crate::command_path::is_executable(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn a_command_past_its_deadline_is_killed() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exec sleep 30"]);
        assert!(matches!(
            run_with_deadline(&mut command, Duration::ZERO, 64),
            Err(BoundedError::Timeout(_))
        ));
    }

    #[test]
    fn output_past_the_limit_is_truncated_without_stalling() -> Result<(), BoundedError> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "head -c 65536 /dev/zero | tr '\\0' 'x'"]);
        let output = run_with_deadline(&mut command, Duration::from_secs(5), 32)?;
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 32);
        assert!(output.stdout_truncated);
        assert!(!output.stderr_truncated);
        Ok(())
    }

    #[test]
    fn find_program_ignores_relative_path_entries() -> std::io::Result<()> {
        let folder = tempfile::tempdir()?;
        let fake = folder.path().join("fake-tool");
        std::fs::write(&fake, "#!/bin/sh\nexit 0\n")?;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))?;
        let relative = OsString::from(".:./bin:");
        assert_eq!(
            find_program_in_path(Some(&relative), "fake-tool", &[]),
            None
        );
        assert_eq!(
            find_program_in_path(Some(folder.path().as_os_str()), "fake-tool", &[]),
            Some(fake)
        );
        Ok(())
    }
}
