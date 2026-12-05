//! The Usage page's entity: the period, the overview read, and the page's own choices (the
//! trim tab and sort, the selection). The overview is an interactive read
//! beside the query store, so the view asks again on every visit, on a new period, and whenever
//! the Library's status changes while it shows.

use crate::busy_backoff::BusyRetry;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::library::pending_projection::project_usage;
use crate::routes::resource_editor::controller::submit_resource_mutation;
use crate::routes::resources::resource_route::delete::DeletionTarget;
use crate::routes::resources::resource_route::turn_off::TurnOffTarget;
use crate::routes::usage::usage_presenters::{
    DEFAULT_PERIOD, TrimGroupKind, UsageHistory, UsagePage, read_failure, usage_page,
};
use crate::routes::usage::usage_presenters::{
    UNDO, UNDO_FAILED, keep_failed, kept_description, kept_notice, not_kept_line,
};
use crate::shell::shell_state::ShellState;
use desktop_app::navigation::Route;
use desktop_app::pending_changes::Commits;
use desktop_app::pending_changes::PendingResources;
use desktop_app::supervisor::LibraryRequestHandle;
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use engine::errors::FailureClass;
use engine::insights::activity::ActivityWindow;
use engine::insights::usage_overview::{HarnessReport, UsageRow};
use engine::insights::usage_overview::{UsageOverview, UsageOverviewRequest};
use engine::mutations::{KeptResource, LibraryMutation, MutationOutcome};
use gpui::{Context, Entity, EventEmitter, ScrollHandle, SharedString, Subscription, Task, Window};
use gpui_component::{WindowExt as _, button::Button, notification::Notification};
use runtime::errors::CommandFailure;
use runtime::outcomes::LibraryMutationUpdate;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

/// What the Usage page asks the shell to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UsageViewEvent {
    /// Open this Resource in the Library.
    OpenResource(ResourceId),
    /// Open this Resource in the Library's editor.
    EditResource(ResourceId),
    /// Delete these Resources everywhere, as the Library's Delete does; `unreported` names the
    /// harnesses that can't say whether they use them.
    DeleteResources {
        targets: Vec<DeletionTarget>,
        unreported: Vec<HarnessId>,
    },
    /// Turn these Resources off, or on again when `turn_on`, as the Library's Turn off does.
    TurnOffResources {
        targets: Vec<TurnOffTarget>,
        turn_on: bool,
    },
    /// The period changed from this one: a step for Back to return to.
    PeriodChanged(ActivityWindow),
}

/// The column What you can trim is sorted by, largest first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TrimSort {
    /// What its listing adds to every session.
    EverySession,
    /// What one use loads.
    EachUse,
}

/// One overview read, matched against the latest so a slow older answer never replaces a newer
/// one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UsageReadTicket {
    generation: u64,
    period: ActivityWindow,
    /// The Library's commits the window knew of when the read started: the overview shows
    /// every change committed by then, and later ones are overlaid on it.
    commits_seen: Option<Commits>,
}

impl UsageReadTicket {
    /// This read, started once the window knew of `commits_seen`.
    const fn at(self, commits_seen: Commits) -> Self {
        Self {
            commits_seen: Some(commits_seen),
            ..self
        }
    }
}

/// Where the latest read stands.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum ReadStatus {
    #[default]
    Idle,
    /// A read, or a quiet busy retry, is in flight.
    Loading,
    /// The read failed; the copy to show.
    Failed(SharedString),
}

/// What the view does with an answer.
#[derive(Clone, Debug, Eq, PartialEq)]
#[must_use]
pub(crate) enum ReadOutcome {
    /// An older read's answer: nothing changed.
    Stale,
    /// The answer, or its failure, is now the page's.
    Applied,
    /// The Library was busy: the read stays loading to be asked again quietly
    /// ([`BusyRetry`]); `failed` is the copy to show once the retries are spent.
    Busy { failed: SharedString },
}

