//! The Evals page's entity: the overview read and the selection.
//!
//! The overview is an interactive read beside the query store, read again on every visit and
//! whenever the Library's status changes while it shows. Runs and checks belong to the app
//! (`desktop_app::eval_runs::EvalRuns`): the page starts and stops runs there, follows their
//! progress, and reads the overview again when one ends. A run updates the row and the inspector
//! in place and never blocks the window.

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use crate::busy_backoff::BusyRetry;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::resource_editor::controller::{
    confirm_discard_changes, submit_resource_mutation,
};
use crate::routes::resources::version_history::{HistoryScope, VersionHistory};
use crate::shell::desktop_shell::MutationState;
use crate::shell::shell_state::ShellState;
use desktop_app::eval_harnesses::EvalHarnesses;
use desktop_app::eval_runs::{EvalRun, EvalRuns, EvalRunsEvent};
use desktop_app::navigation::Route;
use desktop_app::supervisor::LibraryRequestHandle;
use desktop_app::supervisor::SupervisorRequestError;
use domain::eval_run::EvalTrigger;
use domain::eval_suite::CaseId;
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use engine::errors::FailureClass;
use engine::eval_checks::before_update_follows;
use engine::eval_overview::{EvalOverview, EvalSkillCard};
use engine::eval_records::CheckSwitch;
use engine::eval_records::EvalChecks;
use engine::eval_run::ModelRefusal;
use engine::mutations::LibraryMutation;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    ScrollHandle, SharedString, Subscription, Task, Window, px,
};
use gpui_component::input::{InputEvent, InputState};
use runtime::evals::environment::EvalHarness;
use runtime::evals::run::{EvalRunFailure, EvalRunFailureKind, EvalRunFinished};
use runtime::outcomes::LibraryMutationUpdate;

use super::eval_setup_view::{EvalSetupEvent, EvalSetupView};
use super::eval_sheet::{DISCARD_DETAIL, title as sheet_title};
use super::eval_sheet_view::{EVAL_SHEET_WIDTH, EvalSheet, EvalSheetEvent, SheetTarget};
use super::evals_presenters::{
    AutomaticRunAsk, CheckKind, EvalsPage, OverviewFilter, PageRuns, automatic_run_ask, evals_page,
};
use super::model_picker::ModelValue;
use super::run_notices::{
    RunNotice, change_failed, check_failed, finish_notice, finish_notification, follow_up_failed,
};
use super::run_popover::{
    PopoverAction, QueueAhead, RunChoices, RunPopover, RunSetup, run_popover,
};
use desktop_app::preference_writer;
use gpui_component::command::CommandState;

pub(crate) const TRY_VIEWER_CONTEXT: &str = "EvalsTryViewer";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TryViewer {
    pub(super) comparison: usize,
    pub(super) index: usize,
}

pub(crate) const EVAL_NOTIFICATION_PREFIX: &str = "kitling-eval-";

pub(crate) const EVALS_CONTEXT: &str = "Evals";

pub(crate) const RUN_POPOVER_CONTEXT: &str = "EvalsRunPopover";

