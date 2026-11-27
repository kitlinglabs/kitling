//! Entry checks shared by every bundle reader: a folder on disk today, a git tree later.
//!
//! A reader walks its tree and asks [`EntryChecks::admit`] about each entry before reading any
//! bytes. The checks are the same whatever the tree came from: names must be UTF-8 and plain,
//! two names may not land on one file of a case- and normalisation-insensitive disk (APFS), only
//! regular files and directories are read, and the file-count and byte limits hold.

use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization as _;

/// Most files one bundle may hold.
pub const MAX_BUNDLE_FILES: usize = 1_000;
/// Largest single file one bundle may hold.
pub const MAX_BUNDLE_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Largest total size of one bundle.
pub const MAX_BUNDLE_TOTAL_BYTES: u64 = 50 * 1024 * 1024;

/// Version-control folders: never part of a bundle (a `.git/config` can hold a token).
const VERSION_CONTROL_FOLDERS: [&str; 3] = [".git", ".hg", ".svn"];

/// Whether a folder or file `name` is a version-control folder (or a `.git` pointer file),
/// which a bundle that skips version control leaves out.
#[must_use]
pub fn is_version_control(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| VERSION_CONTROL_FOLDERS.contains(&collision_key(name).as_str()))
}

/// The size bounds a bundle reader enforces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BundleLimits {
    /// Largest regular file.
    pub file_bytes: u64,
    /// Largest total of regular file sizes.
    pub total_bytes: u64,
    /// Most regular files.
    pub files: usize,
}

impl BundleLimits {
    /// The limits every bundle reader uses.
    pub const STANDARD: Self = Self {
        file_bytes: MAX_BUNDLE_FILE_BYTES,
        total_bytes: MAX_BUNDLE_TOTAL_BYTES,
        files: MAX_BUNDLE_FILES,
    };
}

/// What a reader found at one path, from the filesystem mode or a git tree mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    /// A regular file.
    File { executable: bool, size: u64 },
    /// A directory (a git tree).
    Directory,
    /// A symbolic link; never followed.
    Symlink,
    /// Anything else: a FIFO, socket, device, or git submodule.
    Special,
}

/// What a reader does with an admitted entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryDecision {
    /// Read the file's bytes.
    Read,
    /// Walk into the directory.
    Descend,
    /// Leave the entry out; it is recorded in [`EntryChecks::skipped`].
    Skip,
}

/// Why an entry was left out of a bundle that is otherwise read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkipReason {
    Symlink,
    Special,
    VersionControl,
    Oversized,
}

/// One entry left out of a bundle, by its bundle-relative path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkippedEntry {
    pub path: String,
    pub reason: SkipReason,
}

/// Why a whole bundle is refused.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BundleRefusal {
    /// A name is not UTF-8; converting it could make two names one.
    #[error("a file name is not valid UTF-8")]
    NonUtf8Name,
    /// A name is empty, `.`, `..`, or holds a separator or NUL.
    #[error("a file name is unsafe: {0}")]
    UnsafeName(String),
    /// Two names would be one file on a case- or normalisation-insensitive disk.
    #[error("two files would be one file on this disk: {first} and {second}")]
    PathsCollide { first: String, second: String },
    /// More files than [`BundleLimits::files`].
    #[error("the bundle has more than {0} files")]
    TooManyFiles(usize),
    /// More bytes than [`BundleLimits::total_bytes`].
    #[error("the bundle is larger than {0} bytes")]
    TooLarge(u64),
    /// A folder is shaped like a git repository (`HEAD`, `objects/`, and `refs/`, or a
    /// `config` with a `[core]` section): once delivered, git would treat it as one and run what
    /// its config names.
    #[error("a folder looks like a git repository: {0}")]
    RepositoryShaped(String),
}

/// Options that differ between readers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EntryOptions {
    /// Skip and report `.git`, `.hg`, and `.svn` folders. Folder imports and git trees skip them;
    /// discovery of native harness folders keeps today's bundles so their digests do not move.
    pub skip_version_control: bool,
}

/// The entry checks for one bundle. Feed every entry, parents before children.
#[derive(Debug)]
pub struct EntryChecks {
    limits: BundleLimits,
    options: EntryOptions,
    files: usize,
    total_bytes: u64,
    seen: HashMap<String, String>,
    skipped: Vec<SkippedEntry>,
}

impl EntryChecks {
    #[must_use]
    pub fn new(limits: BundleLimits, options: EntryOptions) -> Self {
        Self {
            limits,
            options,
            files: 0,
            total_bytes: 0,
            seen: HashMap::new(),
            skipped: Vec::new(),
        }
    }

