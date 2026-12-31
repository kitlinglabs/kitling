//! Settings page content as its own GPUI view, and the Settings navigation sidebar.
//!
//! Page changes, leaving Settings, and a harness's instructions link go to the shell as
//! [`SettingsEvent`]s, because they are recorded in navigation history.

use crate::actions::ShowSetup;
use crate::features::library_file::{LibraryFileView, Placement as LibraryFilePlacement};
use crate::features::menu::checked_items;
use crate::features::settings_layout::{
    SettingsGroup, settings_group, settings_panel, settings_row,
};
use crate::features::setup_undo::SetupUndoView;
use crate::features::sidebar::{
    attention_dot, sidebar_bottom_divided_section, sidebar_frame, sidebar_labeled_section,
    sidebar_menu_item, update_pending_label, waiting_count,
};
use crate::presenters::library_watch_error_message;
use crate::presenters::{display_settings_scan_timestamp, settings_last_checked_label};
use crate::routes::discover::sources::source_presenters::waiting_label;
use crate::routes::discover::sources::sources_state::SourcesState;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resources::resource_route::ResourceRoute;
use crate::routes::settings::account_view::{AccountView, account_needs_attention};
use crate::routes::settings::agent_setup_view::AgentSetupView;
use crate::routes::settings::agents_settings;
use crate::routes::settings::harnesses_view::{HarnessesEvent, HarnessesView};
use crate::routes::settings::help_presenters as help;
use crate::routes::settings::interrupted_changes::InterruptedChangesView;
use crate::routes::settings::settings_route::SettingsRoute;
use crate::routes::setup::setup_route::SetupRoute;
use crate::shell::app_window::sidebar_surface_policy::SidebarSurfaceMode;
use crate::shell::desktop_shell::MutationState;
use crate::shell::navigation::SettingsPage;
use desktop_app::editors::{self, Editor};
use desktop_app::library_session::LibraryWatchStatus;
use desktop_app::preference_writer;
use desktop_app::preferences::{LibraryLayout, ThemePreference};
use desktop_ui::primitives::button::{
    ButtonRole, CONTROL_HEIGHT, button as app_button, disclosure_button,
};
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::setting_row::SettingRow;
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{Tone as StatusTone, status_line};
use desktop_ui::tokens::{PAGE_GUTTER, SIDEBAR_MEASUREMENTS};
use domain::harness::HarnessId;
use gpui::{
    App, Axis, ClickEvent, Context, Div, Entity, EventEmitter, IntoElement, ObjectFit, Role,
    SharedString, Stateful, Subscription, Task, WeakEntity, Window, div, img, prelude::*, px,
};
use gpui_base::{RadioGroup, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    WindowExt as _,
    alert::Alert,
    button::Button,
    clipboard::Clipboard,
    h_flex,
    menu::DropdownMenu as _,
    notification::Notification,
    scroll::ScrollableElement as _,
    separator::Separator,
    sidebar::{Sidebar, SidebarMenuItem},
    switch::Switch,
    tooltip::Tooltip,
    v_flex,
};
use gpui_updater::UpdateStatus;
use runtime::preferences::{
    AgentEvalPolicy, AgentEvalSettings, AgentTranscriptPolicy, AgentWritePolicy,
};
use std::path::Path;
use std::sync::Arc;

const OPEN_FILES_IN: &str = "Open files in";
const SETTINGS_CONTENT_MAX_WIDTH: f32 = 740.;

/// The main region a Settings page renders in, scrolling with an overlay scrollbar: a column
/// centred beside the navigation, with the page's level 1 heading, an optional description, an
/// optional control above them, and the page body. The scrolling part is a scroll area
/// (`Role::ScrollView`), so verification knows a control its bottom edge cuts is reached by
/// scrolling.
pub(crate) fn settings_page(
    title: impl Into<SharedString>,
    description: Option<SharedString>,
    max_width: f32,
    leading: Option<gpui::AnyElement>,
    trailing: Option<gpui::AnyElement>,
    body: impl IntoElement,
    cx: &App,
) -> Stateful<Div> {
    let title = title.into();
    div()
        .id("settings-content")
        .role(Role::Main)
        .aria_label(title.clone())
        .flex()
        .flex_col()
        .flex_1()
        .size_full()
        .min_w_0()
        .child(
            div()
                .id("settings-scroll")
                .test_support()
                .role(Role::ScrollView)
                .flex()
                .flex_col()
                .size_full()
                .min_w_0()
                .child(
                    // The column keeps its content height (no shrinking to the viewport), so the
                    // scroll region measures the overflow and scrolls.
                    v_flex()
                        .flex_shrink_0()
                        .w_full()
                        .min_h_full()
                        .max_w(px(max_width))
                        .mx_auto()
                        .p(px(PAGE_GUTTER))
                        .gap_6()
                        .children(leading)
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_start()
                                .gap_4()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_1()
                                        .child(
                                            heading("settings-heading", title, 1)
                                                .text_xl()
                                                .font_semibold(),
                                        )
                                        .when_some(description, |this, description| {
                                            this.child(
                                                div()
                                                    .text_sm()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(description),
                                            )
                                        }),
                                )
                                .children(trailing),
                        )
                        .child(body),
                )
                .overflow_y_scrollbar(),
        )
}

/// A row whose description is a path in the monospace face, with an optional status line
/// below, and a copy button on the row's right-edge rail with the other rows' actions. The path
/// takes the row's whole width; where it still doesn't fit it is cut in the middle, keeping
/// both ends, and its tooltip and accessible description hold all of it.
fn settings_path_row(
    id: &'static str,
    title: &'static str,
    path: impl Into<SharedString>,
    copy_value: Option<SharedString>,
    status: Option<gpui::AnyElement>,
    cx: &App,
) -> SettingRow {
    let path = path.into();
    let tooltip = path.clone();
    SettingRow::new(id, title)
        .wide_description(true)
        .description(
            v_flex()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-path")))
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis_middle()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                        .child(path.clone()),
                )
                .children(status),
        )
        .accessibility_description(path)
        .when_some(copy_value, |row, value| {
            row.field(
                Clipboard::new(SharedString::from(format!("{id}-copy")))
                    .value(value)
                    .tooltip("Copy path")
                    .accessibility_label("Copy path")
                    .with_size(gpui_component::Size::Small),
            )
        })
}

pub(crate) fn settings_error(id: &'static str, error: SharedString) -> Alert {
    Alert::error(SharedString::from(format!("{id}-notice")), error)
}

/// The Software update row's description: what the updater is doing or found, in plain words.
/// A failed check says so and what to do, rather than repeating a status badge.
fn update_description(status: &UpdateStatus, notes: Option<SharedString>) -> SharedString {
    match status {
        UpdateStatus::Available(version) => notes.map_or_else(
            || format!("Version {version} is available.").into(),
            |notes| format!("Version {version} is available. {notes}").into(),
        ),
        UpdateStatus::Staged(version) => {
            format!("Version {version} is ready. Restart Kitling to use it.").into()
        }
        UpdateStatus::Errored(error) => UpdateProblem::from_error(error).message().into(),
        // Not checked yet: "Check now" says enough.
        UpdateStatus::Idle => SharedString::default(),
        UpdateStatus::Checking => "Checking for updates".into(),
        UpdateStatus::UpToDate => "Kitling is up to date.".into(),
        UpdateStatus::Downloading { .. } => "Downloading and verifying the update".into(),
        UpdateStatus::Installing => "Installing the update".into(),
    }
}

/// Why an update check or install did not finish, read once from the updater's error so the
/// row's words and tone both follow the kind of failure rather than its customer copy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UpdateProblem {
    /// The release feed answered 404: nothing is published yet, which is expected before the
    /// first release rather than a failure.
    FeedNotPublished,
    RateLimited,
    DownloadMissing,
    Unsupported,
    FailedVerification,
    InstallFailed,
    Unreachable,
}

