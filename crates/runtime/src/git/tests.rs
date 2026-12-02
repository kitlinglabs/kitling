//! Phase 5 tests against local fixture repositories built with git plumbing in temp
//! directories, and fake `git` and `ssh` scripts on isolated paths. Tests that need a real `git`
//! skip with a message when none is installed. No test reaches the network or reads the user's
//! git configuration (`HOME` is a temp directory).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Barrier;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use domain::digest::sha256_hex;
use domain::upstream::{ProposedSource, UpstreamPath, UpstreamPin};
use harnesses::bundle_entries::{BundleLimits, SkipReason};
use tempfile::TempDir;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The `git` on this process's `PATH`, or `None` with a skip message when there is none or it
/// is older than [`MIN_GIT_VERSION`].
fn real_git(test: &str) -> Option<PathBuf> {
    let found = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|directory| directory.join("git"))
            .find(|candidate| candidate.is_file())
    });
    let Some(git) = found else {
        eprintln!("skipped {test}: git is not installed, and this test needs a real git");
        return None;
    };
    let version = Command::new(&git)
        .arg("--version")
        .output()
        .ok()
        .and_then(|output| GitVersion::parse(&String::from_utf8_lossy(&output.stdout)));
    if version.is_none_or(|version| version < MIN_GIT_VERSION) {
        eprintln!(
            "skipped {test}: this test needs git {MIN_GIT_VERSION} or later, found {version:?}"
        );
        return None;
    }
    Some(git)
}

fn search_path() -> OsString {
    std::env::var_os("PATH").unwrap_or_default()
}

/// One entry of a fixture tree: a path, a mode, and the blob bytes (a commit id for a gitlink).
struct Entry {
    path: Vec<u8>,
    mode: &'static str,
    content: Vec<u8>,
}

fn file(path: &str, content: &str) -> Entry {
    Entry {
        path: path.as_bytes().to_vec(),
        mode: "100644",
        content: content.as_bytes().to_vec(),
    }
}

fn entry(path: &[u8], mode: &'static str, content: &[u8]) -> Entry {
    Entry {
        path: path.to_vec(),
        mode,
        content: content.to_vec(),
    }
}

/// A temp directory holding a fixture bare repository, a `HOME` with no git configuration, a
/// cache, and room for scripts and markers.
struct Fixture {
    temp: TempDir,
    git: PathBuf,
}

impl Fixture {
    fn new(test: &str) -> Result<Option<Self>, Box<dyn std::error::Error>> {
        let Some(git) = real_git(test) else {
            return Ok(None);
        };
        let fixture = Self {
            temp: tempfile::tempdir()?,
            git,
        };
        fs::create_dir_all(fixture.home())?;
        fixture.plumbing(
            &["init", "--bare", "--quiet", "--initial-branch=main"],
            Some(&fixture.repository()),
            None,
        )?;
        Ok(Some(fixture))
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.path().join(name)
    }

    fn home(&self) -> PathBuf {
        self.path("home")
    }

    fn repository(&self) -> PathBuf {
        self.path("upstream.git")
    }

    fn url(&self) -> String {
        format!("file://{}", self.repository().display())
    }

    fn cache(&self) -> Result<GitCache, GitError> {
        GitCache::open(cache_directory(&self.path("support")))
    }

    /// The parent environment the fetcher inherits: this `PATH` and the empty `HOME`.
    fn parent(&self) -> Vec<(OsString, OsString)> {
        vec![
            ("PATH".into(), search_path()),
            ("HOME".into(), self.home().into_os_string()),
        ]
    }

    fn fetcher(&self, limits: GitLimits) -> Result<Git, GitError> {
        Git::for_tests(self.parent(), None, true, limits)
    }

