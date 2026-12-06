//! Revision identity, pinning, and parented history.

use super::*;

#[test]
fn a_summary_seals_to_a_frozen_revision_id() -> Result<(), Box<dyn std::error::Error>> {
    let summary = crate::LibraryRevisionSummary {
        resource_id: "resource-1".into(),
        name: "Review".into(),
        description: "Review code".into(),
        kind: ResourceKind::Skill,
        invocation_policy: domain::resource::InvocationPolicy::default(),
        instruction: None,
        version: "1.0.0".into(),
        author: "Kitling".into(),
        entrypoint_path: "SKILL.md".into(),
        bundle_digest: "bundle-1".into(),
        files: vec![domain::resource::ResourceFile {
            relative_path: "SKILL.md".into(),
            digest: "file-1".into(),
            size: 7,
            media_type: "text/markdown".into(),
            executable: false,
        }],
        provenance: RevisionProvenance {
            origin: domain::resource::ResourceOrigin::Created,
            sources: Vec::new(),
        },
        created_at: "2026-08-23T00:00:00Z".into(),
    };
    let device_id = DeviceId::try_new("device-1")?;
    let parents = RevisionParents::ordinary(RevisionId::try_new("parent-1")?);
    let content = crate::revision_content_from_summary(&summary, Some(device_id), parents, true)?;
    let sealed = domain::revision::ResourceRevision::seal(content)?;
    assert_eq!(
        sealed.revision_id().as_str(),
        "sha256:0fd6a3ea4eab8c637d5c59a7034665ebb6061d0f21f26f64d894d9e8ab3bd1ef"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn publishes_pinned_revisions_idempotently_and_retains_parented_history()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(
        root.path(),
        CreateResourceInput {
            description: "Revision metadata".into(),
            tags: vec!["history".into()],
            ..skill_input("Revisioned Skill", "# Revision one")
        },
    )?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    let sources: Vec<NativeSourceRef> = serde_json::from_value(serde_json::json!([{
        "id": "source-1",
        "harness": "codex",
        "scope": "user",
        "projectId": null,
        "logicalPath": "skills/revisioned",
        "realPath": "/Users/example/.codex/skills/revisioned",
        "format": "agent-skill",
        "adoptedDigest": "baseline",
        "status": "in-sync"
    }]))?;
    snapshot.resources[0].replace_sources(sources)?;
    store.publish_authoritative_snapshot(&snapshot, "test-revision-authority")?;
    let page = resource_page(&mut store, "revisioned", None, 0, 25)?;
    let resource_id = page.entries[0].id.clone();
    // Linking a source is machine-local bookkeeping: the head stays the created revision.
    let revisions = store.resource_revisions(&resource_id, 10)?;
    assert_eq!(revisions.len(), 1);
    let first = revisions
        .into_iter()
        .next()
        .ok_or("current resource state was not materialized")?;
    assert!(first.provenance.sources.is_empty());
    assert!(first.content_available);
    assert!(first.parents.is_empty());

    let materialized = store.materialize_revision(&resource_id, first.revision_id().as_str())?;
    assert!(materialized.content_available);
    let files_root = store.revision_files_root(&resource_id, first.revision_id().as_str())?;
    assert_eq!(fs::read(files_root.join("SKILL.md"))?, b"# Revision one");
    assert_eq!(
        store.materialize_revision(&resource_id, first.revision_id().as_str())?,
        materialized
    );

    store.publish_authoritative_snapshot(&snapshot, "test-revision-idempotent")?;
    let stable = store.resource_revisions(&resource_id, 10)?;
    assert_eq!(stable.len(), 1);
    assert!(stable.contains(&materialized));

    ResourceAuthoring::default().update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: crate::test_support::test_id(resource_id.clone()),
            name: "Revisioned Skill 2".into(),
            description: "Revision metadata updated authoritatively".into(),
            content: "# Revision two".into(),
            tags: vec!["history".into(), "updated".into()],
        },
    )?;

    let second = store.resource_revisions(&resource_id, 10)?;
    assert_eq!(second.len(), 2);
    let newest = second
        .first()
        .filter(|revision| revision.name == "Revisioned Skill 2")
        .ok_or("updated revision was not materialized")?;
    assert!(newest.content_available);
    // A content change records the sources linked since the previous version, portably.
    assert_eq!(newest.provenance.sources[0].source_id, "source-1");
    let revision_json = serde_json::to_value(newest)?;
    assert!(
        revision_json["provenance"]["sources"][0]
            .get("realPath")
            .is_none()
    );
    assert_eq!(
        newest.parents.as_slice(),
        std::slice::from_ref(first.revision_id())
    );
    assert!(
        second
            .iter()
            .any(|revision| revision.revision_id() == first.revision_id())
    );
    assert_eq!(
        store
            .resource_revision_page(&ResourceId::try_new(resource_id.clone())?, 1, 1)?
            .len(),
        1
    );
    let updated = store.connection.execute(
        "UPDATE resource_revisions SET created_at_ms = created_at_ms WHERE revision_id = ?1",
        params![newest.revision_id().as_str()],
    );
    assert_eq!(
        updated.as_ref().err().and_then(constraint_message),
        Some("resource revisions are immutable")
    );
    let deleted = store.connection.execute(
        "DELETE FROM resource_revisions WHERE revision_id = ?1",
        params![newest.revision_id().as_str()],
    );
    assert_eq!(
        deleted.as_ref().err().and_then(constraint_message),
        Some("resource revisions are append-only")
    );
    let newest_id = newest.revision_id().clone();
    drop(store);
    let reopened = LibraryStore::open(root.path())?;
    assert_eq!(
        reopened
            .resource_head(&ResourceId::try_new(resource_id.clone())?)?
            .ok_or("reopened Resource lost its head")?
            .revision_id,
        newest_id
    );
    assert!(
        reopened
            .materialize_revision(&resource_id, newest_id.as_str())?
            .content_available
    );
    Ok(())
}

