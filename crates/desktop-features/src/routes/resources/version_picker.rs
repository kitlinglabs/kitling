//! The Versions fact's picker in the details (frame F in the version history wireframes): once a
//! Resource has two or more published versions, the fact names the version in use and opens a
//! menu of the published versions, newest first. Choosing an earlier one previews it in the
//! details, read-only; nothing changes in the Library until Restore, which runs the Version
//! history's own restore (`resource_version_restore.rs`).
//!
//! [`VersionPicker`] holds the menu's list, read from the same published history the Version
//! history projects, and the preview. The Resources route owns it and ends the preview when the
//! selection, the head, or the edit moves on; the detail pane observes it.

use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resources::resource_inspector::ResourceContentKind;
use crate::routes::resources::version_history::{
    HistoryScope, RESTORE_FAILED, VERSION_HISTORY_LIMIT, VersionHistoryItem, VersionRestoreRequest,
    history_rows, project_version_history, version_time_label,
};
use chrono::{DateTime, Local};
use domain::identifiers::{ResourceId, RevisionId};
use domain::resource::NativeSourceRef;
use domain::revision::ResourceRevision;
use engine::read_models::{RevisionFileContent, RevisionFiles};
use gpui::{AppContext as _, Context, Entity, ScrollHandle, SharedString, Subscription, Task};
use gpui_component::text::TextViewState;
use std::collections::BTreeMap;
use std::rc::Rc;

pub(crate) const LOADING_VERSIONS: &str = "Loading versions…";
pub(crate) const VERSIONS_LOAD_FAILED: &str = "Couldn’t load versions";
pub(crate) const SHOW_FULL_HISTORY: &str = "Show full history";
pub(crate) const PREVIEW_LOAD_FAILED: &str = "Couldn’t load this version.";
pub(crate) const BACK_TO_CURRENT: &str = "Back to current";
pub(crate) const SHOW_IN_HISTORY: &str = "Show in history";
pub(crate) const RESTORE: &str = "Restore";

/// One published version as the picker lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PickerVersion {
    pub(crate) revision_id: RevisionId,
    /// Its place among the published versions, oldest = 1; `None` when the history is longer
    /// than one read, so the count is not known.
    pub(crate) number: Option<usize>,
    /// Where it came from, in the Version history's plain words ("Edited in Kitling").
    pub(crate) label: String,
    /// "Dec 12, 14:02".
    pub(crate) time: String,
    pub(crate) is_current: bool,
    pub(crate) description: String,
}

impl PickerVersion {
    /// "Version 3 · Edited in Kitling", or the plain words alone when it has no number.
    pub(crate) fn title(&self) -> String {
        self.number.map_or_else(
            || self.label.clone(),
            |number| format!("Version {number} · {}", self.label),
        )
    }

    /// "Version 3 · Dec 12, 09:41", or the time alone when it has no number.
    pub(crate) fn short_label(&self) -> String {
        trigger_label(self.number, &self.time)
    }

    /// The menu item's name: its title and time, and whether it is the version in use.
    pub(crate) fn accessible_name(&self) -> String {
        let title = self.title().replace(" → ", " to ");
        if self.is_current {
            format!("{title}, {}, current version", self.time)
        } else {
            format!("{title}, {}", self.time)
        }
    }
}

/// The trigger's words: "Version 4 · Dec 12, 14:02", or "Dec 12, 14:02" when the count is not
/// known.
pub(crate) fn trigger_label(number: Option<usize>, time: &str) -> String {
    number.map_or_else(
        || time.to_owned(),
        |number| format!("Version {number} · {time}"),
    )
}

/// The trigger's accessible name: its words, then what it does.
pub(crate) fn trigger_accessible_name(label: &str) -> String {
    format!("{label}, choose a version")
}

/// The number the version in use gets when the Resource has `count` published versions: only
/// while that count is whole (shorter than one read of the history).
pub(crate) const fn exact_count(count: usize) -> Option<usize> {
    if count < VERSION_HISTORY_LIMIT {
        Some(count)
    } else {
        None
    }
}