impl UpdateProblem {
    fn from_error(error: &str) -> Self {
        let status = error
            .strip_prefix("http error: ")
            .and_then(|request| {
                request
                    .strip_prefix("GET ")
                    .and_then(|request| request.rsplit_once(" -> "))
                    // The updater's HTTP client names the answer itself.
                    .or_else(|| request.rsplit_once(": http status: "))
            })
            .and_then(|(url, code)| Some((url, code.parse::<u16>().ok()?)));
        match status {
            Some((_, 403 | 429)) => Self::RateLimited,
            Some((url, 404)) if url.ends_with("/releases/latest") => Self::FeedNotPublished,
            Some((_, 404)) => Self::DownloadMissing,
            _ if error.starts_with("failed to parse release metadata")
                || error.starts_with("no release asset matched")
                || error.starts_with("update install is not supported") =>
            {
                Self::Unsupported
            }
            _ if error.starts_with("checksum mismatch")
                || error.starts_with("signature verification failed")
                || error.starts_with("verification policy not satisfied") =>
            {
                Self::FailedVerification
            }
            _ if error.starts_with("install failed") => Self::InstallFailed,
            _ => Self::Unreachable,
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::FeedNotPublished => "Updates will be available after the first release.",
            Self::RateLimited => "GitHub is limiting update requests right now. Try again later.",
            Self::DownloadMissing => {
                "The update download is missing from this release. Try again later."
            }
            Self::Unsupported => "This release can’t be installed on this Mac.",
            Self::FailedVerification => "The download failed verification and wasn’t installed.",
            Self::InstallFailed => "Couldn’t install the update.",
            Self::Unreachable => {
                "Couldn’t reach GitHub to update Kitling. Check your connection and try again."
            }
        }
    }