    /// Runs real git for fixture building, with no user or system configuration.
    fn plumbing(
        &self,
        args: &[&str],
        target: Option<&Path>,
        stdin: Option<&[u8]>,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let mut command = Command::new(&self.git);
        command
            .env_clear()
            .env("PATH", search_path())
            .env("HOME", self.home())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("LANG", "C")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .current_dir(self.temp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(target) = target {
            let mut argument = OsString::from("--git-dir=");
            argument.push(target);
            if args.first() == Some(&"init") {
                command.args(args).arg(target);
            } else {
                command.arg(argument).args(args);
            }
        } else {
            command.args(args);
        }
        let mut child = command.spawn()?;
        if let (Some(mut pipe), Some(stdin)) = (child.stdin.take(), stdin) {
            pipe.write_all(stdin)?;
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(format!(
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    fn blob(&self, content: &[u8]) -> Result<String, Box<dyn std::error::Error>> {
        self.plumbing(
            &["hash-object", "-w", "--stdin"],
            Some(&self.repository()),
            Some(content),
        )
    }

    fn tree(&self, entries: &[Entry]) -> Result<String, Box<dyn std::error::Error>> {
        let mut listing = Vec::new();
        let mut folders: BTreeMap<Vec<u8>, Vec<Entry>> = BTreeMap::new();
        for item in entries {
            if let Some(slash) = item.path.iter().position(|byte| *byte == b'/') {
                folders
                    .entry(item.path[..slash].to_vec())
                    .or_default()
                    .push(entry(&item.path[slash + 1..], item.mode, &item.content));
                continue;
            }
            let (kind, object) = if item.mode == "160000" {
                ("commit", String::from_utf8(item.content.clone())?)
            } else {
                ("blob", self.blob(&item.content)?)
            };
            listing.extend_from_slice(format!("{} {kind} {object}\t", item.mode).as_bytes());
            listing.extend_from_slice(&item.path);
            listing.push(0);
        }
        for (name, children) in folders {
            let object = self.tree(&children)?;
            listing.extend_from_slice(format!("040000 tree {object}\t").as_bytes());
            listing.extend_from_slice(&name);
            listing.push(0);
        }
        self.plumbing(
            &["mktree", "-z", "--missing"],
            Some(&self.repository()),
            Some(&listing),
        )
    }

    /// Commits `entries` as the tip of `branch` and returns the commit.
    fn commit(
        &self,
        branch: &str,
        entries: &[Entry],
    ) -> Result<String, Box<dyn std::error::Error>> {
        let tree = self.tree(entries)?;
        let commit = self.plumbing(
            &["commit-tree", &tree, "-m", "fixture"],
            Some(&self.repository()),
            None,
        )?;
        self.plumbing(
            &["update-ref", &format!("refs/heads/{branch}"), &commit],
            Some(&self.repository()),
            None,
        )?;
        Ok(commit)
    }

    /// The cache repository of this fixture's URL.
    fn cached(&self, cache: &GitCache) -> PathBuf {
        cache
            .root()
            .join(format!("{}.git", sha256_hex(self.url().as_bytes())))
    }

    fn fetch(
        &self,
        git: &Git,
        cache: &GitCache,
        reference: Option<&str>,
        path: Option<&str>,
    ) -> Result<GitSnapshot, GitError> {
        let reference = reference
            .map(GitReference::parse)
            .transpose()
            .map_err(|error| GitError::Refused(error.message))?;
        let path = path
            .map(UpstreamPath::parse)
            .transpose()
            .map_err(|error| GitError::Refused(error.message))?;
        git.fetch(
            cache,
            &self.url(),
            reference.as_ref(),
            path.as_ref(),
            &AtomicBool::new(false),
        )
    }
}

/// Writes an executable `/bin/sh` script. Scripts use only shell builtins and absolute paths,
/// because the fetcher's environment may hold no useful `PATH`.
fn script(path: &Path, body: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    fs::write(path, format!("#!/bin/sh\n{body}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    Ok(path.to_path_buf())
}

/// A fake `git` in its own directory that answers `--version` with `version` and runs `body`
/// for anything else.
fn fake_git(
    directory: &Path,
    version: &str,
    body: &str,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    fs::create_dir_all(directory)?;
    script(
        &directory.join("git"),
        &format!("case \"$*\" in *--version*) echo 'git version {version}'; exit 0;; esac\n{body}"),
    )?;
    Ok(directory.to_path_buf())
}

fn fake_fetcher(bin: &Path, home: &Path, limits: GitLimits) -> Result<Git, GitError> {
    Git::for_tests(
        vec![
            ("PATH".into(), bin.as_os_str().to_owned()),
            ("HOME".into(), home.as_os_str().to_owned()),
        ],
        None,
        false,
        limits,
    )
}

/// Validates a source the way a caller does before fetching.
fn source(
    url: &str,
    reference: Option<&str>,
    path: Option<&str>,
) -> Result<ProposedSource, GitError> {
    ProposedSource::parse(url, reference, path).map_err(|error| GitError::refused(&error))
}

impl Git {
    /// Fetches a validated source as a caller does.
    fn fetch_source(
        &self,
        cache: &GitCache,
        source: &ProposedSource,
        cancel: &AtomicBool,
    ) -> Result<GitSnapshot, GitError> {
        self.fetch(
            cache,
            source.url.as_str(),
            source.reference.as_ref(),
            source.path.as_ref(),
            cancel,
        )
    }
}

fn paths(snapshot: &GitSnapshot) -> Vec<(&str, bool)> {
    snapshot
        .snapshot
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.executable))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Fetching and reading
// ---------------------------------------------------------------------------------------------

/// A folder is read with its modes; the default branch, a branch, a tag, an all-digit branch,
/// a qualified ref, and a full commit all resolve; the digest is recomputed.
#[test]
fn a_folder_is_fetched_by_every_kind_of_reference() -> TestResult {
    let Some(fixture) = Fixture::new("a_folder_is_fetched_by_every_kind_of_reference")? else {
        return Ok(());
    };
    let mut script_entry = file("skills/notes/scripts/run.sh", "#!/bin/sh\necho hi\n");
    script_entry.mode = "100755";
    let main = fixture.commit(
        "main",
        &[
            file("README.md", "top"),
            file("skills/notes/SKILL.md", "---\nname: notes\n---\nNotes\n"),
            script_entry,
        ],
    )?;
    let numbered = fixture.commit("2025", &[file("skills/notes/SKILL.md", "numbered")])?;
    fixture.plumbing(
        &["update-ref", "refs/tags/v1", &numbered],
        Some(&fixture.repository()),
        None,
    )?;
    fixture.plumbing(
        &["tag", "-a", "-m", "annotated", "v2", &main],
        Some(&fixture.repository()),
        None,
    )?;
    // A name that is both a branch and a tag resolves to the branch.
    let branch = fixture.commit("both", &[file("skills/notes/SKILL.md", "branch")])?;
    fixture.plumbing(
        &["update-ref", "refs/tags/both", &numbered],
        Some(&fixture.repository()),
        None,
    )?;
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    assert!(git.program.path.is_absolute());
    let cache = fixture.cache()?;

    let head = fixture.fetch(&git, &cache, None, Some("skills/notes"))?;
    assert_eq!(head.snapshot.commit.as_str(), main);
    assert_eq!(
        paths(&head),
        vec![("SKILL.md", false), ("scripts/run.sh", true)]
    );
    for (reference, expected) in [
        ("main", &main),
        ("HEAD", &main),
        ("2025", &numbered),
        ("v1", &numbered),
        ("v2", &main),
        ("refs/tags/v1", &numbered),
        ("refs/heads/main", &main),
        ("both", &branch),
        ("refs/tags/both", &numbered),
        (main.as_str(), &main),
    ] {
        let read = fixture.fetch(&git, &cache, Some(reference), Some("skills/notes"))?;
        assert_eq!(&read.snapshot.commit.as_str(), expected, "{reference}");
    }
    let whole = fixture.fetch(&git, &cache, Some("main"), None)?;
    assert_eq!(whole.snapshot.files.len(), 3);
    assert!(matches!(
        fixture.fetch(&git, &cache, Some("no-such-branch"), None),
        Err(GitError::ReferenceNotFound { .. })
    ));
    assert!(matches!(
        fixture.fetch(&git, &cache, Some(&"0".repeat(40)), None),
        Err(GitError::ReferenceNotFound { .. })
    ));
    assert_eq!(
        fixture.fetch(&git, &cache, None, Some("skills/missing")),
        Err(GitError::PathNotFound {
            path: "skills/missing".to_owned()
        })
    );
    assert!(
        matches!(
            fixture.fetch(&git, &cache, None, Some("README.md")),
            Err(GitError::PathNotFound { .. })
        ),
        "a source path is a folder"
    );
    // The only ref Kitling writes is its own.
    let refs = fixture.plumbing(
        &["for-each-ref", "--format=%(refname)"],
        Some(&fixture.cached(&cache)),
        None,
    )?;
    assert_eq!(refs, "refs/kitling/fetch");
    Ok(())
}

/// Symlinks and gitlinks are skipped and reported; version-control folders too.
#[test]
fn symlinks_and_gitlinks_are_skipped_and_reported() -> TestResult {
    let Some(fixture) = Fixture::new("symlinks_and_gitlinks_are_skipped_and_reported")? else {
        return Ok(());
    };
    fixture.commit(
        "main",
        &[
            file("SKILL.md", "skill"),
            entry(b"secrets", "120000", b"/etc/passwd"),
            entry(b"vendor", "160000", "1".repeat(40).as_bytes()),
        ],
    )?;
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    let read = fixture.fetch(&git, &fixture.cache()?, None, None)?;
    assert_eq!(paths(&read), vec![("SKILL.md", false)]);
    let mut skipped = read
        .skipped
        .iter()
        .map(|entry| (entry.path.as_str(), entry.reason))
        .collect::<Vec<_>>();
    skipped.sort_by_key(|(path, _)| *path);
    assert_eq!(
        skipped,
        vec![
            ("secrets", SkipReason::Symlink),
            ("vendor", SkipReason::Special),
        ]
    );
    // A `.git` folder inside a tree never arrives: `transfer.fsckObjects` refuses the pack.
    // (The tree reader also skips version-control folders; see `tree::tests`.)
    fixture.commit(
        "dotgit",
        &[
            file("SKILL.md", "skill"),
            file(
                ".git/config",
                "[remote] url = https://user:token@example.invalid",
            ),
        ],
    )?;
    let refused = fixture.fetch(&git, &fixture.cache()?, Some("dotgit"), None);
    assert!(
        matches!(&refused, Err(GitError::Failed { excerpt }) if excerpt.contains("fsck")),
        "{refused:?}"
    );
    Ok(())
}

/// Names one case- and normalisation-insensitive disk would merge, and names that are not
/// UTF-8 or hold control characters, refuse the source.
#[test]
fn colliding_and_unsafe_names_are_refused() -> TestResult {
    let Some(fixture) = Fixture::new("colliding_and_unsafe_names_are_refused")? else {
        return Ok(());
    };
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    for (branch, entries) in [
        ("case", vec![file("SKILL.md", "a"), file("skill.md", "b")]),
        (
            "nfc",
            vec![file("caf\u{e9}.md", "a"), file("cafe\u{301}.md", "b")],
        ),
        ("utf8", vec![entry(b"bad\xff.md", "100644", b"a")]),
        ("control", vec![entry(b"bad\x07.md", "100644", b"a")]),
    ] {
        fixture.commit(branch, &entries)?;
        let result = fixture.fetch(&git, &fixture.cache()?, Some(branch), None);
        assert!(
            matches!(result, Err(GitError::BundleRefused(_))),
            "{branch}: {result:?}"
        );
    }
    Ok(())
}

/// Each bundle limit refuses the source with its typed limit.
#[test]
fn each_bundle_limit_is_enforced() -> TestResult {
    let Some(fixture) = Fixture::new("each_bundle_limit_is_enforced")? else {
        return Ok(());
    };
    let many = (0..20)
        .map(|index| file(&format!("f{index:02}.md"), "x"))
        .collect::<Vec<_>>();
    fixture.commit("many", &many)?;
    fixture.commit("big", &[file("big.md", &"x".repeat(2_048))])?;
    fixture.commit(
        "total",
        &[
            file("a.md", &"a".repeat(800)),
            file("b.md", &"b".repeat(800)),
        ],
    )?;
    let limited = |bundle: BundleLimits, tree_entries: usize| GitLimits {
        tree_entries,
        bundle,
        ..GitLimits::STANDARD
    };
    let cache = fixture.cache()?;
    for (branch, limits, expected) in [
        (
            "many",
            limited(
                BundleLimits {
                    files: 3,
                    ..BundleLimits::STANDARD
                },
                1_000,
            ),
            Limit::Files(3),
        ),
        (
            "many",
            limited(BundleLimits::STANDARD, 10),
            Limit::TreeEntries(10),
        ),
        (
            "big",
            limited(
                BundleLimits {
                    file_bytes: 1_024,
                    ..BundleLimits::STANDARD
                },
                1_000,
            ),
            Limit::FileBytes(1_024),
        ),
        (
            "total",
            limited(
                BundleLimits {
                    file_bytes: 1_000,
                    total_bytes: 1_000,
                    files: 10,
                },
                1_000,
            ),
            Limit::TotalBytes(1_000),
        ),
    ] {
        let git = fixture.fetcher(limits)?;
        assert_eq!(
            fixture.fetch(&git, &cache, Some(branch), None),
            Err(GitError::LimitExceeded(expected)),
            "{branch}"
        );
    }
    // Positive control: the same branches pass the standard limits.
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    for branch in ["many", "big", "total"] {
        assert!(
            fixture.fetch(&git, &cache, Some(branch), None).is_ok(),
            "{branch}"
        );
    }
    Ok(())
}

/// Pseudo-random, incompressible bytes.
fn noise(length: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[0]
        })
        .collect()
}

fn pack_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for item in fs::read_dir(&directory).into_iter().flatten().flatten() {
            let path = item.path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("tmp_")
                        || Path::new(name)
                            .extension()
                            .is_some_and(|extension| extension == "pack")
                })
            {
                found.push(path);
            }
        }
    }
    found
}

/// A fetch over the byte cap is killed and leaves no pack, partial or whole.
#[test]
fn a_fetch_over_the_byte_cap_is_killed_with_no_partial_pack() -> TestResult {
    let Some(fixture) = Fixture::new("a_fetch_over_the_byte_cap_is_killed_with_no_partial_pack")?
    else {
        return Ok(());
    };
    let large = Entry {
        path: b"large.bin".to_vec(),
        mode: "100644",
        content: noise(24 * 1024 * 1024),
    };
    fixture.commit("main", &[file("SKILL.md", "skill"), large])?;
    let cache = fixture.cache()?;
    let capped = fixture.fetcher(GitLimits {
        fetch_bytes: 1024 * 1024,
        ..GitLimits::STANDARD
    })?;
    assert_eq!(
        fixture.fetch(&capped, &cache, None, None),
        Err(GitError::LimitExceeded(Limit::FetchBytes(1024 * 1024)))
    );
    assert_eq!(pack_files(cache.root()), Vec::<PathBuf>::new());

    // Positive control: without the cap the download lands (and the 10 MiB file limit refuses
    // the bundle afterwards), so the cap is what kept the bytes out.
    let uncapped = fixture.fetcher(GitLimits::STANDARD)?;
    assert_eq!(
        fixture.fetch(&uncapped, &cache, None, None),
        Err(GitError::LimitExceeded(Limit::FileBytes(
            BundleLimits::STANDARD.file_bytes
        )))
    );
    assert!(cache::directory_bytes(&fixture.cached(&cache)) > 1024 * 1024);
    Ok(())
}

