//! The Evals page's entity: the overview read and the selection (docs/evals-plan.md, Desktop).
//!
//! The overview is an interactive read beside the query store, read again on every visit and
//! whenever the Library's status changes while it shows. Runs and checks belong to the app
//! (`desktop_app::eval_runs::EvalRuns`): the page starts and stops runs there, follows their
//! progress, and reads the overview again when one ends. A run updates the row and the inspector
//! in place and never blocks the window.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use crate::busy_backoff::BusyRetry;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::resource_editor::controller::submit_resource_mutation;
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
use domain::identifiers::{ResourceId, RevisionId};
use engine::errors::FailureClass;
use engine::eval_checks::before_update_follows;
use engine::eval_overview::{EvalOverview, EvalSkillCard};
use engine::eval_records::CheckSwitch;
use engine::eval_records::EvalChecks;
use engine::eval_run::ModelRefusal;
use engine::mutations::LibraryMutation;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle,
    ParentElement as _, ScrollHandle, SharedString, Styled as _, Subscription, Task, Window, px,
};
use runtime::evals::{EvalHarness, EvalRunFailure, EvalRunFailureKind, EvalRunFinished};
use runtime::outcomes::LibraryMutationUpdate;

use super::eval_setup_view::{EvalSetupEvent, EvalSetupView};
use super::eval_sheet::{AfterSave, title as sheet_title};
use super::eval_sheet_view::{EVAL_SHEET_WIDTH, EvalSheet, EvalSheetEvent, SheetTarget};
use super::evals_presenters::{
    AutomaticRunAsk, CheckKind, EvalsPage, PageRuns, RunNotice, automatic_run_ask, change_failed,
    check_failed, evals_page, finish_notice, finish_notification, follow_up_failed, read_failed,
    saved_notice,
};
use super::model_picker::ModelValue;
use super::run_popover::{
    PopoverAction, QueueAhead, RunChoices, RunPopover, RunSetup, run_popover,
};
use desktop_app::preference_writer;
use gpui_component::VirtualListScrollHandle;
use gpui_component::WindowExt as _;
use gpui_component::command::CommandState;

/// The key context of the open try viewer: ← → move between tries, Esc or Space closes it.
pub(crate) const TRY_VIEWER_CONTEXT: &str = "EvalsTryViewer";

/// The open try viewer: which failing test, and which of its tries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TryViewer {
    pub(super) comparison: usize,
    pub(super) index: usize,
}

/// The tag prefix of a finished run's notification; clicking one opens Evals.
pub(crate) const EVAL_NOTIFICATION_PREFIX: &str = "kitling-eval-";

/// The key context of the Evals page: ↑↓ move the selection, ⌘R opens the Run popover, ⌘.
/// stops.
pub(crate) const EVALS_CONTEXT: &str = "Evals";

/// The key context of the open Run popover: Return starts its primary button.
pub(crate) const RUN_POPOVER_CONTEXT: &str = "EvalsRunPopover";

/// The open Run popover: whose, what the person chose, and the popover in words.
pub(super) struct OpenRunPopover {
    pub(super) resource_id: ResourceId,
    pub(super) choices: RunChoices,
    pub(super) model: Rc<RunPopover>,
}

/// What the Evals page asks the shell to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EvalsViewEvent {
    /// Open this skill in the Library.
    OpenResource(ResourceId),
    /// The sheet the Library's Add eval opened was cancelled: go back to the Library.
    ReturnToLibrary,
}