/// The overview the page shows and the read in flight.
#[derive(Debug, Default)]
pub(crate) struct UsageRead {
    generation: u64,
    /// The overview shown and the time it was read at, for "Last used 3 days ago".
    shown: Option<(Box<UsageOverview>, i64)>,
    /// The Library's commits the shown overview's read started after.
    shown_at: Option<Commits>,
    status: ReadStatus,
}

impl UsageRead {
    /// Starts a read for `period`, clearing any failure; earlier reads still in flight are now
    /// stale.
    pub(crate) fn begin(&mut self, period: ActivityWindow) -> UsageReadTicket {
        self.generation = self.generation.wrapping_add(1);
        self.status = ReadStatus::Loading;
        UsageReadTicket {
            generation: self.generation,
            period,
            commits_seen: None,
        }
    }

    /// Applies an answer to `ticket`'s read. A busy answer leaves it loading, for the view to
    /// ask again quietly; [`Self::fail`] ends it once the retries are spent.
    pub(crate) fn receive(
        &mut self,
        ticket: UsageReadTicket,
        now_ms: i64,
        result: Result<UsageOverview, CommandFailure>,
    ) -> ReadOutcome {
        if ticket.generation != self.generation {
            return ReadOutcome::Stale;
        }
        self.status = match result {
            Ok(overview) if overview.window == ticket.period => {
                self.shown = Some((Box::new(overview), now_ms));
                self.shown_at = ticket.commits_seen;
                ReadStatus::Idle
            }
            Ok(_) => {
                ReadStatus::Failed(read_failure("the overview answered another period").into())
            }
            Err(failure) => {
                let failed: SharedString = read_failure(&failure.detail).into();
                if failure.class == FailureClass::Busy && self.status == ReadStatus::Loading {
                    return ReadOutcome::Busy { failed };
                }
                ReadStatus::Failed(failed)
            }
        };
        ReadOutcome::Applied
    }

    /// The read in flight failed: a busy Library past its last quiet retry.
    pub(crate) fn fail(&mut self, failed: SharedString) {
        self.status = ReadStatus::Failed(failed);
    }

    /// Forgets the shown overview and any read in flight: the Library went away.
    fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.status = ReadStatus::Idle;
        self.shown = None;
        self.shown_at = None;
    }

    pub(crate) fn shown(&self) -> Option<(&UsageOverview, i64)> {
        self.shown
            .as_ref()
            .map(|(overview, now_ms)| (overview.as_ref(), *now_ms))
    }

    /// The overview to show while the page is on `period`: the shown one, unless the read for
    /// `period` failed while it is another period's, whose numbers would then read as
    /// `period`'s. While `period` still reads, the other period's numbers stay with "Updating".
    pub(crate) fn shown_for(&self, period: ActivityWindow) -> Option<(&UsageOverview, i64)> {
        self.shown()
            .filter(|(overview, _)| overview.window == period || self.error().is_none())
    }

    /// The latest read's failure, if it failed.
    pub(crate) const fn error(&self) -> Option<&SharedString> {
        match &self.status {
            ReadStatus::Failed(message) => Some(message),
            ReadStatus::Idle | ReadStatus::Loading => None,
        }
    }

    const fn is_loading(&self) -> bool {
        matches!(self.status, ReadStatus::Loading)
    }

    /// Whether a read for `period` is in flight while an overview of another period shows: the
    /// person changed the period. Background re-reads of the shown period stay quiet, since the
    /// page re-reads on every Library status change.
    pub(crate) fn is_loading_another_period(&self, period: ActivityWindow) -> bool {
        self.is_loading()
            && self
                .shown
                .as_ref()
                .is_some_and(|(overview, _)| overview.window != period)
    }
}

/// How long a shown overview answers a return to the page before the page reads it again; a
/// Library change while the page was away reads it again sooner.
const OVERVIEW_FRESH_MS: i64 = 60_000;

