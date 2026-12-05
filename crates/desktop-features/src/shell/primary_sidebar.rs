//! The primary navigation sidebar: a cached view the uncached shell places. It observes the
//! entities it renders (shell state, the Library route, the account runtime, the updater),
//! so it re-renders when one of them changes and is reused from its cache when only another
//! pane did. The Library route notifies on every query and page change, and the shell state on
//! every history step, so the sidebar re-renders only when a fact it shows changed.

use crate::features::resource_components::tag_icon;
use crate::features::sidebar::{
    EVALS_ICON_PATH, PROMPTS_ICON_PATH, USAGE_ICON_PATH, sidebar_divided_section, sidebar_frame,
    sidebar_labeled_section, sidebar_section,
};
use crate::routes::evals::run_strip::{SidebarRun, sidebar_run};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::library::tag_presenters::{TAGS, sidebar_tag_label, sidebar_tags};
use crate::routes::settings::account_view::account_needs_attention;
use crate::shell::project_menu::{project_attention, workspace_path_label};
use crate::shell::shell_state::ShellState;
use crate::{
    actions::ChooseProjectFolder, actions::ShowAbout, actions::ShowContexts, actions::ShowDiscover,
    actions::ShowEvals, actions::ShowPrompts, actions::ShowResources, actions::ShowSettings,
    actions::ShowUsage,
};
use desktop_app::account_session::AccountRuntime;
use desktop_app::eval_runs::EvalRuns;
use desktop_app::navigation::Route;
use desktop_app::supervisor::LibraryRequestHandle;
use desktop_app::workspace_selection::WorkspaceSelection;
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::icon_button;
use desktop_ui::tokens::SIDEBAR_MEASUREMENTS;
use gpui::{
    Action, AnyElement, Context, Entity, EventEmitter, FocusHandle, Hsla, IntoElement, Render,
    SharedString, Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, h_flex,
    sidebar::{Sidebar, SidebarCollapsible, SidebarMenuItem},
};
use gpui_updater::{UpdateStatus, Updater};
use std::path::PathBuf;

/// Sidebar choices that need the shell to coordinate several routes. Plain destinations
/// dispatch their actions on the shell root's focus handle instead.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PrimarySidebarEvent {
    /// A Project's page: what the repository adds to the Library.
    ShowProject(String),
    /// A tag's page: the Library filtered by the tag.
    ShowTag(String),
    /// Settings on its Account page, for the Settings item while the account needs attention.
    OpenAccount,
    /// Add a suggested repository as a Project, which then opens its page.
    AddSuggestedProject(PathBuf),
    /// Stop suggesting a repository ("Don't suggest").
    DismissSuggestion(PathBuf),
}

/// One Project as the sidebar lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
struct SidebarProject {
    id: String,
    name: String,
    /// What the Project's page asks of the user, if anything, for the item's dot.
    attention: Option<String>,
}

/// A repository agents ran in recently, offered under the Projects.
#[derive(Clone, Debug, Eq, PartialEq)]
struct SidebarSuggestion {
    path: PathBuf,
    name: String,
}

