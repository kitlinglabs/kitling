//! Installation receipts: the table's keys, the per-row receipt write, and the stored fields.

use super::*;
use crate::authoring::InstallationPrecondition;
use domain::installation::{LinkedAlias, ReceiptFile, ResourceInstallRoots};

fn user_target(root: &Path) -> HarnessTarget {
    HarnessTarget {
        id: crate::test_support::test_id("codex:user:user"),
        harness: HarnessId::Codex,
        scope: Scope::User,
        label: "Codex".to_owned(),
        root_path: root.display().to_string(),
        install_roots: ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    }
}

fn receipt(resource: &Resource, target: &HarnessTarget, id: &str) -> InstallationReceipt {
    InstallationReceipt {
        id: crate::test_support::test_id(id),
        resource_id: resource.id.clone(),
        target_id: target.id.clone(),
        harness: target.harness,
        scope: target.scope,
        target_label: target.label.clone(),
        absolute_path: format!("{}/{}/SKILL.md", target.root_path, resource.slug),
        artifact_root: format!("{}/{}", target.root_path, resource.slug),
        digest: resource.bundle_digest.to_string(),
        files: Vec::new(),
        installed_at: "2026-08-12T00:00:00.000Z".to_owned(),
        status: InstallationStatus::InSync,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    }
}

/// Records `receipt` for `resource` in `target` through the per-row receipt write.
fn record(
    store: &mut LibraryStore,
    resource: &Resource,
    target: &HarnessTarget,
    receipt: InstallationReceipt,
) -> Result<(), LibraryError> {
    store.record_installation_authoritative(
        receipt,
        target,
        &InstallationPrecondition {
            expected_bundle_digest: resource.bundle_digest.to_string(),
            expected_target_root: target.root_path.clone(),
        },
    )
}

fn installation_count(store: &LibraryStore) -> rusqlite::Result<i64> {
    store
        .connection
        .query_row("SELECT COUNT(*) FROM installations", [], |row| row.get(0))
}

/// A Resource cannot be removed while a receipt for it remains: the deferred key refuses the
/// publication at commit, as an invalid publication rather than a bare `SQLite` error.
#[test]
fn a_publication_that_removes_a_resource_but_keeps_its_receipt_is_refused_at_commit()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let installed = create_test_resource(root.path(), skill_input("Installed", "# Installed\n"))?;
    create_test_resource(root.path(), skill_input("Kept", "# Kept\n"))?;
    let target = user_target(&root.path().join("codex"));
    let mut store = LibraryStore::open(root.path())?;
    record(
        &mut store,
        &installed,
        &target,
        receipt(&installed, &target, "installation-1"),
    )?;

    let mut snapshot = store.authoritative_snapshot()?;
    snapshot
        .resources
        .retain(|resource| resource.id != installed.id);
    let result = store.publish_authoritative_snapshot(&snapshot, "remove-installed");

    assert!(
        matches!(&result, Err(LibraryError::Invalid(message)) if message.contains("references a missing")),
        "{result:?}"
    );
    assert!(store.resource_metadata(&installed.id)?.is_some());
    assert_eq!(installation_count(&store)?, 1);
    Ok(())
}

/// A receipt must agree with its Target's harness, scope and label (the composite key).
#[test]
fn a_receipt_whose_label_differs_from_its_target_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Labelled", "# Labelled\n"))?;
    let target = user_target(&root.path().join("codex"));
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.targets = vec![target.clone()];
    let mut mislabelled = receipt(&resource, &target, "installation-1");
    mislabelled.target_label = "Codex (renamed)".to_owned();
    snapshot.installation_receipts = vec![mislabelled];

    let result = store.publish_authoritative_snapshot(&snapshot, "mislabelled");

    assert!(
        matches!(&result, Err(LibraryError::Invalid(message)) if message.contains("references a missing")),
        "{result:?}"
    );
    assert_eq!(installation_count(&store)?, 0);
    assert!(store.targets()?.is_empty());
    Ok(())
}

/// One Resource has at most one receipt per Target.
#[test]
fn two_receipts_for_one_resource_and_target_are_refused() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Twice", "# Twice\n"))?;
    let target = user_target(&root.path().join("codex"));
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.targets = vec![target.clone()];
    snapshot.installation_receipts = vec![
        receipt(&resource, &target, "installation-1"),
        receipt(&resource, &target, "installation-2"),
    ];

    assert!(
        store
            .publish_authoritative_snapshot(&snapshot, "duplicate-receipts")
            .is_err()
    );
    assert_eq!(installation_count(&store)?, 0);
    Ok(())
}

