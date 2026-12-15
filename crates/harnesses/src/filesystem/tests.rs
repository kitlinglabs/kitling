use super::{
    atomic_replace::restore_quarantine_if_unchanged, confinement::confined_rename,
    confinement::confined_unlink, confinement::open_directory_without_following,
    confinement::validated_directory_identity, remove_symlink_alias,
};
use crate::test_fixtures::TestResult;
use crate::{
    error::HarnessError,
    fingerprint::{TargetArtifactEntry, TargetEntryKind, sha256},
};
use std::fs;

#[cfg(unix)]
fn rendered(directory: bool, files: &[(&str, &str)]) -> crate::catalog::TargetArtifact {
    crate::catalog::TargetArtifact {
        root_path: String::new(),
        artifact_relative_path: String::new(),
        primary_relative_path: String::new(),
        directory,
        compatibility: domain::resource::Compatibility::Exact,
        note: String::new(),
        files: files
            .iter()
            .map(|(path, content)| crate::catalog::TargetArtifactFile {
                relative_path: (*path).to_owned(),
                target_relative_path: (*path).to_owned(),
                content: content.as_bytes().to_vec(),
                executable: false,
                media_type: "text/markdown".to_owned(),
            })
            .collect(),
    }
}

#[cfg(unix)]
fn sidecar_names(parent: &std::path::Path) -> TestResult<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(parent)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.contains(".kitling-") {
            names.push(name);
        }
    }
    Ok(names)
}

#[cfg(unix)]
#[test]
fn file_update_preserves_a_stricter_mode_and_leaves_no_sidecars() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    fs::create_dir_all(&root)?;
    let artifact = root.join("AGENTS.md");
    fs::write(&artifact, b"old")?;
    fs::set_permissions(&artifact, fs::Permissions::from_mode(0o600))?;
    let current = super::inspect_artifact(&root, &artifact)?;

    super::atomic_replace::apply_rendered(
        &root,
        &artifact,
        &rendered(false, &[("AGENTS.md", "new")]),
        &current,
    )?;

    assert_eq!(fs::read(&artifact)?, b"new");
    assert_eq!(fs::metadata(&artifact)?.permissions().mode() & 0o777, 0o600);
    assert!(sidecar_names(&root)?.is_empty());
    Ok(())
}

#[cfg(unix)]
#[test]
fn new_files_keep_the_default_mode_and_executable_updates_gain_execute_bits() {
    assert_eq!(super::artifact_files::file_mode(None, false), 0o644);
    assert_eq!(super::artifact_files::file_mode(None, true), 0o755);
    assert_eq!(super::artifact_files::file_mode(Some(0o600), true), 0o700);
    assert_eq!(super::artifact_files::file_mode(Some(0o755), false), 0o644);
    assert_eq!(super::artifact_files::file_mode(Some(0o200), true), 0o300);
}

#[cfg(unix)]
#[test]
fn directory_update_swaps_in_place_and_preserves_the_directory_mode() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    let artifact = root.join("skill");
    fs::create_dir_all(&artifact)?;
    fs::write(artifact.join("SKILL.md"), b"old")?;
    fs::write(artifact.join("notes.md"), b"old notes")?;
    fs::set_permissions(&artifact, fs::Permissions::from_mode(0o700))?;
    let current = super::inspect_artifact(&root, &artifact)?;

    super::atomic_replace::apply_rendered(
        &root,
        &artifact,
        &rendered(true, &[("SKILL.md", "new")]),
        &current,
    )?;

    assert_eq!(fs::read(artifact.join("SKILL.md"))?, b"new");
    assert!(!artifact.join("notes.md").exists());
    assert_eq!(fs::metadata(&artifact)?.permissions().mode() & 0o777, 0o700);
    assert!(sidecar_names(&root)?.is_empty());
    Ok(())
}