    const fn tone(self) -> StatusTone {
        match self {
            Self::FeedNotPublished => StatusTone::Neutral,
            Self::RateLimited
            | Self::DownloadMissing
            | Self::Unsupported
            | Self::FailedVerification
            | Self::InstallFailed
            | Self::Unreachable => StatusTone::Error,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SettingsEvent {
    ShowPage(SettingsPage),
    Leave,
    OpenInstructions(HarnessId),
    ShowSourceMembers(crate::routes::library::library_route::SourceFilter),
}

const fn watch_error(status: &LibraryWatchStatus) -> Option<&'static str> {
    match status {
        LibraryWatchStatus::Error(error) => Some(library_watch_error_message(*error)),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum LogsSave {
    #[default]
    Idle,
    Saving,
    Saved(std::path::PathBuf),
    Failed(String),
}

#[derive(Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a snapshot compared whole, not a set of states"
)]
struct ShownFacts {
    data_root: Option<std::path::PathBuf>,
    watch_error: Option<&'static str>,
    attached: bool,
    source_scan_busy: bool,
    source_scan_error: bool,
    source_scan_status: String,
    mutation_busy: bool,
    detail_error: bool,
}

impl ShownFacts {
    fn read(
        library: &Entity<LibrarySessionController>,
        setup_route: &Entity<SetupRoute>,
        mutation_state: &Entity<MutationState>,
        resource_route: &Entity<ResourceRoute>,
        cx: &App,
    ) -> Self {
        let library = library.read(cx);
        Self {
            data_root: library.data_root().map(Path::to_path_buf),
            watch_error: watch_error(library.session().read(cx).status()),
            attached: library.session().read(cx).subscription().is_some(),
            source_scan_busy: library.source_scan_busy(cx),
            source_scan_error: setup_route.read(cx).session().source_scan_error().is_some(),
            source_scan_status: library.source_scan_status_label(cx),
            mutation_busy: mutation_state.read(cx).is_busy(),
            detail_error: resource_route.read(cx).inspector().error().is_some(),
        }
    }
}

pub(crate) struct SettingsView {
    settings_route: Entity<SettingsRoute>,
    library: Entity<LibrarySessionController>,
    library_route: Entity<LibraryRoute>,
    setup_route: Entity<SetupRoute>,
    mutation_state: Entity<MutationState>,
    resource_route: Entity<ResourceRoute>,
    account: Entity<AccountView>,
    harnesses: Entity<HarnessesView>,
    sources: Entity<super::sources_settings::SourcesSettingsView>,
    library_file: Entity<LibraryFileView>,
    undo: Entity<SetupUndoView>,
    interrupted_changes: Entity<InterruptedChangesView>,
    agent_setup: Entity<AgentSetupView>,
    agent_eval_budget: Entity<super::agent_eval_budget::AgentEvalBudgetView>,
    kitling_skill: Entity<super::kitling_skill_view::KitlingSkillView>,
    evals: Option<Entity<super::evals_settings_view::EvalsSettingsView>>,
    /// Harnesses › Advanced and Agent access › Troubleshooting, closed until asked for.
    checks_open: bool,
    troubleshooting_open: bool,
    shown_page: SettingsPage,
    /// What this view last drew from the Library session, Setup, mutation and Resources
    /// state; their notifications re-render it only when this changes.
    shown_facts: ShownFacts,
    sidebar: Entity<SettingsSidebarView>,
    logs: LogsSave,
    logs_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

/// What Settings › Evals says in place of its harnesses until Setup delivers to one, and its
/// one action: Finish setup before Setup is confirmed, Choose harnesses while none is chosen.
pub(crate) const fn evals_setup_notice(
    stage: desktop_app::setup_stage::SetupStage,
) -> Option<(&'static str, &'static str)> {
    use super::harness_presenters::NO_HARNESSES_CHOSEN;
    use desktop_app::setup_stage::SetupStage;
    match stage {
        SetupStage::NotSetUp => Some((NO_HARNESSES_CHOSEN, crate::presenters::FINISH_SETUP)),
        SetupStage::LibraryOnly => Some((NO_HARNESSES_CHOSEN, crate::presenters::CHOOSE_HARNESSES)),
        SetupStage::Delivering => None,
    }
}

impl SettingsView {
    /// Settings › Evals: until Setup delivers to a harness, a notice in place of the harnesses
    /// evals run in, leading to Setup or to Settings › Harnesses.
    fn render_evals_settings(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let stage = desktop_app::setup_stage::SetupStageModel::get(cx)
            .read(cx)
            .stage();
        if let Some((title, action)) = evals_setup_notice(stage) {
            let button =
                desktop_ui::primitives::button::button("evals-settings-setup", ButtonRole::Primary)
                    .label(action);
            let button = if stage == desktop_app::setup_stage::SetupStage::NotSetUp {
                button.on_click(|_, window, cx| window.dispatch_action(Box::new(ShowSetup), cx))
            } else {
                let route = self.settings_route.clone();
                button.on_click(move |_, _, cx| {
                    route.update(cx, |route, cx| route.set_page(SettingsPage::Harnesses, cx));
                })
            };
            return desktop_ui::primitives::notice::Notice::new("evals-settings-notice", title)
                .action(button)
                .into_any_element();
        }
        // Built by the route observer before Evals first shows.
        self.evals
            .clone()
            .map_or_else(|| div().into_any_element(), IntoElement::into_any_element)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "each child view and its subscription, in order"
    )]
    pub(crate) fn new(
        settings_route: Entity<SettingsRoute>,
        library: Entity<LibrarySessionController>,
        resource_route: Entity<ResourceRoute>,
        catalog: Arc<engine::harness_catalog::HarnessCatalog>,
        surface_mode: SidebarSurfaceMode,
        cx: &mut Context<Self>,
    ) -> Self {
        let (library_route, setup_route, mutation_state) = {
            let library = library.read(cx);
            (
                library.library_route().clone(),
                library.setup_route().clone(),
                library.mutation_state().clone(),
            )
        };
        let account = cx.new(|cx| AccountView::new(settings_route.clone(), cx));
        let harnesses = cx.new(|cx| {
            HarnessesView::new(
                &library,
                settings_route.clone(),
                library
                    .read(cx)
                    .install()
                    .read(cx)
                    .harness_plugins()
                    .clone(),
                catalog,
                cx,
            )
        });
        let agent_setup = cx.new(|cx| AgentSetupView::new(&settings_route, cx));
        let agent_eval_budget = cx.new(|cx| {
            super::agent_eval_budget::AgentEvalBudgetView::new(
                settings_route.clone(),
                Some(library.clone()),
                cx,
            )
        });
        let kitling_skill =
            cx.new(|cx| super::kitling_skill_view::KitlingSkillView::new(library.clone(), cx));
        let sources = cx.new(|cx| {
            super::sources_settings::SourcesSettingsView::new(
                library.clone(),
                resource_route.downgrade(),
                cx,
            )
        });
        let library_file =
            cx.new(|cx| LibraryFileView::new(library.clone(), LibraryFilePlacement::Settings, cx));
        let undo = cx.new(|cx| SetupUndoView::new(library.clone(), cx));
        let account_runtime = settings_route.read(cx).account_runtime();
        let interrupted_changes = cx.new(|cx| InterruptedChangesView::new(library.clone(), cx));
        let parent = cx.weak_entity();
        let sources_state = library.read(cx).sources().clone();
        let sidebar = cx.new(|cx| {
            SettingsSidebarView::new(
                settings_route.clone(),
                sources_state,
                parent,
                surface_mode,
                cx,
            )
        });
        let requests = library.read(cx).requests().clone();
        let library_status = library_route.read(cx).status().clone();
        let setup_stage = desktop_app::setup_stage::SetupStageModel::get(cx);
        let subscriptions = vec![
            // Settings › Evals offers harnesses only once Setup delivers to one.
            cx.observe(&setup_stage, |_, _, cx| cx.notify()),
            // General shows the list only while a change waits.
            cx.observe(&interrupted_changes, |_, _, cx| cx.notify()),
            cx.observe(&undo, |_, _, cx| cx.notify()),
            // General leads with the account while it needs attention.
            cx.observe(&account_runtime, |_, _, cx| cx.notify()),
            // The route forwards the updater's notifications, so observing it covers update
            // status.
            cx.observe(&settings_route, |view, route, cx| {
                let page = route.read(cx).page();
                if page == SettingsPage::Evals && view.shown_page != SettingsPage::Evals {
                    view.show_evals(cx);
                }
                view.shown_page = page;
                // A finished Save logs says so until About is left.
                if page != SettingsPage::About && view.logs != LogsSave::Saving {
                    view.logs = LogsSave::Idle;
                }
                cx.notify();
            }),
            cx.observe(&library, |view, _, cx| view.refresh_facts(cx)),
            cx.observe(&requests, |view, _, cx| {
                if view.shown_page == SettingsPage::Agents {
                    cx.notify();
                }
            }),
            cx.observe(&setup_route, |view, _, cx| {
                view.refresh_facts(cx);
            }),
            cx.observe(&library_status, |_, _, cx| cx.notify()),
            cx.observe(&mutation_state, |view, _, cx| view.refresh_facts(cx)),
            cx.observe(&resource_route, |view, _, cx| view.refresh_facts(cx)),
            cx.subscribe(&harnesses, |_, _, event, cx| match *event {
                HarnessesEvent::OpenInstructions(harness) => {
                    cx.emit(SettingsEvent::OpenInstructions(harness));
                }
            }),
            cx.subscribe(&sources, |_, _, event, cx| match event {
                super::sources_settings::SourcesEvent::ShowMembers(filter) => {
                    cx.emit(SettingsEvent::ShowSourceMembers(filter.clone()));
                }
            }),
        ];
        let shown_page = settings_route.read(cx).page();
        let shown_facts =
            ShownFacts::read(&library, &setup_route, &mutation_state, &resource_route, cx);
        let mut view = Self {
            shown_page,
            shown_facts,
            settings_route,
            library,
            library_route,
            setup_route,
            mutation_state,
            resource_route,
            account,
            harnesses,
            sources,
            library_file,
            undo,
            interrupted_changes,
            agent_setup,
            agent_eval_budget,
            kitling_skill,
            evals: None,
            checks_open: false,
            troubleshooting_open: false,
            sidebar,
            logs: LogsSave::Idle,
            logs_task: None,
            _subscriptions: subscriptions,
        };
        if shown_page == SettingsPage::Evals {
            view.show_evals(cx);
        }
        view
    }

    fn show_evals(&mut self, cx: &mut Context<Self>) {
        let handle = self.library.read(cx).request_handle(cx);
        match &self.evals {
            Some(evals) => evals.update(cx, |evals, cx| evals.reload_saved(handle, cx)),
            None => {
                self.evals = Some(
                    cx.new(|cx| super::evals_settings_view::EvalsSettingsView::new(handle, cx)),
                );
            }
        }
    }

    fn save_logs(&mut self, cx: &mut Context<Self>) {
        if self.logs == LogsSave::Saving {
            return;
        }
        self.logs = LogsSave::Saving;
        cx.notify();
        let help = desktop_app::host::Host::get(cx).help;
        let today = crate::features::relative_time::today(cx);
        self.logs_task = Some(cx.spawn(async move |view, cx| {
            let saved = cx
                .background_spawn(async move {
                    let saved = help.save_logs(today);
                    if let Ok(path) = &saved {
                        help.show_in_finder(path);
                    }
                    saved
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.logs = match saved {
                    Ok(path) => LogsSave::Saved(path),
                    Err(error) => LogsSave::Failed(error),
                };
                cx.notify();
            });
        }));
    }

    fn report_problem(&self, window: &Window, cx: &mut Context<Self>) {
        let status = self
            .library_route
            .read(cx)
            .model()
            .library_status_read_model
            .clone();
        super::report_problem_sheet::open(status.as_deref(), None, window, cx);
    }

    pub(crate) const fn sidebar(&self) -> &Entity<SettingsSidebarView> {
        &self.sidebar
    }

    fn mutation_busy(&self, cx: &App) -> bool {
        self.mutation_state.read(cx).is_busy()
    }

    fn refresh_facts(&mut self, cx: &mut Context<Self>) {
        let facts = ShownFacts::read(
            &self.library,
            &self.setup_route,
            &self.mutation_state,
            &self.resource_route,
            cx,
        );
        if facts != self.shown_facts {
            self.shown_facts = facts;
            cx.notify();
        }
    }

    fn change_setup(
        &self,
        change: preference_writer::SetupPreferenceChange,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), preference_writer::PreferenceError>> {
        self.settings_route
            .update(cx, |settings, cx| settings.change_setup(change, cx))
    }

    fn set_adopt_harness_plugins(&self, enabled: bool, cx: &mut Context<Self>) {
        if self
            .settings_route
            .read(cx)
            .preferences()
            .setup
            .adopt_harness_plugins
            == enabled
        {
            return;
        }
        drop(self.change_setup(
            preference_writer::SetupPreferenceChange::AdoptHarnessPlugins(enabled),
            cx,
        ));
    }

    fn set_launch_at_login(&self, enabled: bool, window: &Window, cx: &mut Context<Self>) {
        if self
            .settings_route
            .read(cx)
            .preferences()
            .setup
            .launch_at_login
            == enabled
            && self
                .settings_route
                .read(cx)
                .preferences()
                .setup_error
                .is_none()
        {
            return;
        }
        let saved = self.change_setup(
            preference_writer::SetupPreferenceChange::LaunchAtLogin(enabled),
            cx,
        );
        // The login item and preference file are written in the background; report the outcome
        // once the write settles.
        cx.spawn_in(window, async move |_, cx| {
            let result = saved.await;
            let _ = cx.update(|window, cx| match result {
                Ok(()) => window.push_notification(
                    Notification::success(if enabled {
                        "Kitling will start at login."
                    } else {
                        "Kitling will no longer start at login."
                    }),
                    cx,
                ),
                Err(error) => window.push_notification(
                    Notification::error(crate::presenters::preference_error_message(&error)),
                    cx,
                ),
            });
        })
        .detach();
    }

    fn set_theme_preference(
        &self,
        preference: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_route.update(cx, |settings, cx| {
            settings.set_theme(preference, window, cx);
        });
    }

    fn check_for_update(&self, cx: &mut Context<Self>) {
        let updater = self.settings_route.read(cx).updater();
        updater.update(cx, gpui_updater::Updater::check);
    }

    fn install_update(&self, cx: &mut Context<Self>) {
        let updater = self.settings_route.read(cx).updater();
        updater.update(cx, gpui_updater::Updater::download_and_install);
    }

    fn restart_after_update(&self, cx: &mut Context<Self>) {
        let updater = self.settings_route.read(cx).updater();
        updater.update(cx, |updater, cx| updater.restart(cx));
    }

    fn render_data_refresh_status(
        &self,
        refresh_available: bool,
        cx: &Context<Self>,
    ) -> SettingRow {
        let library = self.library.read(cx);
        let source_scan_busy = library.source_scan_busy(cx);
        let source_scan_error = self
            .setup_route
            .read(cx)
            .session()
            .source_scan_error()
            .is_some();
        let source_scan_status = library.source_scan_status_label(cx);
        let exact_scan_timestamp = source_scan_status
            .strip_prefix("Last checked ")
            .map(ToOwned::to_owned);
        let displayed_scan_status = exact_scan_timestamp.as_deref().map_or_else(
            || source_scan_status.clone(),
            display_settings_scan_timestamp,
        );
        let scan_status_label = settings_last_checked_label(&source_scan_status);
        let refresh_tooltip = if exact_scan_timestamp.is_some() {
            format!("Check your harnesses for changes. {scan_status_label}")
        } else {
            "Check your harnesses for changes".to_owned()
        };
        SettingRow::new("source-check-status-row", "Last check")
            .description(
                div()
                    .id("source-check-status")
                    .role(Role::Status)
                    .child(announce("source-check-status", scan_status_label.clone()))
                    .aria_label(scan_status_label)
                    .when(source_scan_error, |this| this.text_color(cx.theme().danger))
                    .child(displayed_scan_status),
            )
            .field(
                app_button("check-ai-tools-settings", ButtonRole::Neutral)
                    .label("Check now")
                    .loading(source_scan_busy)
                    .disabled(!refresh_available || source_scan_busy)
                    .tooltip(refresh_tooltip)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.library
                            .update(cx, |library, cx| library.reload(window, cx));
                    })),
            )
    }

    fn render_usage_history_settings(&self, cx: &Context<Self>) -> SettingRow {
        SettingRow::new("usage-history-group", "Usage history").field(
            app_button("clear-usage-history", ButtonRole::Destructive)
                .label("Clear history")
                .disabled(
                    self.library
                        .read(cx)
                        .session()
                        .read(cx)
                        .subscription()
                        .is_none()
                        || self.mutation_busy(cx),
                )
                .tooltip("Clear saved usage history")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.request_clear_activity_history(window, cx);
                })),
        )
    }

    /// Rows few people need, behind a disclosure of their own.
    fn render_advanced(
        id: &'static str,
        label: &'static str,
        open: bool,
        toggle: fn(&mut Self),
        group: impl FnOnce() -> SettingsGroup,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap_2()
            .items_start()
            .child(
                disclosure_button(id, label, open, cx)
                    .ml_neg_2p5()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        toggle(this);
                        cx.notify();
                    })),
            )
            .when(open, |this| this.child(group()))
    }

    fn render_harness_checks_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        let refresh_available = self.library.read(cx).data_root().is_some();
        settings_group("settings-section-Harness checks")
            .accessibility_label("Harness checks")
            .child(settings_row(
                "automatic-source-checks-group",
                "Check automatically",
                "Checks supported harness folders when their files change.",
                Switch::new("automatic-source-checks")
                    .checked(
                        self.settings_route
                            .read(cx)
                            .preferences()
                            .setup
                            .automatic_source_checks,
                    )
                    .accessibility_label("Check automatically")
                    .tooltip("Toggle automatic harness checks")
                    .on_click(cx.listener(|this, enabled: &bool, _, cx| {
                        this.settings_route.update(cx, |settings, cx| {
                            settings.set_automatic_source_checks(*enabled, cx);
                        });
                    })),
            ))
            .child(Separator::horizontal())
            .child(self.render_data_refresh_status(refresh_available, cx))
    }

    fn render_harness_plugins_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        use super::harness_presenters::{BRING_IN_PLUGINS, BRING_IN_PLUGINS_DETAIL};
        settings_panel("Plugins").child(settings_row(
            "adopt-harness-plugins-group",
            BRING_IN_PLUGINS,
            BRING_IN_PLUGINS_DETAIL,
            Switch::new("adopt-harness-plugins")
                .checked(
                    self.settings_route
                        .read(cx)
                        .preferences()
                        .setup
                        .adopt_harness_plugins,
                )
                .accessibility_label(BRING_IN_PLUGINS)
                .tooltip("Toggle bringing in plugins")
                .on_click(cx.listener(|this, enabled: &bool, _, cx| {
                    this.set_adopt_harness_plugins(*enabled, cx);
                })),
        ))
    }

    /// What the app does by itself: the editor it opens files in, starting at login, and the
    /// usage it keeps.
    fn render_app_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        settings_panel("App")
            .when_some(self.render_editor_setting(cx), |this, row| {
                this.child(row).child(Separator::horizontal())
            })
            .when(cfg!(target_os = "macos"), |this| {
                this.child(
                    SettingRow::new("launch-at-login-group", "Open at login").field(
                        Switch::new("launch-at-login")
                            .checked(
                                self.settings_route
                                    .read(cx)
                                    .preferences()
                                    .setup
                                    .launch_at_login,
                            )
                            .accessibility_label("Open at login")
                            .tooltip("Toggle Kitling launch at login")
                            .on_click(cx.listener(|this, enabled: &bool, window, cx| {
                                this.set_launch_at_login(*enabled, window, cx);
                            })),
                    ),
                )
                .child(Separator::horizontal())
            })
            .child(self.render_usage_history_settings(cx))
            .when_some(
                self.settings_route
                    .read(cx)
                    .preferences()
                    .setup_error
                    .clone(),
                |this, error| this.child(settings_error("launch-at-login-error", error)),
            )
    }

    /// The Library row's status line, shown only while something needs attention: the row's
    /// trailing side keeps only actions, so it never outgrows its panel.
    fn render_library_status(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let error = watch_error(self.library.read(cx).session().read(cx).status())?;
        Some(
            status_line(
                "library-status",
                error,
                StatusTone::Error,
                IconName::TriangleAlert,
                cx,
            )
            .into_any_element(),
        )
    }

    fn render_library_actions(&self, cx: &Context<Self>) -> impl IntoElement {
        let library = self.library.read(cx);
        let reveal_path = library.data_root().map(Path::to_path_buf);
        let watch_needs_retry = watch_error(library.session().read(cx).status()).is_some();
        let reveal_label = if cfg!(target_os = "macos") {
            "Show in Finder"
        } else {
            "Show in folder"
        };

        h_flex()
            .flex_shrink_0()
            .gap_2()
            .when(watch_needs_retry, |this| {
                let view = cx.weak_entity();
                this.child(
                    crate::routes::library::library_collection_view::retry_refresh_button(
                        "settings-retry-refresh",
                        move |window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.library
                                    .update(cx, |library, cx| library.reload(window, cx));
                            });
                        },
                        cx,
                    ),
                )
            })
            .when_some(reveal_path, |this, path| {
                this.child(
                    app_button("show-library-in-finder", ButtonRole::Neutral)
                        .label(reveal_label)
                        .on_click(move |_, _, cx| cx.reveal_path(&path)),
                )
            })
    }

    fn render_library_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        settings_panel("Library")
            .child(
                SettingRow::new("library-location-group", "Your Library")
                    .when_some(self.render_library_status(cx), SettingRow::description)
                    .field(self.render_library_actions(cx)),
            )
            .child(Separator::horizontal())
            .child(self.library_file.clone())
            .child(Separator::horizontal())
            .child(
                SettingRow::new("setup-again-row", "Setup").field(
                    h_flex()
                        .gap_2()
                        .children(SetupUndoView::button(&self.undo, cx))
                        .child(
                            app_button("settings-run-setup-again", ButtonRole::Neutral)
                                .label("Run setup again")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(ShowSetup), cx);
                                }),
                        ),
                ),
            )
            .when(self.undo.read(cx).has_result(), |this| {
                this.child(self.undo.clone())
            })
    }

    fn render_general_settings(&self, cx: &Context<Self>) -> impl IntoElement {
        // The sidebar's "account needs attention" leads here, so the account then comes first.
        let attention = account_attention(self.settings_route.read(cx), cx);
        v_flex()
            .gap_6()
            .when(!self.interrupted_changes.read(cx).is_empty(), |this| {
                this.child(self.interrupted_changes.clone())
            })
            .when(attention, |this| this.child(self.account.clone()))
            .child(self.render_appearance_settings(cx))
            .child(self.render_library_settings(cx))
            .child(self.render_app_settings(cx))
            .when(!attention, |this| this.child(self.account.clone()))
    }

    /// Which app a button such as "Open in Cursor" opens files in. Without a code editor on this
    /// Mac there is nothing to choose: files open in its text editor.
    fn render_editor_setting(&self, cx: &Context<Self>) -> Option<SettingRow> {
        let found = desktop_app::host::Host::get(cx).editors.found();
        let automatic = editors::automatic_editor(&found)?;
        // One chosen earlier and since uninstalled is Automatic again.
        let current = self
            .settings_route
            .read(cx)
            .preferences()
            .editor
            .filter(|editor| found.installed.contains(editor));
        let description = current.map_or_else(
            || {
                format!(
                    "{} for code and Markdown, your text editor for plain text.",
                    automatic.name()
                )
            },
            |editor| format!("{} for every file.", editor.name()),
        );
        let label = |editor: Option<Editor>| editor.map_or("Automatic", Editor::name);
        let view = cx.weak_entity();
        let menu = app_button("settings-editor", ButtonRole::Neutral)
            .label(label(current))
            .outline()
            .dropdown_caret(true)
            .accessibility_label(format!("{OPEN_FILES_IN}, {}", label(current)))
            .dropdown_menu(move |popup, _, _| {
                let choices =
                    std::iter::once(None).chain(found.installed.iter().copied().map(Some));
                let view = view.clone();
                checked_items(
                    popup,
                    choices,
                    |choice| *choice == current,
                    |choice| label(*choice),
                    move |choice, _, cx| {
                        let _ = view.update(cx, |view, cx| {
                            view.settings_route
                                .update(cx, |settings, cx| settings.set_editor(choice, cx));
                        });
                    },
                )
            });
        Some(settings_row(
            "settings-editor-row",
            OPEN_FILES_IN,
            description,
            menu,
        ))
    }

    fn set_agent_writes(&self, policy: AgentWritePolicy, cx: &mut Context<Self>) {
        self.settings_route
            .update(cx, |settings, cx| settings.set_agent_writes(policy, cx));
    }

    fn set_agent_evals(&self, change: impl FnOnce(&mut AgentEvalSettings), cx: &mut Context<Self>) {
        self.settings_route.update(cx, |settings, cx| {
            let mut evals = settings.preferences().agent_evals;
            change(&mut evals);
            settings.set_agent_evals(evals, cx);
        });
    }

    fn render_agents_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        let preferences = self.settings_route.read(cx).preferences();
        let policy = preferences.agent_writes;
        let policy_error = preferences.agent_writes_error.clone();
        let evals = preferences.agent_evals;
        let evals_error = preferences.agent_evals_error.clone();
        settings_panel("Permissions")
            .child(settings_row(
                "agent-writes-group",
                agents_settings::AGENT_WRITES_LABEL,
                agents_settings::AGENT_WRITES_DESCRIPTION,
                Switch::new("agent-writes")
                    .checked(agents_settings::agent_writes_on(policy))
                    .accessibility_label(agents_settings::AGENT_WRITES_LABEL)
                    .tooltip("Toggle whether agents can change skills")
                    .on_click(cx.listener(|this, enabled: &bool, _, cx| {
                        let policy = if *enabled {
                            AgentWritePolicy::On
                        } else {
                            AgentWritePolicy::Off
                        };
                        this.set_agent_writes(policy, cx);
                    })),
            ))
            .when_some(policy_error, |this, error| {
                this.child(settings_error("agent-writes-error", error))
            })
            .child(Separator::horizontal())
            .child(settings_row(
                "agent-evals-group",
                agents_settings::AGENT_EVALS_LABEL,
                agents_settings::AGENT_EVALS_DESCRIPTION,
                Switch::new("agent-evals")
                    .checked(evals.evals_on())
                    .accessibility_label(agents_settings::AGENT_EVALS_LABEL)
                    .tooltip("Toggle whether agents can run evals")
                    .on_click(cx.listener(|this, enabled: &bool, _, cx| {
                        let enabled = *enabled;
                        this.set_agent_evals(
                            |settings| {
                                settings.evals = if enabled {
                                    AgentEvalPolicy::On
                                } else {
                                    AgentEvalPolicy::Off
                                };
                            },
                            cx,
                        );
                    })),
            ))
            .when(evals.evals_on(), |this| {
                this.child(Separator::horizontal()).child(settings_row(
                    "agent-transcripts-group",
                    agents_settings::AGENT_TRANSCRIPTS_LABEL,
                    agents_settings::AGENT_TRANSCRIPTS_DESCRIPTION,
                    Switch::new("agent-transcripts")
                        .checked(evals.transcripts_on())
                        .accessibility_label(agents_settings::AGENT_TRANSCRIPTS_LABEL)
                        .tooltip("Toggle whether agents can read eval transcripts")
                        .on_click(cx.listener(|this, enabled: &bool, _, cx| {
                            let enabled = *enabled;
                            this.set_agent_evals(
                                |settings| {
                                    settings.transcripts = if enabled {
                                        AgentTranscriptPolicy::On
                                    } else {
                                        AgentTranscriptPolicy::Off
                                    };
                                },
                                cx,
                            );
                        })),
                ))
            })
            .when_some(evals_error, |this, error| {
                this.child(settings_error("agent-evals-error", error))
            })
            .child(Separator::horizontal())
            .child(self.kitling_skill.clone())
    }

    fn render_troubleshooting_settings(cx: &Context<Self>) -> SettingsGroup {
        let socket = agents_settings::socket_path(cx);
        let socket_copy = socket
            .as_deref()
            .map(|path| SharedString::from(path.display().to_string()));
        let state = cx
            .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
            .map(|supervisor| {
                let (label, tone) =
                    agents_settings::socket_state_label(&supervisor.cli_socket_status());
                status_line("agent-socket-status", label, tone, tone.icon(), cx).into_any_element()
            });
        settings_group("settings-section-Troubleshooting")
            .accessibility_label(TROUBLESHOOTING)
            .child(settings_path_row(
                "agent-socket-row",
                "CLI socket",
                agents_settings::socket_path_label(
                    socket.as_deref(),
                    crate::routes::resources::resource_presenters::display_home(cx).as_deref(),
                ),
                socket_copy,
                state,
                cx,
            ))
    }

    fn render_theme_choice(&self, cx: &Context<Self>) -> RadioGroup {
        let selected = self.settings_route.read(cx).preferences().theme;
        RadioGroup::new("theme-preference-group")
            .aria_label("Theme")
            .axis(Axis::Horizontal)
            .flex()
            .gap_1()
            .children(ThemePreference::ALL.map(|preference| {
                let select = cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_theme_preference(preference, window, cx);
                });
                choice(
                    ("theme-preference-option", preference.index()),
                    preference.label(),
                    preference == selected,
                    false,
                    cx,
                )
                .h(px(CONTROL_HEIGHT))
                .px_3()
                .flex()
                .items_center()
                .text_sm()
                .on_change(move |_, event, window, cx| select(event, window, cx))
                .child(preference.label())
            }))
    }

    fn render_library_layout_choice(&self, cx: &Context<Self>) -> RadioGroup {
        let selected = self.settings_route.read(cx).preferences().library_layout;
        RadioGroup::new("library-layout-group")
            .aria_label("Library layout")
            .axis(Axis::Horizontal)
            .flex()
            .gap_1()
            .children(LibraryLayout::ALL.map(|layout| {
                let select = cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.settings_route.update(cx, |settings, cx| {
                        settings.set_library_layout(layout, cx);
                    });
                });
                choice(
                    ("library-layout-option", layout.index()),
                    layout.label(),
                    layout == selected,
                    false,
                    cx,
                )
                .h(px(CONTROL_HEIGHT))
                .px_3()
                .flex()
                .items_center()
                .text_sm()
                .on_change(move |_, event, window, cx| select(event, window, cx))
                .child(layout.label())
            }))
    }

    fn render_appearance_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        settings_panel("Appearance")
            .child(
                SettingRow::new("theme-preference-row", "Theme")
                    .field(self.render_theme_choice(cx)),
            )
            .child(Separator::horizontal())
            .child(
                SettingRow::new("library-layout-row", "Library layout")
                    .field(self.render_library_layout_choice(cx)),
            )
            .when_some(
                self.settings_route
                    .read(cx)
                    .preferences()
                    .theme_error
                    .clone(),
                |this, error| this.child(settings_error("theme-preference-error", error)),
            )
    }

    fn update_action(status: &UpdateStatus, cx: &Context<Self>) -> Option<Button> {
        match status {
            UpdateStatus::Available(_) => Some(
                app_button("about-update-install", ButtonRole::Primary)
                    .label("Install update")
                    .on_click(cx.listener(|this, _, _, cx| this.install_update(cx))),
            ),
            UpdateStatus::Staged(_) => Some(
                app_button("about-update-restart", ButtonRole::Primary)
                    .label("Restart now")
                    .on_click(cx.listener(|this, _, _, cx| this.restart_after_update(cx))),
            ),
            _ if !status.is_busy() => Some(
                app_button("about-update-check", ButtonRole::Neutral)
                    .label("Check now")
                    .on_click(cx.listener(|this, _, _, cx| this.check_for_update(cx))),
            ),
            _ => None,
        }
    }

    fn update_status_description(
        status: &UpdateStatus,
        description: SharedString,
        cx: &App,
    ) -> gpui::AnyElement {
        // The description is the status, announced as it changes; only real failures show an
        // error mark, aligned to the first line at the same text_sm() size as every other row.
        let error_tone = match status {
            UpdateStatus::Errored(error) => {
                let tone = UpdateProblem::from_error(error).tone();
                (tone != StatusTone::Neutral).then_some(tone)
            }
            _ => None,
        };
        match error_tone {
            Some(tone) => h_flex()
                .id("about-update-status")
                .test_support()
                .role(Role::Status)
                .aria_label(description.clone())
                .items_start()
                .gap_1p5()
                .text_sm()
                .child(announce("about-update-status", description.clone()))
                .child(
                    Icon::new(tone.icon())
                        .size_4()
                        .flex_none()
                        .mt_0p5()
                        .text_color(tone.text_color(cx)),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_color(tone.text_color(cx))
                        .child(description),
                )
                .into_any_element(),
            None => div()
                .id("about-update-status")
                .test_support()
                .role(Role::Status)
                .aria_label(description.clone())
                .child(announce("about-update-status", description.clone()))
                .child(description)
                .into_any_element(),
        }
    }

    fn render_about_settings(&self, cx: &Context<Self>) -> impl IntoElement {
        let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
        let settings = self.settings_route.read(cx);
        let update_status = settings.update_status(cx);
        let description = update_description(&update_status, settings.update_notes(cx));
        let update_row = SettingRow::new("about-updates-status", "Software update")
            .wide_description(true)
            .when(!description.is_empty(), |row| {
                row.description(Self::update_status_description(
                    &update_status,
                    description,
                    cx,
                ))
            })
            .field(
                h_flex()
                    .items_center()
                    .gap_2()
                    .children(Self::update_action(&update_status, cx)),
            );
        let identity = h_flex()
            .id("about-identity")
            .w_full()
            .items_center()
            .gap_4()
            .child(
                div()
                    .size(px(64.))
                    .rounded_lg()
                    .overflow_hidden()
                    .flex_shrink_0()
                    .child(
                        img(crate::routes::setup::setup_view::SMALL_LOGO_PATH)
                            .size_full()
                            .rounded_lg()
                            .object_fit(ObjectFit::Contain),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(div().text_base().font_semibold().child("Kitling"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .id("about-version")
                            .role(gpui::Role::Label)
                            .aria_label(version.clone())
                            .child(version),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                "Keep skills, agents, and commands consistent across your AI harnesses.",
                            ),
                    ),
            );
        let whats_new = super::whats_new::notes_for(super::whats_new::VERSION).map(|notes| {
            SettingRow::new("about-whats-new", help::whats_new_row_title(notes.version)).field(
                app_button("about-whats-new-show", ButtonRole::Neutral)
                    .label(help::SHOW)
                    .accessibility_label(format!(
                        "{} {}",
                        help::SHOW,
                        help::whats_new_title(notes.version)
                    ))
                    .on_click(|_, window, cx| super::whats_new::show_current(window, cx)),
            )
        });
        v_flex()
            .gap_6()
            .child(
                settings_group("settings-section-About")
                    .accessibility_label("Kitling")
                    .child(identity)
                    .child(Separator::horizontal())
                    .child(update_row)
                    .when_some(whats_new, |group, row| {
                        group.child(Separator::horizontal()).child(row)
                    }),
            )
            .child(self.render_help_settings(cx))
    }

    fn render_help_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        let report = settings_row(
            "about-report-row",
            help::REPORT_A_PROBLEM,
            help::REPORT_A_PROBLEM_DESCRIPTION,
            app_button("about-report", ButtonRole::Neutral)
                .label(help::REPORT)
                .accessibility_label(help::REPORT_A_PROBLEM)
                .on_click(cx.listener(|this, _, window, cx| this.report_problem(window, cx))),
        )
        .wide_description(true);
        let save = |label: &'static str, saving: bool| {
            app_button("about-save-logs", ButtonRole::Neutral)
                .label(label)
                .loading(saving)
                .disabled(saving)
                .on_click(cx.listener(|this, _, _, cx| this.save_logs(cx)))
        };
        let (status, field) = match &self.logs {
            LogsSave::Idle => (None, save(help::SAVE_LOGS, false).into_any_element()),
            LogsSave::Saving => (None, save(help::SAVING, true).into_any_element()),
            LogsSave::Saved(path) => {
                let path = path.clone();
                (
                    Some(
                        status_line(
                            "about-logs-status",
                            help::SAVED_TO_DOWNLOADS,
                            StatusTone::Success,
                            StatusTone::Success.icon(),
                            cx,
                        )
                        .into_any_element(),
                    ),
                    app_button("about-logs-show", ButtonRole::Neutral)
                        .label(help::SHOW_IN_FINDER)
                        .on_click(move |_, _, cx| {
                            desktop_app::host::Host::get(cx).help.show_in_finder(&path);
                        })
                        .into_any_element(),
                )
            }
            LogsSave::Failed(error) => (
                Some(
                    status_line(
                        "about-logs-status",
                        error.clone(),
                        StatusTone::Error,
                        IconName::TriangleAlert,
                        cx,
                    )
                    .into_any_element(),
                ),
                save(help::SAVE_LOGS, false).into_any_element(),
            ),
        };
        let logs = SettingRow::new("about-logs-row", help::LOGS)
            .wide_description(true)
            .description(
                v_flex()
                    .gap_1()
                    .child(help::LOGS_DESCRIPTION)
                    .children(status),
            )
            .accessibility_description(help::LOGS_DESCRIPTION)
            .field(field);
        settings_panel(help::HELP)
            .child(report)
            .child(Separator::horizontal())
            .child(logs)
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = self.settings_route.read(cx).page();
        let content = match page {
            SettingsPage::General => self.render_general_settings(cx).into_any_element(),
            SettingsPage::Harnesses => v_flex()
                .gap_6()
                .child(self.harnesses.clone())
                .child(self.render_harness_plugins_settings(cx))
                .child(Self::render_advanced(
                    "settings-harness-checks",
                    "Advanced",
                    self.checks_open,
                    |this| this.checks_open = !this.checks_open,
                    || self.render_harness_checks_settings(cx),
                    cx,
                ))
                .into_any_element(),
            SettingsPage::Agents => v_flex()
                .gap_6()
                .child(self.render_agents_settings(cx))
                .when(
                    self.settings_route
                        .read(cx)
                        .preferences()
                        .agent_evals
                        .evals_on(),
                    |this| {
                        this.child(
                            settings_panel("Eval budget").child(self.agent_eval_budget.clone()),
                        )
                    },
                )
                .children(super::request_rows::request_rows(
                    super::request_rows::RequestList::Trust,
                    &self.library,
                    cx,
                ))
                .child(self.agent_setup.clone())
                .child(Self::render_advanced(
                    "settings-troubleshooting",
                    TROUBLESHOOTING,
                    self.troubleshooting_open,
                    |this| this.troubleshooting_open = !this.troubleshooting_open,
                    || Self::render_troubleshooting_settings(cx),
                    cx,
                ))
                .into_any_element(),
            SettingsPage::Evals => self.render_evals_settings(cx),
            SettingsPage::Sources => self.sources.clone().into_any_element(),
            SettingsPage::About => self.render_about_settings(cx).into_any_element(),
        };
        settings_page(
            page.label(),
            page.description().map(Into::into),
            SETTINGS_CONTENT_MAX_WIDTH,
            None,
            None,
            content,
            cx,
        )
    }
}

