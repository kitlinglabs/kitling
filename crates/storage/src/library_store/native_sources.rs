//! Native sources: the `native_sources` index of every Resource's `sources`.
//!
//! Triggers on `resources` keep the rows equal to the Resource payloads, so no Rust writes them.

use super::sqlite_error;
use crate::LibraryError;
use rusqlite::{Connection, OptionalExtension as _};

/// Refuses a publication in which two Resources track the same native source.
///
/// The table's key is per Resource so a source can move between Resources in one publication
/// in either write order; Library-wide uniqueness is checked here, once every Resource is written.
pub(super) fn refuse_shared_sources(connection: &Connection) -> Result<(), LibraryError> {
    let shared = connection
        .prepare_cached("SELECT id FROM native_sources GROUP BY id HAVING COUNT(*) > 1 LIMIT 1")
        .and_then(|mut statement| {
            statement
                .query_row([], |row| row.get::<_, String>(0))
                .optional()
        })
        .map_err(|source| sqlite_error("check native source ownership", source))?;
    shared.map_or(Ok(()), |id| {
        Err(LibraryError::Invalid(format!(
            "native source {id} is tracked by more than one Resource"
        )))
    })
}
