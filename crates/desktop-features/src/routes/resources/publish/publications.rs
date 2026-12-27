//! A Skill's publications as its details show them.
//!
//! One Marketplace row per marketplace clone the Skill was added to, and the changed-there
//! dialog that Replace with yours opens. States are read when a Skill's details open and after
//! each publish; nothing polls git.

use super::share_sheet::{FilesPreview, ShareRequest};
use domain::identifiers::ResourceId;
use engine::publication::PublicationState;
use gpui::Context;
use runtime::marketplace_publish::{Destination, PublicationStatus};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PublicationAction {
    UpdateItThere,
    ReplaceWithYours,
    Locate,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PublicationLine {
    pub(crate) text: String,
    pub(crate) flagged: bool,
    pub(crate) action: Option<PublicationAction>,
}

pub(crate) fn publication_line(state: PublicationState, name: &str) -> PublicationLine {
    let (text, flagged, action) = match state {
        // The next step is the user's commit and push, in the clone Show in Finder opens.
        PublicationState::WaitingToCommit => (
            format!("{name} is waiting for you to commit"),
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

#[derive(Default)]
pub(crate) struct Publications {
    resource_id: Option<ResourceId>,
    statuses: Vec<PublicationStatus>,
    request: Option<ShareRequest>,
    last_request: u64,
    busy: Option<PathBuf>,
    failure: Option<(PathBuf, String)>,
}

impl Publications {
    pub(crate) fn shows(&self, resource_id: &ResourceId) -> bool {
        self.resource_id.as_ref() == Some(resource_id)
    }

    pub(crate) fn of(&self, resource_id: &ResourceId) -> &[PublicationStatus] {
        if self.shows(resource_id) {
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

    pub(crate) fn load(&mut self, resource_id: ResourceId, cx: &mut Context<Self>) -> ShareRequest {
        if !self.shows(&resource_id) {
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

    pub(crate) fn begin(&mut self, clone: PathBuf, cx: &mut Context<Self>) -> bool {
        if self.busy.is_some() {
            return false;
        }
        self.failure = None;
        self.busy = Some(clone);
        cx.notify();
        true
    }

    /// A publish of `resource_id` ended. Another Skill can show by now, from the same clone.
    pub(crate) fn ended(
        &mut self,
        resource_id: &ResourceId,
        clone: &Path,
        failure: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.shows(resource_id) {
            return;
        }
        if self.busy.as_deref() == Some(clone) {
            self.busy = None;
        }
        self.failure = failure.map(|text| (clone.to_path_buf(), text));
        cx.notify();
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReplaceTarget {
    pub(crate) resource_id: ResourceId,
    pub(crate) skill: String,
    pub(crate) marketplace: String,
    pub(crate) clone: PathBuf,
    pub(crate) destination: Destination,
    pub(crate) from_sheet: bool,
    pub(crate) forgets: Option<PathBuf>,
}

#[derive(Default)]
pub(crate) struct ReplaceDialog {
    target: Option<ReplaceTarget>,
    files: FilesPreview,
    files_open: bool,
    /// The Replace under way, which goes on when the dialog is cancelled.
    replacing: Option<ShareRequest>,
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
        self.replacing.is_some()
    }

    const fn next_request(&mut self) -> ShareRequest {
        self.last_request += 1;
        ShareRequest::new(self.last_request)
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(crate) fn open(&mut self, target: ReplaceTarget, cx: &mut Context<Self>) -> ShareRequest {
        self.target = Some(target);
        self.files = FilesPreview::Loading;
        self.files_open = false;
        self.replacing = None;
        self.error = None;
        let request = self.next_request();
        self.request = Some(request);
        cx.notify();
        request
    }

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

    pub(crate) fn begin(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(ShareRequest, ReplaceTarget)> {
        if self.busy() {
            return None;
        }
        let target = self.target.clone()?;
        let request = self.next_request();
        self.replacing = Some(request);
        self.error = None;
        cx.notify();
        Some((request, target))
    }

    /// Takes the answer to `request`, with why it failed; returns whether the dialog still
    /// waited for it, and not for another Skill's opened since.
    pub(crate) fn ended(
        &mut self,
        request: ShareRequest,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.replacing != Some(request) {
            return false;
        }
        self.replacing = None;
        self.error = error;
        cx.notify();
        true
    }

    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.target = None;
        self.request = None;
        self.replacing = None;
        self.error = None;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};

    #[test]
    fn each_state_has_its_row() {
        let cases = [
            (
                PublicationState::WaitingToCommit,
                "team-plugins is waiting for you to commit",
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
            publications.ended(&one, &clone, Some("Couldn't update.".into()), cx);
            assert_eq!(publications.busy(), None);
            assert_eq!(publications.failure_for(&clone), Some("Couldn't update."));
            assert_eq!(publications.failure_for(Path::new("/other")), None);
            publications.load(two.clone(), cx);
            assert_eq!(publications.failure_for(&clone), None, "another Skill's");

            assert!(publications.begin(clone.clone(), cx));
            publications.ended(&one, &clone, Some("Couldn't update.".into()), cx);
            assert_eq!(publications.failure_for(&clone), None, "another Skill's");
            assert_eq!(publications.busy(), Some(clone.as_path()));
        });
    }

    #[gpui::test]
    fn what_differs_is_inside_the_skill_folder(cx: &mut TestAppContext) {
        let dialog = cx.new(|_| ReplaceDialog::default());
        dialog.update(cx, |dialog, cx| {
            let target = ReplaceTarget {
                resource_id: desktop_app::test_id("one"),
                skill: "ui-ux-review".into(),
                marketplace: "team-plugins".into(),
                clone: PathBuf::from("/work/team-plugins"),
                destination: Destination::Candidate(PathBuf::from("/work/team-plugins")),
                from_sheet: false,
                forgets: None,
            };
            let request = dialog.open(target.clone(), cx);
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
            let begin = |dialog: &mut ReplaceDialog, cx: &mut Context<_>| {
                dialog.begin(cx).map_or_else(
                    || panic!("nothing is being replaced"),
                    |(request, _)| request,
                )
            };
            let first = begin(dialog, cx);
            assert!(dialog.begin(cx).is_none(), "one Replace at a time");
            assert!(dialog.ended(first, Some("Couldn't replace it.".into()), cx));
            assert_eq!(dialog.error(), Some("Couldn't replace it."));
            assert!(!dialog.busy());

            // Cancelled while it ran, then opened for another.
            let cancelled = begin(dialog, cx);
            dialog.close(cx);
            dialog.open(target, cx);
            let shown = begin(dialog, cx);
            assert!(!dialog.ended(cancelled, Some("Couldn't replace it.".into()), cx));
            assert_eq!((dialog.error(), dialog.busy()), (None, true));
            assert!(dialog.ended(shown, None, cx));
        });
    }
}