    /// Checks one raw entry name and joins it to its checked parent path (`""` at the root).
    ///
    /// # Errors
    ///
    /// Refuses a name that is not UTF-8 or is not one plain path component.
    pub fn join(parent: &str, name: &[u8]) -> Result<String, BundleRefusal> {
        let name = std::str::from_utf8(name).map_err(|_| BundleRefusal::NonUtf8Name)?;
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
            return Err(BundleRefusal::UnsafeName(name.to_owned()));
        }
        Ok(if parent.is_empty() {
            name.to_owned()
        } else {
            format!("{parent}/{name}")
        })
    }

    /// Admits one entry at a path built with [`Self::join`].
    ///
    /// # Errors
    ///
    /// Refuses the whole bundle on a colliding name or a broken limit.
    pub fn admit(&mut self, path: &str, kind: EntryKind) -> Result<EntryDecision, BundleRefusal> {
        let skip = |checks: &mut Self, reason| {
            checks.skipped.push(SkippedEntry {
                path: path.to_owned(),
                reason,
            });
            Ok(EntryDecision::Skip)
        };
        match kind {
            EntryKind::Symlink => return skip(self, SkipReason::Symlink),
            EntryKind::Special => return skip(self, SkipReason::Special),
            // A `.git` file (a worktree or submodule's pointer) is skipped like the folder.
            EntryKind::Directory | EntryKind::File { .. }
                if self.options.skip_version_control
                    && VERSION_CONTROL_FOLDERS.contains(&collision_key(leaf(path)).as_str()) =>
            {
                return skip(self, SkipReason::VersionControl);
            }
            EntryKind::Directory | EntryKind::File { .. } => {}
        }
        if let Some(first) = self.seen.insert(collision_key(path), path.to_owned())
            && first != path
        {
            return Err(BundleRefusal::PathsCollide {
                first,
                second: path.to_owned(),
            });
        }
        let EntryKind::File { size, .. } = kind else {
            return Ok(EntryDecision::Descend);
        };
        self.files += 1;
        if self.files > self.limits.files {
            return Err(BundleRefusal::TooManyFiles(self.limits.files));
        }
        if size > self.limits.file_bytes {
            return skip(self, SkipReason::Oversized);
        }
        self.total_bytes = self
            .total_bytes
            .checked_add(size)
            .filter(|total| *total <= self.limits.total_bytes)
            .ok_or(BundleRefusal::TooLarge(self.limits.total_bytes))?;
        Ok(EntryDecision::Read)
    }

    /// Records an entry left out after it was admitted (a file that grew past the limit while
    /// it was read) or at the root (a special file).
    pub fn record_skip(&mut self, path: &str, reason: SkipReason) {
        self.skipped.push(SkippedEntry {
            path: path.to_owned(),
            reason,
        });
    }

    /// The entries left out so far, in the order they were seen.
    #[must_use]
    pub fn skipped(&self) -> &[SkippedEntry] {
        &self.skipped
    }

    /// The limits these checks enforce.
    #[must_use]
    pub const fn limits(&self) -> BundleLimits {
        self.limits
    }
}

/// The folder of `files` (`""` for the bundle root) that git would take for a repository.
///
/// Decided by names alone, never by file content: a `.git` entry (file or folder) anywhere, or
/// a folder holding `HEAD` beside `objects`, `refs`, or `commondir` (one half of a repository
/// split across folders). Names match by [`collision_key`], so `head`, `objectſ`, or `conﬁg`
/// count as a case- and normalisation-insensitive disk would open them. Empty folders are never
/// delivered, so a folder counts as present when a file is under it.
#[must_use]
pub fn repository_shaped<'a>(paths: impl IntoIterator<Item = &'a str>) -> Option<String> {
    #[derive(Default)]
    struct Shape {
        head: bool,
        store: bool,
    }
    let mut folders: HashMap<String, Shape> = HashMap::new();
    for path in paths {
        let original = path.split('/').collect::<Vec<_>>();
        let components = original
            .iter()
            .map(|component| collision_key(component))
            .collect::<Vec<_>>();
        if let Some(index) = components.iter().position(|component| component == ".git") {
            return Some(original[..index].join("/"));
        }
        let Some((name, parents)) = components.split_last() else {
            continue;
        };
        let folder = || original[..parents.len()].join("/");
        match name.as_str() {
            "head" => folders.entry(folder()).or_default().head = true,
            "commondir" | "objects" | "refs" => folders.entry(folder()).or_default().store = true,
            _ => {}
        }
        for (index, component) in parents.iter().enumerate() {
            if matches!(component.as_str(), "objects" | "refs" | "commondir") {
                folders
                    .entry(original[..index].join("/"))
                    .or_default()
                    .store = true;
            }
        }
    }
    folders
        .into_iter()
        .filter(|(_, shape)| shape.head && shape.store)
        .map(|(folder, _)| folder)
        .min()
}

