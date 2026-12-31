//! The primary navigation sidebar: a cached view the uncached shell places.
//!
//! The Library route notifies on every query and page change, and the shell state on every
//! history step, so the sidebar re-renders only when a fact it shows changed.

use crate::features::harness_stack::HarnessAvatarStack;
use crate::features::resource_components::resource_kind_icon;
use crate::features::sidebar::{
    EVALS_ICON_PATH, PROMPTS_ICON_PATH, USAGE_ICON_PATH, attention_dot, sidebar_divided_section,
    sidebar_frame, sidebar_labeled_section, sidebar_menu_item, sidebar_muted_foreground,
    sidebar_section, update_pending_label, waiting_count,
};
use crate::presenters::{CHOOSE_HARNESSES, FINISH_SETUP};
use crate::routes::discover::sources::source_presenters::waiting_label;
use crate::routes::evals::run_strip::{SidebarRun, sidebar_run};
use crate::routes::library::library_collection_view::page_offers_setup;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent, StatusLoad,
};
use crate::routes::settings::account_view::account_needs_attention;
use crate::shell::desktop_render::create_action;
use crate::shell::project_menu::{project_attention, workspace_path_label};
use crate::shell::shell_state::ShellState;
use crate::{
    actions::ChooseProjectFolder, actions::OpenGlobalSearch, actions::ShowAbout,
    actions::ShowAgents, actions::ShowCommands, actions::ShowContexts, actions::ShowDiscover,
    actions::ShowEvals, actions::ShowInstructions, actions::ShowPrompts, actions::ShowSettings,
    actions::ShowSkills, actions::ShowUsage,
};
use desktop_app::account_session::AccountRuntime;
use desktop_app::eval_runs::EvalRuns;
use desktop_app::navigation::Route;
use desktop_app::setup_stage::{SetupStage, SetupStageModel};
use desktop_app::supervisor::{ApplicationSupervisor, HarnessAvailability, LibraryRequestHandle};
use desktop_app::workspace_selection::WorkspaceSelection;
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::{
    ButtonRole, binding_keystroke, button as app_button, sidebar_chrome_button,
    sidebar_icon_button, sidebar_row_icon_button, sidebar_search_button,
};
use desktop_ui::tokens::SIDEBAR_MEASUREMENTS;
use domain::harness::HarnessId;
use domain::resource::ResourceKind;
use gpui::{
    Action, AnyElement, App, Context, Easing, Entity, EventEmitter, FocusHandle, Hsla, IntoElement,
    Render, SharedString, Subscription, Svg, Task, TimedTransformation, Transformation, Window,
    div, prelude::*, px, svg,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, IconNamed as _, Placement, Sizable as _, h_flex,
    sidebar::{Sidebar, SidebarCollapsible, SidebarMenuItem},
};
use gpui_updater::Updater;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PrimarySidebarEvent {
    ShowProject(String),
    OpenAccount,
    /// Settings › Sources, where a source waits for a decision.
    OpenSources,
    OpenHarnesses,
    FinishSetup,
    AddSuggestedProject(PathBuf),
    /// Stop suggesting a repository ("Don't suggest").
    DismissSuggestion(PathBuf),
}

const PROJECTS_LOADING_LABEL: &str = "Loading projects";

#[derive(Clone, Debug, Eq, PartialEq)]
struct SidebarProject {
    id: String,
    name: String,
    attention: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SidebarSuggestion {
    path: PathBuf,
    name: String,
}

/// What the footer's harnesses button says: Finish setup before Setup is confirmed, Library
/// only while no harness is chosen, and otherwise the harnesses delivering now and how many need
/// attention (enabled but no longer found on this Mac).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SidebarHarnesses {
    active: Vec<HarnessId>,
    /// Turned on, but no longer found on this Mac.
    missing: Vec<HarnessId>,
    stage: SetupStage,
}

impl SidebarHarnesses {
    pub(crate) fn from_availability(availability: &HarnessAvailability, stage: SetupStage) -> Self {
        Self {
            active: availability
                .read_model()
                .harnesses
                .iter()
                .filter(|state| state.active)
                .map(|state| state.harness)
                .collect(),
            missing: availability.missing().collect(),
            stage,
        }
    }

    /// While delivering, a harness turned on but missing from this Mac.
    pub(crate) fn needs_attention(&self) -> bool {
        self.stage == SetupStage::Delivering && !self.missing.is_empty()
    }

    /// "2 harnesses", and how many are missing in words, so the warning glyph beside it never
    /// says it alone; before that, where Setup is.
    pub(crate) fn label(&self) -> SharedString {
        match self.stage {
            SetupStage::NotSetUp => return FINISH_SETUP.into(),
            SetupStage::LibraryOnly => return CHOOSE_HARNESSES.into(),
            SetupStage::Delivering => {}
        }
        let count = match self.active.len() {
            0 => "No harnesses".to_owned(),
            1 => "1 harness".to_owned(),
            count => format!("{count} harnesses"),
        };
        if self.missing.is_empty() {
            count.into()
        } else {
            format!("{count}, {} missing", self.missing.len()).into()
        }
    }

    /// What fits beside the marks: how many are missing leaves how many deliver to the name.
    pub(crate) fn shown_label(&self) -> SharedString {
        if self.needs_attention() {
            format!("{} missing", self.missing.len()).into()
        } else {
            self.label()
        }
    }

    /// What is wrong, by name, and where to fix it.
    pub(crate) fn tooltip(&self) -> SharedString {
        let names: Vec<&str> = self
            .missing
            .iter()
            .map(|harness| runtime::harness_catalog::display_name(*harness))
            .collect();
        if self.stage == SetupStage::NotSetUp {
            return FINISH_SETUP_TOOLTIP.into();
        }
        match names.as_slice() {
            [] => HARNESSES_TOOLTIP.into(),
            [name] => {
                format!("{name} is turned on but isn’t on this Mac. Open Harnesses to turn it off.")
                    .into()
            }
            names => format!(
                "{} are turned on but aren’t on this Mac. Open Harnesses to turn them off.",
                crate::presenters::join_names(names)
            )
            .into(),
        }
    }

    /// The button's name: the label, then what needs attention and where to fix it.
    pub(crate) fn accessible_label(&self) -> SharedString {
        if self.needs_attention() {
            format!("{}. {}", self.label(), self.tooltip()).into()
        } else {
            self.label()
        }
    }
}