#[cfg(target_vendor = "apple")]
#[test]
fn confined_exchange_swaps_directories_atomically() -> TestResult {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    fs::create_dir_all(root.join("left"))?;
    fs::create_dir_all(root.join("right"))?;
    fs::write(root.join("left/marker"), b"left")?;
    fs::write(root.join("right/marker"), b"right")?;

    assert!(super::confinement::confined_exchange(
        &root,
        &root.join("left"),
        &root.join("right")
    )?);
    assert_eq!(fs::read(root.join("left/marker"))?, b"right");
    assert_eq!(fs::read(root.join("right/marker"))?, b"left");
    Ok(())
}

#[cfg(unix)]
#[test]
fn hard_linked_file_backups_recover_in_both_precommit_phases() -> TestResult {
    for phase in ["staged", "backed-up"] {
        let fixture = tempfile::tempdir()?;
        let root = fixture.path().join("root");
        fs::create_dir_all(&root)?;
        let id = "00000000-0000-4000-8000-000000000003";
        let artifact = root.join("AGENTS.md");
        let stage = root.join(format!(".AGENTS.md.kitling-{id}.stage"));
        let backup = root.join(format!(".AGENTS.md.kitling-{id}.backup"));
        let journal = root.join(format!(".AGENTS.md.kitling-{id}.journal.json"));
        fs::write(&artifact, b"original")?;
        fs::write(&stage, b"replacement")?;
        fs::hard_link(&artifact, &backup)?;
        let previous =
            crate::fingerprint::target_fingerprint(&super::inspect_artifact(&root, &artifact)?);
        let desired =
            crate::fingerprint::target_fingerprint(&super::atomic_replace::remap_entries(
                &super::inspect_artifact(&root, &stage)?,
                &stage,
                &artifact,
            )?);
        fs::write(
            &journal,
            serde_json::to_vec(&serde_json::json!({
                "artifactName": "AGENTS.md",
                "stageName": format!(".AGENTS.md.kitling-{id}.stage"),
                "backupName": format!(".AGENTS.md.kitling-{id}.backup"),
                "hadCurrent": true,
                "directory": false,
                "phase": phase,
                "fingerprints": { "previous": previous, "desired": desired }
            }))?,
        )?;
        let inspection =
            super::journal::inspect_transaction(&root, &artifact, &previous, &desired)?;
        assert_ne!(
            inspection.plan,
            super::JournalRecoveryPlan::Review,
            "{phase}"
        );

        super::recover_interrupted_apply(&root, &journal)?;

        assert_eq!(fs::read(&artifact)?, b"original", "{phase}");
        assert!(sidecar_names(&root)?.is_empty(), "{phase}");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn hard_linked_backup_to_a_different_file_is_not_trusted() -> TestResult {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    fs::create_dir_all(&root)?;
    let id = "00000000-0000-4000-8000-000000000004";
    let artifact = root.join("AGENTS.md");
    let backup = root.join(format!(".AGENTS.md.kitling-{id}.backup"));
    let journal = root.join(format!(".AGENTS.md.kitling-{id}.journal.json"));
    fs::write(&artifact, b"user edit")?;
    fs::write(
        root.join(format!(".AGENTS.md.kitling-{id}.stage")),
        b"replacement",
    )?;
    fs::write(&backup, b"original")?;
    fs::write(
        &journal,
        serde_json::to_vec(&serde_json::json!({
            "artifactName": "AGENTS.md",
            "stageName": format!(".AGENTS.md.kitling-{id}.stage"),
            "backupName": format!(".AGENTS.md.kitling-{id}.backup"),
            "hadCurrent": true,
            "directory": false,
            "phase": "backed-up"
        }))?,
    )?;

    let recovered = super::recover_interrupted_apply(&root, &journal);
    assert!(
        matches!(recovered, Err(HarnessError::InvalidJournal(_))),
        "{recovered:?}"
    );
    assert_eq!(fs::read(&artifact)?, b"user edit");
    assert_eq!(fs::read(&backup)?, b"original");
    Ok(())
}

#[test]
fn inspection_rejects_oversized_files_without_reading_them() -> TestResult {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    fs::create_dir_all(root.join("skill"))?;
    let file = fs::File::create(root.join("skill/huge.bin"))?;
    file.set_len(super::MAX_INSPECTED_FILE_BYTES + 1)?;

    assert!(matches!(
        super::inspect_artifact(&root, &root.join("skill")),
        Err(HarnessError::TargetPreviewFileTooLarge(_))
    ));
    Ok(())
}

#[test]
fn inspection_rejects_unbounded_nesting() -> TestResult {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    let mut deep = root.join("skill");
    for _ in 0..=super::MAX_INSPECTED_DEPTH {
        deep.push("d");
    }
    fs::create_dir_all(&deep)?;

    assert!(matches!(
        super::inspect_artifact(&root, &root.join("skill")),
        Err(HarnessError::TargetShape(_))
    ));
    Ok(())
}

#[cfg(unix)]
#[test]
fn fifo_artifacts_are_rejected_without_blocking() -> TestResult {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    fs::create_dir_all(&root)?;
    let fifo = root.join("AGENTS.md");
    let status = std::process::Command::new("mkfifo").arg(&fifo).status()?;
    assert!(status.success());

    assert!(matches!(
        super::inspection::open_regular_file(&fifo, false),
        Err(HarnessError::SpecialFile(_))
    ));
    let entries = super::inspect_artifact(&root, &fifo)?;
    assert_eq!(entries[0].kind, TargetEntryKind::Special);
    assert!(matches!(
        super::read_artifact(&root, &fifo, false, None),
        Err(HarnessError::TargetShape(path)) if path == fifo
    ));
    Ok(())
}

#[cfg(unix)]
#[test]
fn bounded_opens_do_not_follow_a_final_symlink() -> TestResult {
    let fixture = tempfile::tempdir()?;
    fs::write(fixture.path().join("secret"), b"outside")?;
    let link = fixture.path().join("link");
    std::os::unix::fs::symlink(fixture.path().join("secret"), &link)?;

    assert!(matches!(
        super::inspection::open_regular_file(&link, false),
        Err(HarnessError::SymbolicLink(_))
    ));
    assert!(super::inspection::open_regular_file(&link, true).is_ok());
    Ok(())
}

#[cfg(unix)]
#[test]
fn read_artifact_accepts_verified_root_links_for_files_and_directories() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("target");
    let shared = fixture.path().join("shared");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(shared.join("skill"))?;
    fs::write(shared.join("agents.md"), b"shared instructions")?;
    fs::write(shared.join("skill/SKILL.md"), b"---\nname: shared\n---\n")?;

    let linked_file = root.join("AGENTS.md");
    let linked_directory = root.join("skill");
    symlink(shared.join("agents.md"), &linked_file)?;
    symlink(shared.join("skill"), &linked_directory)?;

    let file = super::read_artifact(&root, &linked_file, false, Some(&shared.join("agents.md")))?
        .ok_or("linked file was not observed")?;
    assert_eq!(
        file.representation,
        super::ObservedArtifactRepresentation::Symlink
    );
    assert_eq!(file.files[0].content, b"shared instructions");
    assert_eq!(file.entries[0].path, linked_file.to_string_lossy());

    let directory =
        super::read_artifact(&root, &linked_directory, true, Some(&shared.join("skill")))?
            .ok_or("linked directory was not observed")?;
    assert_eq!(
        directory.representation,
        super::ObservedArtifactRepresentation::Symlink
    );
    assert_eq!(directory.files[0].target_relative_path, "SKILL.md");

    assert!(matches!(
        super::read_artifact(&root, &linked_file, false, Some(&shared)),
        Err(HarnessError::SymbolicLink(_))
    ));
    Ok(())
}

#[cfg(unix)]
#[test]
fn descriptor_relative_operations_reject_a_symlinked_ancestor() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    let outside = fixture.path().join("outside");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&outside)?;
    symlink(&outside, root.join("swapped"))?;

    let path = root.join("swapped").join("artifact");
    let through_the_link = |result: Result<(), HarnessError>| {
        assert!(
            matches!(&result, Err(HarnessError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotADirectory),
            "{result:?}"
        );
    };
    through_the_link(confined_unlink(&root, &path, false));
    through_the_link(confined_rename(&root, &path, &root.join("replacement")));
    assert!(!outside.join("artifact").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn opened_directory_identity_rejects_a_replaced_root() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    let original = fixture.path().join("original");
    let replacement = fixture.path().join("replacement");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&replacement)?;
    let expected_identity = validated_directory_identity(&root)?;

    fs::rename(&root, &original)?;
    symlink(&replacement, &root)?;

    assert!(matches!(
        open_directory_without_following(&root, expected_identity),
        Err(HarnessError::TargetChanged(path)) if path == root
    ));
    assert!(original.is_dir());
    assert!(replacement.is_dir());
    Ok(())
}

