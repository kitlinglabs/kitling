//! Projects and their memberships: catalogue order, upserts in place, and what removing a
//! Project or a Resource takes with it.

use super::*;

fn project(id: &str, resource_ids: &[&str]) -> Project {
    Project {
        id: id.to_owned(),
        name: format!("Project {id}"),
        path: format!("/projects/{id}"),
        resource_ids: resource_ids.iter().map(|id| (*id).to_owned()).collect(),
    }
}

fn project_ids(store: &LibraryStore) -> Result<Vec<String>, LibraryError> {
    Ok(store
        .projects()?
        .into_iter()
        .map(|project| project.id)
        .collect())
}

fn count(store: &LibraryStore, sql: &str) -> rusqlite::Result<i64> {
    store.connection.query_row(sql, [], |row| row.get(0))
}

/// One snapshot publication that leaves a Project out removes, in its own transaction, the
/// Project's memberships, trust, reviewed files and delivery choices, and clears it from its
/// Contexts, which stay.
#[test]
fn removing_a_project_takes_its_machine_records_with_it() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Member", "# Member\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects = vec![project("project-1", &[resource.id.as_str()])];
    store.publish_authoritative_snapshot(&snapshot, "add-project")?;
    store.exclude_delivery_targets(
        &resource.id,
        &["codex:project:project-1".into(), "codex:user:user".into()],
    )?;
    store.connection.execute_batch(&format!(
        "INSERT INTO project_trust (project_id, trusted_at_ms) VALUES ('project-1', 0);
         INSERT INTO project_trust_files (project_id, resource_id, path, file_digest, executable)
             VALUES ('project-1', '{id}', 'scripts/run.sh', 'digest', 1);
         INSERT INTO context_collections
             (id, title, description, created_at_ms, updated_at_ms, slug, project_id)
             VALUES ('collection-1', 'Notes', '', 0, 0, 'notes', 'project-1');",
        id = resource.id
    ))?;

    snapshot.projects.clear();
    store.publish_authoritative_snapshot(&snapshot, "remove-project")?;

    assert!(store.projects()?.is_empty());
    for table in ["project_resources", "project_trust", "project_trust_files"] {
        assert_eq!(
            count(&store, &format!("SELECT COUNT(*) FROM {table}"))?,
            0,
            "{table}"
        );
    }
    assert_eq!(
        store.delivery_exclusions(&resource.id)?,
        ["codex:user:user"],
        "only the Project's delivery choice goes"
    );
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM context_collections WHERE project_id IS NULL"
        )?,
        1,
        "the Context stays, without its Project"
    );
    Ok(())
}

/// Publishing a changed Project updates its row in place, so nothing cascades from it.
#[test]
fn upserting_a_project_keeps_its_trust() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Member", "# Member\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects = vec![project("project-1", &[])];
    store.publish_authoritative_snapshot(&snapshot, "add-project")?;
    store.connection.execute(
        "INSERT INTO project_trust (project_id, trusted_at_ms) VALUES ('project-1', 0)",
        [],
    )?;

    snapshot.projects[0].name = "Renamed".into();
    snapshot.projects[0].path = "/projects/moved".into();
    snapshot.projects[0].assign_resource(resource.id.to_string());
    store.publish_authoritative_snapshot(&snapshot, "rename-project")?;

    assert_eq!(
        store.project("project-1")?,
        Some(snapshot.projects[0].clone())
    );
    assert_eq!(
        store.trusted_project_ids()?.into_iter().collect::<Vec<_>>(),
        ["project-1"]
    );
    Ok(())
}

/// Removing a Project in the middle of the catalogue keeps the others' order, and a Project
/// added later goes after all of them.
#[test]
fn catalogue_order_survives_a_removal_in_the_middle() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("Seed", "# Seed\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects = vec![project("c", &[]), project("a", &[]), project("b", &[])];
    store.publish_authoritative_snapshot(&snapshot, "add-projects")?;
    assert_eq!(project_ids(&store)?, ["c", "a", "b"]);

    snapshot.projects.remove(1);
    store.publish_authoritative_snapshot(&snapshot, "remove-middle")?;
    assert_eq!(project_ids(&store)?, ["c", "b"]);

    snapshot.projects.push(project("a", &[]));
    store.publish_authoritative_snapshot(&snapshot, "add-again")?;
    assert_eq!(project_ids(&store)?, ["c", "b", "a"]);
    assert_eq!(store.authoritative_snapshot()?.projects, store.projects()?);
    Ok(())
}

/// Deleting a Resource deletes its memberships, so no Project lists it any more.
#[test]
fn deleting_a_resource_removes_it_from_its_projects() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let kept = create_test_resource(root.path(), skill_input("Kept", "# Kept\n"))?;
    let deleted = create_test_resource(root.path(), skill_input("Deleted", "# Deleted\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects = vec![project(
        "project-1",
        &[deleted.id.as_str(), kept.id.as_str()],
    )];
    store.publish_authoritative_snapshot(&snapshot, "add-project")?;

    store.connection.execute(
        "DELETE FROM resources WHERE id = ?1",
        params![deleted.id.as_str()],
    )?;

    assert_eq!(
        store
            .project("project-1")?
            .map(|project| project.resource_ids),
        Some(vec![kept.id.to_string()])
    );
    Ok(())
}

/// A delivery choice names its Project exactly when its Target is a Project Target.
#[test]
fn a_delivery_choice_names_the_project_of_its_target() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Member", "# Member\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects = vec![project("project-1", &[])];
    store.publish_authoritative_snapshot(&snapshot, "add-project")?;
    store.exclude_delivery_targets(&resource.id, &["codex:project:project-1".into()])?;
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM delivery_exclusions WHERE project_id = 'project-1'"
        )?,
        1
    );

    assert!(
        store
            .exclude_delivery_targets(&resource.id, &["codex:project:missing".into()])
            .is_err(),
        "a choice in an unknown Project is refused"
    );
    for (target_id, project_id) in [
        ("codex:user:user", Some("project-1")),
        ("codex:project:project-1", None),
        ("codex:project:other", Some("project-1")),
    ] {
        assert!(
            store
                .connection
                .execute(
                    "INSERT INTO delivery_exclusions (resource_id, target_id, project_id)
                     VALUES (?1, ?2, ?3)",
                    params![resource.id.as_str(), target_id, project_id],
                )
                .is_err(),
            "{target_id} with {project_id:?}"
        );
    }
    Ok(())
}