pub(crate) struct PrimarySidebarView {
    shell_state: Entity<ShellState>,
    account_runtime: Entity<AccountRuntime>,
    updater: Entity<Updater>,
    workspace: WorkspaceSelection,
    projects: Vec<SidebarProject>,
    /// The Library's status is on its way, so its Projects are not known.
    projects_loading: bool,
    suggestions: Vec<SidebarSuggestion>,
    harnesses: SidebarHarnesses,
    library: Entity<LibrarySessionController>,
    page_offers_setup: bool,
    setup_stage: Entity<SetupStageModel>,
    eval_runs: Option<(Entity<EvalRuns>, Subscription)>,
    /// Keeps the time left of a going run current; held only while a run goes.
    run_time_tick: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PrimarySidebarEvent> for PrimarySidebarView {}

fn account_attention(account: &Entity<AccountRuntime>, cx: &App) -> bool {
    let account = account.read(cx);
    account_needs_attention(
        &account.state(),
        account.session_expired(),
        account.auth_error().is_some(),
    )
}

impl PrimarySidebarView {
    pub(crate) fn new(
        shell_state: Entity<ShellState>,
        library_route: &Entity<LibraryRoute>,
        library: &Entity<LibrarySessionController>,
        account_runtime: Entity<AccountRuntime>,
        updater: Entity<Updater>,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = shell_state.read(cx);
        let mut shown = (state.route(), state.sidebar_collapsed());
        // The Help icon shows only whether an update waits, not the download's progress.
        let mut pending = update_pending_label(updater.read(cx).status());
        let setup_route = library.read(cx).setup_route().clone();
        let sources = library.read(cx).sources().clone();
        let mut sources_waiting = sources.read(cx).waiting();
        let mut subscriptions = vec![
            cx.observe(&shell_state, move |this: &mut Self, state, cx| {
                let state = state.read(cx);
                let current = (state.route(), state.sidebar_collapsed());
                if current != shown {
                    shown = current;
                    this.page_offers_setup = this.reads_page_offers_setup(cx);
                    cx.notify();
                }
            }),
            cx.observe(library_route, |this, route, cx| {
                this.follow_page_setup(cx);
                this.follow_projects_loading(cx);
                if this.read_library_facts(route.read(cx)) {
                    cx.notify();
                }
            }),
            // An empty page also waits for the open, the first scan and any failure to settle.
            cx.observe(library, |this, _, cx| {
                this.follow_page_setup(cx);
                this.follow_projects_loading(cx);
            }),
            cx.observe(&setup_route, |this, _, cx| this.follow_page_setup(cx)),
            cx.observe(&account_runtime, {
                let mut attention = account_attention(&account_runtime, cx);
                move |_, account, cx| {
                    let current = account_attention(&account, cx);
                    if current != attention {
                        attention = current;
                        cx.notify();
                    }
                }
            }),
            cx.observe(&sources, move |_, sources, cx| {
                let current = sources.read(cx).waiting();
                if current != sources_waiting {
                    sources_waiting = current;
                    cx.notify();
                }
            }),
            cx.observe(&updater, move |_, updater, cx| {
                let current = update_pending_label(updater.read(cx).status());
                if current != pending {
                    pending = current;
                    cx.notify();
                }
            }),
            cx.subscribe(library, |this, _, event, cx| match event {
                LibrarySessionEvent::Attached(handle) => this.follow_eval_runs(handle, cx),
                LibrarySessionEvent::Detached => {
                    this.eval_runs = None;
                    this.run_time_tick = None;
                    cx.notify();
                }
                _ => {}
            }),
        ];
        let setup_stage = SetupStageModel::get(cx);
        let harnesses = Self::read_harnesses(&setup_stage, cx);
        subscriptions.push(cx.observe(&setup_stage, |this, _, cx| this.follow_harnesses(cx)));
        if let Some(availability) = cx
            .try_global::<ApplicationSupervisor>()
            .map(|supervisor| supervisor.harness_availability().clone())
        {
            subscriptions.push(cx.observe(&availability, |this, _, cx| {
                this.follow_harnesses(cx);
            }));
        }
        let mut this = Self {
            shell_state,
            account_runtime,
            updater,
            workspace: WorkspaceSelection::default(),
            projects: Vec::new(),
            projects_loading: library.read(cx).status_load(cx) == StatusLoad::Loading,
            suggestions: Vec::new(),
            harnesses,
            library: library.clone(),
            page_offers_setup: false,
            setup_stage,
            eval_runs: None,
            run_time_tick: None,
            _subscriptions: subscriptions,
        };
        this.read_library_facts(library_route.read(cx));
        this.page_offers_setup = this.reads_page_offers_setup(cx);
        if let Some(handle) = library.read(cx).request_handle(cx) {
            this.follow_eval_runs(&handle, cx);
        }
        this
    }

    fn follow_eval_runs(&mut self, handle: &LibraryRequestHandle, cx: &mut Context<Self>) {
        self.show_eval_runs(EvalRuns::for_library(handle, cx), cx);
    }

    pub(crate) fn show_eval_runs(&mut self, runs: Entity<EvalRuns>, cx: &mut Context<Self>) {
        let observed = cx.observe(&runs, |this, _, cx| {
            this.follow_run_time(cx);
            this.notify_run_progress(cx);
        });
        self.eval_runs = Some((runs, observed));
        self.follow_run_time(cx);
        cx.notify();
    }

    /// On `Route::Evals` the run progress shows on the page strip, not the sidebar.
    fn notify_run_progress(&self, cx: &mut Context<Self>) {
        if self.shell_state.read(cx).route() != Route::Evals {
            cx.notify();
        }
    }