pub(super) struct OpenRunPopover {
    pub(super) resource_id: ResourceId,
    pub(super) choices: RunChoices,
    pub(super) model: Rc<RunPopover>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EvalsViewEvent {
    OpenResource(ResourceId),
    ReturnToLibrary,
    /// Choose harnesses: Settings › Harnesses.
    ManageHarnesses,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each disclosure opens and closes on its own; no state combines them"
)]
pub(super) struct Disclosures {
    /// User override for All vs Failed tab (`None` = All when 0 failed, Failed otherwise).
    pub(super) tests: Option<bool>,
    pub(super) details: bool,
    pub(super) checks: bool,
    pub(super) security: bool,
    pub(super) notice: bool,
    pub(super) attempts: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag tracks its own page fact; no state combines them"
)]
pub(crate) struct EvalsView {
    library: Entity<LibrarySessionController>,
    request_handle: Option<LibraryRequestHandle>,
    runs: Option<(Entity<EvalRuns>, Subscription)>,
    has_library: bool,
    shell_state: Entity<ShellState>,
    generation: u64,
    overview: Option<Rc<EvalOverview>>,
    setup_models: RunSetup,
    now_ms: i64,
    /// The shown overview as words. Deriving sorts and formats every row and the inspector, so
    /// it happens when the overview or the selection changes, never on a frame.
    pub(super) page: Option<Rc<EvalsPage>>,
    /// A run moved on (or time passed while one goes) since the page was derived: the next
    /// frame derives it once, however many trial events landed meanwhile, and never while
    /// the page doesn't show.
    runs_moved: bool,
    pub(super) read_failed: bool,
    read_task: Option<Task<()>>,
    busy: BusyRetry,
    checks_writing: usize,
    selected: Option<ResourceId>,
    pub(super) setup_error: Option<SharedString>,
    /// What the last run or change said, and the skill it is about.
    pub(super) notice: Option<(ResourceId, RunNotice)>,
    pub(super) focus: FocusHandle,
    /// Each skill the page lists, so Tab reaches its row or card.
    pub(super) row_focus: HashMap<ResourceId, FocusHandle>,
    pub(super) window_drag: desktop_ui::primitives::window_drag::WindowDrag,
    pub(super) overview_scroll: ScrollHandle,
    pub(super) overview_filter: OverviewFilter,
    pub(super) columns: Cell<u16>,
    pub(super) inspector_scroll: ScrollHandle,
    notify_finished: Option<ResourceId>,
    pub(super) viewer: Option<TryViewer>,
    pub(super) viewer_focus: FocusHandle,
    pub(super) open: Disclosures,
    pub(super) more: BTreeSet<CaseId>,
    sheet: Option<(Entity<EvalSheet>, Subscription)>,
    sheet_dialog: Option<crate::shell::native_sheet::NativeSheetHandle>,
    sheet_when_read: Option<(ResourceId, AnyWindowHandle)>,
    pub(super) setup: Option<(Entity<EvalSetupView>, Subscription)>,
    check_after_setup: Option<(ResourceId, CheckKind, CheckSwitch)>,
    sheet_from_library: bool,
    pub(super) picker: Option<Entity<CommandState>>,
    pub(super) picker_open: bool,
    pub(super) picker_scroll: ScrollHandle,
    pub(super) picker_search: Option<Entity<InputState>>,
    picker_search_subscription: Vec<Subscription>,
    /// The harnesses evals run in as last probed (installed versions, their own models): what the
    /// page decides reuse and staleness against. Probed when the page is made and after each
    /// run, never on a frame.
    probed: Rc<[EvalHarness]>,
    probe_task: Option<Task<()>>,
    pub(super) run_popover: Option<OpenRunPopover>,
    pub(super) run_popover_focus: FocusHandle,
    pub(super) run_picker_open: bool,
    pub(super) asking: Option<AutomaticRunAsk>,
    pub(super) ask_focus: FocusHandle,
    pub(super) refused: Option<(ResourceId, ModelRefusal)>,
    /// The Library's version history, shared: while this page shows, it lists the selected
    /// skill's unpublished attempts, and Use this version publishes one through the Library.
    pub(super) attempts: Entity<VersionHistory>,
    /// Where Setup is: before it is confirmed no skill came in from the harnesses.
    pub(super) setup_stage: Entity<desktop_app::setup_stage::SetupStageModel>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EvalsViewEvent> for EvalsView {}

impl EvalsView {
    pub(crate) fn new(
        library: &Entity<LibrarySessionController>,
        shell_state: Entity<ShellState>,
        attempts: Entity<VersionHistory>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (request_handle, has_library) = {
            let library = library.read(cx);
            (library.request_handle(cx), library.data_root().is_some())
        };
        let session = cx.subscribe(library, |view, _, event, cx| match event {
            LibrarySessionEvent::Detached => {
                // The run goes on: it is the Library's, not this window's.
                view.runs = None;
                view.request_handle = None;
                view.overview = None;
                view.page = None;
                view.read_failed = false;
                view.move_selection(None);
                view.notice = None;
                view.refused = None;
                cx.notify();
            }
            LibrarySessionEvent::Attached(handle) => {
                view.attach_runs(handle, cx);
                view.request_handle = Some(handle.clone());
                view.has_library = true;
                view.refresh_if_shown(cx);
            }
            LibrarySessionEvent::StatusUpdated => {
                // A run's own write updates the status; the page reads again when it ends.
                if view.current_run(cx).is_none() {
                    view.refresh_if_shown(cx);
                }
            }
            LibrarySessionEvent::Query(_)
            | LibrarySessionEvent::ResourcePageAccepted
            | LibrarySessionEvent::ProjectAdded(_) => {}
        });
        let setup_stage = desktop_app::setup_stage::SetupStageModel::get(cx);
        let stage_changed = cx.observe(&setup_stage, |_, _, cx| cx.notify());
        let mut view = Self {
            library: library.clone(),
            request_handle: None,
            runs: None,
            has_library,
            shell_state,
            generation: 0,
            overview: None,
            setup_models: RunSetup::default(),
            now_ms: 0,
            page: None,
            runs_moved: false,
            read_failed: false,
            read_task: None,
            busy: BusyRetry::default(),
            checks_writing: 0,
            selected: None,
            setup_error: crate::presenters::eval_setup_error(cx),
            notice: None,
            focus: cx.focus_handle(),
            row_focus: HashMap::new(),
            window_drag: desktop_ui::primitives::window_drag::WindowDrag::default(),
            overview_scroll: ScrollHandle::new(),
            overview_filter: OverviewFilter::All,
            columns: Cell::new(desktop_ui::tokens::RESOURCE_GRID_COLUMNS_U16),
            inspector_scroll: ScrollHandle::new(),

            open: Disclosures::default(),
            more: BTreeSet::new(),
            viewer: None,
            viewer_focus: cx.focus_handle(),
            notify_finished: None,
            sheet: None,
            sheet_dialog: None,
            sheet_when_read: None,
            sheet_from_library: false,
            picker: None,
            picker_open: false,
            picker_scroll: ScrollHandle::new(),
            picker_search: None,
            picker_search_subscription: Vec::new(),
            setup: None,
            check_after_setup: None,
            // The harnesses last probed, so the first read already knows their versions.
            probed: Rc::from(EvalHarnesses::cached(cx).unwrap_or_default()),
            probe_task: None,
            run_popover: None,
            run_popover_focus: cx.focus_handle(),
            run_picker_open: false,
            asking: None,
            ask_focus: cx.focus_handle(),
            refused: None,
            _subscriptions: vec![
                cx.observe_global::<preference_writer::PreferenceWriter>(Self::setup_stored),
                session,
                cx.observe(&attempts, |_, _, cx| cx.notify()),
                stage_changed,
            ],
            attempts,
            setup_stage,
        };
        if let Some(handle) = request_handle {
            view.attach_runs(&handle, cx);
            view.request_handle = Some(handle);
        }
        view.probe_harnesses(cx);
        view
    }

    /// Probes the harnesses evals run in (the kept answer while it is fresh), then reads the
    /// overview again against their versions, only when they changed: a run's end reads it
    /// once. A probe starts each harness's version command, off the foreground.
    fn probe_harnesses(&mut self, cx: &Context<Self>) {
        let probe = EvalHarnesses::probe(cx);
        self.probe_task = Some(cx.spawn(async move |this, cx| {
            let probed = probe.await;
            let _ = this.update(cx, |view, cx| {
                if same_probe(&view.probed, &probed) {
                    return;
                }
                view.probed = Rc::from(probed);
                if view.overview.is_some() {
                    view.refresh(cx);
                }
            });
        }));
    }

    fn attach_runs(&mut self, handle: &LibraryRequestHandle, cx: &mut Context<Self>) {
        let runs = EvalRuns::for_library(handle, cx);
        self.follow_runs(runs, cx);
    }

