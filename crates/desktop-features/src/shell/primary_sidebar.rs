//! The primary navigation sidebar: a cached view the uncached shell places. It observes the
//! entities it renders (shell state, the Library route, the account runtime, the updater),
//! so it re-renders when one of them changes and is reused from its cache when only another
//! pane did. The Library route notifies on every query and page change, and the shell state on
//! every history step, so the sidebar re-renders only when a fact it shows changed.

use crate::features::resource_components::tag_icon;
use crate::features::sidebar::{
    EVALS_ICON_PATH, PROMPTS_ICON_PATH, USAGE_ICON_PATH, sidebar_divided_section, sidebar_frame,
    sidebar_labeled_section, sidebar_menu_item, sidebar_muted_foreground, sidebar_section,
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
use desktop_ui::primitives::button::{sidebar_icon_button, sidebar_row_icon_button};
use desktop_ui::tokens::SIDEBAR_MEASUREMENTS;
use gpui::{
    Action, AnyElement, Context, Entity, EventEmitter, FocusHandle, FontFeatures, Hsla,
    IntoElement, Render, SharedString, Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Placement, Sizable as _, h_flex,
    sidebar::{Sidebar, SidebarCollapsible, SidebarMenuItem},
};
use gpui_updater::{UpdateStatus, Updater};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PrimarySidebarEvent {
    ShowProject(String),
    ShowTag(String),
    OpenAccount,
    AddSuggestedProject(PathBuf),
    /// Stop suggesting a repository ("Don't suggest").
    DismissSuggestion(PathBuf),
}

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

pub(crate) struct PrimarySidebarView {
    shell_state: Entity<ShellState>,
    account_runtime: Entity<AccountRuntime>,
    updater: Entity<Updater>,
    workspace: WorkspaceSelection,
    projects: Vec<SidebarProject>,
    suggestions: Vec<SidebarSuggestion>,
    tags: Vec<engine::read_models::TagSummary>,
    tag_page: Option<String>,
    tags_expanded: bool,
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
            cx.observe(&account_runtime, {
                let mut attention = {
                    let account = account_runtime.read(cx);
                    account_needs_attention(
                        &account.state(),
                        account.session_expired(),
                        account.auth_error().is_some(),
                    )
                };
                move |_, account, cx| {
                    let account = account.read(cx);
                    let current = account_needs_attention(
                        &account.state(),
                        account.session_expired(),
                        account.auth_error().is_some(),
                    );
                    if current != attention {
                        attention = current;
                        cx.notify();
                    }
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

    fn follow_eval_runs(&mut self, handle: &LibraryRequestHandle, cx: &mut Context<Self>) {
        let runs = EvalRuns::for_library(handle, cx);
        let observed = cx.observe(&runs, |this, _, cx| {
            // On Route::Evals the run progress shows on the page strip, not the sidebar.
            if this.shell_state.read(cx).route() != Route::Evals {
                cx.notify();
            }
        });
        self.eval_runs = Some((runs, observed));
        cx.notify();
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

    fn render_tags(&self, on_library: bool, cx: &Context<Self>) -> Vec<SidebarMenuItem> {
        let listed = sidebar_tags(&self.tags, self.tags_expanded, self.tag_page.as_deref());
        let mut items = listed
            .shown
            .into_iter()
            .map(|tag| {
                let sidebar = cx.weak_entity();
                let name = tag.name.clone();
                let count = SharedString::from(tag.resource_count.to_string());
                let active = on_library && self.tag_page.as_deref() == Some(tag.name.as_str());
                sidebar_menu_item(tag.name.clone(), active, cx)
                    .id(keyed_id("primary-nav-tag", tag.name.clone()))
                    .py_1()
                    .icon(tag_icon())
                    .accessibility_label(sidebar_tag_label(tag))
                    .suffix(move |_, cx| {
                        div()
                            .text_xs()
                            .font_features(tabular_nums())
                            .text_color(sidebar_muted_foreground(cx))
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
            let muted = sidebar_muted_foreground(cx);
            let item = sidebar_menu_item(toggle, false, cx)
                .id("primary-nav-tags-toggle")
                .py_1()
                .icon(Icon::new(icon).text_color(muted))
                .label_style(gpui::StyleRefinement::default().text_color(muted))
                .on_click(move |_, _, cx| {
                    let _ = sidebar.update(cx, |sidebar, cx| {
                        sidebar.tags_expanded = !sidebar.tags_expanded;
                        cx.notify();
                    });
                });
            if self.tags_expanded {
                items.insert(0, item);
            } else {
                items.push(item);
            }
        }
        items
    }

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
        items.push(Self::render_add_project(root_focus, cx));
        items
    }

    fn render_add_project(root_focus: &FocusHandle, cx: &gpui::App) -> SidebarMenuItem {
        let focus = root_focus.clone();
        sidebar_menu_item(ADD_PROJECT_SIDEBAR_LABEL, false, cx)
            .id("primary-nav-add-project")
            .icon(Icon::new(IconName::Plus))
            .on_click(move |_, window, cx| {
                focus.dispatch_action(&ChooseProjectFolder, window, cx);
            })
    }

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
                let muted = sidebar_muted_foreground(cx);
                sidebar_menu_item(suggestion.name.clone(), false, cx)
                    .id(keyed_id("primary-nav-suggested-project", key.clone()))
                    // Match the 8px trailing glyph rail of tag counts and attention dots while
                    // giving the 20×20px button 4px breathing room inside the 28px row pill.
                    .pr_1()
                    .icon(Icon::new(IconName::FolderClosed).text_color(muted))
                    .label_style(gpui::StyleRefinement::default().text_color(muted))
                    .accessibility_label(labels.add)
                    .on_click(add)
                    .suffix(move |_, cx| {
                        let sidebar = sidebar.clone();
                        let path = path.clone();
                        sidebar_row_icon_button(
                            keyed_id("primary-nav-dismiss-suggestion", key.clone()),
                            dismiss_label.clone(),
                            Icon::new(IconName::Close),
                            cx,
                        )
                        .tooltip(dismiss_tooltip.clone())
                        .tooltip_placement(Placement::Right)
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
        let button = sidebar_icon_button(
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
            root_focus.dispatch_action(&ShowAbout, window, cx);
        });
        with_dot(button, pending.map(|_| cx.theme().primary))
    }
}

struct SuggestionLabels {
    add: SharedString,
    dismiss: SharedString,
    dismiss_tooltip: SharedString,
}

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

fn tabular_nums() -> FontFeatures {
    static TNUM: LazyLock<Arc<Vec<(String, u32)>>> =
        LazyLock::new(|| Arc::new(vec![("tnum".into(), 1)]));
    FontFeatures(TNUM.clone())
}

pub(crate) const ADD_PROJECT_SIDEBAR_LABEL: &str = "Add project";
pub(crate) const SUGGESTED_LABEL: &str = "Suggested";

const HELP_ICON_PATH: &str = "ui/circle-help.svg";

const fn update_pending_label(status: &UpdateStatus) -> Option<&'static str> {
    match status {
        UpdateStatus::Available(_) => Some("update available"),
        UpdateStatus::Staged(_) => Some("restart to finish updating"),
        _ => None,
    }
}

fn attention_dot(color: Hsla) -> gpui::Div {
    div().size_2().rounded_full().bg(color)
}

fn with_dot(button: impl IntoElement, color: Option<Hsla>) -> AnyElement {
    div()
        .relative()
        .child(button)
        .when_some(color, |this, color| {
            this.child(attention_dot(color).absolute().top(px(3.)).right(px(3.)))
        })
        .into_any_element()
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
                    gpui_component::spinner::Spinner::new()
                        .xsmall()
                        .into_any_element()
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

        let on_library = route == Route::Resources;
        let projects = self.render_projects(on_library, &root_focus, cx);
        let suggestions = self.render_suggestions(cx);
        let tags = self.render_tags(on_library, cx);
        let resource_item = Self::render_route_item(
            on_library
                && self.workspace == WorkspaceSelection::GlobalVault
                && self.tag_page.is_none(),
            "Resources",
            "primary-nav-resources",
            Icon::new(IconName::LayoutDashboard),
            ShowResources,
            root_focus.clone(),
            cx,
        );
        let prompts_item = Self::render_route_item(
            route == Route::Prompts,
            "Prompts",
            "primary-nav-prompts",
            Icon::empty().path(PROMPTS_ICON_PATH),
            ShowPrompts,
            root_focus.clone(),
            cx,
        );
        let contexts_item = Self::render_route_item(
            route == Route::Contexts,
            "Contexts",
            "primary-nav-contexts",
            Icon::new(IconName::FolderOpen),
            ShowContexts,
            root_focus.clone(),
            cx,
        );
        let discover_item = Self::render_route_item(
            route == Route::Discover,
            "Discover",
            "primary-nav-discover",
            Icon::new(IconName::Globe),
            ShowDiscover,
            root_focus.clone(),
            cx,
        );
        let usage_item = Self::render_route_item(
            route == Route::Usage,
            "Usage",
            "primary-nav-usage",
            Icon::empty().path(USAGE_ICON_PATH),
            ShowUsage,
            root_focus.clone(),
            cx,
        );
        let evals_item = self.render_evals_item(route, root_focus.clone(), cx);

        let footer_buttons = h_flex()
            .id("primary-sidebar-footer")
            .w_full()
            .px_1()
            .gap_1()
            .child(self.render_settings_button(root_focus.clone(), cx))
            .child(self.render_help_button(root_focus, cx));
        // Keep Insights (Usage, Evals) in primary navigation directly below Discover and above
        // Projects/Tags so growing lists scroll underneath without stranding routes in the footer.
        Sidebar::new("primary-navigation")
            .w(SIDEBAR_MEASUREMENTS.width(false))
            .collapsible(SidebarCollapsible::Offcanvas)
            .collapsed(false)
            .bg(background)
            .text_color(cx.theme().sidebar_foreground)
            .border_color(cx.theme().sidebar_border)
            .border_r_0()
            .child(sidebar_section(
                "Library navigation",
                [resource_item, prompts_item, contexts_item, discover_item],
            ))
            .child(sidebar_divided_section(
                "Insights",
                [usage_item, evals_item],
                cx,
            ))
            .child(sidebar_labeled_section("Projects", projects))
            .when(!suggestions.is_empty(), |sidebar| {
                sidebar.child(sidebar_labeled_section(SUGGESTED_LABEL, suggestions))
            })
            .when(!tags.is_empty(), |sidebar| {
                sidebar.child(crate::features::sidebar::sidebar_compact_labeled_section(
                    TAGS, tags,
                ))
            })
            .footer(footer_buttons)
    }
}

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

    /// Help opens About, where the version and updates are, rather than a menu of one item.
    #[gpui::test]
    fn the_footer_opens_settings_and_beside_it_help_opens_about(cx: &mut gpui::TestAppContext) {
        let (view, cx) = shell_window(cx);
        settle(cx);
        let settings = settings_item(cx);
        let help = footer_button("primary-nav-help", cx);
        assert!(settings.bounds().right() <= help.bounds().left());
        for (item, label, page) in [
            (settings, "Settings", SettingsPage::General),
            (help, "Help", SettingsPage::About),
        ] {
            assert_eq!(item.label(), Some(label));
            cx.simulate_click(item.bounds().center(), gpui::Modifiers::default());
            settle(cx);
            view.update_in(cx, |view, window, cx| {
                assert_eq!(view.route(cx), super::Route::Settings, "{label}");
                assert_eq!(view.settings_route.read(cx).page(), page, "{label}");
                // Settings has its own sidebar: go back for the next item.
                view.navigate_back(&crate::actions::NavigateBack, window, cx);
            });
            settle(cx);
        }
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
            assert_eq!(view.settings_route.read(cx).page(), SettingsPage::Account);
        });
    }

    #[gpui::test]
    fn each_sidebar_item_opens_its_route_and_is_then_the_selected_one(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::Route;
        // Top to bottom. The first is open at launch, so it is clicked last.
        const ITEMS: [(&str, &str, Route); 6] = [
            ("primary-nav-resources", "Resources", Route::Resources),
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
            drawn[5].bounds().bottom() <= add_project.bounds().top(),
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

    fn suggested_group_drawn(cx: &mut gpui::VisualTestContext) -> bool {
        redraw(cx);
        cx.update(|window, _| {
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .any(|node| {
                    node.role() == Some(gpui::Role::Group)
                        && node.label() == Some(super::SUGGESTED_LABEL)
                })
        })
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