/// The preview bar's title: "Viewing version 3 · Dec 12, 09:41", or "Viewing the Dec 12, 09:41
/// version" without a number.
pub(crate) fn preview_title(version: &PickerVersion) -> String {
    version.number.map_or_else(
        || format!("Viewing the {} version", version.time),
        |number| format!("Viewing version {number} · {}", version.time),
    )
}

/// The preview bar's line: what agents get meanwhile.
pub(crate) fn preview_body(current: Option<usize>) -> String {
    current.map_or_else(
        || "Agents still get the current version until you restore.".to_owned(),
        |number| format!("Agents still get version {number} until you restore."),
    )
}

/// The picker's list from a newest-first page of the history, through the Version history's
/// own projection: published versions only (no saved harness copies, no attempts), numbered
/// from `count`, the number of published versions, when it is known.
pub(crate) fn picker_versions(
    revisions: &[ResourceRevision],
    sources: &[NativeSourceRef],
    count: Option<usize>,
    now: DateTime<Local>,
) -> Vec<PickerVersion> {
    let items = project_version_history(revisions, sources, &BTreeMap::new(), now);
    history_rows(&items, HistoryScope::Published)
        .into_iter()
        .filter_map(|index| {
            let item: &VersionHistoryItem = &items[index];
            let revision = revisions
                .iter()
                .find(|revision| *revision.revision_id() == item.revision_id)?;
            (!revision.is_saved_copy()).then_some((item, revision))
        })
        .enumerate()
        .map(|(position, (item, revision))| PickerVersion {
            revision_id: item.revision_id.clone(),
            number: count
                .and_then(|count| count.checked_sub(position))
                .filter(|number| *number > 0),
            label: item.label.clone(),
            time: version_time_label(&revision.created_at, now),
            is_current: item.is_current,
            description: item.description.clone(),
        })
        .collect()
}

/// The Versions fact as a picker: the version it names, and the picker its menu reads.
#[derive(Clone)]
pub(crate) struct VersionPickerFact {
    pub(crate) label: SharedString,
    pub(crate) picker: Entity<VersionPicker>,
}

#[derive(Clone, Debug, Default)]
pub(crate) enum PickerList {
    #[default]
    Idle,
    Loading,
    Loaded(Rc<[PickerVersion]>),
    Failed,
}

/// The previewed version's content.
#[derive(Clone)]
pub(crate) enum PreviewContent {
    Loading,
    /// Rendered as the details render the current version.
    Loaded(Entity<TextViewState>),
    Failed,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum PreviewRestore {
    #[default]
    Idle,
    Pending,
    Failed(SharedString),
}

/// What the details show while previewing: the version, what agents get meanwhile, its content,
/// and where its Restore stands.
pub(crate) struct VersionPreview {
    /// The Resource previewed, and the version in use when the preview began; a new one ends
    /// it.
    pub(crate) target: PreviewTarget,
    pub(crate) version: PickerVersion,
    /// The number of the version in use, when known.
    pub(crate) current: Option<usize>,
    pub(crate) content: PreviewContent,
    pub(crate) restore: PreviewRestore,
    pub(crate) scroll: ScrollHandle,
    _read: Option<Task<()>>,
    rendered_observer: Option<Subscription>,
}

/// The shown Resource, and where its content is, to render the previewed version the same way.
pub(crate) struct PreviewTarget {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: SharedString,
    pub(crate) head: RevisionId,
    pub(crate) entrypoint_path: String,
    pub(crate) skill: bool,
    pub(crate) content_kind: ResourceContentKind,
}

pub(crate) struct VersionPicker {
    library: Entity<LibrarySessionController>,
    /// The Resource and version in use the list was read for.
    list_for: Option<(ResourceId, RevisionId)>,
    list: PickerList,
    list_generation: u64,
    list_task: Option<Task<()>>,
    preview: Option<VersionPreview>,
    /// Changes whenever a preview starts or ends, so a late read or restore answer for an
    /// earlier one is dropped.
    session: u64,
}

impl VersionPicker {
    pub(crate) const fn new(library: Entity<LibrarySessionController>) -> Self {
        Self {
            library,
            list_for: None,
            list: PickerList::Idle,
            list_generation: 0,
            list_task: None,
            preview: None,
            session: 0,
        }
    }

