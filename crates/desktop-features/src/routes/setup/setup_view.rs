//! The setup page as its own GPUI view over [`SetupRoute`].
//!
//! Setup asks only what applies: which harnesses share the Library, optionally repositories and
//! marketplaces (when at least one harness is detected) and the command-line tool / agent
//! connections (when a harness is chosen and the CLI binary is bundled), then the Library being
//! added and ready. The plugin name stays `kitling` by default and remains editable in Settings.
//! The scan runs from the start, since it only reads; adding waits for the harness choice,
//! because adding a copy delivers it to every enabled harness.

use crate::actions::{ContinueSetup, SkipSetup};
use crate::features::harness_icons::icon as harness_icon;
use crate::features::harness_install::install_link;
use crate::features::library_file::{LibraryFileView, Placement as LibraryFilePlacement};
use crate::routes::library::harness_plugins::QueueSummary;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::settings::plugin_name_settings::{DEFAULT_PLUGIN_NAME, current_name};
use crate::routes::setup::setup_agents_view::SetupAgentsView;
use crate::routes::setup::setup_presenters::{
    adoption_progress_label, adoption_progress_percent, library_size_label, ready_summary_label,
    setup_action_label, try_it_command,
};
use crate::routes::setup::setup_route::{SetupRoute, SetupStep, StepPlan, ToolChoices};
use crate::routes::setup::setup_sources_view::{MovePlugins, SetupSourcesView};
use crate::shell::shell_state::ShellState;
use desktop_app::navigation::Route;
use desktop_app::setup::{SetupAction, SetupAdoptionProgress, SetupState};
use desktop_ui::primitives::button::ClaimActivationKeys as _;
use desktop_ui::primitives::button::{ButtonRole, binding_keystroke, button as app_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::selectable_surface::{SelectableSurface as _, SurfaceFill};
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{Tone, status_line};
use domain::harness::HarnessId;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable as _, FontWeight,
    InteractiveElement as _, ObjectFit, Role, SharedString, Subscription, Task, Window, div, img,
    prelude::*, px,
};
use gpui_base::{Checkbox, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _, h_flex, kbd::Kbd,
    progress::Progress, v_flex,
};

/// The key context Setup's ⌘Return binds in.
pub(crate) const SETUP_CONTEXT: &str = "Setup";

const LOGO_PATH: &str = "brand/kitling-avatar.png";
/// The logo at 128 px, for About (64 pt) and What's new (44 pt): a 2x screen samples it at its
/// own size instead of shrinking the 512 px one each frame.
pub(crate) const SMALL_LOGO_PATH: &str = "brand/kitling-avatar-128.png";
/// Edge of the square the fox art is drawn in, beside the last step's heading.
const FOX_SIZE: f32 = 88.;
/// The widest the steps' content grows in a large window.
pub(crate) const CONTENT_MAX_WIDTH: f32 = 960.;
/// The widest the no-harness install list grows, so each link stays near its harness's name.
const INSTALL_LIST_MAX_WIDTH: f32 = 560.;
const HARNESSES_PLACE: &str = "Settings → Harnesses";
/// The tools step's heading when no AI harness is on this Mac: it says what was found.
pub(crate) const NONE_FOUND_HEADING: &str = "No AI harness on this Mac yet";
/// The line under it: installing later works too, and what Kitling does then.
const NONE_FOUND_DETAIL: &str =
    "Install one now or later and open it once. Kitling finds it and adds your skills.";
/// Continue on the tools step with no harness: Setup goes on without one.
pub(crate) const CONTINUE_WITHOUT_ONE: &str = "Continue without one";
/// The last step's note when no harness gets the Library.
pub(crate) const NO_HARNESS_YET: &str =
    "No AI harness gets your skills yet. Kitling adds them when you install one.";

/// Setup decisions the shell carries out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SetupEvent {
    /// Reopen the Library session and scan again.
    Retry,
    ReturnToLibrary,
    /// The harnesses and plugin name are saved: add what the scan found.
    ChoicesConfirmed,
    /// Open the picker that moves a harness's plugins into Kitling.
    AddPlugins,
    /// Setup opened again is left: back to where it was opened.
    Leave,
}

