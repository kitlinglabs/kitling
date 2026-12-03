//! The Library data failure the Resource list shows, with its retry progress and copy.

use crate::routes::paged_query_collection::REFRESH_FAILED;
use crate::routes::resources::resource_presenters::home_shortened;
use desktop_app::library_status::LibraryDataErrorKind;
use desktop_app::setup::UnreadableHarnessFolder;

/// The Library data failure the Resource list shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LibraryDataErrorBannerView {
    pub(crate) kind: LibraryDataErrorKind,
    /// A refresh is running: the list shows it loading instead of the failure.
    pub(crate) retrying: bool,
}

/// The Library data failure across renders.
///
/// One failure lasts from the first error until a refresh finishes without one. A running
/// refresh does not end it: the list shows the retry loading, then the content or the failure
/// again, and never flashes the content in between.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct LibraryDataErrorBanner {
    failure: Option<LibraryDataErrorKind>,
    refreshing: bool,
}

impl LibraryDataErrorBanner {
    /// Folds in the current error and whether a refresh is running.
    pub(crate) const fn observe(&mut self, error: Option<LibraryDataErrorKind>, refreshing: bool) {
        self.refreshing = refreshing;
        match error {
            Some(kind) => self.failure = Some(kind),
            None if refreshing => {}
            None => self.failure = None,
        }
    }

    /// The person pressed "Try again"; progress shows until the refresh is observed to finish.
    pub(crate) const fn retry(&mut self) {
        self.refreshing = true;
    }

    pub(crate) const fn view(self) -> Option<LibraryDataErrorBannerView> {
        match self.failure {
            Some(kind) => Some(LibraryDataErrorBannerView {
                kind,
                retrying: self.refreshing,
            }),
            None => None,
        }
    }
}

/// What a failed refresh says: the generic line, or which AI harness folders couldn't be read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RefreshFailureCopy {
    pub(crate) message: String,
    /// "Codex · ~/.codex", one per folder, behind a disclosure; empty when the message names
    /// the only one.
    pub(crate) folders: Vec<String>,
}