#[test]
fn pins_changed_bundle_before_selecting_its_head() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(
        root.path(),
        CreateResourceInput {
            description: "initial metadata".into(),
            tags: vec!["revision".into()],
            ..skill_input("Pinned first", "# Pinned\n")
        },
    )?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let mut store = LibraryStore::open(root.path())?;
    let old_head = store
        .resource_head(&resource_id)?
        .ok_or("initial Resource did not have a head")?;
    let mut snapshot = store.authoritative_snapshot()?;
    let current = &mut snapshot.resources[0];
    current.update_metadata(
        current.name.clone(),
        current.slug.to_string(),
        "changed metadata".into(),
        current.tags.clone(),
    )?;

    let prepared = store.prepare_revision_publication(&snapshot, &RevisionOrigins::default())?;
    let planned = prepared
        .changes
        .first()
        .ok_or("changed Resource did not prepare a revision")?;
    assert_eq!(store.resource_head(&resource_id)?, Some(old_head));
    assert!(
        store
            .revision_files_root(
                resource_id.as_str(),
                planned.revision.revision_id().as_str()
            )?
            .join("SKILL.md")
            .is_file()
    );
    store.publish_authoritative_snapshot_prepared(&snapshot, "pin-before-head", &prepared)?;
    assert_eq!(
        store
            .resource_head(&resource_id)?
            .ok_or("published Resource did not select the prepared head")?
            .revision_id,
        *planned.revision.revision_id()
    );
    let pinned_entrypoint = store
        .revision_files_root(
            resource_id.as_str(),
            planned.revision.revision_id().as_str(),
        )?
        .join("SKILL.md");
    drop(store);
    fs::remove_file(&pinned_entrypoint)?;
    let reopened = LibraryStore::open(root.path())?;
    let head = reopened.resource_head(&resource_id);
    assert!(
        matches!(&head, Err(LibraryError::Read { path, source })
            if *path == pinned_entrypoint && source.kind() == std::io::ErrorKind::NotFound),
        "{head:?}"
    );
    Ok(())
}

#[test]
fn stale_prepared_revision_publication_is_a_conflict() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(
        root.path(),
        CreateResourceInput {
            description: "initial metadata".into(),
            tags: vec!["revision".into()],
            ..skill_input("Contended", "# Contended\n")
        },
    )?;
    let mut store = LibraryStore::open(root.path())?;
    let mut stale_snapshot = store.authoritative_snapshot()?;
    let mut winning_snapshot = stale_snapshot.clone();
    for (snapshot, description) in [
        (&mut stale_snapshot, "stale metadata"),
        (&mut winning_snapshot, "winning metadata"),
    ] {
        let resource = &mut snapshot.resources[0];
        resource.update_metadata(
            resource.name.clone(),
            resource.slug.to_string(),
            description.into(),
            resource.tags.clone(),
        )?;
    }

    let stale = store.prepare_revision_publication(&stale_snapshot, &RevisionOrigins::default())?;
    store.publish_authoritative_snapshot(&winning_snapshot, "winning-publication")?;
    let error = store
        .publish_authoritative_snapshot_prepared(&stale_snapshot, "stale-publication", &stale)
        .err()
        .ok_or("a publication prepared against a superseded head was accepted")?;

    assert!(
        matches!(
            &error,
            LibraryError::Conflict(message)
                if message.contains("head changed during revision publication")
        ),
        "{error}"
    );
    assert!(error.to_string().starts_with("invalid library: "));
    Ok(())
}

