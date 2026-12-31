//! The setup page as its own GPUI view over [`SetupRoute`].
//!
//! Setup asks only what applies: which harnesses share the Library, then, before anything is
//! written, what turning them on will change and which version of a name to use, optionally repositories and
//! marketplaces (when at least one harness is detected) and the command-line tool / agent
//! connections (when a harness is chosen and the CLI binary is bundled), then the Library being
//! added and ready.
//! The scan runs from the start, since it only reads; adding waits for the reviewed choice,
//! because adding a copy delivers it to every enabled harness.

use crate::actions::{ContinueSetup, SkipSetup};
use crate::features::harness_icons::icon as harness_icon;
use crate::features::harness_install::install_link_label;
use crate::features::library_file::{LibraryFileView, Placement as LibraryFilePlacement};
use crate::features::settings_layout::settings_group;
use crate::features::setup_undo::{SetupUndoView, SetupUndoneEvent};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::settings::harness_presenters::SKILLS_ONLY;
use crate::routes::setup::setup_agents_view::SetupAgentsView;
use crate::routes::setup::setup_presenters::{
    TryIt, adoption_progress_label, adoption_progress_percent, library_size_label,
    ready_summary_label, setup_action_label, try_it, unsettled_label,
};
use crate::routes::setup::setup_review_view::SetupReviewView;
use crate::routes::setup::setup_route::{SetupRoute, SetupStep, StepPlan, ToolChoices};
use crate::routes::setup::setup_sources::add_plugins_label;
use crate::routes::setup::setup_sources_view::SetupSourcesView;
use desktop_app::agent_setup::McpClient;
use desktop_app::setup::{SetupAction, SetupAdoptionProgress, SetupState};
use desktop_ui::primitives::button::{
    ButtonRole, binding_keystroke, button as app_button, disclosure_button,
};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::selectable_surface::{SelectableSurface as _, SurfaceFill, focus_band};
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{
    Tone, busy_line, muted_line, plain_status_line, status_line, text_line,
};
use desktop_ui::tokens::PAGE_COMPACT_WIDTH;
use domain::harness::HarnessId;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, ObjectFit, Role, SharedString, Subscription, Task, Window, div, img,
    prelude::*, px,
};
use gpui_base::{Checkbox, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _, button::Button,
    h_flex, kbd::Kbd, progress::Progress, separator::Separator, v_flex,
};

pub(crate) const SETUP_CONTEXT: &str = "Setup";

const LOGO_PATH: &str = "brand/kitling-avatar.png";
/// The logo at 128 px, for About (64 pt) and What's new (44 pt): a 2x screen samples it at its
/// own size instead of shrinking the 512 px one each frame.
pub(crate) const SMALL_LOGO_PATH: &str = "brand/kitling-avatar-128.png";
const FOX_SIZE: f32 = 88.;
pub(crate) const CONTENT_MAX_WIDTH: f32 = 960.;
/// The Tools step's note on a first run, before anything has been chosen.
const NOTHING_CHANGES_YET: &str =
    "You see what will change before Kitling touches any harness folder.";
/// The Tools step's note while no harness is ticked.
pub(crate) const NONE_CHOSEN: &str = "With none chosen, your Library stays in Kitling and nothing \
                                      is added to a harness. Turn one on any time in Settings → \
                                      Harnesses.";
pub(crate) const SET_UP: &str = "Set up";
pub(crate) const NONE_FOUND_HEADING: &str = "No AI harness on this Mac yet";
const NONE_FOUND_DETAIL: &str =
    "Install one and open it once. Kitling will offer to deliver your Library to it.";
/// The harnesses offered first when none is installed; the rest wait behind a disclosure.
const INSTALLABLE_SHOWN: usize = 4;
/// How often the first step looks for harnesses while it shows: someone sent to install one comes
/// back to see it here.
pub(crate) const HARNESS_LOOK: std::time::Duration = std::time::Duration::from_secs(2);
pub(crate) const SKIP_FOR_NOW: &str = "Skip for now";
pub(crate) const CONTINUE_WITHOUT_ONE: &str = "Continue without a harness";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SetupEvent {
    Retry,
    ReturnToLibrary,
    ChoicesConfirmed,
    Leave,
}

const fn step_copy(step: SetupStep) -> (&'static str, &'static str) {
    match step {
        SetupStep::Tools => (
            "Which AI harnesses should share your Library?",
            "Each one gets your skills, and the agents and commands it supports.",
        ),
        SetupStep::Review => (
            "What Setup will do",
            "Nothing has changed yet. Your files stay as they are, and you can undo Setup later.",
        ),
        SetupStep::Sources => (
            "Where do you get your plugins?",
            "Paste any GitHub repository or marketplace: your own, your team’s, or one you follow.",
        ),
        SetupStep::Agents => (
            "Let your AI harnesses ask Kitling",
            "Claude Code and the others can find, use and improve your skills while they work.",
        ),
        SetupStep::Ready => ("", ""),
    }
}

/// Kept while the first step is drawn, which it looks for harnesses for.
struct HarnessLook {
    _looks: Task<()>,
    _activation: Subscription,
}

impl HarnessLook {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let look = |cx: &App| {
            cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>()
                .map_or_else(
                    || Task::ready(()),
                    |supervisor| supervisor.handle().look_for_harnesses(cx),
                )
        };
        Self {
            _looks: cx.spawn(async move |this, cx| {
                loop {
                    // One at a time, however long the folders take to answer.
                    let Ok(looked) = this.update(cx, |_, cx| look(cx)) else {
                        return;
                    };
                    looked.await;
                    cx.background_executor().timer(HARNESS_LOOK).await;
                }
            }),
            _activation: cx.observe_window_activation(window, move |_, window, cx| {
                if window.is_window_active() {
                    look(cx).detach();
                }
            }),
        }
    }
}