/// The primary navigation sidebar: Library destinations, the Projects, and Settings in the
/// footer. Nothing waits on a page of its own: a request shows on what it is about.
pub(crate) struct PrimarySidebarView {
    shell_state: Entity<ShellState>,
    account_runtime: Entity<AccountRuntime>,
    /// Kitling's own updater, for the Help icon's dot.
    updater: Entity<Updater>,
    /// The Library scope shown: the whole Library, or one Project's page.
    workspace: WorkspaceSelection,
    projects: Vec<SidebarProject>,
    suggestions: Vec<SidebarSuggestion>,
    /// The tags the Library's Resources carry, by name, with how many carry each.
    tags: Vec<engine::read_models::TagSummary>,
    /// The tag whose page the Library shows.
    tag_page: Option<String>,
    /// Show N more: the Tags group lists every tag, not only the most used.
    tags_expanded: bool,
    /// The open Library's eval runs, for the Evals item's spinner and time left (E8).
    eval_runs: Option<(Entity<EvalRuns>, Subscription)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PrimarySidebarEvent> for PrimarySidebarView {}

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
        let subscriptions = vec![
            cx.observe(&shell_state, move |_, state, cx| {
                let state = state.read(cx);
                let current = (state.route(), state.sidebar_collapsed());
                if current != shown {
                    shown = current;
                    cx.notify();
                }
            }),
            cx.observe(library_route, |this, route, cx| {
                if this.read_library_facts(route.read(cx)) {
                    cx.notify();
                }
            }),
            cx.observe(&account_runtime, |_, _, cx| cx.notify()),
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
                    cx.notify();
                }
                _ => {}
            }),
        ];
        let mut this = Self {
            shell_state,
            account_runtime,
            updater,
            workspace: WorkspaceSelection::default(),
            projects: Vec::new(),
            suggestions: Vec::new(),
            tags: Vec::new(),
            tag_page: None,
            tags_expanded: false,
            eval_runs: None,
            _subscriptions: subscriptions,
        };
        this.read_library_facts(library_route.read(cx));
        if let Some(handle) = library.read(cx).request_handle() {
            this.follow_eval_runs(&handle, cx);
        }
        this
    }

    /// Follows the Library's eval runs: a run starting, moving on or ending redraws the Evals
    /// item.
    fn follow_eval_runs(&mut self, handle: &LibraryRequestHandle, cx: &mut Context<Self>) {
        let runs = EvalRuns::for_library(handle, cx);
        let observed = cx.observe(&runs, |_, _, cx| cx.notify());
        self.eval_runs = Some((runs, observed));
        cx.notify();
    }

    /// Takes the Library facts the sidebar shows from `route`; returns whether any changed.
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
                    .and_then(project_attention),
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
        // A Delete in flight leaves its tags' counts from the click.
        let tags = route.shown_tags().into_owned();
        let tag_page = route.tag_page().map(str::to_owned);
        if self.workspace == model.workspace_selection
            && self.projects == projects
            && self.suggestions == suggestions
            && self.tags == tags
            && self.tag_page == tag_page
        {
            return false;
        }
        self.workspace = model.workspace_selection.clone();
        self.projects = projects;
        self.suggestions = suggestions;
        self.tags = tags;
        self.tag_page = tag_page;
        true
    }

    /// The Tags group: the most used tags, each with its count, opening the tag's page, then
    /// Show N more (or Show fewer), which opens or folds the group in place.
    fn render_tags(&self, on_library: bool, cx: &Context<Self>) -> Vec<SidebarMenuItem> {
        let listed = sidebar_tags(&self.tags, self.tags_expanded, self.tag_page.as_deref());
        let mut items = listed
            .shown
            .into_iter()
            .map(|tag| {
                let sidebar = cx.weak_entity();
                let name = tag.name.clone();
                let count = SharedString::from(tag.resource_count.to_string());
                SidebarMenuItem::new(tag.name.clone())
                    .id(keyed_id("primary-nav-tag", tag.name.clone()))
                    .icon(tag_icon())
                    .accessibility_label(sidebar_tag_label(tag))
                    .active(on_library && self.tag_page.as_deref() == Some(tag.name.as_str()))
                    .suffix(move |_, cx| {
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(count.clone())
                    })
                    .on_click(move |_, _, cx| {
                        let _ = sidebar.update(cx, |_, cx| {
                            cx.emit(PrimarySidebarEvent::ShowTag(name.clone()));
                        });
                    })
            })
            .collect::<Vec<_>>();
        if let Some(toggle) = listed.toggle {
            let sidebar = cx.weak_entity();
            let icon = if self.tags_expanded {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            };
            items.push(
                SidebarMenuItem::new(toggle)
                    .id("primary-nav-tags-toggle")
                    .icon(Icon::new(icon).text_color(cx.theme().muted_foreground))
                    .label_style(
                        gpui::StyleRefinement::default().text_color(cx.theme().muted_foreground),
                    )
                    .on_click(move |_, _, cx| {
                        let _ = sidebar.update(cx, |sidebar, cx| {
                            sidebar.tags_expanded = !sidebar.tags_expanded;
                            cx.notify();
                        });
                    }),
            );
        }
        items
    }

    /// The Projects section: one item per Project, opening its page, then Add project.
    fn render_projects(
        &self,
        on_library: bool,
        root_focus: &FocusHandle,
        cx: &Context<Self>,
    ) -> Vec<SidebarMenuItem> {
        let mut items = self
            .projects
            .iter()
            .map(|project| {
                let active = on_library
                    && matches!(&self.workspace, WorkspaceSelection::Project(id) if *id == project.id);
                let label = project.attention.as_deref().map_or_else(
                    || SharedString::from(project.name.clone()),
                    |attention| SharedString::from(format!("{}, {attention}", project.name)),
                );
                let sidebar = cx.weak_entity();
                let id = project.id.clone();
                SidebarMenuItem::new(project.name.clone())
                    .id(keyed_id("primary-nav-project", project.id.clone()))
                    .icon(Icon::new(IconName::FolderClosed))
                    .accessibility_label(label)
                    .active(active)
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
        items.push(Self::render_add_project(root_focus));
        items
    }

    /// "Add project", which asks for a folder.
    fn render_add_project(root_focus: &FocusHandle) -> SidebarMenuItem {
        let focus = root_focus.clone();
        SidebarMenuItem::new(ADD_PROJECT_SIDEBAR_LABEL)
            .id("primary-nav-add-project")
            .icon(Icon::new(IconName::Plus))
            .on_click(move |_, window, cx| {
                focus.dispatch_action(&ChooseProjectFolder, window, cx);
            })
    }

    /// One row per suggested repository: clicking it adds the Project, and its trailing ×
    /// stops suggesting it. Kept quiet: a muted icon, the folder's name, no count.
    fn render_suggestions(&self, cx: &Context<Self>) -> Vec<SidebarMenuItem> {
        self.suggestions
            .iter()
            .map(|suggestion| {
                let key = suggestion.path.to_string_lossy().into_owned();
                let labels = suggestion_labels(suggestion);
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
                SidebarMenuItem::new(suggestion.name.clone())
                    .id(keyed_id("primary-nav-suggested-project", key.clone()))
                    .icon(Icon::new(IconName::FolderClosed).text_color(cx.theme().muted_foreground))
                    .label_style(
                        gpui::StyleRefinement::default().text_color(cx.theme().muted_foreground),
                    )
                    .accessibility_label(labels.add)
                    .on_click(add)
                    .suffix(move |_, cx| {
                        let sidebar = sidebar.clone();
                        let path = path.clone();
                        icon_button(
                            keyed_id("primary-nav-dismiss-suggestion", key.clone()),
                            dismiss_label.clone(),
                            Icon::new(IconName::Close),
                            cx,
                        )
                        .xsmall()
                        .tooltip(dismiss_tooltip.clone())
                        .on_click(move |_, _, cx| {
                            // The row behind adds the Project; this control only dismisses.
                            cx.stop_propagation();
                            let _ = sidebar.update(cx, |_, cx| {
                                cx.emit(PrimarySidebarEvent::DismissSuggestion(path.clone()));
                            });
                        })
                    })
            })
            .collect()
    }

    /// A top-level destination that dispatches `show` when clicked or activated from the keyboard.
    fn render_route_item(
        active: bool,
        label: &'static str,
        id: &'static str,
        icon: Icon,
        show: impl Action,
        root_focus: FocusHandle,
    ) -> SidebarMenuItem {
        SidebarMenuItem::new(label)
            .id(id)
            .icon(icon)
            .active(active)
            .on_click(move |_, window, cx| root_focus.dispatch_action(&show, window, cx))
    }

    /// Settings, as an icon in the footer. While the account needs attention it carries a dot
    /// and opens on the Account page, where the account says what to do; otherwise it opens
    /// Settings as ⌘, does.
    fn render_settings_button(&self, root_focus: FocusHandle, cx: &Context<Self>) -> AnyElement {
        let account = self.account_runtime.read(cx);
        let needs_attention = account_needs_attention(
            &account.state(),
            account.session_expired(),
            account.auth_error().is_some(),
        );
        let sidebar = cx.weak_entity();
        let button = icon_button(
            "primary-nav-settings",
            "Settings",
            Icon::new(IconName::Settings),
            cx,
        )
        .on_click(move |_, window, cx| {
            if needs_attention {
                let _ = sidebar.update(cx, |_, cx| cx.emit(PrimarySidebarEvent::OpenAccount));
            } else {
                root_focus.dispatch_action(&ShowSettings, window, cx);
            }
        });
        let button = if needs_attention {
            button.accessibility_label("Settings, account needs attention")
        } else {
            button
        };
        with_dot(button, needs_attention.then(|| cx.theme().warning))
    }

    /// Help, as an icon in the footer, opens About: Kitling's version and its updates, the only
    /// help the app has. An update that is ready to install or to finish on restart puts a dot
    /// on the icon, so it is noticed before About is opened.
    fn render_help_button(&self, root_focus: FocusHandle, cx: &Context<Self>) -> AnyElement {
        let pending = update_pending_label(self.updater.read(cx).status());
        let label = pending.map_or_else(
            || SharedString::from("Help"),
            |pending| SharedString::from(format!("Help, {pending}")),
        );
        let button = icon_button(
            "primary-nav-help",
            "Help",
            Icon::empty().path(HELP_ICON_PATH),
            cx,
        )
        .accessibility_label(label)
        .on_click(move |_, window, cx| {
            root_focus.dispatch_action(&ShowAbout, window, cx);
        });
        with_dot(button, pending.map(|_| cx.theme().primary))
    }
}

/// What a suggestion row says to assistive technology and in its dismiss control's tooltip.
struct SuggestionLabels {
    add: SharedString,
    dismiss: SharedString,
    dismiss_tooltip: SharedString,
}

/// The suggestion's labels: the row names what clicking it does and why it is offered, and the
/// dismiss control's tooltip shows where the folder is.
fn suggestion_labels(suggestion: &SidebarSuggestion) -> SuggestionLabels {
    SuggestionLabels {
        add: format!("Add {}, used by your agents recently", suggestion.name).into(),
        dismiss: format!("Don't suggest {}", suggestion.name).into(),
        dismiss_tooltip: format!(
            "Don't suggest {}",
            workspace_path_label(&suggestion.path.display().to_string())
        )
        .into(),
    }
}

/// The small label above the suggestions.
/// The sidebar row that adds a Project. A sidebar destination, so no ellipsis.
pub(crate) const ADD_PROJECT_SIDEBAR_LABEL: &str = "Add project";
pub(crate) const SUGGESTED_LABEL: &str = "Suggested";

/// The footer's Help icon.
const HELP_ICON_PATH: &str = "ui/circle-help.svg";

/// What an update waiting on the user asks for, for the Help icon's dot and accessible name;
/// `None` while nothing waits.
const fn update_pending_label(status: &UpdateStatus) -> Option<&'static str> {
    match status {
        UpdateStatus::Available(_) => Some("update available"),
        UpdateStatus::Staged(_) => Some("restart to finish updating"),
        _ => None,
    }
}