    fn follow_run_time(&mut self, cx: &Context<Self>) {
        let going = self
            .eval_runs
            .as_ref()
            .is_some_and(|(runs, _)| runs.read(cx).current().is_some());
        if going == self.run_time_tick.is_some() {
            return;
        }
        self.run_time_tick = going.then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(RUN_TIME_TICK).await;
                    if this
                        .update(cx, |this, cx| this.notify_run_progress(cx))
                        .is_err()
                    {
                        return;
                    }
                }
            })
        });
    }

    fn follow_projects_loading(&mut self, cx: &mut Context<Self>) {
        let loading = self.library.read(cx).status_load(cx) == StatusLoad::Loading;
        if self.projects_loading != loading {
            self.projects_loading = loading;
            cx.notify();
        }
    }

    fn read_library_facts(&mut self, route: &LibraryRoute) -> bool {
        let model = route.model();
        let status = model.library_status_read_model.as_deref();
        let projects = model
            .projects
            .iter()
            .map(|project| SidebarProject {
                id: project.id.clone(),
                name: project.name.clone(),
                attention: status
                    .and_then(|status| status.projects.iter().find(|item| item.id == project.id))
                    .and_then(|summary| {
                        if route.is_auto_trusting_project(&project.id) {
                            let mut shown = summary.clone();
                            shown.needs_trust = false;
                            project_attention(&shown)
                        } else {
                            project_attention(summary)
                        }
                    }),
            })
            .collect::<Vec<_>>();
        let suggestions = model
            .project_suggestions
            .iter()
            .map(|suggestion| SidebarSuggestion {
                path: suggestion.path.clone(),
                name: suggestion.name.clone(),
            })
            .collect::<Vec<_>>();
        if self.workspace == model.workspace_selection
            && self.projects == projects
            && self.suggestions == suggestions
        {
            return false;
        }
        self.workspace = model.workspace_selection.clone();
        self.projects = projects;
        self.suggestions = suggestions;
        true
    }

    /// The Projects, any suggested repository inline as a quiet row, and Add project.
    fn render_projects(
        &self,
        route: Route,
        root_focus: &FocusHandle,
        cx: &Context<Self>,
    ) -> Vec<SidebarMenuItem> {
        let mut items = self
            .projects
            .iter()
            .map(|project| {
                let active = route == Route::Project
                    && matches!(&self.workspace, WorkspaceSelection::Project(id) if *id == project.id);
                let label = project.attention.as_deref().map_or_else(
                    || SharedString::from(project.name.clone()),
                    |attention| SharedString::from(format!("{}, {attention}", project.name)),
                );
                let sidebar = cx.weak_entity();
                let id = project.id.clone();
                sidebar_menu_item(project.name.clone(), active, cx)
                    .id(keyed_id("primary-nav-project", project.id.clone()))
                    .icon(Icon::new(IconName::FolderClosed))
                    .accessibility_label(label)
                    .when(project.attention.is_some(), |item| {
                        item.suffix(|_, cx| attention_dot(cx.theme().warning))
                    })
                    .on_click(move |_, _, cx| {
                        let _ = sidebar.update(cx, |_, cx| {
                            cx.emit(PrimarySidebarEvent::ShowProject(id.clone()));
                        });
                    })
            })
            .collect::<Vec<_>>();
        if self.projects_loading && self.projects.is_empty() {
            items.push(
                sidebar_menu_item(PROJECTS_LOADING_LABEL, false, cx)
                    .id("primary-nav-projects-loading")
                    .label_style(
                        gpui::StyleRefinement::default().text_color(sidebar_muted_foreground(cx)),
                    )
                    .disable(true),
            );
        }
        items.extend(self.render_suggestions(cx));
        items.push(Self::render_add_project(root_focus, cx));
        items
    }

    fn render_add_project(root_focus: &FocusHandle, cx: &gpui::App) -> SidebarMenuItem {
        let focus = root_focus.clone();
        let muted = sidebar_muted_foreground(cx);
        sidebar_menu_item(ADD_PROJECT_SIDEBAR_LABEL, false, cx)
            .id("primary-nav-add-project")
            .icon(Icon::new(IconName::Plus).text_color(muted))
            .label_style(gpui::StyleRefinement::default().text_color(muted))
            .on_click(move |_, window, cx| {
                focus.dispatch_action(&ChooseProjectFolder, window, cx);
            })
    }

    /// A repository your agents used recently, as a muted Project row with Add and a dismiss
    /// control. The row adds it too.
    fn render_suggestions(&self, cx: &Context<Self>) -> Vec<SidebarMenuItem> {
        let home = crate::routes::resources::resource_presenters::display_home(cx);
        self.suggestions
            .iter()
            .map(|suggestion| {
                let key = suggestion.path.to_string_lossy().into_owned();
                let labels = suggestion_labels(suggestion, home.as_deref());
                let add = {
                    let sidebar = cx.weak_entity();
                    let path = suggestion.path.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
                        let _ = sidebar.update(cx, |_, cx| {
                            cx.emit(PrimarySidebarEvent::AddSuggestedProject(path.clone()));
                        });
                    }
                };
                let sidebar = cx.weak_entity();
                let path = suggestion.path.clone();
                let dismiss_label = labels.dismiss.clone();
                let dismiss_tooltip = labels.dismiss_tooltip.clone();
                let muted = sidebar_muted_foreground(cx);
                sidebar_menu_item(suggestion.name.clone(), false, cx)
                    .id(keyed_id("primary-nav-suggested-project", key.clone()))
                    // Match the 8px trailing glyph rail of attention dots while giving the
                    // 20×20px button 4px breathing room inside the 28px row pill.
                    .pr_1()
                    .icon(Icon::new(IconName::FolderClosed).text_color(muted))
                    .label_style(gpui::StyleRefinement::default().text_color(muted))
                    .accessibility_label(labels.add)
                    .on_click(add)
                    .suffix(move |_, cx| {
                        let sidebar = sidebar.clone();
                        let path = path.clone();
                        h_flex()
                            .gap_0p5()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(sidebar_muted_foreground(cx))
                                    .child(SUGGESTED_ADD),
                            )
                            .child(
                                sidebar_row_icon_button(
                                    keyed_id("primary-nav-dismiss-suggestion", key.clone()),
                                    dismiss_label.clone(),
                                    Icon::new(IconName::Close),
                                    cx,
                                )
                                .tooltip(dismiss_tooltip.clone())
                                .tooltip_placement(Placement::Right)
                                .on_click(move |_, _, cx| {
                                    // The row behind adds the Project; this control only
                                    // dismisses.
                                    cx.stop_propagation();
                                    let _ = sidebar.update(cx, |_, cx| {
                                        cx.emit(PrimarySidebarEvent::DismissSuggestion(
                                            path.clone(),
                                        ));
                                    });
                                }),
                            )
                    })
            })
            .collect()
    }

    fn render_route_item(
        active: bool,
        label: &'static str,
        id: &'static str,
        icon: Icon,
        show: impl Action,
        root_focus: FocusHandle,
        cx: &gpui::App,
    ) -> SidebarMenuItem {
        sidebar_menu_item(label, active, cx)
            .id(id)
            .icon(icon)
            .on_click(move |_, window, cx| root_focus.dispatch_action(&show, window, cx))
    }

    /// Quick open and New, directly below the window's chrome: they reach anything from any
    /// page, so they sit above the pages.
    fn render_utility_row(root_focus: &FocusHandle, cx: &gpui::App) -> impl IntoElement {
        let search_focus = root_focus.clone();
        h_flex()
            .id("primary-sidebar-utility-row")
            .w_full()
            .gap_1()
            .items_center()
            .child(
                sidebar_search_button(
                    "primary-nav-quick-open",
                    QUICK_OPEN_LABEL,
                    binding_keystroke(&OpenGlobalSearch, "Kitling", cx),
                    cx,
                )
                .flex_1()
                .min_w_0()
                .on_click(move |_, window, cx| {
                    search_focus.dispatch_action(&OpenGlobalSearch, window, cx);
                }),
            )
            .child(create_action("primary-nav-new", root_focus.clone(), cx))
    }

    fn read_harnesses(setup_stage: &Entity<SetupStageModel>, cx: &App) -> SidebarHarnesses {
        let stage = setup_stage.read(cx).stage();
        cx.try_global::<ApplicationSupervisor>().map_or_else(
            || SidebarHarnesses {
                active: Vec::new(),
                missing: Vec::new(),
                stage,
            },
            |supervisor| {
                SidebarHarnesses::from_availability(
                    supervisor.harness_availability().read(cx),
                    stage,
                )
            },
        )
    }

    fn follow_harnesses(&mut self, cx: &mut Context<Self>) {
        let current = Self::read_harnesses(&self.setup_stage, cx);
        if current != self.harnesses {
            self.harnesses = current;
            self.page_offers_setup = self.reads_page_offers_setup(cx);
            cx.notify();
        }
    }

    fn follow_page_setup(&mut self, cx: &mut Context<Self>) {
        let offers_setup = self.reads_page_offers_setup(cx);
        if self.page_offers_setup != offers_setup {
            self.page_offers_setup = offers_setup;
            cx.notify();
        }
    }

    /// Whether the open page's own main button is the one the footer would show, so the footer
    /// leaves it out.
    fn reads_page_offers_setup(&self, cx: &App) -> bool {
        let stage = self.harnesses.stage;
        if stage == SetupStage::Delivering {
            return false;
        }
        match self.shell_state.read(cx).route() {
            Route::Usage | Route::Evals | Route::Instructions => true,
            Route::Skills | Route::Agents | Route::Commands | Route::Project => {
                let library = self.library.read(cx);
                !library.startup_in_progress(cx)
                    && library.library_data_error_kind(cx).is_none()
                    && page_offers_setup(library.library_route().read(cx), stage, cx)
            }
            _ => false,
        }
    }

    /// The harnesses your Library is delivered to, as a compact stack and count that opens
    /// Settings › Harnesses. A warning glyph joins it, and its name says why, while a harness
    /// needs attention. Before Setup is confirmed it is a Finish setup button instead, and
    /// while no harness is chosen it says Choose harnesses.
    fn render_harnesses_button(&self, background: Hsla, cx: &Context<Self>) -> AnyElement {
        let harnesses = &self.harnesses;
        let sidebar = cx.weak_entity();
        if harnesses.stage == SetupStage::NotSetUp {
            // A filled neutral button, so it reads as something to do, not as a status.
            return app_button("primary-nav-finish-setup", ButtonRole::Neutral)
                .min_w_0()
                .flex_shrink(1.)
                .accessibility_label(harnesses.accessible_label())
                .tooltip(harnesses.tooltip())
                .child(div().min_w_0().truncate().child(harnesses.label()))
                .on_click(move |_, _, cx| {
                    let _ = sidebar.update(cx, |_, cx| cx.emit(PrimarySidebarEvent::FinishSetup));
                })
                .into_any_element();
        }
        let attention = harnesses.needs_attention();
        sidebar_chrome_button("primary-nav-harnesses", cx)
            .min_w_0()
            .flex_shrink(1.)
            .accessibility_label(harnesses.accessible_label())
            .tooltip(harnesses.tooltip())
            .when(!harnesses.active.is_empty(), |button| {
                button.child(
                    HarnessAvatarStack::new(
                        "primary-nav-harness-stack",
                        Arc::<[HarnessId]>::from(harnesses.active.as_slice()),
                    )
                    .limit(FOOTER_MARKS)
                    .without_overflow_count()
                    .small()
                    .cutout(background),
                )
            })
            .child(
                div()
                    .id("primary-nav-harnesses-label")
                    .test_support()
                    .min_w_0()
                    .truncate()
                    .text_color(sidebar_muted_foreground(cx))
                    .child(harnesses.shown_label()),
            )
            .when(attention, |button| {
                button.child(
                    Icon::new(IconName::TriangleAlert)
                        .xsmall()
                        .text_color(cx.theme().warning),
                )
            })
            .on_click(move |_, _, cx| {
                let _ = sidebar.update(cx, |_, cx| cx.emit(PrimarySidebarEvent::OpenHarnesses));
            })
            .into_any_element()
    }

    fn render_footer(
        &self,
        background: Hsla,
        root_focus: &FocusHandle,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        h_flex()
            .id("primary-sidebar-footer")
            .w_full()
            .items_center()
            // No gaps: the buttons' own padding spaces them, and "Choose harnesses" needs the room.
            .when(!self.page_offers_setup, |this| {
                this.child(self.render_harnesses_button(background, cx))
            })
            .child(
                h_flex()
                    .flex_none()
                    .ml_auto()
                    .child(self.render_settings_button(root_focus.clone(), cx))
                    .child(self.render_help_button(root_focus.clone(), cx)),
            )
    }

    /// Settings, as an icon in the footer. While the account needs attention it carries a dot
    /// and opens on the Account page, where the account says what to do; while sources wait for a
    /// decision it carries their count and opens on Sources; otherwise it opens Settings as ⌘,
    /// does.
    fn render_settings_button(&self, root_focus: FocusHandle, cx: &Context<Self>) -> AnyElement {
        let needs_attention = account_attention(&self.account_runtime, cx);
        let waiting = self.library.read(cx).sources().read(cx).waiting();
        let sidebar = cx.weak_entity();
        let label = std::iter::once("Settings".to_owned())
            .chain(needs_attention.then(|| "account needs attention".to_owned()))
            .chain(waiting_label(waiting))
            .collect::<Vec<_>>()
            .join(", ");
        let button = sidebar_icon_button(
            "primary-nav-settings",
            "Settings",
            Icon::new(IconName::Settings),
            cx,
        )
        .on_click(move |_, window, cx| {
            if needs_attention {
                let _ = sidebar.update(cx, |_, cx| cx.emit(PrimarySidebarEvent::OpenAccount));
            } else if waiting > 0 {
                let _ = sidebar.update(cx, |_, cx| cx.emit(PrimarySidebarEvent::OpenSources));
            } else {
                root_focus.dispatch_action(&ShowSettings, window, cx);
            }
        })
        .accessibility_label(label);
        if waiting > 0 && !needs_attention {
            return div()
                .relative()
                .child(button)
                .child(waiting_count(waiting, cx).absolute().top_0().right_0())
                .into_any_element();
        }
        with_dot(button, needs_attention.then(|| cx.theme().warning))
    }

    fn render_help_button(&self, root_focus: FocusHandle, cx: &Context<Self>) -> AnyElement {
        let pending = update_pending_label(self.updater.read(cx).status());
        let label = pending.map_or_else(
            || SharedString::from("Help"),
            |pending| SharedString::from(format!("Help, {pending}")),
        );
        let button = sidebar_icon_button(
            "primary-nav-help",
            "Help",
            Icon::empty().path(HELP_ICON_PATH),
            cx,
        )
        .accessibility_label(label)
        .on_click(move |_, window, cx| {
            // The dot says an update waits, and About is where it is installed.
            if pending.is_some() {
                root_focus.dispatch_action(&ShowAbout, window, cx);
            } else {
                root_focus.dispatch_action(&crate::actions::ShowGuide, window, cx);
            }
        });
        with_dot(button, pending.map(|_| cx.theme().primary))
    }
}

