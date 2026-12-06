//! The authority tables, typed snapshots, and fail-closed payload validation.

use super::*;

#[test]
fn receipt_validation_verifies_only_the_installation_group_resources()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let create = |name: &str| create_test_resource(root.path(), skill_input(name, "# Original"));
    let affected = create("Affected")?;
    let unrelated = create("Unrelated")?;
    let store = LibraryStore::open(root.path())?;
    let fingerprint = || crate::test_support::authority_fingerprint(&store.connection);
    let before = fingerprint()?;
    let tamper = |resource: &Resource| {
        fs::write(
            root.path()
                .join("resources")
                .join(&resource.id)
                .join("canonical")
                .join(&resource.entrypoint_path),
            "tampered",
        )
    };
    store.verify_receipt_resources(&[affected.id.as_str()])?;
    tamper(&unrelated)?;
    store
        .verify_receipt_resources(&[affected.id.as_str()])
        .map_err(|error| {
            format!(
                "an unrelated Resource's bytes must not be rehashed for a receipt write: {error}"
            )
        })?;
    tamper(&affected)?;
    let verified = store.verify_receipt_resources(&[affected.id.as_str()]);
    let tampered = Path::new(affected.id.as_str())
        .join("canonical")
        .join(&affected.entrypoint_path);
    assert!(
        matches!(&verified, Err(LibraryError::SizeMismatch { path, actual: 8, .. })
            if path.ends_with(&tampered)),
        "{verified:?}"
    );
    assert_eq!(fingerprint()?, before);
    Ok(())
}

#[test]
fn authority_publication_applies_changed_and_removed_rows() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Diffed", "# Diffed\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    let projects: Vec<Project> = serde_json::from_value(serde_json::json!([
        {"id": "project-a", "name": "A", "path": "/a", "resourceIds": [resource.id.clone()]},
        {"id": "project-b", "name": "B", "path": "/b", "resourceIds": []}
    ]))?;
    snapshot.projects = projects;
    store.publish_authoritative_snapshot(&snapshot, "diff-1")?;
    snapshot.projects[1].name = "B renamed".into();
    store.publish_authoritative_snapshot(&snapshot, "diff-2")?;
    store.validate_current_schema()?;
    assert_eq!(store.projects()?[1].name, "B renamed");

    snapshot.projects.remove(0);
    store.publish_authoritative_snapshot(&snapshot, "diff-3")?;
    let projects = store.projects()?;
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].id, "project-b");
    assert_eq!(
        store
            .connection
            .query_row("SELECT COUNT(*) FROM project_resources", [], |row| row
                .get::<_, i64>(0))?,
        0
    );
    store.validate_current_schema()?;
    Ok(())
}

fn authority_snapshot(resource: &Resource) -> Result<LibrarySnapshot, serde_json::Error> {
    serde_json::from_value(serde_json::json!({
        "schemaVersion": CURRENT_PORTABLE_PACKAGE_VERSION,
        "resources": [serde_json::to_value(resource)?],
        "projects": [{
            "id": "project-1",
            "name": "Project",
            "path": "/project",
            "resourceIds": [resource.id.clone()]
        }],
        "targets": [{
            "id": "target-1",
            "harness": "codex",
            "scope": "user",
            "label": "Codex",
            "rootPath": "/target",
            "projectId": null,
            "available": true
        }],
        "installations": [{
            "id": "installation-1",
            "resourceId": resource.id.clone(),
            "targetId": "target-1",
            "harness": "codex",
            "scope": "user",
            "targetLabel": "Codex",
            "absolutePath": "/target/SKILL.md",
            "artifactRoot": "/target",
            "digest": resource.bundle_digest.clone(),
            "files": [],
            "installedAt": "2026-08-12T00:00:00Z",
            "status": "in-sync"
        }],
        "history": [{
            "id": "history-1",
            "resourceId": resource.id.clone(),
            "targetId": "target-1",
            "action": "create",
            "path": "/target",
            "timestamp": "2026-08-12T00:00:00Z",
            "summary": "Installed resource"
        }],
        "harnesses": []
    }))
}

#[test]
fn authority_tables_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(
        root.path(),
        skill_input("Membership Resource", "# Membership\n"),
    )?;
    let snapshot = authority_snapshot(&resource)?;
    let mut store = LibraryStore::open(root.path())?;
    store.publish_authoritative_snapshot(&snapshot, "test-authority-tables")?;

    store.validate_current_schema()?;
    let ids = |ids: Vec<&str>| ids.into_iter().map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(
        ids(store
            .projects()?
            .iter()
            .map(|project| project.id.as_str())
            .collect()),
        ["project-1"]
    );
    assert_eq!(
        store
            .project("project-1")?
            .map(|project| project.resource_ids),
        Some(vec![resource.id.to_string()])
    );
    assert!(store.project("missing-project")?.is_none());
    assert_eq!(
        ids(store
            .targets()?
            .iter()
            .map(|target| target.id.as_str())
            .collect()),
        ["target-1"]
    );
    assert_eq!(
        store.target("target-1")?.map(|target| target.label),
        Some("Codex".to_owned())
    );
    assert!(store.target("missing-target")?.is_none());
    let installations = store.installations_for_resource(resource.id.as_str())?;
    assert_eq!(
        ids(installations
            .iter()
            .map(|receipt| receipt.id.as_str())
            .collect()),
        ["installation-1"]
    );
    assert!(
        store
            .installations_for_resource("missing-resource")?
            .is_empty()
    );
    assert_eq!(
        ids(store
            .history()?
            .iter()
            .map(|entry| entry.id.as_str())
            .collect()),
        ["history-1"]
    );

    // The foreign keys refuse a membership of a missing Resource or Project outright.
    for (project_id, resource_id) in [
        ("project-1", "resource-2"),
        ("missing-project", resource.id.as_str()),
    ] {
        let refused = store.connection.execute(
            "UPDATE project_resources SET project_id = ?1, resource_id = ?2
                 WHERE project_id = 'project-1' AND resource_id = ?3",
            params![project_id, resource_id, resource.id.as_str()],
        );
        assert_eq!(
            refused.as_ref().err().and_then(constraint_message),
            Some("FOREIGN KEY constraint failed"),
            "{project_id} {resource_id}"
        );
    }
    Ok(())
}

