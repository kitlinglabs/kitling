//! Startup route selection tests for the desktop shell.

use super::{Route, fresh_library, initial_route_for_startup};
use runtime::preferences::SetupPreferences;

#[test]
fn unseen_preferences_open_setup_on_first_launch() {
    let preferences = SetupPreferences::default();
    assert_eq!(
        initial_route_for_startup(preferences.is_setup_unfinished(), false),
        Route::Setup
    );
}

/// Quitting or closing the window mid-Setup must not leave an unconfigured, empty Library: the
/// next launch returns to Setup.
#[test]
fn unfinished_setup_resumes_on_next_launch() -> anyhow::Result<()> {
    let library = tempfile::tempdir()?;
    storage::library_store::LibraryStore::open(library.path())?;
    let mut preferences = SetupPreferences::default();
    preferences.mark_seen();

    assert!(!fresh_library(Some(library.path())));
    assert_eq!(
        initial_route_for_startup(preferences.is_setup_unfinished(), false),
        Route::Setup
    );
    Ok(())
}

#[test]
fn fresh_library_opens_setup_even_when_host_setup_is_complete() -> anyhow::Result<()> {
    let library = tempfile::tempdir()?;
    let mut preferences = SetupPreferences::default();
    preferences.mark_completed();
    let captured_fresh_library = fresh_library(Some(library.path()));

    // The menu-bar registration may create the empty database between this capture and the
    // first window. Keep the captured startup decision authoritative for that first window.
    storage::library_store::LibraryStore::open(library.path())?;
    assert!(!fresh_library(Some(library.path())));

    assert_eq!(
        initial_route_for_startup(preferences.is_setup_unfinished(), captured_fresh_library),
        Route::Setup,
    );
    Ok(())
}

#[test]
fn finished_or_skipped_setup_opens_resources() -> anyhow::Result<()> {
    let library = tempfile::tempdir()?;
    storage::library_store::LibraryStore::open(library.path())?;
    let mut completed = SetupPreferences::default();
    completed.mark_completed();
    let mut skipped = SetupPreferences::default();
    skipped.mark_skipped();

    for preferences in [completed, skipped] {
        assert_eq!(
            initial_route_for_startup(preferences.is_setup_unfinished(), false),
            Route::Resources,
        );
    }
    Ok(())
}
