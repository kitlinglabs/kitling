//! The Kitling desktop shell.
//!
//! It builds the window's routes and panes, handles the root actions, and coordinates what spans
//! several routes (navigation history, the editor sheet, global search). Each route owns its own
//! behaviour.

use crate::features::collection_route::PaneLayout;
use crate::features::harness_uses::{HarnessUses, HarnessUsesEvent};
use crate::features::library_unavailable::LibraryUnavailableView;
use crate::routes::contexts::context_view::{ContextView, ContextViewEvent};
use crate::routes::discover::discover_picks::{DiscoverLinkMissed, DiscoverLocation};
use crate::routes::discover::discover_view::{DiscoverView, DiscoverViewEvent};
use crate::routes::evals::evals_view::{EvalsView, EvalsViewEvent};
use crate::routes::instructions::instructions_route::InstructionsRoute;
use crate::routes::instructions::instructions_view::InstructionsView;
use crate::routes::library::library_changes::ChangeArrived;
use crate::routes::library::library_requests::{
    ApprovalLinkDecided, ApprovalLinkResolved, RequestArrived,
};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::prompts::prompt_view::{PromptView, PromptViewEvent};
use crate::routes::resource_editor::editor_controller::ResourceEditorController;
use crate::routes::resource_editor::state::ResourceEditorState;
use crate::routes::resources::resource_route::turn_off::{Announce, Switch};
use crate::routes::resources::resource_route::{ResourceRoute, ResourceRouteEvent};
use crate::routes::search::global_search_route::{GlobalSearchRoute, GlobalSearchRouteEvent};
use crate::routes::settings::settings_route::{HeldNavigation, SettingsRoute};
use crate::routes::settings::settings_view::{SettingsEvent, SettingsView};
use crate::routes::setup::setup_route::SetupRoute;
use crate::routes::setup::setup_view::{SetupEvent, SetupView};
use crate::routes::usage::usage_view::{UsageView, UsageViewEvent};
use crate::shell::app_window::sidebar_surface_policy::SidebarSurfaceMode;
use crate::shell::approval_links::{NOT_IN_DIRECTORY, NotInDirectoryNotice};
use crate::shell::desktop_render::{MutationProgressView, TitlebarControlsView};
use crate::shell::primary_sidebar::PrimarySidebarView;
use crate::shell::shell_state::ShellState;
use crate::{actions::CloseResourceDetails, actions::ReturnToLibrary};
use desktop_app::account_session::AccountRuntime;
use desktop_app::navigation::Route;
use desktop_app::preferences::ThemePreference;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::tokens::SIDEBAR_MEASUREMENTS;
use engine::harness_catalog::HarnessCatalog;
use gpui::{App, Context, Entity, FocusHandle, Focusable, Subscription, Window, prelude::*};
use gpui_component::{
    Theme, ThemeMode, WindowExt as _, input::InputState, notification::Notification,
};
use gpui_updater::UpdateStatus;
use runtime::preferences::SetupPreferences;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Captures whether a Library has been initialized before the supervisor can create its index.
///
/// This is intentionally a filesystem-only check. The caller must evaluate it before installing
/// the menu-bar host, whose process-owned registration initializes `workspace.db` for a new
/// Library.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryFreshness {
    Fresh,
    Existing,
}

impl LibraryFreshness {
    #[must_use]
    pub const fn is_fresh(self) -> bool {
        matches!(self, Self::Fresh)
    }
}

#[must_use]
pub fn fresh_library(data_root: Option<&Path>) -> LibraryFreshness {
    if data_root.is_some_and(|root| !root.join("workspace.db").is_file()) {
        LibraryFreshness::Fresh
    } else {
        LibraryFreshness::Existing
    }
}

const fn initial_route_for_startup(setup_unfinished: bool, freshness: LibraryFreshness) -> Route {
    if setup_unfinished || freshness.is_fresh() {
        Route::Setup
    } else {
        Route::Skills
    }
}

/// One mutation's hold on [`MutationState`]. It cannot be copied, so a mutation finishes only once.
#[must_use = "a mutation that never finishes leaves the window busy"]
pub(crate) struct MutationTicket(u64);

/// Keys the update-available notice, so a repeated check replaces it rather than stacking.
struct UpdateAvailableNotice;

/// Which mutations run in the window, the Resource editor's included. The window is busy until
/// every one has finished, so overlapping mutations cannot end each other. A mutation finishes
/// whenever its work ends, even if its Library has left the window and its result never applies.
/// Observers are notified only when [`Self::is_busy`] changes.
#[derive(Default)]
pub(crate) struct MutationState {
    outstanding: HashSet<u64>,
    /// Never reused, so a ticket forgotten by a Library switch can't match a newer mutation.
    next_ticket: u64,
}

impl MutationState {
    pub(crate) fn is_busy(&self) -> bool {
        !self.outstanding.is_empty()
    }

    pub(crate) fn begin(&mut self, cx: &mut Context<Self>) -> MutationTicket {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.outstanding.insert(ticket);
        if self.outstanding.len() == 1 {
            cx.notify();
        }
        MutationTicket(ticket)
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "consuming the ticket prevents finishing the same mutation twice"
    )]
    pub(crate) fn finish(&mut self, ticket: MutationTicket, cx: &mut Context<Self>) {
        if self.outstanding.remove(&ticket.0) && self.outstanding.is_empty() {
            cx.notify();
        }
    }

    pub(crate) fn forget_outstanding(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            self.outstanding.clear();
            cx.notify();
        }
    }
}

