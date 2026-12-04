//! Settings page content (General, including Agents & CLI; Appearance; About; the harness
//! instruction page) as its own GPUI view, and the Settings navigation sidebar.
//!
//! The view observes everything it renders: [`SettingsRoute`] preferences, page, and updater
//! state, the Library session, the Library and Setup routes, the Resource editor and the
//! Resources route an instruction page shows, and whether a mutation runs. The Account and
//! Harnesses pages are child views. The sidebar is a cached child view the shell places in its
//! sidebar slot. Refreshing and clearing usage history act on the Library session here, and the
//! instruction page's choices go to the Resource editor; page changes and leaving Settings go to
//! the shell as [`SettingsEvent`]s, because they are recorded in navigation history.

use crate::actions::ShowSetup;
use crate::features::library_file::{LibraryFileView, Placement as LibraryFilePlacement};
use crate::features::sidebar::{sidebar_frame, sidebar_labeled_section, sidebar_section};
use crate::presenters::library_watch_error_message;
use crate::presenters::{display_settings_scan_timestamp, settings_last_checked_label};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::editor_controller::ResourceEditorController;
use crate::routes::resource_editor::state::ResourceEditorState;
use crate::routes::resource_editor::{
    ResourceEditorBodyView, ResourceEditorHost, ResourceEditorMode,
};
use crate::routes::resources::resource_route::ResourceRoute;
use crate::routes::settings::account_view::AccountView;
use crate::routes::settings::agent_setup_view::AgentSetupView;
use crate::routes::settings::agents_settings;
use crate::routes::settings::harnesses_view::{HarnessesEvent, HarnessesView};
use crate::routes::settings::help_presenters as help;
use crate::routes::settings::settings_route::SettingsRoute;
use crate::routes::setup::setup_route::SetupRoute;
use crate::shell::app_window::sidebar_surface_policy::SidebarSurfaceMode;
use crate::shell::desktop_shell::MutationState;
use crate::shell::navigation::SettingsPage;
use desktop_app::library_session::LibraryWatchStatus;
use desktop_app::preference_writer;
use desktop_app::preferences::ThemePreference;
use desktop_ui::primitives::button::{ButtonRole, CONTROL_HEIGHT, button as app_button};
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::setting_row::SettingRow;
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{Tone as StatusTone, status_line};
use desktop_ui::tokens::{SIDEBAR_EXPANDED_WIDTH, SIDEBAR_MEASUREMENTS};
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
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    group_box::{GroupBox, GroupBoxVariants as _},
    h_flex,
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

const USAGE_HISTORY_DESCRIPTION: &str =
    "Resets usage counts for your resources, including how often each was used over time.";
/// What the Library row says: where the Library lives is not a choice.
const LIBRARY_KEPT_ON_THIS_MAC: &str = "Kept on this Mac.";
/// Settings pages are centred beside the navigation, capped at a readable width.
const SETTINGS_CONTENT_MAX_WIDTH: f32 = 680.;
const SETTINGS_PAGE_PADDING: f32 = 32.;

pub(crate) fn settings_action_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
) -> Button {
    app_button(id, ButtonRole::Neutral).label(label)
}

/// The main region a Settings page renders in, scrolling with an overlay scrollbar: a column
/// centred beside the navigation, with the page's level 1 heading, an optional description, an
/// optional control above them, and the page body. Settings pages carry no description; a
/// subpage may. The scrolling part is a scroll area (`Role::ScrollView`), so verification
/// knows a control its bottom edge cuts is reached by scrolling.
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
                        .p(px(SETTINGS_PAGE_PADDING))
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
                                            div()
                                                .id("settings-heading")
                                                .test_support()
                                                .role(Role::Heading)
                                                .aria_level(1)
                                                .aria_label(title.clone())
                                                .text_xl()
                                                .font_semibold()
                                                .child(title),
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

/// The filled box of rows every Settings group draws in. A page with only one group uses it
/// bare; otherwise [`settings_panel`] adds a heading.
pub(crate) fn settings_group(id: impl Into<SharedString>) -> SettingsGroup {
    SettingsGroup {
        id: id.into(),
        label: None,
        group: GroupBox::new().fill().gap_2().title_style(
            gpui::StyleRefinement::default()
                .px_1()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD),
        ),
    }
}