pub(crate) struct UsageView {
    pub(super) library: Entity<LibrarySessionController>,
    request_handle: Option<LibraryRequestHandle>,
    /// Whether a Library folder is chosen at all; without one the page asks for one.
    has_library: bool,
    shell_state: Entity<ShellState>,
    pub(super) period: ActivityWindow,
    pub(super) read: UsageRead,
    read_task: Option<Task<()>>,
    /// The Library changed while the page was away, so the shown overview may be out of date.
    stale: bool,
    /// The quiet retries of a read the Library answered busy.
    busy: BusyRetry,
    pub(super) scroll: ScrollHandle,
    /// The Not used rows chosen for Keep or Delete.
    pub(super) selected: BTreeSet<ResourceId>,
    /// The row whose actions show on a line under it (its ⋯ opened them).
    pub(super) row_actions: Option<ResourceId>,
    /// The group What you can trim shows; `None`, or a group no longer shown, shows the first.
    pub(super) trim_tab: Option<TrimGroupKind>,
    /// The column the person sorted by; `None` keeps each group's own order.
    pub(super) trim_sort: Option<TrimSort>,
    /// What you can trim's groups that show every row, not only the first few.
    pub(super) trim_show_all: BTreeSet<TrimGroupKind>,
    /// Whether the window is wide enough for the trim table to name each type beside its icon;
    /// set as each frame renders.
    pub(super) type_labels: bool,
    /// The page derived from the shown overview, the history it was derived under, and the
    /// changes in flight overlaid on it. Deriving sorts and formats every row, so it happens
    /// when any of them changes, not on every render.
    page: Option<(UsageHistory, Arc<PendingResources>, Rc<UsagePage>)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<UsageViewEvent> for UsageView {}

impl UsageView {
    pub(crate) fn new(
        library: &Entity<LibrarySessionController>,
        shell_state: Entity<ShellState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (request_handle, has_library) = {
            let library = library.read(cx);
            (library.request_handle(), library.data_root().is_some())
        };
        let subscription = cx.subscribe(library, |view, _, event, cx| match event {
            LibrarySessionEvent::Detached => {
                view.request_handle = None;
                view.read.reset();
                view.page = None;
                cx.notify();
            }
            LibrarySessionEvent::Attached(handle) => {
                view.request_handle = Some(handle.clone());
                view.has_library = true;
                view.refresh_if_shown(cx);
            }
            LibrarySessionEvent::StatusUpdated => view.refresh_if_shown(cx),
            LibrarySessionEvent::Query(_)
            | LibrarySessionEvent::ResourcePageAccepted
            | LibrarySessionEvent::ProjectAdded(_) => {}
        });
        // The changes in flight show on the rows, and a selected row's busy; a row being
        // deleted leaves the page, and with it the selection.
        let library_route = library.read(cx).library_route().clone();
        let pending = cx.observe(&library_route, |view, route, cx| {
            let pending = route.read(cx).pending_changes();
            if view
                .page
                .as_ref()
                .is_some_and(|(_, shown, _)| !Arc::ptr_eq(shown, pending))
            {
                let shown_at = view.read.shown_at;
                view.selected
                    .retain(|resource_id| !pending.deleted(resource_id, shown_at));
                cx.notify();
            }
        });
        Self {
            library: library.clone(),
            request_handle,
            has_library,
            shell_state,
            period: DEFAULT_PERIOD,
            read: UsageRead::default(),
            read_task: None,
            stale: false,
            busy: BusyRetry::default(),
            scroll: ScrollHandle::new(),
            selected: BTreeSet::new(),
            row_actions: None,
            trim_tab: None,
            trim_sort: None,
            trim_show_all: BTreeSet::new(),
            type_labels: true,
            page: None,
            _subscriptions: vec![subscription, pending],
        }
    }

    pub(crate) const fn period(&self) -> ActivityWindow {
        self.period
    }