struct SuggestionLabels {
    add: SharedString,
    dismiss: SharedString,
    dismiss_tooltip: SharedString,
}

fn suggestion_labels(suggestion: &SidebarSuggestion, home: Option<&str>) -> SuggestionLabels {
    SuggestionLabels {
        add: format!("Add {}, used by your agents recently", suggestion.name).into(),
        dismiss: format!("Don't suggest {}", suggestion.name).into(),
        dismiss_tooltip: format!(
            "Don't suggest {}",
            workspace_path_label(&suggestion.path.display().to_string(), home)
        )
        .into(),
    }
}

pub(crate) const ADD_PROJECT_SIDEBAR_LABEL: &str = "Add project";
pub(crate) const QUICK_OPEN_LABEL: &str = "Quick open";
const SUGGESTED_ADD: &str = "Add";
/// As many marks as leave the whole count its room at the sidebar's one width.
const FOOTER_MARKS: usize = 2;
const HARNESSES_TOOLTIP: &str = "Manage harnesses";
const FINISH_SETUP_TOOLTIP: &str = "Choose the AI harnesses Kitling delivers your Library to.";

const HELP_ICON_PATH: &str = "ui/circle-help.svg";

fn with_dot(button: impl IntoElement, color: Option<Hsla>) -> AnyElement {
    div()
        .relative()
        .child(button)
        .when_some(color, |this, color| {
            this.child(attention_dot(color).absolute().top(px(3.)).right(px(3.)))
        })
        .into_any_element()
}

