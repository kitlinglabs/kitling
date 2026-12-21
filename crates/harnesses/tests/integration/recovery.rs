//! Interrupted install transactions: journal inspection and recovery without losing bytes.

use crate::common::{files, journal_fingerprints, resource, target};
use std::fs;
use std::path::PathBuf;

use domain::{harness::HarnessId, installation::ResourceInstallRoots, resource::ResourceKind};
use harnesses::{
    catalog::render,
    error::HarnessError,
    filesystem::{JournalObservation, JournalRecoveryPlan, recover_interrupted_apply},
    workflow::{
        inspect_install_recovery, plan_install, recover_install_transactions,
        resolve_install_recovery,
    },
};
use tempfile::TempDir;

#[test]
fn every_harness_recovers_a_precommit_backup_without_losing_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    for harness in HarnessId::BUILT_IN {
        let temporary = TempDir::new()?;
        let target = target(temporary.path(), harness)?;
        let slug = format!("{}-recovery", harness.wire_value());
        let resource = resource(ResourceKind::Skill, &slug, "# Recovery\n");
        let files = files(&resource, false);
        let rendered = render(&resource, &files, &target)?;
        let artifact = PathBuf::from(&rendered.root_path).join(&rendered.artifact_relative_path);
        let parent = artifact.parent().ok_or("recovery parent missing")?;
        fs::create_dir_all(&artifact)?;
        fs::write(artifact.join("SKILL.md"), format!("original-{slug}"))?;

        let transaction_id = "00000000-0000-4000-8000-000000000120";
        let stage_name = format!(".{slug}.kitling-{transaction_id}.stage");
        let backup_name = format!(".{slug}.kitling-{transaction_id}.backup");
        let journal_name = format!(".{slug}.kitling-{transaction_id}.journal.json");
        let stage = parent.join(&stage_name);
        let backup = parent.join(&backup_name);
        let journal = parent.join(&journal_name);
        fs::create_dir(&stage)?;
        fs::write(stage.join("SKILL.md"), format!("replacement-{slug}"))?;
        let fingerprints = journal_fingerprints(parent, &artifact, &stage, &artifact)?;
        fs::rename(&artifact, &backup)?;
        fs::write(
            &journal,
            serde_json::to_vec(&serde_json::json!({
                "artifactName": slug,
                "stageName": stage_name,
                "backupName": backup_name,
                "hadCurrent": true,
                "directory": true,
                "phase": "staged",
                "fingerprints": fingerprints
            }))?,
        )?;

        assert_eq!(
            recover_install_transactions(&resource, &files, &target)?,
            1,
            "{harness:?} recovery fixture"
        );
        assert_eq!(
            fs::read_to_string(artifact.join("SKILL.md"))?,
            format!("original-{slug}")
        );
        assert!(!stage.exists());
        assert!(!backup.exists());
        assert!(!journal.exists());
    }
    Ok(())
}

#[test]
fn ambiguous_committed_recovery_preserves_both_versions_for_manual_review()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Cursor)?;
    let resource = resource(ResourceKind::Skill, "ambiguous", "# Ambiguous\n");
    let files = files(&resource, false);
    let parent = temporary.path().join(".cursor/skills");
    fs::create_dir_all(&parent)?;
    let artifact = parent.join("ambiguous");
    let backup = parent.join(".ambiguous.kitling-00000000-0000-4000-8000-000000000002.backup");
    let journal =
        parent.join(".ambiguous.kitling-00000000-0000-4000-8000-000000000002.journal.json");
    fs::create_dir(&artifact)?;
    fs::write(artifact.join("SKILL.md"), "replacement")?;
    fs::create_dir(&backup)?;
    fs::write(backup.join("SKILL.md"), "original")?;
    fs::write(
        &journal,
        serde_json::to_vec(&serde_json::json!({
            "artifactName": "ambiguous",
            "stageName": ".ambiguous.kitling-00000000-0000-4000-8000-000000000002.stage",
            "backupName": ".ambiguous.kitling-00000000-0000-4000-8000-000000000002.backup",
            "hadCurrent": true,
            "directory": true,
            "phase": "committed",
            // The artifact matches neither recorded tree.
            "fingerprints": { "previous": "unrelated-previous", "desired": "unrelated-desired" }
        }))?,
    )?;

    let error = recover_install_transactions(&resource, &files, &target)
        .err()
        .ok_or("expected ambiguous recovery to be refused")?;
    assert!(matches!(error, HarnessError::InvalidJournal(_)));
    assert_eq!(
        fs::read_to_string(artifact.join("SKILL.md"))?,
        "replacement"
    );
    assert_eq!(fs::read_to_string(backup.join("SKILL.md"))?, "original");
    assert!(journal.exists());
    Ok(())
}

