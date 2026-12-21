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
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::settings::harness_presenters::SKILLS_ONLY;
use crate::routes::settings::prefix_settings::{Placement as PrefixPlacement, PrefixView};
use crate::routes::setup::setup_agents_view::SetupAgentsView;
use crate::routes::setup::setup_presenters::{
    OldFoldersAction, TryIt, adoption_progress_label, adoption_progress_percent,
    library_size_label, old_folders_lines, ready_summary_label, setup_action_label, try_it,
};
use crate::routes::setup::setup_route::{SetupRoute, SetupStep, StepPlan, ToolChoices};
use crate::routes::setup::setup_sources_view::SetupSourcesView;
use crate::shell::shell_state::ShellState;
use desktop_app::agent_setup::McpClient;
use desktop_app::navigation::Route;
use desktop_app::setup::{SetupAction, SetupAdoptionProgress, SetupState};
use desktop_ui::primitives::button::ClaimActivationKeys as _;
use desktop_ui::primitives::button::{ButtonRole, binding_keystroke, button as app_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::selectable_surface::{SelectableSurface as _, SurfaceFill};
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{Tone, muted_line, plain_status_line, status_line, text_line};
use desktop_ui::tokens::PAGE_COMPACT_WIDTH;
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

pub(crate) const SETUP_CONTEXT: &str = "Setup";

const LOGO_PATH: &str = "brand/kitling-avatar.png";
/// The logo at 128 px, for About (64 pt) and What's new (44 pt): a 2x screen samples it at its
/// own size instead of shrinking the 512 px one each frame.
pub(crate) const SMALL_LOGO_PATH: &str = "brand/kitling-avatar-128.png";
const FOX_SIZE: f32 = 88.;
pub(crate) const CONTENT_MAX_WIDTH: f32 = 960.;
const HARNESSES_PLACE: &str = "Settings → Harnesses";
/// The Tools step's note on a first run, before anything has been chosen.
const NOTHING_CHANGES_YET: &str = "Kitling won’t change any harness folders until you choose.";
pub(crate) const NONE_FOUND_HEADING: &str = "No AI harness on this Mac yet";
const NONE_FOUND_DETAIL: &str =
    "Install one now or later and open it once. Kitling will offer to deliver your Library to it.";
pub(crate) const SKIP_FOR_NOW: &str = "Skip for now";
pub(crate) const CONTINUE_WITHOUT_ONE: &str = "Continue without one";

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

/// The Ready screen's line about the folders from before Kitling.
enum OldFoldersLine {
    None,
    Busy { _change: Task<()> },
    Done(engine::read_models::OldFolders),
}

pub(crate) struct SetupView {
    route: Entity<SetupRoute>,
    library: Entity<LibrarySessionController>,
    agents: Entity<SetupAgentsView>,
    sources: Entity<SetupSourcesView>,
    library_file: Entity<LibraryFileView>,
    save_error: Option<SharedString>,
    saving: Option<Task<()>>,
    focused_step: Option<SetupStep>,
    first_tool_focus: FocusHandle,
    /// Kitling's prefix: one line on the Harnesses step, read again each time Setup is shown
    /// (Settings may have changed it).
    prefix: Entity<PrefixView>,
    /// What moving the folders from before Kitling did, for the Ready screen until Open
    /// Library.
    old_folders: OldFoldersLine,
    /// Setup finished in front of the person since it was last shown: it moves the folders
    /// once.
    finished: bool,
    /// The window shows Setup.
    shown: bool,
    installable: Vec<(HarnessId, Option<&'static str>)>,
    found_none: Option<bool>,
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
            cx.observe(&route, |view, _, cx| {
                view.notice_finished(cx);
                cx.notify();
            }),
            cx.observe(&library, |_, _, cx| cx.notify()),
        ];
        if let Some(supervisor) = cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        {
            let availability = supervisor.harness_availability().clone();
            subscriptions.push(cx.observe(&availability, |view, _, cx| {
                view.notice_found_harnesses(cx);
                view.fall_forward(cx);
                cx.notify();
            }));
        }
        let library_status = library.read(cx).library_route().read(cx).status().clone();
        subscriptions.push(cx.observe(&library_status, |_, _, cx| cx.notify()));
        let shown = shell_state.read(cx).route() == Route::Setup;
        subscriptions.push(cx.observe(shell_state, |view, shell_state, cx| {
            let now_shown = shell_state.read(cx).route() == Route::Setup;
            if now_shown && !view.shown {
                view.prefix.update(cx, PrefixView::reload);
                setup_shown_again(&mut view.finished);
            }
            view.shown = now_shown;
        }));
        let agents = cx.new(|cx| SetupAgentsView::new(route.clone(), cx));
        // Skip Agents automatically if the background CLI check reports it unavailable.
        subscriptions.push(cx.observe(&agents, |view, _, cx| {
            view.fall_forward(cx);
            cx.notify();
        }));
        let sources = cx.new(|cx| SetupSourcesView::new(library.clone(), cx));
        let library_file =
            cx.new(|cx| LibraryFileView::new(library.clone(), LibraryFilePlacement::Setup, cx));
        let prefix = cx.new(|_| PrefixView::new(PrefixPlacement::Setup, None));
        // Reopened on the Ready screen: the folders moved when it first got there.
        let finished = route.read(cx).step() == SetupStep::Ready
            && route.read(cx).session().state() == SetupState::Complete;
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
            prefix,
            old_folders: OldFoldersLine::None,
            finished,
            shown,
            // Every built-in harness, the skills-only ones marked as such.
            installable: catalog
                .harnesses
                .iter()
                .filter(|entry| entry.harness.is_built_in())
                .map(|entry| (entry.harness, entry.install_url))
                .collect(),
            found_none: None,
            found_announcement: None,
            _subscriptions: subscriptions,
        };
        view.notice_found_harnesses(cx);
        view.fall_forward(cx);
        view
    }

    /// A step that does not apply on this Mac moves on to the next one that does: Agents once
    /// the command-line tool is found missing, or a Setup reopened on Sources once detection
    /// finds no harness.
    fn fall_forward(&self, cx: &mut Context<Self>) {
        let step = self.step(cx);
        if step == SetupStep::Sources && !Self::detection_landed(cx) {
            return;
        }
        let applicable = self.plan(cx).applicable(step);
        if applicable != step {
            self.set_step(applicable, cx);
        }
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

    /// Setup just finished: the folders from before Kitling whose name changes move to the
    /// Trash, and the Ready screen says so.
    fn notice_finished(&mut self, cx: &mut Context<Self>) {
        let route = self.route.read(cx);
        let (step, state) = (route.step(), route.session().state());
        if finished_in_setup(&mut self.finished, step, state, self.shown) {
            self.move_old_folders(cx);
        }
    }

    /// Moves the folders from before Kitling to the Trash (Try again too).
    fn move_old_folders(&mut self, cx: &mut Context<Self>) {
        let Some(library) = self.library.read(cx).library_id(cx) else {
            return;
        };
        let Some(supervisor) = cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        else {
            return;
        };
        let change = supervisor.handle().move_old_folders(&library, cx);
        let change = cx.spawn(async move |view, cx| {
            let result = change.await;
            let _ = view.update(cx, |view, cx| {
                view.old_folders = match result {
                    Ok(folders) => OldFoldersLine::Done(folders),
                    Err(error) => {
                        tracing::warn!(%error, "could not move the folders from before Kitling");
                        OldFoldersLine::None
                    }
                };
                cx.notify();
            });
        });
        self.old_folders = OldFoldersLine::Busy { _change: change };
        cx.notify();
    }

    fn step(&self, cx: &App) -> SetupStep {
        self.route.read(cx).step()
    }

    /// The steps this run shows: Sources only when at least one harness is detected, and Agents
    /// only when a chosen harness can be connected to Kitling's MCP server and the bundled CLI
    /// binary is available.
    fn plan(&self, cx: &mut App) -> StepPlan {
        let chosen = self.route.read(cx).chosen_harnesses().map(<[_]>::to_vec);
        let choices = ToolChoices::current(chosen.as_deref(), cx);
        StepPlan {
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
        if step == SetupStep::Agents {
            self.agents.update(cx, |agents, cx| agents.check(cx));
        }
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
                    // The Ready lines stay until Open Library.
                    self.old_folders = OldFoldersLine::None;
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
        // The prefix line says why it can't be saved, and Setup stays here.
        if self.prefix.update(cx, PrefixView::commit).is_err() {
            return;
        }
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

    fn save_harnesses(
        &self,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), desktop_app::preference_writer::PreferenceError>> {
        let chosen = self.route.read(cx).chosen_harnesses().map(<[_]>::to_vec);
        let choices = ToolChoices::current(chosen.as_deref(), cx);
        let change = desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
            confirmed: true,
            enabled_mask: engine::harness_catalog::harnesses_to_mask(choices.chosen),
            // Every harness Setup showed as found was offered, ticked or not.
            offered_mask: engine::harness_catalog::harnesses_to_mask(choices.detected),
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
            // How the person's skills will be named, with Change for the prefix.
            .when(!choices.detected.is_empty(), |this| {
                this.child(self.prefix.clone())
            })
            // Another Mac's Library goes only into a new one, so a rerun does not offer it. It
            // comes before the note, which is about the harnesses, so it is seen before Continue.
            .when(first_run, |this| this.child(self.library_file.clone()))
            // With no harness there is nothing to change yet. On a first run nothing has been
            // chosen, so it says nothing changes until then.
            .when(!finds_none, |this| {
                this.child(if first_run {
                    note_line(
                        "setup-tools-note",
                        IconName::Info,
                        NOTHING_CHANGES_YET.into(),
                        cx,
                    )
                    .into_any_element()
                } else {
                    setup_note("setup-tools-note", IconName::Info, "", HARNESSES_PLACE, cx)
                        .into_any_element()
                })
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

    fn render_install_list(&self, is_dark: bool, cx: &App) -> AnyElement {
        // Two columns, so every built-in fits above the footer without scrolling.
        div()
            .id("setup-install-list")
            .test_support()
            .role(Role::List)
            .aria_label("AI harnesses Kitling works with")
            .w_full()
            .grid()
            .grid_cols(2)
            .gap_1()
            .children(
                self.installable
                    .iter()
                    .enumerate()
                    .map(|(index, (harness, url))| {
                        let name = runtime::harness_catalog::display_name(*harness);
                        let skills_only = harness.is_skills_only();
                        h_flex()
                            .id(("setup-install-row", index))
                            .test_support()
                            .role(Role::ListItem)
                            .aria_label(if skills_only {
                                format!("{name}, {SKILLS_ONLY}")
                            } else {
                                name.to_owned()
                            })
                            .min_h(px(38.))
                            .px_3()
                            .gap_3()
                            .items_center()
                            .rounded(cx.theme().radius_lg)
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().colors.list)
                            .child(mark_tile(harness_icon(*harness, is_dark), cx))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    // Small enough that a skills-only row keeps the height of
                                    // the others.
                                    .text_sm()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(name),
                                    )
                                    .when(skills_only, |this| this.child(skills_only_label(cx))),
                            )
                            .children(url.map(|url| install_link("setup", *harness, url)))
                    }),
            )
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
            .and_then(|skill| try_it(&shared, skill, self.prefix.read(cx).in_use()));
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
            .when(complete, |this| this.children(self.old_folders_lines(cx)))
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
            .into_any_element()
    }

    /// "203 old folders are in the Trash. Show", or "3 folders couldn't move. Try again";
    /// nothing when nothing moved.
    fn old_folders_lines(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let OldFoldersLine::Done(folders) = &self.old_folders else {
            return Vec::new();
        };
        old_folders_lines(folders)
            .into_iter()
            .map(|(id, line, action)| {
                let trashed = folders.trashed.first().map(std::path::PathBuf::from);
                h_flex()
                    .mt_6()
                    .gap_2()
                    .items_center()
                    .child(muted_line(id, line, cx))
                    .child(
                        gpui_component::button::ButtonVariants::link(app_button(
                            SharedString::from(format!("{id}-action")),
                            ButtonRole::Neutral,
                        ))
                        .label(action.label())
                        .on_click(cx.listener(move |this, _, _, cx| match action {
                            // Finder shows the Trash with the first of them selected; Put Back
                            // there returns a folder, and Kitling leaves it where it is.
                            OldFoldersAction::Show => {
                                if let Some(trashed) = &trashed {
                                    cx.reveal_path(trashed);
                                }
                            }
                            OldFoldersAction::TryAgain => this.move_old_folders(cx),
                        })),
                    )
                    .into_any_element()
            })
            .collect()
    }

    #[expect(clippy::too_many_lines, reason = "the footer's ways out, by step")]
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
                            FooterExit::SkipForNow => app_button("setup-skip", ButtonRole::Neutral)
                                .label(SKIP_FOR_NOW)
                                .claim_activation_keys()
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
                                    .claim_activation_keys()
                                    .on_click(cx.listener(|this, _, _, cx| this.leave(cx)))
                            }
                        }
                    }))
                    // With no harness on this Mac there were no harnesses to save.
                    .children(
                        saved_note(step)
                            .filter(|_| !finds_none)
                            .map(|note| muted_line("setup-saved-note", note, cx)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .when(retry, |this| {
                        this.child(
                            app_button("setup-open-library", ButtonRole::Neutral)
                                .label("Open Library")
                                .claim_activation_keys()
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(SetupEvent::ReturnToLibrary);
                                })),
                        )
                    })
                    .children(back.map(|_| {
                        app_button("setup-back", ButtonRole::Neutral)
                            .label("Back")
                            .icon(IconName::ChevronLeft)
                            .claim_activation_keys()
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
                        .claim_activation_keys()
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
                    .when(step == SetupStep::Tools, |this| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .mt_2()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(
                                    "Keep your skills, agents, and commands in one Library across your AI harnesses.",
                                ),
                        )
                    })
                    .child(div().flex_shrink_0().child(step_indicator(step, plan, cx)))
                    .child(
                        div()
                            .id("setup-step-content")
                            .test_support()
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

const fn footer_exit(step: SetupStep, awaiting: bool, rerun: bool) -> Option<FooterExit> {
    match step {
        SetupStep::Tools if awaiting => Some(FooterExit::SkipForNow),
        SetupStep::Tools if rerun => Some(FooterExit::Cancel),
        SetupStep::Sources | SetupStep::Agents if rerun => Some(FooterExit::Done),
        _ => None,
    }
}

pub(crate) const CHOICES_SAVED: &str = "Your harnesses are saved.";

const fn saved_note(step: SetupStep) -> Option<&'static str> {
    match step {
        SetupStep::Sources | SetupStep::Agents => Some(CHOICES_SAVED),
        SetupStep::Tools | SetupStep::Ready => None,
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
    let line = if lead.is_empty() {
        format!("Change any time in {place}.")
    } else {
        format!("{lead} Change any time in {place}.")
    };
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

/// Whether Setup just finished in front of the person (`shown`): the Ready step with nothing
/// left to adopt, the first time since Setup was shown (`finished`). A scan after Setup that
/// adopts a folder found since runs Setup's session to Complete again by itself; that is no
/// finish. Running Setup again finds nothing new to add, so its session stays Complete
/// throughout; reaching Ready is its finish.
fn finished_in_setup(finished: &mut bool, step: SetupStep, state: SetupState, shown: bool) -> bool {
    if !shown || *finished || step != SetupStep::Ready || state != SetupState::Complete {
        return false;
    }
    *finished = true;
    true
}

/// Setup is shown again (Run setup again): finishing it moves the folders again.
const fn setup_shown_again(finished: &mut bool) {
    *finished = false;
}

/// Applies the prefix the user stored (`name`, `None` for the default): Kitling renames its own
/// copies.
pub(crate) fn apply_prefix(name: Option<String>, cx: &mut App) {
    if let Some(supervisor) = cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>() {
        supervisor.handle().set_plugin_name(cx, name);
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
        use SetupStep::{Agents, Ready, Sources, Tools};
        for (step, awaiting, rerun, exit) in [
            (Tools, true, false, Some(FooterExit::SkipForNow)),
            (Sources, false, false, None),
            (Agents, false, false, None),
            (Tools, false, true, Some(FooterExit::Cancel)),
            (Sources, false, true, Some(FooterExit::Done)),
            (Agents, false, true, Some(FooterExit::Done)),
            (Ready, false, true, None),
            // Opened again after a skip: Skip for now still puts it off.
            (Tools, true, true, Some(FooterExit::SkipForNow)),
        ] {
            assert_eq!(footer_exit(step, awaiting, rerun), exit, "{step:?}");
        }
    }

    #[test]
    fn only_finishing_setup_in_front_of_the_person_moves_the_old_folders() {
        use SetupState::{Adopting, Complete, Ready, Scanning};
        let mut done = false;
        let mut finishes = |step, state, shown| finished_in_setup(&mut done, step, state, shown);
        assert!(!finishes(SetupStep::Tools, Scanning, true));
        assert!(!finishes(SetupStep::Tools, Ready, true));
        assert!(
            !finishes(SetupStep::Ready, Adopting, true),
            "the last Continue starts adopting"
        );
        assert!(
            finishes(SetupStep::Ready, Complete, true),
            "the person finished Setup"
        );
        assert!(!finishes(SetupStep::Ready, Complete, true), "once");
        // In the Library, a check adopts a skill folder found since.
        assert!(!finishes(SetupStep::Ready, Ready, false));
        assert!(!finishes(SetupStep::Ready, Adopting, false));
        assert!(
            !finishes(SetupStep::Ready, Complete, false),
            "a later adoption is no finish"
        );
    }

    #[test]
    fn running_setup_again_moves_the_old_folders_when_it_finishes_with_nothing_new() {
        let mut done = true;
        // Run setup again: the session stays Complete, as nothing new is found to add.
        setup_shown_again(&mut done);
        let mut finishes = |step| finished_in_setup(&mut done, step, SetupState::Complete, true);
        assert!(!finishes(SetupStep::Tools), "nothing moves before Continue");
        assert!(!finishes(SetupStep::Sources));
        assert!(
            finishes(SetupStep::Ready),
            "finishing it again moves what it finds"
        );
        assert!(!finishes(SetupStep::Sources), "Back");
        assert!(
            !finishes(SetupStep::Ready),
            "and Continue again moves nothing more"
        );
    }

    #[test]
    fn question_steps_each_ask_one_thing() {
        for step in [SetupStep::Tools, SetupStep::Sources, SetupStep::Agents] {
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