/// The time left reads in whole minutes, so it is at most this much behind.
pub(crate) const RUN_TIME_TICK: Duration = Duration::from_secs(10);

/// Turns like the component library's spinner, but in the scene already drawn: a run can go on
/// for many minutes, and that spinner draws the sidebar and the shell again for every frame.
fn running_glyph(cx: &App) -> Svg {
    svg()
        .path(IconName::Loader.path())
        .size_3()
        .flex_shrink_0()
        .text_color(sidebar_muted_foreground(cx))
        .with_timed_transformation(
            TimedTransformation::rotation(Duration::from_millis(800), Transformation::default())
                .with_easing(Easing::EaseInOut),
        )
}

impl PrimarySidebarView {
    fn render_evals_item(
        &self,
        route: Route,
        root_focus: FocusHandle,
        cx: &gpui::App,
    ) -> SidebarMenuItem {
        let item = Self::render_route_item(
            route == Route::Evals,
            "Evals",
            "primary-nav-evals",
            Icon::empty().path(EVALS_ICON_PATH),
            ShowEvals,
            root_focus,
            cx,
        );
        let running = (route != Route::Evals)
            .then(|| {
                let now_ms = crate::features::relative_time::now_ms(cx);
                let (runs, _) = self.eval_runs.as_ref()?;
                let run = runs.read(cx).current()?;
                Some(sidebar_run(
                    run,
                    now_ms,
                    crate::features::relative_time::zone(cx),
                ))
            })
            .flatten();
        let Some(SidebarRun {
            time,
            label,
            paused,
        }) = running
        else {
            return item;
        };
        item.accessibility_label(label).suffix(move |_, cx| {
            h_flex()
                .gap_1()
                .items_center()
                .text_xs()
                .text_color(sidebar_muted_foreground(cx))
                .child(if paused {
                    Icon::empty()
                        .path(crate::features::sidebar::PAUSE_ICON_PATH)
                        .xsmall()
                        .into_any_element()
                } else {
                    running_glyph(cx).into_any_element()
                })
                .children(time.clone())
        })
    }
}

impl Render for PrimarySidebarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (route, collapsed, surface_mode) = {
            let state = self.shell_state.read(cx);
            (
                state.route(),
                state.sidebar_collapsed(),
                state.surface_mode(),
            )
        };
        let background = surface_mode.sidebar_child_background(cx.theme().sidebar);
        if collapsed {
            return sidebar_frame(
                "primary-navigation-frame",
                "Kitling sidebar",
                SIDEBAR_MEASUREMENTS.width(true),
                background,
                gpui::Empty,
                cx,
            );
        }
        let sidebar = self.render_sidebar_content(route, background, cx);
        sidebar_frame(
            "primary-navigation-frame",
            "Kitling sidebar",
            SIDEBAR_MEASUREMENTS.width(false),
            background,
            sidebar,
            cx,
        )
    }
}

impl PrimarySidebarView {
    fn render_sidebar_content(
        &self,
        route: Route,
        background: gpui::Hsla,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let root_focus = self.shell_state.read(cx).root_focus().clone();
        let page = |route_page: Route,
                    label: &'static str,
                    id: &'static str,
                    icon: Icon,
                    show: Box<dyn Action>| {
            let focus = root_focus.clone();
            sidebar_menu_item(label, route == route_page, cx)
                .id(id)
                .icon(icon)
                .on_click(move |_, window, cx| focus.dispatch_action(show.as_ref(), window, cx))
        };
        let kind_icon = |kind| Icon::empty().path(resource_kind_icon(kind).path());
        let library = [
            page(
                Route::Skills,
                "Skills",
                "primary-nav-skills",
                kind_icon(ResourceKind::Skill),
                Box::new(ShowSkills),
            ),
            page(
                Route::Agents,
                "Agents",
                "primary-nav-agents",
                kind_icon(ResourceKind::Agent),
                Box::new(ShowAgents),
            ),
            page(
                Route::Commands,
                "Commands",
                "primary-nav-commands",
                kind_icon(ResourceKind::Command),
                Box::new(ShowCommands),
            ),
            page(
                Route::Instructions,
                "Instructions",
                "primary-nav-instructions",
                kind_icon(ResourceKind::Instruction),
                Box::new(ShowInstructions),
            ),
            page(
                Route::Prompts,
                "Prompts",
                "primary-nav-prompts",
                Icon::empty().path(PROMPTS_ICON_PATH),
                Box::new(ShowPrompts),
            ),
            page(
                Route::Contexts,
                "Contexts",
                "primary-nav-contexts",
                Icon::new(IconName::FolderOpen),
                Box::new(ShowContexts),
            ),
        ];
        let insights = [
            page(
                Route::Discover,
                "Discover",
                "primary-nav-discover",
                Icon::new(IconName::Globe),
                Box::new(ShowDiscover),
            ),
            page(
                Route::Usage,
                "Usage",
                "primary-nav-usage",
                Icon::empty().path(USAGE_ICON_PATH),
                Box::new(ShowUsage),
            ),
            self.render_evals_item(route, root_focus.clone(), cx),
        ];
        let projects = self.render_projects(route, &root_focus, cx);

        let footer = self.render_footer(background, &root_focus, cx);
        // Insights (Discover, Usage, Evals) stay in the scrolling navigation directly below the
        // Library's pages and above Projects, so a growing Project list never strands a route
        // in the footer.
        Sidebar::new("primary-navigation")
            .w(SIDEBAR_MEASUREMENTS.width(false))
            .collapsible(SidebarCollapsible::Offcanvas)
            .collapsed(false)
            .bg(background)
            .text_color(cx.theme().sidebar_foreground)
            .border_color(cx.theme().sidebar_border)
            .border_r_0()
            .header(Self::render_utility_row(&root_focus, cx))
            .child(sidebar_section("Library navigation", library))
            .child(sidebar_divided_section("Insights", insights, cx))
            .child(sidebar_labeled_section(PROJECTS_LABEL, projects))
            .footer(footer)
    }
}

pub(crate) const PROJECTS_LABEL: &str = "Projects";

#[cfg(test)]
mod tests {
    use crate::shell::navigation::SettingsPage;
    use crate::test_harness::{redraw, settle, shell_window};
    use desktop_app::account_session::AccountRuntime;
    use gpui_updater::UpdateStatus;

    fn footer_button(
        id: &'static str,
        cx: &mut gpui::VisualTestContext,
    ) -> gpui_base::test_support::ElementSnapshot {
        redraw(cx);
        cx.update(|window, _| {
            let id = gpui::ElementId::from(id);
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .find(|node| node.path().last() == Some(&id))
                .unwrap_or_else(|| panic!("{id:?} is not rendered"))
        })
    }

