//! Recovery of interrupted authoring transactions.

use super::*;

#[test]
fn recovers_an_interrupted_pinned_revision_before_authority_commit()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1"]);
    let created =
        service.create_resource(root.path(), skill_input("Recovery Skill", "original"))?;
    let resource_root = root.path().join(RESOURCES_DIR).join(&created.id);
    let canonical = resource_root.join(CANONICAL_DIR);
    let backup = resource_root.join(CANONICAL_BACKUP_DIR);
    let stage_name = ".canonical-interrupted.tmp";
    let bundle_stage = resource_root.join(stage_name);
    fs::create_dir(&bundle_stage)?;
    fs::write(bundle_stage.join("SKILL.md"), "uncommitted")?;
    fs::rename(&canonical, &backup)?;
    fs::rename(&bundle_stage, &canonical)?;
    write_journal(
        root.path(),
        &TransactionJournal {
            transaction_id: "interrupted".to_owned(),
            bundles: Vec::new(),
            capsules: Vec::new(),
            resource_id: Some(created.id.to_string()),
            stage_name: Some(stage_name.to_owned()),
            had_canonical: Some(true),
            authority_operation_id: Some("interrupted".to_owned()),
        },
    )?;

    recover_authoring(root.path())?;
    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].entrypoint_content,
        "original"
    );
    assert!(!root.path().join(JOURNAL_FILE).exists());
    assert!(!backup.exists());
    Ok(())
}

#[test]
fn recovers_every_bundle_in_an_interrupted_batch_before_authority_commit()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1"]);
    let created =
        service.create_resource(root.path(), skill_input("Recovery Skill", "original"))?;
    let transaction_id = "interrupted-batch";
    let stage_name = format!(".canonical-{transaction_id}.tmp");
    let existing_root = root.path().join(RESOURCES_DIR).join(&created.id);
    let existing_canonical = existing_root.join(CANONICAL_DIR);
    let existing_backup = existing_root.join(CANONICAL_BACKUP_DIR);
    let existing_stage = existing_root.join(&stage_name);
    fs::create_dir(&existing_stage)?;
    fs::write(existing_stage.join("SKILL.md"), "uncommitted existing")?;
    fs::rename(&existing_canonical, &existing_backup)?;
    fs::rename(&existing_stage, &existing_canonical)?;

    let new_resource_id = "resource-2";
    let new_root = root.path().join(RESOURCES_DIR).join(new_resource_id);
    let new_stage = new_root.join(&stage_name);
    fs::create_dir_all(&new_stage)?;
    fs::write(new_stage.join("SKILL.md"), "uncommitted new")?;
    fs::rename(&new_stage, new_root.join(CANONICAL_DIR))?;
    write_journal(
        root.path(),
        &TransactionJournal {
            transaction_id: transaction_id.to_owned(),
            bundles: vec![
                TransactionBundle {
                    resource_id: created.id.to_string(),
                    had_canonical: true,
                    remove_canonical: false,
                },
                TransactionBundle {
                    resource_id: new_resource_id.into(),
                    had_canonical: false,
                    remove_canonical: false,
                },
            ],
            capsules: Vec::new(),
            resource_id: None,
            stage_name: None,
            had_canonical: None,
            authority_operation_id: Some(transaction_id.to_owned()),
        },
    )?;

    recover_authoring(root.path())?;

    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].entrypoint_content,
        "original"
    );
    assert!(!existing_backup.exists());
    assert!(!new_root.join(CANONICAL_DIR).exists());
    assert!(!root.path().join(JOURNAL_FILE).exists());
    Ok(())
}

/// Stages one upstream baseline capsule of `bundle` at `path`, as a transaction would.
fn stage_baseline(
    path: &Path,
    resource_id: &str,
    bundle: &[BundleContent],
) -> Result<String, Box<dyn std::error::Error>> {
    let manifest = manifest_for(bundle)?;
    let capsule_id = super::super::upstream::upstream_baseline_capsule_id(
        "source-1",
        resource_id,
        BundleDigest::of_manifest(&manifest).as_str(),
    );
    super::super::upstream::write_upstream_capsule_stage(
        &path.join(&capsule_id),
        &super::super::upstream::UpstreamCapsuleWrite {
            capsule_id: capsule_id.clone(),
            owner: super::super::upstream::UpstreamBaselineOwner {
                source_id: "source-1".into(),
                resource_id: resource_id.into(),
            },
            bundle,
            manifest: &manifest,
        },
        &mut StagedFileReuse::default(),
    )?;
    Ok(capsule_id)
}