#[test]
fn invalid_recovery_journals_preserve_every_artifact_byte() -> Result<(), Box<dyn std::error::Error>>
{
    enum InvalidCase {
        MalformedFilename,
        CrossArtifact,
        MixedUuid,
        AliasedPath,
        AliasedSidecar,
        WrongShape,
        UnknownField,
    }

    for (index, case) in [
        InvalidCase::MalformedFilename,
        InvalidCase::CrossArtifact,
        InvalidCase::MixedUuid,
        InvalidCase::AliasedPath,
        InvalidCase::AliasedSidecar,
        InvalidCase::WrongShape,
        InvalidCase::UnknownField,
    ]
    .into_iter()
    .enumerate()
    {
        let temporary = TempDir::new()?;
        let parent = temporary.path().join(".cursor/skills");
        fs::create_dir_all(&parent)?;
        let artifact_name = format!("guard-{index}");
        let transaction_id = format!("00000000-0000-4000-8000-{index:012}");
        let stage_name = format!(".{artifact_name}.kitling-{transaction_id}.stage");
        let backup_name = format!(".{artifact_name}.kitling-{transaction_id}.backup");
        let canonical_journal_name =
            format!(".{artifact_name}.kitling-{transaction_id}.journal.json");
        let journal_name = if matches!(case, InvalidCase::MalformedFilename) {
            format!(".{artifact_name}.kitling-not-a-uuid.journal.json")
        } else {
            canonical_journal_name
        };
        let stage = parent.join(&stage_name);
        let backup = parent.join(&backup_name);
        let journal = parent.join(&journal_name);
        fs::create_dir(&stage)?;
        fs::write(stage.join("SKILL.md"), b"replacement bytes")?;
        fs::create_dir(&backup)?;
        fs::write(backup.join("SKILL.md"), b"original bytes")?;

        let mut payload_artifact_name = artifact_name.clone();
        let mut payload_stage_name = stage_name;
        let payload_backup_name = backup_name;
        let mut directory = true;
        match case {
            InvalidCase::CrossArtifact => payload_artifact_name = "another-artifact".to_owned(),
            InvalidCase::MixedUuid => {
                payload_stage_name =
                    format!(".{artifact_name}.kitling-00000000-0000-4000-8000-ffffffffffff.stage");
            }
            InvalidCase::AliasedSidecar => payload_stage_name.clone_from(&payload_backup_name),
            InvalidCase::WrongShape => directory = false,
            InvalidCase::MalformedFilename
            | InvalidCase::AliasedPath
            | InvalidCase::UnknownField => {}
        }
        let mut payload = serde_json::json!({
            "artifactName": payload_artifact_name,
            "stageName": payload_stage_name,
            "backupName": payload_backup_name,
            "hadCurrent": true,
            "directory": directory,
            "phase": "backed-up",
            "fingerprints": { "previous": "previous", "desired": "desired" }
        });
        if matches!(case, InvalidCase::UnknownField) {
            payload["unexpected"] = serde_json::Value::Bool(true);
        }
        let journal_bytes = serde_json::to_vec(&payload)?;
        fs::write(&journal, &journal_bytes)?;

        let recovery_path = if matches!(case, InvalidCase::AliasedPath) {
            let alias_parent = parent.join("alias");
            fs::create_dir(&alias_parent)?;
            alias_parent.join("..").join(&journal_name)
        } else {
            journal.clone()
        };
        let error = recover_interrupted_apply(temporary.path(), &recovery_path)
            .err()
            .ok_or("expected invalid recovery journal to be refused")?;
        assert!(matches!(error, HarnessError::InvalidJournal(_)));
        assert!(!parent.join(&artifact_name).exists());
        assert_eq!(fs::read(stage.join("SKILL.md"))?, b"replacement bytes");
        assert_eq!(fs::read(backup.join("SKILL.md"))?, b"original bytes");
        assert_eq!(fs::read(&journal)?, journal_bytes);
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn journal_inspection_is_read_only_and_distinguishes_restore_cleanup_and_review()
-> Result<(), Box<dyn std::error::Error>> {
    let resource = resource(ResourceKind::Skill, "journal-plan", "# Journal Plan\n");
    let files = files(&resource, false);

    // A staged journal written before the old artifact is moved only needs its stage discarded.
    let staged_root = TempDir::new()?;
    let staged_target = target(staged_root.path(), HarnessId::Cursor)?;
    let staged_rendered = render(&resource, &files, &staged_target)?;
    let staged_artifact =
        PathBuf::from(&staged_rendered.root_path).join(&staged_rendered.artifact_relative_path);
    let staged_parent = staged_artifact.parent().ok_or("staged parent missing")?;
    fs::create_dir_all(&staged_artifact)?;
    fs::write(staged_artifact.join("SKILL.md"), "original")?;
    let staged_plan = plan_install(&resource, &files, &staged_target, None)?;
    let staged_id = "00000000-0000-4000-8000-000000000101";
    let staged_sidecar =
        |suffix: &str| staged_parent.join(format!(".journal-plan.kitling-{staged_id}.{suffix}"));
    let staged_stage = staged_sidecar("stage");
    fs::create_dir(&staged_stage)?;
    fs::write(
        staged_stage.join("SKILL.md"),
        &staged_rendered.files[0].content,
    )?;
    let staged_journal = staged_sidecar("journal.json");
    let fingerprints = journal_fingerprints(
        staged_parent,
        &staged_artifact,
        &staged_stage,
        &staged_artifact,
    )?;
    fs::write(
        &staged_journal,
        serde_json::to_vec(&serde_json::json!({
            "artifactName": "journal-plan",
            "stageName": staged_stage.file_name().and_then(|name| name.to_str()).ok_or("stage name missing")?,
            "backupName": staged_sidecar("backup").file_name().and_then(|name| name.to_str()).ok_or("backup name missing")?,
            "hadCurrent": true,
            "directory": true,
            "phase": "staged",
            "fingerprints": fingerprints
        }))?,
    )?;
    let staged = inspect_install_recovery(&resource, &files, &staged_target, &staged_plan)?;
    assert_eq!(staged.observation, JournalObservation::Staged);
    assert_eq!(staged.plan, JournalRecoveryPlan::CleanupStaged);
    assert_eq!(
        fs::read_to_string(staged_artifact.join("SKILL.md"))?,
        "original"
    );
    assert!(staged_stage.exists());
    assert!(staged_journal.exists());
    resolve_install_recovery(
        &resource,
        &files,
        &staged_target,
        &staged_plan,
        JournalRecoveryPlan::CleanupStaged,
    )?;
    assert!(!staged_stage.exists());
    assert!(!staged_journal.exists());
    assert_eq!(
        fs::read_to_string(staged_artifact.join("SKILL.md"))?,
        "original"
    );

    // Once the old artifact has moved to backup, inspection must recommend restoration.
    let backed_root = TempDir::new()?;
    let backed_target = target(backed_root.path(), HarnessId::Cursor)?;
    let backed_rendered = render(&resource, &files, &backed_target)?;
    let backed_artifact =
        PathBuf::from(&backed_rendered.root_path).join(&backed_rendered.artifact_relative_path);
    let backed_parent = backed_artifact.parent().ok_or("backed parent missing")?;
    fs::create_dir_all(&backed_artifact)?;
    fs::write(backed_artifact.join("SKILL.md"), "original")?;
    let backed_plan = plan_install(&resource, &files, &backed_target, None)?;
    let backed_id = "00000000-0000-4000-8000-000000000102";
    let backed_stage = backed_parent.join(format!(".journal-plan.kitling-{backed_id}.stage"));
    let backed_backup = backed_parent.join(format!(".journal-plan.kitling-{backed_id}.backup"));
    let backed_journal =
        backed_parent.join(format!(".journal-plan.kitling-{backed_id}.journal.json"));
    fs::create_dir(&backed_stage)?;
    fs::write(
        backed_stage.join("SKILL.md"),
        &backed_rendered.files[0].content,
    )?;
    let fingerprints = journal_fingerprints(
        backed_parent,
        &backed_artifact,
        &backed_stage,
        &backed_artifact,
    )?;
    fs::rename(&backed_artifact, &backed_backup)?;
    fs::write(
        &backed_journal,
        serde_json::to_vec(&serde_json::json!({
            "artifactName": "journal-plan",
            "stageName": backed_stage.file_name().and_then(|name| name.to_str()).ok_or("stage name missing")?,
            "backupName": backed_backup.file_name().and_then(|name| name.to_str()).ok_or("backup name missing")?,
            "hadCurrent": true,
            "directory": true,
            "phase": "backed-up",
            "fingerprints": fingerprints
        }))?,
    )?;
    let backed = inspect_install_recovery(&resource, &files, &backed_target, &backed_plan)?;
    assert_eq!(backed.observation, JournalObservation::BackedUp);
    assert_eq!(backed.plan, JournalRecoveryPlan::RestorePrevious);
    assert!(!backed_artifact.exists());
    assert_eq!(
        fs::read_to_string(backed_backup.join("SKILL.md"))?,
        "original"
    );
    assert!(backed_stage.exists());
    assert!(backed_journal.exists());
    resolve_install_recovery(
        &resource,
        &files,
        &backed_target,
        &backed_plan,
        JournalRecoveryPlan::RestorePrevious,
    )?;
    assert_eq!(
        fs::read_to_string(backed_artifact.join("SKILL.md"))?,
        "original"
    );
    assert!(!backed_stage.exists());
    assert!(!backed_backup.exists());
    assert!(!backed_journal.exists());

    // A committed target with a valid backup is a cleanup plan, not permission to mark the ledger
    // complete. Finalization is a separate explicit, revalidated operation.
    let committed_root = TempDir::new()?;
    let committed_target = target(committed_root.path(), HarnessId::Cursor)?;
    let committed_rendered = render(&resource, &files, &committed_target)?;
    let committed_artifact = PathBuf::from(&committed_rendered.root_path)
        .join(&committed_rendered.artifact_relative_path);
    let committed_parent = committed_artifact
        .parent()
        .ok_or("committed parent missing")?;
    fs::create_dir_all(&committed_artifact)?;
    fs::write(committed_artifact.join("SKILL.md"), "original")?;
    let committed_plan = plan_install(&resource, &files, &committed_target, None)?;
    let committed_id = "00000000-0000-4000-8000-000000000103";
    let committed_stage =
        committed_parent.join(format!(".journal-plan.kitling-{committed_id}.stage"));
    let committed_backup =
        committed_parent.join(format!(".journal-plan.kitling-{committed_id}.backup"));
    let committed_journal =
        committed_parent.join(format!(".journal-plan.kitling-{committed_id}.journal.json"));
    fs::create_dir(&committed_backup)?;
    fs::write(committed_backup.join("SKILL.md"), "original")?;
    // Use the adapter's render output as the exact desired target without invoking apply.
    for file in &committed_rendered.files {
        let destination = committed_artifact.join(&file.target_relative_path);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(destination, &file.content)?;
    }
    let fingerprints = journal_fingerprints(
        committed_parent,
        &committed_backup,
        &committed_artifact,
        &committed_artifact,
    )?;
    fs::write(
        &committed_journal,
        serde_json::to_vec(&serde_json::json!({
            "artifactName": "journal-plan",
            "stageName": committed_stage.file_name().and_then(|name| name.to_str()).ok_or("stage name missing")?,
            "backupName": committed_backup.file_name().and_then(|name| name.to_str()).ok_or("backup name missing")?,
            "hadCurrent": true,
            "directory": true,
            "phase": "committed",
            "fingerprints": fingerprints
        }))?,
    )?;
    let committed =
        inspect_install_recovery(&resource, &files, &committed_target, &committed_plan)?;
    assert_eq!(committed.observation, JournalObservation::Committed);
    assert_eq!(committed.plan, JournalRecoveryPlan::FinalizeCommitted);
    assert!(committed_backup.exists());
    assert!(committed_journal.exists());
    resolve_install_recovery(
        &resource,
        &files,
        &committed_target,
        &committed_plan,
        JournalRecoveryPlan::FinalizeCommitted,
    )?;
    assert!(!committed_backup.exists());
    assert!(!committed_journal.exists());
    resolve_install_recovery(
        &resource,
        &files,
        &committed_target,
        &committed_plan,
        JournalRecoveryPlan::FinalizeCommitted,
    )?;
    Ok(())
}

#[test]
fn recovery_skips_kind_ineligible_targets_without_rendering()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let mut target = target(temporary.path(), HarnessId::DeepSeek)?;
    target.install_roots = ResourceInstallRoots {
        skill: Some(target.root_path.clone()),
        command: Some(target.root_path.clone()),
        instruction: Some(target.root_path.clone()),
        agent: None,
        name_prefix: None,
    };
    let resource = resource(ResourceKind::Agent, "unsupported-agent", "# Unsupported\n");
    let bundle = files(&resource, false);

    assert!(!target.supports_kind(resource.kind));
    assert_eq!(
        recover_install_transactions(&resource, &bundle, &target)?,
        0
    );
    assert!(
        fs::read_dir(temporary.path().join(".dsh"))?
            .next()
            .is_none()
    );
    Ok(())
}