#[test]
fn authoritative_snapshot_reconstructs_typed_state() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let created = create_test_resource(
        root.path(),
        skill_input("Authoritative Skill", "# Authoritative\n"),
    )?;
    let snapshot = authority_snapshot(&created)?;
    let mut store = LibraryStore::open(root.path())?;
    store.publish_authoritative_snapshot(&snapshot, "test-authoritative-snapshot")?;

    let snapshot = store.authoritative_snapshot()?;
    assert_eq!(snapshot.resources, vec![created]);
    assert_eq!(snapshot.projects[0].id, "project-1");
    assert_eq!(snapshot.targets[0].id, "target-1");
    assert_eq!(snapshot.installation_receipts[0].id, "installation-1");
    assert_eq!(snapshot.history[0].id, "history-1");
    assert!(snapshot.harnesses.is_empty());
    assert_eq!(snapshot.ignored_source_paths, None);
    Ok(())
}

#[test]
fn authoritative_metadata_snapshot_uses_indexed_payload_without_canonical_reads()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let created = create_test_resource(
        root.path(),
        skill_input("Metadata-only Skill", "# Metadata only"),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    fs::remove_file(
        root.path()
            .join("resources")
            .join(&created.id)
            .join("canonical")
            .join(&created.entrypoint_path),
    )?;

    let metadata = store.authoritative_metadata_snapshot()?;
    assert_eq!(metadata.resources.len(), 1);
    assert_eq!(metadata.resources[0].id, created.id);
    assert!(metadata.resources[0].entrypoint_content.is_empty());
    assert_eq!(metadata.resources[0].files, created.files);
    let snapshot = store.authoritative_snapshot();
    assert!(
        matches!(&snapshot, Err(LibraryError::Read { path, source })
            if source.kind() == std::io::ErrorKind::NotFound
                && path.ends_with(Path::new("canonical").join(&created.entrypoint_path))),
        "{snapshot:?}"
    );
    Ok(())
}

#[test]
fn clearing_source_delivery_digest_keeps_resource_and_source_authority_in_sync()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("Delivered Skill", "# Delivered\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    let resource = &mut snapshot.resources[0];
    let mut source = NativeSourceRef {
        real_path: "/native/skills/delivered/SKILL.md".into(),
        adopted_digest: resource.bundle_digest.to_string(),
        delivered_bundle_digest: Some(resource.bundle_digest.to_string()),
        ..source_ref("source-1", HarnessId::Codex, "skills/delivered/SKILL.md")
    };
    resource.replace_sources(vec![source.clone()])?;
    store.publish_authoritative_snapshot(&snapshot, "source-delivery-recorded")?;
    assert!(store.authoritative_metadata_snapshot().is_ok());

    source.delivered_bundle_digest = None;
    snapshot.resources[0].replace_sources(vec![source])?;
    store.publish_authoritative_snapshot(&snapshot, "source-delivery-cleared")?;
    let refreshed = store.authoritative_metadata_snapshot()?;
    assert_eq!(
        refreshed.resources[0].sources[0].delivered_bundle_digest,
        None
    );
    Ok(())
}

#[test]
fn malformed_durable_resource_payload_fails_closed() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let created = create_test_resource(
        root.path(),
        skill_input("Malformed Payload Skill", "# Payload"),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    store.validate_current_schema()?;
    let Err(error) = store.connection.execute(
        "UPDATE resources SET payload_json = '{' WHERE id = ?1",
        params![created.id.as_str()],
    ) else {
        return Err("invalid JSON was accepted by the resource payload constraint".into());
    };
    // The generated `instruction_placement` column reads the payload first, so malformed JSON
    // is refused there before the `payload_json` CHECK runs.
    assert!(matches!(
        error,
        rusqlite::Error::SqliteFailure(_, Some(message))
            if message.contains("payload_json") || message.contains("malformed JSON")
    ));

    assert_eq!(
        store
            .resource(&created.id)?
            .map(|resource| resource.id.clone()),
        Some(created.id.clone())
    );
    Ok(())
}

#[test]
fn invalid_durable_resource_invariants_fail_closed() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let created = create_test_resource(
        root.path(),
        skill_input("Invalid Payload Skill", "# Payload"),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    store.validate_current_schema()?;
    let mut payload = serde_json::to_value(&created)?;
    payload["entrypointPath"] = serde_json::json!("README.md");
    store.connection.execute(
        "UPDATE resources SET payload_json = ?1 WHERE id = ?2",
        params![serde_json::to_string(&payload)?, created.id.as_str()],
    )?;

    assert!(matches!(
        store.resource(&created.id),
        Err(LibraryError::Invalid(message)) if message.contains("payload is invalid")
    ));
    Ok(())
}
