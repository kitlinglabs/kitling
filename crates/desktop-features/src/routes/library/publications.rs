//! A Skill's publications as its details show them (docs/marketplace-publishing-plan.md,
//! Desktop): the Marketplace row under Versions, one per marketplace clone it was added to, and
//! the changed-there dialog that Replace with yours opens. States are read when a Skill's
//! details open and after each publish; nothing polls git.

use super::share_sheet::{FilesPreview, ShareRequest};
use domain::identifiers::ResourceId;
use engine::publication::PublicationState;
use gpui::Context;
use runtime::marketplace_publish::{Destination, PublicationStatus};
use std::path::{Path, PathBuf};

/// What a Marketplace row offers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PublicationAction {
    /// Publishes the Skill's newer version there.
    UpdateItThere,
    /// Asks, then replaces the folder changed there with the Skill's files.
    ReplaceWithYours,
    /// Picks the clone where it is now.
    Locate,
    /// Shows the clone in Finder, where the change waits to be committed and pushed.
    ShowInFinder,
}

impl PublicationAction {
    pub(crate) const fn label(self) -> &'static str {
        use super::share_sheet::{LOCATE, REPLACE_WITH_YOURS, SHOW_IN_FINDER, UPDATE_IT_THERE};
        match self {
            Self::UpdateItThere => UPDATE_IT_THERE,
            Self::ReplaceWithYours => REPLACE_WITH_YOURS,
            Self::Locate => LOCATE,
            Self::ShowInFinder => SHOW_IN_FINDER,
        }
    }
}

/// A Marketplace row: its words and its one action.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PublicationLine {
    pub(crate) text: String,
    /// Shown as a warning: the folder needs the user (changed there, or gone).
    pub(crate) flagged: bool,
    pub(crate) action: Option<PublicationAction>,
}

/// The row for a publication in `state` to the marketplace `name`.
pub(crate) fn publication_line(state: PublicationState, name: &str) -> PublicationLine {
    let (text, flagged, action) = match state {
        // The next step is the user's commit and push, in the clone Show in Finder opens.
        PublicationState::WaitingToCommit => (
            format!("{name} · waiting for you to commit"),
            false,
            Some(PublicationAction::ShowInFinder),
        ),
        PublicationState::Published => (name.to_owned(), false, None),
        PublicationState::Behind => (
            format!("{name} has an older version"),
            false,
            Some(PublicationAction::UpdateItThere),
        ),
        PublicationState::ChangedThere => (
            format!("{name} has changes made outside Kitling"),
            true,
            Some(PublicationAction::ReplaceWithYours),
        ),
        PublicationState::Missing => (
            format!("Can't find {name}"),
            true,
            Some(PublicationAction::Locate),
        ),
    };
    PublicationLine {
        text,
        flagged,
        action,
    }
}

/// The publications of the Skill whose details are open.
#[derive(Default)]
pub(crate) struct Publications {
    resource_id: Option<ResourceId>,
    statuses: Vec<PublicationStatus>,
    request: Option<ShareRequest>,
    last_request: u64,
    /// A row's action runs: its clone.
    busy: Option<PathBuf>,
    /// A row's action changed nothing: its clone and why.
    failure: Option<(PathBuf, String)>,
}

impl Publications {
    /// The publications of `resource_id`, as last read; none for another Skill.
    pub(crate) fn of(&self, resource_id: &ResourceId) -> &[PublicationStatus] {
        if self.resource_id.as_ref() == Some(resource_id) {
            &self.statuses
        } else {
            &[]
        }
    }

    pub(crate) fn busy(&self) -> Option<&Path> {
        self.busy.as_deref()
    }

    pub(crate) fn failure_for(&self, clone: &Path) -> Option<&str> {
        self.failure
            .as_ref()
            .filter(|(path, _)| path == clone)
            .map(|(_, text)| text.as_str())
    }

    /// Reads `resource_id`'s publications again. Another Skill's rows go at once.
    pub(crate) fn load(&mut self, resource_id: ResourceId, cx: &mut Context<Self>) -> ShareRequest {
        if self.resource_id.as_ref() != Some(&resource_id) {
            self.statuses.clear();
            self.busy = None;
            self.failure = None;
        }
        self.resource_id = Some(resource_id);
        self.last_request += 1;
        let request = ShareRequest::new(self.last_request);
        self.request = Some(request);
        cx.notify();
        request
    }