/// A small dot after a sidebar item's label, for a Project that asks something of the user.
fn attention_dot(color: Hsla) -> AnyElement {
    div().size_2().rounded_full().bg(color).into_any_element()
}

/// `button` with a small dot at its top-right corner in `color`, when there is one.
fn with_dot(button: impl IntoElement, color: Option<Hsla>) -> AnyElement {
    div()
        .relative()
        .child(button)
        .when_some(color, |this, color| {
            this.child(
                div()
                    .absolute()
                    .top(px(3.))
                    .right(px(3.))
                    .size_2()
                    .rounded_full()
                    .bg(color),
            )
        })
        .into_any_element()
}

impl PrimarySidebarView {
    /// Evals, beside Usage: whether a skill still works, beside what it costs. Off the Evals
    /// page, a run going shows here: a spinner (or a pause) and its time left (E8). On the page
    /// its strip says so instead.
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
                .text_color(cx.theme().muted_foreground)
                .child(if paused {
                    Icon::empty()
                        .path(crate::features::sidebar::PAUSE_ICON_PATH)
                        .xsmall()
                        .into_any_element()
                } else {
                    gpui_component::spinner::Spinner::new()
                        .xsmall()
                        .into_any_element()
                })
                .children(time.clone())
        })
    }
}

impl Render for PrimarySidebarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (route, collapsed, surface_mode) = {
            let state = self.shell_state.read(cx);
            (
                state.route(),
                state.sidebar_collapsed(),
                state.surface_mode(),
            )
        };
        let background = surface_mode.background(cx.theme().sidebar);
        let root_focus = self.shell_state.read(cx).root_focus().clone();

        let on_library = route == Route::Resources;
        let projects = self.render_projects(on_library, &root_focus, cx);
        let suggestions = self.render_suggestions(cx);
        let tags = self.render_tags(on_library, cx);
        // "All resources" is the whole Library; a Project's or a tag's page is its own item.
        let resource_item = Self::render_route_item(
            on_library
                && self.workspace == WorkspaceSelection::GlobalVault
                && self.tag_page.is_none(),
            "All resources",
            "primary-nav-resources",
            Icon::new(IconName::LayoutDashboard),
            ShowResources,
            root_focus.clone(),
        );
        let prompts_item = Self::render_route_item(
            route == Route::Prompts,
            "Prompts",
            "primary-nav-prompts",
            Icon::empty().path(PROMPTS_ICON_PATH),
            ShowPrompts,
            root_focus.clone(),
        );
        let contexts_item = Self::render_route_item(
            route == Route::Contexts,
            "Contexts",
            "primary-nav-contexts",
            Icon::new(IconName::FolderOpen),
            ShowContexts,
            root_focus.clone(),
        );

        // Discover is always shown (design spec §1).
        let discover_item = Self::render_route_item(
            route == Route::Discover,
            "Discover",
            "primary-nav-discover",
            Icon::new(IconName::Globe),
            ShowDiscover,
            root_focus.clone(),
        );

        // Usage looks at the Library rather than holding part of it, so it sits below a divider.
        let usage_item = Self::render_route_item(
            route == Route::Usage,
            "Usage",
            "primary-nav-usage",
            Icon::empty().path(USAGE_ICON_PATH),
            ShowUsage,
            root_focus.clone(),
        );
        let evals_item = self.render_evals_item(route, root_focus.clone(), cx);

        // Two icons, like a native app's sidebar footer: Settings, and Help with updates.
        let footer = h_flex()
            .id("primary-sidebar-footer")
            .w_full()
            .px_1()
            .gap_1()
            .child(self.render_settings_button(root_focus.clone(), cx))
            .child(self.render_help_button(root_focus, cx));

        let sidebar = Sidebar::new("primary-navigation")
            .w(SIDEBAR_MEASUREMENTS.width(false))
            .collapsible(SidebarCollapsible::Offcanvas)
            .collapsed(collapsed)
            .bg(background)
            .text_color(cx.theme().sidebar_foreground)
            .border_color(cx.theme().sidebar_border)
            .border_r_0()
            .child(sidebar_section(
                "Library navigation",
                [resource_item, prompts_item, contexts_item, discover_item],
            ))
            .child(sidebar_labeled_section("Projects", projects))
            // Suggestions follow the Projects and Add project, which stay together.
            .when(!suggestions.is_empty(), |sidebar| {
                sidebar.child(sidebar_labeled_section(SUGGESTED_LABEL, suggestions))
            })
            // Tags show once a Resource carries one.
            .when(!tags.is_empty(), |sidebar| {
                sidebar.child(sidebar_labeled_section(TAGS, tags))
            })
            .child(sidebar_divided_section(
                "Insights",
                [usage_item, evals_item],
                cx,
            ))
            .footer(footer);

        sidebar_frame(
            "primary-navigation-frame",
            "Kitling sidebar",
            SIDEBAR_MEASUREMENTS.width(collapsed),
            background,
            sidebar,
            cx,
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::shell::navigation::SettingsPage;
    use crate::test_harness::{settle, shell_window};
    use desktop_app::account_session::AccountRuntime;
    use gpui_updater::UpdateStatus;

    /// The footer button `id`, as last drawn.
    fn footer_button(
        id: &'static str,
        cx: &mut gpui::VisualTestContext,
    ) -> gpui_base::test_support::ElementSnapshot {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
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

    /// The footer's Help icon is a named button beside Settings.
    #[gpui::test]
    fn the_footer_has_a_help_button_beside_settings(cx: &mut gpui::TestAppContext) {
        let (_, cx) = shell_window(cx);
        settle(cx);
        let settings = settings_item(cx);
        let help = footer_button("primary-nav-help", cx);
        assert_eq!(help.label(), Some("Help"));
        assert!(settings.bounds().right() <= help.bounds().left());
    }

    /// Only an update waiting on the user marks the Help icon.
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

    /// Help opens About, where the version and updates are, rather than a menu of one item.
    #[gpui::test]
    fn the_help_button_opens_about(cx: &mut gpui::TestAppContext) {
        let (view, cx) = shell_window(cx);
        settle(cx);
        let help = footer_button("primary-nav-help", cx);
        cx.simulate_click(help.bounds().center(), gpui::Modifiers::default());
        settle(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.route(cx), super::Route::Settings);
            assert_eq!(view.settings_route.read(cx).page(), SettingsPage::About);
        });
    }

    /// The footer holds a plain Settings item that opens Settings, as ⌘, does.
    #[gpui::test]
    fn the_footer_settings_item_opens_settings(cx: &mut gpui::TestAppContext) {
        let (view, cx) = shell_window(cx);
        settle(cx);
        let item = settings_item(cx);
        assert_eq!(item.label(), Some("Settings"));
        cx.simulate_click(item.bounds().center(), gpui::Modifiers::default());
        settle(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.route(cx), super::Route::Settings);
            assert_eq!(view.settings_route.read(cx).page(), SettingsPage::General);
        });
    }

    /// While the account needs attention, the Settings item says so to assistive technology
    /// and opens on the Account page.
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
            assert_eq!(view.settings_route.read(cx).page(), SettingsPage::Account);
        });
    }

    /// The Library's destinations come first; Usage follows Discover below a divider, and the
    /// current route is the selected item.
    #[gpui::test]
    fn the_sidebar_lists_usage_after_discover(cx: &mut gpui::TestAppContext) {
        const ITEMS: [&str; 5] = [
            "primary-nav-resources",
            "primary-nav-prompts",
            "primary-nav-contexts",
            "primary-nav-discover",
            "primary-nav-usage",
        ];
        let (view, cx) = shell_window(cx);
        settle(cx);
        let items = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                let snapshots = gpui_base::test_support::snapshots(window);
                ITEMS.map(|id| {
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
        assert_eq!(drawn[4].label(), Some("Usage"));
        assert_eq!(drawn[4].selected(), Some(false));

        cx.simulate_click(drawn[4].bounds().center(), gpui::Modifiers::default());
        settle(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(view.route(cx), super::Route::Usage);
        });
        let drawn = items(cx);
        assert_eq!(drawn[4].selected(), Some(true));
        assert_eq!(drawn[0].selected(), Some(false));
    }

    /// A scratch home whose Claude Code history ran a session in `comfy-app`, a folder there.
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

    /// Whether the "Suggested" group is drawn.
    fn suggested_group_drawn(cx: &mut gpui::VisualTestContext) -> bool {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .any(|node| {
                    node.role() == Some(gpui::Role::Group)
                        && node.label() == Some(super::SUGGESTED_LABEL)
                })
        })
    }

    /// The node drawn for the (only) suggestion: the row keyed `name`, or its `child`.
    fn suggestion_node(
        name: &'static str,
        child: Option<&'static str>,
        cx: &mut gpui::VisualTestContext,
    ) -> Option<gpui_base::test_support::ElementSnapshot> {
        let keyed = gpui::ElementId::from(name);
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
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

    /// A repository agents ran in shows under "Suggested", named for what clicking it does;
    /// clicking it adds the Project, opens its page, and the suggestion is gone.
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
                super::suggestion_labels(&super::SidebarSuggestion {
                    path: repository.clone(),
                    name: "comfy-app".to_owned(),
                })
                .add
                .as_ref()
            )
        );
        assert!(suggested_group_drawn(cx), "no Suggested group is drawn");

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

    /// The row's trailing control stops suggesting the repository: the row and the "Suggested"
    /// label go at once, the choice is kept, and no Project is added.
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
        assert!(
            !suggested_group_drawn(cx),
            "the Suggested label outlived its last suggestion"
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