/// Copy for each question step: the heading and the line under it.
const fn step_copy(step: SetupStep) -> (&'static str, &'static str) {
    match step {
        SetupStep::Tools => (
            "Which AI harnesses should share your Library?",
            "Each one gets the same skills, agents, and commands.",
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

/// Renders Setup from the observed [`SetupRoute`]. It observes the Library session and the
/// harness detection for the tools step.
pub(crate) struct SetupView {
    route: Entity<SetupRoute>,
    library: Entity<LibrarySessionController>,
    agents: Entity<SetupAgentsView>,
    sources: Entity<SetupSourcesView>,
    /// "Import a Library file", for starting from another Mac's Library on a first run.
    library_file: Entity<LibraryFileView>,
    /// Why the last Continue could not save the choices.
    save_error: Option<SharedString>,
    saving: Option<Task<()>>,
    /// The step whose first control last took focus, so a step focuses it only on arrival.
    focused_step: Option<SetupStep>,
    /// The first harness of the harnesses step, focused when the step is shown.
    first_tool_focus: FocusHandle,
    /// The plugin name in use, read from the preferences in the background each time Setup is
    /// shown (Settings may have changed it), so rendering never reads the disk.
    plugin_name: String,
    plugin_name_read: Option<Task<()>>,
    /// The harnesses Kitling works with, from the harness catalog, each with its install page,
    /// as the tools step lists them when none is found. The shell reads the catalog once.
    installable: Vec<(HarnessId, Option<&'static str>)>,
    /// Whether the tools step last found no harness; `None` until detection has landed.
    found_none: Option<bool>,
    /// "Claude Code found", once a harness appears while the step showed none: announced, not
    /// drawn, as the harness's card takes the list's place.
    found_announcement: Option<SharedString>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SetupEvent> for SetupView {}

impl SetupView {
    pub(crate) fn new(
        library: Entity<LibrarySessionController>,
        shell_state: &Entity<ShellState>,
        catalog: &engine::harness_catalog::HarnessCatalog,
        cx: &mut Context<Self>,
    ) -> Self {
        let route = library.read(cx).setup_route().clone();
        let mut subscriptions = vec![
            cx.observe(&route, |_, _, cx| cx.notify()),
            // The steps follow the session's open and status.
            cx.observe(&library, |_, _, cx| cx.notify()),
        ];
        if let Some(supervisor) = cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        {
            let availability = supervisor.harness_availability().clone();
            subscriptions.push(cx.observe(&availability, |view, _, cx| {
                view.notice_found_harnesses(cx);
                cx.notify();
            }));
        }
        // The ready line counts the Library from its status.
        let library_route = library.read(cx).library_route().clone();
        subscriptions.push(cx.observe(&library_route, |_, _, cx| cx.notify()));
        let plugins = library.read(cx).harness_plugins().clone();
        subscriptions.push(cx.observe(&plugins, |_, _, cx| cx.notify()));
        let mut shown = shell_state.read(cx).route() == Route::Setup;
        subscriptions.push(cx.observe(shell_state, move |view, shell_state, cx| {
            let now_shown = shell_state.read(cx).route() == Route::Setup;
            if now_shown && !shown {
                view.read_plugin_name(cx);
            }
            shown = now_shown;
        }));
        let agents = cx.new(|cx| SetupAgentsView::new(route.clone(), cx));
        // Skip Agents automatically if the background CLI check reports it unavailable.
        subscriptions.push(cx.observe(&agents, |view, _, cx| {
            if view.step(cx) == SetupStep::Agents && !view.agents.read(cx).cli_available() {
                let next = view.plan(cx).next(SetupStep::Agents);
                view.set_step(next, cx);
            }
            cx.notify();
        }));
        let sources = cx.new(|cx| SetupSourcesView::new(library.clone(), cx));
        let library_file =
            cx.new(|cx| LibraryFileView::new(library.clone(), LibraryFilePlacement::Setup, cx));
        subscriptions.push(cx.subscribe(&sources, |_, _, _: &MovePlugins, cx| {
            cx.emit(SetupEvent::AddPlugins);
        }));
        let mut view = Self {
            route,
            library,
            agents,
            sources,
            library_file,
            save_error: None,
            saving: None,
            focused_step: None,
            first_tool_focus: cx.focus_handle(),
            plugin_name: DEFAULT_PLUGIN_NAME.to_owned(),
            plugin_name_read: None,
            // The skills-only harnesses wait in Settings › Harnesses: Setup offers the ones
            // Kitling knows in full.
            installable: catalog
                .harnesses
                .iter()
                .filter(|entry| !entry.harness.is_skills_only())
                .map(|entry| (entry.harness, entry.install_url))
                .collect(),
            found_none: None,
            found_announcement: None,
            _subscriptions: subscriptions,
        };
        // Built just before Setup shows, the view reads the name when the route changes.
        if shown {
            view.read_plugin_name(cx);
        }
        view.notice_found_harnesses(cx);
        view
    }

    /// Reads the plugin name in use off the main thread.
    fn read_plugin_name(&mut self, cx: &Context<Self>) {
        let read = cx.background_spawn(async { current_name() });
        self.plugin_name_read = Some(cx.spawn(async move |view, cx| {
            let name = read.await;
            let _ = view.update(cx, |view, cx| {
                if view.plugin_name != name {
                    view.plugin_name = name;
                    cx.notify();
                }
            });
        }));
    }

    fn step(&self, cx: &App) -> SetupStep {
        self.route.read(cx).step()
    }

    /// The steps this run shows: Sources only when at least one harness is detected, and Agents
    /// only when a harness is chosen and the bundled CLI binary is available.
    fn plan(&self, cx: &mut App) -> StepPlan {
        let chosen = self.route.read(cx).chosen_harnesses().map(<[_]>::to_vec);
        let choices = ToolChoices::current(chosen.as_deref(), cx);
        StepPlan {
            sources: !choices.detected.is_empty(),
            agents: !choices.chosen.is_empty() && self.agents.read(cx).cli_available(),
        }
    }

    /// Whether detection has found no AI harness on this Mac. Before its first pass lands it has
    /// found nothing yet, which is not the same; with no supervisor (a test) there is none to
    /// wait for.
    fn finds_none(cx: &mut App) -> bool {
        let landed = cx
            .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
            .is_none_or(|supervisor| {
                supervisor
                    .harness_availability()
                    .read(cx)
                    .detection_landed()
            });
        landed && ToolChoices::current(None, cx).detected.is_empty()
    }

    /// Follows detection: a harness that appears while the tools step found none is announced,
    /// as its card takes the list's place.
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
        if step == SetupStep::Agents {
            self.agents.update(cx, |agents, cx| agents.check(cx));
        }
    }

    /// Whether the sources step's field shows its error.
    #[cfg(test)]
    pub(crate) fn source_field_error(&self, cx: &App) -> bool {
        self.sources.read(cx).field_error()
    }

    /// The sources step's rows, by name.
    #[cfg(test)]
    pub(crate) fn source_names(&self, cx: &App) -> Vec<String> {
        self.sources.read(cx).names()
    }

    /// Whether the harnesses step's first harness holds focus.
    #[cfg(test)]
    pub(crate) fn first_tool_focused(&self, window: &Window) -> bool {
        self.first_tool_focus.is_focused(window)
    }

    /// Continue: the next step, saving the choices on leaving Tools, or the Library
    /// from the last step once it is ready.
    fn advance(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.saving.is_some() {
            return;
        }
        let plan = self.plan(cx);
        let step = self.step(cx);
        match step {
            step if step == plan.saving_step() => self.save_choices(window, cx),
            step @ (SetupStep::Tools | SetupStep::Sources | SetupStep::Agents) => {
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

    /// Leaves Setup opened again.
    fn leave(&mut self, cx: &mut Context<Self>) {
        self.save_error = None;
        cx.emit(SetupEvent::Leave);
    }

    fn back(&self, cx: &mut Context<Self>) {
        if let Some(previous) = self.plan(cx).previous(self.step(cx)) {
            self.set_step(previous, cx);
        }
    }

    /// Saves the chosen harnesses as a confirmed configuration off the main thread; once saved,
    /// adding may start.
    fn save_choices(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.save_error = None;
        cx.notify();
        self.saving = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(saved) = this.update(cx, |this, cx| this.save_harnesses(cx)) else {
                return;
            };
            let result = saved.await;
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
                        let plan = this.plan(cx);
                        this.set_step(plan.next(plan.saving_step()), cx);
                    }
                    Err(error) => {
                        this.save_error =
                            Some(crate::presenters::preference_error_message(&error).into());
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Writes the chosen harnesses as a confirmed configuration. With no harness on this Mac
    /// there is nothing to choose, so the configuration is saved unconfirmed: a harness
    /// installed later is turned on as soon as it is detected, as the step promises.
    fn save_harnesses(
        &self,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), desktop_app::preference_writer::PreferenceError>> {
        let chosen = self.route.read(cx).chosen_harnesses().map(<[_]>::to_vec);
        let choices = ToolChoices::current(chosen.as_deref(), cx);
        let change = desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
            confirmed: !choices.detected.is_empty(),
            enabled_mask: engine::harness_catalog::harnesses_to_mask(choices.chosen),
        };
        desktop_app::preference_writer::change_setup(change, cx)
    }

    fn render_tools(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let chosen = self.route.read(cx).chosen_harnesses().map(<[_]>::to_vec);
        let choices = ToolChoices::current(chosen.as_deref(), cx);
        let finds_none = Self::finds_none(cx);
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
            let line = "Looking for your AI harnesses";
            div()
                .id("setup-no-tools")
                .role(Role::Status)
                .aria_label(line)
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(line)
                .into_any_element()
        } else {
            self.render_tool_cards(&choices, is_dark, cx)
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
            // With no harness there is nothing to change in Settings yet.
            .when(!finds_none, |this| {
                this.child(setup_note(
                    "setup-tools-note",
                    IconName::Info,
                    "",
                    HARNESSES_PLACE,
                    cx,
                ))
            })
            .into_any_element()
    }

    /// The detected harnesses as cards, the chosen ones checked; the first takes focus on
    /// arrival.
    fn render_tool_cards(
        &self,
        choices: &ToolChoices,
        is_dark: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let first_tool_focus = self.first_tool_focus.clone();
        let preselected = choices.chosen.clone();
        div()
            .id("setup-tools")
            .role(Role::Group)
            .aria_label("AI harnesses on this Mac")
            .grid()
            .grid_cols(3)
            .gap_3()
            .children(choices.detected.iter().enumerate().map(|(index, harness)| {
                let harness = *harness;
                let checked = choices.chosen.contains(&harness);
                let name = runtime::harness_catalog::display_name(harness);
                let route = self.route.clone();
                let preselected = preselected.clone();
                Checkbox::new(SharedString::from(format!(
                    "setup-tool-{}",
                    harness.wire_value()
                )))
                .accessibility_label(name)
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
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(name),
                )
                .child(check_mark(checked, cx))
            }))
            .into_any_element()
    }

    /// The harnesses Kitling works with, each with a link to its install page, while none is on
    /// this Mac.
    fn render_install_list(&self, is_dark: bool, cx: &App) -> AnyElement {
        v_flex()
            .id("setup-install-list")
            .test_support()
            .role(Role::List)
            .aria_label("AI harnesses Kitling works with")
            .w_full()
            .max_w(px(INSTALL_LIST_MAX_WIDTH))
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().colors.list)
            .overflow_hidden()
            .children(
                self.installable
                    .iter()
                    .enumerate()
                    .map(|(index, (harness, url))| {
                        let name = runtime::harness_catalog::display_name(*harness);
                        h_flex()
                            .id(("setup-install-row", index))
                            .test_support()
                            .role(Role::ListItem)
                            .aria_label(name)
                            .min_h(px(52.))
                            .px_4()
                            .gap_3()
                            .items_center()
                            .when(index > 0, |row| {
                                row.border_t_1().border_color(cx.theme().border)
                            })
                            .child(mark_tile(harness_icon(*harness, is_dark), cx))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(name),
                            )
                            .children(url.map(|url| install_link("setup", *harness, url)))
                    }),
            )
            .into_any_element()
    }

    /// The sources step; its field takes focus when the step is shown.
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
            _ => step_copy(step),
        };
        let body = match step {
            SetupStep::Tools => self.render_tools(window, cx),
            SetupStep::Sources => self.render_sources(window, cx),
            SetupStep::Agents | SetupStep::Ready => self.agents.clone().into_any_element(),
        };
        v_flex()
            .w_full()
            .child(heading_element(heading, cx))
            .child(
                div()
                    .id("setup-detail")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(detail)
                    .mt_2()
                    .text_color(cx.theme().muted_foreground)
                    .child(detail),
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
            .filter(|_| complete && shared.contains(&HarnessId::ClaudeCode))
            .map(|skill| try_it_command(&self.plugin_name, skill));
        let is_dark = cx.theme().mode.is_dark();
        let try_it = try_it.map(|command| try_it_card(&command, is_dark, cx));
        // Done with no harness sharing the Library: say when it will.
        let no_harness =
            matches!(state, SetupState::Complete | SetupState::Skipped) && shared.is_empty();
        let unmoved = ready_move_line(library.harness_plugins().read(cx).summary());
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
            .children(try_it.map(|card| div().mt_8().child(card)))
            .when(no_harness, |this| {
                this.child(
                    h_flex()
                        .id("setup-no-harness")
                        .test_support()
                        .role(Role::Note)
                        .aria_label(NO_HARNESS_YET)
                        .mt_8()
                        .gap_2()
                        .items_center()
                        .text_color(cx.theme().muted_foreground)
                        .child(gpui_component::Icon::new(IconName::Info).size_4())
                        .child(NO_HARNESS_YET),
                )
            })
            .when_some(unmoved, |this, line| {
                this.child(div().mt_8().child(status_line(
                    "setup-ready-unmoved",
                    line,
                    Tone::Warning,
                    IconName::TriangleAlert,
                    cx,
                )))
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_lines)] // The footer's ways out, by step.
    fn render_footer(
        &self,
        step: SetupStep,
        plan: StepPlan,
        finds_none: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let session = self.route.read(cx).session();
        let awaiting = session.awaiting_choices();
        let primary = session.primary_action();
        let setup_focus = self.route.focus_handle(cx);
        let continue_key = binding_keystroke(&ContinueSetup, SETUP_CONTEXT, cx);
        let os = cx.platform_info().os;
        let (label, enabled) = footer_primary(step, primary, finds_none);
        let retry = step == SetupStep::Ready && primary == Some(SetupAction::Retry);
        let back = plan.previous(step).filter(|_| !retry);
        let exit = footer_exit(step, awaiting, self.route.read(cx).is_rerun());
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
                    .children(exit.map(|exit| {
                        match exit {
                            FooterExit::SetUpLater => app_button("setup-skip", ButtonRole::Neutral)
                                .label("Set up later")
                                .claim_activation_keys(true)
                                .debug_selector(|| "setup-skip".to_owned())
                                .on_click(move |_, window, cx| {
                                    setup_focus.dispatch_action(&SkipSetup, window, cx);
                                }),
                            FooterExit::Cancel | FooterExit::Done => {
                                let (id, label) = if exit == FooterExit::Cancel {
                                    ("setup-cancel", "Cancel")
                                } else {
                                    ("setup-done", "Done")
                                };
                                app_button(id, ButtonRole::Neutral)
                                    .label(label)
                                    .claim_activation_keys(true)
                                    .on_click(cx.listener(|this, _, _, cx| this.leave(cx)))
                            }
                        }
                    }))
                    // With no harness on this Mac there were no harnesses to save.
                    .children(saved_note(step).filter(|_| !finds_none).map(|note| {
                        div()
                            .id("setup-saved-note")
                            .test_support()
                            .role(Role::Label)
                            .aria_label(note)
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(note)
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .when(retry, |this| {
                        this.child(
                            app_button("setup-open-library", ButtonRole::Neutral)
                                .label("Open Library")
                                .claim_activation_keys(true)
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(SetupEvent::ReturnToLibrary);
                                })),
                        )
                    })
                    .children(back.map(|_| {
                        app_button("setup-back", ButtonRole::Neutral)
                            .label("Back")
                            .icon(IconName::ChevronLeft)
                            .claim_activation_keys(true)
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
                        .claim_activation_keys(true)
                        .loading(self.saving.is_some())
                        .disabled(!enabled || self.saving.is_some())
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

/// The ready step's line when a move into Kitling left plugins behind: "2 plugins couldn't
/// move into Kitling. They stay where they were."
fn ready_move_line(summary: Option<&QueueSummary>) -> Option<String> {
    let summary = summary.filter(|summary| summary.moving)?;
    match summary.failed.as_slice() {
        [] => None,
        [one] => Some(format!(
            "{} couldn't move into Kitling. It stays where it was.",
            domain::trust::visible_text(&one.offer.plugin)
        )),
        many => Some(format!(
            "{} plugins couldn't move into Kitling. They stay where they were.",
            many.len()
        )),
    }
}

/// The footer's primary button, label and whether it is on: Ready waits on the session's action.
fn footer_primary(
    step: SetupStep,
    primary: Option<SetupAction>,
    finds_none: bool,
) -> (&'static str, bool) {
    match step {
        SetupStep::Ready => primary.map_or(("Open Library", false), |action| {
            (setup_action_label(action), true)
        }),
        SetupStep::Tools if finds_none => (CONTINUE_WITHOUT_ONE, true),
        _ => ("Continue", true),
    }
}

impl Render for SetupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let step = self.step(cx);
        if !matches!(step, SetupStep::Tools | SetupStep::Sources) {
            self.focused_step = None;
        }
        let setup_focus_handle = self.route.focus_handle(cx);
        let content = if step == SetupStep::Ready {
            self.render_ready(cx)
        } else {
            self.render_question(step, window, cx)
        };
        let plan = self.plan(cx);
        let finds_none = Self::finds_none(cx);
        let footer = self.render_footer(step, plan, finds_none, cx);
        div()
            .id("setup-route")
            .role(Role::Main)
            .aria_label("Set up Kitling")
            .key_context(SETUP_CONTEXT)
            .track_focus(&setup_focus_handle)
            .on_action(cx.listener(|this, _: &ContinueSetup, window, cx| this.advance(window, cx)))
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .size_full()
                    .min_h_0()
                    .max_w(px(CONTENT_MAX_WIDTH + 144.))
                    .px(px(72.))
                    .pt_6()
                    .child(brand_row(cx))
                    .child(step_indicator(step, plan, cx))
                    .child(
                        div()
                            .id("setup-step-content")
                            .test_support()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .pt_8()
                            .pb_6()
                            .child(content),
                    )
                    .child(footer),
            )
            .into_any_element()
    }
}

/// How the footer lets a person leave Setup before its last step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FooterExit {
    /// A first run, while its choices are open: skip Setup for now.
    SetUpLater,
    /// Setup opened again, before its choices are saved: leave with nothing changed.
    Cancel,
    /// Setup opened again, past its saved choices: leave the optional steps.
    Done,
}

/// The footer's way out on `step`, if any. A first run keeps only Set up later; Setup opened
/// again can always be left, saying whether anything was saved yet.
const fn footer_exit(step: SetupStep, awaiting: bool, rerun: bool) -> Option<FooterExit> {
    match step {
        SetupStep::Tools if awaiting => Some(FooterExit::SetUpLater),
        SetupStep::Tools if rerun => Some(FooterExit::Cancel),
        SetupStep::Sources | SetupStep::Agents if rerun => Some(FooterExit::Done),
        _ => None,
    }
}

/// What the steps after the saved choices say beside the footer's way out.
pub(crate) const CHOICES_SAVED: &str = "Your harnesses are saved.";

/// The line on `step` saying the choices are saved: the optional steps come after the step
/// that saves them, so leaving there keeps them (and the way out reads Done, not Cancel).
const fn saved_note(step: SetupStep) -> Option<&'static str> {
    match step {
        SetupStep::Sources | SetupStep::Agents => Some(CHOICES_SAVED),
        SetupStep::Tools | SetupStep::Ready => None,
    }
}

/// The Kitling logo and name at the top of every step.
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

/// The step segments and "2 of 4", announced as one line.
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

fn heading_element(heading: &'static str, cx: &App) -> impl IntoElement {
    div()
        .id("setup-heading")
        .test_support()
        .role(Role::Heading)
        .aria_level(1)
        .aria_label(heading)
        .text_3xl()
        .font_semibold()
        .text_color(cx.theme().foreground)
        .child(heading)
}

/// A harness mark in its rounded tile.
fn mark_tile(mark: AnyElement, cx: &App) -> impl IntoElement {
    div()
        .size(px(36.))
        .flex_none()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .flex()
        .items_center()
        .justify_center()
        .child(mark)
}

/// A tool card's check: filled when chosen, an empty ring otherwise. The card's checkbox role
/// carries the state; this is its visible form.
fn check_mark(checked: bool, cx: &App) -> AnyElement {
    if checked {
        div()
            .size(px(20.))
            .flex_none()
            .rounded_full()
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
            .rounded_full()
            .border_1()
            .border_color(cx.theme().muted_foreground)
            .into_any_element()
    }
}

/// The quiet line under a step: `lead`, then where to change it later.
pub(crate) fn setup_note(
    id: &'static str,
    icon: IconName,
    lead: &'static str,
    place: &'static str,
    cx: &App,
) -> impl IntoElement {
    // One muted line, place and all: a bright "Settings → …" would read as a link.
    let line = if lead.is_empty() {
        format!("Change any time in {place}.")
    } else {
        format!("{lead} Change any time in {place}.")
    };
    let line = SharedString::from(line);
    h_flex()
        .id(id)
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

/// What the status line says, and the AI harnesses it names once the Library is ready.
struct SetupStatus {
    /// The whole line, which is also its accessible name.
    text: String,
    /// The words before the harnesses, shown when `shared` is not empty.
    lead: String,
    /// The AI harnesses sharing the Library, shown by mark and name after `lead`.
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

/// The last step's "Try it" card: the command that runs a Library skill in Claude Code, with
/// the plugin name in the accent.
fn try_it_card(command: &str, is_dark: bool, cx: &App) -> AnyElement {
    let (name, rest) = command.split_once(':').unwrap_or((command, ""));
    ready_card(
        "setup-try-it",
        Some(harness_icon(HarnessId::ClaudeCode, is_dark)),
        cx,
    )
    .test_support()
    .role(Role::Group)
    .aria_label(SharedString::from(format!(
        "Try it in Claude Code: type {command}"
    )))
    .child(
        v_flex()
            .flex_1()
            .min_w_0()
            .gap_0p5()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Try it in Claude Code"),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Type")
                    .child(
                        h_flex()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(div().text_color(cx.theme().primary).child(name.to_owned()))
                            .child(
                                div()
                                    .text_color(cx.theme().foreground)
                                    .child(format!(":{rest}")),
                            ),
                    ),
            ),
    )
    .into_any_element()
}

/// A card on the last step: a harness mark in its tile, then the caller's content.
fn ready_card(id: &'static str, mark: Option<AnyElement>, cx: &App) -> gpui::Stateful<gpui::Div> {
    h_flex()
        .id(id)
        .w_full()
        .gap_3()
        .px_4()
        .py_3()
        .items_center()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .children(mark.map(|mark| mark_tile(mark, cx)))
}

/// The bar while Setup scans or adds, as wide as the step: indeterminate until the first copies
/// are added, then filling in place.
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

/// The last step's heading and the status line that says what Setup is doing.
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

/// Makes the running app use the plugin name just saved, with no restart.
pub(crate) fn apply_plugin_name(name: Option<String>, cx: &mut App) {
    if let Some(supervisor) = cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>() {
        supervisor.handle().set_plugin_name(cx, name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ready step says when a move into Kitling left plugins behind, naming a lone one.
    #[test]
    fn the_ready_step_says_plugins_that_couldnt_move() {
        use crate::routes::discover::discover_presenters::PluginOffer;
        use crate::routes::library::harness_plugins::QueueFailure;
        let failure = |plugin: &str| QueueFailure {
            offer: PluginOffer {
                plugin: plugin.to_owned(),
                repository: "github.com/acme/plugins".to_owned(),
                has: vec![HarnessId::ClaudeCode],
                missing: Vec::new(),
                ids: Vec::new(),
                installed_copy: None,
            },
            line: "Couldn't find this plugin".to_owned(),
        };
        let mut summary = QueueSummary {
            moving: true,
            total: 3,
            failed: vec![failure("release-tools")],
            ..QueueSummary::default()
        };
        assert_eq!(
            ready_move_line(Some(&summary)).as_deref(),
            Some("release-tools couldn't move into Kitling. It stays where it was.")
        );
        summary.failed.push(failure("deslop"));
        assert_eq!(
            ready_move_line(Some(&summary)).as_deref(),
            Some("2 plugins couldn't move into Kitling. They stay where they were.")
        );
        summary.failed.clear();
        assert_eq!(ready_move_line(Some(&summary)), None);
        assert_eq!(ready_move_line(None), None);
    }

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

    /// Past the saved choices the step says they are kept, which is why its way out reads Done.
    #[test]
    fn the_steps_after_saving_say_the_choices_are_saved() {
        use SetupStep::{Agents, Ready, Sources, Tools};
        assert_eq!(saved_note(Sources), Some(CHOICES_SAVED));
        assert_eq!(saved_note(Agents), Some(CHOICES_SAVED));
        for step in [Tools, Ready] {
            assert_eq!(saved_note(step), None, "{step:?}");
        }
        assert_eq!(CHOICES_SAVED, "Your harnesses are saved.");
    }

    /// A first run offers only Set up later, while its choices are open; Setup opened again
    /// offers Cancel before the choices are saved and Done after.
    #[test]
    fn the_footer_exit_follows_the_run_and_the_step() {
        use SetupStep::{Agents, Ready, Sources, Tools};
        for (step, awaiting, rerun, exit) in [
            (Tools, true, false, Some(FooterExit::SetUpLater)),
            (Sources, false, false, None),
            (Agents, false, false, None),
            (Tools, false, true, Some(FooterExit::Cancel)),
            (Sources, false, true, Some(FooterExit::Done)),
            (Agents, false, true, Some(FooterExit::Done)),
            (Ready, false, true, None),
            // Opened again after a skip: Set up later still puts it off.
            (Tools, true, true, Some(FooterExit::SetUpLater)),
        ] {
            assert_eq!(footer_exit(step, awaiting, rerun), exit, "{step:?}");
        }
    }

    #[test]
    fn question_steps_each_ask_one_thing() {
        for step in [SetupStep::Tools, SetupStep::Sources, SetupStep::Agents] {
            let (heading, detail) = step_copy(step);
            assert!(!heading.is_empty() && !detail.is_empty());
        }
    }

    /// The last step's header, as Setup shows it once the Library is ready.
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