#[cfg(unix)]
#[test]
fn revision_pin_write_failures_are_reported_as_write_errors()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt as _;

    let root = tempdir()?;
    let resource = create_test_resource(
        root.path(),
        CreateResourceInput {
            description: "initial metadata".into(),
            tags: vec!["revision".into()],
            ..skill_input("Unwritable", "# Unwritable\n")
        },
    )?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    let current = &mut snapshot.resources[0];
    current.update_metadata(
        current.name.clone(),
        current.slug.to_string(),
        "changed metadata".into(),
        current.tags.clone(),
    )?;
    let resource_revisions = root.path().join(REVISIONS_DIR).join(&resource.id);
    fs::set_permissions(&resource_revisions, fs::Permissions::from_mode(0o555))?;
    let result = store.prepare_revision_publication(&snapshot, &RevisionOrigins::default());
    fs::set_permissions(&resource_revisions, fs::Permissions::from_mode(0o755))?;

    let error = result
        .err()
        .ok_or("pinning into a read-only revision directory succeeded")?;
    assert!(
        matches!(
            &error,
            LibraryError::Write { path, source }
                if path.starts_with(&resource_revisions)
                    && source.kind() == std::io::ErrorKind::PermissionDenied
        ),
        "{error:?}"
    );
    assert!(error.to_string().starts_with("could not write "));
    Ok(())
}

#[test]
fn stored_revisions_are_verified_against_their_identity_on_read()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(
        root.path(),
        CreateResourceInput {
            description: "Revision metadata".into(),
            ..skill_input("Verified Skill", "# Verified")
        },
    )?;
    let mut store = LibraryStore::open(root.path())?;
    let resource_id = ResourceId::try_new(
        resource_page(&mut store, "verified", None, 0, 25)?.entries[0]
            .id
            .clone(),
    )?;
    let head = store
        .resource_head(&resource_id)?
        .ok_or("created Resource has no head")?
        .revision_id;
    assert!(head.as_str().starts_with("sha256:"));
    assert_eq!(store.resource_revision(&head)?.revision_id(), &head);

    // Simulate out-of-band corruption that bypasses the immutability trigger.
    store
        .connection
        .execute("DROP TRIGGER resource_revisions_immutable_update", [])?;
    store.connection.execute(
        "UPDATE resource_revisions SET payload_json = json_set(payload_json, '$.name', 'Forged')
         WHERE revision_id = ?1",
        params![head.as_str()],
    )?;
    let forged = store.resource_revision(&head);
    assert!(
        validation_error(&forged).is_some_and(|error| error.field == "revisionId"
            && error.message == "Resource revision identity does not match its content"),
        "{forged:?}"
    );
    Ok(())
}

#[test]
fn deleting_a_resource_deletes_its_history_rows_and_revision_files()
-> Result<(), Box<dyn std::error::Error>> {
    const REVISIONS: &str = "SELECT COUNT(*) FROM resource_revisions WHERE resource_id = ?1";
    const PARENTS: &str = "SELECT COUNT(*) FROM revision_parents AS edge
         JOIN resource_revisions AS child ON child.revision_id = edge.child_revision_id
         WHERE child.resource_id = ?1";
    const ALL_PARENTS: &str = "SELECT COUNT(*) FROM revision_parents WHERE ?1 IS NOT NULL";
    const HEADS: &str = "SELECT COUNT(*) FROM resource_heads WHERE resource_id = ?1";
    let root = tempdir()?;
    let removed = create_test_resource(root.path(), skill_input("Removed", "# One"))?;
    let kept = create_test_resource(root.path(), skill_input("Kept", "# Kept"))?;
    // A second revision gives the removed Resource a parent edge.
    let updated = ResourceAuthoring::default().update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: removed.id.clone(),
            name: removed.name.clone(),
            description: removed.description.clone(),
            content: "# Two".into(),
            tags: removed.tags.clone(),
        },
    )?;
    let count = |store: &LibraryStore, sql: &str, id: &str| -> rusqlite::Result<i64> {
        store
            .connection
            .query_row(sql, params![id], |row| row.get(0))
    };
    let store = LibraryStore::open(root.path())?;
    assert_eq!(count(&store, REVISIONS, &removed.id)?, 2);
    assert_eq!(count(&store, PARENTS, &removed.id)?, 1);
    let parents_before = count(&store, ALL_PARENTS, "")?;
    drop(store);
    let removed_files = root.path().join(REVISIONS_DIR).join(&removed.id);
    let kept_files = root.path().join(REVISIONS_DIR).join(&kept.id);
    assert!(removed_files.is_dir() && kept_files.is_dir());

    let mut session = LibraryWriteSession::acquire(root.path())?;
    session.remove_canonical_resource(&removed.id, &updated.bundle_digest)?;
    drop(session);

    let store = LibraryStore::open(root.path())?;
    assert_eq!(count(&store, REVISIONS, &removed.id)?, 0);
    assert_eq!(count(&store, ALL_PARENTS, "")?, parents_before - 1);
    assert_eq!(count(&store, HEADS, &removed.id)?, 0);
    assert!(
        !removed_files.exists(),
        "revision files outlived their Resource"
    );
    // The other Resource's history is untouched and still verifies.
    assert_eq!(count(&store, REVISIONS, &kept.id)?, 1);
    assert!(kept_files.is_dir());
    let mut store = store;
    assert_eq!(store.resource_revisions(&kept.id, 10)?.len(), 1);
    Ok(())
}

