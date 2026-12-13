//! Sandbox pieces `kitling-desktop verify` and `kitling-bombadil` share: the path variables a
//! sandbox must confine, the damaged-Library seed, and the check that confines a copy of a
//! person's Library before it is opened. `kitling-bombadil` includes this file by path.

use std::collections::BTreeSet;
use std::path::Path;
use storage::library_copy::{
    Escape, Fence, LibraryCopyError, Rewrite, rewrite_database, rewrite_symlinks, scan,
};
use storage::library_store::LibraryStore;

/// The variables Kitling itself reads that name a place; [`path_variables`] adds the Harness
/// specs' own.
const KITLING_PATH_VARIABLES: &[&str] = &[
    // Replaces HOME for Harness discovery and the agents' settings files.
    "KITLING_HARNESS_HOME",
    // The agents' own folders, read by the agent setup beside the Harness specs.
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    // The `kitling.cli/1` socket.
    runtime::ipc::SOCKET_ENV,
    // Log files.
    "KITLING_LOG_DIR",
    // Preferences and the Library on this Mac.
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
];

/// Every variable besides `HOME` whose value names a place Kitling or a Harness it reads would
/// touch: a sandbox requires each to be unset or inside it.
pub(crate) fn path_variables() -> BTreeSet<String> {
    let mut names: BTreeSet<String> = KITLING_PATH_VARIABLES
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    for spec in harnesses::spec::registry::HarnessRegistry::current().specs() {
        for root in spec.roots.values() {
            names.extend(root.env.iter().cloned());
            names.extend(root.default.iter().filter_map(|candidate| {
                let variable = candidate.strip_prefix('$')?;
                Some(variable.split('/').next().unwrap_or(variable).to_owned())
            }));
        }
    }
    names
}

/// Replaces the Library's database and its write-ahead log with bytes that are not a database,
/// as a disk error might: the Library can't be opened.
pub(crate) fn damage_library(library: &Path) -> std::io::Result<()> {
    let database = LibraryStore::database_path(library);
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = database.clone().into_os_string();
        sidecar.push(suffix);
        match std::fs::remove_file(sidecar) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    std::fs::write(database, b"this is not a Kitling database")
}

/// Why a copy of a Library was not confined to its sandbox.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CopyRefused {
    #[error(transparent)]
    Copy(#[from] LibraryCopyError),
    #[error("refusing the copy: {count} places name somewhere outside the sandbox, first {first}")]
    Escapes { count: usize, first: Escape },
}

/// Points every path the copied Library in `library` names through `rewrite` (its database and
/// its symlinks), then scans it: any place it or `home` still names outside `sandbox` (the real
/// home `real_home` included) refuses the copy, which must then never be opened.
pub(crate) fn confine_copy(
    library: &Path,
    home: &Path,
    sandbox: &Path,
    real_home: &Path,
    rewrite: &Rewrite,
) -> Result<(), CopyRefused> {
    let database = LibraryStore::database_path(library);
    rewrite_database(&database, rewrite)?;
    rewrite_symlinks(library, rewrite)?;
    let fence = Fence::new(real_home, sandbox, home)?;
    let escapes = scan(&database, &[home, library], &fence)?;
    if let Some(first) = escapes.first() {
        return Err(CopyRefused::Escapes {
            count: escapes.len(),
            first: first.clone(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variables_kitling_and_every_harness_read_are_checked() {
        let names = path_variables();
        for name in [
            "KITLING_HARNESS_HOME",
            "KITLING_SOCKET",
            "KITLING_LOG_DIR",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            // Harness spec root overrides.
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "OPENCODE_CONFIG_DIR",
            "DSH_HOME",
            "DSH_AGENTS_HOME",
            "PI_CODING_AGENT_DIR",
        ] {
            assert!(names.contains(name), "{name} is not checked: {names:?}");
        }
    }

    #[test]
    fn a_damaged_library_cannot_be_opened() -> Result<(), Box<dyn std::error::Error>> {
        let library = tempfile::tempdir()?;
        drop(LibraryStore::open(library.path())?);
        damage_library(library.path())?;
        match LibraryStore::open(library.path()) {
            Err(storage::LibraryError::Sqlite { .. }) => Ok(()),
            other => panic!("a damaged Library opened: {:?}", other.map(|_| ())),
        }
    }
}