    /// Takes what `request` read. A failed read keeps the rows shown.
    pub(crate) fn receive(
        &mut self,
        request: ShareRequest,
        result: Result<Vec<PublicationStatus>, String>,
        cx: &mut Context<Self>,
    ) {
        if self.request != Some(request) {
            return;
        }
        self.request = None;
        match result {
            Ok(statuses) => self.statuses = statuses,
            Err(error) => tracing::info!(%error, "could not read a skill's publications"),
        }
        cx.notify();
    }

    /// A row's action on `clone` starts.
    pub(crate) fn begin(&mut self, clone: PathBuf, cx: &mut Context<Self>) -> bool {
        if self.busy.is_some() {
            return false;
        }
        self.failure = None;
        self.busy = Some(clone);
        cx.notify();
        true
    }

    /// A row's action on `clone` ended; a failure says why under the row.
    pub(crate) fn ended(&mut self, clone: &Path, failure: Option<String>, cx: &mut Context<Self>) {
        if self.busy.as_deref() == Some(clone) {
            self.busy = None;
        }
        self.failure = failure.map(|text| (clone.to_path_buf(), text));
        cx.notify();
    }
}

/// What Replace with yours replaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReplaceTarget {
    pub(crate) resource_id: ResourceId,
    pub(crate) skill: String,
    /// The marketplace's name.
    pub(crate) marketplace: String,
    pub(crate) clone: PathBuf,
    pub(crate) destination: Destination,
    /// Opened from the Share sheet, whose Done step follows; else from a Marketplace row.
    pub(crate) from_sheet: bool,
    /// Locate found the Skill at `clone`: the lost clone's row, forgotten once replaced.
    pub(crate) forgets: Option<PathBuf>,
}

/// The changed-there dialog's state.
#[derive(Default)]
pub(crate) struct ReplaceDialog {
    target: Option<ReplaceTarget>,
    files: FilesPreview,
    files_open: bool,
    busy: bool,
    error: Option<String>,
    request: Option<ShareRequest>,
    last_request: u64,
}

impl ReplaceDialog {
    pub(crate) const fn files(&self) -> &FilesPreview {
        &self.files
    }

    pub(crate) const fn files_open(&self) -> bool {
        self.files_open
    }