#[test]
fn a_revision_cannot_be_deleted_while_its_resource_exists() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Guarded", "# Guarded"))?;
    let store = LibraryStore::open(root.path())?;
    let deleted = store.connection.execute(
        "DELETE FROM resource_revisions WHERE resource_id = ?1",
        params![resource.id.as_str()],
    );
    assert!(
        deleted
            .as_ref()
            .is_err_and(|error| error.to_string().contains("append-only")),
        "{deleted:?}"
    );
    Ok(())
}

#[test]
fn the_sweep_removes_revision_files_left_without_a_resource()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let kept = create_test_resource(root.path(), skill_input("Kept", "# Kept"))?;
    // What a crash between a deleting commit and its file removal leaves behind.
    let leftover = root.path().join(REVISIONS_DIR).join("resource-gone");
    fs::create_dir_all(leftover.join("revision").join(REVISION_FILES_DIR))?;
    let store = LibraryStore::open(root.path())?;
    assert_eq!(
        super::super::revisions::sweep_orphan_revision_files(root.path(), &store.connection)?,
        1
    );
    assert!(!leftover.exists());
    assert!(root.path().join(REVISIONS_DIR).join(&kept.id).is_dir());
    Ok(())
}

#[test]
fn a_saved_copy_cannot_become_the_head_or_be_deleted_on_its_own()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Guarded", "# Guarded\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let head = crate::test_support::head_revision_id(root.path(), &resource.id)?;
    let source = crate::test_support::source_ref(
        "source-cursor",
        HarnessId::Cursor,
        "/Users/ada/.cursor/skills/guarded",
    );
    let crate::authoring::SavedCopyOutcome::Saved(saved) = ResourceAuthoring::default()
        .save_copy_revision(
            root.path(),
            &resource_id,
            &head,
            (&source, HarnessId::Cursor),
            vec![crate::authoring::AdoptedResourceFile {
                relative_path: "SKILL.md".into(),
                content: b"# Cursor copy\n".to_vec(),
                executable: false,
                media_type: "text/markdown".into(),
            }],
        )?
    else {
        return Err("expected saved copy".into());
    };
    let store = LibraryStore::open(root.path())?;
    let updated = store.connection.execute(
        "UPDATE resource_heads SET revision_id = ?1 WHERE resource_id = ?2",
        params![saved.revision_id().as_str(), resource.id.as_str()],
    );
    assert!(
        updated
            .as_ref()
            .is_err_and(|error| error.to_string().contains("saved copy")),
        "UPDATE trigger must reject a saved copy as head: {updated:?}"
    );
    let deleted = store.connection.execute(
        "DELETE FROM resource_revisions WHERE revision_id = ?1",
        params![saved.revision_id().as_str()],
    );
    assert!(
        deleted
            .as_ref()
            .is_err_and(|error| error.to_string().contains("append-only")),
        "saved copy must not be deletable while its Resource exists: {deleted:?}"
    );
    store.connection.execute(
        "DELETE FROM resource_heads WHERE resource_id = ?1",
        params![resource.id.as_str()],
    )?;
    let inserted = store.connection.execute(
        "INSERT INTO resource_heads (resource_id, revision_id) VALUES (?1, ?2)",
        params![resource.id.as_str(), saved.revision_id().as_str()],
    );
    assert!(
        inserted
            .as_ref()
            .is_err_and(|error| error.to_string().contains("saved copy")),
        "INSERT trigger must reject a saved copy as head: {inserted:?}"
    );
    Ok(())
}