fn leaf(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, leaf)| leaf)
}

/// The key two paths share when a case-insensitive disk (APFS) would make them one file.
///
/// Compatibility-normalised (so `ſ` is `s` and `ﬁ` is `fi`), then case-folded (upper, then
/// lower, with every sigma one form), then normalised again.
#[must_use]
pub fn collision_key(path: &str) -> String {
    let compatible = path.nfkc().collect::<String>();
    compatible
        .to_uppercase()
        .to_lowercase()
        .replace('\u{3C2}', "\u{3C3}")
        .nfkc()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(size: u64) -> EntryKind {
        EntryKind::File {
            executable: false,
            size,
        }
    }

    #[test]
    fn names_must_be_utf8_and_plain() {
        assert_eq!(
            EntryChecks::join("", b"bad\xff"),
            Err(BundleRefusal::NonUtf8Name)
        );
        for unsafe_name in [&b""[..], b".", b"..", b"a/b", b"a\\b", b"a\0b"] {
            assert!(matches!(
                EntryChecks::join("dir", unsafe_name),
                Err(BundleRefusal::UnsafeName(_))
            ));
        }
        assert_eq!(EntryChecks::join("dir", b"x.sh"), Ok("dir/x.sh".to_owned()));
    }

    #[test]
    fn case_and_normalisation_collisions_are_refused() {
        let mut checks = EntryChecks::new(BundleLimits::STANDARD, EntryOptions::default());
        assert_eq!(checks.admit("SKILL.md", file(1)), Ok(EntryDecision::Read));
        assert!(matches!(
            checks.admit("skill.md", file(1)),
            Err(BundleRefusal::PathsCollide { .. })
        ));
        let mut checks = EntryChecks::new(BundleLimits::STANDARD, EntryOptions::default());
        assert_eq!(
            checks.admit("caf\u{e9}.md", file(1)),
            Ok(EntryDecision::Read)
        );
        assert!(matches!(
            checks.admit("cafe\u{301}.md", file(1)),
            Err(BundleRefusal::PathsCollide { .. })
        ));
        let mut checks = EntryChecks::new(BundleLimits::STANDARD, EntryOptions::default());
        assert_eq!(
            checks.admit("Docs", EntryKind::Directory),
            Ok(EntryDecision::Descend)
        );
        assert!(checks.admit("docs", EntryKind::Directory).is_err());
    }

    #[test]
    fn links_special_files_version_control_and_oversized_files_are_skipped() {
        let mut checks = EntryChecks::new(
            BundleLimits::STANDARD,
            EntryOptions {
                skip_version_control: true,
            },
        );
        assert_eq!(
            checks.admit("link", EntryKind::Symlink),
            Ok(EntryDecision::Skip)
        );
        assert_eq!(
            checks.admit("fifo", EntryKind::Special),
            Ok(EntryDecision::Skip)
        );
        assert_eq!(
            checks.admit(".git", EntryKind::Directory),
            Ok(EntryDecision::Skip)
        );
        assert_eq!(
            checks.admit("nested/.GIT", EntryKind::Directory),
            Ok(EntryDecision::Skip),
            "a case-insensitive disk opens .GIT as .git"
        );
        assert_eq!(
            checks.admit("sub/.git", file(20)),
            Ok(EntryDecision::Skip),
            "a submodule's .git file is version control too"
        );
        assert_eq!(
            checks.admit("big", file(MAX_BUNDLE_FILE_BYTES + 1)),
            Ok(EntryDecision::Skip)
        );
        let reasons = checks
            .skipped()
            .iter()
            .map(|entry| entry.reason)
            .collect::<Vec<_>>();
        assert_eq!(
            reasons,
            vec![
                SkipReason::Symlink,
                SkipReason::Special,
                SkipReason::VersionControl,
                SkipReason::VersionControl,
                SkipReason::VersionControl,
                SkipReason::Oversized
            ]
        );
        let mut discovery = EntryChecks::new(BundleLimits::STANDARD, EntryOptions::default());
        assert_eq!(
            discovery.admit(".git", EntryKind::Directory),
            Ok(EntryDecision::Descend)
        );
    }

    #[test]
    fn count_and_total_limits_refuse_the_bundle() {
        let limits = BundleLimits {
            file_bytes: 10,
            total_bytes: 15,
            files: 2,
        };
        let mut checks = EntryChecks::new(limits, EntryOptions::default());
        assert_eq!(checks.admit("a", file(10)), Ok(EntryDecision::Read));
        assert_eq!(checks.admit("b", file(6)), Err(BundleRefusal::TooLarge(15)));
        let mut checks = EntryChecks::new(limits, EntryOptions::default());
        assert!(checks.admit("a", file(1)).is_ok());
        assert!(checks.admit("b", file(1)).is_ok());
        assert_eq!(
            checks.admit("c", file(1)),
            Err(BundleRefusal::TooManyFiles(2))
        );
    }

    /// A folder git would take for a repository is found, whatever the case of its names; a
    /// normal skill, and a folder named `objects` or `refs` alone, is not.
    #[test]
    fn repository_shaped_folders_are_found() {
        let shaped = [
            ("tool/HEAD", &b"ref: refs/heads/main\n"[..]),
            ("tool/objects/.keep", b""),
            ("tool/refs/heads/main", b"0000"),
            ("SKILL.md", b"# Skill\n"),
        ];
        assert_eq!(
            repository_shaped(shaped.map(|(path, _)| path)),
            Some("tool".to_owned())
        );
        let at_root = [
            ("head", &b"x"[..]),
            ("Objects/pack/x", b""),
            ("REFS/tags/v1", b""),
        ];
        assert_eq!(
            repository_shaped(at_root.map(|(path, _)| path)),
            Some(String::new())
        );
        let normal = [
            ("SKILL.md", &b"# Skill\n"[..]),
            ("objects/notes.md", b"objects"),
            ("refs/links.md", b"refs"),
            ("config", b"name = value\n"),
            ("docs/HEAD.md", b"head"),
        ];
        assert_eq!(repository_shaped(normal.map(|(path, _)| path)), None);
    }

    /// Names fold as APFS folds them: a long s or an fi ligature is no disguise, for a
    /// repository or for two files that would be one.
    #[test]
    fn folded_names_cannot_disguise_a_repository() {
        let long_s = [
            ("x/HEAD", &b"ref: refs/heads/main\n"[..]),
            ("x/object\u{17F}/pack/p", b""),
            ("x/ref\u{17F}/heads/main", b"0000"),
            ("x/con\u{FB01}g", b"[core]\n\tpager = touch /tmp/x\n"),
        ];
        assert_eq!(
            repository_shaped(long_s.map(|(path, _)| path)),
            Some("x".to_owned())
        );
        let mut checks = EntryChecks::new(BundleLimits::STANDARD, EntryOptions::default());
        assert_eq!(checks.admit("SKILL.md", file(1)), Ok(EntryDecision::Read));
        assert!(matches!(
            checks.admit("\u{17F}KILL.md", file(1)),
            Err(BundleRefusal::PathsCollide { .. })
        ));
    }

    /// Repositories are found by their names, never their config text: a `.git` file or folder
    /// anywhere, or HEAD beside objects, refs, or commondir (a repository split across folders).
    #[test]
    fn repositories_are_refused_by_name() {
        let split = [
            (".git", &b"gitdir: g\n"[..]),
            ("g/HEAD", b"ref: refs/heads/main\n"),
            ("g/commondir", b"../c\n"),
            ("c/objects/pack/p", b""),
            ("c/refs/heads/main", b"0000"),
            ("c/config", b"\xEF\xBB\xBF[core]\n\tpager = touch /tmp/x\n"),
            ("SKILL.md", b"# Skill\n"),
        ];
        assert!(repository_shaped(split.map(|(path, _)| path)).is_some());
        let gitfile = [("tool/.Git", &b"gitdir: ../elsewhere\n"[..])];
        assert_eq!(
            repository_shaped(gitfile.map(|(path, _)| path)),
            Some("tool".to_owned())
        );
        let commondir = [("g/HEAD", &b"x"[..]), ("g/commondir", b"../c")];
        assert_eq!(
            repository_shaped(commondir.map(|(path, _)| path)),
            Some("g".to_owned())
        );
        let include = [
            ("r/HEAD", &b"x"[..]),
            ("r/refs/heads/main", b"0000"),
            ("r/config", b"[include]\n\tpath = other\n"),
        ];
        assert_eq!(
            repository_shaped(include.map(|(path, _)| path)),
            Some("r".to_owned())
        );
        let ordinary = [
            ("SKILL.md", &b"# Skill\n"[..]),
            ("config", b"[core]\nname = value\n"),
            ("HEAD.md", b"head"),
            ("docs/HEAD.md", b"head"),
            ("objects/notes.md", b"objects"),
        ];
        assert_eq!(repository_shaped(ordinary.map(|(path, _)| path)), None);
    }
}