    pub(crate) const fn busy(&self) -> bool {
        self.busy
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Opens for `target`, waiting for what differs.
    pub(crate) fn open(&mut self, target: ReplaceTarget, cx: &mut Context<Self>) -> ShareRequest {
        self.target = Some(target);
        self.files = FilesPreview::Loading;
        self.files_open = false;
        self.busy = false;
        self.error = None;
        self.last_request += 1;
        let request = ShareRequest::new(self.last_request);
        self.request = Some(request);
        cx.notify();
        request
    }

    /// Takes what differs, read by `request`: only the files inside the Skill's own folder.
    pub(crate) fn receive(
        &mut self,
        request: ShareRequest,
        result: Result<Vec<PathBuf>, String>,
        skill_folder: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        if self.request != Some(request) {
            return;
        }
        self.request = None;
        self.files = match result {
            Ok(files) => FilesPreview::Ready(
                files
                    .into_iter()
                    .filter(|file| skill_folder.is_none_or(|folder| file.starts_with(folder)))
                    .collect(),
            ),
            Err(error) => {
                tracing::info!(%error, "could not read what differs");
                FilesPreview::Unavailable
            }
        };
        cx.notify();
    }

    pub(crate) fn toggle_files(&mut self, cx: &mut Context<Self>) {
        self.files_open = !self.files_open;
        cx.notify();
    }

    /// Replace with yours starts, unless it already runs.
    pub(crate) fn begin(&mut self, cx: &mut Context<Self>) -> Option<ReplaceTarget> {
        if self.busy {
            return None;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        self.target.clone()
    }

    /// Replace with yours failed: why, in the dialog.
    pub(crate) fn failed(&mut self, error: String, cx: &mut Context<Self>) {
        self.busy = false;
        self.error = Some(error);
        cx.notify();
    }

    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.target = None;
        self.request = None;
        self.busy = false;
        self.error = None;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};

    /// Each state's row says where the Skill is and offers its one way on; a folder that needs
    /// the user is flagged (in words, never colour alone).
    #[test]
    fn each_state_has_its_row() {
        let cases = [
            (
                PublicationState::WaitingToCommit,
                "team-plugins · waiting for you to commit",
                false,
                Some(PublicationAction::ShowInFinder),
            ),
            (PublicationState::Published, "team-plugins", false, None),
            (
                PublicationState::Behind,
                "team-plugins has an older version",
                false,
                Some(PublicationAction::UpdateItThere),
            ),
            (
                PublicationState::ChangedThere,
                "team-plugins has changes made outside Kitling",
                true,
                Some(PublicationAction::ReplaceWithYours),
            ),
            (
                PublicationState::Missing,
                "Can't find team-plugins",
                true,
                Some(PublicationAction::Locate),
            ),
        ];
        for (state, text, flagged, action) in cases {
            assert_eq!(
                publication_line(state, "team-plugins"),
                PublicationLine {
                    text: text.to_owned(),
                    flagged,
                    action
                },
                "{state:?}"
            );
        }
        assert_eq!(PublicationAction::UpdateItThere.label(), "Update it there");
        assert_eq!(
            PublicationAction::ReplaceWithYours.label(),
            "Replace with yours"
        );
        assert_eq!(PublicationAction::Locate.label(), "Locate");
        assert_eq!(PublicationAction::ShowInFinder.label(), "Show in Finder");
    }

    /// Only the newest read fills the rows, another Skill's rows never show, and a row's
    /// failure stays under that row until the next action.
    #[gpui::test]
    fn only_the_current_read_fills_the_rows(cx: &mut TestAppContext) {
        let one: ResourceId = desktop_app::test_id("one");
        let two: ResourceId = desktop_app::test_id("two");
        let publications = cx.new(|_| Publications::default());
        publications.update(cx, |publications, cx| {
            let old = publications.load(one.clone(), cx);
            let new = publications.load(one.clone(), cx);
            publications.receive(old, Err("stale".into()), cx);
            publications.receive(new, Ok(Vec::new()), cx);
            assert!(publications.of(&one).is_empty());
            assert!(publications.of(&two).is_empty());
            let clone = PathBuf::from("/work/team-plugins");
            assert!(publications.begin(clone.clone(), cx));
            assert!(
                !publications.begin(clone.clone(), cx),
                "one action at a time"
            );
            publications.ended(&clone, Some("Couldn't update.".into()), cx);
            assert_eq!(publications.busy(), None);
            assert_eq!(publications.failure_for(&clone), Some("Couldn't update."));
            assert_eq!(publications.failure_for(Path::new("/other")), None);
            publications.load(two.clone(), cx);
            assert_eq!(publications.failure_for(&clone), None, "another Skill's");
        });
    }

    /// What differs lists only files in the Skill's own folder, never the manifests whose
    /// version a publish raises.
    #[gpui::test]
    fn what_differs_is_inside_the_skill_folder(cx: &mut TestAppContext) {
        let dialog = cx.new(|_| ReplaceDialog::default());
        dialog.update(cx, |dialog, cx| {
            let request = dialog.open(
                ReplaceTarget {
                    resource_id: desktop_app::test_id("one"),
                    skill: "ui-ux-review".into(),
                    marketplace: "team-plugins".into(),
                    clone: PathBuf::from("/work/team-plugins"),
                    destination: Destination::Candidate(PathBuf::from("/work/team-plugins")),
                    from_sheet: false,
                    forgets: None,
                },
                cx,
            );
            dialog.receive(
                request,
                Ok(vec![
                    PathBuf::from("skills/ui-ux-review/NOTES.md"),
                    PathBuf::from(".claude-plugin/plugin.json"),
                ]),
                Some(Path::new("skills/ui-ux-review")),
                cx,
            );
            assert_eq!(
                dialog.files(),
                &FilesPreview::Ready(vec![PathBuf::from("skills/ui-ux-review/NOTES.md")])
            );
            assert!(dialog.begin(cx).is_some());
            assert!(dialog.begin(cx).is_none(), "one Replace at a time");
            dialog.failed("Couldn't replace it.".into(), cx);
            assert_eq!(dialog.error(), Some("Couldn't replace it."));
            assert!(!dialog.busy());
        });
    }
}
