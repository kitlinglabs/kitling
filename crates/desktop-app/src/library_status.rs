//! Which Library data failure is in effect, decided from the Library's open state, the last
//! page and source scan, and the watch. Presentation decides how each one looks.

use crate::library_session::{LibraryOpen, LibraryWatchStatus, LibraryWatchStatusError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryDataErrorKind {
    Items,
    Refresh,
    Unusable,
}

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

#[cfg(test)]
mod tests {
    use super::{LibraryDataErrorKind, library_data_error_kind, library_watch_needs_retry};
    use crate::library_session::{LibraryOpen, LibraryWatchStatus, LibraryWatchStatusError};

    #[test]
    fn manual_refresh_is_only_contextual_for_a_watch_error() {
        assert!(library_watch_needs_retry(&LibraryWatchStatus::Error(
            LibraryWatchStatusError::RegistrationFailed
        )));
        assert!(!library_watch_needs_retry(&LibraryWatchStatus::Starting));
        assert!(!library_watch_needs_retry(
            &LibraryWatchStatus::WaitingForLibrary
        ));
        assert!(!library_watch_needs_retry(&LibraryWatchStatus::Watching));
        assert!(!library_watch_needs_retry(&LibraryWatchStatus::Pending));
    }

    #[test]
    fn local_library_errors_are_deduplicated_and_page_failures_take_priority() {
        assert_eq!(
            library_data_error_kind(
                false,
                &LibraryOpen::default(),
                true,
                &LibraryWatchStatus::Error(LibraryWatchStatusError::RegistrationFailed),
            ),
            Some(LibraryDataErrorKind::Refresh),
        );
        assert_eq!(
            library_data_error_kind(
                true,
                &LibraryOpen::default(),
                true,
                &LibraryWatchStatus::Error(LibraryWatchStatusError::RegistrationFailed),
            ),
            Some(LibraryDataErrorKind::Items),
        );
    }
}
