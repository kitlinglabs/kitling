//! Which Library data failure is in effect, decided from the Library's open state, the last
//! page and source scan, and the watch. Presentation decides how each one looks.

use crate::library_session::{LibraryOpen, LibraryWatchStatus, LibraryWatchStatusError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryDataErrorKind {
    Items,
    Refresh,
    /// The Library stopped serving after an internal error: nothing to try again.
    Unusable,
}

/// Whether a watch error has something to try again; an unusable Library has not.
#[must_use]
pub const fn library_watch_needs_retry(status: &LibraryWatchStatus) -> bool {
    matches!(status, LibraryWatchStatus::Error(error)
        if !matches!(error, LibraryWatchStatusError::Unusable))
}

#[must_use]
pub const fn library_data_error_kind(
    page_failed: bool,
    open: &LibraryOpen,
    source_scan_failed: bool,
    watch_status: &LibraryWatchStatus,
) -> Option<LibraryDataErrorKind> {
    if open.is_unusable() {
        Some(LibraryDataErrorKind::Unusable)
    } else if page_failed {
        Some(LibraryDataErrorKind::Items)
    } else if open.registration_has_failed()
        || source_scan_failed
        || library_watch_needs_retry(watch_status)
    {
        Some(LibraryDataErrorKind::Refresh)
    } else {
        None
    }
}