pub struct KitlingDesktop {
    shell_state: Entity<ShellState>,
    pub(crate) settings_route: Entity<SettingsRoute>,
    /// Which instruction file the Instructions page's editor holds.
    pub(crate) instructions_route: Entity<InstructionsRoute>,
    pub(crate) settings_view: Option<Entity<SettingsView>>,
    pub(crate) setup_route: Entity<SetupRoute>,
    pub(crate) setup_view: Option<Entity<SetupView>>,
    harness_catalog: Option<Arc<HarnessCatalog>>,
    pub(crate) mutation_state: Entity<MutationState>,
    mutation_progress: Entity<MutationProgressView>,
    pub(crate) resource_editor: Option<Entity<ResourceEditorController>>,
    pub(crate) context_view: Option<Entity<ContextView>>,
    pub(crate) lifecycle_pending: bool,
    #[cfg(feature = "dev-fps")]
    pub(crate) fps_monitor: Option<Entity<gpui_fps::FpsMonitor>>,
    pub(crate) resource_route: Entity<ResourceRoute>,
    pub(crate) library: Entity<LibrarySessionController>,
    pub(crate) services: crate::shell::library_link::LibraryServices,
    pub(crate) library_route: Entity<LibraryRoute>,
    pub(crate) global_search_route: Entity<GlobalSearchRoute>,
    pub(crate) prompt_view: Option<Entity<PromptView>>,
    pub(crate) discover_view: Option<Entity<DiscoverView>>,
    pub(crate) usage_view: Option<Entity<UsageView>>,
    pub(crate) evals_view: Option<Entity<EvalsView>>,
    pub(crate) instructions_view: Option<Entity<InstructionsView>>,
    pub(crate) edit_when_loaded: Option<domain::identifiers::ResourceId>,
    pub(crate) selection_borrowed_by_usage: Option<(
        domain::identifiers::ResourceId,
        Option<domain::identifiers::ResourceId>,
    )>,
    pub(crate) focus_handle: FocusHandle,
    pub(crate) primary_sidebar: Entity<PrimarySidebarView>,
    pub(crate) titlebar_controls: Entity<TitlebarControlsView>,
    pub(crate) library_unavailable: Entity<LibraryUnavailableView>,
    subscriptions: Vec<Subscription>,
    pub(crate) discover_seen: DiscoverLocation,
    pub(super) held_notices: Vec<super::change_notices::HeldNotice>,
    pub(super) unexpected_quit_announced: bool,
    pub(super) whats_new_checked: bool,
    pub(super) held_discover_link: Option<domain::discover_link::DiscoverLink>,
    pub(super) numbered_copies_read: Option<engine::ids::LibraryId>,
    /// The Library whose plugin duplicate cleanup notice showed (or was dismissed earlier).
    pub(super) plugin_duplicate_cleanup_shown: Option<engine::ids::LibraryId>,
    /// The Library whose cleanup record is being read, so one read runs at a time.
    pub(super) plugin_duplicate_cleanup_reading: Option<engine::ids::LibraryId>,
    pub(super) root_changes_announced: Vec<engine::harness_catalog::TargetRootChange>,
    /// The harnesses this window's new-harness toast offers, while it shows.
    pub(super) new_harness_toast: Option<super::setup_toasts::ShownOffer>,
}

impl Focusable for KitlingDesktop {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

pub(crate) struct ShellStartup {
    pub(crate) data_root: Option<PathBuf>,
    pub(crate) freshness: LibraryFreshness,
    pub(crate) sidebar_surface_mode: SidebarSurfaceMode,
    pub(crate) theme_preference: ThemePreference,
    pub(crate) setup_preferences: SetupPreferences,
    pub(crate) setup_unfinished: bool,
}

impl KitlingDesktop {
    pub(crate) fn new(
        data_root: Option<PathBuf>,
        freshness: LibraryFreshness,
        sidebar_surface_mode: SidebarSurfaceMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The preferences read at startup, from the installed writer: no file is read here.
        let (mut setup_preferences, _) = desktop_app::preference_writer::load_setup(cx);
        let (theme_preference, _) = desktop_app::preference_writer::current_theme(cx);
        let setup_unfinished = setup_preferences.is_setup_unfinished();
        if setup_preferences.should_present_first_start() {
            drop(desktop_app::preference_writer::change_setup(
                desktop_app::preference_writer::SetupPreferenceChange::Seen,
                cx,
            ));
            (setup_preferences, _) = desktop_app::preference_writer::load_setup(cx);
        }
        let this = Self::from_startup(
            ShellStartup {
                data_root,
                freshness,
                sidebar_surface_mode,
                theme_preference,
                setup_preferences,
                setup_unfinished,
            },
            window,
            cx,
        );
        // Check availability in the background at startup, but leave download,
        // installation, and restart explicitly under the user's control.
        let updater = this.settings_route.read(cx).updater();
        updater.update(cx, gpui_updater::Updater::check);
        // The supervisor's registration is the one Library open: it validates and migrates the
        // Library, and its lanes recover interrupted operations on their first open.
        this.library.update(cx, |library, cx| {
            library.start_library_watcher(window, cx);
        });
        this.restore_account(cx);
        this
    }

    fn window_activated(&self, cx: &mut Context<Self>) {
        self.library.read(cx).window_activated(cx);
        self.restore_account(cx);
    }