/// A receipt write changes only its own receipt (and the Target only when it differs); other
/// receipts and authority tables are not rewritten.
#[test]
fn a_receipt_write_touches_only_its_rows() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let first = create_test_resource(root.path(), skill_input("First", "# First\n"))?;
    let second = create_test_resource(root.path(), skill_input("Second", "# Second\n"))?;
    let target = user_target(&root.path().join("codex"));
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects = vec![Project {
        id: "project-1".into(),
        name: "Project".into(),
        path: "/project".into(),
        resource_ids: vec![first.id.to_string()],
    }];
    store.publish_authoritative_snapshot(&snapshot, "add-project")?;
    record(
        &mut store,
        &first,
        &target,
        receipt(&first, &target, "installation-1"),
    )?;
    record(
        &mut store,
        &second,
        &target,
        receipt(&second, &target, "installation-2"),
    )?;
    // Every authority row the write must leave alone: history is still rewritten as a JSON
    // section until it has its own table.
    let untouched = |store: &LibraryStore| -> rusqlite::Result<Vec<String>> {
        store
            .connection
            .prepare(
                "SELECT 'project|' || id || '|' || name || '|' || path || '|' || position
                 FROM projects
                 UNION ALL
                 SELECT 'member|' || project_id || '|' || resource_id || '|' || position
                 FROM project_resources
                 UNION ALL
                 SELECT 'source|' || id || '|' || resource_id || '|' || status
                 FROM native_sources
                 UNION ALL
                 SELECT 'target|' || id || '|' || label || '|' || available
                        || '|' || install_roots_json
                 FROM targets
                 UNION ALL
                 SELECT 'receipt|' || rowid || '|' || id || '|' || extra_json
                 FROM installations WHERE id != 'installation-1'
                 ORDER BY 1",
            )?
            .query_map([], |row| row.get(0))?
            .collect()
    };
    let before = untouched(&store)?;
    store.connection.execute_batch(
        "CREATE TEMP TABLE touched (table_name TEXT NOT NULL, id TEXT NOT NULL);
         CREATE TEMP TRIGGER installation_inserted AFTER INSERT ON main.installations
         BEGIN INSERT INTO touched VALUES ('installations', NEW.id); END;
         CREATE TEMP TRIGGER installation_updated AFTER UPDATE ON main.installations
         BEGIN INSERT INTO touched VALUES ('installations', OLD.id); END;
         CREATE TEMP TRIGGER installation_deleted AFTER DELETE ON main.installations
         BEGIN INSERT INTO touched VALUES ('installations', OLD.id); END;
         CREATE TEMP TRIGGER target_inserted AFTER INSERT ON main.targets
         BEGIN INSERT INTO touched VALUES ('targets', NEW.id); END;
         CREATE TEMP TRIGGER target_updated AFTER UPDATE ON main.targets
         BEGIN INSERT INTO touched VALUES ('targets', OLD.id); END;
         CREATE TEMP TRIGGER target_deleted AFTER DELETE ON main.targets
         BEGIN INSERT INTO touched VALUES ('targets', OLD.id); END;",
    )?;

    let mut reinstalled = receipt(&first, &target, "installation-1");
    reinstalled.installed_at = "2026-08-13T00:00:00.000Z".to_owned();
    record(&mut store, &first, &target, reinstalled.clone())?;

    let touched = store
        .connection
        .prepare("SELECT table_name, id FROM touched ORDER BY rowid")?
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        touched,
        [("installations".to_owned(), "installation-1".to_owned())]
    );
    assert_eq!(untouched(&store)?, before);
    assert_eq!(
        store.installations_for_resource(first.id.as_str())?,
        [reinstalled]
    );
    let newest = store.history()?.into_iter().next().ok_or("no history")?;
    assert_eq!(newest.action, domain::installation::ChangeKind::Update);
    Ok(())
}

/// A receipt for a stored Resource and Target under a new id replaces the stored one.
#[test]
fn a_receipt_write_with_a_new_id_replaces_the_stored_receipt()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Renewed", "# Renewed\n"))?;
    let target = user_target(&root.path().join("codex"));
    let mut store = LibraryStore::open(root.path())?;
    record(
        &mut store,
        &resource,
        &target,
        receipt(&resource, &target, "installation-1"),
    )?;
    let renewed = receipt(&resource, &target, "installation-2");
    record(&mut store, &resource, &target, renewed.clone())?;
    assert_eq!(
        store.installations_for_resource(resource.id.as_str())?,
        [renewed]
    );
    Ok(())
}

/// Every receipt field survives the typed columns and `extra_json`, and `extra_json` with a
/// field the receipt does not know is refused.
#[test]
fn receipts_round_trip_every_field() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Complete", "# Complete\n"))?;
    let target = user_target(&root.path().join("codex"));
    let mut complete = receipt(&resource, &target, "installation-1");
    complete.status = InstallationStatus::Modified;
    complete.files = vec![ReceiptFile {
        relative_path: "SKILL.md".to_owned(),
        absolute_path: complete.absolute_path.clone(),
        digest: "sha256:file".to_owned(),
        executable: false,
    }];
    complete.shared_skill_harnesses = vec![HarnessId::ClaudeCode];
    complete.linked_alias = Some(LinkedAlias {
        resource_kind: ResourceKind::Skill,
        owner_target_id: target.id.clone(),
        owner_receipt_id: crate::test_support::test_id("installation-0"),
        owner_path: "/owner".to_owned(),
        owner_digest: "sha256:owner".to_owned(),
        link_text: "../owner".to_owned(),
        shared_skill_harnesses: vec![HarnessId::Codex],
        through_folder: true,
    });
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.targets = vec![target];
    snapshot.installation_receipts = vec![complete.clone()];
    store.publish_authoritative_snapshot(&snapshot, "complete-receipt")?;

    assert_eq!(
        store.installations_for_resource(resource.id.as_str())?,
        [complete.clone()]
    );
    assert_eq!(
        store.authoritative_snapshot()?.installation_receipts,
        [complete]
    );

    store.connection.execute(
        "UPDATE installations SET extra_json = json_set(extra_json, '$.unknown', 1)",
        [],
    )?;
    assert!(
        store
            .installations_for_resource(resource.id.as_str())
            .is_err()
    );
    Ok(())
}
