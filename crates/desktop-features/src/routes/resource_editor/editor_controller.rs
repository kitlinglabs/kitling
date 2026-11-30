//! The Resource editor controller: owns the editor state and its create flow, and runs the sheet,
//! create dialog, import, save, and Settings harness instruction workflows (in `controller.rs`
//! and `save.rs`). It follows the Resources route for the detail a
//! proposal review or an instruction page waits on. Routing and navigation history stay with the
//! shell, which subscribes to [`ResourceEditorEvent`] for what a save, an import, or a discard
//! leads to.

use crate::routes::library::library_projection::KindFilter;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::controller::ResourceCreation;
use crate::routes::resource_editor::state::ResourceEditorState;
use crate::routes::resources::resource_route::{ResourceRoute, ResourceRouteEvent};
use crate::routes::resources::version_history::{VersionHistory, VersionHistoryEvent};
use crate::routes::settings::settings_route::{HeldNavigation, SettingsRoute};
use crate::shell::desktop_shell::{MutationState, MutationTicket};
use crate::shell::shell_state::ShellState;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use domain::identifiers::ResourceId;
use engine::read_models::LibraryStatusReadModel;
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Subscription, Window};
use gpui_component::WindowExt as _;

/// What the editor asks of the shell, which owns routing and navigation history.
pub(crate) enum ResourceEditorEvent {
    /// A create or edit committed and the editor closed: show `resource_id` on the Resources
    /// route, filtered to `return_scope`, with the Library status the save published.
    Saved {
        resource_id: ResourceId,
        return_scope: KindFilter,
        read_model: std::sync::Arc<LibraryStatusReadModel>,
    },
    /// An import committed: show `resource_id` on the Resources route, unfiltered, with the
    /// Library status the import published.
    Imported {
        resource_id: ResourceId,
        read_model: std::sync::Arc<LibraryStatusReadModel>,
    },
    /// The editor's changes were discarded; `resume` is the navigation the discard prompt held.
    Discarded { resume: Option<HeldNavigation> },
}

/// Window-local Resource editor: the editor sheet and create dialog on the Resources route, and
/// the harness instruction editor on Settings.
pub(crate) struct ResourceEditorController {
    pub(super) state: Entity<ResourceEditorState>,
    /// The editor's create flow; the editor opens from Resources and Settings.
    pub(super) creation: ResourceCreation,
    pub(super) library: Entity<LibrarySessionController>,
    pub(super) library_route: Entity<LibraryRoute>,
    pub(super) resource_route: Entity<ResourceRoute>,
    pub(super) settings_route: Entity<SettingsRoute>,
    /// Read for the route: an instruction page opens its editor only while Settings shows.
    pub(super) shell_state: Entity<ShellState>,
    /// Where a discard of the open editor stands.
    pub(super) discard: DiscardPhase,
    /// The open instruction's versions, shown in the instruction editor in place of its text.
    pub(crate) instruction_history: Entity<VersionHistory>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ResourceEditorEvent> for ResourceEditorController {}

/// Where a discard of the open editor stands: idle, asking, or clearing its local draft. One
/// discard at a time, so the navigation it holds resumes once.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DiscardPhase {
    #[default]
    Idle,
    Asking,
    Clearing,
}

impl DiscardPhase {
    /// Starts asking; false while another discard is asked or clearing.
    pub(crate) fn begin(&mut self) -> bool {
        if *self != Self::Idle {
            return false;
        }
        *self = Self::Asking;
        true
    }

    /// The person chose Discard and the local draft is being cleared.
    pub(crate) const fn clearing(&mut self) {
        *self = Self::Clearing;
    }

    /// The discard was kept, refused, failed, or finished.
    pub(crate) const fn end(&mut self) {
        *self = Self::Idle;
    }
}

