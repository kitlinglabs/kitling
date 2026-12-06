//! The path-to-identity boundary for composition roots that only hold a library directory.

use std::path::Path;

use engine::ids::LibraryLocation;

use crate::{LibraryError, authoring::LibraryWriteSession, library_store::LibraryStore};

/// Resolves the stable identity of the library at `data_root`.
///
/// This is the only path-to-identity boundary: composition roots that hold a directory call it
/// once and then address the library by its [`LibraryId`](engine::ids::LibraryId). A current
/// database is read without taking the write session; a missing database is created under the
/// write session, which also assigns its identity. Because it can write, a
/// caller must own the Library: production code reaches this through `runtime`'s
/// `RuntimeOwner::open`, which takes that ownership first.
pub fn resolve_library_location(data_root: &Path) -> Result<LibraryLocation, LibraryError> {
    let id = if let Ok(store) = LibraryStore::open_projection(data_root) {
        store.library_id()?
    } else {
        let _session = LibraryWriteSession::acquire(data_root)
            .map_err(|error| LibraryError::Invalid(error.to_string()))?;
        LibraryStore::open(data_root)?.library_id()?
    };
    Ok(LibraryLocation {
        id,
        root: data_root.to_path_buf(),
    })
}

#[cfg(test)]
mod tests {
    use super::resolve_library_location;
    use crate::{LibraryError, authoring::LibraryWriteSession, library_store::LibraryStore};
    use rusqlite::{Connection, TransactionBehavior};
    use std::error::Error;

    #[test]
    fn moving_a_library_directory_keeps_its_library_id() -> Result<(), Box<dyn Error>> {
        let parent = tempfile::tempdir()?;
        let original = parent.path().join("original");
        let first = resolve_library_location(&original)?;
        assert_eq!(first.root, original);

        let moved = parent.path().join("moved");
        std::fs::rename(&original, &moved)?;
        let second = resolve_library_location(&moved)?;

        assert_eq!(second.id, first.id);
        assert_eq!(second.root, moved);
        Ok(())
    }

    #[test]
    fn distinct_libraries_have_distinct_ids() -> Result<(), Box<dyn Error>> {
        let parent = tempfile::tempdir()?;
        let first = resolve_library_location(&parent.path().join("first"))?;
        let second = resolve_library_location(&parent.path().join("second"))?;
        assert_ne!(first.id, second.id);
        Ok(())
    }

    /// A current database is read without the write session, so a writer cannot block it.
    #[test]
    fn a_current_database_resolves_past_a_writer_without_waiting() -> Result<(), Box<dyn Error>> {
        let parent = tempfile::tempdir()?;
        let id = resolve_library_location(parent.path())?.id;
        let _writer = LibraryWriteSession::acquire(parent.path())?;

        assert_eq!(resolve_library_location(parent.path())?.id, id);
        Ok(())
    }

    /// A schema marker written in a transaction appears only when it commits; until then a
    /// resolve reads the old marker and needs the write session.
    #[test]
    fn a_marker_being_written_is_not_read_until_it_commits() -> Result<(), Box<dyn Error>> {
        let parent = tempfile::tempdir()?;
        let id = resolve_library_location(parent.path())?.id;
        let mut migrating = Connection::open(LibraryStore::database_path(parent.path()))?;
        let current: u32 = migrating.query_row(
            "SELECT CAST(value AS INTEGER) FROM workspace_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )?;
        let set_marker = "UPDATE workspace_meta SET value = ?1 WHERE key = 'schema_version'";
        migrating.execute(set_marker, [(current - 1).to_string()])?;

        let _writer = LibraryWriteSession::acquire(parent.path())?;
        let transaction = migrating.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(set_marker, [current.to_string()])?;
        let projected = LibraryStore::open_projection(parent.path()).map(drop);
        let unsupported = format!(
            "library index schema version {} is unsupported; recreate the library",
            current - 1
        );
        assert!(
            matches!(&projected, Err(LibraryError::Invalid(message)) if *message == unsupported),
            "{projected:?}"
        );
        let resolved = resolve_library_location(parent.path());
        let locked = format!(
            "library is locked by another writer: {}",
            parent.path().join(".kitling-library.lock").display()
        );
        assert!(
            matches!(&resolved, Err(LibraryError::Invalid(message)) if *message == locked),
            "{resolved:?}"
        );

        transaction.commit()?;
        assert_eq!(resolve_library_location(parent.path())?.id, id);
        Ok(())
    }
}