/// A Settings `GroupBox` inside an observed element carrying its id, and, once
/// [`Self::accessibility_label`] names it, `Role::Group` and that name. Children, title and
/// styles go to the `GroupBox`; the full-width wrapper sits where the box did.
#[derive(IntoElement)]
pub(crate) struct SettingsGroup {
    id: SharedString,
    label: Option<SharedString>,
    group: GroupBox,
}

impl SettingsGroup {
    /// Names the group for assistive technology, usually after its heading.
    pub(crate) fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The heading drawn above the box of rows.
    pub(crate) fn title(mut self, title: impl IntoElement) -> Self {
        self.group = self.group.title(title);
        self
    }
}

impl ParentElement for SettingsGroup {
    fn extend(&mut self, elements: impl IntoIterator<Item = gpui::AnyElement>) {
        self.group.extend(elements);
    }
}

impl gpui::Styled for SettingsGroup {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        self.group.style()
    }
}

impl RenderOnce for SettingsGroup {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id(self.id)
            .test_support()
            .when_some(self.label, |this, label| {
                this.role(Role::Group).aria_label(label)
            })
            .w_full()
            .child(self.group)
    }
}

/// A titled settings group: a small, secondary heading just above its box of rows, as native
/// grouped forms draw it, so the heading never outranks the rows it labels. It is a group named
/// by its title, with the title as a level 2 heading.
pub(crate) fn settings_panel(
    title: &'static str,
    description: Option<&'static str>,
) -> SettingsGroup {
    settings_group(format!("settings-section-{title}"))
        .accessibility_label(title)
        .title(
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .id("title")
                        .test_support()
                        .role(Role::Heading)
                        .aria_level(2)
                        .aria_label(title)
                        .child(title),
                )
                .when_some(description, |this, description| {
                    this.child(
                        div()
                            .font_weight(gpui::FontWeight::NORMAL)
                            .child(description),
                    )
                }),
        )
}

/// A [`settings_panel`] with `action` (a small button such as Refresh) at the end of its
/// heading's line.
pub(crate) fn settings_panel_with_action(
    title: &'static str,
    action: impl IntoElement,
) -> SettingsGroup {
    settings_group(format!("settings-section-{title}"))
        .accessibility_label(title)
        .title(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .id("title")
                        .test_support()
                        .role(Role::Heading)
                        .aria_level(2)
                        .aria_label(title)
                        .child(title),
                )
                .child(
                    div()
                        .flex_none()
                        .font_weight(gpui::FontWeight::NORMAL)
                        .child(action),
                ),
        )
}

/// Settings → Harnesses, "Plugin name": the name field and Save, in the panel's row layout
/// ([`super::plugin_name_settings`]). `layout` puts them beside the description, or below it
/// where the panel is too narrow for both.
pub(crate) fn plugin_name_row(
    description: String,
    field: impl IntoElement,
    layout: gpui::Axis,
) -> SettingRow {
    settings_row(
        "plugin-name-row",
        super::plugin_name_settings::PLUGIN_NAME,
        description,
        field,
    )
    .layout(layout)
}

pub(crate) fn settings_row(
    id: &'static str,
    title: &'static str,
    description: impl Into<SharedString>,
    trailing: impl IntoElement,
) -> SettingRow {
    let description = description.into();
    SettingRow::new(id, title)
        .description(description.clone())
        .accessibility_description(description)
        .field(trailing)
}

/// A settings row led by a picture (such as a harness mark), laid out and typeset like a
/// `SettingRow` and, like one, exposed as a group named by its title.
pub(crate) fn settings_row_with_leading(
    id: impl Into<gpui::ElementId>,
    title: impl Into<SharedString>,
    description: Option<SharedString>,
    leading: impl IntoElement,
    trailing: impl IntoElement,
    cx: &App,
) -> Stateful<Div> {
    let title = title.into();
    h_flex()
        .id(id)
        .role(Role::Group)
        .aria_label(title.clone())
        .when_some(description.clone(), |this, description| {
            this.aria_description(description)
        })
        .w_full()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_3()
                .child(div().flex_none().child(leading))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        // The title and description wrap: a generated title such as "19 plugins
                        // could also work in Codex, Cursor and OpenCode", or a sentence of
                        // description in a compact window, would lose its point to an ellipsis.
                        .child(div().text_sm().child(title))
                        .when_some(description, |this, description| {
                            this.child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(description),
                            )
                        }),
                ),
        )
        .child(div().flex_none().child(trailing))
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