fn skill_bundle(content: &[u8]) -> Vec<BundleContent> {
    vec![BundleContent {
        relative_path: "SKILL.md".into(),
        content: content.to_vec(),
        executable: false,
        media_type: "text/markdown".into(),
    }]
}

#[test]
fn recovery_removes_the_capsule_of_an_uncommitted_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let capsules_root = root.path().join(NATIVE_CAPSULES_DIR);
    ensure_directory(&capsules_root)?;
    let capsule_id = stage_baseline(&capsules_root, "resource-1", &skill_bundle(b"# Old\n"))?;
    let orphan = capsules_root.join(&capsule_id);
    write_journal(
        root.path(),
        &TransactionJournal {
            transaction_id: "orphaned-capsule".into(),
            bundles: Vec::new(),
            capsules: vec![TransactionCapsule {
                capsule_id,
                had_capsule: false,
            }],
            resource_id: None,
            stage_name: None,
            had_canonical: None,
            authority_operation_id: Some("orphaned-capsule".into()),
        },
    )?;

    recover_authoring(root.path())?;
    assert!(!orphan.exists());
    assert!(!root.path().join(JOURNAL_FILE).exists());
    Ok(())
}

#[test]
fn recovers_partial_multi_member_capsules_idempotently() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let capsules_root = root.path().join(NATIVE_CAPSULES_DIR);
    ensure_directory(&capsules_root)?;
    let first_id = stage_baseline(&capsules_root, "resource-1", &skill_bundle(b"# First\n"))?;
    let stage_root = capsules_root.join(".capsules-partial-batch.tmp");
    ensure_directory(&stage_root)?;
    let second_id = stage_baseline(&stage_root, "resource-2", &skill_bundle(b"# Second\n"))?;
    write_journal(
        root.path(),
        &TransactionJournal {
            transaction_id: "partial-batch".into(),
            bundles: Vec::new(),
            capsules: vec![
                TransactionCapsule {
                    capsule_id: first_id.clone(),
                    had_capsule: false,
                },
                TransactionCapsule {
                    capsule_id: second_id.clone(),
                    had_capsule: false,
                },
            ],
            resource_id: None,
            stage_name: None,
            had_canonical: None,
            authority_operation_id: Some("partial-batch".into()),
        },
    )?;

    recover_authoring(root.path())?;
    assert!(!capsules_root.join(&first_id).exists());
    assert!(!capsules_root.join(&second_id).exists());
    assert!(!stage_root.exists());
    assert!(!root.path().join(JOURNAL_FILE).exists());
    recover_authoring(root.path())?;
    assert!(!capsules_root.join(&first_id).exists());
    assert!(!capsules_root.join(&second_id).exists());
    Ok(())
}

/// Commits a create and an update, then rebuilds the crash window between the `SQLite` authority
/// commit and the journal recording `AuthorityCommitted`: the previous bundle is still backed up
/// and the journal still names the committed operation.
fn authority_committed_crash_window()
-> Result<(tempfile::TempDir, Resource, PathBuf), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-create", "tx-update"]);
    let created = service.create_resource(root.path(), skill_input("Committed", "original"))?;
    service.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: created.id.clone(),
            name: created.name.clone(),
            description: created.description.clone(),
            content: "committed".into(),
            tags: Vec::new(),
        },
    )?;
    let operation_id = LibraryStore::open(root.path())?
        .authoritative_operation_id()?
        .ok_or("the update committed no authority operation")?;
    let resource_root = root.path().join(RESOURCES_DIR).join(&created.id);
    let backup = resource_root.join(CANONICAL_BACKUP_DIR);
    fs::create_dir(&backup)?;
    fs::write(backup.join("SKILL.md"), "original")?;
    write_journal(
        root.path(),
        &TransactionJournal {
            transaction_id: operation_id.clone(),
            bundles: vec![TransactionBundle {
                resource_id: created.id.to_string(),
                had_canonical: true,
                remove_canonical: false,
            }],
            capsules: Vec::new(),
            resource_id: None,
            stage_name: None,
            had_canonical: None,
            authority_operation_id: Some(operation_id),
        },
    )?;
    Ok((root, created, resource_root))
}