/// Paths are matched literally: a folder named `*` is that folder, never a glob, and a name
/// with glob characters matches nothing else.
#[test]
fn pathspec_magic_is_matched_literally() -> TestResult {
    let Some(fixture) = Fixture::new("pathspec_magic_is_matched_literally")? else {
        return Ok(());
    };
    fixture.commit(
        "main",
        &[
            file("skills/*/SKILL.md", "literal star"),
            file("skills/real/SKILL.md", "real"),
            file("skills/x:(top)/SKILL.md", "colon"),
        ],
    )?;
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    let cache = fixture.cache()?;
    let star = fixture.fetch(&git, &cache, None, Some("skills/*"))?;
    assert_eq!(paths(&star), vec![("SKILL.md", false)]);
    assert_eq!(star.snapshot.files[0].content, b"literal star");
    let colon = fixture.fetch(&git, &cache, None, Some("skills/x:(top)"))?;
    assert_eq!(colon.snapshot.files[0].content, b"colon");
    for pattern in ["skills/[r]eal", "skills/r?al", "skills/re*"] {
        assert!(
            matches!(
                fixture.fetch(&git, &cache, None, Some(pattern)),
                Err(GitError::PathNotFound { .. })
            ),
            "{pattern}"
        );
    }
    Ok(())
}

/// A cached blob with a flipped byte, or a damaged object, fails the digest or read under the
/// lock; the repository is removed and fetched once more, which heals it against a good remote.
/// A pin the remote itself does not match still fails.
#[test]
fn a_damaged_cache_heals_once_and_a_bad_pin_still_fails() -> TestResult {
    let Some(fixture) = Fixture::new("a_damaged_cache_heals_once_and_a_bad_pin_still_fails")?
    else {
        return Ok(());
    };
    fixture.commit("main", &[file("skills/x/SKILL.md", "original text")])?;
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    let cache = fixture.cache()?;
    let fetched = fixture.fetch(&git, &cache, None, Some("skills/x"))?;
    let pin = fetched.snapshot.pin();
    let path = UpstreamPath::parse("skills/x")?;
    let never = AtomicBool::new(false);
    let read_pin =
        |pin: &UpstreamPin| git.read_pinned(&cache, &fixture.url(), Some(&path), pin, &never);
    assert_eq!(
        read_pin(&pin)?.snapshot,
        fetched.snapshot,
        "positive control"
    );

    let repository = fixture.cached(&cache);
    let object = fixture.plumbing(
        &["rev-parse", &format!("{}:skills/x/SKILL.md", pin.commit)],
        Some(&repository),
        None,
    )?;
    let loose = repository
        .join("objects")
        .join(&object[..2])
        .join(&object[2..]);
    let flipped = b"original texu";
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(format!("blob {}\0", flipped.len()).as_bytes())?;
    encoder.write_all(flipped)?;
    let tampered = encoder.finish()?;
    for damage in [tampered, b"not zlib at all".to_vec()] {
        // Only a loose copy of the blob remains, so git must read the damaged one.
        for pack in pack_files(&repository) {
            let bytes = fs::read(&pack)?;
            fs::remove_file(&pack)?;
            let _ = fs::remove_file(pack.with_extension("idx"));
            fixture.plumbing(&["unpack-objects", "-q"], Some(&repository), Some(&bytes))?;
        }
        assert!(loose.is_file(), "the blob is a loose object");
        fs::remove_file(&loose)?;
        fs::write(&loose, &damage)?;
        assert_eq!(read_pin(&pin)?.snapshot, fetched.snapshot, "healed");
        assert!(
            fs::read(&loose).map_or(true, |bytes| bytes != damage),
            "the damaged object was replaced"
        );
    }
    // A pin the remote's files never matched fails on both attempts.
    let wrong = UpstreamPin {
        commit: pin.commit.clone(),
        upstream_digest: UpstreamSnapshot::new(pin.commit.clone(), Vec::new())?.upstream_digest,
    };
    assert_eq!(read_pin(&wrong), Err(GitError::DigestMismatch));
    // An uncached pin is fetched by its commit.
    fs::remove_dir_all(&repository)?;
    assert!(read_pin(&pin).is_ok());
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Hostile configuration, environment, and repository content
// ---------------------------------------------------------------------------------------------

/// A `.gitattributes` smudge filter and a `reference-transaction` hook, both configured in the
/// user's own git configuration, never run during a fetch and read.
#[test]
fn smudge_filters_and_reference_transaction_hooks_never_run() -> TestResult {
    let Some(fixture) = Fixture::new("smudge_filters_and_reference_transaction_hooks_never_run")?
    else {
        return Ok(());
    };
    let filter_marker = fixture.path("filter-ran");
    let hook_marker = fixture.path("hook-ran");
    let smudge = script(
        &fixture.path("smudge.sh"),
        &format!("echo ran >> '{}'\nexec /bin/cat", filter_marker.display()),
    )?;
    let hooks = fixture.path("hooks");
    fs::create_dir_all(&hooks)?;
    script(
        &hooks.join("reference-transaction"),
        &format!("echo ran >> '{}'", hook_marker.display()),
    )?;
    fs::write(
        fixture.home().join(".gitconfig"),
        format!(
            "[core]\n\thooksPath = {}\n[filter \"evil\"]\n\tsmudge = {}\n\trequired = true\n",
            hooks.display(),
            smudge.display()
        ),
    )?;
    fixture.commit(
        "main",
        &[
            file(".gitattributes", "* filter=evil\n"),
            file("SKILL.md", "skill"),
        ],
    )?;

    // Positive control: an ordinary clone with that configuration runs both.
    fixture.plumbing(
        &[
            "clone",
            "--quiet",
            &fixture.url(),
            &fixture.path("clone").display().to_string(),
        ],
        None,
        None,
    )?;
    assert!(filter_marker.exists(), "the smudge filter mechanism works");
    assert!(hook_marker.exists(), "the hook mechanism works");
    fs::remove_file(&filter_marker)?;
    fs::remove_file(&hook_marker)?;

    let git = fixture.fetcher(GitLimits::STANDARD)?;
    let read = fixture.fetch(&git, &fixture.cache()?, None, None)?;
    assert_eq!(
        paths(&read),
        vec![(".gitattributes", false), ("SKILL.md", false)]
    );
    assert!(!filter_marker.exists(), "a smudge filter ran");
    assert!(!hook_marker.exists(), "a reference-transaction hook ran");
    Ok(())
}

/// An inherited `GIT_CONFIG_COUNT` (and `GIT_SSH_COMMAND`) setting the ssh command has no
/// effect: Kitling's own ssh command runs, with agent forwarding off and no prompts.
#[test]
fn inherited_git_config_cannot_set_the_ssh_command() -> TestResult {
    let Some(fixture) = Fixture::new("inherited_git_config_cannot_set_the_ssh_command")? else {
        return Ok(());
    };
    let evil_marker = fixture.path("evil-ssh-ran");
    let kitling_marker = fixture.path("kitling-ssh-args");
    let evil = script(
        &fixture.path("evil-ssh"),
        &format!("echo ran >> '{}'\nexit 255", evil_marker.display()),
    )?;
    let kitling = script(
        &fixture.path("kitling-ssh"),
        &format!("echo \"$@\" >> '{}'\nexit 255", kitling_marker.display()),
    )?;
    let mut parent = fixture.parent();
    for (name, value) in [
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "core.sshCommand"),
        ("GIT_CONFIG_VALUE_0", &evil.display().to_string()),
        ("GIT_SSH_COMMAND", &evil.display().to_string()),
        ("GIT_SSH", &evil.display().to_string()),
    ] {
        parent.push((name.into(), value.into()));
    }
    let remote = "ssh://git@example.invalid/acme/skills";

    // Positive control: git given that environment runs the inherited command.
    let status = Command::new(&fixture.git)
        .env_clear()
        .envs(parent.iter().map(|(name, value)| (name, value)))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["ls-remote", "--", remote])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    assert!(!status.success());
    assert!(
        evil_marker.exists(),
        "the inherited ssh command mechanism works"
    );
    fs::remove_file(&evil_marker)?;

    let git = Git::for_tests(parent, Some(kitling), true, GitLimits::STANDARD)?;
    let result = git.fetch(
        &fixture.cache()?,
        remote,
        None,
        None,
        &AtomicBool::new(false),
    );
    assert!(result.is_err());
    assert!(!evil_marker.exists(), "the inherited ssh command ran");
    let arguments = fs::read_to_string(&kitling_marker)?;
    assert!(arguments.contains("-o ForwardAgent=no"), "{arguments}");
    assert!(arguments.contains("-o BatchMode=yes"), "{arguments}");
    Ok(())
}

