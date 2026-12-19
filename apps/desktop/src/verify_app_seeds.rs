//! Sandbox pieces `kitling-desktop verify` and `kitling-bombadil` share; `kitling-bombadil`
//! includes this file by path.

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
    runtime::ipc::SOCKET_ENV,
    "KITLING_LOG_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
];

/// A sandbox requires each to be unset or inside it.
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

/// As a disk error might, so the Library can't be opened.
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

#[derive(Debug, thiserror::Error)]
pub(crate) enum CopyRefused {
    #[error(transparent)]
    Copy(#[from] LibraryCopyError),
    #[error("refusing the copy: {count} places name somewhere outside the sandbox, first {first}")]
    Escapes { count: usize, first: Escape },
}

/// Any place the rewritten copy or `home` still names outside `sandbox` refuses the copy, which
/// must then never be opened.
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
