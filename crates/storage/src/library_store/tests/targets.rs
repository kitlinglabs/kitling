//! Stored Harness Targets: the scope rule and the install-roots refresh of a receipt write.

use super::*;
use crate::authoring::InstallationPrecondition;
use domain::installation::ResourceInstallRoots;

fn user_target(root: &Path, skill_root: &str) -> HarnessTarget {
    HarnessTarget {
        id: crate::test_support::test_id("codex:user:user"),
        harness: HarnessId::Codex,
        scope: Scope::User,
        label: "Codex".to_owned(),
        root_path: root.display().to_string(),
        install_roots: ResourceInstallRoots {
            skill: Some(root.join(skill_root).display().to_string()),
            ..ResourceInstallRoots::default()
        },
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
        absolute_path: format!("{}/SKILL.md", target.root_path),
        artifact_root: target.root_path.clone(),
        digest: resource.bundle_digest.to_string(),
        files: Vec::new(),
        installed_at: "2026-08-12T00:00:00.000Z".to_owned(),
        status: InstallationStatus::InSync,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    }
}

#[test]
fn a_target_names_a_project_exactly_when_it_is_project_scoped()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("Seed", "# Seed\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects = vec![Project {
        id: "project-1".into(),
        name: "Project".into(),
        path: "/project".into(),
        resource_ids: Vec::new(),
    }];
    store.publish_authoritative_snapshot(&snapshot, "add-project")?;
    let insert = |id: &str, scope: &str, project_id: Option<&str>| {
        store.connection.execute(
            "INSERT INTO targets
             (id, harness, scope, label, root_path, project_id, available, install_roots_json)
             VALUES (?1, 'codex', ?2, 'Codex', '/project', ?3, 1, '{}')",
            params![id, scope, project_id],
        )
    };
    let scope_check = "CHECK constraint failed: (scope = 'project') = (project_id IS NOT NULL)";
    for (id, scope, project_id, refusal) in [
        ("codex:user:user", "user", Some("project-1"), scope_check),
        ("codex:project:project-1", "project", None, scope_check),
        (
            "codex:project:missing",
            "project",
            Some("missing"),
            "FOREIGN KEY constraint failed",
        ),
    ] {
        let inserted = insert(id, scope, project_id);
        assert_eq!(
            inserted.as_ref().err().and_then(constraint_message),
            Some(refusal),
            "{id}"
        );
    }
    insert("codex:project:project-1", "project", Some("project-1"))?;
    assert_eq!(
        store
            .target("codex:project:project-1")?
            .and_then(|target| target.project_id),
        Some("project-1".to_owned())
    );
    Ok(())
}

#[test]
fn a_receipt_refreshes_the_install_roots_of_its_stored_target()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Installed", "# Installed\n"))?;
    let target_root = root.path().join("codex");
    let precondition = InstallationPrecondition {
        expected_bundle_digest: resource.bundle_digest.to_string(),
        expected_target_root: target_root.display().to_string(),
    };
    let mut store = LibraryStore::open(root.path())?;
    let first = user_target(&target_root, "skills");
    store.record_installation_authoritative(
        receipt(&resource, &first, "installation-1"),
        &first,
        &precondition,
    )?;
    assert_eq!(store.target(&first.id)?, Some(first.clone()));
    store
        .connection
        .execute("UPDATE targets SET available = 0", [])?;

    let moved = user_target(&target_root, "plugin/skills");
    store.record_installation_authoritative(
        receipt(&resource, &moved, "installation-2"),
        &moved,
        &precondition,
    )?;

    let stored = store.target(&first.id)?.ok_or("the Target is gone")?;
    assert_eq!(stored.install_roots, moved.install_roots);
    assert!(!stored.available, "the stored row is updated, not replaced");
    assert_eq!(store.targets()?.len(), 1);
    Ok(())
}
