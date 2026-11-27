//! Every `*_ms` column stores the instant its domain value names, and reads back unchanged.

use super::timestamps::timestamp_ms;
use super::*;

/// The stored milliseconds of `column` in the `table` row whose `key` is `id`.
fn stored_ms(store: &LibraryStore, table: &str, column: &str, key: &str, id: &str) -> i64 {
    store
        .connection
        .query_row(
            &format!("SELECT {column} FROM {table} WHERE {key} = ?1"),
            params![id],
            |row| row.get(0),
        )
        .unwrap_or_else(|error| panic!("{table}.{column} for {id}: {error}"))
}

fn assert_stored(store: &LibraryStore, table: &str, column: &str, key: &str, id: &str, text: &str) {
    let stored = stored_ms(store, table, column, key, id);
    assert_eq!(
        timestamp_ms(text, column).ok(),
        Some(stored),
        "{table}.{column} holds {stored}, but the domain value is {text:?}"
    );
    // Domain values come back in the one fixed-width UTC form, with milliseconds.
    assert_eq!(text.len(), "2026-08-08T12:34:56.789Z".len(), "{text:?}");
    assert!(text.ends_with('Z'), "{text:?}");
}

/// [`assert_stored`] for a row's `created_at_ms` and `updated_at_ms`.
fn assert_created_and_updated(
    store: &LibraryStore,
    (table, key, id): (&str, &str, &str),
    created_at: &str,
    updated_at: &str,
) {
    assert_stored(store, table, "created_at_ms", key, id, created_at);
    assert_stored(store, table, "updated_at_ms", key, id, updated_at);
}

#[test]
fn prompt_and_context_columns_round_trip_their_domain_timestamps()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let prompt = store.create_prompt(CreatePromptInput {
        name: "Timed prompt".into(),
        description: String::new(),
        content: "Body".into(),
        content_format: ContentFormat::Markdown,
    })?;
    let prompt = store.read_prompt(&prompt.id)?;
    let row = ("prompts", "id", prompt.id.as_str());
    assert_created_and_updated(&store, row, &prompt.created_at, &prompt.updated_at);

    let collection = store.create_context_collection("Timed".into(), String::new(), None)?;
    let document = store.create_context_document(
        collection.id.as_str(),
        "timed.md".into(),
        "Timed".into(),
        String::new(),
        ContentFormat::Markdown,
        "# Timed".into(),
    )?;
    let collection = store.read_context_collection(collection.id.as_str())?;
    let document = store.read_context_document(document.id.as_str())?;
    let row = ("context_collections", "id", collection.id.as_str());
    assert_created_and_updated(&store, row, &collection.created_at, &collection.updated_at);
    let row = ("context_documents", "id", document.id.as_str());
    assert_created_and_updated(&store, row, &document.created_at, &document.updated_at);
    Ok(())
}

#[test]
fn ledger_proposal_and_revision_columns_round_trip_their_domain_timestamps()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Timed Skill", "# Timed"))?;
    let mut store = LibraryStore::open(root.path())?;
    let operation = store.begin_operation("operation-timed", "create-resource", 1, "{}")?;
    let row = ("operations", "operation_id", "operation-timed");
    assert_created_and_updated(&store, row, &operation.created_at, &operation.updated_at);

    let proposal = store.propose_trust("Trust", "request", "cli:test")?;
    let row = ("content_proposals", "id", proposal.id.as_str());
    assert_created_and_updated(&store, row, &proposal.created_at, &proposal.updated_at);

    let revisions = store.resource_revisions(resource.id.as_str(), 10)?;
    let revision = revisions
        .first()
        .ok_or("the created Resource has no revision")?;
    assert_stored(
        &store,
        "resource_revisions",
        "created_at_ms",
        "revision_id",
        revision.revision_id().as_str(),
        &revision.created_at,
    );
    Ok(())
}

#[test]
fn an_optimistic_write_matches_the_same_instant_and_refuses_a_foreign_precondition()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let collection = store.create_context_collection("Timed".into(), String::new(), None)?;
    // A precondition that is not a time is a conflict, not an error or a match.
    let stale = store.update_context_collection_if(
        collection.id.as_str(),
        "Renamed".into(),
        String::new(),
        engine::contexts::ProjectChange::Keep,
        "not a time",
    )?;
    assert!(matches!(stale, OptimisticUpdate::Conflict(_)));
    // The same instant written with an offset still matches the stored row.
    let millis = timestamp_ms(&collection.updated_at, "updatedAt")?;
    let offset = chrono::DateTime::from_timestamp_millis(millis)
        .ok_or("stored time is out of range")?
        .with_timezone(&chrono::FixedOffset::east_opt(2 * 3600).ok_or("offset")?)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
    let updated = store.update_context_collection_if(
        collection.id.as_str(),
        "Renamed".into(),
        String::new(),
        engine::contexts::ProjectChange::Keep,
        &offset,
    )?;
    assert!(matches!(updated, OptimisticUpdate::Updated(_)), "{offset}");
    Ok(())
}