#[test]
fn rolls_forward_an_authority_commit_the_journal_did_not_record()
-> Result<(), Box<dyn std::error::Error>> {
    let (root, _, resource_root) = authority_committed_crash_window()?;

    recover_authoring(root.path())?;

    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].entrypoint_content,
        "committed"
    );
    assert!(!resource_root.join(CANONICAL_BACKUP_DIR).exists());
    assert!(!root.path().join(JOURNAL_FILE).exists());
    Ok(())
}

#[test]
fn a_committed_authority_without_its_canonical_bundle_requires_recovery()
-> Result<(), Box<dyn std::error::Error>> {
    let (root, _, resource_root) = authority_committed_crash_window()?;
    fs::remove_dir_all(resource_root.join(CANONICAL_DIR))?;

    assert!(matches!(
        recover_authoring(root.path()),
        Err(AuthoringError::RecoveryRequired(_))
    ));
    // Nothing is guessed: the backup and the journal stay for explicit recovery.
    assert!(resource_root.join(CANONICAL_BACKUP_DIR).exists());
    assert!(root.path().join(JOURNAL_FILE).exists());
    Ok(())
}

#[test]
fn restores_the_backup_of_a_transaction_interrupted_after_backing_up()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1"]);
    let created = service.create_resource(root.path(), skill_input("Backed Up", "original"))?;
    let resource_root = root.path().join(RESOURCES_DIR).join(&created.id);
    let stage_name = ".canonical-backed-up.tmp";
    fs::create_dir(resource_root.join(stage_name))?;
    fs::write(
        resource_root.join(stage_name).join("SKILL.md"),
        "uncommitted",
    )?;
    fs::rename(
        resource_root.join(CANONICAL_DIR),
        resource_root.join(CANONICAL_BACKUP_DIR),
    )?;
    write_journal(
        root.path(),
        &TransactionJournal {
            transaction_id: "backed-up".to_owned(),
            bundles: Vec::new(),
            capsules: Vec::new(),
            resource_id: Some(created.id.to_string()),
            stage_name: Some(stage_name.to_owned()),
            had_canonical: Some(true),
            authority_operation_id: Some("backed-up".to_owned()),
        },
    )?;

    recover_authoring(root.path())?;

    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].entrypoint_content,
        "original"
    );
    assert!(!resource_root.join(CANONICAL_BACKUP_DIR).exists());
    assert!(!resource_root.join(stage_name).exists());
    assert!(!root.path().join(JOURNAL_FILE).exists());
    Ok(())
}

#[test]
fn discards_a_journal_written_before_any_bundle_changed() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1"]);
    let created = service.create_resource(root.path(), skill_input("Preparing", "original"))?;
    write_journal(
        root.path(),
        &TransactionJournal {
            transaction_id: "preparing".to_owned(),
            bundles: vec![TransactionBundle {
                resource_id: created.id.to_string(),
                had_canonical: true,
                remove_canonical: false,
            }],
            capsules: Vec::new(),
            resource_id: None,
            stage_name: None,
            had_canonical: None,
            authority_operation_id: Some("preparing".to_owned()),
        },
    )?;

    recover_authoring(root.path())?;

    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].entrypoint_content,
        "original"
    );
    assert!(!root.path().join(JOURNAL_FILE).exists());
    Ok(())
}

/// A write whose authority committed is a success even when the I/O after the commit fails:
/// recovery finalises it, so the caller must not hear a failure for a durable change.
#[test]
fn a_failure_after_the_authority_commit_reports_the_committed_write()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-create", "tx-update"]);
    let created = service.create_resource(root.path(), skill_input("Committed", "original"))?;
    super::super::bundle_transaction::FAIL_AFTER
        .with(|fail| fail.set(Some(Checkpoint::AuthorityCommitted)));
    let updated = service.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: created.id.clone(),
            name: created.name.clone(),
            description: created.description.clone(),
            content: "committed".into(),
            tags: Vec::new(),
        },
    );
    super::super::bundle_transaction::FAIL_AFTER.with(|fail| fail.set(None));

    assert!(updated.is_ok(), "{updated:?}");
    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].entrypoint_content,
        "committed"
    );
    assert!(!root.path().join(JOURNAL_FILE).exists());
    Ok(())
}