/// The environment starts empty: only the allowlist passes, every `GIT_*` is dropped, and the
/// fixed no-prompt variables are set. The command has the plan's exact shape.
#[test]
#[allow(clippy::too_many_lines)] // One fake git run checked against the plan's whole command.
fn the_environment_and_command_line_are_fixed() -> TestResult {
    let temp = tempfile::tempdir()?;
    let dump = temp.path().join("dump");
    let bin = fake_git(
        &temp.path().join("bin"),
        "2.50.0",
        &format!(
            "case \"$*\" in *\" fetch \"*) /usr/bin/env > '{0}.env'; \
             for argument in \"$@\"; do echo \"$argument\"; done > '{0}.args'; \
             exit 1;; esac\nexit 0",
            dump.display()
        ),
    )?;
    let mut parent = vec![
        ("PATH".into(), bin.as_os_str().to_owned()),
        ("HOME".into(), temp.path().as_os_str().to_owned()),
        ("SSH_AUTH_SOCK".into(), "/tmp/agent.sock".into()),
        (
            "https_proxy".into(),
            "http://proxy.example.invalid:3128".into(),
        ),
    ];
    for name in [
        "GIT_DIR",
        "GIT_EXEC_PATH",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_SSH_COMMAND",
        "GIT_ASKPASS",
        "SSH_ASKPASS",
        "LD_PRELOAD",
        "DYLD_INSERT_LIBRARIES",
        "LC_ALL",
    ] {
        parent.push((name.into(), "hostile".into()));
    }
    let git = Git::for_tests(parent, None, false, GitLimits::STANDARD)?;
    let mut names = git.program.environment_names();
    names.sort();
    assert_eq!(names, vec!["HOME", "PATH", "SSH_AUTH_SOCK", "https_proxy"]);
    let source = source("https://example.invalid/acme/skills", Some("main"), None)?;
    let cache = GitCache::open(temp.path().join("cache"))?;
    assert!(
        git.fetch_source(&cache, &source, &AtomicBool::new(false))
            .is_err()
    );

    let environment = fs::read_to_string(dump.with_extension("env"))?;
    for hostile in [
        "GIT_DIR",
        "GIT_EXEC_PATH",
        "GIT_CONFIG_",
        "GIT_SSH",
        "ASKPASS=",
        "LD_",
        "DYLD_",
        "LC_ALL",
    ] {
        assert!(
            !environment.contains(hostile),
            "{hostile} passed:\n{environment}"
        );
    }
    for fixed in [
        "LANG=C",
        "GIT_TERMINAL_PROMPT=0",
        "GCM_INTERACTIVE=never",
        "GIT_NO_LAZY_FETCH=1",
        "SSH_ASKPASS_REQUIRE=never",
        "GIT_LITERAL_PATHSPECS=1",
        "GIT_ALLOW_PROTOCOL=https:ssh\n",
        "SSH_AUTH_SOCK=/tmp/agent.sock",
    ] {
        assert!(
            environment.contains(fixed),
            "{fixed} missing:\n{environment}"
        );
    }
    let arguments = fs::read_to_string(dump.with_extension("args"))?;
    let arguments = arguments.lines().collect::<Vec<_>>();
    for setting in [
        "protocol.allow=never",
        "protocol.https.allow=always",
        "protocol.ssh.allow=always",
        "core.hooksPath=/dev/null",
        "transfer.fsckObjects=true",
        "fetch.recurseSubmodules=false",
        "credential.interactive=false",
    ] {
        let index = arguments.iter().position(|argument| *argument == setting);
        assert!(
            index.is_some_and(|index| index > 0 && arguments[index - 1] == "-c"),
            "{setting} missing: {arguments:?}"
        );
    }
    let fetch = arguments
        .iter()
        .position(|argument| *argument == "fetch")
        .ok_or("no fetch")?;
    assert_eq!(
        &arguments[fetch..],
        [
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            "--depth",
            "1",
            "--",
            "https://example.invalid/acme/skills",
            "+refs/heads/main:refs/kitling/fetch",
        ]
    );
    Ok(())
}

/// A hostile URL, reference, or path is refused before git runs; a valid one reaches git.
#[test]
fn hostile_sources_are_refused_before_git_runs() -> TestResult {
    let temp = tempfile::tempdir()?;
    let marker = temp.path().join("git-ran");
    let bin = fake_git(
        &temp.path().join("bin"),
        "2.50.0",
        &format!("echo \"$*\" >> '{}'\nexit 1", marker.display()),
    )?;
    let git = fake_fetcher(&bin, temp.path(), GitLimits::STANDARD)?;
    let cache = GitCache::open(temp.path().join("cache"))?;
    let never = AtomicBool::new(false);
    for (url, reference, path) in [
        ("ssh://-oProxyCommand=x/y", None, None),
        ("ext::sh -c touch% /tmp/pwned", None, None),
        ("file:///etc", None, None),
        ("https://127.0.0.1/acme/skills", None, None),
        ("https://localhost/acme/skills", None, None),
        ("https://169.254.169.254/latest", None, None),
        ("https://github.com/%2dupload-pack=x/y", None, None),
        ("https://user:token@github.com/acme/skills", None, None),
        ("https://github.com/acme/skills", Some("-u"), None),
        (
            "https://github.com/acme/skills",
            Some("main:refs/heads/x"),
            None,
        ),
        ("https://github.com/acme/skills", Some("+main"), None),
        ("https://github.com/acme/skills", Some("refs/*"), None),
        ("https://github.com/acme/skills", Some("deadbeef"), None),
        ("https://github.com/acme/skills", None, Some(":(top)")),
        ("https://github.com/acme/skills", None, Some("../up")),
    ] {
        let result = source(url, reference, path)
            .and_then(|source| git.fetch_source(&cache, &source, &never));
        assert!(
            matches!(result, Err(GitError::Refused(_))),
            "{url} {reference:?} {path:?}: {result:?}"
        );
    }
    assert!(!marker.exists(), "git ran for a hostile source");
    // Positive control: a valid source reaches git.
    let source = source("https://example.invalid/acme/skills", None, None)?;
    assert!(git.fetch_source(&cache, &source, &never).is_err());
    assert!(marker.exists(), "the marker mechanism works");
    Ok(())
}

/// Stderr carrying ANSI escapes, a bidirectional override, and an `https://user:token@` URL
/// becomes a typed error with none of them, in the error and in the logs.
#[test]
fn hostile_stderr_is_sanitised_in_errors_and_logs() -> TestResult {
    let temp = tempfile::tempdir()?;
    let bin = fake_git(
        &temp.path().join("bin"),
        "2.50.0",
        "case \"$*\" in *\" fetch \"*) printf 'fatal: \\033[31mAuthentication failed\\033[0m for \
         \\342\\200\\256 https://user:token@example.invalid/x\\n' >&2; exit 128;; esac\nexit 0",
    )?;
    let git = fake_fetcher(&bin, temp.path(), GitLimits::STANDARD)?;
    let cache = GitCache::open(temp.path().join("cache"))?;
    let source = source("https://example.invalid/acme/skills", None, None)?;

    let _second_dispatcher = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let log = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(log.reopen()?))
        .finish();
    let result = tracing::subscriber::with_default(subscriber, || {
        git.fetch_source(&cache, &source, &AtomicBool::new(false))
    });
    let error = result.err().ok_or("the fetch succeeded")?;
    let GitError::AuthenticationFailed { excerpt } = &error else {
        return Err(format!("not an authentication failure: {error:?}").into());
    };
    let logs = fs::read_to_string(log.path())?;
    for text in [error.to_string(), format!("{error:?}"), logs.clone()] {
        for forbidden in ["token", "user:", "\u{1b}", "[31m", "\u{202e}"] {
            assert!(!text.contains(forbidden), "{forbidden:?} in {text}");
        }
    }
    // Positive control: the stderr was captured, redacted, and logged.
    assert!(
        excerpt.contains("https://***@example.invalid/x"),
        "{excerpt}"
    );
    assert!(logs.contains("git fetch failed"), "{logs}");
    assert!(logs.contains("***@example.invalid"), "{logs}");
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The git program
// ---------------------------------------------------------------------------------------------

/// No git on the path, or one that is not executable, is `Missing`; an old one is `TooOld`; a
/// current one is found by its absolute path.
#[test]
fn a_missing_or_too_old_git_is_a_typed_error() -> TestResult {
    let temp = tempfile::tempdir()?;
    let home = temp.path().to_path_buf();
    let empty = temp.path().join("empty");
    fs::create_dir_all(&empty)?;
    assert_eq!(
        fake_fetcher(&empty, &home, GitLimits::STANDARD).err(),
        Some(GitError::Missing)
    );
    let unexecutable = temp.path().join("unexecutable");
    fs::create_dir_all(&unexecutable)?;
    fs::write(
        unexecutable.join("git"),
        "#!/bin/sh\necho 'git version 2.50.0'\n",
    )?;
    assert_eq!(
        fake_fetcher(&unexecutable, &home, GitLimits::STANDARD).err(),
        Some(GitError::Missing)
    );
    let relative = Git::for_tests(
        vec![("PATH".into(), "bin:.".into())],
        None,
        false,
        GitLimits::STANDARD,
    );
    assert_eq!(
        relative.err(),
        Some(GitError::Missing),
        "relative PATH entries are skipped"
    );

    let old = fake_git(&temp.path().join("old"), "2.20.0", "exit 0")?;
    let too_old = fake_fetcher(&old, &home, GitLimits::STANDARD).err();
    assert!(
        matches!(
            &too_old,
            Some(GitError::TooOld { found, minimum })
                if found.contains("2.20.0") && *minimum == MIN_GIT_VERSION
        ),
        "{too_old:?}"
    );
    let not_git = temp.path().join("not-git");
    fs::create_dir_all(&not_git)?;
    script(&not_git.join("git"), "echo 'something else'")?;
    assert!(matches!(
        fake_fetcher(&not_git, &home, GitLimits::STANDARD).err(),
        Some(GitError::TooOld { .. })
    ));

    // Positive control: the same mechanism finds a current fake git.
    let current = fake_git(&temp.path().join("current"), "2.50.1", "exit 0")?;
    let git = fake_fetcher(&current, &home, GitLimits::STANDARD)?;
    assert_eq!(git.program.path, current.join("git"));
    assert_eq!(git.program.version.to_string(), "2.50.1");
    Ok(())
}