    /// Signs the person in again from the Keychain, unless an earlier restore got an answer.
    pub(super) fn restore_account(&self, cx: &mut Context<Self>) {
        self.settings_route
            .read(cx)
            .account_runtime()
            .update(cx, AccountRuntime::restore);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "creates the always-present routes and panes in dependency order"
    )]
    pub(crate) fn from_startup(
        startup: ShellStartup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let freshness = startup.freshness;
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search skills")
                .clean_on_escape()
        });
        let library_route = cx.new(|cx| LibraryRoute::new(search, cx));
        let global_search_route = cx.new(|_| GlobalSearchRoute::default());
        SettingsRoute::apply_theme(startup.theme_preference, window, cx);
        let initial_route = initial_route_for_startup(startup.setup_unfinished, freshness);
        // The Library route lists what the opening page shows; after Setup, that is Skills.
        let opening_kind = crate::shell::navigation::page_kind(initial_route)
            .unwrap_or(crate::routes::library::library_projection::KindFilter::Skill);
        library_route.update(cx, |route, _| route.set_kind_filter(opening_kind));
        let focus_handle = cx.focus_handle();
        let sidebar_surface_mode = startup.sidebar_surface_mode;
        let shell_state =
            cx.new(|_| ShellState::new(initial_route, sidebar_surface_mode, focus_handle.clone()));
        let setup_route = cx.new(|cx| {
            SetupRoute::new(
                // A new Library is set up from the start.
                if freshness.is_fresh() {
                    SetupPreferences::default()
                } else {
                    startup.setup_preferences
                },
                window,
                cx,
            )
        });
        let mutation_state = cx.new(|_| MutationState::default());
        let library = cx.new(|cx| {
            LibrarySessionController::new(
                startup.data_root,
                library_route.clone(),
                global_search_route.clone(),
                setup_route.clone(),
                shell_state.clone(),
                mutation_state.clone(),
                cx,
            )
        });
        let mutation_progress = cx.new(|cx| {
            MutationProgressView::new(&mutation_state, &library_route, shell_state.clone(), cx)
        });
        let account_runtime = AccountRuntime::shared(cx);
        let settings_route = cx.new(|cx| SettingsRoute::new(account_runtime.clone(), cx));
        let instructions_route = cx.new(|_| InstructionsRoute::default());
        let resource_route = cx.new(|cx| {
            ResourceRoute::new(
                library.clone(),
                shell_state.clone(),
                settings_route.clone(),
                window,
                cx,
            )
        });
        let primary_sidebar = cx.new(|cx| {
            PrimarySidebarView::new(
                shell_state.clone(),
                &library_route,
                &library,
                account_runtime,
                settings_route.read(cx).updater(),
                cx,
            )
        });
        let titlebar_controls = cx.new(|cx| TitlebarControlsView::new(shell_state.clone(), cx));
        let gate = library.read(cx).gate().clone();
        let services = library.read(cx).services();
        let library_unavailable =
            cx.new(|cx| LibraryUnavailableView::new(gate, focus_handle.clone(), cx));
        let mut this = Self {
            shell_state,
            settings_route,
            instructions_route,
            settings_view: None,
            setup_route,
            setup_view: None,
            harness_catalog: None,
            mutation_state,
            mutation_progress,
            resource_editor: None,
            context_view: None,
            lifecycle_pending: false,
            prompt_view: None,
            discover_view: None,
            usage_view: None,
            evals_view: None,
            instructions_view: None,
            edit_when_loaded: None,
            selection_borrowed_by_usage: None,
            #[cfg(feature = "dev-fps")]
            fps_monitor: None,
            resource_route,
            library,
            services,
            library_route,
            global_search_route,
            focus_handle,
            primary_sidebar,
            titlebar_controls,
            library_unavailable,
            subscriptions: Vec::new(),
            discover_seen: DiscoverLocation::lists(),
            held_notices: Vec::new(),
            unexpected_quit_announced: false,
            whats_new_checked: false,
            held_discover_link: None,
            numbered_copies_read: None,
            plugin_duplicate_cleanup_shown: None,
            plugin_duplicate_cleanup_reading: None,
            root_changes_announced: Vec::new(),
            new_harness_toast: None,
        };
        this.shell_state.update(cx, |state, cx| {
            state.set_window_width(window.viewport_size().width, cx);
        });
        this.subscriptions = this.observe_window(window, cx);
        let panes = this.observe_panes(window, cx);
        this.subscriptions.extend(panes);
        let links = this.observe_discover_links(window, cx);
        this.subscriptions.push(links);
        this.observe_harnesses(window, cx);
        let new_harnesses = Self::observe_new_harnesses(window, cx);
        this.subscriptions.extend(new_harnesses);
        let unexpected_quit = Self::observe_unexpected_quit(window, cx);
        this.subscriptions.push(unexpected_quit);
        if initial_route == Route::Setup {
            this.setup_view(window, cx);
        }
        this.focus_initial_route(window, cx);
        this
    }

    /// Setup takes focus when the window opens on it; otherwise the shell root does, so the
    /// shell's shortcuts work before anything else is focused.
    fn focus_initial_route(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.route(cx) == Route::Setup {
            self.setup_route.focus_handle(cx).focus(window, cx);
        } else {
            self.focus_handle.focus(window, cx);
        }
    }

    fn maybe_show_whats_new(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.whats_new_checked
            || self.route(cx) == Route::Setup
            || self.library.read(cx).gate().read(cx).gate()
                != crate::features::library_unavailable::LibraryGate::Workspace
            || window.root::<gpui_component::Root>().flatten().is_none()
        {
            return;
        }
        self.whats_new_checked = true;
        crate::routes::settings::whats_new::show_after_update(window, cx);
    }

    fn observe_window(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<Subscription> {
        let updater = self.settings_route.read(cx).updater();
        // The shell state also notifies on every history step; the shell places only these.
        let state = self.shell_state.read(cx);
        let mut placed = (state.route(), state.sidebar_collapsed());
        let gate = self.library.read(cx).gate().clone();
        let mut previous_gate = gate.read(cx).gate();
        cx.defer_in(window, |this, window, cx| {
            this.maybe_show_whats_new(window, cx);
        });
        vec![
            cx.observe_window_appearance(window, |_, window, cx| {
                // The window reports appearance changes its theme mode doesn't follow (a
                // vibrancy change); syncing reloads the theme and redraws every window.
                if desktop_app::preference_writer::theme(cx)
                    .map_or(ThemePreference::System, |(value, _)| value)
                    == ThemePreference::System
                    && Theme::global(cx).mode != ThemeMode::from(window.appearance())
                {
                    Theme::sync_system_appearance(Some(window), cx);
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.window_activated(cx);
                }
            }),
            cx.observe_in(&updater, window, {
                // Each version is announced once, however often the updater says it again.
                let mut announced: Option<String> = None;
                move |_, updater, window, cx| match updater.read(cx).status() {
                    UpdateStatus::Errored(error) => {
                        tracing::warn!(%error, "update check failed");
                    }
                    UpdateStatus::Available(version) => {
                        let version = version.to_string();
                        if announced.as_deref() != Some(version.as_str()) {
                            window.push_notification(
                                Notification::info(format!(
                                    "Kitling {version} is available. Install it from Help → Check for Updates."
                                ))
                                .id::<UpdateAvailableNotice>(),
                                cx,
                            );
                            announced = Some(version);
                        }
                    }
                    _ => {}
                }
            }),
            // A narrow window hides the sidebar; the panes follow the content column's width.
            cx.observe_window_bounds(window, |this, window, cx| {
                this.shell_state.update(cx, |state, cx| {
                    state.set_window_width(window.viewport_size().width, cx);
                });
                this.sync_pane_layout(window, cx);
            }),
            cx.observe_in(&self.shell_state, window, move |this, state, window, cx| {
                let state = state.read(cx);
                let current = (state.route(), state.sidebar_collapsed());
                if current != placed {
                    placed = current;
                    this.sync_pane_layout(window, cx);
                    cx.notify();
                }
                // Leaving Setup shows what waited while it showed, reads the copies made by
                // mistake it kept from being reviewed, and tells the harness folders that changed.
                this.release_held_notices(window, cx);
                this.release_held_discover_link(window, cx);
                this.read_numbered_copies(window, cx);
                this.read_plugin_duplicate_cleanup(window, cx);
                this.announce_root_changes(window, cx);
                this.announce_unexpected_quit(window, cx);
                this.maybe_show_whats_new(window, cx);
            }),
            // The Library gate replaces the workspace while opening or unavailable; the shell
            // redraws only when the gate transitions, and an unavailable screen takes focus.
            cx.observe_in(&gate, window, move |this, gate, window, cx| {
                let current = gate.read(cx).gate();
                if current != previous_gate {
                    previous_gate = current;
                    match current {
                        crate::features::library_unavailable::LibraryGate::Unavailable(_)
                            if this.route(cx) != Route::Settings =>
                        {
                            this.library_unavailable
                                .update(cx, |view, cx| view.focus_first(window, cx));
                        }
                        crate::features::library_unavailable::LibraryGate::Workspace => {
                            this.focus_initial_route(window, cx);
                            this.maybe_show_whats_new(window, cx);
                        }
                        crate::features::library_unavailable::LibraryGate::OpeningQuiet
                        | crate::features::library_unavailable::LibraryGate::Unavailable(_) => {}
                    }
                    cx.notify();
                }
            }),
            // A focused element that leaves the frame (a closed editor, a pane that unmounted)
            // leaves the window with no focus path, so it dispatches menu commands and shortcuts
            // to its root, past every shell handler, and they silently do nothing. Focus returns
            // to the route instead. A dialog or sheet restores its own focus when it closes.
            // Only a window hosted in `Root` can show either; asking another one panics.
            cx.on_focus_lost(window, |this, window, cx| {
                if !modal_open(window, cx) {
                    this.focus_initial_route(window, cx);
                }
            }),
        ]
    }

    /// A Discover link the directory doesn't list says so; the page stays as it was.
    fn observe_discover_links(&self, window: &Window, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe_in(
            &self.library.read(cx).discover_picks().clone(),
            window,
            |_, _, _: &DiscoverLinkMissed, window, cx| {
                window.push_notification(
                    Notification::info(NOT_IN_DIRECTORY).id::<NotInDirectoryNotice>(),
                    cx,
                );
            },
        )
    }

    fn observe_panes(&self, window: &Window, cx: &mut Context<Self>) -> Vec<Subscription> {
        let collection = self.resource_route.read(cx).collection_view().clone();
        vec![
            cx.subscribe_in(&self.library, window, |this, _, event, window, cx| {
                if matches!(event, LibrarySessionEvent::StatusUpdated) {
                    this.announce_changes_to_commit(window, cx);
                    this.read_numbered_copies(window, cx);
                    this.read_plugin_duplicate_cleanup(window, cx);
                }
            }),
            cx.subscribe_in(
                &self.primary_sidebar,
                window,
                |this, _, event, window, cx| {
                    this.handle_primary_sidebar_event(event, window, cx);
                },
            ),
            cx.subscribe_in(&collection, window, |this, _, event, window, cx| {
                this.handle_collection_event(event, window, cx);
            }),
            // A proposed source or a trust request is not about a Resource, so it is announced
            // once when it arrives; it stays listed in Settings until answered.
            cx.subscribe_in(
                &self.library.read(cx).requests().clone(),
                window,
                |this, _, RequestArrived(request), window, cx| {
                    this.announce_request(request.clone(), window, cx);
                },
            ),
            cx.subscribe_in(
                &self.library.read(cx).requests().clone(),
                window,
                |this, _, ApprovalLinkResolved(place), window, cx| {
                    this.show_approval_place(place, window, cx);
                },
            ),
            cx.subscribe_in(
                &self.library.read(cx).requests().clone(),
                window,
                |this, _, ApprovalLinkDecided(resource_id), window, cx| {
                    this.show_decided_approval(resource_id, window, cx);
                },
            ),
            cx.subscribe_in(
                &self.library.read(cx).changes().clone(),
                window,
                |this, _, ChangeArrived(notice), window, cx| {
                    this.announce_change(notice.clone(), window, cx);
                },
            ),
            cx.subscribe_in(
                &self.resource_route,
                window,
                |this, _, event, window, cx| this.handle_resource_route_event(event, window, cx),
            ),
            cx.subscribe_in(
                &self.global_search_route,
                window,
                |this, _, event, window, cx| match event {
                    GlobalSearchRouteEvent::OpenTarget(target) => {
                        // A result opened by an Enter that waited for its query's answer
                        // arrives with the palette still open.
                        if this.global_search_route.read(cx).is_active() {
                            window.close_dialog(cx);
                        }
                        this.open_global_search_target(target.clone(), window, cx);
                    }
                    GlobalSearchRouteEvent::SearchDiscover(query) => {
                        this.search_discover(query, window, cx);
                    }
                    GlobalSearchRouteEvent::QueryChanged | GlobalSearchRouteEvent::Closed => {}
                },
            ),
        ]
    }

    fn announce_changes_to_commit(&self, window: &mut Window, cx: &mut Context<Self>) {
        let changes = self
            .library
            .update(cx, |library, cx| library.take_new_changes(cx));
        let Some(first) = changes.first() else {
            return;
        };
        let message = changes_to_commit_notice(&first.project_name, &changes);
        window.push_notification(
            gpui_component::notification::Notification::info(message),
            cx,
        );
    }

    fn handle_resource_route_event(
        &mut self,
        event: &ResourceRouteEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ResourceRouteEvent::CloseDetails => {
                self.close_resource_details(&CloseResourceDetails, window, cx);
            }
            ResourceRouteEvent::ShowVersionHistory { select } => {
                self.show_version_history(select.clone(), window, cx);
            }
            ResourceRouteEvent::ShowWaitingUpdate => self.show_waiting_update(window, cx),
            ResourceRouteEvent::LeaveVersionHistory => {
                self.leave_version_history(window, cx);
            }
            ResourceRouteEvent::ShowSources => {
                self.open_settings_page(
                    crate::shell::navigation::SettingsPage::Sources,
                    window,
                    cx,
                );
            }
            ResourceRouteEvent::ManageHarnesses => {
                self.open_settings_page(
                    crate::shell::navigation::SettingsPage::Harnesses,
                    window,
                    cx,
                );
            }
            ResourceRouteEvent::ShowProject(project_id) => {
                self.show_project(project_id.clone(), window, cx);
            }
            ResourceRouteEvent::OpenEvalSheet(resource_id) => {
                let resource_id = resource_id.clone();
                // The sheet opens on the overview this visit reads, so it builds on the
                // skill's current head.
                self.evals_view(window, cx).update(cx, |view, _| {
                    view.add_eval_when_read(resource_id, window);
                });
                self.show_evals(&crate::actions::ShowEvals, window, cx);
            }
            ResourceRouteEvent::SeeEvalCases(resource_id) => {
                let resource_id = resource_id.clone();
                self.evals_view(window, cx).update(cx, |view, cx| {
                    view.see_cases(resource_id, cx);
                });
                self.show_evals(&crate::actions::ShowEvals, window, cx);
            }
            ResourceRouteEvent::OpenInEvals(resource_id) => {
                let resource_id = resource_id.clone();
                self.evals_view(window, cx).update(cx, |view, cx| {
                    view.select(resource_id, cx);
                });
                self.show_evals(&crate::actions::ShowEvals, window, cx);
            }
            ResourceRouteEvent::OpenResource(resource_id) => {
                self.open_resource(resource_id.clone(), window, cx);
            }
            ResourceRouteEvent::DetailLoaded => {
                self.follow_detail_to_its_page(window, cx);
                self.edit_if_waiting(window, cx);
            }
            ResourceRouteEvent::DetailFailed { resource_id } => {
                if self.edit_when_loaded.as_ref() == Some(resource_id) {
                    self.edit_when_loaded = None;
                    self.restore_selection_after_usage_edit(window, cx);
                }
            }
            ResourceRouteEvent::DeletionsEnded => {
                if let Some(usage) = &self.usage_view {
                    usage.update(cx, UsageView::refresh);
                }
            }
        }
    }

    fn observe_harnesses(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return;
        };
        let availability = supervisor.harness_availability().clone();
        self.announce_root_changes(window, cx);
        self.subscriptions
            .push(cx.observe_in(&availability, window, |this, _, window, cx| {
                this.announce_root_changes(window, cx);
            }));
    }

    pub(crate) fn route(&self, cx: &App) -> Route {
        self.shell_state.read(cx).route()
    }

    pub(crate) const fn shell_state(&self) -> &Entity<ShellState> {
        &self.shell_state
    }

    pub(crate) fn mutation_busy(&self, cx: &App) -> bool {
        self.mutation_state.read(cx).is_busy()
    }

    pub(crate) fn prompt_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PromptView> {
        if let Some(view) = &self.prompt_view {
            return view.clone();
        }
        let library = self.library.clone();
        let layout = self.pane_layout(window, cx);
        let view = cx.new(|cx| {
            let mut view = PromptView::new(&library, window, cx);
            view.set_pane_layout(layout, cx);
            view
        });
        self.subscriptions.push(cx.subscribe_in(
            &view,
            window,
            |this, _, event, _, cx| match event {
                PromptViewEvent::OpenChanged => this.record_shown_editors(cx),
            },
        ));
        let uses = view.read(cx).harness_uses().clone();
        self.open_settings_from_uses(&uses, window, cx);
        self.prompt_view = Some(view.clone());
        view
    }

    /// Setting up a harness from a prompt's or context's Use in… opens Settings › Agent access.
    fn open_settings_from_uses(
        &mut self,
        uses: &Entity<HarnessUses>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.subscriptions
            .push(
                cx.subscribe_in(uses, window, |this, _, event, window, cx| match event {
                    HarnessUsesEvent::OpenAgentAccess => this.open_settings_page(
                        crate::shell::navigation::SettingsPage::Agents,
                        window,
                        cx,
                    ),
                }),
            );
    }

    fn pane_layout(&self, window: &Window, cx: &App) -> PaneLayout {
        let sidebar = SIDEBAR_MEASUREMENTS.width(self.shell_state.read(cx).sidebar_collapsed());
        let width = window.viewport_size().width;
        PaneLayout::for_widths(width, width - sidebar)
    }

    fn sync_pane_layout(&self, window: &Window, cx: &mut Context<Self>) {
        let layout = self.pane_layout(window, cx);
        if let Some(view) = &self.prompt_view {
            view.update(cx, |view, cx| view.set_pane_layout(layout, cx));
        }
        if let Some(view) = &self.context_view {
            view.update(cx, |view, cx| view.set_pane_layout(layout, cx));
        }
        if let Some(view) = &self.instructions_view {
            view.update(cx, |view, cx| view.set_pane_layout(layout, cx));
        }
    }

    pub(crate) fn search_discover(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = HeldNavigation::DiscoverSearch(query.to_owned());
        if self.settle_instruction_editor(held, window, cx) {
            return;
        }
        self.show_discover(&crate::actions::ShowDiscover, window, cx);
        // The picks hold the query; Discover shows a query set elsewhere in its field.
        let picks = self.library.read(cx).discover_picks().clone();
        picks.update(cx, |picks, cx| picks.set_query(query, cx));
        let search = self.discover_view(window, cx).read(cx).search_input();
        search.read(cx).focus_handle(cx).focus(window, cx);
    }

    pub(crate) fn discover_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DiscoverView> {
        if let Some(view) = &self.discover_view {
            return view.clone();
        }
        let picks = self.library.read(cx).discover_picks().clone();
        let sources = self.library.read(cx).sources().clone();
        self.subscriptions.push(cx.observe(&picks, |this, _, cx| {
            this.record_discover_step(cx);
        }));
        let view = cx.new(|cx| DiscoverView::new(picks, sources, window, cx));
        self.subscriptions.push(
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                DiscoverViewEvent::Install(entry) => {
                    let entry = (**entry).clone();
                    this.services
                        .discover
                        .update(cx, |flow, cx| flow.open_pick_install(entry, window, cx));
                }
                DiscoverViewEvent::Refresh => {
                    this.services
                        .discover
                        .update(cx, |flow, cx| flow.refresh_picks(cx));
                }
                DiscoverViewEvent::ReadInstructions(key, entry) => {
                    this.services.discover.update(cx, |flow, cx| {
                        flow.read_instructions(key.clone(), std::sync::Arc::clone(entry), cx);
                    });
                }
                DiscoverViewEvent::InstallPlugin(plugin) => {
                    let plugin = (**plugin).clone();
                    this.services
                        .discover
                        .update(cx, |flow, cx| flow.open_plugin_install(plugin, window, cx));
                }
                DiscoverViewEvent::InstallRepository(install) => {
                    this.services.discover.update(cx, |flow, cx| {
                        flow.install_discovered_repository(install, window, cx);
                    });
                }
                DiscoverViewEvent::OpenMarketplace(marketplace, flags) => {
                    let marketplace = std::sync::Arc::clone(marketplace);
                    let flags = flags.clone();
                    this.services.discover_picks.update(cx, |picks, cx| {
                        picks.show_marketplace(marketplace, flags, cx);
                    });
                }
                DiscoverViewEvent::ToggleFollow => {
                    this.services
                        .discover
                        .update(cx, |flow, cx| flow.toggle_marketplace_follow(window, cx));
                }
                DiscoverViewEvent::RemoveMarketplace(catalog) => {
                    let catalog = (**catalog).clone();
                    let resource_route = this.resource_route.clone();
                    this.services.discover.update(cx, |flow, cx| {
                        flow.confirm_remove_marketplace(
                            catalog,
                            move |members, on_confirmed, window, cx| {
                                resource_route.update(cx, |route, cx| {
                                    route.request_source_deletion(
                                        members,
                                        Some(on_confirmed),
                                        window,
                                        cx,
                                    );
                                });
                            },
                            window,
                            cx,
                        );
                    });
                }
                DiscoverViewEvent::OpenInLibrary(resource_id) => {
                    this.open_resource(resource_id.clone(), window, cx);
                }
                DiscoverViewEvent::AddFromGit(install) => {
                    this.services.discover.update(cx, |flow, cx| {
                        flow.open_add_from_git_at(install, window, cx);
                    });
                }
            }),
        );
        self.discover_view = Some(view.clone());
        view
    }

    fn harness_catalog(&mut self) -> Arc<HarnessCatalog> {
        Arc::clone(
            self.harness_catalog
                .get_or_insert_with(|| Arc::new(runtime::harness_catalog::current())),
        )
    }

    pub(crate) fn settings_view(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Entity<SettingsView> {
        if let Some(view) = &self.settings_view {
            return view.clone();
        }
        let catalog = self.harness_catalog();
        let surface_mode = self.shell_state.read(cx).surface_mode();
        let view = cx.new(|cx| {
            SettingsView::new(
                self.settings_route.clone(),
                self.library.clone(),
                self.resource_route.clone(),
                catalog,
                surface_mode,
                cx,
            )
        });
        self.subscriptions.push(
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match *event {
                SettingsEvent::ShowPage(page) => this.set_settings_page(page, window, cx),
                SettingsEvent::Leave => this.leave_settings(window, cx),
                SettingsEvent::OpenInstructions(harness) => {
                    this.show_harness_instructions(harness, window, cx);
                }
                SettingsEvent::ShowSourceMembers(ref filter) => {
                    this.show_source_members(filter.clone(), window, cx);
                }
            }),
        );
        self.settings_view = Some(view.clone());
        view
    }

    pub(crate) fn setup_view(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Entity<SetupView> {
        if let Some(view) = &self.setup_view {
            return view.clone();
        }
        let catalog = self.harness_catalog();
        let library = self.library.clone();
        let view = cx.new(|cx| SetupView::new(library, &catalog, cx));
        self.subscriptions.push(
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                SetupEvent::Retry => {
                    this.library
                        .update(cx, |library, cx| library.retry_setup(window, cx));
                }
                SetupEvent::ReturnToLibrary => {
                    // Setup just ended: the first look at the Library is not a list of an
                    // earlier Kitling's mistakes. The review waits for the next launch.
                    this.numbered_copies_read = this.library.read(cx).library_id(cx);
                    this.return_to_library(&ReturnToLibrary, window, cx);
                }
                SetupEvent::ChoicesConfirmed => {
                    this.library
                        .update(cx, LibrarySessionController::resume_auto_adoption);
                }
                SetupEvent::Leave => this.leave_setup(window, cx),
            }),
        );
        self.setup_view = Some(view.clone());
        view
    }

    pub(crate) fn usage_view(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Entity<UsageView> {
        if let Some(view) = &self.usage_view {
            return view.clone();
        }
        let library = self.library.clone();
        let shell_state = self.shell_state.clone();
        let view = cx.new(|cx| UsageView::new(&library, shell_state, cx));
        self.subscriptions.push(
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                UsageViewEvent::OpenResource(resource_id) => {
                    this.open_from_usage(
                        resource_id.clone(),
                        crate::shell::route_events::UsageOpen::View,
                        window,
                        cx,
                    );
                }
                UsageViewEvent::EditResource(resource_id) => {
                    this.open_from_usage(
                        resource_id.clone(),
                        crate::shell::route_events::UsageOpen::Edit,
                        window,
                        cx,
                    );
                }
                UsageViewEvent::DeleteResources {
                    targets,
                    unreported,
                } => {
                    this.resource_route.update(cx, |route, cx| {
                        route.request_targets_deletion(targets.clone(), unreported, window, cx);
                    });
                }
                UsageViewEvent::TurnOffResources { targets, turn_on } => {
                    this.resource_route.update(cx, |route, cx| {
                        route.turn_off_resources(
                            targets.clone(),
                            Switch::turning_on(*turn_on),
                            Announce::Always,
                            window,
                            cx,
                        );
                    });
                }
                UsageViewEvent::PeriodChanged(previous) => {
                    this.record_usage_period_step(*previous, cx);
                }
                UsageViewEvent::ManageHarnesses => {
                    this.open_settings_page(
                        crate::shell::navigation::SettingsPage::Harnesses,
                        window,
                        cx,
                    );
                }
            }),
        );
        self.usage_view = Some(view.clone());
        view
    }

    pub(crate) fn instructions_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InstructionsView> {
        if let Some(view) = &self.instructions_view {
            return view.clone();
        }
        let library_route = self.library_route.clone();
        let settings_route = self.settings_route.clone();
        let instructions_route = self.instructions_route.clone();
        let shell_state = self.shell_state.clone();
        let layout = self.pane_layout(window, cx);
        let view = cx.new(|cx| {
            let mut view = InstructionsView::new(
                library_route,
                settings_route,
                instructions_route,
                shell_state,
                window,
                cx,
            );
            view.set_pane_layout(layout, cx);
            view
        });
        let editor = self.resource_editor(window, cx);
        view.update(cx, |view, cx| view.attach_editor(&editor, window, cx));
        self.instructions_view = Some(view.clone());
        view
    }

    /// Settings › Harnesses' link: the Instructions page, on the file `harness` reads (or new
    /// instructions for it).
    pub(crate) fn show_harness_instructions(
        &mut self,
        harness: domain::harness::HarnessId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_instructions(&crate::actions::ShowInstructions, window, cx);
        if self.route(cx) == desktop_app::navigation::Route::Instructions {
            self.resource_editor(window, cx).update(cx, |editor, cx| {
                editor.open_harness_instruction_page(harness, window, cx);
            });
        }
    }

    pub(crate) fn focus_instructions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.instructions_view(window, cx);
        view.focus_handle(cx).focus(window, cx);
    }

    pub(crate) fn evals_view(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Entity<EvalsView> {
        if let Some(view) = &self.evals_view {
            return view.clone();
        }
        let library = self.library.clone();
        let shell_state = self.shell_state.clone();
        let attempts = self.resource_route.read(cx).version_history().clone();
        let view = cx.new(|cx| EvalsView::new(&library, shell_state, attempts, cx));
        self.subscriptions.push(
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                EvalsViewEvent::OpenResource(resource_id) => {
                    this.open_resource(resource_id.clone(), window, cx);
                }
                EvalsViewEvent::ReturnToLibrary => {
                    this.navigate_back(&crate::actions::NavigateBack, window, cx);
                }
                EvalsViewEvent::ManageHarnesses => {
                    this.open_settings_page(
                        crate::shell::navigation::SettingsPage::Harnesses,
                        window,
                        cx,
                    );
                }
            }),
        );
        self.evals_view = Some(view.clone());
        view
    }

    pub(crate) fn context_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextView> {
        if let Some(view) = &self.context_view {
            return view.clone();
        }
        let library = self.library.clone();
        let library_route = self.library_route.clone();
        let layout = self.pane_layout(window, cx);
        let view = cx.new(|cx| {
            let mut view = ContextView::new(&library, &library_route, window, cx);
            view.set_pane_layout(layout, cx);
            view
        });
        self.subscriptions
            .push(cx.subscribe(&view, |this, _, event, cx| match event {
                ContextViewEvent::OpenChanged => this.record_shown_editors(cx),
            }));
        let uses = view.read(cx).harness_uses().clone();
        self.open_settings_from_uses(&uses, window, cx);
        self.context_view = Some(view.clone());
        view
    }

    pub(crate) fn resource_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ResourceEditorController> {
        if let Some(editor) = &self.resource_editor {
            return editor.clone();
        }
        let state = cx.new(|cx| ResourceEditorState::for_window(self.library.clone(), window, cx));
        let editor = cx.new(|cx| {
            ResourceEditorController::new(
                state.clone(),
                self.library.clone(),
                self.resource_route.clone(),
                self.instructions_route.clone(),
                self.shell_state.clone(),
                window,
                cx,
            )
        });
        self.subscriptions.push(
            cx.subscribe_in(&editor, window, |this, _, event, window, cx| {
                this.handle_resource_editor_event(event, window, cx);
            }),
        );
        self.resource_route
            .update(cx, |route, cx| route.attach_editor(state, cx));
        self.resource_editor = Some(editor.clone());
        if let Some(view) = self.instructions_view.clone() {
            view.update(cx, |view, cx| view.attach_editor(&editor, window, cx));
        }
        editor
    }

    pub(crate) const fn mutation_progress(&self) -> &Entity<MutationProgressView> {
        &self.mutation_progress
    }

    pub(crate) fn change_setup_preference(
        &self,
        change: desktop_app::preference_writer::SetupPreferenceChange,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Result<(), desktop_app::preference_writer::PreferenceError>> {
        self.settings_route
            .update(cx, |settings, cx| settings.change_setup(change, cx))
    }
}