fn settings_divider() -> Separator {
    Separator::horizontal()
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
        UpdateStatus::Idle => "Check for a newer version of Kitling.".into(),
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
    /// Reads the phase and cause from the updater's error. The updater reports only its error
    /// text (`gpui_updater_core::Error`'s `Display`), so this is the one place that parses it: a
    /// status from the release feed (`…/releases/latest`) is the check, any other URL is the
    /// download of an asset or `SHA256SUMS`. GitHub answers 404 for a missing or private
    /// repository and 403 or 429 when it limits requests.
    fn from_error(error: &str) -> Self {
        let status = error
            .strip_prefix("http error: GET ")
            .and_then(|request| request.rsplit_once(" -> "))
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

    /// The failure in plain words. Only a failed check says "check"; the rest happen after an
    /// update was found.
    const fn message(self) -> &'static str {
        match self {
            Self::FeedNotPublished => {
                "Kitling’s release feed isn’t available yet. Check again after the first release."
            }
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

    /// The tone its line takes: nothing published yet is expected before the first release, so
    /// it reads calmly; every other problem is an error.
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

/// Settings navigation the shell carries out and records in history; an open instruction editor
/// may have to settle first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SettingsEvent {
    ShowPage(SettingsPage),
    Leave,
    /// Open a harness's instruction page, which the Resource editor runs; the shell builds the
    /// editor on first use.
    OpenInstructions(HarnessId),
    /// A source's count in Settings › Sources: the Library, filtered to what it brings.
    ShowSourceMembers(crate::routes::library::library_route::SourceFilter),
}

const fn watch_error(status: &LibraryWatchStatus) -> Option<&'static str> {
    match status {
        LibraryWatchStatus::Error(error) => Some(library_watch_error_message(*error)),
        _ => None,
    }
}

/// About's Save logs, as its row shows it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum LogsSave {
    #[default]
    Idle,
    Saving,
    /// Saved here, and shown in Finder.
    Saved(std::path::PathBuf),
    /// Nothing saved, and why.
    Failed(String),
}

