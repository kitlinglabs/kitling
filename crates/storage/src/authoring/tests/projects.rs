//! Project registration and resource assignment.

use super::*;

#[test]
fn adding_a_project_is_persisted_and_idempotent() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let project_path = root.path().join("library");
    fs::create_dir(&project_path)?;
    let service = author(&["resource-1", "tx-1", "project-1"]);
    service.create_resource(
        root.path(),
        skill_input("Project Skill", "# Project Skill\n"),
    )?;
    let input = AddProjectInput {
        name: " Library ".to_owned(),
        path: project_path.display().to_string(),
    };

    let added = service.add_project(root.path(), input.clone())?;
    assert_eq!(added.projects.len(), 1);
    assert_eq!(added.projects[0].id, "project-1");
    assert_eq!(added.projects[0].name, "Library");
    assert_eq!(
        added.projects[0].path,
        fs::canonicalize(&project_path)?.display().to_string()
    );
    assert_eq!(
        load_authority_snapshot(root.path())?.projects,
        added.projects
    );

    let duplicate = service.add_project(root.path(), input)?;
    assert_eq!(duplicate.projects.len(), 1);
    Ok(())
}

#[test]
fn project_resource_assignment_commits_and_is_removed_with_the_resource()
-> Result<(), Box<dyn std::error::Error>> {
    let library = tempdir()?;
    let project = tempdir()?;
    let service = author(&[
        "seed-resource",
        "seed-tx",
        "project-1",
        "resource-1",
        "tx-1",
    ]);
    service.create_resource(library.path(), skill_input("Seed Skill", "# Seed Skill\n"))?;
    let added = service.add_project(
        library.path(),
        AddProjectInput {
            name: "Project".into(),
            path: project.path().display().to_string(),
        },
    )?;
    let project_id = added.projects[0].id.clone();

    let resource = service.create_resource_as(
        library.path(),
        skill_input("Project Skill", "# Project Skill\n"),
        Some(&project_id),
        domain::revision::RevisionOrigin::EditedInKitling,
    )?;
    let created = load_authority_snapshot(library.path())?;
    assert!(created.projects[0].includes_resource(&resource.id));

    let mut session = LibraryWriteSession::acquire(library.path())?;
    let removed = session.remove_canonical_resource(&resource.id, &resource.bundle_digest)?;
    assert!(!removed.projects[0].includes_resource(&resource.id));
    Ok(())
}

#[test]
fn project_resource_creation_rejects_an_unknown_project_without_committing()
-> Result<(), Box<dyn std::error::Error>> {
    let library = tempdir()?;
    let service = author(&["resource-1", "tx-1"]);

    let result = service.create_resource_as(
        library.path(),
        skill_input("Project Skill", "# Project Skill\n"),
        Some("missing-project"),
        domain::revision::RevisionOrigin::EditedInKitling,
    );

    assert!(matches!(result, Err(AuthoringError::NotFound(_))));
    assert!(
        load_authority_snapshot(library.path())?
            .resources
            .is_empty()
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn adding_a_project_collapses_symlink_aliases_for_idempotency()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::symlink;

    let library = tempdir()?;
    let project = tempdir()?;
    let aliases = tempdir()?;
    let alias = aliases.path().join("project-alias");
    symlink(project.path(), &alias)?;
    let service = author(&["resource-1", "tx-1", "project-1"]);
    service.create_resource(
        library.path(),
        skill_input("Existing resource", "# Existing resource\n"),
    )?;

    let added = service.add_project(
        library.path(),
        AddProjectInput {
            name: "Project".into(),
            path: alias.display().to_string(),
        },
    )?;
    let canonical_path = fs::canonicalize(project.path())?.display().to_string();
    assert_eq!(added.projects[0].path, canonical_path);

    let duplicate = service.add_project(
        library.path(),
        AddProjectInput {
            name: "Renamed alias".into(),
            path: project.path().display().to_string(),
        },
    )?;
    assert_eq!(duplicate.projects.len(), 1);
    assert_eq!(duplicate.projects[0].id, "project-1");
    assert_eq!(duplicate.projects[0].name, "Project");
    Ok(())
}

#[test]
fn removing_a_project_forgets_its_machine_records_in_the_same_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let library = tempdir()?;
    let project = tempdir()?;
    let service = author(&["resource-1", "tx-1", "project-1"]);
    let resource =
        service.create_resource(library.path(), skill_input("Own Skill", "# Own Skill\n"))?;
    service.add_project(
        library.path(),
        AddProjectInput {
            name: "Project".into(),
            path: project.path().display().to_string(),
        },
    )?;
    let project_target = "codex:project:project-1".to_owned();
    LibraryStore::open(library.path())?
        .exclude_delivery_targets(&resource.id, std::slice::from_ref(&project_target))?;
    let connection = rusqlite::Connection::open(library.path().join("workspace.db"))?;
    connection.execute_batch(&format!(
        "INSERT INTO project_trust (project_id, trusted_at_ms) VALUES ('project-1', 0);
         INSERT INTO project_trust_files (project_id, resource_id, path, file_digest, executable)
             VALUES ('project-1', '{id}', 'scripts/run.sh', 'digest', 1);
         INSERT INTO context_collections
             (id, title, description, created_at_ms, updated_at_ms, slug, project_id)
             VALUES ('collection-1', 'Notes', '', 0, 0, 'notes', 'project-1');",
        id = resource.id
    ))?;

    // The removal alone, without anything run after its commit.
    LibraryWriteSession::acquire(library.path())?
        .remove_project("project-1", std::slice::from_ref(&project_target))?;

    let count = |sql: &str| connection.query_row(sql, [], |row| row.get::<_, i64>(0));
    assert_eq!(count("SELECT COUNT(*) FROM project_trust")?, 0);
    assert_eq!(count("SELECT COUNT(*) FROM project_trust_files")?, 0);
    assert_eq!(count("SELECT COUNT(*) FROM delivery_exclusions")?, 0);
    assert_eq!(
        count("SELECT COUNT(*) FROM context_collections WHERE project_id IS NOT NULL")?,
        0,
        "the Project's Contexts stay, without it"
    );
    assert_eq!(count("SELECT COUNT(*) FROM context_collections")?, 1);
    Ok(())
}

