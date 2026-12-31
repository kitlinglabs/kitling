//! The Resource editor controller: owns the editor state and runs its workflows.
//!
//! Routing and navigation history stay with the shell, which subscribes to
//! [`ResourceEditorEvent`] for what a save, an import, or a discard leads to.

use crate::routes::instructions::instructions_route::InstructionsRoute;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::controller::ResourceCreation;
use crate::routes::resource_editor::state::ResourceEditorState;
use crate::routes::resources::resource_route::{ResourceRoute, ResourceRouteEvent};
use crate::routes::resources::version_history::{VersionHistory, VersionHistoryEvent};
use crate::routes::settings::settings_route::HeldNavigation;
use crate::shell::desktop_shell::{MutationState, MutationTicket};
use crate::shell::native_sheet::NativeSheetHandle;
use crate::shell::shell_state::ShellState;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use domain::identifiers::ResourceId;
use engine::read_models::LibraryStatusReadModel;
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Subscription, Window};

pub(crate) enum ResourceEditorEvent {
    Saved {
        resource_id: ResourceId,
        /// The kind of a Resource just created; `None` after an edit, which stays where it is.
        created: Option<domain::resource::ResourceKind>,
        read_model: std::sync::Arc<LibraryStatusReadModel>,
    },
    Imported {
        resource_id: ResourceId,
        read_model: std::sync::Arc<LibraryStatusReadModel>,
    },
    Discarded {
        resume: Option<HeldNavigation>,
    },
}

pub(crate) struct ResourceEditorController {
    pub(super) state: Entity<ResourceEditorState>,
    pub(super) creation: ResourceCreation,
    pub(super) active_sheet: Option<NativeSheetHandle>,
    pub(super) library: Entity<LibrarySessionController>,
    pub(super) library_route: Entity<LibraryRoute>,
    pub(super) resource_route: Entity<ResourceRoute>,
    pub(super) instructions_route: Entity<InstructionsRoute>,
    pub(super) shell_state: Entity<ShellState>,
    pub(super) discard: DiscardPhase,
    pub(crate) instruction_history: Entity<VersionHistory>,
    /// The version saved elsewhere that is being read, or was, for the editor session it is for.
    pub(super) followed_version: Option<(u64, String)>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ResourceEditorEvent> for ResourceEditorController {}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DiscardPhase {
    #[default]
    Idle,
    Asking,
    Clearing,
}

impl DiscardPhase {
    pub(crate) fn begin(&mut self) -> bool {
        if *self != Self::Idle {
            return false;
        }
        *self = Self::Asking;
        true
    }

    pub(crate) const fn clearing(&mut self) {
        *self = Self::Clearing;
    }

    pub(crate) const fn end(&mut self) {
        *self = Self::Idle;
    }
}

impl ResourceEditorController {
    pub(crate) fn new(
        state: Entity<ResourceEditorState>,
        library: Entity<LibrarySessionController>,
        resource_route: Entity<ResourceRoute>,
        instructions_route: Entity<InstructionsRoute>,
        shell_state: Entity<ShellState>,
        window: &mut Window,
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
                    this.instructions_route.update(cx, |route, cx| {
                        route.detail_failed(resource_id, cx);
                    });
                }
                ResourceRouteEvent::CloseDetails
                | ResourceRouteEvent::ShowVersionHistory { .. }
                | ResourceRouteEvent::ShowWaitingUpdate
                | ResourceRouteEvent::LeaveVersionHistory
                | ResourceRouteEvent::DeletionsEnded
                | ResourceRouteEvent::ManageHarnesses
                | ResourceRouteEvent::ShowSources
                | ResourceRouteEvent::ShowProject(_)
                | ResourceRouteEvent::OpenEvalSheet(_)
                | ResourceRouteEvent::SeeEvalCases(_)
                | ResourceRouteEvent::OpenInEvals(_)
                | ResourceRouteEvent::OpenResource(_) => {}
            },
        )];
        subscriptions.push(cx.subscribe_in(
            &instruction_history,
            window,
            |this, _, event, window, cx| match event {
                VersionHistoryEvent::UseVersion => this.use_instruction_version(window, cx),
                // An instruction has no permissions to allow, and no evals.
                VersionHistoryEvent::AllowPermissions | VersionHistoryEvent::OpenInEvals => {}
            },
        ));
        // Neither the sheet's title nor the Instructions page header observes the history. The
        // page observes the editor's state.
        subscriptions.push(cx.observe(&instruction_history, |this, _, cx| {
            this.state.update(cx, |_, cx| cx.notify());
            if let Some(sheet) = &this.active_sheet {
                let _ = sheet
                    .window_handle()
                    .update(cx, |_, window, _| window.refresh());
            }
        }));
        subscriptions.push(
            cx.observe_in(&library_route, window, |this, _, window, cx| {
                this.finish_harness_instruction_open(window, cx);
                this.follow_outside_change(window, cx);
            }),
        );
        Self {
            state,
            creation: ResourceCreation::default(),
            active_sheet: None,
            library,
            library_route,
            resource_route,
            instructions_route,
            shell_state,
            discard: DiscardPhase::default(),
            instruction_history,
            followed_version: None,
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

    pub(crate) fn intent(&self, cx: &App) -> Option<ResourceAuthoringIntent> {
        self.state.read(cx).intent().cloned()
    }

    pub(crate) fn is_dirty(&self, cx: &App) -> bool {
        self.state.read(cx).is_dirty(cx)
    }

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

    pub(crate) fn reset_for_library_switch(&mut self, cx: &mut Context<Self>) {
        // The session ends first, so closing the sheet asks nothing.
        self.update_state(cx, ResourceEditorState::reset_for_library_switch);
        self.creation.end_creation();
        self.discard.end();
        self.close_active_sheet(cx);
    }
}