/// What Settings shows from the Library session, Setup, mutation and Resources state. Each
/// notifies for much more than this, so the view compares before it re-renders.
#[derive(Debug, PartialEq)]
#[allow(clippy::struct_excessive_bools)] // A snapshot compared whole, not a set of states.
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
            watch_error: watch_error(library.session().status()),
            attached: library.session().subscription().is_some(),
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
    /// The Resource editor's state, once the shell has built the editor.
    editor: Option<Entity<ResourceEditorState>>,
    /// Opens, retries, and leaves the harness instruction page's editor, once built.
    resource_editor: Option<Entity<ResourceEditorController>>,
    /// The Resources route, whose detail error the instruction page shows.
    resource_route: Entity<ResourceRoute>,
    /// The editor body the harness instruction page shows inline, built with the editor.
    instruction_editor: Option<Entity<ResourceEditorBodyView>>,
    account: Entity<AccountView>,
    harnesses: Entity<HarnessesView>,
    sources: Entity<super::sources_settings::SourcesSettingsView>,
    /// Settings › Harnesses' "Plugin name", under Advanced.
    plugin_name: Entity<super::plugin_name_settings::PluginNameSettingsView>,
    /// Whether Settings › Harnesses' Advanced is open.
    advanced_open: bool,
    /// The Library panel's Export Library and Import Library row.
    library_file: Entity<LibraryFileView>,
    /// The command-line tool and MCP setup sections of General.
    agent_setup: Entity<AgentSetupView>,
    /// Agent access's eval budget, shown while agents can run evals.
    agent_eval_budget: Entity<super::agent_eval_budget::AgentEvalBudgetView>,
    /// Agent access's Kitling skill switch.
    kitling_skill: Entity<super::kitling_skill_view::KitlingSkillView>,
    /// Settings › Evals, built when the page first opens (it probes the harnesses then) and
    /// kept; each later visit starts again from the saved setup.
    evals: Option<Entity<super::evals_settings_view::EvalsSettingsView>>,
    /// The page shown last, so a return to Evals is told apart from a re-render on it.
    shown_page: SettingsPage,
    /// What this view last drew from the Library session, Setup, mutation and Resources
    /// state; their notifications re-render it only when this changes.
    shown_facts: ShownFacts,
    sidebar: Entity<SettingsSidebarView>,
    /// About's Save logs.
    logs: LogsSave,
    logs_task: Option<Task<()>>,
    subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    /// Builds the view with its Account, Harnesses, instruction editor, and sidebar children.
    /// The Library and Setup routes and the mutation state are the ones `library` reads;
    /// `catalog` is the shell's shared harness catalog.
    #[allow(clippy::too_many_lines)] // Each child view and its subscription, in order.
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
                library.read(cx).harness_plugins().clone(),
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
        let plugin_name = cx.new(|_| super::plugin_name_settings::PluginNameSettingsView::new());
        let library_file =
            cx.new(|cx| LibraryFileView::new(library.clone(), LibraryFilePlacement::Settings, cx));
        let parent = cx.weak_entity();
        let sidebar =
            cx.new(|cx| SettingsSidebarView::new(settings_route.clone(), parent, surface_mode, cx));
        let requests = library.read(cx).requests().clone();
        let mut shown_status = library_route
            .read(cx)
            .model()
            .library_status_read_model
            .clone();
        let subscriptions = vec![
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
            // Trust requests from the command line are listed on the Agent access page.
            cx.observe(&requests, |_, _, cx| cx.notify()),
            cx.observe(&setup_route, |view, _, cx| view.refresh_facts(cx)),
            // The route notifies on every query and page change; this view shows only its
            // status read model (the instruction page's list).
            cx.observe(&library_route, move |_, route, cx| {
                let status = &route.read(cx).model().library_status_read_model;
                let same = match (status, &shown_status) {
                    (Some(status), Some(shown)) => Arc::ptr_eq(status, shown),
                    (None, None) => true,
                    _ => false,
                };
                if !same {
                    shown_status.clone_from(status);
                    cx.notify();
                }
            }),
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
            editor: None,
            resource_editor: None,
            resource_route,
            instruction_editor: None,
            account,
            harnesses,
            sources,
            plugin_name,
            advanced_open: false,
            library_file,
            agent_setup,
            agent_eval_budget,
            kitling_skill,
            evals: None,
            sidebar,
            logs: LogsSave::Idle,
            logs_task: None,
            subscriptions,
        };
        if shown_page == SettingsPage::Evals {
            view.show_evals(cx);
        }
        view
    }

    /// Settings › Evals is showing: built on the first visit, which probes the harnesses, and
    /// on a later one started again from the saved setup.
    fn show_evals(&mut self, cx: &mut Context<Self>) {
        let handle = self.library.read(cx).request_handle();
        match &self.evals {
            Some(evals) => evals.update(cx, |evals, cx| evals.reload_saved(handle, cx)),
            None => {
                self.evals = Some(
                    cx.new(|cx| super::evals_settings_view::EvalsSettingsView::new(handle, cx)),
                );
            }
        }
    }

    /// Save logs: the last days of logs as a zip in Downloads, off the foreground, then shown in
    /// Finder.
    fn save_logs(&mut self, cx: &mut Context<Self>) {
        if self.logs == LogsSave::Saving {
            return;
        }
        self.logs = LogsSave::Saving;
        cx.notify();
        let help = desktop_app::host::Host::get(cx).help;
        let today = chrono::Local::now().date_naive();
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

    /// Report: the Report a problem sheet over this window.
    fn report_problem(&self, window: &mut Window, cx: &mut Context<Self>) {
        let status = self
            .library_route
            .read(cx)
            .model()
            .library_status_read_model
            .clone();
        super::report_problem_sheet::open(status.as_deref(), None, window, cx);
    }

    /// Takes the Resource editor the shell built on first use, and the inline instruction editor
    /// body over it.
    pub(crate) fn attach_editor(
        &mut self,
        resource_editor: &Entity<ResourceEditorController>,
        cx: &mut Context<Self>,
    ) {
        let editor = resource_editor.read(cx).state().clone();
        let instruction_editor = cx.new(|cx| {
            ResourceEditorBodyView::new(
                resource_editor.downgrade(),
                &editor,
                ResourceEditorMode::EditSheet,
                ResourceEditorHost::InlinePage,
                cx,
            )
        });
        // Editor keystrokes notify the editor state. Off Settings this view is not drawn, and
        // on Settings an editor is open only on the instruction page, which shows it.
        self.subscriptions
            .push(cx.observe(&editor, |_, _, cx| cx.notify()));
        self.editor = Some(editor);
        self.resource_editor = Some(resource_editor.clone());
        self.instruction_editor = Some(instruction_editor);
        cx.notify();
    }

    /// The Settings navigation the shell places in its sidebar slot.
    pub(crate) const fn sidebar(&self) -> &Entity<SettingsSidebarView> {
        &self.sidebar
    }

    /// Whether the instruction page has the Resource editor's inline body.
    #[cfg(test)]
    pub(crate) const fn has_instruction_editor(&self) -> bool {
        self.instruction_editor.is_some()
    }

    /// Opens Settings › Harnesses' Advanced, as its button does.
    #[cfg(test)]
    pub(crate) const fn open_advanced(&mut self) {
        self.advanced_open = true;
    }

    fn mutation_busy(&self, cx: &App) -> bool {
        self.mutation_state.read(cx).is_busy()
    }

    /// Re-renders when a notification changed something this view shows.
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

    fn set_automatic_source_checks(&self, enabled: bool, cx: &mut Context<Self>) {
        if self
            .settings_route
            .read(cx)
            .preferences()
            .setup
            .automatic_source_checks
            == enabled
        {
            return;
        }
        drop(self.change_setup(
            preference_writer::SetupPreferenceChange::AutomaticSourceChecks(enabled),
            cx,
        ));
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
                settings_action_button("check-ai-tools-settings", "Check now")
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
        settings_row(
            "usage-history-group",
            "Usage history",
            USAGE_HISTORY_DESCRIPTION,
            app_button("clear-usage-history", ButtonRole::Destructive)
                .label("Clear history")
                .disabled(
                    self.library.read(cx).session().subscription().is_none()
                        || self.mutation_busy(cx),
                )
                .tooltip("Clear saved usage history")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.request_clear_activity_history(window, cx);
                })),
        )
    }

    /// Automatic checks and the last check, apart from the Library's own settings.
    fn render_harness_checks_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        let refresh_available = self.library.read(cx).data_root().is_some();
        settings_panel("Harness checks", None)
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
                        this.set_automatic_source_checks(*enabled, cx);
                    })),
            ))
            .child(settings_divider())
            .child(self.render_data_refresh_status(refresh_available, cx))
    }

    /// The kill switch for bringing the harnesses' plugins into the Library: on unless the
    /// person turns it off.
    fn render_harness_plugins_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        use super::harness_presenters::{BRING_IN_PLUGINS, BRING_IN_PLUGINS_DETAIL};
        settings_panel("Plugins", None).child(settings_row(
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

    /// Advanced, folded at the bottom of Settings › Harnesses: the name of Kitling's own Claude
    /// Code plugin, set once and rarely again.
    fn render_harness_advanced(&self, cx: &Context<Self>) -> impl IntoElement {
        use super::harness_presenters::ADVANCED;
        let open = self.advanced_open;
        gpui_component::collapsible::Collapsible::new()
            .open(open)
            .gap(px(12.))
            .child(
                h_flex().child(
                    Button::new("settings-advanced")
                        .ghost()
                        .small()
                        .icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label(ADVANCED)
                        .aria_expanded(open)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.advanced_open = !this.advanced_open;
                            cx.notify();
                        })),
                ),
            )
            .content(settings_panel("Claude Code plugin", None).child(self.plugin_name.clone()))
    }

    fn render_launch_at_login_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        settings_panel("Startup", None)
            .child(settings_row(
                "launch-at-login-group",
                "Open at login",
                "Quitting Kitling keeps it closed.",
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
            ))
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
        let error = watch_error(self.library.read(cx).session().status())?;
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
        let watch_needs_retry = watch_error(library.session().status()).is_some();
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
                    settings_action_button("show-library-in-finder", reveal_label)
                        .on_click(move |_, _, cx| cx.reveal_path(&path)),
                )
            })
    }

    /// The Library section. Where the Library lives is not a choice, so the row says it is kept
    /// on this Mac and offers Show in Finder; its path is in the error screen's details.
    fn render_library_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        settings_panel("Library", None)
            .child(
                SettingRow::new("library-location-group", "Your Library")
                    .description(
                        v_flex()
                            .gap_1()
                            .child(LIBRARY_KEPT_ON_THIS_MAC)
                            .children(self.render_library_status(cx)),
                    )
                    .accessibility_description(LIBRARY_KEPT_ON_THIS_MAC)
                    .field(self.render_library_actions(cx)),
            )
            .child(settings_divider())
            .child(settings_row(
                "setup-again-row",
                "Setup",
                "Choose your AI harnesses and where your plugins come from again.",
                settings_action_button("settings-run-setup-again", "Run setup again")
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowSetup), cx)),
            ))
            .child(settings_divider())
            .child(self.library_file.clone())
            .child(settings_divider())
            .child(self.render_usage_history_settings(cx))
    }

    fn render_general_settings(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_6()
            .child(self.render_library_settings(cx))
            .when(cfg!(target_os = "macos"), |this| {
                this.child(self.render_launch_at_login_settings(cx))
            })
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

    /// Whether agents may change content. Off, they only read; on, each change is a version
    /// the user can undo, and adding tools or sources still asks. Below it, whether they may
    /// run evals, and while they may, whether they may read transcripts and on what budget.
    /// Connecting agents is the agent setup view's sections below.
    fn render_agents_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        let preferences = self.settings_route.read(cx).preferences();
        let policy = preferences.agent_writes;
        let policy_error = preferences.agent_writes_error.clone();
        let evals = preferences.agent_evals;
        let evals_error = preferences.agent_evals_error.clone();
        settings_panel(
            "Permissions",
            Some("Claude Code and other AI harnesses that work with your Library through Kitling."),
        )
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
            this.child(settings_row(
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
    }

    /// Where the kitling command reaches the running app, for diagnosing a connection.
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
        settings_panel("Troubleshooting", None).child(settings_path_row(
            "agent-socket-row",
            "CLI socket",
            agents_settings::socket_path_label(socket.as_deref()),
            socket_copy,
            state,
            cx,
        ))
    }

    /// Three short, self-explanatory options: a segmented control the height of a button.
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

    /// Appearance has one setting, so its group has no heading of its own.
    fn render_appearance_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        let resolved_label = if cx.theme().mode.is_dark() {
            "dark"
        } else {
            "light"
        };
        let preference_description = match self.settings_route.read(cx).preferences().theme {
            ThemePreference::System => {
                format!("Matches macOS — currently {resolved_label}.")
            }
            ThemePreference::Light => "Always light.".to_owned(),
            ThemePreference::Dark => "Always dark.".to_owned(),
        };

        settings_group("settings-section-Theme")
            .accessibility_label("Theme")
            .child(settings_row(
                "theme-preference-row",
                "Theme",
                preference_description,
                self.render_theme_choice(cx),
            ))
            .when_some(
                self.settings_route
                    .read(cx)
                    .preferences()
                    .theme_error
                    .clone(),
                |this, error| this.child(settings_error("theme-preference-error", error)),
            )
    }

    /// The Software update row's action for `status`; a busy updater offers none.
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
                settings_action_button("about-update-check", "Check now")
                    .on_click(cx.listener(|this, _, _, cx| this.check_for_update(cx))),
            ),
            _ => None,
        }
    }

    fn render_about_settings(&self, cx: &Context<Self>) -> impl IntoElement {
        let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
        let settings = self.settings_route.read(cx);
        let update_status = settings.update_status(cx);
        let description = update_description(&update_status, settings.update_notes(cx));
        // The description is the status, announced as it changes; a failure also reads as one.
        let status_element = match &update_status {
            UpdateStatus::Errored(error) => {
                let tone = UpdateProblem::from_error(error).tone();
                status_line("about-update-status", description, tone, tone.icon(), cx)
                    .into_any_element()
            }
            _ => div()
                .id("about-update-status")
                .role(Role::Status)
                .aria_label(description.clone())
                .child(announce("about-update-status", description.clone()))
                .child(description)
                .into_any_element(),
        };
        let update_row = SettingRow::new("about-updates-status", "Software update")
            .description(status_element)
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
            let released = help::released_on(notes.released);
            SettingRow::new("about-whats-new", help::whats_new_row_title(notes.version))
                .description(released.clone())
                .accessibility_description(released)
                .field(
                    settings_action_button("about-whats-new-show", help::SHOW)
                        .accessibility_label(help::whats_new_title(notes.version))
                        .on_click(|_, window, cx| super::whats_new::show_current(window, cx)),
                )
        });
        v_flex()
            .gap_6()
            .child(
                settings_group("settings-section-About")
                    .accessibility_label("Kitling")
                    .child(identity)
                    .child(settings_divider())
                    .child(update_row)
                    .when_some(whats_new, |group, row| {
                        group.child(settings_divider()).child(row)
                    }),
            )
            .child(self.render_help_settings(cx))
            .child(Self::render_troubleshooting_settings(cx))
    }

    /// About's Help group: Report a problem, and Save logs with what it did.
    fn render_help_settings(&self, cx: &Context<Self>) -> SettingsGroup {
        let report = settings_row(
            "about-report-row",
            help::REPORT_A_PROBLEM,
            help::REPORT_A_PROBLEM_DESCRIPTION,
            settings_action_button("about-report", help::REPORT)
                .accessibility_label(help::REPORT_A_PROBLEM)
                .on_click(cx.listener(|this, _, window, cx| this.report_problem(window, cx))),
        );
        let save = |label: &'static str, saving: bool| {
            settings_action_button("about-save-logs", label)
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
                    settings_action_button("about-logs-show", help::SHOW_IN_FINDER)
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
            .description(
                v_flex()
                    .gap_1()
                    .child(help::LOGS_DESCRIPTION)
                    .children(status),
            )
            .accessibility_description(help::LOGS_DESCRIPTION)
            .field(field);
        settings_panel(help::HELP, None)
            .child(report)
            .child(settings_divider())
            .child(logs)
    }
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (page, instruction_harness) = {
            let settings = self.settings_route.read(cx);
            (
                settings.page(),
                settings.instruction_target().map(|(_, harness)| *harness),
            )
        };
        if page == SettingsPage::Harnesses
            && let Some(harness) = instruction_harness
        {
            return self.render_harness_instruction_page(harness, cx);
        }
        let content = match page {
            SettingsPage::General => self.render_general_settings(cx).into_any_element(),
            SettingsPage::Harnesses => v_flex()
                .gap_6()
                .child(self.harnesses.clone())
                .child(self.render_harness_plugins_settings(cx))
                .child(self.render_harness_checks_settings(cx))
                .child(self.render_harness_advanced(cx))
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
                            settings_panel("Eval budget", None)
                                .child(self.agent_eval_budget.clone()),
                        )
                    },
                )
                .children(super::request_rows::request_rows(
                    super::request_rows::RequestList::Trust,
                    &self.library,
                    cx,
                ))
                .child(self.agent_setup.clone())
                .child(settings_panel("Teach your agents", None).child(self.kitling_skill.clone()))
                .into_any_element(),
            // Built by the route observer before Evals first shows.
            SettingsPage::Evals => self
                .evals
                .clone()
                .map_or_else(|| div().into_any_element(), IntoElement::into_any_element),
            SettingsPage::Sources => self.sources.clone().into_any_element(),
            SettingsPage::Appearance => self.render_appearance_settings(cx).into_any_element(),
            SettingsPage::Account => self.account.clone().into_any_element(),
            SettingsPage::About => self.render_about_settings(cx).into_any_element(),
        };
        settings_page(
            page.label(),
            None,
            SETTINGS_CONTENT_MAX_WIDTH,
            None,
            None,
            content,
            cx,
        )
    }
}