    pub(super) fn follow_runs(&mut self, runs: Entity<EvalRuns>, cx: &mut Context<Self>) {
        let subscription = cx.subscribe(&runs, |view, _, event, cx| match event {
            // A trial started or ended, or time passed while a run goes: the row, the strip and
            // its time left follow it on the next frame ([`Self::derive_if_runs_moved`]).
            EvalRunsEvent::Changed | EvalRunsEvent::Tick => {
                view.runs_moved = true;
                cx.notify();
            }
            EvalRunsEvent::Finished {
                resource_id,
                trigger,
                result,
            } => view.finished(resource_id.clone(), *trigger, result, cx),
            // A check's follow-up landed, or an agent's run ended: read the overview again.
            EvalRunsEvent::FollowUpApplied | EvalRunsEvent::AgentRunEnded { .. } => {
                view.refresh(cx);
            }
            // The Library refused the check's follow-up: say so, and show what it holds now.
            EvalRunsEvent::FollowUpFailed { resource_id, error } => {
                view.notice = Some((resource_id.clone(), follow_up_failed(error).into()));
                view.refresh(cx);
            }
        });
        self.runs = Some((runs, subscription));
    }

    pub(super) fn current_run<'a>(&self, cx: &'a App) -> Option<&'a EvalRun> {
        self.runs.as_ref()?.0.read(cx).current()
    }

    fn queued_runs(&self, cx: &App) -> Vec<(ResourceId, Option<std::time::Duration>)> {
        let Some((runs, _)) = &self.runs else {
            return Vec::new();
        };
        let runs = runs.read(cx);
        let now_ms = crate::features::relative_time::now_ms(cx);
        runs.queued()
            .filter_map(|run| {
                let starts_in = runs.starts_in(&run.resource_id, now_ms)?;
                Some((run.resource_id.clone(), starts_in))
            })
            .collect()
    }

    fn queue_ahead(&self, cx: &App) -> Option<QueueAhead> {
        let runs = self.runs.as_ref()?.0.read(cx);
        let last = runs.last_in_line()?;
        let after = self
            .card(&last.resource_id)
            .map_or_else(|| last.resource_id.to_string(), |card| card.name.clone());
        Some(QueueAhead {
            after,
            wait: runs.next_starts_in(crate::features::relative_time::now_ms(cx)),
        })
    }

    pub(super) const fn has_library(&self) -> bool {
        self.has_library || self.request_handle.is_some()
    }

    fn refresh_if_shown(&mut self, cx: &mut Context<Self>) {
        if self.shell_state.read(cx).route() == Route::Evals {
            self.refresh(cx);
        }
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.busy.reset();
        self.read_overview(cx);
    }

    /// Try again on a first read that failed: the page goes back to loading.
    pub(super) fn retry_first_read(&mut self, cx: &mut Context<Self>) {
        self.read_failed = false;
        self.refresh(cx);
    }

    fn read_overview(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.request_handle.clone() else {
            cx.notify();
            return;
        };
        self.generation = self.generation.wrapping_add(1);
        let setup = preference_writer::current_eval_setup(cx).0;
        self.setup_models = RunSetup::of(setup.as_ref(), &self.probed);
        let context = runtime::evals::overview::run_context(setup.as_ref(), &self.probed);
        let generation = self.generation;
        let now_ms = crate::features::relative_time::now_ms(cx);
        let read = handle.read_eval_overview(context, now_ms, cx);
        self.read_task = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |view, cx| view.receive(generation, now_ms, result, cx));
        }));
        cx.notify();
    }

    fn receive(
        &mut self,
        generation: u64,
        now_ms: i64,
        result: Result<EvalOverview, SupervisorRequestError>,
        cx: &mut Context<Self>,
    ) {
        // Read before a check still being saved, it would put the old choice back, and the next
        // toggle would save it. The last save reads again.
        if generation != self.generation || self.checks_writing > 0 {
            return;
        }
        match result {
            Ok(overview) => {
                self.read_failed = false;
                self.overview = Some(Rc::new(overview));
                self.now_ms = now_ms;
                // A run that ended while Kitling was in the background posts its notification
                // and selects its skill, so the notification opens on it.
                if let Some(finished) = self.notify_finished.take()
                    && self.post_finish_notification(&finished, cx)
                {
                    self.move_selection(Some(finished));
                }
                // Add eval from the Library: the page behind the sheet shows that skill when it
                // is listed (a skill without an eval is not, and keeps the selection).
                if let Some((resource_id, _)) = self.sheet_when_read.clone()
                    && self.overview.as_deref().is_some_and(|overview| {
                        overview
                            .skills
                            .iter()
                            .any(|card| card.resource_id == resource_id)
                    })
                {
                    self.move_selection(Some(resource_id));
                }
                self.derive_page(cx);
                // Not set up yet: the sheet waits for Set up evals' Save and continue.
                if preference_writer::evals_set_up(cx)
                    && let Some((resource_id, window)) = self.sheet_when_read.take()
                {
                    self.sheet_from_library = true;
                    let view = cx.entity();
                    cx.defer(move |cx| {
                        let _ = window.update(cx, |_, window, cx| {
                            view.update(cx, |view, cx| view.open_sheet(&resource_id, window, cx));
                        });
                    });
                }
            }
            Err(SupervisorRequestError::Command(failure))
                if failure.class == FailureClass::Busy
                    && self.busy.schedule(cx, Self::read_overview) =>
            {
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "could not read the eval results");
                self.read_failed = true;
            }
        }
        cx.notify();
    }

    pub(super) fn derive_if_runs_moved(&mut self, cx: &App) {
        if self.runs_moved {
            self.now_ms = crate::features::relative_time::now_ms(cx);
            self.derive_page(cx);
        }
    }

    fn derive_page(&mut self, cx: &App) {
        self.runs_moved = false;
        let Some(overview) = &self.overview else {
            self.page = None;
            self.run_popover = None;
            return;
        };
        let queued = self.queued_runs(cx);
        let runs = PageRuns {
            current: self.current_run(cx),
            queued: &queued,
            checks_stopped: self
                .runs
                .as_ref()
                .map_or(&super::evals_presenters::NO_CHECK_STOPPED, |(runs, _)| {
                    runs.read(cx).stopped_checks()
                }),
            zone: crate::features::relative_time::zone(cx),
        };
        let page = evals_page(
            overview,
            self.selected.as_ref(),
            self.now_ms,
            &self.setup_models,
            &runs,
        );
        self.move_selection(page.selected().cloned());
        let mut row_focus = std::mem::take(&mut self.row_focus);
        let picker = page.picker.suggested.iter().chain(&page.picker.all);
        self.row_focus = page
            .rows()
            .map(|row| &row.resource_id)
            .chain(picker.map(|row| &row.resource_id))
            .map(|id| {
                let focus = row_focus
                    .remove(id)
                    .unwrap_or_else(|| cx.focus_handle().tab_stop(true));
                (id.clone(), focus)
            })
            .collect();
        self.page = Some(Rc::new(page));
        if let Some(open) = self.run_popover.take() {
            self.run_popover = self
                .popover_model(&open.resource_id, &open.choices, cx)
                .map(|model| OpenRunPopover {
                    model: Rc::new(model),
                    ..open
                });
        }
    }

    pub(super) fn card(&self, resource_id: &ResourceId) -> Option<&EvalSkillCard> {
        self.overview
            .as_deref()?
            .skills
            .iter()
            .find(|card| &card.resource_id == resource_id)
    }

    fn popover_model(
        &self,
        resource_id: &ResourceId,
        choices: &RunChoices,
        cx: &App,
    ) -> Option<RunPopover> {
        let overview = self.overview.as_deref()?;
        Some(run_popover(
            self.card(resource_id)?,
            choices,
            &self.setup_models,
            &overview.trial_stats,
            self.queue_ahead(cx).as_ref(),
        ))
    }

    fn selected_card(&self) -> Option<&EvalSkillCard> {
        self.card(self.selected.as_ref()?)
    }

    pub(super) const fn selected_resource(&self) -> Option<&ResourceId> {
        self.selected.as_ref()
    }

    /// Lists the selected skill's unpublished attempts while the page shows. A route change
    /// closes the shared history, so each visit opens it again.
    pub(super) fn sync_attempts(&self, cx: &mut Context<Self>) {
        if let Some(selected) = self.attempts_to_open(cx) {
            let name = self
                .card(&selected)
                .map_or_default(|card| card.name.clone().into());
            self.attempts
                .update(cx, |history, cx| history.open_attempts(selected, name, cx));
        }
    }

    /// The skill whose attempts the shared history should list but does not yet.
    pub(super) fn attempts_to_open(&self, cx: &App) -> Option<ResourceId> {
        if self.shell_state.read(cx).route() != Route::Evals {
            return None;
        }
        let selected = self.selected.as_ref()?;
        let history = self.attempts.read(cx);
        let listed =
            history.scope() == HistoryScope::Attempts && history.resource_id() == Some(selected);
        (!listed).then(|| selected.clone())
    }

    /// Whether the selected skill has unpublished attempts listed, for the inspector's section.
    pub(super) fn shows_attempts(&self, cx: &App) -> bool {
        self.attempts_to_open(cx).is_none()
            && self.selected.is_some()
            && !self.attempts.read(cx).rows().is_empty()
    }

    /// The one place the selected skill changes: the trials, the question and the run menu open
    /// on the last one are about that skill only, so they end with it.
    fn move_selection(&mut self, selected: Option<ResourceId>) -> bool {
        if self.selected == selected {
            return false;
        }
        self.viewer = None;
        self.asking = None;
        self.run_popover = None;
        self.open.tests = None;
        self.selected = selected;
        true
    }

    pub(crate) fn select(&mut self, resource_id: ResourceId, cx: &mut Context<Self>) {
        if self.move_selection(Some(resource_id)) {
            self.derive_page(cx);
        }
        self.inspector_scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
        cx.notify();
    }

    pub(crate) fn close_detail(&mut self, cx: &mut Context<Self>) {
        if self.move_selection(None) {
            self.derive_page(cx);
            cx.notify();
        }
    }

    pub(super) fn select_by(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(page) = self.page.clone() else {
            return;
        };
        let count = page.rows().count();
        if count == 0 {
            return;
        }
        let index = self
            .selected
            .as_ref()
            .and_then(|selected| page.rows().position(|row| &row.resource_id == selected))
            .map_or(0, |index| index.saturating_add_signed(step).min(count - 1));
        let Some(row) = page.rows().nth(index) else {
            return;
        };
        self.select(row.resource_id.clone(), cx);
    }

    fn harnesses(cx: &App) -> Vec<HarnessId> {
        EvalRuns::harnesses(cx)
    }

    /// Whether the selected skill can run now: it has tests, and no run of it goes or waits.
    /// Another skill's run doesn't stop it: the new run queues behind it.
    pub(super) fn can_run(&self, cx: &App) -> bool {
        let Some(inspector) = self.page.as_ref().and_then(|page| page.inspector.as_ref()) else {
            return false;
        };
        let Some((runs, _)) = &self.runs else {
            return false;
        };
        let runs = runs.read(cx);
        inspector.runnable
            && runs
                .current()
                .into_iter()
                .chain(runs.queued())
                .all(|run| run.resource_id != inspector.resource_id)
    }

    /// Cancel beside a queued run: it leaves the queue and never starts.
    pub(super) fn unqueue_selected(&self, cx: &mut Context<Self>) {
        let (Some(selected), Some((runs, _))) = (self.selected.clone(), &self.runs) else {
            return;
        };
        runs.update(cx, |runs, cx| runs.unqueue(&selected, cx));
    }

    /// Run eval and ⌘R: opens the Run popover on the selected skill. It never starts a run
    /// alone.
    pub(crate) fn run_selected(&mut self, cx: &mut Context<Self>) {
        if !self.can_run(cx) {
            return;
        }
        let Some(card) = self.selected_card() else {
            return;
        };
        let choices = RunChoices::opening(card, &Self::harnesses(cx));
        self.open_run_popover(choices, cx);
    }

    pub(super) fn run_standard(&mut self, cx: &mut Context<Self>) {
        if !self.can_run(cx) {
            return;
        }
        let Some(card) = self.selected_card() else {
            return;
        };
        let choices = RunChoices::standard(card, &Self::harnesses(cx));
        self.open_run_popover(choices, cx);
    }

    pub(super) fn finish_selected_run(&mut self, cx: &mut Context<Self>) {
        if !self.can_run(cx) {
            return;
        }
        let Some(choices) = self
            .selected_card()
            .and_then(|card| RunChoices::finishing(card, &Self::harnesses(cx)))
        else {
            return;
        };
        self.open_run_popover(choices, cx);
    }

    pub(super) fn change_model(&mut self, cx: &mut Context<Self>) {
        let Some((resource_id, refusal)) = self.refused.clone() else {
            return;
        };
        if self.selected.as_ref() != Some(&resource_id) || !self.can_run(cx) {
            return;
        }
        let Some(card) = self.selected_card() else {
            return;
        };
        let mut choices = RunChoices::opening(card, &Self::harnesses(cx));
        choices.tick(refusal.harness);
        self.open_run_popover(choices, cx);
    }

    fn open_run_popover(&mut self, choices: RunChoices, cx: &mut Context<Self>) {
        let Some(resource_id) = self.selected.clone() else {
            return;
        };
        let Some(model) = self.popover_model(&resource_id, &choices, cx) else {
            return;
        };
        self.run_popover = Some(OpenRunPopover {
            resource_id,
            choices,
            model: Rc::new(model),
        });
        cx.notify();
    }

    pub(super) fn change_run_choices(
        &mut self,
        change: impl FnOnce(&mut RunChoices),
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &mut self.run_popover else {
            return;
        };
        change(&mut open.choices);
        let (resource_id, choices) = (open.resource_id.clone(), open.choices.clone());
        if let Some(model) = self.popover_model(&resource_id, &choices, cx)
            && let Some(open) = &mut self.run_popover
        {
            open.model = Rc::new(model);
        }
        cx.notify();
    }

    pub(super) fn choose_run_model(
        &mut self,
        harness: HarnessId,
        value: &ModelValue,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &self.run_popover else {
            return;
        };
        let Some(card) = self.card(&open.resource_id) else {
            return;
        };
        let mut choices = open.choices.clone();
        choices.choose(card, &self.setup_models, harness, value);
        self.change_run_choices(|current| *current = choices, cx);
    }

    pub(super) fn set_run_picker_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.run_picker_open != open {
            self.run_picker_open = open;
            cx.notify();
        }
    }

    pub(super) fn close_run_popover(&mut self, cx: &mut Context<Self>) {
        self.run_picker_open = false;
        if self.run_popover.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn confirm_run_popover(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.run_popover else {
            return;
        };
        match &open.model.action {
            PopoverAction::UpToDate { .. } => self.close_run_popover(cx),
            PopoverAction::Run { enabled: false, .. } => {}
            PopoverAction::Run { enabled: true, .. } => self.start_from_popover(cx),
        }
    }

    pub(super) fn run_again(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.run_popover {
            open.choices.stored = engine::eval_checks::StoredResults::RunAgain;
        }
        self.start_from_popover(cx);
    }

    fn start_from_popover(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.run_popover.take() else {
            return;
        };
        cx.notify();
        if !self.can_run(cx) || self.selected.as_ref() != Some(&open.resource_id) {
            return;
        }
        let (Some(start), Some((runs, _))) = (
            self.card(&open.resource_id)
                .and_then(|card| open.choices.start(card)),
            &self.runs,
        ) else {
            return;
        };
        let runs = runs.clone();
        let stats = self
            .overview
            .as_ref()
            .map_or_default(|overview| overview.trial_stats.clone());
        if runs.update(cx, |runs, cx| runs.start(start, stats, cx)) {
            self.notice = None;
            self.refused = None;
        }
    }

    /// A run ended: say how, read the overview again, and probe the harnesses again (an
    /// update installed meanwhile makes results stale). The person's own run notifies; an
    /// automatic check only on a regression.
    fn finished(
        &mut self,
        resource_id: ResourceId,
        trigger: EvalTrigger,
        finished: &Result<EvalRunFinished, EvalRunFailure>,
        cx: &mut Context<Self>,
    ) {
        self.refused = match finished {
            Err(EvalRunFailure {
                kind: EvalRunFailureKind::ModelRefused(refusal),
                ..
            }) => Some((resource_id.clone(), refusal.clone())),
            _ => None,
        };
        if notifies(trigger, finished) {
            self.notify_finished = Some(resource_id.clone());
        }
        self.open.notice = false;
        self.notice = finish_notice(finished).map(|notice| (resource_id, notice));
        self.refresh(cx);
        self.probe_harnesses(cx);
    }

    fn sheet_target(&self, resource_id: &ResourceId) -> Option<SheetTarget> {
        let overview = self.overview.as_deref()?;
        let (name, head) = overview
            .skills
            .iter()
            .find(|card| &card.resource_id == resource_id)
            .map(|card| (card.name.clone(), card.head.clone()))
            .or_else(|| {
                overview
                    .untested
                    .iter()
                    .find(|skill| &skill.resource_id == resource_id)
                    .map(|skill| (skill.name.clone(), skill.head.clone()))
            })?;
        Some(SheetTarget {
            resource_id: resource_id.clone(),
            name,
            head: head?,
        })
    }

    /// The empty state in place of the page, and of Set up evals: until Setup delivers to a
    /// harness, and while the Library has no skill (once the page is read; a window without a
    /// Library has none).
    pub(super) fn empty_state(&self, cx: &App) -> Option<crate::presenters::HarnessPageEmpty> {
        let no_skills = self.page.as_ref().map_or_else(
            || !self.has_library(),
            |page| page.groups.is_empty() && page.picker.is_empty(),
        );
        crate::presenters::harness_page_empty(
            crate::presenters::HarnessPage::Evals,
            self.setup_stage.read(cx).stage(),
            no_skills,
        )
    }

    pub(super) fn sync_setup(&mut self, cx: &mut Context<Self>) {
        // Set up evals never shows without a skill and a harness that is turned on.
        let needed = self.has_library()
            && !preference_writer::evals_set_up(cx)
            && self.empty_state(cx).is_none();
        if !needed {
            self.setup = None;
            return;
        }
        if self.setup.is_some() {
            return;
        }
        let handle = self.request_handle.clone();
        let setup = cx.new(|cx| EvalSetupView::new(handle, super::eval_setup::SetupMode::Gate, cx));
        let saved = cx.subscribe(&setup, |view, _, event, cx| match event {
            EvalSetupEvent::Saved => view.setup_saved(cx),
            EvalSetupEvent::Changed => {}
        });
        self.setup = Some((setup, saved));
    }

    /// The setup's write ended after the page took it in.
    fn setup_stored(&mut self, cx: &mut Context<Self>) {
        let error = crate::presenters::eval_setup_error(cx);
        if self.setup_error != error {
            self.setup_error = error;
            cx.notify();
        }
    }

    fn setup_saved(&mut self, cx: &mut Context<Self>) {
        self.setup = None;
        if let Some((resource_id, check, on)) = self.check_after_setup.take() {
            self.select(resource_id, cx);
            self.set_check(check, on, cx);
        }
        self.refresh(cx);
    }

    pub(crate) fn add_eval_when_read(&mut self, resource_id: ResourceId, window: &Window) {
        self.sheet_when_read = Some((resource_id, window.window_handle()));
    }

    pub(crate) fn see_cases(&mut self, resource_id: ResourceId, cx: &mut Context<Self>) {
        self.select(resource_id, cx);
        self.open.tests = Some(true);
    }

    pub(crate) fn open_sheet(
        &mut self,
        resource_id: &ResourceId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet.is_some() {
            return;
        }
        let Some(target) = self.sheet_target(resource_id) else {
            return;
        };
        let title: SharedString = sheet_title(&target.name).into();
        let library = self.library.clone();
        let handle = self.request_handle.clone();
        let probed = Rc::clone(&self.probed);
        let view = cx.weak_entity();
        let spec = crate::shell::native_sheet::NativeSheetSpec::without_body(
            move |_| title.clone(),
            gpui::size(px(EVAL_SHEET_WIDTH), px(620.)),
        )
        .id("eval-sheet")
        .min_size(gpui::size(px(460.), px(420.)))
        .resizable(true)
        .scrollable_body(true)
        // Return in a field never saves: Save takes a click.
        .on_ok(|_, _| false);
        // Opened first, its fields made in its own window: they show their caret there. A sheet
        // that cannot open leaves nothing open behind it.
        let opened = crate::shell::native_sheet::open_native_sheet_with(
            window,
            cx,
            spec,
            move |spec, sheet_window, cx| {
                let sheet =
                    cx.new(|cx| EvalSheet::new(target, library, handle, &probed, sheet_window, cx));
                let body = sheet.clone();
                let footer_body = sheet.clone();
                let cancel_view = view.clone();
                let spec = spec
                    .body_view(body)
                    .footer(move |_, cx| EvalSheet::footer(&footer_body, cx))
                    .on_cancel(move |window, cx| {
                        cancel_view
                            .update(cx, |view, cx| view.sheet_cancelled(window, cx))
                            .unwrap_or(true)
                    })
                    // However it closed (its window went with it), it is no longer open here.
                    .on_close(move |closed, cx| {
                        let _ = view.update(cx, |this, cx| this.sheet_closed(closed, cx));
                    });
                (spec, sheet)
            },
        );
        let (dialog, sheet) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                tracing::warn!(%error, "the Add eval sheet could not open");
                return;
            }
        };
        let subscription =
            cx.subscribe_in(&sheet, window, |view, _, event, window, cx| match event {
                EvalSheetEvent::Saved {
                    resource_id,
                    version,
                    cases,
                } => view.sheet_saved(resource_id.clone(), (*version, *cases), window, cx),
                EvalSheetEvent::SavedElsewhere => view.close_sheet(cx),
            });
        self.picker_open = false;
        self.select(resource_id.clone(), cx);
        self.sheet_dialog = Some(dialog);
        self.sheet = Some((sheet, subscription));
        cx.notify();
    }

    /// The sheet's window closed: unless another sheet opened since, nothing is open here.
    fn sheet_closed(&mut self, closed: gpui::AnyWindowHandle, cx: &mut Context<Self>) {
        if self
            .sheet_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.window_handle() == closed)
        {
            self.sheet = None;
            self.sheet_dialog = None;
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(super) fn sheet(&self) -> Option<&Entity<EvalSheet>> {
        self.sheet.as_ref().map(|(sheet, _)| sheet)
    }

    /// Escape or Cancel: the sheet closes, and a draft in flight stops; not while saving, and
    /// only after asking when cases would be lost.
    fn sheet_cancelled(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some((sheet, _)) = &self.sheet {
            let sheet = sheet.read(cx);
            if !sheet.can_close() {
                return false;
            }
            if sheet.has_unsaved_cases() {
                let discard = confirm_discard_changes(DISCARD_DETAIL, window, cx);
                cx.spawn(async move |view, cx| {
                    if discard.await {
                        let _ = view.update(cx, |view, cx| {
                            if let Some(dialog) = &view.sheet_dialog {
                                dialog.close(cx);
                            }
                            view.leave_sheet(cx);
                        });
                    }
                })
                .detach();
                return false;
            }
        }
        self.leave_sheet(cx);
        true
    }

    fn leave_sheet(&mut self, cx: &mut Context<Self>) {
        self.sheet = None;
        self.sheet_dialog = None;
        if std::mem::take(&mut self.sheet_from_library) {
            // Opened from the Library's Add eval: Cancel returns to that skill there.
            cx.emit(EvalsViewEvent::ReturnToLibrary);
        }
        cx.notify();
    }

    fn close_sheet(&mut self, cx: &mut Context<Self>) {
        if let Some(dialog) = self.sheet_dialog.take() {
            dialog.close(cx);
        }
        self.sheet = None;
        self.sheet_from_library = false;
        cx.notify();
    }

    fn sheet_saved(
        &mut self,
        resource_id: ResourceId,
        _: (u32, usize),
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_sheet(cx);
        self.move_selection(Some(resource_id));
        self.viewer = None;
        self.notice = None;
        self.refresh(cx);
    }

    pub(super) fn picker_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_none() {
            self.picker = Some(cx.new(|cx| CommandState::new(window, cx)));
        }
    }

    pub(super) fn picker_search_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker_search.is_some() {
            return;
        }
        let search = cx
            .new(|cx| InputState::new(window, cx).placeholder(super::skill_picker::SEARCH_SKILLS));
        let sub = cx.subscribe_in(
            &search,
            window,
            |this, state, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => {
                    let query = state.read(cx).value().to_string();
                    let first_match = this
                        .page
                        .as_ref()
                        .and_then(|page| page.picker.first_for(&query))
                        .map(|row| row.resource_id.clone());
                    if let Some(resource_id) = first_match {
                        this.open_sheet(&resource_id, window, cx);
                    }
                }
                _ => {}
            },
        );
        self.picker_search = Some(search);
        self.picker_search_subscription.push(sub);
    }

    pub(super) fn set_picker_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.picker_open != open {
            self.picker_open = open;
            cx.notify();
        }
    }

    pub(super) fn open_try(
        &mut self,
        comparison: usize,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let has_tries = self
            .page
            .as_ref()
            .and_then(|page| page.inspector.as_ref()?.tries.get(comparison))
            .is_some_and(|tries| !tries.current.is_empty());
        if has_tries {
            self.viewer = Some(TryViewer {
                comparison,
                index: 0,
            });
            window.focus(&self.viewer_focus, cx);
            cx.notify();
        }
    }

    pub(super) fn move_try(&mut self, step: isize, cx: &mut Context<Self>) {
        let total = self
            .viewer
            .and_then(|viewer| {
                let page = self.page.as_ref()?;
                Some(
                    page.inspector
                        .as_ref()?
                        .tries
                        .get(viewer.comparison)?
                        .current
                        .len(),
                )
            })
            .unwrap_or(0);
        if let Some(viewer) = &mut self.viewer
            && total > 0
        {
            viewer.index = viewer.index.saturating_add_signed(step).min(total - 1);
            cx.notify();
        }
    }

    pub(super) fn close_try(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if self.viewer.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Submits `mutation`, a change to the skill `resource_id`.
    fn submit(
        &mut self,
        resource_id: ResourceId,
        mutation: LibraryMutation,
        cx: &mut Context<Self>,
    ) {
        // Another change in flight never drops this one: the check it follows is already written.
        let mutation_state = self.library.read(cx).mutation_state().clone();
        let operation = match submit_resource_mutation(&self.library, mutation, cx) {
            Ok(operation) => operation,
            Err(error) => {
                self.notice = Some((resource_id, change_failed(error).into()));
                cx.notify();
                return;
            }
        };
        let ticket = mutation_state.update(cx, MutationState::begin);
        let mutation_state = mutation_state.downgrade();
        cx.spawn(async move |this, cx| {
            let answer = operation.answer().await;
            let _ = mutation_state.update(cx, |state, cx| state.finish(ticket, cx));
            let _ = this.update(cx, |view, cx| {
                let Some(answer) = view.library.read(cx).session().read(cx).accept(answer) else {
                    return;
                };
                let failed = match answer {
                    Ok(LibraryMutationUpdate::Completed { .. }) => None,
                    Ok(LibraryMutationUpdate::Error(error)) => {
                        Some(check_failed(&error.to_string()))
                    }
                    Err(_) => Some(check_failed("the Library stopped answering")),
                };
                if let Some(failed) = failed {
                    view.notice = Some((resource_id, failed.into()));
                }
                view.refresh(cx);
            });
        })
        .detach();
    }

    pub(super) fn ask_automatic_run(&mut self, check: CheckKind, cx: &mut Context<Self>) {
        if !preference_writer::evals_set_up(cx) {
            self.set_check(check, CheckSwitch::On, cx);
            return;
        }
        let Some(overview) = self.overview.as_deref() else {
            return;
        };
        let Some(card) = self.selected_card() else {
            return;
        };
        self.asking = Some(automatic_run_ask(
            card,
            check,
            &self.setup_models,
            &overview.trial_stats,
        ));
        cx.notify();
    }

    pub(super) fn turn_on_automatic_run(&mut self, cx: &mut Context<Self>) {
        if let Some(ask) = self.asking.take() {
            self.set_check(ask.check, CheckSwitch::On, cx);
        }
        cx.notify();
    }

    /// Cancel, Escape or a click outside the ask: nothing changes.
    pub(super) fn cancel_automatic_run(&mut self, cx: &mut Context<Self>) {
        if self.asking.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn set_check(&mut self, check: CheckKind, on: CheckSwitch, cx: &mut Context<Self>) {
        let Some(card) = self.selected_card() else {
            return;
        };
        let resource_id = card.resource_id.clone();
        if on == CheckSwitch::On && !preference_writer::evals_set_up(cx) {
            self.check_after_setup = Some((resource_id, check, on));
            cx.notify();
            return;
        }
        let mut checks = card.checks.clone();
        match check {
            CheckKind::OnSave => checks.on_save = on,
            CheckKind::BeforeUpdate => checks.before_update = on,
        }
        let follows = card.from_source;
        let Some(write) = self.write_checks(resource_id.clone(), checks, cx) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let written = write.await;
            let _ = this.update(cx, |view, cx| {
                if !view.checks_written(&resource_id, written, cx) {
                    return;
                }
                // A check just turned on may be due now.
                if let Some((runs, _)) = &view.runs {
                    runs.update(cx, EvalRuns::refresh_checks);
                }
                if check == CheckKind::BeforeUpdate
                    && let Some(updates) = before_update_follows(on, follows)
                {
                    view.submit(
                        resource_id.clone(),
                        LibraryMutation::SetUpstreamUpdates {
                            resource_id,
                            updates,
                        },
                        cx,
                    );
                }
                if view.checks_writing == 0 {
                    view.refresh(cx);
                }
            });
        })
        .detach();
    }

    /// Writes `checks` for `resource_id`, showing them at once so a second toggle before the
    /// overview is read again builds on the first rather than reverting it.
    fn write_checks(
        &mut self,
        resource_id: ResourceId,
        checks: EvalChecks,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<(), SupervisorRequestError>>> {
        let handle = self.request_handle.clone()?;
        if let Some(card) = self.overview.as_mut().and_then(|overview| {
            Rc::make_mut(overview)
                .skills
                .iter_mut()
                .find(|card| card.resource_id == resource_id)
        }) {
            card.checks = checks.clone();
            self.derive_page(cx);
            cx.notify();
        }
        self.checks_writing += 1;
        Some(handle.set_eval_checks(resource_id, checks, cx))
    }

    fn checks_written(
        &mut self,
        resource_id: &ResourceId,
        written: Result<(), SupervisorRequestError>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.checks_writing = self.checks_writing.saturating_sub(1);
        match written {
            Ok(()) => true,
            Err(error) => {
                self.notice = Some((resource_id.clone(), check_failed(&error.to_string()).into()));
                self.refresh(cx);
                false
            }
        }
    }

    pub(super) fn go_back(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self.selected_card() else {
            return;
        };
        let (Some((head, _)), Some((previous, _))) = (card.head.clone(), card.previous.clone())
        else {
            return;
        };
        let resource_id = card.resource_id.clone();
        let mutation = LibraryMutation::RestoreRevision {
            resource_id: resource_id.clone(),
            revision_id: previous,
            expected_head_revision_id: head,
        };
        self.submit(resource_id, mutation, cx);
    }

    pub(super) fn keep_head(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self.selected_card() else {
            return;
        };
        let resource_id = card.resource_id.clone();
        let mut checks = card.checks.clone();
        checks.kept_revision = card.head.as_ref().map(|(head, _)| head.clone());
        let Some(write) = self.write_checks(resource_id.clone(), checks, cx) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let written = write.await;
            let _ = this.update(cx, |view, cx| {
                if view.checks_written(&resource_id, written, cx) && view.checks_writing == 0 {
                    view.refresh(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn use_update_anyway(&mut self, cx: &mut Context<Self>) {
        if let Some(card) = self.selected_card() {
            let resource_id = card.resource_id.clone();
            let mutation = LibraryMutation::UseSourceVersion {
                resource_id: resource_id.clone(),
            };
            self.submit(resource_id, mutation, cx);
        }
    }

    pub(super) fn run_check_again(&mut self, cx: &mut Context<Self>) {
        let Some(resource_id) = self.selected_card().map(|card| card.resource_id.clone()) else {
            return;
        };
        if let Some((runs, _)) = &self.runs {
            // A stopped check's update still waits on it: it starts again as it is.
            if runs.read(cx).check_stopped(&resource_id) {
                runs.update(cx, |runs, cx| runs.restart_stopped_check(&resource_id, cx));
                return;
            }
            runs.update(cx, |runs, _| runs.check_again(&resource_id));
        }
        self.submit(
            resource_id.clone(),
            LibraryMutation::SetUpstreamUpdates {
                resource_id,
                updates: engine::upstream::FollowUpdates::HeldForCheck,
            },
            cx,
        );
    }

    fn post_finish_notification(&self, resource_id: &ResourceId, cx: &Context<Self>) -> bool {
        if cx.active_window().is_some() {
            return false;
        }
        let Some(card) = self.overview.as_deref().and_then(|overview| {
            overview
                .skills
                .iter()
                .find(|card| &card.resource_id == resource_id)
        }) else {
            return false;
        };
        let (title, body) = finish_notification(card);
        crate::shell::notifications::show(
            gpui::SystemNotification {
                tag: format!("{EVAL_NOTIFICATION_PREFIX}{resource_id}").into(),
                title: title.into(),
                body: body.into(),
                actions: Vec::new(),
            },
            cx,
        );
        true
    }

    pub(super) fn stop(&self, cx: &mut Context<Self>) {
        if let Some((runs, _)) = &self.runs {
            runs.update(cx, EvalRuns::stop);
        }
    }

    pub(super) fn open_selected(&self, cx: &mut Context<Self>) {
        if let Some(selected) = &self.selected {
            cx.emit(EvalsViewEvent::OpenResource(selected.clone()));
        }
    }
}

fn same_probe(before: &[EvalHarness], after: &[EvalHarness]) -> bool {
    let key = |harness: &EvalHarness| {
        (
            harness.harness,
            harness.probed.as_ref().ok().cloned(),
            harness
                .models
                .iter()
                .map(|model| model.id.clone())
                .collect::<Vec<_>>(),
        )
    };
    before.len() == after.len() && before.iter().map(key).eq(after.iter().map(key))
}

/// Whether a run started by `trigger` that ended as `finished` posts a notification (when
/// Kitling isn't frontmost): the person's own run always; an automatic check (on save, before
/// an update) only when the person must act on it: a regression, or a measure that moved down
/// too close to call ([`engine::eval_checks::CheckResult::asks_the_person`]).
#[must_use]
pub(super) const fn notifies(
    trigger: EvalTrigger,
    finished: &Result<EvalRunFinished, EvalRunFailure>,
) -> bool {
    match trigger {
        EvalTrigger::OnSave | EvalTrigger::BeforeUpdate => {
            matches!(finished, Ok(run) if run.check.asks_the_person())
        }
        EvalTrigger::Manual | EvalTrigger::Agent => true,
    }
}

#[cfg(test)]
impl EvalsView {
    pub(super) fn show_overview_for_test(
        &mut self,
        overview: EvalOverview,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) {
        self.has_library = true;
        self.setup_models = RunSetup::of(
            preference_writer::current_eval_setup(cx).0.as_ref(),
            &self.probed,
        );
        self.generation = self.generation.wrapping_add(1);
        self.receive(self.generation, now_ms, Ok(overview), cx);
    }
}

#[cfg(test)]
#[path = "evals_view_tests.rs"]
pub(super) mod tests;