const TROUBLESHOOTING: &str = "Troubleshooting";

fn account_attention(settings: &SettingsRoute, cx: &App) -> bool {
    let runtime = settings.account_runtime();
    let account = runtime.read(cx);
    account_needs_attention(
        &account.state(),
        account.session_expired(),
        account.auth_error().is_some(),
    )
}

pub(crate) struct SettingsSidebarView {
    settings_route: Entity<SettingsRoute>,
    sources: Entity<SourcesState>,
    parent: WeakEntity<SettingsView>,
    surface_mode: SidebarSurfaceMode,
    _subscriptions: [Subscription; 3],
}

impl SettingsSidebarView {
    fn new(
        settings_route: Entity<SettingsRoute>,
        sources: Entity<SourcesState>,
        parent: WeakEntity<SettingsView>,
        surface_mode: SidebarSurfaceMode,
        cx: &mut Context<Self>,
    ) -> Self {
        let account_runtime = settings_route.read(cx).account_runtime();
        let subscriptions = [
            cx.observe(&settings_route, |_, _, cx| cx.notify()),
            cx.observe(&account_runtime, |_, _, cx| cx.notify()),
            cx.observe(&sources, |_, _, cx| cx.notify()),
        ];
        Self {
            settings_route,
            sources,
            parent,
            surface_mode,
            _subscriptions: subscriptions,
        }
    }

