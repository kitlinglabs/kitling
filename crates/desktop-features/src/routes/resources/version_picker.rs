//! The Versions fact's picker in the details.
//!
//! Once a Resource has two or more published versions, the fact opens a menu of them, newest
//! first. Choosing one switches to it at once, through the Version history's own restore
//! (`resource_version_restore.rs`); the notification's Undo switches back. A version in another
//! format than the current one is listed but can't be chosen.
//!
//! History only moves forward, but the picker names versions the way people think of them:
//! switching to version 3 puts the Resource on version 3 ([`name_versions`]), not on a new
//! version 5. The restore itself shows only in the Version history.
//!
//! The Resources route owns the picker; the detail pane observes it.

use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resources::version_history::{
    HistoryScope, RESTORE_FAILED, VERSION_HISTORY_LIMIT, VersionHistoryItem, VersionRestoreRequest,
    VersionUse, history_rows, project_version_history, version_time_label,
};
use chrono::{DateTime, Local};
use domain::identifiers::{ResourceId, RevisionId};
use domain::resource::NativeSourceRef;
use domain::revision::{ResourceRevision, RevisionOrigin};
use gpui::{Context, Entity, SharedString, Task};
use std::collections::BTreeMap;
use std::rc::Rc;

pub(crate) const LOADING_VERSIONS: &str = "Loading versions…";
pub(crate) const VERSIONS_LOAD_FAILED: &str = "Couldn’t load versions";
pub(crate) const SHOW_FULL_HISTORY: &str = "Show full history";
/// Why a version can't be chosen: an agent's or command's entrypoint changed format since.
pub(crate) const IN_ANOTHER_FORMAT: &str = "in another format";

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
    /// Whether it can be switched to: false for a version in another format.
    pub(crate) usable: bool,
}

impl PickerVersion {
    /// "Version 3", or where it came from ("Edited in Kitling") when it has no number.
    pub(crate) fn title(&self) -> String {
        self.number
            .map_or_else(|| self.label.clone(), |number| format!("Version {number}"))
    }

    /// The menu item's second line: "Edited in Kitling on Dec 12, 09:41", or the time alone
    /// when the title already says where it came from; then why it can't be chosen, if it
    /// can't.
    pub(crate) fn detail(&self) -> String {
        let detail = match self.number {
            Some(_) => format!("{} on {}", self.label, self.time),
            None => self.time.clone(),
        };
        if self.usable {
            detail
        } else {
            format!("{detail} ({IN_ANOTHER_FORMAT})")
        }
    }

    /// The menu item's name: its two lines, and whether it is the version in use.
    pub(crate) fn accessible_name(&self) -> String {
        let name = format!("{}, {}", self.title(), self.detail()).replace(" → ", " to ");
        if self.is_current {
            format!("{name}, current version")
        } else {
            name
        }
    }
}

/// The trigger's words: "Version 4", or the version's time, "Dec 12, 14:02", when the count is
/// not known. The menu says when each numbered version was made.
pub(crate) fn trigger_label(number: Option<usize>, time: &str) -> String {
    number.map_or_else(|| time.to_owned(), |number| format!("Version {number}"))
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

/// How one published revision is named.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct VersionName {
    /// Where, in the newest-first list, the version it shows as is: its own place, or for a
    /// restore that brought a listed version back unchanged, that version's place.
    pub(crate) shows_as: usize,
    /// Oldest = 1, each version counted once: a restore that brought one back takes no number.
    /// `None` when the list is not the whole history.
    pub(crate) number: Option<usize>,
}

/// Names a newest-first list of published revisions, `whole` when it is the whole history. A
/// restore that brought back a listed version unchanged (same name, description and files) is
/// that version again; any other revision is a version of its own.
pub(crate) fn name_versions(published: &[&ResourceRevision], whole: bool) -> Vec<VersionName> {
    let mut names: Vec<Option<VersionName>> = vec![None; published.len()];
    let mut next = 0;
    for index in (0..published.len()).rev() {
        let revision = published[index];
        let brought_back = match revision.origin() {
            Some(RevisionOrigin::Restored { from_revision_id }) => published[index + 1..]
                .iter()
                .position(|source| source.revision_id() == from_revision_id)
                .map(|offset| index + 1 + offset)
                .filter(|&source| same_content(published[source], revision))
                .and_then(|source| names[source]),
            _ => None,
        };
        names[index] = Some(brought_back.unwrap_or_else(|| {
            next += 1;
            VersionName {
                shows_as: index,
                number: whole.then_some(next),
            }
        }));
    }
    names.into_iter().flatten().collect()
}

fn same_content(a: &ResourceRevision, b: &ResourceRevision) -> bool {
    a.bundle_digest == b.bundle_digest && a.name == b.name && a.description == b.description
}

