//! [`Seed::LibraryCopy`]: a frame on a copy of a person's own Library, made by
//! `cargo xtask verify --library-copy` (docs/agent-verification.md, Library copies).
//!
//! xtask snapshots the Library, copies the harness folders it names into the sandbox's home,
//! rewrites every path into the sandbox, scans the copy, and leaves [`MANIFEST`] in the sandbox.
//! Here the runner, finding that manifest, records the app's performance ledger, runs the
//! native watcher on the sandbox's folders only, and before each frame points the frame's own
//! copy at its folder and scans it again: a frame never opens a copy naming a place outside the
//! sandbox.

use desktop_app::library_watch::{LibraryWatch, LibraryWatchError, LibraryWatcher, WatchRoots};
use gpui::App;
use gpui_verify::app::HookError;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use storage::library_copy::{Fence, Rewrite, rewrite_database, scan};

const MANIFEST: &str = "library-copy.json";

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    real_home: PathBuf,
    template: PathBuf,
    ledger: PathBuf,
}

struct Copy {
    sandbox: PathBuf,
    manifest: Manifest,
}

fn copy() -> Result<Option<Copy>, HookError> {
    let Some(sandbox) = std::env::var_os("KITLING_VERIFY_SANDBOX").map(PathBuf::from) else {
        return Ok(None);
    };
    let path = sandbox.join(MANIFEST);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let manifest: Manifest = serde_json::from_str(&text)?;
    for (what, place) in [
        ("the copy", &manifest.template),
        ("the ledger", &manifest.ledger),
    ] {
        if !place.starts_with(&sandbox) {
            return Err(format!("{what} at {} lies outside the sandbox", place.display()).into());
        }
    }
    Ok(Some(Copy { sandbox, manifest }))
}

/// Before the app is prepared: on a library-copy sandbox, opens the performance ledger and
/// installs the supervisor with the Harnesses the copy has Targets for turned on, as the person
/// had (deliveries and removals then reach the copied harness folders in the sandbox's home),
/// and a native watcher confined to the sandbox. Elsewhere does nothing.
pub(super) fn prepare(home: &Path, cx: &mut App) -> Result<(), HookError> {
    let Some(copy) = copy()? else {
        return Ok(());
    };
    let enabled: Vec<domain::harness::HarnessId> =
        storage::library_copy::target_harnesses(&copy.manifest.template.join("workspace.db"))?
            .iter()
            .filter_map(|harness| domain::harness::HarnessId::built_in(harness))
            .collect();
    crate::infrastructure::performance::initialize(Some(&copy.manifest.ledger));
    desktop_app::diagnostics::install(&crate::infrastructure::performance::PerformanceDiagnostics);
    // The watcher's thread wakes tasks on the deterministic scheduler.
    cx.background_executor().allow_parking();
    desktop_app::supervisor::ApplicationSupervisor::install_sandboxed_watching(
        cx,
        home,
        enabled,
        Arc::new(ConfinedWatcher {
            sandbox: copy.sandbox,
            native: crate::infrastructure::library_watch::NativeLibraryWatcher::native(),
        }),
    );
    Ok(())
}

pub(super) fn seed(library: &Path, home: &Path) -> Result<(), HookError> {
    let copy = copy()?.ok_or(
        "a library_copy frame runs only on a copy `cargo xtask verify --library-copy` made",
    )?;
    let database = library.join("workspace.db");
    rewrite_database(
        &database,
        &Rewrite::new([(copy.manifest.template.clone(), library.to_path_buf())])?,
    )?;
    let fence = Fence::new(&copy.manifest.real_home, &copy.sandbox, home)?;
    let escapes = scan(&database, &[home, library], &fence)?;
    if let Some(first) = escapes.first() {
        return Err(format!(
            "refusing the copy: {} places name somewhere outside the sandbox, first {first}",
            escapes.len()
        )
        .into());
    }
    Ok(())
}

struct ConfinedWatcher {
    sandbox: PathBuf,
    native: crate::infrastructure::library_watch::NativeLibraryWatcher,
}

impl LibraryWatcher for ConfinedWatcher {
    fn start(
        &self,
        roots: &WatchRoots<'_>,
    ) -> Result<Option<Box<dyn LibraryWatch>>, LibraryWatchError> {
        let outside = std::iter::once(roots.root)
            .chain(roots.sources.iter().map(PathBuf::as_path))
            .chain(roots.plugins.iter().map(PathBuf::as_path))
            .chain(roots.host.environment().home_dir())
            .find(|root| !root.starts_with(&self.sandbox));
        if let Some(root) = outside {
            return Err(LibraryWatchError(format!(
                "refusing to watch {} outside the sandbox",
                root.display()
            )));
        }
        self.native.start(roots)
    }
}