/// The Settings navigation: Back to the route Settings opened from, then one item per page. A
/// cached view that observes the Settings route for the page and Back's destination; its
/// choices reach the shell as the parent view's [`SettingsEvent`]s.
pub(crate) struct SettingsSidebarView {
    settings_route: Entity<SettingsRoute>,
    parent: WeakEntity<SettingsView>,
    surface_mode: SidebarSurfaceMode,
    _subscription: Subscription,
}

impl SettingsSidebarView {
    fn new(
        settings_route: Entity<SettingsRoute>,
        parent: WeakEntity<SettingsView>,
        surface_mode: SidebarSurfaceMode,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&settings_route, |_, _, cx| cx.notify());
        Self {
            settings_route,
            parent,
            surface_mode,
            _subscription: subscription,
        }
    }

    fn emit(parent: &WeakEntity<SettingsView>, event: SettingsEvent, cx: &mut App) {
        let _ = parent.update(cx, |_, cx| cx.emit(event));
    }

    fn render_nav_item(&self, page: SettingsPage, selected: bool) -> SidebarMenuItem {
        let id = match page {
            SettingsPage::General => "settings-nav-general",
            SettingsPage::Harnesses => "settings-nav-harnesses",
            SettingsPage::Agents => "settings-nav-agents",
            SettingsPage::Evals => "settings-nav-evals",
            SettingsPage::Sources => "settings-nav-sources",
            SettingsPage::Appearance => "settings-nav-appearance",
            SettingsPage::Account => "settings-nav-account",
            SettingsPage::About => "settings-nav-about",
        };
        let parent = self.parent.clone();
        SidebarMenuItem::new(page.label())
            .id(id)
            .icon(Icon::empty().path(page.icon_path()))
            .active(selected)
            .on_click(move |_, _, cx| Self::emit(&parent, SettingsEvent::ShowPage(page), cx))
    }
}