    fn emit(parent: &WeakEntity<SettingsView>, event: SettingsEvent, cx: &mut App) {
        let _ = parent.update(cx, |_, cx| cx.emit(event));
    }

    fn render_nav_item(
        &self,
        page: SettingsPage,
        selected: bool,
        account_attention: bool,
        update_pending: Option<&'static str>,
        cx: &gpui::App,
    ) -> SidebarMenuItem {
        let id = match page {
            SettingsPage::General => "settings-nav-general",
            SettingsPage::Harnesses => "settings-nav-harnesses",
            SettingsPage::Sources => "settings-nav-sources",
            SettingsPage::Agents => "settings-nav-agents",
            SettingsPage::Evals => "settings-nav-evals",
            SettingsPage::About => "settings-nav-about",
        };
        let parent = self.parent.clone();
        let item = sidebar_menu_item(page.label(), selected, cx)
            .id(id)
            .icon(Icon::empty().path(page.icon_path()))
            .on_click(move |_, _, cx| Self::emit(&parent, SettingsEvent::ShowPage(page), cx));
        match page {
            SettingsPage::General if account_attention => item
                .accessibility_label("General, account needs attention")
                .suffix(|_, cx| attention_dot(cx.theme().warning)),
            SettingsPage::Sources => {
                let waiting = self.sources.read(cx).waiting();
                match waiting_label(waiting) {
                    Some(label) => item
                        .accessibility_label(format!("{}, {label}", page.label()))
                        .suffix(move |_, cx| waiting_count(waiting, cx)),
                    None => item,
                }
            }
            SettingsPage::About => match update_pending {
                Some(pending) => item
                    .accessibility_label(format!("About, {pending}"))
                    .suffix(|_, cx| attention_dot(cx.theme().primary)),
                None => item,
            },
            _ => item,
        }
    }
}

