//! The Usage page's entity: the period, the overview read, and the page's own choices.
//!
//! The overview is an interactive read beside the query store, so the view asks again on every
//! visit, on a new period, and whenever the Library's status changes while it shows.

use crate::busy_backoff::BusyRetry;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::library::pending_projection::project_usage;
use crate::routes::resource_editor::controller::submit_resource_mutation;
use crate::routes::resources::resource_route::delete::DeletionTarget;
use crate::routes::resources::resource_route::turn_off::TurnOffTarget;
use crate::routes::usage::usage_presenters::{
    DEFAULT_PERIOD, GroupKind, UsageHistory, UsagePage, read_failure, usage_page,
};
use crate::routes::usage::usage_presenters::{
    UNDO, UNDO_FAILED, automatic_invocation_failed, automatic_invocation_off_description,
    automatic_invocation_off_notice, keep_failed, kept_description, kept_notice, not_kept_line,
};
use crate::routes::usage::usage_summary::{Review, UsedSort};
use crate::shell::shell_state::ShellState;
use desktop_app::navigation::Route;
use desktop_app::pending_changes::Commits;
use desktop_app::pending_changes::PendingResources;
use desktop_app::supervisor::LibraryRequestHandle;
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use domain::inputs::UpdateResourceInput;
use domain::lineage::Precondition;
use domain::resource::{InvocationPolicy, ResourceKind};
use engine::errors::FailureClass;
use engine::insights::activity::ActivityWindow;
use engine::insights::usage_overview::{HarnessReport, UsageRow, not_picked_up};
use engine::insights::usage_overview::{UsageOverview, UsageOverviewRequest};
use engine::mutations::{KeptResource, LibraryMutation, MutationOutcome};
use gpui::{
    App, Context, Entity, EventEmitter, ScrollHandle, SharedString, Subscription, Task, Window,
};
use gpui_component::{WindowExt as _, button::Button, notification::Notification};
use runtime::errors::CommandFailure;
use runtime::outcomes::LibraryMutationUpdate;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UsageViewEvent {
    OpenResource(ResourceId),
    EditResource(ResourceId),
    /// Delete these Resources everywhere, as the Library's Delete does; `unreported` names the
    /// harnesses that can't say whether they use them.
    DeleteResources {
        targets: Vec<DeletionTarget>,
        unreported: Vec<HarnessId>,
    },
    TurnOffResources {
        targets: Vec<TurnOffTarget>,
        turn_on: bool,
    },
    PeriodChanged(ActivityWindow),
    /// Open Settings' Harnesses page, where another harness that reports usage is turned on.
    ManageHarnesses,
}

/// A part of the page the person can fold or open: a group of the list.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Fold {
    Group(GroupKind),
}

/// How wide the window was at the last frame: a narrow one leaves secondary columns out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WindowWidth {
    Narrow,
    Regular,
}

/// One overview read, matched against the latest so a slow older answer never replaces a newer
/// one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct UsageReadTicket {
    generation: u64,
    period: ActivityWindow,
    commits_seen: Option<Commits>,
}