/// Which of the inspector's disclosures are open.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each disclosure opens and closes on its own; no state combines them"
)]
pub(super) struct Disclosures {
    /// The versions line, opened to each measure against the baseline.
    pub(super) versions: bool,
    /// All, rather than Failed, beside What failed.
    pub(super) tests: bool,
    /// The unreadable eval's raw error, under its callout.
    pub(super) details: bool,
    /// The Quality checks to fix, under the Quality row's See checks.
    pub(super) checks: bool,
    /// The raw error under a run's notice.
    pub(super) notice: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag tracks its own page fact; no state combines them"
)]
pub(crate) struct EvalsView {
    library: Entity<LibrarySessionController>,
    request_handle: Option<LibraryRequestHandle>,
    /// The Library's runs and checks, and the page's subscription to them.
    runs: Option<(Entity<EvalRuns>, Subscription)>,
    has_library: bool,
    shell_state: Entity<ShellState>,
    generation: u64,
    overview: Option<Rc<EvalOverview>>,
    /// The harnesses Set up evals chose, each with its model, and its trials at once, as of
    /// the latest read.
    setup_models: RunSetup,
    /// When the shown overview was read, so "3 minutes ago" holds still between reads.
    now_ms: i64,
    /// The shown overview as words. Deriving sorts and formats every row and the inspector, so
    /// it happens when the overview or the selection changes, never on a frame.
    pub(super) page: Option<Rc<EvalsPage>>,
    /// A run moved on (or time passed while one goes) since the page was derived: the next
    /// frame derives it once, however many trial events landed meanwhile, and never while
    /// the page doesn't show.
    runs_moved: bool,
    pub(super) error: Option<SharedString>,
    read_task: Option<Task<()>>,
    /// The quiet retries of an overview read the Library answered busy.
    busy: BusyRetry,
    /// Check writes sent and not yet answered; the overview is read again after the last.
    checks_writing: usize,
    selected: Option<ResourceId>,
    /// The last run's outcome, until the next run starts.
    pub(super) notice: Option<RunNotice>,
    pub(super) focus: FocusHandle,
    pub(super) list_scroll: VirtualListScrollHandle,
    /// The list's entries (group headings and rows) and their heights, for its virtual list:
    /// laid out when the page is derived, never on a frame.
    pub(super) list: super::evals_render::ListLayout,
    pub(super) inspector_scroll: ScrollHandle,
    /// The baseline the person chose per skill with Compare with.
    baselines: BTreeMap<ResourceId, RevisionId>,
    /// The skill whose run just ended: its notification posts once the new overview is read.
    notify_finished: Option<ResourceId>,
    /// The try viewer, when open.
    pub(super) viewer: Option<TryViewer>,
    pub(super) viewer_focus: FocusHandle,
    /// The inspector's disclosures the person opened.
    pub(super) open: Disclosures,
    /// The failing cases whose judge reasoning shows in full, past its two lines.
    pub(super) more: BTreeSet<CaseId>,
    /// The Add eval sheet, while open, and the page's subscription to it.
    sheet: Option<(Entity<EvalSheet>, Subscription)>,
    /// The sheet's dialog, which closes by identity once Save lands.
    sheet_dialog: Option<FocusHandle>,
    /// A skill whose sheet opens once the next overview is read after evals are set up (More
    /// actions → Add eval in the Library), in the window that asked.
    sheet_when_read: Option<(ResourceId, AnyWindowHandle)>,
    /// Set up evals, while evals aren't set up, and the page's subscription to it.
    pub(super) setup: Option<(Entity<EvalSetupView>, Subscription)>,
    /// A check switched on before evals were set up: it is written once they are.
    check_after_setup: Option<(ResourceId, CheckKind, CheckSwitch)>,
    /// The open sheet came from the Library's Add eval, so Cancel goes back there.
    sheet_from_library: bool,
    /// The Add eval picker's palette (its query, highlight and scroll), made on its first draw.
    pub(super) picker: Option<Entity<CommandState>>,
    /// Whether the header's Add eval picker is open.
    pub(super) picker_open: bool,
    /// The harnesses evals run in as last probed (installed versions, their own models): what the
    /// page decides reuse and staleness against. Probed when the page is made and after each
    /// run, never on a frame.
    probed: Rc<[EvalHarness]>,
    probe_task: Option<Task<()>>,
    /// The Run popover, while open.
    pub(super) run_popover: Option<OpenRunPopover>,
    /// The popover body's focus: it takes focus when the popover opens.
    pub(super) run_popover_focus: FocusHandle,
    /// A harness's model picker is open in the Run popover: a click outside closes it first.
    pub(super) run_picker_open: bool,
    /// Switching an automatic run on asks once, in a popover, what each run does and costs
    /// (E11): what it asks while open.
    pub(super) asking: Option<AutomaticRunAsk>,
    /// The ask's body: it takes focus when the popover opens.
    pub(super) ask_focus: FocusHandle,
    /// The skill whose last run a harness refused for its model: Change model beside the
    /// notice reopens the popover on that harness.
    pub(super) refused: Option<(ResourceId, ModelRefusal)>,
    /// Save and run quick check landed on (skill, version): the quick check starts once the
    /// overview read lists that version as the head.
    quick_check_after_save: Option<(ResourceId, u32)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EvalsViewEvent> for EvalsView {}

impl EvalsView {
    pub(crate) fn new(
        library: &Entity<LibrarySessionController>,
        shell_state: Entity<ShellState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (request_handle, has_library) = {
            let library = library.read(cx);
            (library.request_handle(), library.data_root().is_some())
        };
        let session = cx.subscribe(library, |view, _, event, cx| match event {
            LibrarySessionEvent::Detached => {
                // The run goes on: it is the Library's, not this window's.
                view.runs = None;
                view.request_handle = None;
                view.overview = None;
                view.page = None;
                view.list = super::evals_render::ListLayout::default();
                view.error = None;
                view.selected = None;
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
            error: None,
            read_task: None,
            busy: BusyRetry::default(),
            checks_writing: 0,
            selected: None,
            notice: None,
            focus: cx.focus_handle(),
            list_scroll: VirtualListScrollHandle::new(),
            list: super::evals_render::ListLayout::default(),
            inspector_scroll: ScrollHandle::new(),
            open: Disclosures::default(),
            more: BTreeSet::new(),
            viewer: None,
            viewer_focus: cx.focus_handle(),
            baselines: BTreeMap::new(),
            notify_finished: None,
            sheet: None,
            sheet_dialog: None,
            sheet_when_read: None,
            sheet_from_library: false,
            picker: None,
            picker_open: false,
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
            quick_check_after_save: None,
            _subscriptions: vec![session],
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

    /// Follows the Library's runs: progress re-renders, and a finished run says how it ended
    /// and reads the overview again.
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
            EvalRunsEvent::FollowUpFailed(error) => {
                view.notice = Some(follow_up_failed(error).into());
                view.refresh(cx);
            }
        });
        self.runs = Some((runs, subscription));
    }

    /// The run in flight, whichever skill it tests.
    pub(super) fn current_run<'a>(&self, cx: &'a App) -> Option<&'a EvalRun> {
        self.runs.as_ref()?.0.read(cx).current()
    }