impl ResourceEditorController {
    pub(crate) fn new(
        state: Entity<ResourceEditorState>,
        library: Entity<LibrarySessionController>,
        resource_route: Entity<ResourceRoute>,
        settings_route: Entity<SettingsRoute>,
        shell_state: Entity<ShellState>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let library_route = library.read(cx).library_route().clone();
        let instruction_history = cx.new(|cx| VersionHistory::new(library.clone(), cx));
        let mut subscriptions = vec![cx.subscribe_in(
            &resource_route,
            window,
            |this, _, event, window, cx| match event {
                ResourceRouteEvent::DetailLoaded => {
                    this.finish_harness_instruction_open(window, cx);
                }
                ResourceRouteEvent::DetailFailed { resource_id } => {
                    this.settings_route.update(cx, |route, cx| {
                        route.instruction_detail_failed(resource_id, cx);
                    });
                }
                ResourceRouteEvent::CloseDetails
                | ResourceRouteEvent::ShowVersionHistory { .. }
                | ResourceRouteEvent::ShowWaitingUpdate
                | ResourceRouteEvent::LeaveVersionHistory
                | ResourceRouteEvent::DeletionsEnded
                | ResourceRouteEvent::ManageHarnesses
                | ResourceRouteEvent::ShowProject(_)
                | ResourceRouteEvent::OpenEvalSheet(_)
                | ResourceRouteEvent::SeeEvalCases(_)
                | ResourceRouteEvent::OpenResource(_)
                | ResourceRouteEvent::ShowTag(_) => {}
            },
        )];
        subscriptions.push(cx.subscribe_in(
            &instruction_history,
            window,
            |this, _, event, window, cx| match event {
                VersionHistoryEvent::UseVersion => this.use_instruction_version(window, cx),
                // An instruction has no permissions to allow.
                VersionHistoryEvent::AllowPermissions => {}
            },
        ));
        // The sheet's title and the Settings page header show Version history once earlier
        // versions load; neither observes the history, so the window redraws.
        subscriptions.push(cx.observe(&instruction_history, |_, _, cx| cx.refresh_windows()));
        Self {
            state,
            creation: ResourceCreation::default(),
            library,
            library_route,
            resource_route,
            settings_route,
            shell_state,
            discard: DiscardPhase::default(),
            instruction_history,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) const fn state(&self) -> &Entity<ResourceEditorState> {
        &self.state
    }

    pub(crate) const fn creation(&self) -> &ResourceCreation {
        &self.creation
    }

    #[cfg(test)]
    pub(crate) const fn creation_mut(&mut self) -> &mut ResourceCreation {
        &mut self.creation
    }

    /// The open editor session's intent; `None` when no editor is open.
    pub(crate) fn intent(&self, cx: &App) -> Option<ResourceAuthoringIntent> {
        self.state.read(cx).intent().cloned()
    }

    pub(crate) fn is_dirty(&self, cx: &App) -> bool {
        self.state.read(cx).is_dirty(cx)
    }

    /// Marks an editor mutation (a save, import, or draft discard) in flight on the
    /// window's mutation state, which the progress bar and Settings already observe.
    pub(super) fn begin_mutation(&self, cx: &mut Context<Self>) -> MutationTicket {
        let mutation_state = self.library.read(cx).mutation_state().clone();
        mutation_state.update(cx, MutationState::begin)
    }

    pub(super) fn finish_mutation(&self, ticket: MutationTicket, cx: &mut Context<Self>) {
        let mutation_state = self.library.read(cx).mutation_state().clone();
        mutation_state.update(cx, |state, cx| state.finish(ticket, cx));
    }

    pub(super) fn update_state(
        &self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut ResourceEditorState),
    ) {
        self.state.update(cx, |state, cx| {
            update(state);
            cx.notify();
        });
    }

    /// Drops the open editor and its create flow, and closes the create dialog or sheet that
    /// showed it; the new Library has none of them.
    pub(crate) fn reset_for_library_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sheet_open = self.intent(cx).is_some()
            && !self.creation.create_dialog_open()
            && self.settings_route.read(cx).instruction_target().is_none();
        // The session ends first, so closing the sheet asks nothing.
        self.update_state(cx, ResourceEditorState::reset_for_library_switch);
        self.creation.end_creation();
        self.discard.end();
        if !self.close_resource_create_dialog(window, cx) && sheet_open {
            window.close_sheet(cx);
        }
    }
}