/// The refresh bar's copy for a refresh that could not read `unreadable` (none when it failed
/// for another reason), with paths under `home` shortened to `~`. What was tracked in an
/// unreadable folder is left as it was, so the copy says so.
pub(crate) fn refresh_failure_copy(
    unreadable: &[UnreadableHarnessFolder],
    home: Option<&str>,
) -> RefreshFailureCopy {
    let path = |folder: &UnreadableHarnessFolder| {
        folder
            .path
            .as_ref()
            .map(|path| home_shortened(&path.to_string_lossy(), home))
    };
    let message = match unreadable {
        [] => REFRESH_FAILED.to_owned(),
        [folder] => {
            let place = path(folder).map_or_else(String::new, |path| format!(" ({path})"));
            format!(
                "Couldn’t read {}’s folder{place}. {UNCHANGED}",
                folder.harness_name
            )
        }
        folders => format!(
            "Couldn’t read {} AI harness folders. {UNCHANGED}",
            folders.len()
        ),
    };
    let folders = if unreadable.len() > 1 {
        unreadable
            .iter()
            .map(|folder| {
                path(folder).map_or_else(
                    || folder.harness_name.clone(),
                    |path| format!("{} · {path}", folder.harness_name),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    RefreshFailureCopy { message, folders }
}

const UNCHANGED: &str = "Your skills there are unchanged.";

/// The one-time Library notice after Kitling automatically synced differing harness copies (D1),
/// or `None` when none have been synced or the notice has been dismissed.
#[must_use]
pub(crate) fn auto_sync_notice_label(count: u64) -> Option<String> {
    match count {
        0 => None,
        1 => Some("Kitling synced 1 copy; its previous version is in Version history".to_owned()),
        count => Some(format!(
            "Kitling synced {count} copies; their previous versions are in Version history"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unreadable(harness_name: &str, path: Option<&str>) -> UnreadableHarnessFolder {
        UnreadableHarnessFolder {
            harness_name: harness_name.to_owned(),
            path: path.map(std::path::PathBuf::from),
        }
    }

    #[test]
    fn a_refresh_that_failed_otherwise_keeps_the_generic_line() {
        assert_eq!(
            refresh_failure_copy(&[], Some("/Users/ada")),
            RefreshFailureCopy {
                message: "Couldn’t refresh".to_owned(),
                folders: Vec::new(),
            }
        );
    }

    #[test]
    fn one_unreadable_folder_is_named_in_the_line() {
        assert_eq!(
            refresh_failure_copy(
                &[unreadable("Codex", Some("/Users/ada/.codex"))],
                Some("/Users/ada")
            ),
            RefreshFailureCopy {
                message: "Couldn’t read Codex’s folder (~/.codex). Your skills there are \
                          unchanged."
                    .to_owned(),
                folders: Vec::new(),
            }
        );
        assert_eq!(
            refresh_failure_copy(&[unreadable("Codex", None)], None).message,
            "Couldn’t read Codex’s folder. Your skills there are unchanged."
        );
    }

    #[test]
    fn several_unreadable_folders_are_counted_and_listed() {
        assert_eq!(
            refresh_failure_copy(
                &[
                    unreadable("Codex", Some("/Users/ada/.codex")),
                    unreadable("Cursor", Some("/Volumes/work/.cursor")),
                ],
                Some("/Users/ada")
            ),
            RefreshFailureCopy {
                message: "Couldn’t read 2 AI harness folders. Your skills there are unchanged."
                    .to_owned(),
                folders: vec![
                    "Codex · ~/.codex".to_owned(),
                    "Cursor · /Volumes/work/.cursor".to_owned(),
                ],
            }
        );
    }

    const fn banner(kind: LibraryDataErrorKind, retrying: bool) -> LibraryDataErrorBannerView {
        LibraryDataErrorBannerView { kind, retrying }
    }

    #[test]
    fn a_failure_lasts_until_a_refresh_ends_without_one() {
        let mut state = LibraryDataErrorBanner::default();
        state.observe(Some(LibraryDataErrorKind::Refresh), false);
        // A background refresh does not end it; one that succeeds does.
        state.observe(None, true);
        assert_eq!(
            state.view(),
            Some(banner(LibraryDataErrorKind::Refresh, true))
        );
        state.observe(None, false);
        assert_eq!(state.view(), None);
        // A later failure shows again, as whichever kind it is.
        state.observe(Some(LibraryDataErrorKind::Items), false);
        assert_eq!(
            state.view(),
            Some(banner(LibraryDataErrorKind::Items, false))
        );
    }

    #[test]
    fn a_retry_shows_progress_until_it_ends() {
        let mut state = LibraryDataErrorBanner::default();
        state.observe(Some(LibraryDataErrorKind::Refresh), false);

        state.retry();
        assert_eq!(
            state.view(),
            Some(banner(LibraryDataErrorKind::Refresh, true))
        );
        // The retry clears the error while it runs; the failure stays, retrying.
        state.observe(None, true);
        assert_eq!(
            state.view(),
            Some(banner(LibraryDataErrorKind::Refresh, true))
        );

        // The retry failed again: ready for another attempt.
        state.observe(Some(LibraryDataErrorKind::Refresh), false);
        assert_eq!(
            state.view(),
            Some(banner(LibraryDataErrorKind::Refresh, false))
        );

        // The next retry succeeds: the failure ends.
        state.retry();
        state.observe(None, true);
        state.observe(None, false);
        assert_eq!(state.view(), None);
    }

    #[test]
    fn a_refresh_without_a_failure_shows_no_banner() {
        let mut state = LibraryDataErrorBanner::default();
        state.observe(None, true);
        state.retry();
        assert_eq!(state.view(), None);
    }

    #[test]
    fn auto_sync_notice_label_agrees_with_count() {
        assert_eq!(auto_sync_notice_label(0), None);
        assert_eq!(
            auto_sync_notice_label(1).as_deref(),
            Some("Kitling synced 1 copy; its previous version is in Version history")
        );
        assert_eq!(
            auto_sync_notice_label(3).as_deref(),
            Some("Kitling synced 3 copies; their previous versions are in Version history")
        );
    }
}