#[cfg(test)]
#[path = "desktop_shell_tests.rs"]
mod filter_navigation_tests;

#[cfg(test)]
#[path = "desktop_startup_tests.rs"]
mod startup_route_tests;

#[cfg(test)]
#[path = "desktop_library_tests.rs"]
mod library_integration_tests;

#[cfg(test)]
#[path = "requests_tests.rs"]
mod requests_tests;

#[cfg(test)]
#[path = "change_notices_tests.rs"]
mod change_notices_tests;

/// Whether something that takes the keyboard is open over the shell.
fn modal_open(window: &mut Window, cx: &mut App) -> bool {
    window.has_active_prompt()
        || window.root::<gpui_component::Root>().flatten().is_some()
            && (window.has_active_dialog(cx)
                || window.has_active_sheet(cx)
                || window.attached_sheet(cx).is_some())
}

pub(crate) fn changes_to_commit_notice(
    project_name: &str,
    changes: &[crate::routes::library::library_session_controller::NewChange],
) -> String {
    let project = domain::trust::visible_text(project_name);
    match changes {
        [only] => format!(
            "{} in {project}. Commit it in git when you're ready.",
            crate::shell::project_menu::change_line(&only.change)
        ),
        several => format!(
            "{} in {project}. Commit them in git when you're ready.",
            crate::shell::project_menu::changes_to_commit_label(several.len())
        ),
    }
}