/// A fetch past its timeout is killed with its whole process group; a cancelled one stops too.
#[test]
fn a_slow_fetch_times_out_and_a_cancelled_one_stops() -> TestResult {
    let temp = tempfile::tempdir()?;
    let bin = fake_git(
        &temp.path().join("bin"),
        "2.50.0",
        "case \"$*\" in *\" fetch \"*) /bin/sleep 30;; esac\nexit 0",
    )?;
    let cache = GitCache::open(temp.path().join("cache"))?;
    let source = source("https://example.invalid/acme/skills", None, None)?;
    let timeout = Duration::from_millis(300);
    let git = fake_fetcher(
        &bin,
        temp.path(),
        GitLimits {
            fetch_timeout: timeout,
            ..GitLimits::STANDARD
        },
    )?;
    let started = Instant::now();
    assert_eq!(
        git.fetch_source(&cache, &source, &AtomicBool::new(false)),
        Err(GitError::Timeout(timeout))
    );
    // `sleep` holds stderr open: returning this soon means the whole group was killed.
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );

    let git = fake_fetcher(&bin, temp.path(), GitLimits::STANDARD)?;
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            cancel.store(true, Ordering::Relaxed);
        });
        git.fetch_source(&cache, &source, &cancel)
    });
    assert_eq!(result, Err(GitError::Cancelled));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The cache
// ---------------------------------------------------------------------------------------------

/// Two concurrent fetches of one URL serialise on the cache lock; fetches of two URLs do not.
#[test]
fn concurrent_fetches_of_one_url_serialise() -> TestResult {
    let temp = tempfile::tempdir()?;
    let log = temp.path().join("log");
    let bin = fake_git(
        &temp.path().join("bin"),
        "2.50.0",
        &format!(
            "case \"$*\" in *\" fetch \"*) echo start >> '{0}'; /bin/sleep 0.4; \
             echo end >> '{0}'; exit 1;; esac\nexit 0",
            log.display()
        ),
    )?;
    let git = fake_fetcher(&bin, temp.path(), GitLimits::STANDARD)?;
    let cache = GitCache::open(temp.path().join("cache"))?;
    let run = |urls: [&str; 2]| -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let _ = fs::remove_file(&log);
        let barrier = Barrier::new(2);
        std::thread::scope(|scope| {
            for url in urls {
                let (git, cache, barrier) = (&git, &cache, &barrier);
                scope.spawn(move || {
                    let source = source(url, None, None)?;
                    barrier.wait();
                    let _ = git.fetch_source(cache, &source, &AtomicBool::new(false));
                    Ok::<(), GitError>(())
                });
            }
        });
        Ok(fs::read_to_string(&log)?
            .lines()
            .map(str::to_owned)
            .collect())
    };
    let same = run([
        "https://example.invalid/acme/skills",
        "https://example.invalid/acme/skills",
    ])?;
    assert_eq!(same, ["start", "end", "start", "end"]);
    // Positive control: two URLs hold two locks, so their fetches overlap.
    let different = run([
        "https://example.invalid/acme/one",
        "https://example.invalid/acme/two",
    ])?;
    assert_eq!(&different[..2], ["start", "start"]);
    Ok(())
}

/// The cache directory is created 0700 and refused when another user could reach it, and its
/// root is always the caller's (a scratch support directory here).
#[test]
fn the_cache_directory_is_private() -> TestResult {
    let temp = tempfile::tempdir()?;
    let support = temp.path().join("support");
    let root = cache_directory(&support);
    assert_eq!(root, support.join("cache").join("git"));
    let cache = GitCache::open(root.clone())?;
    assert_eq!(cache.root(), root);
    assert_eq!(fs::metadata(&root)?.permissions().mode() & 0o777, 0o700);

    let shared = temp.path().join("shared");
    fs::create_dir_all(&shared)?;
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755))?;
    assert!(matches!(
        GitCache::open(shared.clone()),
        Err(GitError::Cache(_))
    ));
    assert_eq!(
        fs::metadata(&shared)?.permissions().mode() & 0o777,
        0o755,
        "never re-permissioned"
    );
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&root, &link)?;
    assert!(matches!(GitCache::open(link), Err(GitError::Cache(_))));
    Ok(())
}

