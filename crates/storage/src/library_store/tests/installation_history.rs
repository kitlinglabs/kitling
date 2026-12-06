//! `installation_history`: an append-only log, newest first, capped at `MAX_HISTORY_ROWS`.

use super::*;
use domain::installation::ChangeKind;
use domain::library::HistoryEntry;

fn entry(id: &str, timestamp: &str) -> HistoryEntry {
    HistoryEntry {
        id: id.to_owned(),
        resource_id: "resource-1".to_owned(),
        target_id: "codex:user:user".to_owned(),
        action: ChangeKind::Create,
        path: "/target/skills/one".to_owned(),
        timestamp: timestamp.to_owned(),
        summary: format!("Installed {id}"),
    }
}

fn history_ids(store: &LibraryStore) -> Result<Vec<String>, LibraryError> {
    Ok(store.history()?.into_iter().map(|entry| entry.id).collect())
}

fn store_with_resource()
-> Result<(tempfile::TempDir, LibraryStore, LibrarySnapshot), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("Logged", "# Logged\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let snapshot = store.authoritative_snapshot()?;
    Ok((root, store, snapshot))
}

#[test]
fn the_entry_past_the_cap_removes_the_oldest() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, mut store, mut snapshot) = store_with_resource()?;
    for index in 0..MAX_HISTORY_ROWS {
        snapshot.history.insert(
            0,
            entry(&format!("entry-{index}"), "2026-11-21T10:00:00.000Z"),
        );
    }
    store.publish_authoritative_snapshot(&snapshot, "fill-history")?;
    assert_eq!(store.history()?.len(), MAX_HISTORY_ROWS);

    snapshot
        .history
        .insert(0, entry("entry-newest", "2026-11-21T11:00:00.000Z"));
    store.publish_authoritative_snapshot(&snapshot, "one-more")?;

    let ids = history_ids(&store)?;
    assert_eq!(ids.len(), MAX_HISTORY_ROWS);
    assert_eq!(ids.first().map(String::as_str), Some("entry-newest"));
    assert_eq!(ids.last().map(String::as_str), Some("entry-1"));
    assert!(!ids.iter().any(|id| id == "entry-0"));
    // Reads are capped too, so count what is stored.
    let stored: usize =
        store
            .connection
            .query_row("SELECT COUNT(*) FROM installation_history", [], |row| {
                row.get(0)
            })?;
    assert_eq!(stored, MAX_HISTORY_ROWS);
    Ok(())
}

#[test]
fn history_rows_cannot_be_updated() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, mut store, mut snapshot) = store_with_resource()?;
    snapshot
        .history
        .insert(0, entry("entry-1", "2026-11-21T10:00:00.000Z"));
    store.publish_authoritative_snapshot(&snapshot, "history")?;

    let Err(error) = store.connection.execute(
        "UPDATE installation_history SET summary = 'rewritten' WHERE id = 'entry-1'",
        [],
    ) else {
        return Err("a history row was updated".into());
    };
    assert!(error.to_string().contains("append-only"), "{error}");
    assert_eq!(store.history()?[0].summary, "Installed entry-1");
    Ok(())
}

#[test]
fn a_snapshot_that_inserts_into_the_middle_of_history_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let (_root, mut store, mut snapshot) = store_with_resource()?;
    snapshot.history = vec![
        entry("entry-2", "2026-11-21T10:00:02.000Z"),
        entry("entry-1", "2026-11-21T10:00:01.000Z"),
    ];
    store.publish_authoritative_snapshot(&snapshot, "history")?;

    snapshot
        .history
        .insert(1, entry("entry-between", "2026-11-21T10:00:03.000Z"));
    let Err(LibraryError::Invalid(message)) =
        store.publish_authoritative_snapshot(&snapshot, "middle")
    else {
        return Err("an entry inserted into the middle of history was published".into());
    };
    assert!(message.contains("history"), "{message}");
    assert_eq!(history_ids(&store)?, ["entry-2", "entry-1"]);
    Ok(())
}

#[test]
fn a_snapshot_never_deletes_history() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, mut store, mut snapshot) = store_with_resource()?;
    snapshot.history = vec![entry("entry-1", "2026-11-21T10:00:01.000Z")];
    store.publish_authoritative_snapshot(&snapshot, "history")?;

    snapshot.history.clear();
    store.publish_authoritative_snapshot(&snapshot, "without-history")?;
    assert_eq!(history_ids(&store)?, ["entry-1"]);
    Ok(())
}

#[test]
fn history_entries_round_trip_exactly() -> Result<(), Box<dyn std::error::Error>> {
    let (_root, mut store, mut snapshot) = store_with_resource()?;
    let mut removed = entry("entry-2", "2026-11-21T10:00:02.123Z");
    removed.action = ChangeKind::Remove;
    removed.target_id = "availability".to_owned();
    snapshot.history = vec![removed, entry("entry-1", "1970-01-01T00:00:00.000Z")];
    store.publish_authoritative_snapshot(&snapshot, "history")?;

    assert_eq!(store.history()?, snapshot.history);
    assert_eq!(store.authoritative_snapshot()?.history, snapshot.history);
    Ok(())
}