/// The picker's list from a newest-first page of the history, through the Version history's
/// own projection: published versions only (no saved harness copies, no attempts, no restores
/// that brought a version back), numbered when `count`, the number of published revisions,
/// says the page holds them all. The version in use is the one the newest revision shows as.
pub(crate) fn picker_versions(
    revisions: &[ResourceRevision],
    sources: &[NativeSourceRef],
    count: Option<usize>,
    now: DateTime<Local>,
) -> Vec<PickerVersion> {
    let items = project_version_history(revisions, sources, &BTreeMap::new(), now);
    let listed: Vec<(&VersionHistoryItem, &ResourceRevision)> =
        history_rows(&items, HistoryScope::Published)
            .into_iter()
            .filter_map(|index| {
                let item: &VersionHistoryItem = &items[index];
                let revision = revisions
                    .iter()
                    .find(|revision| *revision.revision_id() == item.revision_id)?;
                (!revision.is_saved_copy()).then_some((item, revision))
            })
            .collect();
    let published: Vec<&ResourceRevision> = listed.iter().map(|(_, revision)| *revision).collect();
    let names = name_versions(&published, count == Some(published.len()));
    let in_use = names.first().map(|name| name.shows_as);
    listed
        .iter()
        .zip(&names)
        .enumerate()
        .filter(|(index, (_, name))| name.shows_as == *index)
        .map(|(index, ((item, revision), name))| PickerVersion {
            revision_id: item.revision_id.clone(),
            number: name.number,
            label: item.label.clone(),
            time: version_time_label(&revision.created_at, now),
            is_current: in_use == Some(index),
            usable: item.use_state == VersionUse::Available,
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

/// A version chosen in the menu, until the switch to it is done or failed.
struct VersionSwitch {
    resource_id: ResourceId,
    name: SharedString,
    version: PickerVersion,
    /// The version in use it switches from.
    head: RevisionId,
    pending: bool,
}

pub(crate) struct VersionPicker {
    library: Entity<LibrarySessionController>,
    /// The Resource and version in use the list was read for.
    list_for: Option<(ResourceId, RevisionId)>,
    list: PickerList,
    list_generation: u64,
    list_task: Option<Task<()>>,
    switch: Option<VersionSwitch>,
    /// Changes with every switch chosen, so a late answer for an earlier one is dropped.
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
            switch: None,
            session: 0,
        }
    }

    pub(crate) const fn list(&self) -> &PickerList {
        &self.list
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
                Ok(revisions) => {
                    let now = cx.update(|cx| crate::features::relative_time::local_now(cx));
                    PickerList::Loaded(picker_versions(&revisions, &sources, count, now).into())
                }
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

    /// Chooses the listed version `revision_id` of `resource_id`, whose version in use is
    /// `head`, to switch to; whether there is anything to switch: the version in use, one in
    /// another format, or a switch already under way chooses nothing.
    pub(crate) fn choose(
        &mut self,
        revision_id: &RevisionId,
        resource_id: ResourceId,
        name: SharedString,
        head: RevisionId,
    ) -> bool {
        if self.switch.as_ref().is_some_and(|switch| switch.pending) {
            return false;
        }
        let PickerList::Loaded(versions) = &self.list else {
            return false;
        };
        let Some(version) = versions
            .iter()
            .find(|version| version.revision_id == *revision_id)
            .filter(|version| !version.is_current && version.usable)
            .cloned()
        else {
            return false;
        };
        self.session = self.session.wrapping_add(1);
        self.switch = Some(VersionSwitch {
            resource_id,
            name,
            version,
            head,
            pending: false,
        });
        true
    }

    /// The Resource the chosen switch is of, until it is done or failed.
    pub(crate) fn switching(&self) -> Option<&ResourceId> {
        self.switch.as_ref().map(|switch| &switch.resource_id)
    }

    /// Forgets the list and any switch not yet sent, as when the Library changes.
    pub(crate) fn reset(&mut self, cx: &mut Context<Self>) {
        self.list_for = None;
        self.list = PickerList::Idle;
        self.list_task = None;
        self.list_generation = self.list_generation.wrapping_add(1);
        self.switch = None;
        self.session = self.session.wrapping_add(1);
        cx.notify();
    }

    /// Sends the chosen switch: the chosen version, over the version in use it was chosen from.
    pub(crate) fn begin_restore(&mut self) -> Result<VersionRestoreRequest, &'static str> {
        let session = self.session;
        let Some(switch) = self.switch.as_mut().filter(|switch| !switch.pending) else {
            return Err(RESTORE_FAILED);
        };
        switch.pending = true;
        Ok(VersionRestoreRequest::published(
            switch.resource_id.clone(),
            switch.name.clone(),
            switch.version.revision_id.clone(),
            switch.version.number,
            switch.head.clone(),
            session,
        ))
    }

    /// The Library answered `request`: the switch is over, either way. Whether it was this
    /// picker's switch still.
    pub(crate) fn end_restore(&mut self, request: &VersionRestoreRequest) -> bool {
        let current = request.session() == self.session
            && self.switch.as_ref().is_some_and(|switch| switch.pending);
        if current {
            self.switch = None;
        }
        current
    }
}

#[cfg(test)]
#[path = "version_picker_tests.rs"]
mod tests;