pub(crate) struct SetupView {
    route: Entity<SetupRoute>,
    library: Entity<LibrarySessionController>,
    agents: Entity<SetupAgentsView>,
    review: Entity<SetupReviewView>,
    sources: Entity<SetupSourcesView>,
    undo: Entity<SetupUndoView>,
    library_file: Entity<LibraryFileView>,
    save_error: Option<SharedString>,
    saving: Option<Task<()>>,
    focused_step: Option<SetupStep>,
    first_tool_focus: FocusHandle,
    installable: Vec<(HarnessId, Option<&'static str>)>,
    /// Whether every installable harness shows, not only the first few.
    every_installable: bool,
    found_none: Option<bool>,
    found_announcement: Option<SharedString>,
    /// Copies are being written to the harnesses, or some wait.
    delivering: bool,
    delivery_watch: Option<Task<()>>,
    /// The versions chosen in Review that are not in place; `None` until that is known.
    unsettled: Option<Vec<engine::setup::UnsettledChoice>>,
    unsettled_read: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SetupEvent> for SetupView {}

impl SetupView {
    pub(crate) fn new(
        library: Entity<LibrarySessionController>,
        catalog: &engine::harness_catalog::HarnessCatalog,
        cx: &mut Context<Self>,
    ) -> Self {
        let route = library.read(cx).setup_route().clone();
        let mut subscriptions = vec![
            cx.observe(&route, |_, _, cx| cx.notify()),
            cx.observe(&library, |_, _, cx| cx.notify()),
        ];
        if let Some(supervisor) = cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        {
            let availability = supervisor.harness_availability().clone();
            subscriptions.push(cx.observe(&availability, |view, _, cx| {
                view.notice_found_harnesses(cx);
                view.fall_forward(cx);
                view.review_again(cx);
                cx.notify();
            }));
        }
        let library_status = library.read(cx).library_route().read(cx).status().clone();
        subscriptions.push(cx.observe(&library_status, |view, _, cx| {
            // One that waited may be in place now.
            if !view.delivering && view.unsettled.as_ref().is_none_or(|left| !left.is_empty()) {
                view.check_choices(cx);
            }
            cx.notify();
        }));
        let agents = cx.new(|cx| SetupAgentsView::new(route.clone(), cx));
        // Skip Agents automatically if the background CLI check reports it unavailable.
        subscriptions.push(cx.observe(&agents, |view, _, cx| {
            view.fall_forward(cx);
            cx.notify();
        }));
        let sources = cx.new(|cx| SetupSourcesView::new(library.clone(), cx));
        let review = cx.new(|_| SetupReviewView::new(library.clone()));
        subscriptions.push(cx.observe(&review, |_, _, cx| cx.notify()));
        let undo = cx.new(|cx| SetupUndoView::new(library.clone(), cx));
        subscriptions.push(cx.observe(&undo, |_, _, cx| cx.notify()));
        subscriptions.push(cx.subscribe(&undo, |view, _, _: &SetupUndoneEvent, cx| {
            view.route.update(cx, SetupRoute::choose_none);
        }));
        let library_file =
            cx.new(|cx| LibraryFileView::new(library.clone(), LibraryFilePlacement::Setup, cx));
        let mut view = Self {
            route,
            library,
            agents,
            review,
            sources,
            undo,
            library_file,
            save_error: None,
            saving: None,
            focused_step: None,
            first_tool_focus: cx.focus_handle(),
            // Every built-in harness, the skills-only ones marked as such.
            installable: catalog
                .harnesses
                .iter()
                .filter(|entry| entry.harness.is_built_in())
                .map(|entry| (entry.harness, entry.install_url))
                .collect(),
            every_installable: false,
            found_none: None,
            found_announcement: None,
            delivering: false,
            delivery_watch: None,
            unsettled: None,
            unsettled_read: None,
            _subscriptions: subscriptions,
        };
        view.notice_found_harnesses(cx);
        view.fall_forward(cx);
        view.check_choices(cx);
        view
    }

    /// A step that does not apply on this Mac moves on to the next one that does: Agents once
    /// the command-line tool is found missing, or a Setup reopened on Sources or Agents once
    /// detection finds no harness for it.
    fn fall_forward(&self, cx: &mut Context<Self>) {
        let step = self.step(cx);
        // Which harnesses there are is not known yet; without the command-line tool, Agents
        // applies to none of them.
        let waits_for_detection = match step {
            SetupStep::Sources => true,
            SetupStep::Agents => self.agents.read(cx).cli_available(),
            SetupStep::Tools | SetupStep::Review | SetupStep::Ready => false,
        };
        if waits_for_detection && !Self::detection_landed(cx) {
            return;
        }
        let plan = self.plan(cx);
        let applicable = if step == SetupStep::Review && !plan.review {
            // The last chosen harness is gone, so there is a choice to make again.
            SetupStep::Tools
        } else {
            plan.applicable(step)
        };
        if applicable != step {
            self.set_step(applicable, cx);
        }
    }

    /// Follows the delivery Set up started until it ends, so what the steps after it say about the
    /// person's harnesses is true. It counts as over once several looks in a row find nothing:
    /// plugins come in a few at a time, with a delivery after each few.
    fn watch_delivery(&mut self, cx: &Context<Self>) {
        self.delivering = true;
        self.unsettled = None;
        self.unsettled_read = None;
        self.delivery_watch = Some(cx.spawn(async move |this, cx| {
            let mut quiet = 0;
            while quiet < QUIET_LOOKS {
                cx.background_executor().timer(DELIVERY_LOOK).await;
                let Ok(delivering) = this.update(cx, |this, cx| {
                    let library = this.library.read(cx).library_id(cx);
                    cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>()
                        .zip(library)
                        .is_some_and(|(supervisor, library)| {
                            supervisor.handle().is_delivering(&library)
                        })
                }) else {
                    return;
                };
                quiet = if delivering { 0 } else { quiet + 1 };
            }
            let _ = this.update(cx, |this, cx| {
                this.delivering = false;
                this.check_choices(cx);
                cx.notify();
            });
        }));
    }

    /// Finds which versions chosen in Review are not in place. Until it is known, and when it
    /// can't be, nothing says the harnesses are set up.
    fn check_choices(&mut self, cx: &Context<Self>) {
        let library = self.library.read(cx).library_id(cx);
        let Some((supervisor, library)) = cx
            .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
            .zip(library)
        else {
            return;
        };
        let read = supervisor.handle().unsettled_choices(&library, cx);
        self.unsettled_read = Some(cx.spawn(async move |this, cx| {
            let unsettled = read
                .await
                .inspect_err(|error| {
                    tracing::warn!(%error, "couldn't read whether Setup's choices are in place");
                })
                .ok();
            let _ = this.update(cx, |this, cx| {
                if this.unsettled != unsettled {
                    this.unsettled = unsettled;
                    cx.notify();
                }
            });
        }));
    }

    /// What is said of the versions chosen in Review that are not in place.
    fn unsettled_line(&self) -> Option<SharedString> {
        let unsettled = self.unsettled.as_deref().filter(|_| !self.delivering)?;
        let named = |refused: bool| {
            unsettled
                .iter()
                .filter(|choice| choice.refused == refused)
                .map(|choice| choice.slug.as_str())
                .collect::<Vec<_>>()
        };
        unsettled_label(&named(true), &named(false)).map(SharedString::from)
    }

    fn detection_landed(cx: &App) -> bool {
        cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>()
            .is_none_or(|supervisor| {
                supervisor
                    .harness_availability()
                    .read(cx)
                    .detection_landed()
            })
    }

    fn step(&self, cx: &App) -> SetupStep {
        self.route.read(cx).step()
    }

    /// The steps this run shows: Review only when a harness is chosen, Sources only when at least one harness is detected, and Agents
    /// only when a chosen harness can be connected to Kitling's MCP server and the bundled CLI
    /// binary is available.
    fn plan(&self, cx: &mut App) -> StepPlan {
        let chosen = self.route.read(cx).chosen_harnesses().map(<[_]>::to_vec);
        let choices = ToolChoices::current(chosen.as_deref(), cx);
        StepPlan {
            review: !choices.chosen.is_empty(),
            sources: !choices.detected.is_empty(),
            agents: choices
                .chosen
                .iter()
                .any(|harness| McpClient::for_harness(*harness).is_some())
                && self.agents.read(cx).cli_available(),
        }
    }

    fn finds_none(cx: &mut App) -> bool {
        Self::detection_landed(cx) && ToolChoices::current(None, cx).detected.is_empty()
    }

    fn notice_found_harnesses(&mut self, cx: &mut Context<Self>) {
        let detected = ToolChoices::current(None, cx).detected;
        let found_none = Self::finds_none(cx);
        if self.found_none == Some(true) && !detected.is_empty() {
            self.found_announcement = Some(
                format!(
                    "{} found",
                    crate::routes::discover::discover_presenters::harness_names(&detected)
                )
                .into(),
            );
        }
        if found_none || !detected.is_empty() {
            self.found_none = Some(found_none);
        }
    }

    fn set_step(&self, step: SetupStep, cx: &mut Context<Self>) {
        self.route.update(cx, |route, cx| route.set_step(step, cx));
        match step {
            SetupStep::Agents => self.agents.update(cx, |agents, cx| agents.check(cx)),
            SetupStep::Review => {
                let chosen = self.choices(cx).chosen;
                self.review.update(cx, |review, cx| review.load(chosen, cx));
            }
            SetupStep::Ready => self.undo.update(cx, SetupUndoView::check),
            SetupStep::Sources => self.sources.update(cx, SetupSourcesView::arrive),
            SetupStep::Tools => {}
        }
    }

    /// The harnesses found and chosen now.
    fn choices(&self, cx: &mut App) -> ToolChoices {
        let chosen = self.route.read(cx).chosen_harnesses().map(<[_]>::to_vec);
        ToolChoices::current(chosen.as_deref(), cx)
    }

    /// A harness found or gone while Review shows changes what Setup will do, so that is worked
    /// out again: Set up turns on only what it showed.
    fn review_again(&self, cx: &mut Context<Self>) {
        if self.step(cx) != SetupStep::Review || self.saving.is_some() {
            return;
        }
        let chosen = self.choices(cx).chosen;
        self.review.update(cx, |review, cx| {
            if review.chosen() != chosen {
                review.load(chosen, cx);
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn show_review_for_test(&self, cx: &mut Context<Self>) {
        self.review.update(cx, |review, cx| {
            review.show(
                engine::setup::SetupPreview::default(),
                None,
                chrono::Local::now(),
            );
            cx.notify();
        });
    }

    #[cfg(test)]
    pub(crate) fn source_field_error(&self, cx: &App) -> bool {
        self.sources.read(cx).field_error()
    }

    #[cfg(test)]
    pub(crate) fn source_names(&self, cx: &App) -> Vec<String> {
        self.sources.read(cx).names()
    }

    #[cfg(test)]
    pub(crate) fn first_tool_focused(&self, window: &Window) -> bool {
        self.first_tool_focus.is_focused(window)
    }

    /// Whether the step shows what its button agrees to: the harnesses on this Mac, then what
    /// turning them on will change.
    fn knows_what_to_save(&self, cx: &App) -> bool {
        match self.step(cx) {
            SetupStep::Tools => Self::detection_landed(cx),
            SetupStep::Review => self.review.read(cx).is_ready(),
            SetupStep::Sources | SetupStep::Agents | SetupStep::Ready => true,
        }
    }

    pub(crate) fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving.is_some() || !self.knows_what_to_save(cx) {
            return;
        }
        let plan = self.plan(cx);
        let step = self.step(cx);
        if step == SetupStep::Sources {
            self.sources
                .update(cx, |sources, cx| sources.install_every_chosen(window, cx));
        }
        match step {
            step if step == plan.saving_step() => self.save_choices(window, cx),
            step @ (SetupStep::Tools
            | SetupStep::Review
            | SetupStep::Sources
            | SetupStep::Agents) => {
                self.set_step(plan.next(step), cx);
            }
            SetupStep::Ready => {
                if self.route.read(cx).session().primary_action()
                    == Some(SetupAction::ReturnToLibrary)
                {
                    cx.emit(SetupEvent::ReturnToLibrary);
                }
            }
        }
    }

    fn leave(&mut self, cx: &mut Context<Self>) {
        self.save_error = None;
        cx.emit(SetupEvent::Leave);
    }

    fn back(&self, cx: &mut Context<Self>) {
        if let Some(previous) = self.plan(cx).previous(self.step(cx)) {
            self.set_step(previous, cx);
        }
    }

    fn save_choices(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.save_error = None;
        cx.notify();
        // What is chosen as the button is pressed, whatever is found while the answers save.
        let choices = self.choices(cx);
        self.saving = Some(cx.spawn_in(window, async move |this, cx| {
            // The answers are kept before any harness is on, so what they are about is never
            // delivered without them.
            let Ok(answers) = this.update(cx, |this, cx| this.save_answers(cx)) else {
                return;
            };
            let result = if let Err(error) = answers.await {
                tracing::warn!(%error, "couldn't save the versions chosen in Setup");
                Err(COULDNT_SAVE_ANSWERS.into())
            } else {
                let Ok(saved) = this.update(cx, |_, cx| Self::save_harnesses(choices, cx)) else {
                    return;
                };
                saved.await.map_err(|error| {
                    SharedString::from(crate::presenters::preference_error_message(&error))
                })
            };
            let _ = this.update_in(cx, |this, _, cx| {
                this.saving = None;
                match result {
                    Ok(()) => {
                        this.route.update(cx, |route, cx| {
                            route.update_session(
                                desktop_app::setup::SetupSession::confirm_choices,
                                cx,
                            );
                        });
                        cx.emit(SetupEvent::ChoicesConfirmed);
                        this.watch_delivery(cx);
                        let plan = this.plan(cx);
                        this.set_step(plan.next(plan.saving_step()), cx);
                    }
                    Err(error) => {
                        this.save_error = Some(error);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Records the answers even when Review asked nothing, so those of an earlier try that never
    /// finished are not carried out.
    fn save_answers(
        &self,
        cx: &Context<Self>,
    ) -> Task<Result<(), desktop_app::supervisor::SupervisorRequestError>> {
        if self.step(cx) != SetupStep::Review {
            return Task::ready(Ok(()));
        }
        let choices = self.review.read(cx).choices();
        let library = self.library.read(cx).library_id(cx);
        let handle = cx
            .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
            .map(desktop_app::supervisor::ApplicationSupervisor::handle);
        match (library, handle) {
            (Some(library), Some(handle)) => handle.record_setup_choices(&library, choices, cx),
            _ if choices.is_empty() => Task::ready(Ok(())),
            _ => Task::ready(Err(
                desktop_app::supervisor::SupervisorRequestError::NotOpen,
            )),
        }
    }

    fn save_harnesses(
        choices: ToolChoices,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), desktop_app::preference_writer::PreferenceError>> {
        let change = desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
            confirmed: true,
            enabled_mask: engine::harness_catalog::harnesses_to_mask(choices.chosen),
            // Every harness Setup showed as found was offered, ticked or not.
            offered_mask: engine::harness_catalog::harnesses_to_mask(choices.detected),
        };
        desktop_app::preference_writer::change_setup(change, cx)
    }

    fn render_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.route.read(cx).chosen_harnesses().map(<[_]>::to_vec);
        let choices = ToolChoices::current(chosen.as_deref(), cx);
        let finds_none = Self::finds_none(cx);
        window.use_keyed_state("setup-harness-look", cx, HarnessLook::new);
        // Arriving at the step puts focus on the first harness, so Space chooses it at once. It
        // moves once this frame is drawn: the route takes focus as it is shown, and the first
        // harness only tracks its handle from this frame on.
        if !finds_none
            && !choices.detected.is_empty()
            && self.focused_step != Some(SetupStep::Tools)
        {
            self.focused_step = Some(SetupStep::Tools);
            let first = self.first_tool_focus.clone();
            window.defer(cx, move |window, cx| first.focus(window, cx));
        }
        let is_dark = cx.theme().mode.is_dark();
        // Detection follows the harnesses' folders, so one installed now appears here without a
        // rescan: the list gives way to its card.
        let body = if finds_none {
            self.render_install_list(is_dark, cx)
        } else if choices.detected.is_empty() {
            plain_status_line(
                "setup-no-tools",
                "Looking for your AI harnesses",
                Tone::Neutral,
                cx,
            )
            .text_sm()
            .into_any_element()
        } else {
            self.render_tool_cards(&choices, is_dark, window, cx)
        };
        let first_run = !self.route.read(cx).is_rerun();
        let announcement = self
            .found_announcement
            .clone()
            .filter(|_| !choices.detected.is_empty());
        v_flex()
            .relative()
            .gap_4()
            .child(body)
            .children(announcement.map(|line| {
                div()
                    .id("setup-found")
                    .test_support()
                    .role(Role::Status)
                    .child(announce("setup-found", line.clone()))
                    .aria_label(line)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size(px(1.))
            }))
            // Another Mac's Library goes only into a new one, so a rerun does not offer it. It
            // comes before the note, which is about the harnesses, so it is seen before Continue.
            .when(first_run, |this| this.child(self.library_file.clone()))
            // With no harness there is nothing to change yet. On a first run nothing has been
            // chosen, so it says nothing changes until then.
            .when(!finds_none, |this| {
                let note = if choices.chosen.is_empty() && !choices.detected.is_empty() {
                    Some(NONE_CHOSEN)
                } else {
                    first_run.then_some(NOTHING_CHANGES_YET)
                };
                this.children(
                    note.map(|note| note_line("setup-tools-note", IconName::Info, note.into(), cx)),
                )
            })
            .into_any_element()
    }

    fn render_tool_cards(
        &self,
        choices: &ToolChoices,
        is_dark: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let first_tool_focus = self.first_tool_focus.clone();
        let preselected = choices.chosen.clone();
        let cols = if window.viewport_size().width < px(PAGE_COMPACT_WIDTH) {
            2
        } else {
            3
        };
        div()
            .id("setup-tools")
            .role(Role::Group)
            .aria_label("AI harnesses on this Mac")
            .grid()
            .grid_cols(cols)
            .gap_3()
            .children(choices.detected.iter().enumerate().map(|(index, harness)| {
                let harness = *harness;
                let checked = choices.chosen.contains(&harness);
                let name = runtime::harness_catalog::display_name(harness);
                let skills_only = harness.is_skills_only();
                let route = self.route.clone();
                let preselected = preselected.clone();
                Checkbox::new(SharedString::from(format!(
                    "setup-tool-{}",
                    harness.wire_value()
                )))
                .accessibility_label(if skills_only {
                    format!("{name}, {SKILLS_ONLY}")
                } else {
                    name.to_owned()
                })
                .when(index == 0, |this| this.track_focus(&first_tool_focus))
                .checked(checked)
                // The check, not a tint or a bright border, says the card is chosen; the chosen
                // card is raised and the others sit flush.
                .selectable_surface(SurfaceFill::Flush, false, false, cx)
                .when(checked, |this| this.bg(cx.theme().secondary))
                .min_h(px(64.))
                .px_4()
                .flex()
                .items_center()
                .gap_3()
                .on_change(move |_, _, _, cx| {
                    route.update(cx, |route, cx| {
                        route.toggle_harness(harness, &preselected, cx);
                    });
                })
                .child(mark_tile(harness_icon(harness, is_dark), cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name))
                        .when(skills_only, |this| this.child(skills_only_label(cx))),
                )
                .child(check_mark(checked, cx))
            }))
            .into_any_element()
    }

    fn render_install_list(&self, is_dark: bool, cx: &Context<Self>) -> AnyElement {
        let open = self.every_installable;
        let more = self.installable.len().saturating_sub(INSTALLABLE_SHOWN);
        let shown = if open {
            &self.installable[..]
        } else {
            &self.installable[..INSTALLABLE_SHOWN.min(self.installable.len())]
        };
        let rows = shown
            .iter()
            .enumerate()
            .flat_map(|(index, (harness, url))| {
                (index > 0)
                    .then(|| Separator::horizontal().into_any_element())
                    .into_iter()
                    .chain([install_row(*harness, *url, is_dark, cx)])
            });
        v_flex()
            .w_full()
            .max_w(px(INSTALL_LIST_WIDTH))
            .gap_2()
            .items_start()
            .child(
                div()
                    .id("setup-install-list")
                    .test_support()
                    .role(Role::List)
                    .aria_label("AI harnesses Kitling works with")
                    .w_full()
                    .child(settings_group("setup-install-rows").children(rows)),
            )
            .when(more > 0, |this| {
                this.child(
                    disclosure_button(
                        "setup-install-more",
                        if open {
                            "Fewer harnesses".to_owned()
                        } else {
                            format!("{more} more supported harnesses")
                        },
                        open,
                        cx,
                    )
                    .ml_neg_2p5()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.every_installable = !this.every_installable;
                        cx.notify();
                    })),
                )
            })
            .into_any_element()
    }

    fn render_sources(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.focused_step != Some(SetupStep::Sources) {
            self.focused_step = Some(SetupStep::Sources);
            let input = self
                .sources
                .update(cx, |sources, cx| sources.input(window, cx));
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        self.sources.clone().into_any_element()
    }

    fn render_question(
        &mut self,
        step: SetupStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (heading, detail) = match step {
            SetupStep::Tools if Self::finds_none(cx) => (NONE_FOUND_HEADING, NONE_FOUND_DETAIL),
            SetupStep::Review if self.review.read(cx).asks() => {
                (step_copy(step).0, REVIEW_WITH_CHOICES)
            }
            _ => step_copy(step),
        };
        let body = match step {
            SetupStep::Tools => self.render_tools(window, cx),
            SetupStep::Review => self.review.clone().into_any_element(),
            SetupStep::Sources => self.render_sources(window, cx),
            SetupStep::Agents | SetupStep::Ready => self.agents.clone().into_any_element(),
        };
        v_flex()
            .w_full()
            .child(heading_element(heading, cx))
            .child(
                text_line("setup-detail", detail)
                    .mt_2()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(div().mt_8().w_full().child(body))
            .when_some(self.save_error.clone(), |this, error| {
                this.child(div().mt_4().child(status_line(
                    "setup-save-error",
                    error,
                    Tone::Error,
                    IconName::TriangleAlert,
                    cx,
                )))
            })
            .into_any_element()
    }

    fn render_ready(&self, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.route.read(cx).chosen_harnesses().map(<[_]>::to_vec);
        let shared = ToolChoices::current(chosen.as_deref(), cx).chosen;
        let library = self.library.read(cx);
        let count = library
            .library_route()
            .read(cx)
            .model()
            .library_status_read_model
            .as_ref()
            .map(|status| status.resource_count);
        let setup = self.route.read(cx).session();
        let state = setup.state();
        // Found nothing left to add, Setup is done: it waits only for Open Library to say so.
        let state = if state == SetupState::Ready && setup.summary().safe_to_add_count == 0 {
            SetupState::Complete
        } else {
            state
        };
        let count = count
            .unwrap_or_else(|| usize::try_from(setup.summary().found_count).unwrap_or(usize::MAX));
        let status = setup_status(state, setup.adoption_progress(), count, shared.clone());
        let progress = progress_bar(state, setup.adoption_progress());
        let complete = state == SetupState::Complete;
        let try_it = setup
            .sample_skill()
            .filter(|_| complete)
            .and_then(|skill| try_it(&shared, skill));
        let is_dark = cx.theme().mode.is_dark();
        let try_it = try_it.map(|(harness, step)| try_it_card(harness, &step, is_dark, cx));
        // Done with no harness sharing the Library: say when it will.
        let no_harness =
            matches!(state, SetupState::Complete | SetupState::Skipped) && shared.is_empty();
        v_flex()
            .w_full()
            .child(
                h_flex()
                    .gap_5()
                    .items_center()
                    .child(
                        img(LOGO_PATH)
                            .size(px(FOX_SIZE))
                            .flex_none()
                            .rounded(px(16.))
                            .object_fit(ObjectFit::Contain),
                    )
                    .child(SetupHeader {
                        heading: ready_heading(state),
                        status,
                    }),
            )
            .children(progress.map(|bar| div().mt_6().child(bar)))
            .when(complete && self.delivering, |this| {
                this.child(
                    div()
                        .mt_6()
                        .child(busy_line("setup-delivering", DELIVERING_DETAIL, cx)),
                )
            })
            .children(self.unsettled_line().map(|line| {
                div().mt_6().child(
                    h_flex()
                        .id("setup-unsettled")
                        .test_support()
                        .role(Role::Note)
                        .aria_label(line.clone())
                        .gap_2()
                        .items_start()
                        .text_color(cx.theme().muted_foreground)
                        .child(gpui_component::Icon::new(IconName::Info).size_4().mt_0p5())
                        .child(div().flex_1().min_w_0().child(line)),
                )
            }))
            .children(try_it.map(|card| div().mt_8().child(card)))
            .when(no_harness, |this| {
                // Nothing reaches a harness yet; what is added stays in the Library.
                let line = SharedString::from(
                    crate::routes::library::library_presenters::library_only_detail(
                        domain::resource::ResourceKind::Skill,
                    ),
                );
                this.child(
                    h_flex()
                        .id("setup-no-harness")
                        .test_support()
                        .role(Role::Note)
                        .aria_label(line.clone())
                        .mt_8()
                        .gap_2()
                        .items_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(gpui_component::Icon::new(IconName::Info).size_4())
                        .child(line),
                )
            })
            .when(self.undo.read(cx).has_result(), |this| {
                this.child(div().mt_8().w_full().child(self.undo.clone()))
            })
            .into_any_element()
    }

    fn exit_button(&self, exit: FooterExit, cx: &Context<Self>) -> Button {
        let (id, label) = match exit {
            FooterExit::SkipForNow => ("setup-skip", SKIP_FOR_NOW),
            FooterExit::Cancel => ("setup-cancel", "Cancel"),
            FooterExit::Done => ("setup-done", "Done"),
        };
        let setup_focus = self.route.focus_handle(cx);
        app_button(id, ButtonRole::Neutral)
            .label(label)
            .debug_selector(move || id.to_owned())
            .disabled(self.saving.is_some())
            .on_click(cx.listener(move |this, _, window, cx| match exit {
                FooterExit::SkipForNow => setup_focus.dispatch_action(&SkipSetup, window, cx),
                FooterExit::Cancel | FooterExit::Done => this.leave(cx),
            }))
    }

    /// What the steps after saving say of the harnesses: set up only once every version chosen is
    /// in place.
    fn footer_note(&self, step: SetupStep, finds_none: bool, cx: &App) -> Option<AnyElement> {
        // With no harness on this Mac there were no harnesses to save.
        let note = saved_note(step).filter(|_| !finds_none)?;
        if self.delivering {
            return Some(busy_line("setup-saved-note", DELIVERING, cx).into_any_element());
        }
        self.unsettled.as_ref()?;
        let line = self
            .unsettled_line()
            .unwrap_or_else(|| SharedString::from(note));
        Some(muted_line("setup-saved-note", line, cx).into_any_element())
    }

    fn render_footer(
        &self,
        step: SetupStep,
        plan: StepPlan,
        finds_none: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let adding = (step == SetupStep::Sources)
            .then(|| self.sources.read(cx).chosen_plugins())
            .filter(|count| *count > 0);
        let session = self.route.read(cx).session();
        let primary = session.primary_action();
        let continue_key = binding_keystroke(&ContinueSetup, SETUP_CONTEXT, cx);
        let os = cx.platform_info().os;
        let (label, enabled) = footer_primary(step, primary, finds_none || !plan.review);
        let label = adding.map_or_else(
            || SharedString::from(label),
            |count| format!("{} and continue", add_plugins_label(count)).into(),
        );
        let enabled = enabled && self.knows_what_to_save(cx);
        let retry = step == SetupStep::Ready && primary == Some(SetupAction::Retry);
        let back = plan.previous(step).filter(|_| !retry);
        let exit = footer_exit(
            step,
            session.awaiting_choices(),
            self.route.read(cx).is_rerun(),
            finds_none,
        );
        // Undo gives back what is there once every copy is written.
        let undo = (step == SetupStep::Ready && !self.delivering)
            .then(|| SetupUndoView::button(&self.undo, cx))
            .flatten();
        // Nothing leaves the step once its choices are being saved.
        let saving = self.saving.is_some();
        h_flex()
            .id("setup-footer")
            .w_full()
            .pt_5()
            .pb_6()
            .border_t_1()
            .border_color(cx.theme().border)
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .gap_3()
                    .children(exit.map(|exit| self.exit_button(exit, cx)))
                    .children(undo.map(Styled::ml_neg_2p5))
                    .children(self.footer_note(step, finds_none, cx)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .when(retry, |this| {
                        this.child(
                            app_button("setup-open-library", ButtonRole::Neutral)
                                .label("Open Library")
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(SetupEvent::ReturnToLibrary);
                                })),
                        )
                    })
                    .children(back.map(|_| {
                        app_button("setup-back", ButtonRole::Neutral)
                            .label("Back")
                            .disabled(saving)
                            .icon(IconName::ChevronLeft)
                            .on_click(cx.listener(|this, _, _, cx| this.back(cx)))
                    }))
                    .child(
                        app_button(
                            if retry {
                                "setup-primary-retry"
                            } else {
                                "setup-continue"
                            },
                            ButtonRole::Primary,
                        )
                        .label(label)
                        .min_w(px(132.))
                        .loading(saving)
                        .disabled(!enabled || saving)
                        .when_some(continue_key.filter(|_| enabled), |button, keystroke| {
                            button
                                .aria_keyshortcuts(keystroke.unparse(os))
                                .child(Kbd::new(keystroke).appearance(false))
                        })
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if retry {
                                    cx.emit(SetupEvent::Retry);
                                } else {
                                    this.advance(window, cx);
                                }
                            },
                        )),
                    ),
            )
            .into_any_element()
    }
}

fn footer_primary(
    step: SetupStep,
    primary: Option<SetupAction>,
    without_harness: bool,
) -> (&'static str, bool) {
    match step {
        SetupStep::Ready => primary.map_or(("Open Library", false), |action| {
            (setup_action_label(action), true)
        }),
        SetupStep::Tools if without_harness => (CONTINUE_WITHOUT_ONE, true),
        SetupStep::Review => (SET_UP, true),
        _ => ("Continue", true),
    }
}

impl Render for SetupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let step = self.step(cx);
        let setup_focus_handle = self.route.focus_handle(cx);
        if step == SetupStep::Review && self.focused_step != Some(SetupStep::Review) {
            // The harness that had focus is gone; from here Return still sets up.
            self.focused_step = Some(SetupStep::Review);
            let route = setup_focus_handle.clone();
            window.defer(cx, move |window, cx| route.focus(window, cx));
        }
        if matches!(step, SetupStep::Agents | SetupStep::Ready) {
            self.focused_step = None;
        }
        let content = if step == SetupStep::Ready {
            self.render_ready(cx)
        } else {
            self.render_question(step, window, cx)
        };
        let plan = self.plan(cx);
        let finds_none = Self::finds_none(cx);
        let footer = self.render_footer(step, plan, finds_none, cx);
        let pad_x = px(if window.viewport_size().width < px(PAGE_COMPACT_WIDTH) {
            32.
        } else {
            72.
        });
        div()
            .id("setup-route")
            .role(Role::Main)
            .aria_label("Set up Kitling")
            .key_context(SETUP_CONTEXT)
            .track_focus(&setup_focus_handle)
            .on_action(cx.listener(|this, _: &ContinueSetup, window, cx| this.advance(window, cx)))
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .items_center()
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(px(CONTENT_MAX_WIDTH) + pad_x * 2.)
                    .px(pad_x)
                    .pt_6()
                    .child(div().flex_shrink_0().child(brand_row(cx)))
                    .child(div().flex_shrink_0().child(step_indicator(step, plan, cx)))
                    .child(
                        div()
                            .id("setup-step-content")
                            .test_support()
                            // A scroll area, so verification knows what its bottom edge cuts is
                            // reached by scrolling.
                            .role(Role::ScrollView)
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .pt_5()
                            .pb_6()
                            .child(content),
                    )
                    .child(div().flex_shrink_0().w_full().child(footer)),
            )
            .into_any_element()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FooterExit {
    SkipForNow,
    Cancel,
    Done,
}

const fn footer_exit(
    step: SetupStep,
    awaiting: bool,
    rerun: bool,
    finds_none: bool,
) -> Option<FooterExit> {
    match step {
        // With no harness to choose, Continue without a harness is the way on.
        SetupStep::Tools if awaiting && finds_none => None,
        SetupStep::Tools | SetupStep::Review if awaiting => Some(FooterExit::SkipForNow),
        SetupStep::Tools | SetupStep::Review if rerun => Some(FooterExit::Cancel),
        SetupStep::Sources | SetupStep::Agents if rerun => Some(FooterExit::Done),
        _ => None,
    }
}

const INSTALL_LIST_WIDTH: f32 = 520.;

/// A harness not on this Mac: the whole row opens its maker's page.
fn install_row(
    harness: HarnessId,
    url: Option<&'static str>,
    is_dark: bool,
    cx: &App,
) -> AnyElement {
    let name = runtime::harness_catalog::display_name(harness);
    let skills_only = harness.is_skills_only();
    let theme = cx.theme();
    let row = h_flex()
        .w_full()
        .gap_3()
        .child(harness_icon(harness, is_dark))
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(name))
        .when(skills_only, |this| this.child(skills_only_label(cx)))
        .when(url.is_some(), |this| {
            this.child(div().flex_1()).child(
                gpui_component::Icon::new(IconName::ExternalLink)
                    .size_3p5()
                    .text_color(theme.muted_foreground),
            )
        });
    let item = div()
        .id(SharedString::from(format!(
            "setup-install-row-{}",
            harness.wire_value()
        )))
        .test_support()
        .role(Role::ListItem)
        .aria_label(if skills_only {
            format!("{name}, {SKILLS_ONLY}")
        } else {
            name.to_owned()
        })
        .w_full();
    let Some(url) = url else {
        return item.child(row).into_any_element();
    };
    item.child(
        div()
            .id(SharedString::from(format!(
                "setup-install-{}",
                harness.wire_value()
            )))
            .test_support()
            .role(Role::Link)
            .aria_label(install_link_label(name))
            .tab_index(0)
            .mx_neg_2()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .cursor_pointer()
            .hover(|style| style.bg(theme.list_hover))
            .focus_visible(|style| style.shadow(focus_band(cx)))
            .on_click(move |_, _, cx| cx.open_url(url))
            .child(row),
    )
    .into_any_element()
}

const REVIEW_WITH_CHOICES: &str = "Nothing has changed yet. Only the versions you don’t use are \
                                   replaced, and you can undo Setup later.";
const COULDNT_SAVE_ANSWERS: &str = "Couldn’t save the versions you chose. Try again.";
pub(crate) const CHOICES_SAVED: &str = "Your harnesses are set up.";
/// While copies are still being written.
pub(crate) const DELIVERING: &str = "Adding your items to your harnesses";
const DELIVERING_DETAIL: &str =
    "Kitling is still adding your items to your harnesses. You can go on meanwhile.";
const DELIVERY_LOOK: std::time::Duration = std::time::Duration::from_millis(500);
const QUIET_LOOKS: usize = 4;

const fn saved_note(step: SetupStep) -> Option<&'static str> {
    match step {
        SetupStep::Sources | SetupStep::Agents => Some(CHOICES_SAVED),
        SetupStep::Tools | SetupStep::Review | SetupStep::Ready => None,
    }
}