#[test]
fn descriptor_relative_operations_rename_and_remove_inside_the_opened_root() -> TestResult {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    fs::create_dir_all(&root)?;
    let original = root.join("original");
    let renamed = root.join("renamed");
    fs::write(&original, b"fixture")?;

    confined_rename(&root, &original, &renamed)?;
    assert_eq!(fs::read(&renamed)?, b"fixture");
    confined_unlink(&root, &renamed, false)?;
    assert!(!renamed.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn tracked_symlink_alias_removal_unlinks_only_the_alias() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir()?;
    let home = fixture.path();
    let root = home.join(".claude");
    let target = home.join(".agents/skills/shared");
    let alias = root.join("skills/shared");
    fs::create_dir_all(&target)?;
    fs::create_dir_all(alias.parent().ok_or("alias parent missing")?)?;
    symlink("../../.agents/skills/shared", &alias)?;

    remove_symlink_alias(&root, &alias, &target)?;

    assert!(target.is_dir());
    assert_eq!(
        fs::symlink_metadata(&alias)
            .map_err(|error| error.kind())
            .err(),
        Some(std::io::ErrorKind::NotFound)
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn tracked_symlink_alias_removal_handles_a_broken_alias() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir()?;
    let home = fixture.path();
    let root = home.join(".claude");
    let target = home.join(".agents/skills/removed");
    let alias = root.join("skills/removed");
    fs::create_dir_all(target.parent().ok_or("target parent missing")?)?;
    fs::create_dir_all(alias.parent().ok_or("alias parent missing")?)?;
    symlink("../../.agents/skills/removed", &alias)?;

    remove_symlink_alias(&root, &alias, &target)?;

    assert_eq!(
        fs::symlink_metadata(&alias)
            .map_err(|error| error.kind())
            .err(),
        Some(std::io::ErrorKind::NotFound)
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn tracked_symlink_alias_removal_rejects_retargeted_and_regular_entries() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir()?;
    let home = fixture.path();
    let root = home.join(".claude");
    let alias = root.join("skills/resource");
    let target = home.join(".agents/skills/resource");
    let other = home.join("elsewhere/resource");
    fs::create_dir_all(&target)?;
    fs::create_dir_all(&other)?;
    fs::create_dir_all(alias.parent().ok_or("alias parent missing")?)?;
    symlink(&other, &alias)?;

    assert!(matches!(
        remove_symlink_alias(&root, &alias, &target),
        Err(HarnessError::UnsafeRemoval(path)) if path == alias
    ));
    assert!(fs::symlink_metadata(&alias)?.file_type().is_symlink());

    fs::remove_file(&alias)?;
    fs::write(&alias, "user replacement")?;
    assert!(matches!(
        remove_symlink_alias(&root, &alias, &target),
        Err(HarnessError::UnsafeRemoval(path)) if path == alias
    ));
    assert_eq!(fs::read_to_string(&alias)?, "user replacement");
    Ok(())
}

#[cfg(unix)]
#[test]
fn tracked_symlink_alias_removal_rejects_a_symlinked_ancestor() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("home");
    let outside = fixture.path().join("outside");
    fs::create_dir_all(&root)?;
    fs::create_dir_all(&outside)?;
    let alias_parent = root.join(".claude");
    symlink(&outside, &alias_parent)?;
    let alias = alias_parent.join("skills/resource");
    let target = fixture.path().join("target/resource");

    assert!(matches!(
        remove_symlink_alias(&root, &alias, &target),
        Err(HarnessError::SymbolicLink(path)) if path == alias_parent
    ));
    assert!(
        fs::symlink_metadata(&alias_parent)?
            .file_type()
            .is_symlink()
    );

    let linked_root = fixture.path().join("linked-root");
    let linked_alias = linked_root.join("skills/resource");
    symlink(&outside, &linked_root)?;
    assert!(matches!(
        remove_symlink_alias(&linked_root, &linked_alias, &target),
        Err(HarnessError::SymbolicLink(path)) if path == linked_root
    ));
    Ok(())
}

#[cfg(unix)]
#[test]
fn rollback_does_not_restore_a_substituted_symlink() -> TestResult {
    use std::os::unix::fs::symlink;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    let outside = fixture.path().join("outside");
    fs::create_dir_all(&root)?;
    fs::write(&outside, b"reviewed")?;
    let artifact = root.join("artifact");
    let quarantine = root.join(".artifact.remove");
    symlink(&outside, &quarantine)?;
    let expected = [TargetArtifactEntry {
        path: artifact.to_string_lossy().into_owned(),
        digest: sha256("reviewed"),
        executable: false,
        kind: TargetEntryKind::File,
        size: 8,
    }];

    let error = restore_quarantine_if_unchanged(&root, &quarantine, &artifact, &expected)
        .err()
        .ok_or("expected unsafe rollback")?;
    assert!(matches!(error, HarnessError::UnsafeRemoval(_)));
    assert!(!artifact.exists());
    assert!(fs::symlink_metadata(&quarantine)?.file_type().is_symlink());
    Ok(())
}

#[test]
fn rollback_does_not_restore_changed_bytes() -> TestResult {
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    fs::create_dir_all(&root)?;
    let artifact = root.join("artifact");
    let quarantine = root.join(".artifact.remove");
    fs::write(&quarantine, b"changed")?;
    let expected = [TargetArtifactEntry {
        path: artifact.to_string_lossy().into_owned(),
        digest: sha256("reviewed"),
        executable: false,
        kind: TargetEntryKind::File,
        size: 8,
    }];

    let error = restore_quarantine_if_unchanged(&root, &quarantine, &artifact, &expected)
        .err()
        .ok_or("expected unsafe rollback")?;
    assert!(matches!(error, HarnessError::UnsafeRemoval(_)));
    assert!(!artifact.exists());
    assert_eq!(fs::read(&quarantine)?, b"changed");
    Ok(())
}

#[cfg(unix)]
#[test]
fn rollback_does_not_restore_a_substituted_special_file() -> TestResult {
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::net::UnixListener;

    let fixture = tempfile::tempdir()?;
    let root = fixture.path().join("root");
    fs::create_dir_all(&root)?;
    let artifact = root.join("artifact");
    let quarantine = root.join(".artifact.remove");
    let _socket = UnixListener::bind(&quarantine)?;
    let expected = [TargetArtifactEntry {
        path: artifact.to_string_lossy().into_owned(),
        digest: sha256("reviewed"),
        executable: false,
        kind: TargetEntryKind::File,
        size: 8,
    }];

    let error = restore_quarantine_if_unchanged(&root, &quarantine, &artifact, &expected)
        .err()
        .ok_or("expected unsafe rollback")?;
    assert!(matches!(error, HarnessError::UnsafeRemoval(_)));
    assert!(!artifact.exists());
    assert!(fs::symlink_metadata(&quarantine)?.file_type().is_socket());
    Ok(())
}

/// A run of removals quarantines `skill/` (two files) and returns it, its folder flushed.
#[cfg(unix)]
fn quarantined_skill(
    root: &std::path::Path,
) -> TestResult<(std::path::PathBuf, super::FlushedQuarantine)> {
    let artifact = root.join("skill");
    fs::create_dir_all(&artifact)?;
    fs::write(artifact.join("SKILL.md"), b"# Skill\n")?;
    fs::write(artifact.join("notes.md"), b"notes\n")?;
    let expected = super::inspect_artifact(root, &artifact)?;
    let reviewed = super::ReviewedArtifact::new(root, &artifact, expected)?;
    let quarantined = super::quarantine_reviewed_artifact(reviewed)?;
    let [flushed] = super::flush_quarantines(vec![quarantined])
        .map_err(|error| error.error)?
        .try_into()
        .map_err(|_| "one quarantine")?;
    assert!(
        flushed.has_stat_fingerprint(),
        "a settled copy is fingerprinted, so its removal compares stat"
    );
    Ok((artifact, flushed))
}

/// The quarantine folder `skill/` was moved to.
#[cfg(unix)]
fn quarantine_folder(root: &std::path::Path) -> TestResult<std::path::PathBuf> {
    Ok(fs::read_dir(root)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.to_string_lossy().ends_with(".remove"))
        .ok_or("no quarantine")?)
}

/// With its files settled before the check, a removal trusts their stat; a same-size edit made
/// in the quarantine afterwards still changes it, so the copy is refused and left whole.
#[cfg(unix)]
#[test]
fn a_settled_copy_edited_in_quarantine_is_not_removed() -> TestResult {
    super::stat_fingerprint::TEST_RACY_WINDOW.with(|window| {
        window.set(Some(std::time::Duration::ZERO));
    });
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let (_artifact, flushed) = quarantined_skill(&root)?;
    let quarantine = quarantine_folder(&root)?;
    fs::write(quarantine.join("notes.md"), b"NOTES\n")?;

    assert!(matches!(
        flushed.remove(),
        Err(HarnessError::UnsafeRemoval(_))
    ));
    assert_eq!(fs::read(quarantine.join("notes.md"))?, b"NOTES\n");
    assert_eq!(fs::read(quarantine.join("SKILL.md"))?, b"# Skill\n");
    Ok(())
}

/// A settled copy left as it was is removed on its stat alone.
#[cfg(unix)]
#[test]
fn a_settled_untouched_copy_is_removed() -> TestResult {
    super::stat_fingerprint::TEST_RACY_WINDOW.with(|window| {
        window.set(Some(std::time::Duration::ZERO));
    });
    let fixture = tempfile::tempdir()?;
    let root = fixture.path().canonicalize()?;
    let (artifact, flushed) = quarantined_skill(&root)?;
    flushed.check()?;
    flushed.remove()?;
    assert!(!artifact.exists());
    assert!(sidecar_names(&root)?.is_empty());
    Ok(())
}

/// A copy written moments before the check gets no fingerprint: its stat could hide an edit.
#[cfg(unix)]
#[test]
fn a_freshly_written_copy_gets_no_stat_fingerprint() -> TestResult {
    let fixture = tempfile::tempdir()?;
    let file = fixture.path().join("SKILL.md");
    fs::write(&file, b"# Skill\n")?;
    assert!(
        super::stat_fingerprint::StatFingerprint::take(
            [file.as_path()],
            std::time::SystemTime::now()
        )
        .is_none()
    );
    super::stat_fingerprint::TEST_RACY_WINDOW.with(|window| {
        window.set(Some(std::time::Duration::ZERO));
    });
    assert!(
        super::stat_fingerprint::StatFingerprint::take(
            [file.as_path()],
            std::time::SystemTime::now()
        )
        .is_some()
    );
    Ok(())
}
