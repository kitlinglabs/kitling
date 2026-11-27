//! Tracked removal: only verified, receipt-owned bytes are ever deleted.

use crate::common::{files, resource, target};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use domain::{harness::HarnessId, resource::ResourceKind};
use harnesses::{
    error::HarnessError,
    filesystem::{ReviewedArtifact, remove_reviewed_artifact},
    fingerprint::{TargetArtifactEntry, TargetEntryKind, sha256},
    workflow::{apply_install, plan_install, remove_installation},
};
use tempfile::TempDir;

#[test]
fn plans_applies_updates_and_cleanly_removes_a_directory_bundle()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Cursor)?;
    let resource = resource(ResourceKind::Skill, "install-safety", "# Install Safety\n");
    let initial_files = files(&resource, true);
    let plan = plan_install(&resource, &initial_files, &target, None)?;
    assert_eq!(plan.changes.len(), 2);
    let installed = apply_install(
        &resource,
        &initial_files,
        &target,
        &plan,
        None,
        "2026-08-08T00:00:00.000Z",
    )?;
    let artifact = PathBuf::from(&installed.artifact_root);
    assert_eq!(
        fs::read_to_string(artifact.join("SKILL.md"))?,
        "---\nname: install-safety\ndescription: Verify target install safety.\ndisable-model-invocation: true\n---\n\n# Install Safety\n"
    );
    #[cfg(unix)]
    assert_ne!(
        fs::metadata(artifact.join("scripts/check.sh"))?
            .permissions()
            .mode()
            & 0o111,
        0
    );

    let unknown = artifact.join("local-note.md");
    fs::write(&unknown, "reviewed removal")?;
    let replacement_files = files(&resource, false);
    let update_plan = plan_install(&resource, &replacement_files, &target, Some(&installed))?;
    assert!(update_plan.changes.iter().any(|change| change.path == unknown.to_string_lossy() && change.after_digest.is_none()));
    let updated = apply_install(
        &resource,
        &replacement_files,
        &target,
        &update_plan,
        Some(&installed),
        "2026-08-08T01:00:00.000Z",
    )?;
    assert!(!unknown.exists());
    assert_eq!(updated.id, installed.id);
    remove_installation(&target, &updated)?;
    assert!(!artifact.exists());
    Ok(())
}

#[test]
fn applies_and_cleanly_removes_a_single_file_bundle() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Codex)?;
    let resource = resource(ResourceKind::Command, "single-file", "# Single File\n");
    let files = files(&resource, false);
    let plan = plan_install(&resource, &files, &target, None)?;
    let installed = apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-08-08T00:00:00.000Z",
    )?;
    let artifact = PathBuf::from(&installed.artifact_root);
    assert!(artifact.is_file());
    remove_installation(&target, &installed)?;
    assert!(!artifact.exists());
    Ok(())
}

#[test]
fn removal_never_deletes_unknown_or_modified_bytes() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Cursor)?;
    let resource = resource(ResourceKind::Skill, "guarded-remove", "# Guarded Remove\n");
    let files = files(&resource, false);
    let plan = plan_install(&resource, &files, &target, None)?;
    let installed = apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-08-08T00:00:00.000Z",
    )?;
    let artifact = PathBuf::from(&installed.artifact_root);
    let unknown = artifact.join("user-note.md");
    fs::write(&unknown, "preserve unknown")?;
    let error = remove_installation(&target, &installed)
        .err()
        .ok_or("expected unknown-file removal failure")?;
    assert!(matches!(error, HarnessError::UnsafeRemoval(_)));
    assert_eq!(fs::read_to_string(&unknown)?, "preserve unknown");

    fs::remove_file(&unknown)?;
    let entrypoint = artifact.join("SKILL.md");
    fs::write(&entrypoint, "locally modified")?;
    let error = remove_installation(&target, &installed)
        .err()
        .ok_or("expected modified-file removal failure")?;
    assert!(matches!(error, HarnessError::UnsafeRemoval(_)));
    assert_eq!(fs::read_to_string(entrypoint)?, "locally modified");
    Ok(())
}

#[test]
fn reviewed_artifact_revalidates_before_removal() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let artifact = temporary.path().join("native.md");
    fs::write(&artifact, "reviewed bytes")?;
    let expected = vec![TargetArtifactEntry {
        path: artifact.to_string_lossy().into_owned(),
        digest: sha256("reviewed bytes"),
        executable: false,
        kind: TargetEntryKind::File,
        size: 14,
    }];
    let reviewed = ReviewedArtifact::new(temporary.path(), &artifact, expected)?;

    fs::write(&artifact, "changed bytes")?;
    let error = remove_reviewed_artifact(&reviewed)
        .err()
        .ok_or("expected fingerprint mismatch")?;
    assert!(matches!(error, HarnessError::UnsafeRemoval(_)));
    assert_eq!(fs::read_to_string(&artifact)?, "changed bytes");

    fs::write(&artifact, "reviewed bytes")?;
    remove_reviewed_artifact(&reviewed)?;
    assert!(!artifact.exists());
    remove_reviewed_artifact(&reviewed)?;
    Ok(())
}

#[test]
fn missing_receipt_bytes_block_removal_of_the_remaining_files()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Cursor)?;
    let resource = resource(ResourceKind::Skill, "missing-file", "# Missing\n");
    let files = files(&resource, true);
    let plan = plan_install(&resource, &files, &target, None)?;
    let installed = apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-08-08T00:00:00.000Z",
    )?;
    let artifact = PathBuf::from(&installed.artifact_root);
    fs::remove_file(artifact.join("scripts/check.sh"))?;
    let error = remove_installation(&target, &installed)
        .err()
        .ok_or("expected missing-file removal failure")?;
    assert!(matches!(error, HarnessError::UnsafeRemoval(_)));
    assert!(artifact.join("SKILL.md").exists());
    Ok(())
}