/// A crash mid-rollback (the uncommitted bundle moved aside, the backup not yet restored) leaves
/// `.canonical-<id>.rollback`; the next recovery restores the backup and sweeps that directory.
#[test]
fn recovery_sweeps_a_rollback_left_by_a_crash_mid_rollback()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1"]);
    let created = service.create_resource(root.path(), skill_input("Rolled Back", "original"))?;
    let resource_root = root.path().join(RESOURCES_DIR).join(&created.id);
    let transaction_id = "mid-rollback";
    let rollback = resource_root.join(format!(".canonical-{transaction_id}.rollback"));
    fs::rename(
        resource_root.join(CANONICAL_DIR),
        resource_root.join(CANONICAL_BACKUP_DIR),
    )?;
    fs::create_dir(&rollback)?;
    fs::write(rollback.join("SKILL.md"), "uncommitted")?;
    write_journal(
        root.path(),
        &TransactionJournal {
            transaction_id: transaction_id.to_owned(),
            bundles: vec![TransactionBundle {
                resource_id: created.id.to_string(),
                had_canonical: true,
                remove_canonical: false,
            }],
            capsules: Vec::new(),
            resource_id: None,
            stage_name: None,
            had_canonical: None,
            authority_operation_id: Some(transaction_id.to_owned()),
        },
    )?;

    recover_authoring(root.path())?;

    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].entrypoint_content,
        "original"
    );
    assert!(!root.path().join(JOURNAL_FILE).exists());
    assert!(!rollback.exists(), "the rollback directory was left behind");
    Ok(())
}

/// Cleanup after a committed authority failing again in the error path's recovery still reports
/// the committed write as done; the next lock's recovery finishes the cleanup.
#[test]
fn a_committed_write_whose_cleanup_keeps_failing_still_succeeds()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-create", "tx-update"]);
    let created = service.create_resource(root.path(), skill_input("Committed", "original"))?;
    super::super::bundle_transaction::FAIL_AFTER
        .with(|fail| fail.set(Some(Checkpoint::FinalizingCommitted)));
    let updated = service.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: created.id.clone(),
            name: created.name.clone(),
            description: created.description.clone(),
            content: "committed".into(),
            tags: Vec::new(),
        },
    );
    super::super::bundle_transaction::FAIL_AFTER.with(|fail| fail.set(None));

    assert!(updated.is_ok(), "{updated:?}");
    assert!(root.path().join(JOURNAL_FILE).exists(), "cleanup is left");
    recover_authoring(root.path())?;
    assert!(!root.path().join(JOURNAL_FILE).exists());
    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].entrypoint_content,
        "committed"
    );
    Ok(())
}

/// A journal written now still reads as the pre-Phase 3 journal, which requires `phase`, so a
/// downgraded build can recover it instead of failing every write on `JournalDecode`.
#[test]
fn a_journal_written_now_reads_as_the_previous_build_journal()
-> Result<(), Box<dyn std::error::Error>> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "kebab-case")]
    #[allow(dead_code)]
    enum PreviousPhase {
        Preparing,
        Staged,
        CapsulesSwapped,
        BackedUp,
        BundleSwapped,
        RevisionsPinned,
        AuthorityCommitted,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)]
    struct PreviousBundle {
        resource_id: String,
        had_canonical: bool,
        #[serde(default)]
        remove_canonical: bool,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)]
    struct PreviousJournal {
        transaction_id: String,
        #[serde(default)]
        bundles: Vec<PreviousBundle>,
        #[serde(default)]
        authority_operation_id: Option<String>,
        phase: PreviousPhase,
    }
    let root = tempdir()?;
    write_journal(
        root.path(),
        &TransactionJournal {
            transaction_id: "downgrade".to_owned(),
            bundles: vec![TransactionBundle {
                resource_id: "resource-1".to_owned(),
                had_canonical: true,
                remove_canonical: false,
            }],
            capsules: Vec::new(),
            resource_id: None,
            stage_name: None,
            had_canonical: None,
            authority_operation_id: Some("downgrade".to_owned()),
        },
    )?;
    let previous: PreviousJournal =
        serde_json::from_slice(&fs::read(root.path().join(JOURNAL_FILE))?)?;
    assert_eq!(previous.transaction_id, "downgrade");
    Ok(())
}