    pub(super) const fn has_library(&self) -> bool {
        self.has_library || self.request_handle.is_some()
    }

    /// Restores a history entry's period. The route's visit reads it.
    pub(crate) const fn restore_period(&mut self, period: ActivityWindow) {
        self.period = period;
    }

    /// The person chose `period`: the page reads it and the step goes in the history.
    pub(super) fn choose_period(&mut self, period: ActivityWindow, cx: &mut Context<Self>) {
        if period == self.period {
            return;
        }
        let previous = std::mem::replace(&mut self.period, period);
        cx.emit(UsageViewEvent::PeriodChanged(previous));
        self.refresh(cx);
    }

    fn refresh_if_shown(&mut self, cx: &mut Context<Self>) {
        if self.shell_state.read(cx).route() == Route::Usage {
            self.refresh(cx);
        } else {
            self.stale = true;
        }
    }

    /// The route shows the page: it reads the overview again unless the one shown is this
    /// period's, read in the last minute, with no Library change since.
    pub(crate) fn show(&mut self, cx: &mut Context<Self>) {
        let now_ms = crate::features::relative_time::now_ms(cx);
        let fresh = !self.stale
            && self.read.error().is_none()
            && self.read.shown().is_some_and(|(overview, read_at)| {
                overview.window == self.period && now_ms.saturating_sub(read_at) < OVERVIEW_FRESH_MS
            });
        if !fresh {
            self.refresh(cx);
        }
    }

    /// Reads the overview for the current period. The page keeps what it shows until the
    /// answer arrives, so nothing moves while it reads.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.stale = false;
        if self.request_handle.is_some() {
            self.busy.reset();
            let ticket = self.read.begin(self.period);
            self.read(ticket, cx);
        }
        cx.notify();
    }

