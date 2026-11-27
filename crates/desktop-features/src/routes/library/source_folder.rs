//! The Change source folder sheet (design spec S4c): up to five folders of the source's
//! repository it could move to. Use folder moves the source there and takes the files there
//! as an update Kitling applies: nothing is approved, and a member
//! with the user's own edits keeps its copy.

use domain::identifiers::{ResourceId, UpstreamSourceId};
use domain::upstream::UpstreamPath;
use gpui::Context;

/// A folder of the source's repository to move it to; `None` is the repository root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NewFolder(pub(crate) Option<UpstreamPath>);

/// The source a Resource follows, as its page acts on it: Stop updates, Check for updates,
/// Change source folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceTarget {
    pub(crate) resource_id: ResourceId,
    pub(crate) source_id: UpstreamSourceId,
    /// The folder Change source folder chose.
    pub(crate) folder: Option<NewFolder>,
    /// The Resource's name.
    pub(crate) name: String,
}

pub(crate) const USE_FOLDER: &str = "Use folder";
pub(crate) const NO_OTHER_FOLDERS: &str = "No other folders";
pub(crate) const COULDNT_LIST: &str = "Couldn't list folders";
/// At most this many folders are shown.
pub(crate) const MAX_FOLDERS: usize = 5;

/// What the sheet shows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum FolderPhase {
    #[default]
    Closed,
    Loading,
    Failed,
    Ready(Vec<Option<UpstreamPath>>),
}

/// One folder list read's identity: only the read the sheet is waiting for fills it, so a read
/// for a sheet that closed (Cancel, a Library switch) cannot fill the next one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FolderRequest(u64);

/// The sheet's state. Every open state carries the source the chosen folder moves.
#[derive(Default)]
enum FolderState {
    #[default]
    Closed,
    Loading {
        target: SourceTarget,
        request: FolderRequest,
    },
    Failed {
        target: SourceTarget,
    },
    Ready {
        target: SourceTarget,
        folders: Vec<Option<UpstreamPath>>,
        selected: Option<usize>,
    },
}

/// The Change source folder sheet's state.
#[derive(Default)]
pub(crate) struct SourceFolderSheet {
    state: FolderState,
    /// The last request issued; it outlives the sheet, so a reopened sheet's read is new.
    last_request: u64,
}

/// A folder as the list shows it; the repository root reads "Whole repository".
pub(crate) fn folder_label(folder: Option<&UpstreamPath>) -> String {
    folder.map_or_else(
        || "Whole repository".to_owned(),
        |path| domain::trust::visible_text(path.as_str()),
    )
}

impl SourceFolderSheet {
    pub(crate) fn phase(&self) -> FolderPhase {
        match &self.state {
            FolderState::Closed => FolderPhase::Closed,
            FolderState::Loading { .. } => FolderPhase::Loading,
            FolderState::Failed { .. } => FolderPhase::Failed,
            FolderState::Ready { folders, .. } => FolderPhase::Ready(folders.clone()),
        }
    }

    #[cfg(test)]
    pub(crate) const fn is_shown(&self) -> bool {
        !matches!(self.state, FolderState::Closed)
    }

    pub(crate) const fn selected(&self) -> Option<usize> {
        match &self.state {
            FolderState::Ready { selected, .. } => *selected,
            _ => None,
        }
    }

    /// The read the sheet waits for, and the source it lists the folders of.
    pub(crate) const fn loading(&self) -> Option<(FolderRequest, &SourceTarget)> {
        match &self.state {
            FolderState::Loading { target, request } => Some((*request, target)),
            _ => None,
        }
    }

    const fn next_request(&mut self) -> FolderRequest {
        self.last_request += 1;
        FolderRequest(self.last_request)
    }

    /// Opens loading the folders for `target`.
    pub(crate) fn open(&mut self, target: SourceTarget, cx: &mut Context<Self>) {
        let request = self.next_request();
        self.state = FolderState::Loading { target, request };
        cx.notify();
    }

