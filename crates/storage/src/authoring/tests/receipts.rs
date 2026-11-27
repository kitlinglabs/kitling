//! Installation receipt metadata updates.

use super::*;

#[test]
#[allow(clippy::too_many_lines)]
fn installation_receipts_update_only_metadata_atomically() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let service = author(&["unrelated", "resource-1", "tx-1", "tx-2", "tx-3"]);
    let unrelated =
        service.create_resource(root.path(), skill_input("Unrelated Skill", "# Unrelated\n"))?;
    let resource = service.create_resource(
        root.path(),
        skill_input("Installable Skill", "# Installable\n"),
    )?;
    let mut snapshot = load_authority_snapshot(root.path())?;
    snapshot.targets.push(domain::installation::HarnessTarget {
        id: crate::test_support::test_id("codex-user"),
        harness: domain::harness::HarnessId::Codex,
        scope: domain::resource::Scope::User,
        label: "Codex user".to_owned(),
        root_path: root.path().join("target").display().to_string(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    });
    commit_metadata(
        &mut LibraryWriteSession::acquire(root.path())?,
        &snapshot,
        &RevisionOrigins::default(),
    )?;

    let unrelated_installation = InstallationReceipt {
        id: crate::test_support::test_id("install-unrelated"),
        resource_id: unrelated.id.clone(),
        target_id: crate::test_support::test_id("codex-user"),
        harness: domain::harness::HarnessId::Codex,
        scope: domain::resource::Scope::User,
        target_label: "Codex user".to_owned(),
        absolute_path: root
            .path()
            .join("target/UNRELATED.md")
            .display()
            .to_string(),
        artifact_root: root.path().join("target").display().to_string(),
        digest: "unrelated-receipt".to_owned(),
        files: Vec::new(),
        installed_at: "2026-08-08T12:34:56.789Z".to_owned(),
        status: domain::installation::InstallationStatus::InSync,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    };
    record_installation(
        root.path(),
        unrelated_installation,
        &InstallationPrecondition {
            expected_bundle_digest: unrelated.bundle_digest.to_string(),
            expected_target_root: root.path().join("target").display().to_string(),
        },
    )?;

    let installation = InstallationReceipt {
        id: crate::test_support::test_id("install-1"),
        resource_id: resource.id.clone(),
        target_id: crate::test_support::test_id("codex-user"),
        harness: domain::harness::HarnessId::Codex,
        scope: domain::resource::Scope::User,
        target_label: "Codex user".to_owned(),
        absolute_path: root.path().join("target/SKILL.md").display().to_string(),
        artifact_root: root.path().join("target").display().to_string(),
        digest: "receipt".to_owned(),
        files: Vec::new(),
        installed_at: "2026-08-08T12:34:56.789Z".to_owned(),
        status: domain::installation::InstallationStatus::InSync,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    };
    let installed = record_installation(
        root.path(),
        installation.clone(),
        &InstallationPrecondition {
            expected_bundle_digest: resource.bundle_digest.to_string(),
            expected_target_root: root.path().join("target").display().to_string(),
        },
    )?;
    assert_eq!(installed.installation_receipts.len(), 2);
    assert_eq!(installed.history[0].action, ChangeKind::Create);
    assert_eq!(installed.resources[0], resource);
    assert!(!root.path().join(crate::STATE_FILE).exists());

    let rendered_metadata_update = service.update_resource(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: resource.id.clone(),
            name: resource.name.clone(),
            description: "Updated install preview".to_owned(),
            content: resource.entrypoint_content.clone(),
            tags: resource.tags.clone(),
        },
        &domain::lineage::Precondition::Head(head_revision_id(root.path(), &resource.id)?),
    )?;
    assert_eq!(
        rendered_metadata_update.bundle_digest,
        resource.bundle_digest
    );
    let receipts = load_authority_snapshot(root.path())?.installation_receipts;
    assert_eq!(
        receipts
            .iter()
            .find(|receipt| receipt.resource_id == resource.id)
            .map(|receipt| receipt.status),
        Some(domain::installation::InstallationStatus::Outdated)
    );
    assert_eq!(
        receipts
            .iter()
            .find(|receipt| receipt.resource_id == unrelated.id)
            .map(|receipt| receipt.status),
        Some(domain::installation::InstallationStatus::InSync)
    );
    record_installation(
        root.path(),
        installation.clone(),
        &InstallationPrecondition {
            expected_bundle_digest: rendered_metadata_update.bundle_digest.to_string(),
            expected_target_root: root.path().join("target").display().to_string(),
        },
    )?;

    let updated_resource = service.update_resource(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: resource.id.clone(),
            name: resource.name.clone(),
            description: rendered_metadata_update.description.clone(),
            content: "# Changed after install\n".to_owned(),
            tags: rendered_metadata_update.tags.clone(),
        },
        &domain::lineage::Precondition::Head(head_revision_id(root.path(), &resource.id)?),
    )?;
    let receipts = load_authority_snapshot(root.path())?.installation_receipts;
    assert_eq!(
        receipts
            .iter()
            .find(|receipt| receipt.resource_id == resource.id)
            .map(|receipt| receipt.status),
        Some(domain::installation::InstallationStatus::Outdated)
    );
    assert_eq!(
        receipts
            .iter()
            .find(|receipt| receipt.resource_id == unrelated.id)
            .map(|receipt| receipt.status),
        Some(domain::installation::InstallationStatus::InSync)
    );

    let mut replacement = installation.clone();
    replacement.digest = "new-receipt".to_owned();
    replacement.installed_at = "2026-08-08T13:00:00.000Z".to_owned();
    let replaced = record_installation(
        root.path(),
        replacement,
        &InstallationPrecondition {
            expected_bundle_digest: updated_resource.bundle_digest.to_string(),
            expected_target_root: root.path().join("target").display().to_string(),
        },
    )?;
    service.update_resource(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: updated_resource.id.clone(),
            name: updated_resource.name.clone(),
            description: updated_resource.description.clone(),
            content: "# Changed after install\n".to_owned(),
            tags: updated_resource.tags.clone(),
        },
        &domain::lineage::Precondition::Head(head_revision_id(root.path(), &updated_resource.id)?),
    )?;
    assert_eq!(
        load_authority_snapshot(root.path())?
            .installation_receipts
            .iter()
            .find(|receipt| receipt.resource_id == resource.id)
            .map(|receipt| receipt.status),
        Some(domain::installation::InstallationStatus::InSync)
    );
    assert!(matches!(
        record_installation_removal(root.path(), &installation),
        Err(AuthoringError::Conflict(_))
    ));
    let replacement_receipt = replaced
        .installation_receipts
        .iter()
        .find(|receipt| receipt.resource_id == resource.id)
        .cloned()
        .ok_or("replacement receipt missing")?;
    let removed = record_installation_removal(root.path(), &replacement_receipt)?;
    assert_eq!(removed.installation_receipts.len(), 1);
    assert_eq!(removed.installation_receipts[0].resource_id, unrelated.id);
    assert_eq!(removed.history[0].action, ChangeKind::Remove);
    assert_eq!(removed.resources[0], updated_resource);
    Ok(())
}