pub(crate) fn brand_row(cx: &App) -> impl IntoElement {
    h_flex()
        .gap_2p5()
        .items_center()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().foreground)
        .child(
            img(LOGO_PATH)
                .size(px(28.))
                .rounded(px(7.))
                .object_fit(ObjectFit::Contain),
        )
        .child("Kitling")
}

fn step_indicator(step: SetupStep, plan: StepPlan, cx: &App) -> impl IntoElement {
    let current = plan.number(step);
    let count = plan.count();
    let label = format!("{current} of {count}");
    h_flex()
        .id("setup-step-indicator")
        .role(Role::Group)
        .aria_label(SharedString::from(format!("Step {label}")))
        .mt_10()
        .gap_1p5()
        .items_center()
        .children((1..=count).map(|number| {
            div()
                .h(px(3.))
                .w(px(if number == current { 40. } else { 28. }))
                .rounded_full()
                .bg(match number.cmp(&current) {
                    std::cmp::Ordering::Equal => cx.theme().foreground,
                    std::cmp::Ordering::Less => cx.theme().muted_foreground,
                    std::cmp::Ordering::Greater => cx.theme().border,
                })
        }))
        .child(
            div()
                .ml_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
}

fn heading_element(title: &'static str, cx: &App) -> impl IntoElement {
    heading("setup-heading", title, 1)
        .text_3xl()
        .font_semibold()
        .text_color(cx.theme().foreground)
}

fn mark_tile(mark: AnyElement, cx: &App) -> impl IntoElement {
    mark_tile_with_bg(mark, cx.theme().background, cx)
}

fn mark_tile_with_bg(mark: AnyElement, bg: gpui::Hsla, cx: &App) -> impl IntoElement {
    div()
        .size(px(36.))
        .flex_none()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .child(mark)
}

/// One mark-tile row shared across Setup's Sources, Agents, and Ready cards: a 36 px framed mark,
/// a title over a detail line, and an optional trailing control.
pub(super) fn setup_item_row(
    id: impl Into<gpui::ElementId>,
    mark: AnyElement,
    tile_bg: gpui::Hsla,
    title: impl IntoElement,
    detail: impl IntoElement,
    action: Option<AnyElement>,
    cx: &App,
) -> gpui::Stateful<gpui::Div> {
    h_flex()
        .id(id)
        .w_full()
        .gap_3()
        .px_4()
        .py_3()
        .items_center()
        .child(mark_tile_with_bg(mark, tile_bg, cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(title)
                .child(detail),
        )
        .children(action)
}

/// Under the name of a harness that gets only Skills, as Settings › Harnesses says it.
fn skills_only_label(cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(SKILLS_ONLY)
}

/// A tool card's check: filled when chosen, an empty ring otherwise. The card's checkbox role
/// carries the state; this is its visible form.
fn check_mark(checked: bool, cx: &App) -> AnyElement {
    if checked {
        div()
            .size(px(20.))
            .flex_none()
            .rounded(px(5.))
            .bg(cx.theme().primary)
            .flex()
            .items_center()
            .justify_center()
            .child(
                gpui_component::Icon::new(IconName::Check)
                    .size_3()
                    .text_color(cx.theme().primary_foreground),
            )
            .into_any_element()
    } else {
        div()
            .size(px(20.))
            .flex_none()
            .rounded(px(5.))
            .border_1()
            .border_color(cx.theme().muted_foreground)
            .into_any_element()
    }
}

pub(crate) fn setup_note(
    id: &'static str,
    icon: IconName,
    lead: &'static str,
    place: &'static str,
    cx: &App,
) -> impl IntoElement {
    // One muted line, place and all: a bright "Settings → …" would read as a link.
    let line = format!("{lead} Change any time in {place}.");
    note_line(id, icon, line.into(), cx)
}

/// One muted note line with its icon, named by its text.
fn note_line(id: &'static str, icon: IconName, line: SharedString, cx: &App) -> impl IntoElement {
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Note)
        .aria_label(line.clone())
        .gap_2()
        .items_center()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(gpui_component::Icon::new(icon).size_4())
        .child(div().flex_1().min_w_0().child(line))
}

const fn ready_heading(state: SetupState) -> &'static str {
    match state {
        SetupState::Error => "Setup needs attention",
        SetupState::Scanning => "Preparing your Library",
        SetupState::Adopting => "Bringing your Library together",
        SetupState::Ready | SetupState::Complete | SetupState::Skipped => "Your Library is ready",
    }
}