impl Render for SettingsSidebarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let background = self.surface_mode.background(cx.theme().sidebar);
        let (current_page, return_route) = {
            let settings = self.settings_route.read(cx);
            (settings.page(), settings.return_route())
        };
        let parent = self.parent.clone();
        let back_item = SidebarMenuItem::new(format!(
            "Back to {}",
            crate::shell::navigation::route_label(return_route)
        ))
        .id("leave-settings")
        .icon(Icon::new(IconName::ArrowLeft))
        .accessibility_label(format!(
            "Back to {} from Settings",
            crate::shell::navigation::route_label(return_route)
        ))
        .on_click(move |_, _, cx| Self::emit(&parent, SettingsEvent::Leave, cx));
        let settings_items = SettingsPage::ALL
            .into_iter()
            .map(|page| self.render_nav_item(page, page == current_page))
            .collect::<Vec<_>>();
        let sidebar = Sidebar::new("settings-navigation")
            .w(px(SIDEBAR_EXPANDED_WIDTH))
            .collapsible(false)
            .bg(background)
            .text_color(cx.theme().sidebar_foreground)
            .border_color(cx.theme().sidebar_border)
            .border_r_0()
            .children([
                sidebar_section("Leave Settings", [back_item]),
                // The visible heading sets the pages apart from Back, which is not a page.
                sidebar_labeled_section("Settings", settings_items),
            ]);
        sidebar_frame(
            "settings-navigation-frame",
            "Settings navigation",
            SIDEBAR_MEASUREMENTS.width(false),
            background,
            sidebar,
            cx,
        )
    }
}