    pub(crate) const fn list(&self) -> &PickerList {
        &self.list
    }

    pub(crate) const fn preview(&self) -> Option<&VersionPreview> {
        self.preview.as_ref()
    }

    /// The preview, while it is of `resource_id` with `head` still in use.
    pub(crate) fn preview_of(
        &self,
        resource_id: &ResourceId,
        head: &RevisionId,
    ) -> Option<&VersionPreview> {
        self.preview.as_ref().filter(|preview| {
            preview.target.resource_id == *resource_id && preview.target.head == *head
        })
    }

    /// Reads the list for `resource_id` at `head`, unless it was already read for them.
    pub(crate) fn load(
        &mut self,
        resource_id: ResourceId,
        head: RevisionId,
        count: Option<usize>,
        sources: Vec<NativeSourceRef>,
        cx: &mut Context<Self>,
    ) {
        let key = (resource_id, head);
        if self.list_for.as_ref() == Some(&key)
            && matches!(self.list, PickerList::Loading | PickerList::Loaded(_))
        {
            return;
        }
        self.list_generation = self.list_generation.wrapping_add(1);
        let generation = self.list_generation;
        let receiver = self.library.read(cx).request_handle(cx).and_then(|handle| {
            handle.request_resource_history(key.0.clone(), VERSION_HISTORY_LIMIT)
        });
        self.list_for = Some(key);
        let Some(receiver) = receiver else {
            self.list = PickerList::Failed;
            self.list_task = None;
            cx.notify();
            return;
        };
        self.list = PickerList::Loading;
        self.list_task = Some(cx.spawn(async move |picker, cx| {
            let list = match receiver.recv().await {
                Ok(revisions) => PickerList::Loaded(
                    picker_versions(&revisions, &sources, count, Local::now()).into(),
                ),
                Err(error) => {
                    tracing::warn!(error = %error, "could not read the versions for the picker");
                    PickerList::Failed
                }
            };
            let _ = picker.update(cx, |picker, cx| {
                if picker.list_generation == generation {
                    picker.list = list;
                    picker.list_task = None;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Previews the listed version `revision_id`; the version in use ends any preview instead.
    pub(crate) fn begin_preview(
        &mut self,
        revision_id: &RevisionId,
        target: PreviewTarget,
        cx: &mut Context<Self>,
    ) {
        let PickerList::Loaded(versions) = &self.list else {
            return;
        };
        let Some(version) = versions
            .iter()
            .find(|version| version.revision_id == *revision_id)
            .cloned()
        else {
            return;
        };
        if version.is_current {
            self.leave_preview(cx);
            return;
        }
        let current = versions
            .iter()
            .find(|version| version.is_current)
            .and_then(|version| version.number);
        self.session = self.session.wrapping_add(1);
        let session = self.session;
        let receiver = self.library.read(cx).request_handle(cx).and_then(|handle| {
            handle.request_revision_files(target.resource_id.clone(), revision_id.clone())
        });
        let read = receiver.map(|receiver| {
            cx.spawn(async move |picker, cx| {
                let files = receiver.recv().await;
                let _ = picker.update(cx, |picker, cx| {
                    picker.finish_preview_read(session, files.as_ref().ok(), cx);
                });
            })
        });
        let content = if read.is_some() {
            PreviewContent::Loading
        } else {
            PreviewContent::Failed
        };
        self.preview = Some(VersionPreview {
            target,
            version,
            current,
            content,
            restore: PreviewRestore::Idle,
            scroll: ScrollHandle::new(),
            _read: read,
            rendered_observer: None,
        });
        cx.notify();
    }

    fn finish_preview_read(
        &mut self,
        session: u64,
        files: Option<&RevisionFiles>,
        cx: &mut Context<Self>,
    ) {
        if session != self.session {
            return;
        }
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        let target = &preview.target;
        let text = files.as_ref().and_then(|files| main_text(files, target));
        let Some(text) = text else {
            preview.content = PreviewContent::Failed;
            cx.notify();
            return;
        };
        let body = if target.skill {
            domain::skill_frontmatter::skill_body(text)
        } else {
            text.to_owned()
        };
        let (markdown, _) = target.content_kind.preview_markdown(&body, &target.name);
        let rendered = cx.new(|cx| TextViewState::markdown(&markdown, cx));
        // The Markdown is laid out as it parses; the details draw it again each time.
        preview.rendered_observer = Some(cx.observe(&rendered, |_, _, cx| cx.notify()));
        preview.content = PreviewContent::Loaded(rendered);
        cx.notify();
    }

    /// Ends the preview; whether one was shown.
    pub(crate) fn leave_preview(&mut self, cx: &mut Context<Self>) -> bool {
        if self.preview.take().is_none() {
            return false;
        }
        self.session = self.session.wrapping_add(1);
        cx.notify();
        true
    }

    /// Forgets the list and any preview, as when the Library changes.
    pub(crate) fn reset(&mut self, cx: &mut Context<Self>) {
        self.leave_preview(cx);
        self.list_for = None;
        self.list = PickerList::Idle;
        self.list_task = None;
        self.list_generation = self.list_generation.wrapping_add(1);
    }

    /// Restore from the preview: the previewed version, over the version in use it was
    /// previewed against.
    pub(crate) fn begin_restore(&mut self) -> Result<VersionRestoreRequest, &'static str> {
        let session = self.session;
        let Some(preview) = self.preview.as_mut() else {
            return Err(RESTORE_FAILED);
        };
        if preview.restore == PreviewRestore::Pending {
            return Err(RESTORE_FAILED);
        }
        preview.restore = PreviewRestore::Pending;
        Ok(VersionRestoreRequest::published(
            preview.target.resource_id.clone(),
            preview.target.name.clone(),
            preview.version.revision_id.clone(),
            preview.target.head.clone(),
            session,
        ))
    }

    fn restoring(&mut self, request: &VersionRestoreRequest) -> Option<&mut VersionPreview> {
        (request.session() == self.session)
            .then_some(self.preview.as_mut())
            .flatten()
            .filter(|preview| preview.restore == PreviewRestore::Pending)
    }

    pub(crate) fn fail_restore(
        &mut self,
        request: &VersionRestoreRequest,
        message: impl Into<SharedString>,
    ) -> bool {
        let Some(preview) = self.restoring(request) else {
            return false;
        };
        preview.restore = PreviewRestore::Failed(message.into());
        true
    }

    /// The restore made the previewed version current again: the preview ends.
    pub(crate) fn finish_restore(
        &mut self,
        request: &VersionRestoreRequest,
        cx: &mut Context<Self>,
    ) {
        if self.restoring(request).is_some() {
            self.leave_preview(cx);
        }
    }
}

/// The text of the revision's main file: the one at the shown Resource's entrypoint, or its
/// only file.
fn main_text<'a>(files: &'a RevisionFiles, target: &PreviewTarget) -> Option<&'a str> {
    let file = files
        .files
        .iter()
        .find(|file| file.relative_path == target.entrypoint_path)
        .or(match files.files.as_slice() {
            [only] => Some(only),
            _ => None,
        })?;
    match &file.content {
        RevisionFileContent::Text(text) => Some(text),
        RevisionFileContent::Binary(_) => None,
    }
}

#[cfg(test)]
#[path = "version_picker_tests.rs"]
mod tests;