    fn settings_item(cx: &mut gpui::VisualTestContext) -> gpui_base::test_support::ElementSnapshot {
        footer_button("primary-nav-settings", cx)
    }

    #[test]
    fn the_help_icon_marks_only_an_update_that_waits_on_the_user() {
        let version = gpui_updater::Version::new(1, 2, 3);
        assert_eq!(
            super::update_pending_label(&UpdateStatus::Available(version.clone())),
            Some("update available")
        );
        assert_eq!(
            super::update_pending_label(&UpdateStatus::Staged(version)),
            Some("restart to finish updating")
        );
        for status in [
            UpdateStatus::Idle,
            UpdateStatus::Checking,
            UpdateStatus::UpToDate,
            UpdateStatus::Errored("offline".into()),
        ] {
            assert_eq!(super::update_pending_label(&status), None, "{status:?}");
        }
    }

    #[gpui::test]
    fn the_footer_opens_settings_and_beside_it_help_opens_the_guide(cx: &mut gpui::TestAppContext) {
        let (view, cx) = shell_window(cx);
        settle(cx);
        let settings = settings_item(cx);
        let help = footer_button("primary-nav-help", cx);
        assert!(settings.bounds().right() <= help.bounds().left());
        assert_eq!(help.label(), Some("Help"));
        cx.simulate_click(help.bounds().center(), gpui::Modifiers::default());
        settle(cx);
        let window = gpui::VisualContext::window_handle(cx);
        let sheets = cx
            .cx
            .update(|app| app.sheets_above(window).collect::<Vec<_>>());
        let [guide] = sheets.as_slice() else {
            panic!("the guide opens over the window: {} sheets", sheets.len());
        };
        let title = gpui::AppContext::update_window(&mut cx.cx, *guide, |_, window, cx| {
            window.draw(cx).clear(cx);
            let title = desktop_ui::rendered_node(window, "guide-title")
                .label()
                .map(str::to_owned);
            window.remove_window();
            title
        });
        assert_eq!(
            title.ok().flatten().as_deref(),
            Some(crate::routes::settings::guide::TITLE)
        );
        settle(cx);
        assert_eq!(settings.label(), Some("Settings"));
        cx.simulate_click(settings.bounds().center(), gpui::Modifiers::default());
        settle(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.route(cx), super::Route::Settings);
            assert_eq!(view.settings_route.read(cx).page(), SettingsPage::General);
        });
    }

    #[gpui::test]
    fn settings_counts_the_sources_that_wait_and_opens_on_them(cx: &mut gpui::TestAppContext) {
        use crate::routes::discover::sources::source_presenters::waiting_label;
        use crate::routes::discover::sources::sources_state::tests::{check, status};
        use engine::upstream::UpdateCheckErrorKind::FolderMissing;
        let (view, cx) = shell_window(cx);
        let receive = |statuses, cx: &mut gpui::VisualTestContext| {
            let sources = view.read_with(cx, |view, cx| view.library.read(cx).sources().clone());
            sources.update(cx, |sources, cx| sources.receive(Ok(statuses), cx));
            settle(cx);
        };
        receive(vec![status(Some(check(None, Some(FolderMissing))))], cx);
        let settings = settings_item(cx);
        let waiting = waiting_label(1).unwrap_or_default();
        assert_eq!(
            settings.label(),
            Some(format!("Settings, {waiting}").as_str())
        );
        cx.simulate_click(settings.bounds().center(), gpui::Modifiers::default());
        settle(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.route(cx), super::Route::Settings);
            assert_eq!(view.settings_route.read(cx).page(), SettingsPage::Sources);
        });
        let row = |cx: &mut gpui::VisualTestContext| {
            redraw(cx);
            cx.update(|window, _| {
                gpui_base::test_support::snapshots(window)
                    .into_iter()
                    .find(|node| {
                        node.path().ends_with(&[
                            gpui::ElementId::from("settings-nav-sources"),
                            gpui::ElementId::from("sidebar-item"),
                        ])
                    })
                    .and_then(|node| node.label().map(str::to_owned))
            })
        };
        assert_eq!(row(cx), Some(format!("Sources, {waiting}")));
        receive(Vec::new(), cx);
        assert_eq!(row(cx).as_deref(), Some("Sources"), "nothing waits now");
    }

    #[test]
    fn an_enabled_harness_is_missing_only_once_detection_lands() {
        use super::{SetupStage, SidebarHarnesses};
        use desktop_app::supervisor::{Detection, HarnessAvailability};
        use domain::harness::HarnessId;
        use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};
        let read_model = HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: [HarnessId::ClaudeCode, HarnessId::Cursor]
                .map(|harness| DeviceHarnessState {
                    harness,
                    detected: false,
                    enabled: true,
                    active: false,
                    folder: None,
                    folder_from_env: None,
                })
                .to_vec(),
        };
        let pending = SidebarHarnesses::from_availability(
            &HarnessAvailability::for_test(read_model.clone(), Detection::Pending),
            SetupStage::Delivering,
        );
        assert_eq!(pending.missing, Vec::<HarnessId>::new());
        assert_eq!(pending.label().as_ref(), "No harnesses");
        assert!(!pending.needs_attention());

        let landed = SidebarHarnesses::from_availability(
            &HarnessAvailability::for_test(read_model, Detection::Landed),
            SetupStage::Delivering,
        );
        assert_eq!(landed.missing, [HarnessId::ClaudeCode, HarnessId::Cursor]);
        assert!(landed.needs_attention());
    }

    #[test]
    fn the_footer_says_finish_setup_then_library_only_in_words() {
        use super::{SetupStage, SidebarHarnesses};
        for (stage, (label, tooltip, attention)) in [
            (
                SetupStage::NotSetUp,
                (
                    "Finish setup",
                    "Choose the AI harnesses Kitling delivers your Library to.",
                    false,
                ),
            ),
            (
                SetupStage::LibraryOnly,
                ("Choose harnesses", "Manage harnesses", false),
            ),
        ] {
            let footer = SidebarHarnesses {
                active: Vec::new(),
                missing: Vec::new(),
                stage,
            };
            assert_eq!(
                (
                    footer.label().as_ref(),
                    footer.tooltip().as_ref(),
                    footer.needs_attention()
                ),
                (label, tooltip, attention),
                "{stage:?}"
            );
            assert_eq!(footer.accessible_label().as_ref(), label);
        }
    }

    #[test]
    fn the_harnesses_button_says_what_needs_attention_and_why() {
        use super::{SetupStage, SidebarHarnesses};
        use domain::harness::HarnessId;
        let harnesses = |active: &[HarnessId], missing: &[HarnessId]| SidebarHarnesses {
            active: active.to_vec(),
            missing: missing.to_vec(),
            stage: SetupStage::Delivering,
        };
        let two = harnesses(&[HarnessId::ClaudeCode, HarnessId::Codex], &[]);
        assert_eq!(two.label().as_ref(), "2 harnesses");
        assert_eq!(two.tooltip().as_ref(), "Manage harnesses");
        assert_eq!(two.accessible_label().as_ref(), "2 harnesses");
        assert!(!two.needs_attention());

        let missing = harnesses(&[HarnessId::ClaudeCode], &[HarnessId::Cursor]);
        assert_eq!(missing.label().as_ref(), "1 harness, 1 missing");
        assert_eq!(
            missing.tooltip().as_ref(),
            "Cursor is turned on but isn’t on this Mac. Open Harnesses to turn it off."
        );
        assert_eq!(
            missing.accessible_label().as_ref(),
            "1 harness, 1 missing. Cursor is turned on but isn’t on this Mac. Open Harnesses \
             to turn it off."
        );
        assert!(missing.needs_attention());

        let two_missing = harnesses(
            &[HarnessId::ClaudeCode],
            &[HarnessId::Cursor, HarnessId::Codex],
        );
        assert_eq!(
            two_missing.tooltip().as_ref(),
            "Cursor and Codex are turned on but aren’t on this Mac. Open Harnesses to turn them \
             off."
        );

        let all_missing = harnesses(&[], &[HarnessId::Cursor]);
        assert_eq!(all_missing.label().as_ref(), "No harnesses, 1 missing");
        assert!(all_missing.needs_attention());
    }

    /// Five harnesses delivering, then as many with one more turned on but gone.
    #[gpui::test]
    fn the_harnesses_label_fits_at_the_default_width(cx: &mut gpui::TestAppContext) {
        use super::{SetupStage, SidebarHarnesses};
        use domain::harness::HarnessId;
        let (view, cx) = shell_window(cx);
        settle(cx);
        for missing in [&[][..], &[HarnessId::Pi]] {
            let harnesses = SidebarHarnesses {
                active: HarnessId::BUILT_IN[..5].to_vec(),
                missing: missing.to_vec(),
                stage: SetupStage::Delivering,
            };
            let shown = harnesses.shown_label();
            view.update(cx, |view, cx| {
                view.primary_sidebar.update(cx, |sidebar, cx| {
                    sidebar.harnesses = harnesses.clone();
                    sidebar.page_offers_setup = false;
                    cx.notify();
                });
            });
            settle(cx);
            let drawn = footer_button("primary-nav-harnesses-label", cx)
                .bounds()
                .size
                .width;
            let whole = cx.update(|window, _| {
                let style = window.text_style();
                let run = style.to_run(shown.len());
                window
                    .text_system()
                    .shape_line(shown.clone(), gpui::px(13.), &[run], None)
                    .width
            });
            assert!(drawn >= whole, "{shown}: {drawn} of {whole}");
            assert_eq!(
                footer_button("primary-nav-harnesses", cx).label(),
                Some(harnesses.accessible_label().as_ref()),
                "the name says all of it"
            );
            assert_eq!(
                footer_button("primary-nav-harness-stack", cx).label(),
                Some("Claude Code, Codex, Cursor, OpenCode, DeepSeek"),
                "the marks name every harness, drawn or not"
            );
        }
    }

    #[gpui::test]
    fn the_footer_offers_to_finish_setup(cx: &mut gpui::TestAppContext) {
        let (view, cx) = shell_window(cx);
        // The empty Skills page offers it itself.
        cx.update(|window, cx| {
            window.dispatch_action(Box::new(crate::actions::ShowPrompts), cx);
        });
        settle(cx);
        let finish = footer_button("primary-nav-finish-setup", cx);
        cx.update(|window, _| {
            let harnesses = gpui::ElementId::from("primary-nav-harnesses");
            assert!(
                !gpui_base::test_support::snapshots(window)
                    .iter()
                    .any(|node| node.path().last() == Some(&harnesses)),
                "no harness count while nothing is set up"
            );
        });
        assert_eq!(finish.role(), Some(gpui::Role::Button));
        assert_eq!(finish.label(), Some("Finish setup"));
        cx.simulate_click(finish.bounds().center(), gpui::Modifiers::default());
        settle(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.route(cx), super::Route::Setup);
        });
    }

    #[gpui::test]
    fn library_only_the_harnesses_button_opens_settings_harnesses(cx: &mut gpui::TestAppContext) {
        let (view, cx) = shell_window(cx);
        cx.update(|_, cx| {
            drop(desktop_app::preference_writer::change_setup(
                desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
                    confirmed: true,
                    enabled_mask: 0,
                    offered_mask: 0,
                },
                cx,
            ));
        });
        settle(cx);
        let harnesses = footer_button("primary-nav-harnesses", cx);
        assert_eq!(harnesses.label(), Some("Choose harnesses"));
        let settings = settings_item(cx);
        assert!(harnesses.bounds().right() <= settings.bounds().left());
        cx.simulate_click(harnesses.bounds().center(), gpui::Modifiers::default());
        settle(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.route(cx), super::Route::Settings);
            assert_eq!(view.settings_route.read(cx).page(), SettingsPage::Harnesses);
        });
    }

    #[gpui::test]
    fn quick_open_and_new_sit_above_the_pages(cx: &mut gpui::TestAppContext) {
        let (_view, cx) = shell_window(cx);
        settle(cx);
        let quick_open = footer_button("primary-nav-quick-open", cx);
        let new = footer_button("primary-nav-new", cx);
        assert_eq!(quick_open.label(), Some(super::QUICK_OPEN_LABEL));
        assert!(quick_open.bounds().right() <= new.bounds().left());
        assert_eq!(new.bounds().size.width, new.bounds().size.height);
        // What each dispatches is `titlebar_controls_reach_the_shell`'s: the palette needs the
        // app's Root layer, which test windows lack.
        let first_page = footer_button("primary-nav-skills", cx);
        assert!(quick_open.bounds().bottom() <= first_page.bounds().top());
    }

    #[gpui::test]
    fn the_settings_item_flags_an_account_that_needs_attention(cx: &mut gpui::TestAppContext) {
        let (view, cx) = shell_window(cx);
        settle(cx);
        let runtime = view.read_with(cx, |view, cx| {
            view.primary_sidebar.read(cx).account_runtime.clone()
        });
        runtime.update(cx, AccountRuntime::mark_session_expired_for_test);
        settle(cx);
        let item = settings_item(cx);
        assert_eq!(item.label(), Some("Settings, account needs attention"));
        cx.simulate_click(item.bounds().center(), gpui::Modifiers::default());
        settle(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.route(cx), super::Route::Settings);
            assert_eq!(view.settings_route.read(cx).page(), SettingsPage::General);
        });
    }

    #[gpui::test]
    fn each_sidebar_item_opens_its_route_and_is_then_the_selected_one(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::Route;
        // Top to bottom. The first is open at launch, so it is clicked last.
        const ITEMS: [(&str, &str, Route); 9] = [
            ("primary-nav-skills", "Skills", Route::Skills),
            ("primary-nav-agents", "Agents", Route::Agents),
            ("primary-nav-commands", "Commands", Route::Commands),
            (
                "primary-nav-instructions",
                "Instructions",
                Route::Instructions,
            ),
            ("primary-nav-prompts", "Prompts", Route::Prompts),
            ("primary-nav-contexts", "Contexts", Route::Contexts),
            ("primary-nav-discover", "Discover", Route::Discover),
            ("primary-nav-usage", "Usage", Route::Usage),
            ("primary-nav-evals", "Evals", Route::Evals),
        ];
        let (view, cx) = shell_window(cx);
        settle(cx);
        let items = |cx: &mut gpui::VisualTestContext| {
            redraw(cx);
            cx.update(|window, _| {
                let snapshots = gpui_base::test_support::snapshots(window);
                ITEMS.map(|(id, ..)| {
                    snapshots
                        .iter()
                        .find(|node| {
                            node.path().ends_with(&[
                                gpui::ElementId::from(id),
                                gpui::ElementId::from("sidebar-item"),
                            ])
                        })
                        .cloned()
                        .unwrap_or_else(|| panic!("{id} is not rendered"))
                })
            })
        };
        let drawn = items(cx);
        for pair in drawn.windows(2) {
            assert!(pair[0].bounds().top() < pair[1].bounds().top());
        }
        let add_project = cx.update(|window, _| {
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .find(|node| {
                    node.path().ends_with(&[
                        gpui::ElementId::from("primary-nav-add-project"),
                        gpui::ElementId::from("sidebar-item"),
                    ])
                })
                .unwrap_or_else(|| panic!("primary-nav-add-project is not rendered"))
        });
        let settings = settings_item(cx);
        assert!(
            drawn[8].bounds().bottom() <= add_project.bounds().top(),
            "Evals sits above Projects"
        );
        assert!(
            add_project.bounds().bottom() <= settings.bounds().top(),
            "Settings stays pinned in the footer below Projects"
        );
        for (item, (_, label, _)) in drawn.iter().zip(ITEMS) {
            assert_eq!(item.label(), Some(label));
        }
        for opened in (1..ITEMS.len()).chain([0]) {
            let item = &items(cx)[opened];
            cx.simulate_click(item.bounds().center(), gpui::Modifiers::default());
            settle(cx);
            let (_, label, route) = ITEMS[opened];
            assert_eq!(
                view.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
                route
            );
            let selected = items(cx).map(|item| item.selected());
            let expected = std::array::from_fn(|index| Some(index == opened));
            assert_eq!(selected, expected, "after opening {label}");
        }
    }

    fn home_with_agent_history() -> (tempfile::TempDir, std::path::PathBuf) {
        let home = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let repository = home.path().join("comfy-app");
        let sessions = home.path().join(".claude/projects/-comfy-app");
        // A repository: only repositories are suggested.
        std::fs::create_dir_all(repository.join(".git/objects"))
            .unwrap_or_else(|error| panic!("{error}"));
        std::fs::write(repository.join(".git/HEAD"), "ref: refs/heads/main\n")
            .unwrap_or_else(|error| panic!("{error}"));
        std::fs::create_dir_all(&sessions).unwrap_or_else(|error| panic!("{error}"));
        let record = serde_json::json!({"type": "user", "cwd": repository}).to_string();
        std::fs::write(sessions.join("session.jsonl"), record)
            .unwrap_or_else(|error| panic!("{error}"));
        let repository =
            std::fs::canonicalize(repository).unwrap_or_else(|error| panic!("{error}"));
        (home, repository)
    }

    fn suggestion_node(
        name: &'static str,
        child: Option<&'static str>,
        cx: &mut gpui::VisualTestContext,
    ) -> Option<gpui_base::test_support::ElementSnapshot> {
        let keyed = gpui::ElementId::from(name);
        redraw(cx);
        cx.update(|window, _| {
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .find(|node| {
                    // The row is the last element, or the one before `child`.
                    let mut path = node.path().iter().rev();
                    let last = path.next();
                    let row = child.map_or(last, |child| {
                        (last == Some(&gpui::ElementId::from(child)))
                            .then(|| path.next())
                            .flatten()
                    });
                    matches!(
                        row,
                        Some(gpui::ElementId::NamedChild(named, _)) if **named == keyed
                    )
                })
        })
    }

    fn suggestion_row(
        cx: &mut gpui::VisualTestContext,
    ) -> Option<gpui_base::test_support::ElementSnapshot> {
        suggestion_node("primary-nav-suggested-project", Some("sidebar-item"), cx)
    }

    #[gpui::test]
    fn clicking_a_suggested_project_adds_it(cx: &mut gpui::TestAppContext) {
        use crate::test_harness::{TempLibrary, open_library_with, settle_library};
        let (home, repository) = home_with_agent_history();
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        // A Library that has authored something accepts a Project.
        library
            .create_skill("Review", "# Review")
            .unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library_with(cx, &library, |handle| {
            handle.use_scratch_home_for_test(home.path());
        });
        settle_library(cx);
        let row = suggestion_row(cx).unwrap_or_else(|| panic!("no suggestion is drawn"));
        assert_eq!(
            row.label(),
            Some(
                super::suggestion_labels(
                    &super::SidebarSuggestion {
                        path: repository.clone(),
                        name: "comfy-app".to_owned(),
                    },
                    None
                )
                .add
                .as_ref()
            )
        );

        cx.simulate_click(row.bounds().center(), gpui::Modifiers::default());
        settle_library(cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(5));
        settle_library(cx);
        let project = view.read_with(cx, |view, cx| {
            let route = view.library.read(cx).library_route().read(cx);
            route
                .model()
                .projects
                .iter()
                .map(|project| (project.path.clone(), project.id.clone()))
                .collect::<Vec<_>>()
        });
        assert_eq!(
            project
                .iter()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>(),
            [repository.to_string_lossy().as_ref()]
        );
        view.read_with(cx, |view, cx| {
            assert_eq!(
                view.library
                    .read(cx)
                    .library_route()
                    .read(cx)
                    .model()
                    .workspace_selection,
                desktop_app::workspace_selection::WorkspaceSelection::Project(project[0].1.clone())
            );
        });
        assert!(
            suggestion_row(cx).is_none(),
            "the added suggestion is still drawn"
        );
    }

    #[gpui::test]
    fn dont_suggest_hides_the_suggestion_and_keeps_the_choice(cx: &mut gpui::TestAppContext) {
        use crate::test_harness::{TempLibrary, open_library_with, settle_library};
        let (home, repository) = home_with_agent_history();
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library_with(cx, &library, |handle| {
            handle.use_scratch_home_for_test(home.path());
        });
        settle_library(cx);
        let dismiss = suggestion_node("primary-nav-dismiss-suggestion", None, cx)
            .unwrap_or_else(|| panic!("no Don't suggest control is drawn"));
        assert_eq!(dismiss.label(), Some("Don't suggest comfy-app"));
        cx.simulate_click(dismiss.bounds().center(), gpui::Modifiers::default());
        settle_library(cx);
        assert!(
            suggestion_row(cx).is_none(),
            "the dismissed suggestion is still drawn"
        );
        view.read_with(cx, |view, cx| {
            assert_eq!(
                view.library
                    .read(cx)
                    .library_route()
                    .read(cx)
                    .model()
                    .projects,
                Vec::new()
            );
        });
        assert_eq!(
            cx.update(|_, cx| desktop_app::preference_writer::dismissed_project_suggestions(cx)),
            vec![repository]
        );
    }
}