#[test]
fn removing_a_project_with_nothing_from_its_repository() -> Result<(), Box<dyn std::error::Error>> {
    let library = tempdir()?;
    let project = tempdir()?;
    let service = author(&["resource-1", "tx-1", "project-1"]);
    service.create_resource(library.path(), skill_input("Own Skill", "# Own Skill\n"))?;
    service.add_project(
        library.path(),
        AddProjectInput {
            name: "Project".into(),
            path: project.path().display().to_string(),
        },
    )?;

    let removed = LibraryWriteSession::acquire(library.path())?.remove_project("project-1", &[])?;

    assert!(removed.is_empty());
    let snapshot = load_authority_snapshot(library.path())?;
    assert!(snapshot.projects.is_empty());
    assert_eq!(snapshot.resources.len(), 1, "the user's own skill stays");
    Ok(())
}

#[test]
fn removing_a_project_keeps_a_resource_found_elsewhere_without_the_project_source()
-> Result<(), Box<dyn std::error::Error>> {
    let library = tempdir()?;
    let project = tempdir()?;
    let service = author(&[
        "resource-1",
        "tx-1",
        "resource-2",
        "tx-2",
        "project-1",
        "tx-3",
        "tx-4",
    ]);
    let doomed = service.create_resource(library.path(), skill_input("Doomed", "# Doomed\n"))?;
    let kept = service.create_resource(library.path(), skill_input("Kept", "# Kept\n"))?;
    let added = service.add_project(
        library.path(),
        AddProjectInput {
            name: "Project".into(),
            path: project.path().display().to_string(),
        },
    )?;
    let project_id = added.projects[0].id.clone();
    let project_source = |id: &str, digest: &str| domain::resource::NativeSourceRef {
        scope: domain::resource::Scope::Project,
        project_id: Some(project_id.clone()),
        adopted_digest: digest.to_owned(),
        ..source_ref(
            id,
            HarnessId::Cursor,
            &format!("/project/.cursor/skills/{id}"),
        )
    };
    let user_source = domain::resource::NativeSourceRef {
        adopted_digest: kept.bundle_digest.to_string(),
        ..source_ref("kept-user", HarnessId::Cursor, "/.cursor/skills/kept")
    };
    let mut store = LibraryStore::open(library.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    for resource in &mut snapshot.resources {
        if resource.id == doomed.id {
            resource.add_source(project_source("doomed-project", &doomed.bundle_digest))?;
        } else {
            resource.add_source(project_source("kept-project", &kept.bundle_digest))?;
            resource.add_source(user_source.clone())?;
        }
    }
    store.publish_authoritative_snapshot(&snapshot, "project-sources")?;
    drop(store);

    let removed = LibraryWriteSession::acquire(library.path())?.remove_project(&project_id, &[])?;

    assert_eq!(removed, vec![doomed.id.to_string()]);
    let snapshot = load_authority_snapshot(library.path())?;
    assert!(snapshot.projects.is_empty());
    let [resource] = snapshot.resources.as_slice() else {
        return Err(format!(
            "expected only the kept Resource, got {:?}",
            snapshot.resources
        )
        .into());
    };
    assert_eq!(resource.id, kept.id);
    assert_eq!(
        resource.sources,
        vec![user_source],
        "the kept Resource loses only the Project's source, in the store"
    );
    Ok(())
}