impl UsageReadTicket {
    const fn at(self, commits_seen: Commits) -> Self {
        Self {
            commits_seen: Some(commits_seen),
            ..self
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum ReadStatus {
    #[default]
    Idle,
    Loading,
    Failed(SharedString),
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[must_use]
pub(crate) enum ReadOutcome {
    Stale,
    Applied,
    Busy { failed: SharedString },
}

#[derive(Debug, Default)]
pub(crate) struct UsageRead {
    generation: u64,
    shown: Option<(Box<UsageOverview>, i64)>,
    shown_at: Option<Commits>,
    status: ReadStatus,
}

impl UsageRead {
    pub(crate) fn begin(&mut self, period: ActivityWindow) -> UsageReadTicket {
        self.generation = self.generation.wrapping_add(1);
        self.status = ReadStatus::Loading;
        UsageReadTicket {
            generation: self.generation,
            period,
            commits_seen: None,
        }
    }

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

    pub(crate) fn fail(&mut self, failed: SharedString) {
        self.status = ReadStatus::Failed(failed);
    }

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

    pub(crate) fn shown_for(&self, period: ActivityWindow) -> Option<(&UsageOverview, i64)> {
        self.shown()
            .filter(|(overview, _)| overview.window == period || self.error().is_none())
    }

    pub(crate) const fn error(&self) -> Option<&SharedString> {
        match &self.status {
            ReadStatus::Failed(message) => Some(message),
            ReadStatus::Idle | ReadStatus::Loading => None,
        }
    }

    const fn is_loading(&self) -> bool {
        matches!(self.status, ReadStatus::Loading)
    }

    pub(crate) fn is_loading_another_period(&self, period: ActivityWindow) -> bool {
        self.is_loading()
            && self
                .shown
                .as_ref()
                .is_some_and(|(overview, _)| overview.window != period)
    }
}

/// How Only when I ask, or its undo, ended for each Resource.
#[derive(Default)]
struct InvocationChange {
    changed: Vec<(ResourceId, String)>,
    /// Already as asked.
    unchanged: Vec<(ResourceId, String)>,
    failed: Vec<String>,
}

/// What the selected rows add up to, and which of the selection's actions suit all of them.
pub(super) struct SelectionFacts {
    pub(super) idle_tokens: u64,
    /// Keep applies only to what wasn't picked up: a selection holding anything else doesn't
    /// offer it.
    pub(super) can_keep: bool,
    /// Only when I ask applies to Skills and Commands a harness they reach leaves out of the
    /// startup list.
    pub(super) can_turn_off_automatic_invocation: bool,
}

const OVERVIEW_FRESH_MS: i64 = 60_000;

pub(crate) struct UsageView {
    pub(super) library: Entity<LibrarySessionController>,
    request_handle: Option<LibraryRequestHandle>,
    has_library: bool,
    shell_state: Entity<ShellState>,
    pub(super) period: ActivityWindow,
    pub(super) read: UsageRead,
    read_task: Option<Task<()>>,
    stale: bool,
    busy: BusyRetry,
    pub(super) scroll: ScrollHandle,
    pub(super) selected: BTreeSet<ResourceId>,
    /// The row whose question (Decide) or actions are open on a line under it.
    pub(super) row_actions: Option<ResourceId>,
    /// The list the summary opened in its place, if any.
    pub(super) review: Option<Review>,
    pub(super) review_kind: Option<ResourceKind>,
    pub(super) used_sort: UsedSort,
    pub(super) used_kind: Option<ResourceKind>,
    /// The groups shown whole rather than their first rows.
    pub(super) show_all: BTreeSet<GroupKind>,
    /// The parts of the page folded or opened against how they first show.
    pub(super) toggled: BTreeSet<Fold>,
    /// Whether every row shows its checkbox: while some are selected, or while the keyboard is
    /// in use, which has no hover to show the focused one.
    pub(super) show_checks: bool,
    pub(super) window_drag: desktop_ui::primitives::window_drag::WindowDrag,
    /// A narrow window leaves out the rows' bars and Instructions' harnesses.
    pub(super) width: WindowWidth,
    page: Option<(UsageHistory, Arc<PendingResources>, Rc<UsagePage>)>,
    pub(super) setup_stage: Entity<desktop_app::setup_stage::SetupStageModel>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<UsageViewEvent> for UsageView {}

/// The name of `id` among the rows a change was sent for.
fn named<'a>(names: &'a [(ResourceId, String)], id: &ResourceId) -> &'a str {
    names
        .iter()
        .find(|(named, _)| named == id)
        .map_or("", |(_, name)| name.as_str())
}

impl UsageView {
    pub(crate) fn new(
        library: &Entity<LibrarySessionController>,
        shell_state: Entity<ShellState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (request_handle, has_library) = {
            let library = library.read(cx);
            (library.request_handle(cx), library.data_root().is_some())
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
        let pending_state = library
            .read(cx)
            .library_route()
            .read(cx)
            .pending_state()
            .clone();
        let pending = cx.observe(&pending_state, |view, state, cx| {
            let pending = state.read(cx).pending();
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
        let setup_stage = desktop_app::setup_stage::SetupStageModel::get(cx);
        let stage_changed = cx.observe(&setup_stage, |_, _, cx| cx.notify());
        // Whether the Library has anything at all decides the empty Library's state.
        let library_status = library.read(cx).library_route().read(cx).status().clone();
        let status_changed = cx.observe(&library_status, |_, _, cx| cx.notify());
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
            show_checks: false,
            review: None,
            review_kind: None,
            used_sort: UsedSort::default(),
            used_kind: None,
            show_all: BTreeSet::new(),
            toggled: BTreeSet::new(),
            window_drag: desktop_ui::primitives::window_drag::WindowDrag::default(),
            width: WindowWidth::Regular,
            page: None,
            setup_stage,
            _subscriptions: vec![subscription, pending, stage_changed, status_changed],
        }
    }

    pub(crate) const fn period(&self) -> ActivityWindow {
        self.period
    }

    pub(super) const fn has_library(&self) -> bool {
        self.has_library || self.request_handle.is_some()
    }

    /// The empty state in place of the page's body: until Setup delivers to a harness, or
    /// while the Library has nothing at all (once it is known; a window without a Library has
    /// nothing).
    pub(super) fn empty_state(
        &self,
        cx: &gpui::App,
    ) -> Option<crate::presenters::HarnessPageEmpty> {
        let library_empty = self
            .library
            .read(cx)
            .library_route()
            .read(cx)
            .model()
            .library_status_read_model
            .as_deref()
            .map_or_else(|| !self.has_library(), |status| status.resource_count == 0);
        crate::presenters::harness_page_empty(
            crate::presenters::HarnessPage::Usage,
            self.setup_stage.read(cx).stage(),
            library_empty,
        )
    }

    pub(crate) const fn restore_period(&mut self, period: ActivityWindow) {
        self.period = period;
    }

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

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.stale = false;
        if self.request_handle.is_some() {
            self.busy.reset();
            let ticket = self.read.begin(self.period);
            self.read(ticket, cx);
        }
        cx.notify();
    }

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
        self.deselect_unlisted(&page);
        Some(page)
    }

    /// A row the new page doesn't list with a checkbox leaves the selection, so the selection's
    /// actions never reach a row out of sight.
    fn deselect_unlisted(&mut self, page: &UsagePage) {
        if self.selected.is_empty() {
            return;
        }
        let groups = match (&page.summary, self.review) {
            (Some(summary), Some(review)) => summary.group(review).map(std::slice::from_ref),
            (Some(_), None) => None,
            (None, _) => page.loads.as_ref().map(|loads| loads.groups.as_slice()),
        };
        let listed = groups
            .unwrap_or_default()
            .iter()
            .flat_map(|group| &group.rows)
            .map(|row| &row.resource_id)
            .collect::<BTreeSet<_>>();
        self.selected.retain(|id| listed.contains(id));
    }

    /// The shown overview's rows among `ids`; a Resource it lists twice comes twice.
    fn listed_rows<'a>(
        &'a self,
        ids: &'a BTreeSet<ResourceId>,
    ) -> impl Iterator<Item = &'a UsageRow> {
        self.read
            .shown()
            .into_iter()
            .flat_map(|(overview, _)| overview.candidates.iter().chain(&overview.listed))
            .filter(|row| ids.contains(&row.resource_id))
    }

    fn listed_among(&self, ids: &BTreeSet<ResourceId>) -> Vec<UsageRow> {
        let mut seen = BTreeSet::new();
        self.listed_rows(ids)
            .filter(|row| seen.insert(&row.resource_id))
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

    pub(super) fn select_rows(
        &mut self,
        ids: Vec<ResourceId>,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        if selected {
            self.selected.extend(ids);
        } else {
            for id in &ids {
                self.selected.remove(id);
            }
        }
        cx.notify();
    }

    pub(super) fn show_all_in(&mut self, kind: GroupKind, show_all: bool, cx: &mut Context<Self>) {
        if show_all {
            self.show_all.insert(kind);
        } else {
            self.show_all.remove(&kind);
        }
        cx.notify();
    }

    pub(super) fn is_open(&self, fold: Fold, open_at_first: bool) -> bool {
        open_at_first != self.toggled.contains(&fold)
    }

    pub(super) fn open_row(&mut self, resource_id: &ResourceId, cx: &mut Context<Self>) {
        self.row_actions = if self.row_actions.as_ref() == Some(resource_id) {
            None
        } else {
            Some(resource_id.clone())
        };
        cx.notify();
    }

    /// The selection and an open row belong to the list they were made in, so they end with it.
    pub(super) fn open_review(&mut self, review: Option<Review>, cx: &mut Context<Self>) {
        self.review = review;
        self.review_kind = None;
        self.selected.clear();
        self.row_actions = None;
        self.scroll.set_offset(gpui::Point::default());
        cx.notify();
    }

    /// What was selected is let go, so the selection's actions never reach a row out of sight.
    pub(super) fn filter_review(&mut self, kind: Option<ResourceKind>, cx: &mut Context<Self>) {
        self.review_kind = kind;
        self.selected.clear();
        self.row_actions = None;
        cx.notify();
    }

    pub(super) fn sort_used(&mut self, sort: UsedSort, cx: &mut Context<Self>) {
        self.used_sort = sort;
        cx.notify();
    }

    pub(super) fn filter_used(&mut self, kind: Option<ResourceKind>, cx: &mut Context<Self>) {
        self.used_kind = kind;
        self.row_actions = None;
        cx.notify();
    }

    pub(super) fn toggle(&mut self, fold: Fold, cx: &mut Context<Self>) {
        if !self.toggled.remove(&fold) {
            self.toggled.insert(fold);
        }
        cx.notify();
    }

    pub(super) fn is_busy(&self, cx: &gpui::App) -> bool {
        let route = self.library.read(cx).library_route().read(cx);
        self.selected
            .iter()
            .any(|resource_id| route.resource_mutation_pending(resource_id))
    }

    /// Read on every frame the selection bar shows, so each row is looked at once.
    pub(super) fn selection_facts(&self, page: Option<&UsagePage>) -> SelectionFacts {
        let mut found = BTreeSet::new();
        let mut idle_tokens = 0;
        let mut all_not_picked_up = true;
        for row in self.listed_rows(&self.selected) {
            if found.insert(&row.resource_id) {
                idle_tokens += row.idle_tokens;
                all_not_picked_up &= not_picked_up(row);
            }
        }
        let saving = page
            .and_then(|page| page.loads.as_ref())
            .into_iter()
            .flat_map(|loads| &loads.groups)
            .flat_map(|group| &group.rows)
            .filter(|row| {
                row.saves_without_automatic_invocation && self.selected.contains(&row.resource_id)
            })
            .map(|row| &row.resource_id)
            .collect::<BTreeSet<_>>();
        SelectionFacts {
            idle_tokens,
            can_keep: found.len() == self.selected.len() && all_not_picked_up,
            can_turn_off_automatic_invocation: saving.len() == self.selected.len(),
        }
    }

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

    pub(super) fn turn_off(
        &self,
        ids: &BTreeSet<ResourceId>,
        turn_on: bool,
        cx: &mut Context<Self>,
    ) {
        let rows = self.listed_among(ids);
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

    pub(super) fn reveal_in_finder(path: &str, cx: &Context<Self>) {
        desktop_app::host::Host::get(cx)
            .help
            .show_in_finder(std::path::Path::new(path));
    }

    pub(super) fn trash_off_copies(
        &mut self,
        ids: &BTreeSet<ResourceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.listed_among(ids);
        let resource_ids = rows
            .iter()
            .map(|row| row.resource_id.clone())
            .collect::<Vec<_>>();
        if resource_ids.is_empty() {
            return;
        }
        let names = rows
            .iter()
            .map(|row| (row.resource_id.clone(), row.name.clone()))
            .collect::<Vec<_>>();
        let count = names.len();
        let mutation = LibraryMutation::TrashOffCopies { resource_ids };
        self.submit_usage_mutation(mutation, window, cx, move |view, outcome, window, cx| {
            let Some(MutationOutcome::OffCopiesTrashed { trashed, refused }) = outcome else {
                window.push_notification(
                    Notification::error(super::usage_presenters::trash_off_copies_failed(count)),
                    cx,
                );
                return;
            };
            for id in &trashed {
                view.selected.remove(id);
            }
            let trashed_names = trashed
                .iter()
                .map(|id| named(&names, id))
                .collect::<Vec<_>>();
            let refused_names = refused
                .iter()
                .map(|refused| named(&names, &refused.resource_id))
                .collect::<Vec<_>>();
            let message =
                super::usage_presenters::trash_off_copies_notice(&trashed_names, &refused_names);
            let notification = if trashed.is_empty() {
                Notification::error(message)
            } else if refused.is_empty() {
                Notification::success(message)
            } else {
                Notification::warning(message)
            };
            window.push_notification(notification, cx);
        });
    }

    pub(super) fn keep(
        &mut self,
        ids: &BTreeSet<ResourceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.listed_among(ids);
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
            let kept_names = kept.iter().map(|id| named(&names, id)).collect::<Vec<_>>();
            let refused_names = refused
                .iter()
                .map(|refused| named(&names, &refused.resource_id))
                .collect::<Vec<_>>();
            Self::notify_kept(kept, &kept_names, &refused_names, window, cx);
        });
    }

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

    /// Only when I ask (`allow` false), or its undo (`allow` true): each Resource's model
    /// invocation, changed as its editor would, from its current details. Each stands on its
    /// own; the notice says what changed, and offers Undo.
    pub(super) fn set_automatic_invocation(
        &self,
        ids: &BTreeSet<ResourceId>,
        allow: bool,
        window: &Window,
        cx: &Context<Self>,
    ) {
        let rows = self.listed_among(ids);
        let Some(handle) = self.request_handle.clone().filter(|_| !rows.is_empty()) else {
            return;
        };
        let reads = rows
            .iter()
            .map(|row| {
                (
                    row.name.clone(),
                    handle.read_resource_detail(row.resource_id.clone(), cx),
                )
            })
            .collect::<Vec<_>>();
        let started = self.library.read(cx).session().read(cx).begin_operation();
        cx.spawn_in(window, async move |view, cx| {
            let mut ended = InvocationChange::default();
            for (name, read) in reads {
                let Ok(detail) = read.await else {
                    ended.failed.push(name);
                    continue;
                };
                let resource = &detail.resource;
                if resource.invocation_policy.allow_model_invocation == allow {
                    ended.unchanged.push((resource.id.clone(), name));
                    continue;
                }
                let mutation = LibraryMutation::UpdateResource {
                    input: UpdateResourceInput {
                        id: resource.id.clone(),
                        name: resource.name.clone(),
                        description: resource.description.clone(),
                        content: resource.entrypoint_content.clone(),
                        tags: resource.tags.clone(),
                        invocation_policy: InvocationPolicy {
                            allow_model_invocation: allow,
                            ..resource.invocation_policy
                        },
                    },
                    precondition: Precondition::Head(detail.head_revision_id.clone()),
                };
                let submitted = view.update(cx, |view, cx| {
                    view.shows(started, cx)
                        .then(|| submit_resource_mutation(&view.library, mutation, cx))
                });
                let operation = match submitted {
                    Ok(Some(Ok(operation))) => operation,
                    Ok(Some(Err(_))) => {
                        ended.failed.push(name);
                        continue;
                    }
                    // The rest are Resources of a Library this window no longer shows.
                    Ok(None) | Err(_) => return,
                };
                let answer = operation.answer().await;
                let accepted = view.update(cx, |view, cx| {
                    view.library.read(cx).session().read(cx).accept(answer)
                });
                match accepted {
                    Ok(Some(Ok(LibraryMutationUpdate::Completed { .. }))) => {
                        ended.changed.push((resource.id.clone(), name));
                    }
                    Ok(Some(_)) => ended.failed.push(name),
                    Ok(None) | Err(_) => return,
                }
            }
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.shows(started, cx) {
                    return;
                }
                for (id, _) in ended.changed.iter().chain(&ended.unchanged) {
                    view.selected.remove(id);
                }
                if !allow {
                    Self::notify_automatic_invocation_off(ended, window, cx);
                } else if !ended.failed.is_empty() {
                    window.push_notification(Notification::error(UNDO_FAILED), cx);
                }
                view.refresh(cx);
            });
        })
        .detach();
    }

    /// Whether this window still shows the Library `operation` began in.
    fn shows(
        &self,
        operation: desktop_app::library_session::LibraryOperationAdmission,
        cx: &App,
    ) -> bool {
        let session = self.library.read(cx).session().read(cx);
        session.same_library(operation)
    }

    /// Undo takes back only what this changed.
    fn notify_automatic_invocation_off(
        ended: InvocationChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let InvocationChange {
            changed,
            unchanged,
            failed,
        } = ended;
        let failed = (!failed.is_empty()).then(|| {
            automatic_invocation_failed(&failed.iter().map(String::as_str).collect::<Vec<_>>())
        });
        let off = changed
            .iter()
            .chain(&unchanged)
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>();
        let description = automatic_invocation_off_description(off.len());
        let notification = match failed {
            Some(failed) if off.is_empty() => Notification::error(failed),
            Some(failed) => Notification::warning(format!("{description} {failed}"))
                .title(automatic_invocation_off_notice(&off)),
            None => Notification::success(description).title(automatic_invocation_off_notice(&off)),
        };
        let view = cx.weak_entity();
        let ids = changed
            .into_iter()
            .map(|(id, _)| id)
            .collect::<BTreeSet<_>>();
        let notification = if ids.is_empty() {
            notification
        } else {
            let ids = Rc::new(ids);
            notification.action(move |_, _, _| {
                let view = view.clone();
                let ids = Rc::clone(&ids);
                Button::new("usage-automatic-invocation-undo")
                    .label(UNDO)
                    .on_click(move |_, window, cx| {
                        let _ = view.update(cx, |view, cx| {
                            view.set_automatic_invocation(&ids, true, window, cx);
                        });
                    })
            })
        };
        window.push_notification(notification, cx);
    }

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

    fn submit_usage_mutation(
        &mut self,
        mutation: LibraryMutation,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Option<MutationOutcome>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let operation = match submit_resource_mutation(&self.library, mutation, cx) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::warn!(?error, "a Usage change could not be submitted");
                then(self, None, window, cx);
                return;
            }
        };
        cx.spawn_in(window, async move |view, cx| {
            let answer = operation.answer().await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(answer) = view.library.read(cx).session().read(cx).accept(answer) else {
                    return;
                };
                let outcome = match answer {
                    Ok(LibraryMutationUpdate::Completed { outcome, .. }) => Some(outcome),
                    Ok(LibraryMutationUpdate::Error(error)) | Err(error) => {
                        tracing::warn!(%error, "a Usage change changed nothing");
                        None
                    }
                };
                then(view, outcome, window, cx);
                view.refresh(cx);
            });
        })
        .detach();
    }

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