#[path = "harness_instruction_page.rs"]
mod instruction_page;
#[path = "settings_controller.rs"]
mod usage_history;

#[cfg(test)]
mod tests {
    use super::{StatusTone, UpdateProblem, update_description};

    /// A release feed with nothing published yet is expected before the first release, so it
    /// reads calmly; a failure to reach GitHub, or any other failure, stays an error.
    #[test]
    fn a_feed_not_published_yet_is_calm_and_real_failures_are_errors() {
        const FEED: &str = "https://api.github.com/repos/kitling/releases/releases/latest";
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

    /// Each failure reads as its phase and cause, never as the raw updater error. The inputs are
    /// `gpui_updater_core::Error`'s `Display` text, which is all the status carries.
    #[test]
    fn update_errors_name_their_phase_and_cause() {
        const FEED: &str = "https://api.github.com/repos/kitling/releases/releases/latest";
        const ASSET: &str = "https://github.com/kitling/releases/releases/download/v0.2.0/Kitling-0.2.0-macos-ARM64.dmg";
        const SUMS: &str =
            "https://github.com/kitling/releases/releases/download/v0.2.0/SHA256SUMS";
        let cases = [
            (
                format!("http error: GET {FEED} -> 404"),
                "Kitling’s release feed isn’t available yet. Check again after the first release.",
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
}