struct SetupStatus {
    text: String,
    lead: String,
    shared: Vec<HarnessId>,
}

impl From<String> for SetupStatus {
    fn from(text: String) -> Self {
        Self {
            text,
            lead: String::new(),
            shared: Vec::new(),
        }
    }
}

fn setup_status(
    state: SetupState,
    adoption_progress: Option<SetupAdoptionProgress>,
    count: usize,
    shared: Vec<HarnessId>,
) -> SetupStatus {
    match state {
        SetupState::Scanning => "Finding your skills, agents, and commands"
            .to_owned()
            .into(),
        SetupState::Adopting | SetupState::Ready => adoption_progress
            .map_or_else(
                || "Adding your resources".to_owned(),
                adoption_progress_label,
            )
            .into(),
        SetupState::Error => "Setup couldn’t finish. Try again to continue."
            .to_owned()
            .into(),
        SetupState::Complete | SetupState::Skipped => {
            let names: Vec<&str> = shared
                .iter()
                .map(|harness| runtime::harness_catalog::display_name(*harness))
                .collect();
            SetupStatus {
                text: ready_summary_label(count, &names),
                lead: format!("{}, shared with", library_size_label(count)),
                shared,
            }
        }
    }
}

fn try_it_card(harness: HarnessId, step: &TryIt, is_dark: bool, cx: &App) -> AnyElement {
    let name = runtime::harness_catalog::display_name(harness);
    let (verb, words) = match step {
        TryIt::Type(command) => ("Type", command),
        TryIt::Ask(skill) => ("Ask it to use", skill),
    };
    setup_item_row(
        "setup-try-it",
        harness_icon(harness, is_dark),
        cx.theme().background,
        div()
            .font_weight(FontWeight::MEDIUM)
            .child(format!("Try it in {name}")),
        h_flex()
            .gap_1p5()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(verb)
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().primary)
                    .child(words.clone()),
            ),
        None,
        cx,
    )
    .rounded(cx.theme().radius_lg)
    .border_1()
    .border_color(cx.theme().border)
    .bg(cx.theme().secondary)
    .test_support()
    .role(Role::Group)
    .aria_label(SharedString::from(step.label(harness)))
    .into_any_element()
}