    /// The runs queued behind the one in flight, each with about how long until it starts.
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

    /// What a run started now would wait for: the last run in line and the time until it
    /// would start; `None` while nothing goes.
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

    /// Reads the overview again; the page keeps what it shows until the answer arrives.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.busy.reset();
        self.read_overview(cx);
    }

    /// Asks for the overview; a busy answer asks again quietly ([`BusyRetry`]).
    fn read_overview(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.request_handle.clone() else {
            cx.notify();
            return;
        };
        self.generation = self.generation.wrapping_add(1);
        let setup = preference_writer::current_eval_setup(cx).0;
        self.setup_models = RunSetup::of(setup.as_ref(), &self.probed);
        let context = runtime::evals::run_context(setup.as_ref(), &self.probed);
        let generation = self.generation;
        let now_ms = crate::features::relative_time::now_ms(cx);
        let read = handle.read_eval_overview(self.baselines.clone(), context, now_ms, cx);
        self.read_task = Some(cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |view, cx| view.receive(generation, now_ms, result, cx));
        }));
        cx.notify();
    }

    /// Applies the latest read's answer, read at `now_ms`, and derives the page from it.
    fn receive(
        &mut self,
        generation: u64,
        now_ms: i64,
        result: Result<EvalOverview, SupervisorRequestError>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        match result {
            Ok(overview) => {
                self.error = None;
                self.overview = Some(Rc::new(overview));
                self.now_ms = now_ms;
                // A run that ended while Kitling was in the background posts its notification
                // and selects its skill, so the notification opens on it.
                if let Some(finished) = self.notify_finished.take()
                    && self.post_finish_notification(&finished, cx)
                {
                    self.selected = Some(finished);
                }
                // Add eval from the Library: the page behind the sheet shows that skill when it
                // is listed (a skill without an eval is not, and keeps the selection).
                if let Some((resource_id, _)) = &self.sheet_when_read
                    && self.overview.as_deref().is_some_and(|overview| {
                        overview
                            .skills
                            .iter()
                            .any(|card| &card.resource_id == resource_id)
                    })
                {
                    self.selected = Some(resource_id.clone());
                }
                self.derive_page(cx);
                self.start_quick_check_after_save(cx);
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
            Err(error) => self.error = Some(read_failed(&error.to_string()).into()),
        }
        cx.notify();
    }

    /// Derives the page once for every run event since the last frame, as of now: a run with
    /// 4 trials at once in 2 harnesses sends several events per trial. Called as the page
    /// draws.
    pub(super) fn derive_if_runs_moved(&mut self, cx: &App) {
        if self.runs_moved {
            self.now_ms = crate::features::relative_time::now_ms(cx);
            self.derive_page(cx);
        }
    }

    /// Derives the page from the shown overview and the selection; a selection no longer
    /// listed moves to the first row. An open Run popover follows the new read.
    fn derive_page(&mut self, cx: &App) {
        self.runs_moved = false;
        let Some(overview) = &self.overview else {
            self.page = None;
            self.list = super::evals_render::ListLayout::default();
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
        self.selected = page.selected().cloned();
        self.list = super::evals_render::ListLayout::of(&page);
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

    /// The Run popover for `choices` on `resource_id`'s card, as of the shown overview; it
    /// queues while another run goes.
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

    /// The skill the inspector shows.
    pub(super) const fn selected_resource(&self) -> Option<&ResourceId> {
        self.selected.as_ref()
    }

    pub(super) fn select(&mut self, resource_id: ResourceId, cx: &mut Context<Self>) {
        if self.selected.as_ref() != Some(&resource_id) {
            self.viewer = None;
            self.asking = None;
            self.selected = Some(resource_id);
            self.derive_page(cx);
        }
        self.inspector_scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
        cx.notify();
    }

    /// Moves the selection by `step` rows, staying inside the list.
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
        if let Some(entry) = self.list.entry_of(&page, &row.resource_id) {
            self.list_scroll
                .scroll_to_item(entry, gpui::ScrollStrategy::Nearest);
        }
        self.select(row.resource_id.clone(), cx);
    }

    /// The harnesses a run offers, in order: Set up evals' choice.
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

    /// Run standard under a quick check's result: the Run popover, set to Standard.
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

    /// Finish run: the Run popover, set to the trials the selected skill's stopped run is
    /// missing.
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

    /// Change model beside a refused model: the popover again, that harness ticked so its
    /// model menu shows.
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

    /// The person changed a choice in the open popover: its estimate follows at once.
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

    /// `harness`'s model picker in the open popover now holds `value`: this run's model and
    /// effort for it, as one choice.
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

    /// A harness's model picker in the popover opened or closed.
    pub(super) fn set_run_picker_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.run_picker_open != open {
            self.run_picker_open = open;
            cx.notify();
        }
    }

    /// Cancel, Esc, or a click outside: the popover closes and nothing starts.
    pub(super) fn close_run_popover(&mut self, cx: &mut Context<Self>) {
        self.run_picker_open = false;
        if self.run_popover.take().is_some() {
            cx.notify();
        }
    }

    /// The popover's primary button (and Return): Run N trials, or Done when up to date.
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

    /// Run again · N trials: every trial runs, stored results or not.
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
            self.notify_finished = Some(resource_id);
        }
        self.open.notice = false;
        self.notice = finish_notice(finished);
        self.refresh(cx);
        self.probe_harnesses(cx);
    }

    /// What the sheet for `resource_id` builds on: its name and head, from the shown overview.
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

    /// Makes Set up evals while evals aren't set up and a Library is open, and drops it once
    /// they are. The page draws it in place of everything else.
    pub(super) fn sync_setup(&mut self, cx: &mut Context<Self>) {
        let needed = self.has_library() && !preference_writer::evals_set_up(cx);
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

    /// Evals are set up: the page shows, a sheet the Library's Add eval asked for opens once the
    /// overview is read, and a check switched on before is written.
    fn setup_saved(&mut self, cx: &mut Context<Self>) {
        self.setup = None;
        if let Some((resource_id, check, on)) = self.check_after_setup.take() {
            self.select(resource_id, cx);
            self.set_check(check, on, cx);
        }
        self.refresh(cx);
    }

    /// More actions → Add eval in the Library: the sheet for `resource_id` opens once the
    /// overview this visit reads arrives.
    pub(crate) fn add_eval_when_read(&mut self, resource_id: ResourceId, window: &Window) {
        self.sheet_when_read = Some((resource_id, window.window_handle()));
    }

    /// The Library's See cases on a skill's held update: the page selects `resource_id` with
    /// All cases open, as the callout's See cases does.
    pub(crate) fn see_cases(&mut self, resource_id: ResourceId, cx: &mut Context<Self>) {
        self.select(resource_id, cx);
        self.open.tests = true;
    }

    /// Opens the Add eval sheet for `resource_id`: it drafts cases for a skill without any, or
    /// opens the cases it has. The page behind it selects that skill.
    pub(crate) fn open_sheet(
        &mut self,
        resource_id: &ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet.is_some() {
            return;
        }
        let Some(target) = self.sheet_target(resource_id) else {
            return;
        };
        self.picker_open = false;
        self.select(resource_id.clone(), cx);
        let title: SharedString = sheet_title(&target.name).into();
        let library = self.library.clone();
        let handle = self.request_handle.clone();
        let stats = self
            .overview
            .as_deref()
            .map_or_default(|overview| overview.trial_stats.clone());
        let probed = Rc::clone(&self.probed);
        let sheet =
            cx.new(|cx| EvalSheet::new(target, library, handle, stats, &probed, window, cx));
        let subscription =
            cx.subscribe_in(&sheet, window, |view, _, event, window, cx| match event {
                EvalSheetEvent::Saved {
                    resource_id,
                    version,
                    cases,
                    then,
                } => view.sheet_saved(resource_id.clone(), (*version, *cases), *then, window, cx),
            });
        let view = cx.weak_entity();
        let body = sheet.clone();
        window.open_dialog(cx, move |dialog, _, cx| {
            let view = view.clone();
            dialog
                .title(title.clone())
                .w(px(EVAL_SHEET_WIDTH))
                .px(px(28.))
                .py(px(28.))
                .close_button(false)
                .overlay_closable(false)
                .child(body.clone())
                .footer(
                    gpui_component::v_flex()
                        .w_full()
                        .gap_3()
                        .children(super::evals_render::automatic_runs(&view, cx))
                        .child(EvalSheet::footer(&body, cx)),
                )
                // Return in a field never saves: Save takes a click.
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, _, cx| view.update(cx, Self::sheet_cancelled).unwrap_or(true))
        });
        self.sheet_dialog = window.focused(cx);
        self.sheet = Some((sheet, subscription));
        cx.notify();
    }

    /// The open sheet, if any.
    #[cfg(test)]
    pub(super) fn sheet(&self) -> Option<&Entity<EvalSheet>> {
        self.sheet.as_ref().map(|(sheet, _)| sheet)
    }

    /// Escape or Cancel: the sheet closes, and a draft in flight stops; not while saving.
    pub(super) fn sheet_cancelled(&mut self, cx: &mut Context<Self>) -> bool {
        if self
            .sheet
            .as_ref()
            .is_some_and(|(sheet, _)| !sheet.read(cx).can_close())
        {
            return false;
        }
        self.sheet = None;
        self.sheet_dialog = None;
        if std::mem::take(&mut self.sheet_from_library) {
            // Opened from the Library's Add eval: Cancel returns to that skill there.
            cx.emit(EvalsViewEvent::ReturnToLibrary);
        }
        cx.notify();
        true
    }

    /// Save made a version: the sheet closes on the skill, which the page reads again.
    fn sheet_saved(
        &mut self,
        resource_id: ResourceId,
        (version, _): (u32, usize),
        then: AfterSave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.sheet_dialog.take() {
            window.close_dialog_by_focus(&dialog, cx);
        }
        self.sheet = None;
        self.sheet_from_library = false;
        self.viewer = None;
        self.selected = Some(resource_id.clone());
        self.notice = Some(saved_notice(version).into());
        self.quick_check_after_save =
            (then == AfterSave::RunQuickCheck).then_some((resource_id, version));
        self.refresh(cx);
    }

    /// The quick check Save and run quick check asked for, once the page shows the version it
    /// saved: the eval's models, every case, no popover.
    fn start_quick_check_after_save(&mut self, cx: &mut Context<Self>) {
        let Some((resource_id, version)) = self.quick_check_after_save.clone() else {
            return;
        };
        let Some(card) = self.card(&resource_id) else {
            return;
        };
        if card.head.as_ref().map(|(_, number)| *number) != Some(version) {
            return;
        }
        self.quick_check_after_save = None;
        if !self.can_run(cx) || self.selected.as_ref() != Some(&resource_id) {
            return;
        }
        let Some(card) = self.card(&resource_id) else {
            return;
        };
        let (Some(start), Some((runs, _))) = (
            RunChoices::quick_check(card, &Self::harnesses(cx)).start(card),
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

    /// The picker's palette, made on the first draw that shows it (it needs the window).
    pub(super) fn picker_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.is_none() {
            self.picker = Some(cx.new(|cx| CommandState::new(window, cx)));
        }
    }

    pub(super) fn set_picker_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.picker_open != open {
            self.picker_open = open;
            cx.notify();
        }
    }

    /// Opens the try viewer on the selected skill's `comparison`th failing test.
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

    /// Moves the try viewer by `step` tries, staying inside the test's tries.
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

    /// Closes the try viewer and gives focus back to the list.
    pub(super) fn close_try(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if self.viewer.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// Submits `mutation` through the Library's own write path, with the window busy, and reads
    /// the overview again when it lands. A change that fails says so; one asked for while
    /// another is in flight is not sent twice.
    fn submit(&mut self, mutation: LibraryMutation, cx: &mut Context<Self>) {
        let mutation_state = self.library.read(cx).mutation_state().clone();
        if mutation_state.read(cx).is_busy() {
            return;
        }
        let (admission, receiver) = match submit_resource_mutation(&self.library, mutation, cx) {
            Ok(submitted) => submitted,
            Err(error) => {
                self.notice = Some(change_failed(error).into());
                cx.notify();
                return;
            }
        };
        let ticket = mutation_state.update(cx, MutationState::begin);
        cx.spawn(async move |this, cx| {
            let answer = receiver.recv().await;
            let _ = this.update(cx, |view, cx| {
                mutation_state.update(cx, |state, cx| state.finish(ticket, cx));
                if !view.library.read(cx).session().same_library(admission) {
                    return;
                }
                match answer {
                    Ok(LibraryMutationUpdate::Completed { .. }) => {}
                    Ok(LibraryMutationUpdate::Error(error)) => {
                        view.notice = Some(check_failed(&error.to_string()).into());
                    }
                    Err(_) => {
                        view.notice = Some(check_failed("the Library stopped answering").into());
                    }
                }
                view.refresh(cx);
            });
        })
        .detach();
    }

    /// The person ticked `check`, which is off: ask once what each run does and costs before
    /// it is switched on (E11). Before evals are set up there is nothing to say yet, so it goes
    /// on to Set up evals as switching it on does.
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

    /// Turn on in the ask: the automatic run it asked about is switched on.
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

    /// Turns one of the selected skill's checks on or off. Turning on the before-update check
    /// holds the skill's updates until each is tested; turning it off lets them apply again.
    /// Switched on before evals are set up, it shows Set up evals and is written after it saves.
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
        let follows = card.update_waiting.is_some();
        let Some(write) = self.write_checks(resource_id.clone(), checks, cx) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let written = write.await;
            let _ = this.update(cx, |view, cx| {
                if !view.checks_written(written, cx) {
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
                        LibraryMutation::SetUpstreamUpdates {
                            resource_id,
                            updates,
                        },
                        cx,
                    );
                } else if view.checks_writing == 0 {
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

    /// Ends one check write. A failed one says so and reads the overview again, so the checks
    /// show what the Library holds; returns whether it was written.
    fn checks_written(
        &mut self,
        written: Result<(), SupervisorRequestError>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.checks_writing = self.checks_writing.saturating_sub(1);
        match written {
            Ok(()) => true,
            Err(error) => {
                self.notice = Some(check_failed(&error.to_string()).into());
                self.refresh(cx);
                false
            }
        }
    }

    /// Goes back to the baseline: the Library's own Use this version, which pauses a followed
    /// skill's updates.
    pub(super) fn go_back(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self.selected_card() else {
            return;
        };
        let (Some((head, _)), Some((previous, _))) = (card.head.clone(), card.previous.clone())
        else {
            return;
        };
        let mutation = LibraryMutation::RestoreRevision {
            resource_id: card.resource_id.clone(),
            revision_id: previous,
            expected_head_revision_id: head,
        };
        self.submit(mutation, cx);
    }

    /// Keeps the head the check found worse: the skill stops asking until its next version.
    pub(super) fn keep_head(&mut self, cx: &mut Context<Self>) {
        let Some(card) = self.selected_card() else {
            return;
        };
        let resource_id = card.resource_id.clone();
        let mut checks = card.checks.clone();
        checks.kept_revision = card.head.as_ref().map(|(head, _)| head.clone());
        let Some(write) = self.write_checks(resource_id, checks, cx) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let written = write.await;
            let _ = this.update(cx, |view, cx| {
                if view.checks_written(written, cx) && view.checks_writing == 0 {
                    view.refresh(cx);
                }
            });
        })
        .detach();
    }

    /// Applies an update the check found worse, or whose check couldn't finish, as the person
    /// chose.
    pub(super) fn use_update_anyway(&mut self, cx: &mut Context<Self>) {
        if let Some(card) = self.selected_card() {
            let mutation = LibraryMutation::UseSourceVersion {
                resource_id: card.resource_id.clone(),
            };
            self.submit(mutation, cx);
        }
    }

    /// Runs the waiting update's check again after it couldn't finish: the update is held for
    /// its check again, and the check starts as any due check does once that lands.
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
            LibraryMutation::SetUpstreamUpdates {
                resource_id,
                updates: engine::upstream::FollowUpdates::HeldForCheck,
            },
            cx,
        );
    }

    /// Compares the selected skill with `revision` instead of the version before.
    pub(super) fn choose_baseline(
        &mut self,
        resource_id: ResourceId,
        revision: RevisionId,
        cx: &mut Context<Self>,
    ) {
        self.baselines.insert(resource_id, revision);
        self.refresh(cx);
    }

    /// Posts one system notification for a run of `resource_id` that ended while Kitling
    /// wasn't frontmost: "frontend-design: 86, Good." over "Worse than v5.". Clicking it opens
    /// Evals. Where system notifications are unavailable it is a toast in a Kitling window
    /// instead. Returns whether it posted.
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

    /// Asks the run in flight to stop; it ends after killing its current trial.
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

/// Whether two probes found the same harnesses, at the same versions, listing the same
/// models: what the overview's reuse and staleness are decided on.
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
    /// Test hook: shows `overview` as if the current read had answered it, on Set up evals'
    /// models as a read takes them.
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