    /// Takes the folders `request` read; at most [`MAX_FOLDERS`] are kept. Any other read's
    /// answer changes nothing.
    pub(crate) fn receive(
        &mut self,
        request: FolderRequest,
        result: Result<Vec<Option<UpstreamPath>>, String>,
        cx: &mut Context<Self>,
    ) {
        let FolderState::Loading {
            target,
            request: waiting,
        } = &self.state
        else {
            return;
        };
        if *waiting != request {
            return;
        }
        let target = target.clone();
        self.state = match result {
            Ok(mut folders) => {
                folders.truncate(MAX_FOLDERS);
                FolderState::Ready {
                    target,
                    folders,
                    selected: None,
                }
            }
            Err(error) => {
                tracing::info!(%error, "could not list a source's folders");
                FolderState::Failed { target }
            }
        };
        cx.notify();
    }

    pub(crate) fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if let FolderState::Ready {
            folders, selected, ..
        } = &mut self.state
            && index < folders.len()
        {
            *selected = Some(index);
            cx.notify();
        }
    }

    /// The chosen folder, for Use folder.
    pub(crate) fn chosen(&self) -> Option<NewFolder> {
        match &self.state {
            FolderState::Ready {
                folders, selected, ..
            } => selected
                .and_then(|index| folders.get(index).cloned())
                .map(NewFolder),
            _ => None,
        }
    }

    /// What Use folder moves: the source at the chosen folder.
    pub(crate) fn chosen_target(&self) -> Option<SourceTarget> {
        let folder = self.chosen()?;
        let FolderState::Ready { target, .. } = &self.state else {
            return None;
        };
        let mut target = target.clone();
        target.folder = Some(folder);
        Some(target)
    }

    /// Try again after the folders could not be listed: loads them with a new read.
    pub(crate) fn retry(&mut self, cx: &mut Context<Self>) {
        if let FolderState::Failed { target } = std::mem::take(&mut self.state) {
            self.open(target, cx);
        }
    }

    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.state = FolderState::Closed;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};

    #[gpui::test]
    fn at_most_five_folders_and_nothing_preselected(cx: &mut TestAppContext) {
        let sheet = cx.new(|_| SourceFolderSheet::default());
        sheet.update(cx, |sheet, cx| {
            sheet.open(
                SourceTarget {
                    resource_id: desktop_app::test_id("notes"),
                    source_id: desktop_app::test_id("source-1"),
                    folder: None,
                    name: "notes".into(),
                },
                cx,
            );
            let folders = (0..8)
                .map(|index| UpstreamPath::parse(&format!("skills/{index}")).ok())
                .collect();
            let (request, _) = sheet.loading().unwrap_or_else(|| panic!("loading"));
            sheet.receive(request, Ok(folders), cx);
            assert!(matches!(sheet.phase(), FolderPhase::Ready(folders) if folders.len() == 5));
            assert_eq!(sheet.chosen(), None, "nothing is preselected");
            sheet.select(1, cx);
            assert_eq!(
                sheet
                    .chosen()
                    .and_then(|folder| folder.0)
                    .map(|path| path.to_string()),
                Some("skills/1".to_owned())
            );
        });
        assert_eq!(folder_label(None), "Whole repository");
    }

    /// Only the read the sheet waits for fills it: not one for a sheet that closed and opened
    /// again, nor the read a Try again replaced.
    #[gpui::test]
    fn only_the_current_read_fills_the_sheet(cx: &mut TestAppContext) {
        let target = SourceTarget {
            resource_id: desktop_app::test_id("notes"),
            source_id: desktop_app::test_id("source-1"),
            folder: None,
            name: "notes".into(),
        };
        let sheet = cx.new(|_| SourceFolderSheet::default());
        sheet.update(cx, |sheet, cx| {
            sheet.open(target.clone(), cx);
            let (old, _) = sheet.loading().unwrap_or_else(|| panic!("loading"));
            sheet.close(cx);
            sheet.open(target.clone(), cx);
            let (new, _) = sheet.loading().unwrap_or_else(|| panic!("loading"));
            sheet.receive(old, Ok(vec![None]), cx);
            assert_eq!(
                sheet.phase(),
                FolderPhase::Loading,
                "the closed sheet's read"
            );
            sheet.receive(new, Err("offline".into()), cx);
            assert_eq!(sheet.phase(), FolderPhase::Failed);
            sheet.retry(cx);
            sheet.receive(new, Ok(vec![None]), cx);
            assert_eq!(sheet.phase(), FolderPhase::Loading, "the replaced read");
            let (retried, _) = sheet.loading().unwrap_or_else(|| panic!("loading"));
            sheet.receive(retried, Ok(vec![None]), cx);
            assert_eq!(sheet.phase(), FolderPhase::Ready(vec![None]));
        });
    }
}
