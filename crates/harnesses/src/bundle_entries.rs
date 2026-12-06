//! Entry checks shared by every bundle reader: a folder on disk today, a git tree later.
//!
//! A reader walks its tree and asks [`EntryChecks::admit`] about each entry before reading any
//! bytes. The checks are the same whatever the tree came from: names must be UTF-8 and plain,
//! two names may not land on one file of a case- and normalisation-insensitive disk (APFS), only
//! regular files and directories are read, and the file-count and byte limits hold.

use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization as _;

pub const MAX_BUNDLE_FILES: usize = 1_000;
pub const MAX_BUNDLE_FILE_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_BUNDLE_TOTAL_BYTES: u64 = 50 * 1024 * 1024;

/// Version-control folders: never part of a bundle (a `.git/config` can hold a token).
const VERSION_CONTROL_FOLDERS: [&str; 3] = [".git", ".hg", ".svn"];

#[must_use]
pub fn is_version_control(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| VERSION_CONTROL_FOLDERS.contains(&collision_key(name).as_str()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BundleLimits {
    pub file_bytes: u64,
    pub total_bytes: u64,
    pub files: usize,
}

impl BundleLimits {
    pub const STANDARD: Self = Self {
        file_bytes: MAX_BUNDLE_FILE_BYTES,
        total_bytes: MAX_BUNDLE_TOTAL_BYTES,
        files: MAX_BUNDLE_FILES,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    File {
        executable: bool,
        size: u64,
    },
    Directory,
    /// A symbolic link; never followed.
    Symlink,
    Special,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryDecision {
    Read,
    Descend,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkippedEntry {
    pub path: String,
    pub reason: SkipReason,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BundleRefusal {
    #[error("a file name is not valid UTF-8")]
    NonUtf8Name,
    #[error("a file name is unsafe: {0}")]
    UnsafeName(String),
    #[error("two files would be one file on this disk: {first} and {second}")]
    PathsCollide { first: String, second: String },
    #[error("the bundle has more than {0} files")]
    TooManyFiles(usize),
    #[error("the bundle is larger than {0} bytes")]
    TooLarge(u64),
    #[error("a folder looks like a git repository: {0}")]
    RepositoryShaped(String),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EntryOptions {
    pub skip_version_control: bool,
}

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

    pub fn record_skip(&mut self, path: &str, reason: SkipReason) {
        self.skipped.push(SkippedEntry {
            path: path.to_owned(),
            reason,
        });
    }

    #[must_use]
    pub fn skipped(&self) -> &[SkippedEntry] {
        &self.skipped
    }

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
    use proptest::prelude::*;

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
        assert_eq!(
            checks.admit("docs", EntryKind::Directory),
            Err(BundleRefusal::PathsCollide {
                first: "Docs".to_owned(),
                second: "docs".to_owned(),
            })
        );
    }

    /// Names one disk folds together, among others it keeps apart.
    fn folding_names() -> impl Strategy<Value = String> {
        let letters = vec![
            "a", "A", "s", "S", "\u{17F}", "\u{e9}", "e\u{301}", "fi", "\u{FB01}", "\u{3C2}",
            "\u{3C3}", "\u{3A3}",
        ];
        proptest::collection::vec(proptest::sample::select(letters), 1..3)
            .prop_map(|letters| letters.concat())
    }

    proptest! {
        #[test]
        fn admitted_entries_never_fold_together_or_pass_the_limits(
            entries in proptest::collection::vec(
                (folding_names(), proptest::option::of(0..8_u64)),
                0..12,
            ),
            files in 0..10_usize,
            total_bytes in 0..30_u64,
            more_files in 0..4_usize,
            more_bytes in 0..10_u64,
        ) {
            let limits = BundleLimits { file_bytes: 6, total_bytes, files };
            // The entries admitted before the first refusal, and the refusal.
            let admit = |limits: BundleLimits| {
                let mut checks = EntryChecks::new(limits, EntryOptions::default());
                let mut admitted = Vec::new();
                for (name, size) in &entries {
                    match checks.admit(name, size.map_or(EntryKind::Directory, file)) {
                        Ok(decision) => admitted.push((name, *size, decision)),
                        Err(refusal) => return (admitted, Some((name, refusal))),
                    }
                }
                (admitted, None)
            };
            let (admitted, refusal) = admit(limits);

            let mut folded = HashMap::new();
            for (name, ..) in &admitted {
                let first = folded.entry(collision_key(name)).or_insert(*name);
                prop_assert_eq!(*first, *name);
            }
            let read: u64 = admitted
                .iter()
                .filter(|(.., decision)| *decision == EntryDecision::Read)
                .filter_map(|(_, size, _)| *size)
                .sum();
            prop_assert!(read <= total_bytes);
            prop_assert!(admitted.iter().filter(|(_, size, _)| size.is_some()).count() <= files);
            if let Some((name, BundleRefusal::PathsCollide { first, second })) = &refusal {
                prop_assert_eq!(*name, second);
                prop_assert_eq!(folded.get(&collision_key(second)), Some(&first));
            }

            let (admitted_with_more, _) = admit(BundleLimits {
                file_bytes: 6,
                total_bytes: total_bytes + more_bytes,
                files: files + more_files,
            });
            prop_assert!(admitted_with_more.starts_with(&admitted), "raising a limit refused more");
        }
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
