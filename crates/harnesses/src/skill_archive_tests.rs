use super::*;
use crate::bundle_entries::BundleLimits;
use crate::folder_import::read_folder;
use std::os::unix::fs::PermissionsExt as _;
use zip::write::SimpleFileOptions;

const SKILL: &[u8] = b"---\nname: Code Review\ndescription: Reviews code.\n---\nReview it.\n";

enum Entry<'a> {
    File(&'a str, &'a [u8], u32),
    Dir(&'a str),
    Link(&'a str, &'a str),
}

/// Writes a zip of `entries` to `<dir>/<name>`.
fn zip_of(dir: &Path, name: &str, entries: &[Entry<'_>]) -> PathBuf {
    let path = dir.join(name);
    let file = std::fs::File::create(&path).unwrap_or_else(|error| panic!("{error}"));
    let mut zip = zip::ZipWriter::new(file);
    for entry in entries {
        let written = match entry {
            Entry::File(name, content, mode) => zip
                .start_file(*name, SimpleFileOptions::default().unix_permissions(*mode))
                .and_then(|()| zip.write_all(content).map_err(Into::into)),
            Entry::Dir(name) => zip.add_directory(*name, SimpleFileOptions::default()),
            Entry::Link(name, target) => {
                zip.add_symlink(*name, *target, SimpleFileOptions::default())
            }
        };
        written.unwrap_or_else(|error| panic!("{error}"));
    }
    zip.finish().unwrap_or_else(|error| panic!("{error}"));
    path
}

/// Unpacks `entries` (as `name`) with `limits` into a fresh folder.
fn unpack_with(
    name: &str,
    entries: &[Entry<'_>],
    limits: BundleLimits,
) -> (tempfile::TempDir, Result<PathBuf, SkillArchiveError>) {
    let dir = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let archive = zip_of(dir.path(), name, entries);
    let into = dir.path().join("opened");
    std::fs::create_dir(&into).unwrap_or_else(|error| panic!("{error}"));
    let result = unpack_skill_archive(&archive, &into, limits);
    (dir, result)
}

fn unpack(entries: &[Entry<'_>]) -> (tempfile::TempDir, Result<PathBuf, SkillArchiveError>) {
    unpack_with("Code Review.zip", entries, BundleLimits::STANDARD)
}

fn refusal(result: Result<PathBuf, SkillArchiveError>) -> SkillArchiveRefusal {
    match result {
        Err(SkillArchiveError::Refused(refusal)) => refusal,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn one_top_folder_unpacks_as_the_skill_folder_with_its_executable_bits() {
    let (_dir, result) = unpack(&[
        Entry::Dir("code-review/"),
        Entry::File("code-review/SKILL.md", SKILL, 0o644),
        Entry::File("code-review/scripts/run.sh", b"echo hi\n", 0o755),
        Entry::File("__MACOSX/code-review/._SKILL.md", b"fork", 0o644),
        Entry::File("code-review/.DS_Store", b"finder", 0o644),
    ]);
    let folder = result.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        folder.file_name().and_then(|name| name.to_str()),
        Some("code-review")
    );
    let mode = |path: &str| {
        std::fs::metadata(folder.join(path))
            .unwrap_or_else(|error| panic!("{error}"))
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode("SKILL.md"), 0o644);
    assert_eq!(mode("scripts/run.sh"), 0o755);
    let bundle = read_folder(&folder).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bundle.name, "Code Review");
    let files = bundle
        .files
        .iter()
        .map(|file| {
            (
                file.manifest.relative_path.as_str(),
                file.manifest.executable,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(files, [("SKILL.md", false), ("scripts/run.sh", true)]);
}

#[test]
fn a_root_skill_md_unpacks_into_a_folder_named_after_the_zip() {
    let (_dir, result) = unpack(&[
        Entry::File("SKILL.md", SKILL, 0o644),
        Entry::File("notes/a.md", b"a", 0o644),
    ]);
    let folder = result.unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        folder.file_name().and_then(|name| name.to_str()),
        Some("Code Review")
    );
    let bundle = read_folder(&folder).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bundle.files.len(), 2);
}

#[test]
fn two_top_folders_are_refused_with_their_count() {
    let (_dir, result) = unpack(&[
        Entry::File("code-review/SKILL.md", SKILL, 0o644),
        Entry::File("release-notes/SKILL.md", SKILL, 0o644),
    ]);
    assert_eq!(
        refusal(result),
        SkillArchiveRefusal::SeveralFolders { count: 2 }
    );
}

#[test]
fn a_path_outside_the_folder_is_refused_and_nothing_lands_outside() {
    for name in [
        "../notes.md",
        "code-review/../../notes.md",
        "/etc/notes.md",
        "..\\notes.md",
    ] {
        let (dir, result) = unpack(&[
            Entry::File("code-review/SKILL.md", SKILL, 0o644),
            Entry::File(name, b"x", 0o644),
        ]);
        assert_eq!(
            refusal(result),
            SkillArchiveRefusal::OutsideFolder {
                path: name.to_owned()
            },
            "{name}"
        );
        assert!(!dir.path().join("notes.md").exists(), "{name}");
    }
}

#[test]
fn a_link_is_refused() {
    let (_dir, result) = unpack(&[
        Entry::File("code-review/SKILL.md", SKILL, 0o644),
        Entry::Link("code-review/secrets", "/Users"),
    ]);
    assert_eq!(
        refusal(result),
        SkillArchiveRefusal::Link {
            path: "code-review/secrets".to_owned()
        }
    );
}

#[test]
fn names_one_disk_would_merge_are_refused() {
    let (_dir, result) = unpack(&[
        Entry::File("code-review/SKILL.md", SKILL, 0o644),
        Entry::File("code-review/Notes.md", b"a", 0o644),
        Entry::File("code-review/notes.md", b"b", 0o644),
    ]);
    assert_eq!(
        refusal(result),
        SkillArchiveRefusal::NamesCollide {
            first: "code-review/Notes.md".to_owned(),
            second: "code-review/notes.md".to_owned(),
        }
    );
}

#[test]
fn the_bundle_limits_hold() {
    let small = BundleLimits {
        file_bytes: 64,
        total_bytes: 100,
        files: 2,
    };
    let (_dir, result) = unpack_with(
        "x.zip",
        &[
            Entry::File("s/SKILL.md", b"a", 0o644),
            Entry::File("s/b", b"b", 0o644),
            Entry::File("s/c", b"c", 0o644),
        ],
        small,
    );
    assert_eq!(
        refusal(result),
        SkillArchiveRefusal::TooManyFiles { limit: 2 }
    );
    let (_dir, result) = unpack_with(
        "x.zip",
        &[Entry::File("s/SKILL.md", &[b'a'; 65], 0o644)],
        small,
    );
    assert_eq!(
        refusal(result),
        SkillArchiveRefusal::FileTooLarge {
            path: "s/SKILL.md".to_owned(),
            limit_bytes: 64
        }
    );
    let (_dir, result) = unpack_with(
        "x.zip",
        &[
            Entry::File("s/SKILL.md", &[b'a'; 60], 0o644),
            Entry::File("s/b", &[b'b'; 60], 0o644),
        ],
        small,
    );
    assert_eq!(
        refusal(result),
        SkillArchiveRefusal::TooLarge { limit_bytes: 100 }
    );
}

#[test]
fn a_file_that_is_not_a_zip_is_refused() {
    let dir = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let archive = dir.path().join("Code Review.zip");
    std::fs::write(&archive, b"not a zip").unwrap_or_else(|error| panic!("{error}"));
    let into = dir.path().join("opened");
    std::fs::create_dir(&into).unwrap_or_else(|error| panic!("{error}"));
    let result = unpack_skill_archive(&archive, &into, BundleLimits::STANDARD);
    assert_eq!(refusal(result), SkillArchiveRefusal::NotAZip);
}
