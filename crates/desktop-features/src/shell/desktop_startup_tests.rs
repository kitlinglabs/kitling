//! Startup route selection tests for the desktop shell.

use super::{LibraryFreshness, Route, fresh_library, initial_route_for_startup};
use runtime::preferences::SetupPreferences;

/// Quitting or closing the window mid-Setup must not leave an unconfigured, empty Library: the
/// next launch returns to Setup. So does a fresh Library, even when this Mac finished Setup.
#[test]
fn startup_opens_setup_until_it_is_finished_for_this_library() {
    let after = |mark: fn(&mut SetupPreferences)| {
        let mut preferences = SetupPreferences::default();
        mark(&mut preferences);
        preferences
    };
    for (case, preferences, freshness, route) in [
        (
            "never opened",
            SetupPreferences::default(),
            LibraryFreshness::Existing,
            Route::Setup,
        ),
        (
            "left midway",
            after(SetupPreferences::mark_seen),
            LibraryFreshness::Existing,
            Route::Setup,
        ),
        (
            "finished",
            after(SetupPreferences::mark_completed),
            LibraryFreshness::Existing,
            Route::Skills,
        ),
        (
            "skipped",
            after(SetupPreferences::mark_skipped),
            LibraryFreshness::Existing,
            Route::Skills,
        ),
        (
            "a new Library",
            after(SetupPreferences::mark_completed),
            LibraryFreshness::Fresh,
            Route::Setup,
        ),
    ] {
        assert_eq!(
            initial_route_for_startup(preferences.is_setup_unfinished(), freshness),
            route,
            "{case}"
        );
    }
}

/// The menu-bar registration may create the empty database before the first window, so whether a
/// Library is fresh is captured before it.
#[test]
fn a_library_is_fresh_until_its_database_exists() -> anyhow::Result<()> {
    let library = tempfile::tempdir()?;
    assert_eq!(fresh_library(Some(library.path())), LibraryFreshness::Fresh);
    storage::library_store::LibraryStore::open(library.path())?;
    assert_eq!(
        fresh_library(Some(library.path())),
        LibraryFreshness::Existing
    );
    Ok(())
}