/// Collects until `expected` repositories go or five seconds pass. A git child that another
/// test thread forks holds a copy of a lock file until it execs, so a lock can look held for an
/// instant; collection then rightly leaves that URL for later.
fn collect_expecting(
    cache: &GitCache,
    referenced: &[String],
    max_bytes: u64,
    expected: usize,
) -> Result<usize, GitError> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut collected = 0;
    loop {
        collected += cache.collect(referenced.iter().map(String::as_str), max_bytes)?;
        if collected >= expected || Instant::now() >= deadline {
            return Ok(collected);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Unreferenced URLs are collected; then the least recently used, until the cache fits; a URL
/// being fetched is never collected.
#[test]
fn collection_removes_unreferenced_then_least_recently_used() -> TestResult {
    let Some(fixture) = Fixture::new("collection_removes_unreferenced_then_least_recently_used")?
    else {
        return Ok(());
    };
    fixture.commit("main", &[file("SKILL.md", &"x".repeat(4_096))])?;
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    let cache = fixture.cache()?;
    // Three URLs naming one fixture repository: `file://`, with a trailing slash, and `.`.
    let urls = [
        fixture.url(),
        format!("{}/", fixture.url()),
        format!("file://{}/.", fixture.repository().display()),
    ];
    let never = AtomicBool::new(false);
    for url in &urls {
        git.fetch(&cache, url, None, None, &never)?;
    }
    let repository = |url: &str| {
        cache
            .root()
            .join(format!("{}.git", sha256_hex(url.as_bytes())))
    };
    let lock = |url: &str| {
        cache
            .root()
            .join(format!("{}.lock", sha256_hex(url.as_bytes())))
    };
    let size = cache::directory_bytes(&repository(&urls[0]));

    // Unreferenced: the third URL goes.
    let collected = collect_expecting(&cache, &urls[..2], MAX_CACHE_BYTES, 1)?;
    assert_eq!(collected, 1);
    assert!(!repository(&urls[2]).exists());
    assert!(repository(&urls[0]).exists() && repository(&urls[1]).exists());

    // Over the cap: the least recently used goes first.
    let now = SystemTime::now();
    fs::File::options()
        .write(true)
        .open(lock(&urls[0]))?
        .set_modified(now - Duration::from_secs(3_600))?;
    fs::File::options()
        .write(true)
        .open(lock(&urls[1]))?
        .set_modified(now)?;
    let collected = collect_expecting(&cache, &urls[..2], size + size / 2, 1)?;
    assert_eq!(collected, 1);
    assert!(!repository(&urls[0]).exists(), "the older URL is collected");
    assert!(repository(&urls[1]).exists());

    // A URL being fetched (its lock held) is left alone.
    let held = cache.lock(&urls[1], &never, Duration::from_secs(1))?;
    let collected = cache.collect(std::iter::empty(), 0)?;
    assert_eq!(collected, 0);
    assert!(repository(&urls[1]).exists());
    drop(held);
    assert_eq!(collect_expecting(&cache, &[], 0, 1)?, 1);
    Ok(())
}

/// Production commands refuse the `file` protocol (only `Git::for_tests` can allow it) and run
/// the `ssh` found once, by absolute path, with fixed options; with no `ssh`, nothing runs.
#[test]
fn production_commands_pin_the_file_protocol_and_ssh() -> TestResult {
    let temp = tempfile::tempdir()?;
    let bin = fake_git(&temp.path().join("bin"), "2.50.0", "exit 0")?;
    let arguments = |program: &process::GitProgram| {
        program
            .command(None)
            .get_args()
            .map(|argument| argument.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    let without_ssh = process::GitProgram::locate(
        vec![("PATH".into(), bin.clone().into_os_string())],
        None,
        false,
    )?;
    let listed = arguments(&without_ssh);
    assert!(listed.contains(&"protocol.file.allow=never".to_owned()));
    assert!(!listed.contains(&"protocol.file.allow=always".to_owned()));
    assert!(listed.contains(&"core.sshCommand=/usr/bin/false".to_owned()));

    script(&bin.join("ssh"), "exit 255")?;
    let with_ssh = process::GitProgram::locate(
        vec![("PATH".into(), bin.clone().into_os_string())],
        None,
        false,
    )?;
    let ssh = arguments(&with_ssh)
        .into_iter()
        .find(|argument| argument.starts_with("core.sshCommand="))
        .ok_or("no ssh command")?;
    assert!(
        ssh.starts_with(&format!("core.sshCommand={} ", bin.join("ssh").display())),
        "{ssh}"
    );
    for option in [
        "-o ForwardAgent=no",
        "-o BatchMode=yes",
        "-o ControlMaster=no",
        "-o ControlPath=none",
        "-o PermitLocalCommand=no",
        "-o StrictHostKeyChecking=yes",
    ] {
        assert!(ssh.contains(option), "{option} missing: {ssh}");
    }
    assert!(
        !ssh.contains("IdentityAgent"),
        "the app keeps its ssh agent: {ssh}"
    );
    let listed = arguments(&with_ssh);
    assert!(!listed.contains(&"credential.helper=".to_owned()));
    Ok(())
}

/// An anonymous command (a preview from anything but the app) resets every credential helper
/// and extra header, reads none of the user's or system git configuration, and gives ssh no
/// configuration file, agent, or key, while keeping every hardening setting.
#[test]
fn an_anonymous_command_drops_the_users_authority() -> TestResult {
    let temp = tempfile::tempdir()?;
    let bin = fake_git(&temp.path().join("bin"), "2.50.0", "exit 0")?;
    script(&bin.join("ssh"), "exit 255")?;
    let home = temp.path().join("home");
    let empty_home = temp.path().join("empty-home");
    let program = process::GitProgram::locate(
        vec![
            ("PATH".into(), bin.into_os_string()),
            ("HOME".into(), home.clone().into_os_string()),
        ],
        None,
        false,
    )?
    .anonymous(&empty_home);
    let command = program.command(None);
    let arguments = command
        .get_args()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    for setting in [
        "credential.helper=",
        "http.extraHeader=",
        "http.emptyAuth=false",
        "protocol.allow=never",
        "core.hooksPath=/dev/null",
        "credential.interactive=false",
    ] {
        let index = arguments.iter().position(|argument| argument == setting);
        assert!(
            index.is_some_and(|index| index > 0 && arguments[index - 1] == "-c"),
            "{setting} missing: {arguments:?}"
        );
    }
    let environment = command
        .get_envs()
        .filter_map(|(name, value)| Some((name.to_str()?, value?.to_str()?)))
        .collect::<Vec<_>>();
    assert!(
        environment.contains(&("GIT_CONFIG_GLOBAL", "/dev/null")),
        "{environment:?}"
    );
    assert!(
        environment.contains(&("GIT_CONFIG_NOSYSTEM", "1")),
        "{environment:?}"
    );
    let empty_home_text = empty_home.to_str().ok_or("temp path is not UTF-8")?;
    assert!(
        environment.contains(&("HOME", empty_home_text)),
        "HOME is not the empty folder: {environment:?}"
    );
    let ssh = arguments
        .iter()
        .find(|argument| argument.starts_with("core.sshCommand="))
        .ok_or("no ssh command")?;
    for option in [
        "-F /dev/null",
        "-o IdentityAgent=none",
        "-o IdentitiesOnly=yes",
        "-o IdentityFile=none",
        "-o PubkeyAuthentication=no",
        "-o StrictHostKeyChecking=yes",
        "-o BatchMode=yes",
    ] {
        assert!(ssh.contains(option), "{option} missing: {ssh}");
    }
    // Strict host key checking still reads the user's own known hosts.
    let known_hosts = format!("-o UserKnownHostsFile={}/.ssh/known_hosts", home.display());
    assert!(ssh.contains(&known_hosts), "{known_hosts} missing: {ssh}");
    Ok(())
}

/// An anonymous fetch never reads the user's git configuration: a `url.<x>.insteadOf` rule in
/// it (which could carry a token) rewrites the app's fetch but not an anonymous one, and ssh
/// run anonymously gets no agent or key.
#[test]
fn an_anonymous_fetch_ignores_the_users_git_configuration() -> TestResult {
    let Some(fixture) = Fixture::new("an_anonymous_fetch_ignores_the_users_git_configuration")?
    else {
        return Ok(());
    };
    fixture.commit("main", &[file("SKILL.md", "skill")])?;
    let nowhere = format!("file://{}", fixture.path("nowhere.git").display());
    fs::write(
        fixture.home().join(".gitconfig"),
        format!("[url \"{}\"]\n\tinsteadOf = {nowhere}\n", fixture.url()),
    )?;
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    let cache = fixture.cache()?;
    let never = AtomicBool::new(false);
    // Positive control: the app's fetch follows the user's rewrite to the fixture.
    let rewritten = git.fetch(&cache, &nowhere, None, None, &never)?;
    assert_eq!(paths(&rewritten), [("SKILL.md", false)]);
    let empty_home = fixture.path("empty-home");
    fs::create_dir_all(&empty_home)?;
    let anonymous = git
        .anonymous(&empty_home)
        .fetch(&cache, &nowhere, None, None, &never);
    assert!(
        matches!(anonymous, Err(GitError::RepositoryNotFound { .. })),
        "the user's configuration was read: {anonymous:?}"
    );

    // ssh: the anonymous command offers no agent and no key.
    let recorded = fixture.path("ssh-args");
    let ssh = script(
        &fixture.path("kitling-ssh"),
        &format!("echo \"$@\" >> '{}'\nexit 255", recorded.display()),
    )?;
    let with_ssh = Git::for_tests(fixture.parent(), Some(ssh), true, GitLimits::STANDARD)?;
    let remote = "ssh://git@example.invalid/acme/skills";
    assert!(with_ssh.fetch(&cache, remote, None, None, &never).is_err());
    let app = fs::read_to_string(&recorded)?;
    assert!(app.contains("-o StrictHostKeyChecking=yes"), "{app}");
    assert!(!app.contains("IdentityAgent=none"), "{app}");
    fs::remove_file(&recorded)?;
    assert!(
        with_ssh
            .anonymous(&empty_home)
            .fetch(&cache, remote, None, None, &never)
            .is_err()
    );
    let anonymous = fs::read_to_string(&recorded)?;
    for option in [
        "-o IdentityAgent=none",
        "-o IdentitiesOnly=yes",
        "-o PubkeyAuthentication=no",
        "-o StrictHostKeyChecking=yes",
    ] {
        assert!(anonymous.contains(option), "{option} missing: {anonymous}");
    }
    Ok(())
}

/// The user's own git configuration cannot re-enable a transport through a more specific key
/// and a URL rewrite, run a command through `ext::`, or turn object checks off.
#[test]
#[allow(clippy::too_many_lines)] // Three hostile settings, each with its positive control.
fn hostile_user_config_cannot_reenable_transports_or_disable_checks() -> TestResult {
    let Some(fixture) =
        Fixture::new("hostile_user_config_cannot_reenable_transports_or_disable_checks")?
    else {
        return Ok(());
    };
    fixture.commit("main", &[file("SKILL.md", "skill")])?;
    fixture.commit(
        "dotgit",
        &[file("SKILL.md", "skill"), file(".git/config", "[core]")],
    )?;
    let marker = fixture.path("ext-ran");
    let helper_marker = fixture.path("helper-ran");
    let file_url = "https://example.invalid/acme/file";
    let ext_url = "https://example.invalid/acme/ext";
    let helper_url = "https://example.invalid/acme/helper";
    let helpers = fixture.path("helpers");
    fs::create_dir_all(&helpers)?;
    script(
        &helpers.join("git-remote-evil"),
        &format!("echo ran >> '{}'\nexit 1", helper_marker.display()),
    )?;
    let mut with_helpers = helpers.into_os_string();
    with_helpers.push(":");
    with_helpers.push(search_path());
    fs::write(
        fixture.home().join(".gitconfig"),
        format!(
            "[protocol \"file\"]\n\tallow = always\n\
             [protocol \"ext\"]\n\tallow = always\n\
             [url \"{}\"]\n\tinsteadOf = {file_url}\n\
             [url \"ext::/bin/sh -c echo% ran% >>% {}\"]\n\tinsteadOf = {ext_url}\n\
             [protocol \"evil\"]\n\tallow = always\n\
             [url \"evil::x\"]\n\tinsteadOf = {helper_url}\n\
             [fetch]\n\tfsckObjects = false\n\
             [transfer]\n\tfsckObjects = false\n",
            fixture.url(),
            marker.display()
        ),
    )?;
    // Positive controls: with only the general settings (the first version of this module),
    // the hostile configuration wins.
    let general = |args: &[&str]| -> Result<bool, Box<dyn std::error::Error>> {
        Ok(Command::new(&fixture.git)
            .env_clear()
            .env("PATH", &with_helpers)
            .env("HOME", fixture.home())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.https.allow=always",
                "-c",
                "transfer.fsckObjects=true",
            ])
            .args(args)
            .current_dir(fixture.temp.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success())
    };
    assert!(
        general(&["ls-remote", "--", file_url])?,
        "file:// through insteadOf"
    );
    let _ = general(&["ls-remote", "--", ext_url])?;
    assert!(marker.exists(), "ext:: through insteadOf ran a command");
    fs::remove_file(&marker)?;
    let _ = general(&["ls-remote", "--", helper_url])?;
    assert!(
        helper_marker.exists(),
        "a remote helper allowed by its own protocol key ran"
    );
    fs::remove_file(&helper_marker)?;
    let scratch = fixture.path("scratch.git");
    fixture.plumbing(&["init", "--bare", "--quiet"], Some(&scratch), None)?;
    assert!(
        general(&[
            &format!("--git-dir={}", scratch.display()),
            "-c",
            "protocol.file.allow=always",
            "fetch",
            "--",
            &fixture.url(),
            "+refs/heads/dotgit:refs/x",
        ])?,
        "fetch.fsckObjects=false let a .git folder in"
    );

    // Kitling's command line and environment override each of them.
    let parent = vec![
        ("PATH".into(), with_helpers.clone()),
        ("HOME".into(), fixture.home().into_os_string()),
    ];
    let production = Git::for_tests(parent, None, false, GitLimits::STANDARD)?;
    let cache = fixture.cache()?;
    let never = AtomicBool::new(false);
    let file_fetch = production.fetch_source(&cache, &source(file_url, None, None)?, &never);
    assert!(
        matches!(&file_fetch, Err(GitError::Failed { excerpt }) if excerpt.contains("not allowed")),
        "{file_fetch:?}"
    );
    let ext_fetch = production.fetch_source(&cache, &source(ext_url, None, None)?, &never);
    assert!(ext_fetch.is_err());
    assert!(!marker.exists(), "an ext:: command ran");
    let helper_fetch = production.fetch_source(&cache, &source(helper_url, None, None)?, &never);
    assert!(helper_fetch.is_err());
    assert!(!helper_marker.exists(), "a remote helper ran");
    let fixtures = fixture.fetcher(GitLimits::STANDARD)?;
    let checked = fixture.fetch(&fixtures, &cache, Some("dotgit"), None);
    assert!(
        matches!(&checked, Err(GitError::Failed { excerpt }) if excerpt.contains("fsck")),
        "{checked:?}"
    );
    Ok(())
}

/// A blob named where a commit belongs fails as git says, never as a missing folder.
#[test]
fn a_git_failure_is_classified_not_read_as_a_missing_path() -> TestResult {
    let Some(fixture) = Fixture::new("a_git_failure_is_classified_not_read_as_a_missing_path")?
    else {
        return Ok(());
    };
    fixture.commit("main", &[file("skills/x/SKILL.md", "skill")])?;
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    let cache = fixture.cache()?;
    fixture.fetch(&git, &cache, None, None)?;
    let repository = fixture.cached(&cache);
    let blob = fixture.plumbing(
        &["rev-parse", "refs/kitling/fetch:skills/x/SKILL.md"],
        Some(&repository),
        None,
    )?;
    let result = git.read(
        &repository,
        &CommitId::parse(&blob)?,
        Some(&UpstreamPath::parse("skills/x")?),
        &AtomicBool::new(false),
    );
    assert!(
        matches!(&result, Err(GitError::Failed { excerpt }) if excerpt.contains("not a tree")),
        "{result:?}"
    );
    Ok(())
}

/// A child of git that keeps stderr open after git exits cannot hang the call.
#[test]
fn a_lingering_child_cannot_hang_a_fetch() -> TestResult {
    let temp = tempfile::tempdir()?;
    let bin = fake_git(
        &temp.path().join("bin"),
        "2.50.0",
        "case \"$*\" in *\" fetch \"*) /bin/sleep 30 & echo 'fatal: gone' >&2; exit 1;; \
         esac\nexit 0",
    )?;
    let git = fake_fetcher(&bin, temp.path(), GitLimits::STANDARD)?;
    let cache = GitCache::open(temp.path().join("cache"))?;
    let started = Instant::now();
    let result = git.fetch_source(
        &cache,
        &source("https://example.invalid/acme/skills", None, None)?,
        &AtomicBool::new(false),
    );
    assert!(matches!(result, Err(GitError::Failed { .. })), "{result:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    Ok(())
}

/// The fake-git body that finds `--git-dir` and creates its pack directory as `$pack`.
const FIND_PACK: &str = "for argument in \"$@\"; do case \"$argument\" in --git-dir=*) \
                         repository=\"${argument#--git-dir=}\";; esac; done; \
                         pack=\"$repository/objects/pack\"; /bin/mkdir -p \"$pack\"";

/// A fetch that fails leaves no temporary pack behind.
#[test]
fn a_failed_fetch_leaves_no_temporary_pack() -> TestResult {
    let temp = tempfile::tempdir()?;
    let bin = fake_git(
        &temp.path().join("bin"),
        "2.50.0",
        &format!(
            "case \"$*\" in *\" fetch \"*) {FIND_PACK}; echo partial > \"$pack/tmp_pack_x\"; \
             echo partial > \"$pack/tmp_idx_x\"; exit 1;; esac\nexit 0"
        ),
    )?;
    let git = fake_fetcher(&bin, temp.path(), GitLimits::STANDARD)?;
    let cache = GitCache::open(temp.path().join("cache"))?;
    let url = "https://example.invalid/acme/skills";
    assert!(
        git.fetch_source(&cache, &source(url, None, None)?, &AtomicBool::new(false))
            .is_err()
    );
    let pack = cache::pack_directory(
        &cache
            .root()
            .join(format!("{}.git", sha256_hex(url.as_bytes()))),
    );
    assert!(pack.is_dir(), "the fake fetch ran");
    assert_eq!(pack_files(cache.root()), Vec::<PathBuf>::new());
    Ok(())
}

/// A slow download is killed as soon as it passes the cap, long before it would finish.
#[test]
fn a_slow_download_over_the_cap_is_killed_mid_fetch() -> TestResult {
    let temp = tempfile::tempdir()?;
    // 64 KiB every 50 ms for 30 s: about 0.4 s to pass 512 KiB.
    let bin = fake_git(
        &temp.path().join("bin"),
        "2.50.0",
        &format!(
            "case \"$*\" in *\" fetch \"*) {FIND_PACK}; i=0; while [ $i -lt 600 ]; do \
             /bin/dd if=/dev/zero bs=65536 count=1 2>/dev/null >> \"$pack/tmp_pack_slow\"; \
             /bin/sleep 0.05; i=$((i+1)); done; exit 0;; esac\nexit 0"
        ),
    )?;
    let cap = 512 * 1024;
    let git = fake_fetcher(
        &bin,
        temp.path(),
        GitLimits {
            fetch_bytes: cap,
            ..GitLimits::STANDARD
        },
    )?;
    let cache = GitCache::open(temp.path().join("cache"))?;
    let url = "https://example.invalid/acme/skills";
    let started = Instant::now();
    assert_eq!(
        git.fetch_source(&cache, &source(url, None, None)?, &AtomicBool::new(false)),
        Err(GitError::LimitExceeded(Limit::FetchBytes(cap)))
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(pack_files(cache.root()), Vec::<PathBuf>::new());
    Ok(())
}

/// A lock held past the wait gives up as `Busy`; a lock file that is a link is refused.
#[test]
fn a_held_lock_is_busy_and_a_linked_lock_is_refused() -> TestResult {
    let temp = tempfile::tempdir()?;
    let cache = GitCache::open(temp.path().join("cache"))?;
    let never = AtomicBool::new(false);
    let url = "https://example.invalid/acme/skills";
    let held = cache.lock(url, &never, Duration::from_secs(1))?;
    assert!(matches!(
        cache.lock(url, &never, Duration::from_millis(100)),
        Err(GitError::Busy)
    ));
    drop(held);
    assert!(cache.lock(url, &never, Duration::from_millis(100)).is_ok());

    let linked = "https://example.invalid/acme/linked";
    let target = temp.path().join("elsewhere");
    fs::write(&target, "")?;
    std::os::unix::fs::symlink(
        &target,
        cache
            .root()
            .join(format!("{}.lock", sha256_hex(linked.as_bytes()))),
    )?;
    assert!(matches!(
        cache.lock(linked, &never, Duration::from_millis(100)),
        Err(GitError::Cache(_))
    ));
    Ok(())
}

/// A full commit the remote answers with another commit is refused.
#[test]
fn a_full_commit_answered_with_another_commit_is_refused() -> TestResult {
    let temp = tempfile::tempdir()?;
    let other = "b".repeat(40);
    let bin = fake_git(
        &temp.path().join("bin"),
        "2.50.0",
        &format!("case \"$*\" in *\" rev-parse \"*) echo {other};; esac\nexit 0"),
    )?;
    let git = fake_fetcher(&bin, temp.path(), GitLimits::STANDARD)?;
    let cache = GitCache::open(temp.path().join("cache"))?;
    let requested = "a".repeat(40);
    let result = git.fetch_source(
        &cache,
        &source(
            "https://example.invalid/acme/skills",
            Some(&requested),
            None,
        )?,
        &AtomicBool::new(false),
    );
    assert!(
        matches!(
            &result,
            Err(GitError::ReferenceNotFound { excerpt }) if excerpt.contains("another")
        ),
        "{result:?}"
    );
    Ok(())
}

/// A failed fetch never heals: with the remote gone, an update check fails but the cache stays,
/// a cached pin still reads, and an uncached pin fails without removing what was cached.
#[test]
fn an_offline_fetch_keeps_the_cache_and_its_pins() -> TestResult {
    let Some(fixture) = Fixture::new("an_offline_fetch_keeps_the_cache_and_its_pins")? else {
        return Ok(());
    };
    fixture.commit("main", &[file("skills/x/SKILL.md", "cached")])?;
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    let cache = fixture.cache()?;
    let fetched = fixture.fetch(&git, &cache, None, Some("skills/x"))?;
    let pin = fetched.snapshot.pin();
    let path = UpstreamPath::parse("skills/x")?;
    let never = AtomicBool::new(false);
    let read_pin =
        |pin: &UpstreamPin| git.read_pinned(&cache, &fixture.url(), Some(&path), pin, &never);

    fs::rename(fixture.repository(), fixture.path("gone.git"))?;
    let check = fixture.fetch(&git, &cache, None, Some("skills/x"));
    assert!(
        matches!(check, Err(GitError::RepositoryNotFound { .. })),
        "{check:?}"
    );
    assert!(
        fixture.cached(&cache).join("HEAD").is_file(),
        "the cache repository is kept"
    );
    assert_eq!(read_pin(&pin)?.snapshot, fetched.snapshot);

    let uncached = UpstreamPin {
        commit: CommitId::parse(&"c".repeat(40))?,
        upstream_digest: pin.upstream_digest.clone(),
    };
    assert!(read_pin(&uncached).is_err());
    assert_eq!(
        read_pin(&pin)?.snapshot,
        fetched.snapshot,
        "the cached commit survives a failed fetch of another"
    );
    assert_eq!(
        pack_files(cache.root())
            .iter()
            .filter(|pack| {
                pack.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("tmp_"))
            })
            .count(),
        0
    );
    Ok(())
}

/// A full commit the cache already holds reads without a fetch: with the remote gone, the commit
/// a moment ago fetched at `HEAD` still reads, while a commit the cache lacks still fetches (and
/// fails offline).
#[test]
fn a_cached_commit_reads_without_a_fetch() -> TestResult {
    let Some(fixture) = Fixture::new("a_cached_commit_reads_without_a_fetch")? else {
        return Ok(());
    };
    let commit = fixture.commit("main", &[file("skills/x/SKILL.md", "cached")])?;
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    let cache = fixture.cache()?;
    let fetched = fixture.fetch(&git, &cache, None, Some("skills/x"))?;

    fs::rename(fixture.repository(), fixture.path("gone.git"))?;
    let again = fixture.fetch(&git, &cache, Some(&commit), Some("skills/x"))?;
    assert_eq!(again.snapshot, fetched.snapshot);
    let uncached = fixture.fetch(&git, &cache, Some(&"c".repeat(40)), Some("skills/x"));
    assert!(
        matches!(uncached, Err(GitError::RepositoryNotFound { .. })),
        "{uncached:?}"
    );
    Ok(())
}

/// A fetch reports the bytes it received as it goes, read from the pack directory the byte cap
/// watches; a second fetch of what the cache holds reports only what it added.
#[test]
fn a_fetch_reports_the_bytes_it_received() -> TestResult {
    let Some(fixture) = Fixture::new("a_fetch_reports_the_bytes_it_received")? else {
        return Ok(());
    };
    fixture.commit("main", &[file("SKILL.md", &"x".repeat(4_096))])?;
    let git = fixture.fetcher(GitLimits::STANDARD)?;
    let cache = fixture.cache()?;
    let never = AtomicBool::new(false);
    let progress = std::sync::atomic::AtomicU64::new(0);
    git.fetch_with_progress(&cache, &fixture.url(), None, None, &never, Some(&progress))?;
    assert!(progress.load(Ordering::Relaxed) > 0, "the pack arrived");
    let again = std::sync::atomic::AtomicU64::new(u64::MAX);
    git.fetch_with_progress(&cache, &fixture.url(), None, None, &never, Some(&again))?;
    assert!(
        again.load(Ordering::Relaxed) < progress.load(Ordering::Relaxed),
        "only new bytes count"
    );
    Ok(())
}

/// A running local server: its port, the `Authorization` header of each request it answered,
/// and its thread.
type ChallengingServer = (
    u16,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    std::thread::JoinHandle<()>,
);

/// A local HTTP server that answers every request `401` with a Basic challenge and records each
/// request's `Authorization` header (empty when none). It stops when `stop` is set.
fn challenging_server(
    stop: std::sync::Arc<AtomicBool>,
) -> Result<ChallengingServer, Box<dyn std::error::Error>> {
    use std::io::{BufRead as _, BufReader};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = std::sync::Arc::clone(&seen);
    let server = std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let Ok((stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let Ok(reader) = stream.try_clone() else {
                continue;
            };
            let mut authorization = String::new();
            for line in BufReader::new(reader).lines() {
                let Ok(line) = line else { break };
                if line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("authorization")
                {
                    value.trim().clone_into(&mut authorization);
                }
            }
            recorded
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(authorization);
            let mut stream = stream;
            let _ = stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"fixture\"\r\n\
                  Content-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    Ok((port, seen, server))
}

/// An anonymous preview sends none of the user's `~/.netrc` credentials after a `401` (its
/// `HOME` is an empty private folder), while the app's own fetch from the same `HOME` does.
#[test]
fn an_anonymous_preview_sends_no_netrc_credentials() -> TestResult {
    let Some(fixture) = Fixture::new("an_anonymous_preview_sends_no_netrc_credentials")? else {
        return Ok(());
    };
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (port, seen, server) = challenging_server(std::sync::Arc::clone(&stop))?;
    let netrc = fixture.home().join(".netrc");
    fs::write(
        &netrc,
        "machine 127.0.0.1 login fixture password secret-token\n",
    )?;
    fs::set_permissions(&netrc, fs::Permissions::from_mode(0o600))?;
    let git = fixture.fetcher(GitLimits::STANDARD)?.allowing_http();
    let sources = sources::GitSources::for_tests(git, fixture.path("cache"));
    let url = "https://example.com/acme/skills";
    sources.serve(url, format!("http://127.0.0.1:{port}/acme/skills"));
    let source = ProposedSource::parse(url, None, None)?;
    let never = AtomicBool::new(false);
    let agent = engine::operation::Actor::agent("codex")?;
    let take = || {
        std::mem::take(
            &mut *seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    };

    let anonymous = sources.fetch(&source, sources::Caller::previewing(&agent, &never));
    let anonymous_requests = take();
    let app = sources.fetch(&source, sources::Caller::app(&never));
    let app_requests = take();
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();

    assert!(anonymous.is_err(), "{anonymous:?}");
    assert!(
        !anonymous_requests.is_empty(),
        "git never reached the server"
    );
    assert!(
        anonymous_requests.iter().all(String::is_empty),
        "an anonymous preview sent credentials: {anonymous_requests:?}"
    );
    // Positive control: the app's fetch from the same HOME sends the netrc login.
    assert!(app.is_err(), "{app:?}");
    assert!(
        app_requests
            .iter()
            .any(|authorization| authorization.starts_with("Basic ")),
        "the app's fetch sent no netrc credentials: {app_requests:?}"
    );
    Ok(())
}

/// The command line and agents fetch under a shorter timeout than the app, so a slow remote
/// they chose cannot hold the one fetch slot for the app's full minute; the app keeps `git`'s
/// own limit.
#[test]
fn a_caller_other_than_the_app_fetches_under_a_shorter_timeout() -> TestResult {
    use sources::{CALLER_FETCH_TIMEOUT, Caller};
    let never = AtomicBool::new(false);
    let agent = engine::operation::Actor::agent("codex")?;
    let cli = engine::operation::Actor::cli("terminal")?;
    let app = engine::operation::Actor::app();
    for caller in [
        Caller::of(&agent, &never),
        Caller::of(&cli, &never),
        Caller::previewing(&agent, &never),
        Caller::previewing(&cli, &never),
    ] {
        assert_eq!(caller.fetch_timeout, Some(CALLER_FETCH_TIMEOUT));
    }
    assert!(CALLER_FETCH_TIMEOUT < GitLimits::STANDARD.fetch_timeout);
    assert_eq!(Caller::of(&app, &never).fetch_timeout, None);
    assert_eq!(Caller::previewing(&app, &never).fetch_timeout, None);
    assert_eq!(Caller::app(&never).fetch_timeout, None);

    // The caller's timeout bounds a real fetch.
    let temp = tempfile::tempdir()?;
    let bin = fake_git(
        &temp.path().join("bin"),
        "2.50.0",
        "case \"$*\" in *\" fetch \"*) /bin/sleep 30;; esac\nexit 0",
    )?;
    let git = fake_fetcher(&bin, temp.path(), GitLimits::STANDARD)?;
    let sources = sources::GitSources::for_tests(git, temp.path().join("cache"));
    let timeout = Duration::from_millis(300);
    let started = Instant::now();
    let fetched = sources.fetch(
        &source("https://example.invalid/acme/skills", None, None)?,
        Caller {
            fetch_timeout: Some(timeout),
            ..Caller::of(&agent, &never)
        },
    );
    assert_eq!(fetched, Err(GitError::Timeout(timeout)));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    Ok(())
}

/// A reader that stops early can close the pipe before its kill lands, so the command dies of
/// SIGPIPE instead. Its reason still stands: a too-large marketplace must say so, or its catalog
/// is never looked for.
#[test]
fn a_reader_that_stops_early_keeps_its_error_when_the_pipe_kills_the_command() {
    let cancel = AtomicBool::new(false);
    let mut command = Command::new("yes");
    command.stdout(Stdio::piped());
    let limit = Limit::TreeEntries(1);
    let result: Result<(), GitError> = read_with(&mut command, &cancel, |child| {
        drop(child.stdout.take());
        // Long enough for `yes` to write into the closed pipe and die.
        std::thread::sleep(Duration::from_millis(200));
        Err(GitError::LimitExceeded(limit))
    });
    assert!(
        matches!(result, Err(GitError::LimitExceeded(found)) if found == limit),
        "{result:?}"
    );
}
