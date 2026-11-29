//! `native_sources`: the index of each Resource's native sources, kept by triggers on
//! `resources.payload_json`.

use super::*;

fn source(
    id: &str,
    scope: Scope,
    project_id: Option<&str>,
    status: SourceStatus,
) -> NativeSourceRef {
    NativeSourceRef {
        id: id.to_owned(),
        harness: HarnessId::Codex,
        scope,
        project_id: project_id.map(str::to_owned),
        logical_path: format!("skills/{id}/SKILL.md"),
        real_path: format!("/native/{id}/SKILL.md"),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: "digest".to_owned(),
        delivered_bundle_digest: None,
        status,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    }
}

type SourceRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    String,
);

fn stored_rows(store: &LibraryStore) -> rusqlite::Result<Vec<SourceRow>> {
    store
        .connection
        .prepare(
            "SELECT id, resource_id, harness, scope, project_id, status, real_path
             FROM native_sources ORDER BY id",
        )?
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })?
        .collect()
}

/// The rows the triggers should hold for `snapshot`: one per source of every Resource.
fn expected_rows(snapshot: &LibrarySnapshot) -> Vec<SourceRow> {
    let mut rows = snapshot
        .resources
        .iter()
        .flat_map(|resource| {
            resource.sources.iter().map(|source| {
                (
                    source.id.clone(),
                    resource.id.to_string(),
                    source.harness.wire_value().to_owned(),
                    source.scope.wire_value().to_owned(),
                    source.project_id.clone(),
                    source.status.wire_value().to_owned(),
                    source.real_path.clone(),
                )
            })
        })
        .collect::<Vec<_>>();
    rows.sort();
    rows
}

#[test]
fn source_rows_follow_the_resource_payload_through_every_write()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("First", "# First\n"))?;
    create_test_resource(root.path(), skill_input("Second", "# Second\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    assert!(stored_rows(&store)?.is_empty());
    snapshot.projects = vec![Project {
        id: "project-1".into(),
        name: "Project".into(),
        path: "/project".into(),
        resource_ids: Vec::new(),
    }];

    // Create.
    snapshot.resources[0].replace_sources(vec![
        source("source-a", Scope::User, None, SourceStatus::InSync),
        source(
            "source-b",
            Scope::Project,
            Some("project-1"),
            SourceStatus::InSync,
        ),
    ])?;
    snapshot.resources[1].replace_sources(vec![source(
        "source-c",
        Scope::User,
        None,
        SourceStatus::Missing,
    )])?;
    store.publish_authoritative_snapshot(&snapshot, "add-sources")?;
    assert_eq!(stored_rows(&store)?, expected_rows(&snapshot));
    assert_eq!(store.authoritative_snapshot()?, snapshot);

    // Update one source's status and real path.
    let mut sources = snapshot.resources[0].sources.clone();
    sources[0].status = SourceStatus::Missing;
    sources[0].real_path = "/native/moved/SKILL.md".into();
    snapshot.resources[0].replace_sources(sources)?;
    store.publish_authoritative_snapshot(&snapshot, "update-source")?;
    assert_eq!(stored_rows(&store)?, expected_rows(&snapshot));

    // Remove a source.
    let mut sources = snapshot.resources[0].sources.clone();
    sources.remove(1);
    snapshot.resources[0].replace_sources(sources)?;
    store.publish_authoritative_snapshot(&snapshot, "remove-source")?;
    assert_eq!(stored_rows(&store)?, expected_rows(&snapshot));

    // Delete a Resource.
    snapshot.resources.remove(1);
    store.publish_authoritative_snapshot(&snapshot, "delete-resource")?;
    assert_eq!(stored_rows(&store)?, expected_rows(&snapshot));
    assert_eq!(stored_rows(&store)?.len(), 1);
    store.validate_current_schema()?;
    Ok(())
}

#[test]
fn an_unchanged_publication_does_not_rewrite_source_rows() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("Stable", "# Stable\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.resources[0].replace_sources(vec![source(
        "source-a",
        Scope::User,
        None,
        SourceStatus::InSync,
    )])?;
    store.publish_authoritative_snapshot(&snapshot, "add-source")?;
    store.connection.execute_batch(
        "CREATE TEMP TABLE source_writes (kind TEXT NOT NULL);
         CREATE TEMP TRIGGER source_inserted AFTER INSERT ON main.native_sources
         BEGIN INSERT INTO source_writes VALUES ('insert'); END;
         CREATE TEMP TRIGGER source_deleted AFTER DELETE ON main.native_sources
         BEGIN INSERT INTO source_writes VALUES ('delete'); END;",
    )?;

    store.publish_authoritative_snapshot(&snapshot, "republish")?;

    let writes: i64 =
        store
            .connection
            .query_row("SELECT COUNT(*) FROM source_writes", [], |row| row.get(0))?;
    assert_eq!(
        writes, 0,
        "an unchanged payload must not rewrite its sources"
    );
    Ok(())
}

#[test]
fn a_source_naming_a_missing_project_is_refused_at_commit() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("Orphan", "# Orphan\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.resources[0].replace_sources(vec![source(
        "source-a",
        Scope::Project,
        Some("missing-project"),
        SourceStatus::InSync,
    )])?;

    let Err(LibraryError::Invalid(message)) =
        store.publish_authoritative_snapshot(&snapshot, "orphan-source")
    else {
        return Err("a source naming a missing Project was published".into());
    };
    assert!(message.contains("references a missing"), "{message}");
    assert!(stored_rows(&store)?.is_empty());
    Ok(())
}

#[test]
fn two_resources_cannot_claim_one_source() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("First", "# First\n"))?;
    create_test_resource(root.path(), skill_input("Second", "# Second\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    for resource in &mut snapshot.resources {
        resource.replace_sources(vec![source(
            "shared",
            Scope::User,
            None,
            SourceStatus::InSync,
        )])?;
    }

    let Err(LibraryError::Invalid(message)) =
        store.publish_authoritative_snapshot(&snapshot, "shared-source")
    else {
        return Err("two Resources tracking one source were published".into());
    };
    assert!(message.contains("more than one Resource"), "{message}");
    assert!(stored_rows(&store)?.is_empty());
    Ok(())
}

/// Defect 5: with a Library-wide source key the triggers refused a move when the Resource that
/// gains the source was written before the one that loses it.
#[test]
fn a_source_can_move_between_resources_in_one_publication() -> Result<(), Box<dyn std::error::Error>>
{
    for gainer_first in [true, false] {
        let root = tempdir()?;
        create_test_resource(root.path(), skill_input("First", "# First\n"))?;
        create_test_resource(root.path(), skill_input("Second", "# Second\n"))?;
        let mut store = LibraryStore::open(root.path())?;
        let mut snapshot = store.authoritative_snapshot()?;
        let (loser, gainer) = if gainer_first { (1, 0) } else { (0, 1) };
        let moved = source("moved", Scope::User, None, SourceStatus::InSync);
        snapshot.resources[loser].replace_sources(vec![moved.clone()])?;
        store.publish_authoritative_snapshot(&snapshot, "add-source")?;

        snapshot.resources[loser].replace_sources(Vec::new())?;
        snapshot.resources[gainer].replace_sources(vec![moved])?;
        store
            .publish_authoritative_snapshot(&snapshot, "move-source")
            .map_err(|error| format!("gainer first {gainer_first}: {error}"))?;
        assert_eq!(stored_rows(&store)?, expected_rows(&snapshot));
    }
    Ok(())
}