pub(crate) fn settings_sidebar_width(window: &Window) -> gpui::Pixels {
    if window.viewport_size().width < px(crate::shell::shell_state::SIDEBAR_AUTO_HIDE_WIDTH) {
        px(200.)
    } else {
        SIDEBAR_MEASUREMENTS.width(false)
    }
}

impl Render for SettingsSidebarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let background = self
            .surface_mode
            .sidebar_child_background(cx.theme().sidebar);
        let (current_page, return_route, account_attention, update_pending) = {
            let settings = self.settings_route.read(cx);
            let account_attention = account_attention(settings, cx);
            let update_pending = update_pending_label(&settings.update_status(cx));
            (
                settings.page(),
                settings.return_route(),
                account_attention,
                update_pending,
            )
        };
        let parent = self.parent.clone();
        let back_item = sidebar_menu_item(
            format!(
                "Back to {}",
                crate::shell::navigation::route_label(return_route)
            ),
            false,
            cx,
        )
        .id("leave-settings")
        .icon(Icon::new(IconName::ArrowLeft))
        .accessibility_label(format!(
            "Back to {} from Settings",
            crate::shell::navigation::route_label(return_route)
        ))
        .on_click(move |_, _, cx| Self::emit(&parent, SettingsEvent::Leave, cx));
        let nav_item = |page| {
            self.render_nav_item(
                page,
                page == current_page,
                account_attention,
                update_pending,
                cx,
            )
        };
        let items = SettingsPage::ALL.map(nav_item);
        let sidebar_width = settings_sidebar_width(window);
        let sidebar = Sidebar::new("settings-navigation")
            .w(sidebar_width)
            .collapsible(false)
            .bg(background)
            .text_color(cx.theme().sidebar_foreground)
            .border_color(cx.theme().sidebar_border)
            .border_r_0()
            .children([
                sidebar_bottom_divided_section("Leave Settings", [back_item], cx),
                sidebar_labeled_section("Settings", items),
            ]);
        sidebar_frame(
            "settings-navigation-frame",
            "Settings navigation",
            sidebar_width,
            background,
            sidebar,
            cx,
        )
    }
}