    /// Asks for `ticket`'s period; the answer applies unless a newer read began meanwhile.
    /// Without a request handle it asks nothing: attaching a Library refreshes the page.
    fn read(&mut self, ticket: UsageReadTicket, cx: &Context<Self>) {
        let Some(handle) = self.request_handle.clone() else {
            return;
        };
        let now_ms = crate::features::relative_time::now_ms(cx);
        let ticket = ticket.at(self
            .library
            .read(cx)
            .library_route()
            .read(cx)
            .pending_changes()
            .commits());
        let read = handle.read_usage_overview(UsageOverviewRequest::new(ticket.period, now_ms), cx);
        self.read_task = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |view, cx| view.receive(ticket, now_ms, result, cx));
        }));
    }

    pub(super) fn receive(
        &mut self,
        ticket: UsageReadTicket,
        now_ms: i64,
        result: Result<UsageOverview, CommandFailure>,
        cx: &mut Context<Self>,
    ) {
        match self.read.receive(ticket, now_ms, result) {
            ReadOutcome::Stale => {}
            ReadOutcome::Busy { failed } => {
                let retried = self
                    .busy
                    .schedule(cx, move |view, cx| view.read(ticket, cx));
                if !retried {
                    self.read.fail(failed);
                    cx.notify();
                }
            }
            ReadOutcome::Applied => {
                self.page = None;
                // A row that is no longer a candidate (kept, deleted, used) leaves the selection.
                if let Some((overview, _)) = self.read.shown() {
                    let shown = overview
                        .candidates
                        .iter()
                        .map(|row| &row.resource_id)
                        .collect::<BTreeSet<_>>();
                    self.selected.retain(|id| shown.contains(id));
                }
                cx.notify();
            }
        }
    }

    /// The page for the shown overview with the changes in flight overlaid, derived again only
    /// when the overview, the Library's history reading, or the changes changed since the last
    /// render.
    pub(super) fn page(&mut self, cx: &gpui::App) -> Option<Rc<UsagePage>> {
        let (overview, now_ms) = self.read.shown_for(self.period)?;
        let library = self.library.read(cx);
        let (read, reading) = (
            library.usage_history_read(),
            library.usage_history_reading(),
        );
        let pending = Arc::clone(library.library_route().read(cx).pending_changes());
        if let Some((derived_under, derived_with, page)) = &self.page
            && Arc::ptr_eq(derived_with, &pending)
            && match derived_under {
                UsageHistory::Read => read,
                UsageHistory::Reading { still } => !read && still.as_slice() == reading,
            }
        {
            return Some(Rc::clone(page));
        }
        let history = if read {
            UsageHistory::Read
        } else {
            UsageHistory::Reading {
                still: reading.to_vec(),
            }
        };
        let overview = project_usage(overview, self.read.shown_at, &pending);
        let page = Rc::new(usage_page(&overview, &history, now_ms));
        self.page = Some((history, pending, Rc::clone(&page)));
        Some(page)
    }

    /// The Can go rows shown, in order.
    fn candidates(&self) -> &[UsageRow] {
        self.read
            .shown()
            .map_or(&[], |(overview, _)| overview.candidates.as_slice())
    }

    /// The shown candidates among `ids`, in the page's order.
    fn candidates_among(&self, ids: &BTreeSet<ResourceId>) -> Vec<UsageRow> {
        self.candidates()
            .iter()
            .filter(|row| ids.contains(&row.resource_id))
            .cloned()
            .collect()
    }

    /// The shown rows of What you can trim among `ids`, candidates or not, each once.
    fn listed_among(&self, ids: &BTreeSet<ResourceId>) -> Vec<UsageRow> {
        let Some((overview, _)) = self.read.shown() else {
            return Vec::new();
        };
        let mut seen = BTreeSet::new();
        overview
            .candidates
            .iter()
            .chain(&overview.listed)
            .filter(|row| ids.contains(&row.resource_id) && seen.insert(&row.resource_id))
            .cloned()
            .collect()
    }

    pub(super) fn set_selected(
        &mut self,
        resource_id: &ResourceId,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        if selected {
            self.selected.insert(resource_id.clone());
        } else {
            self.selected.remove(resource_id);
        }
        cx.notify();
    }

    /// The group What you can trim shows among `shown`: the chosen one while it is shown, else
    /// the first.
    pub(super) fn trim_tab_among(&self, shown: &[TrimGroupKind]) -> Option<TrimGroupKind> {
        self.trim_tab
            .filter(|kind| shown.contains(kind))
            .or_else(|| shown.first().copied())
    }

    /// Shows one group. The selection lives in Suggested to delete, so leaving it clears the
    /// selection rather than keeping it out of sight.
    pub(super) fn choose_trim_tab(&mut self, kind: TrimGroupKind, cx: &mut Context<Self>) {
        self.trim_tab = Some(kind);
        if kind != TrimGroupKind::Suggested {
            self.selected.clear();
        }
        cx.notify();
    }

    /// Sorts What you can trim by `sort`, largest first.
    pub(super) fn sort_trim(&mut self, sort: TrimSort, cx: &mut Context<Self>) {
        self.trim_sort = Some(sort);
        cx.notify();
    }

    /// Show all, or Show fewer, in one group.
    pub(super) fn show_all_in(
        &mut self,
        kind: TrimGroupKind,
        show_all: bool,
        cx: &mut Context<Self>,
    ) {
        if show_all {
            self.trim_show_all.insert(kind);
        } else {
            self.trim_show_all.remove(&kind);
        }
        cx.notify();
    }

    /// Select all: every candidate, or none. Selecting them shows them all, so nothing is
    /// selected out of sight.
    pub(super) fn select_all(&mut self, selected: bool, cx: &mut Context<Self>) {
        if selected {
            self.trim_show_all.insert(TrimGroupKind::Suggested);
        }
        self.selected = if selected {
            self.candidates()
                .iter()
                .map(|row| row.resource_id.clone())
                .collect()
        } else {
            BTreeSet::new()
        };
        cx.notify();
    }

    /// Whether a selected row has a change in flight: the selection waits for it.
    pub(super) fn is_busy(&self, cx: &gpui::App) -> bool {
        let route = self.library.read(cx).library_route().read(cx);
        self.selected
            .iter()
            .any(|resource_id| route.resource_mutation_pending(resource_id))
    }

    /// Whether every shown candidate is selected.
    pub(super) fn all_selected(&self) -> bool {
        let candidates = self.candidates();
        !candidates.is_empty()
            && candidates
                .iter()
                .all(|row| self.selected.contains(&row.resource_id))
    }

    /// The selected rows' idle tokens: what deleting them frees every session.
    pub(super) fn selected_idle_tokens(&self) -> u64 {
        self.candidates()
            .iter()
            .filter(|row| self.selected.contains(&row.resource_id))
            .map(|row| row.idle_tokens)
            .sum()
    }

    /// Delete of `ids` (one row's menu, or the selection), handed to the Library's Delete.
    /// Any listed row can go, not only a suggested one.
    pub(super) fn delete(&self, ids: &BTreeSet<ResourceId>, cx: &mut Context<Self>) {
        let rows = self.listed_among(ids);
        if rows.is_empty() {
            return;
        }
        let mut unreported = rows
            .iter()
            .flat_map(|row| row.evidence.harnesses.iter())
            .filter(|report| report.report == HarnessReport::Unreported)
            .map(|report| report.harness)
            .collect::<Vec<_>>();
        unreported.sort();
        unreported.dedup();
        cx.emit(UsageViewEvent::DeleteResources {
            targets: rows.iter().map(DeletionTarget::from).collect(),
            unreported,
        });
    }

    /// Turn off (or Turn on, when `turn_on`) of one row, handed to the Library's Turn off. The
    /// row says "Off" once the overview is read again.
    pub(super) fn turn_off(&self, resource_id: &ResourceId, turn_on: bool, cx: &mut Context<Self>) {
        let rows = self.listed_among(&BTreeSet::from([resource_id.clone()]));
        let targets = rows
            .iter()
            .map(|row| TurnOffTarget {
                resource_id: row.resource_id.clone(),
                name: row.name.clone(),
                kind: row.kind,
            })
            .collect::<Vec<_>>();
        if !targets.is_empty() {
            cx.emit(UsageViewEvent::TurnOffResources { targets, turn_on });
        }
    }

    /// Keep: Usage stops suggesting `ids` for deletion until their content changes, all in one
    /// write. It applies at once; its notice offers Undo, and names any row that changed since
    /// it was shown and so stays.
    pub(super) fn keep(
        &mut self,
        ids: &BTreeSet<ResourceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.candidates_among(ids);
        let resources = rows
            .iter()
            .filter_map(|row| {
                Some(KeptResource {
                    resource_id: row.resource_id.clone(),
                    bundle_digest: row.precondition.bundle_digest()?.clone(),
                })
            })
            .collect::<Vec<_>>();
        if resources.len() != rows.len() || rows.is_empty() {
            window.push_notification(Notification::error(keep_failed(ids.len())), cx);
            return;
        }
        let names = rows
            .iter()
            .map(|row| (row.resource_id.clone(), row.name.clone()))
            .collect::<Vec<_>>();
        let count = names.len();
        let mutation = LibraryMutation::KeepResources { resources };
        self.submit_usage_mutation(mutation, window, cx, move |view, outcome, window, cx| {
            let Some(MutationOutcome::ResourcesKept { kept, refused }) = outcome else {
                window.push_notification(Notification::error(keep_failed(count)), cx);
                return;
            };
            for id in &kept {
                view.selected.remove(id);
            }
            let name_of = |id: &ResourceId| {
                names
                    .iter()
                    .find(|(named, _)| named == id)
                    .map_or("", |(_, name)| name.as_str())
            };
            let kept_names = kept.iter().map(name_of).collect::<Vec<_>>();
            let refused_names = refused
                .iter()
                .map(|refused| name_of(&refused.resource_id))
                .collect::<Vec<_>>();
            Self::notify_kept(kept, &kept_names, &refused_names, window, cx);
        });
    }

    /// "Kept review" with Undo, which takes the Keep back; `not_kept` rows are named under it.
    fn notify_kept(
        kept: Vec<ResourceId>,
        names: &[&str],
        not_kept: &[&str],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.weak_entity();
        let kept = std::rc::Rc::new(kept);
        let description = if not_kept.is_empty() {
            kept_description(names.len()).to_owned()
        } else {
            format!(
                "{} {}",
                kept_description(names.len()),
                not_kept_line(not_kept)
            )
        };
        let notification = Notification::success(description)
            .title(kept_notice(names))
            .action(move |_, _, _| {
                let view = view.clone();
                let kept = std::rc::Rc::clone(&kept);
                Button::new("usage-keep-undo")
                    .label(UNDO)
                    .on_click(move |_, window, cx| {
                        let _ = view.update(cx, |view, cx| {
                            view.unkeep(kept.as_ref().clone(), window, cx);
                        });
                    })
            });
        window.push_notification(notification, cx);
    }

    /// Undo of Keep: Usage judges `ids` again, in one write.
    pub(crate) fn unkeep(
        &mut self,
        ids: Vec<ResourceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mutation = LibraryMutation::UnkeepResources { resource_ids: ids };
        self.submit_usage_mutation(mutation, window, cx, |_, outcome, window, cx| {
            if outcome.is_none() {
                window.push_notification(Notification::error(UNDO_FAILED), cx);
            }
        });
    }

    /// Submits `mutation`, whose rows show its expected result from the next frame, then reads
    /// the overview again and hands `then` what it committed, or `None` when it changed nothing.
    fn submit_usage_mutation(
        &mut self,
        mutation: LibraryMutation,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Option<MutationOutcome>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (admission, receiver) = match submit_resource_mutation(&self.library, mutation, cx) {
            Ok(submitted) => submitted,
            Err(error) => {
                tracing::warn!(?error, "a Usage change could not be submitted");
                then(self, None, window, cx);
                return;
            }
        };
        cx.spawn_in(window, async move |view, cx| {
            let outcome = match receiver.recv().await {
                Ok(LibraryMutationUpdate::Completed { outcome, .. }) => Some(outcome),
                Ok(LibraryMutationUpdate::Error(error)) => {
                    tracing::warn!(%error, "a Usage change changed nothing");
                    None
                }
                Err(_) => None,
            };
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.library.read(cx).session().same_library(admission) {
                    return;
                }
                then(view, outcome, window, cx);
                view.refresh(cx);
            });
        })
        .detach();
    }

    /// Test hook: shows `overview` as if the current read had answered it.
    #[cfg(test)]
    pub(crate) fn show_overview_for_test(
        &mut self,
        overview: UsageOverview,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) {
        self.has_library = true;
        // A shown overview is one whose history was read; tests of the reading state undo this.
        self.library
            .update(cx, |library, cx| library.set_usage_history_read(true, cx));
        let ticket = self.read.begin(overview.window);
        self.period = overview.window;
        self.receive(ticket, now_ms, Ok(overview), cx);
    }

    #[cfg(test)]
    pub(crate) const fn read_state(&self) -> &UsageRead {
        &self.read
    }

    #[cfg(test)]
    pub(crate) fn begin_read_for_test(&mut self) -> UsageReadTicket {
        self.read.begin(self.period)
    }

    #[cfg(test)]
    pub(crate) fn receive_for_test(
        &mut self,
        ticket: UsageReadTicket,
        result: Result<UsageOverview, CommandFailure>,
        cx: &mut Context<Self>,
    ) {
        self.receive(ticket, 0, result, cx);
    }
}

#[cfg(test)]
#[path = "usage_view_tests.rs"]
mod tests;