fn progress_bar(
    state: SetupState,
    adoption_progress: Option<SetupAdoptionProgress>,
) -> Option<impl IntoElement> {
    let (percent, label) = match state {
        SetupState::Scanning => (None, "Finding your resources"),
        SetupState::Adopting => (
            adoption_progress.and_then(adoption_progress_percent),
            "Adding your resources",
        ),
        _ => return None,
    };
    Some(
        div()
            .id("setup-progress-bar")
            .test_support()
            .w_full()
            .child(
                Progress::new("setup-progress")
                    .small()
                    .loading(percent.is_none())
                    .value(percent.unwrap_or_default())
                    .accessibility_label(label),
            ),
    )
}

#[derive(IntoElement)]
struct SetupHeader {
    heading: &'static str,
    status: SetupStatus,
}

impl RenderOnce for SetupHeader {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        let SetupStatus { text, lead, shared } = self.status;
        let status = div()
            .id("setup-status")
            .test_support()
            .role(Role::Status)
            .aria_label(SharedString::from(text.clone()))
            .child(announce("setup-status", text.clone()))
            .mt_2()
            .text_color(cx.theme().muted_foreground);
        // Once ready, the harnesses sharing the Library are named with their marks; the row
        // keeps the sentence as its accessible name.
        let status = if shared.is_empty() {
            status.child(text)
        } else {
            status
                .flex()
                .flex_wrap()
                .items_center()
                .gap_x_3()
                .gap_y_1()
                .child(lead)
                .children(shared.into_iter().map(|harness| {
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .text_color(cx.theme().foreground)
                        .child(harness_icon(harness, is_dark))
                        .child(runtime::harness_catalog::display_name(harness))
                }))
        };
        v_flex()
            .min_w_0()
            .child(
                heading("setup-heading", self.heading, 1)
                    .text_3xl()
                    .font_semibold(),
            )
            .child(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn footer_primary_matches_the_step() {
        assert_eq!(
            footer_primary(SetupStep::Tools, None, true),
            (CONTINUE_WITHOUT_ONE, true)
        );
        assert_eq!(
            footer_primary(SetupStep::Tools, None, false),
            ("Continue", true)
        );
        assert_eq!(
            footer_primary(SetupStep::Ready, None, false),
            ("Open Library", false)
        );
        assert_eq!(
            footer_primary(SetupStep::Ready, Some(SetupAction::ReturnToLibrary), false),
            ("Open Library", true)
        );
    }

    #[test]
    fn the_steps_after_saving_say_the_choices_are_saved() {
        use SetupStep::{Agents, Ready, Sources, Tools};
        assert_eq!(saved_note(Sources), Some(CHOICES_SAVED));
        assert_eq!(saved_note(Agents), Some(CHOICES_SAVED));
        for step in [Tools, Ready] {
            assert_eq!(saved_note(step), None, "{step:?}");
        }
    }

    #[test]
    fn the_footer_exit_follows_the_run_and_the_step() {
        use SetupStep::{Agents, Ready, Review, Sources, Tools};
        for (step, awaiting, rerun, exit) in [
            (Tools, true, false, Some(FooterExit::SkipForNow)),
            (Review, true, false, Some(FooterExit::SkipForNow)),
            (Review, false, true, Some(FooterExit::Cancel)),
            (Sources, false, false, None),
            (Agents, false, false, None),
            (Tools, false, true, Some(FooterExit::Cancel)),
            (Sources, false, true, Some(FooterExit::Done)),
            (Agents, false, true, Some(FooterExit::Done)),
            (Ready, false, true, None),
            // Opened again after a skip: Skip for now still puts it off.
            (Tools, true, true, Some(FooterExit::SkipForNow)),
        ] {
            assert_eq!(footer_exit(step, awaiting, rerun, false), exit, "{step:?}");
        }
        // With no harness found, Continue without a harness is the one way on.
        assert_eq!(footer_exit(Tools, true, false, true), None);
    }

    #[test]
    fn question_steps_each_ask_one_thing() {
        for step in [
            SetupStep::Tools,
            SetupStep::Review,
            SetupStep::Sources,
            SetupStep::Agents,
        ] {
            let (heading, detail) = step_copy(step);
            assert!(!heading.is_empty() && !detail.is_empty());
        }
    }

    struct ReadyHeader;

    impl Render for ReadyHeader {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            SetupHeader {
                heading: ready_heading(SetupState::Ready),
                status: setup_status(SetupState::Ready, None, 3, Vec::new()),
            }
        }
    }

    /// A screen reader hears the ready heading's words: a heading is never named by the text
    /// it draws, so it carries them as its name.
    #[gpui::test]
    fn the_ready_heading_is_named_for_screen_readers(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| ReadyHeader);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let heading = desktop_ui::rendered_node(window, "setup-heading");
            assert_eq!(heading.role(), Some(Role::Heading));
            assert_eq!(heading.label(), Some("Your Library is ready"));
        });
    }
}