#[path = "settings_controller.rs"]
mod usage_history;

#[cfg(test)]
mod tests {
    use super::{StatusTone, UpdateProblem, update_description};

    #[gpui::test]
    fn settings_evals_waits_for_a_harness_turned_on(cx: &mut gpui::TestAppContext) {
        use crate::shell::navigation::SettingsPage;
        use crate::test_harness::{click, drawn, settle, shell_window};
        use domain::harness::HarnessId;
        let (shell, cx) = shell_window(cx);
        for ((confirmed, turned_on), button) in [
            ((false, vec![]), Some("Finish setup")),
            ((true, vec![]), Some("Choose harnesses")),
            ((true, vec![HarnessId::ClaudeCode]), None),
        ] {
            cx.update(|_, cx| {
                drop(desktop_app::preference_writer::change_setup(
                    desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
                        confirmed,
                        enabled_mask: engine::harness_catalog::harnesses_to_mask(
                            turned_on.iter().copied(),
                        ),
                        offered_mask: 0,
                    },
                    cx,
                ));
            });
            shell.update_in(cx, |shell, window, cx| {
                shell.open_settings_page(SettingsPage::Evals, window, cx);
            });
            settle(cx);
            let shown = cx.update(|window, cx| {
                _ = window.draw(cx);
                let label = |id: &str| {
                    gpui_base::test_support::find(
                        window,
                        &[],
                        &gpui::ElementId::from(id.to_owned()),
                    )
                    .and_then(|node| node.label().map(str::to_owned))
                };
                label("evals-settings-notice").zip(label("evals-settings-setup"))
            });
            assert_eq!(
                shown,
                button.map(|button| ("No AI harnesses chosen yet".to_owned(), button.to_owned())),
                "confirmed {confirmed}, turned on {turned_on:?}"
            );
        }
        // While none is chosen, Choose harnesses opens Settings › Harnesses.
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
        shell.update_in(cx, |shell, window, cx| {
            shell.open_settings_page(SettingsPage::Evals, window, cx);
        });
        settle(cx);
        assert!(drawn("evals-settings-setup", cx));
        click("evals-settings-setup", cx);
        assert_eq!(
            shell.read_with(cx, |shell, cx| shell.settings_route.read(cx).page()),
            SettingsPage::Harnesses
        );
    }

    #[test]
    fn a_feed_not_published_yet_is_calm_and_real_failures_are_errors() {
        const FEED: &str = "https://api.github.com/repos/kitlinglabs/kitling/releases/latest";
        let not_published = UpdateProblem::from_error(&format!("http error: GET {FEED} -> 404"));
        assert_eq!(not_published, UpdateProblem::FeedNotPublished);
        assert_eq!(not_published.tone(), StatusTone::Neutral);
        for error in [
            format!("http error: GET {FEED} -> 502"),
            format!("http error: GET {FEED} -> 403"),
            "http error: io: Connection refused".to_owned(),
            "install failed: permission denied".to_owned(),
        ] {
            assert_eq!(
                UpdateProblem::from_error(&error).tone(),
                StatusTone::Error,
                "{error}"
            );
        }
    }

    #[test]
    fn an_update_check_that_found_nothing_says_so() {
        assert_eq!(
            update_description(&gpui_updater::UpdateStatus::UpToDate, None).as_ref(),
            "Kitling is up to date."
        );
    }

    /// The inputs are `gpui_updater_core::Error`'s `Display` text, which is all the status
    /// carries.
    #[test]
    fn update_errors_name_their_phase_and_cause() {
        const FEED: &str = "https://api.github.com/repos/kitlinglabs/kitling/releases/latest";
        const ASSET: &str = "https://github.com/kitlinglabs/kitling/releases/download/v0.2.0/Kitling-0.2.0-macos-ARM64.dmg";
        const SUMS: &str =
            "https://github.com/kitlinglabs/kitling/releases/download/v0.2.0/SHA256SUMS";
        let cases = [
            (
                format!("http error: GET {FEED} -> 404"),
                "Updates will be available after the first release.",
            ),
            (
                format!("http error: {FEED}: http status: 404"),
                "Updates will be available after the first release.",
            ),
            (
                format!("http error: GET {ASSET} -> 404"),
                "The update download is missing from this release. Try again later.",
            ),
            (
                format!("http error: GET {SUMS} -> 404"),
                "The update download is missing from this release. Try again later.",
            ),
            (
                format!("http error: GET {FEED} -> 403"),
                "GitHub is limiting update requests right now. Try again later.",
            ),
            (
                format!("http error: GET {ASSET} -> 429"),
                "GitHub is limiting update requests right now. Try again later.",
            ),
            (
                "failed to parse release metadata: tag `nightly`: unexpected character".to_owned(),
                "This release can’t be installed on this Mac.",
            ),
            (
                "no release asset matched the current platform (macos/aarch64)".to_owned(),
                "This release can’t be installed on this Mac.",
            ),
            (
                "checksum mismatch: expected abc, got def".to_owned(),
                "The download failed verification and wasn’t installed.",
            ),
            (
                "signature verification failed: bad signature".to_owned(),
                "The download failed verification and wasn’t installed.",
            ),
            (
                "install failed: could not move current app aside: permission denied".to_owned(),
                "Couldn’t install the update.",
            ),
            (
                format!("http error: GET {FEED} -> 502"),
                "Couldn’t reach GitHub to update Kitling. Check your connection and try again.",
            ),
            (
                "http error: io: Connection refused".to_owned(),
                "Couldn’t reach GitHub to update Kitling. Check your connection and try again.",
            ),
        ];
        for (error, expected) in cases {
            let description =
                update_description(&gpui_updater::UpdateStatus::Errored(error.clone()), None);
            assert_eq!(description.as_ref(), expected, "{error}");
        }
    }

    #[gpui::test]
    fn settings_sidebar_flags_an_expired_account_in_its_accessible_name(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::{SettingsRoute, SettingsSidebarView, SidebarSurfaceMode};
        use desktop_app::account_session::AccountRuntime;
        use gpui::{AppContext as _, ElementId, WeakEntity};

        cx.update(gpui_component::init);
        let account = cx.update(AccountRuntime::shared);
        let route = cx.new(|cx| SettingsRoute::new(account.clone(), cx));
        let sources = cx.new(|_| super::SourcesState::default());
        let (_sidebar, cx) = cx.add_window_view(|_, cx| {
            SettingsSidebarView::new(
                route,
                sources,
                WeakEntity::new_invalid(),
                SidebarSurfaceMode::Solid,
                cx,
            )
        });
        let account_label = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                gpui_base::test_support::snapshots(window)
                    .into_iter()
                    .find(|node| {
                        node.path().ends_with(&[
                            ElementId::from("settings-nav-general"),
                            ElementId::from("sidebar-item"),
                        ])
                    })
                    .and_then(|node| node.label().map(ToOwned::to_owned))
            })
        };
        assert_eq!(account_label(cx).as_deref(), Some("General"));
        account.update(cx, AccountRuntime::mark_session_expired_for_test);
        assert_eq!(
            account_label(cx).as_deref(),
            Some("General, account needs attention")
        );
    }
}
