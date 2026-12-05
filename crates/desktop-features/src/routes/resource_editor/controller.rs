//! Resource editor create, import, harness instruction, and sheet lifecycle workflows.

use crate::presenters::user_operation_error;
use crate::routes::library::library_projection::KindFilter;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::drafts::clear_resource_draft;
use crate::routes::resource_editor::editor_controller::{
    ResourceEditorController, ResourceEditorEvent,
};
use crate::routes::resource_editor::state::{EditorDraft, InstructionEditorContext};
use crate::routes::resource_editor::{
    ResourceEditorBodyView, ResourceEditorHost, ResourceEditorMode, fields::editor_title,
    instruction_history_button, instruction_used_by, render_editor_sheet_footer,
    render_resource_create_dialog_footer,
};
use crate::routes::settings::settings_route::{HeldNavigation, SettingsRoute};
use crate::shell::navigation::SettingsPage;
use desktop_app::library_session::{LibraryMutationSubmissionError, LibraryOperationAdmission};
use desktop_app::navigation::Route;
use desktop_app::resource_edit_session::ResourceEditStatus;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use desktop_app::resource_edit_session::drafts::new_app_draft_id;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::workspace_selection::WorkspaceSelection;
use desktop_ui::primitives::cached_view::cached_unless_a11y;
use desktop_ui::primitives::input_state::AnyInputStateExt as _;
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use domain::{
    inputs::ImportResourceInput,
    resource::{InvocationPolicy, ResourceKind},
};
use engine::mutations::{LibraryMutation, MutationOutcome};
use gpui::{
    App, Context, Entity, FocusHandle, Focusable as _, PathPromptOptions, PromptButton,
    PromptLevel, SharedString, StyleRefinement, Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, StyledExt as _, WindowExt as _, h_flex,
    input::AnyInputState,
    notification::Notification,
    scroll::{ScrollableElement as _, Scrollbar},
    v_flex,
};
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use std::path::Path;

const RESOURCE_EDITOR_DIALOG_WIDTH: f32 = 740.;
const RESOURCE_EDITOR_DIALOG_HEIGHT: f32 = 840.;
const RESOURCE_EDITOR_SCROLLBAR_FOCUS_CLEARANCE: f32 = 4.;

fn resource_editor_scrollbar_gutter() -> gpui::Pixels {
    Scrollbar::width() + px(RESOURCE_EDITOR_SCROLLBAR_FOCUS_CLEARANCE)
}

/// Scrolls the editor body inside its dialog or sheet. The body view is cached, so it is laid
/// out at its host's content size rather than measured; the body therefore scrolls within the
/// view instead of growing the host's own scroll area.
pub(super) fn resource_editor_scroll_host(child: impl IntoElement) -> impl IntoElement {
    use gpui_base::TestSupportExt as _;
    gpui::div()
        .id("resource-create-scroll")
        .test_support()
        // A scroll area, so verification knows a field below the fold is scrolled to, not lost.
        .role(gpui::Role::ScrollView)
        .size_full()
        .flex()
        .flex_col()
        .overflow_y_scrollbar()
        .pr(resource_editor_scrollbar_gutter())
        .child(child)
}

/// What the discard confirmation says about a Resource's unsaved edits.
pub(crate) const RESOURCE_DISCARD_DETAIL: &str = "Your edits have not been saved.";

/// Asks before unsaved edits are thrown away; `detail` says whose edits. Resolves to whether the
/// person chose to discard them.
pub(crate) fn confirm_discard_changes(
    detail: &str,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = bool> + use<> {
    let prompt = window.prompt(
        PromptLevel::Critical,
        "Discard unsaved changes?",
        Some(detail),
        &[
            PromptButton::cancel("Keep editing"),
            PromptButton::ok("Discard changes"),
        ],
        cx,
    );
    async move { matches!(prompt.await, Ok(1)) }
}

/// The create dialog is on top exactly when focus is inside it: opening a dialog focuses it and
/// closing one restores focus to the dialog beneath.
fn create_dialog_is_on_top(dialog: &FocusHandle, window: &Window, cx: &App) -> bool {
    dialog.contains_focused(window, cx)
}

const fn imported_resource_notification(has_active_harnesses: bool) -> &'static str {
    if has_active_harnesses {
        "Imported"
    } else {
        "Imported to Library. Enable an AI harness to make it available there."
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CreateResourceContext {
    pub(crate) kind: ResourceKind,
    pub(crate) return_scope: KindFilter,
    pub(crate) workspace: WorkspaceSelection,
    pub(crate) model_invocation: bool,
}

impl CreateResourceContext {
    /// A new `kind`: a Skill loads on its own when a task matches, as a Skill adopted from a
    /// harness folder does; Agents and Commands wait to be asked for.
    pub(crate) const fn new(
        kind: ResourceKind,
        return_scope: KindFilter,
        workspace: WorkspaceSelection,
    ) -> Self {
        Self {
            kind,
            return_scope,
            workspace,
            model_invocation: matches!(kind, ResourceKind::Skill),
        }
    }

    pub(crate) fn invocation_policy(&self) -> InvocationPolicy {
        if matches!(self.kind, ResourceKind::Instruction) {
            return InvocationPolicy::default();
        }
        InvocationPolicy {
            allow_model_invocation: self.model_invocation,
            ..InvocationPolicy::default()
        }
    }
}

/// The editor sheet's create flow: what it creates, and the create dialog it opened.
#[derive(Default)]
pub(crate) struct ResourceCreation {
    context: Option<CreateResourceContext>,
    /// The name of Kitling's plugin in Claude Code when this creation began, for the command
    /// the dialog shows under the name. Read once, not on every render.
    plugin_name: SharedString,
    /// Root focus of the create dialog this flow opened. Dialogs form a stack, so the editor
    /// uses it to close its own dialog rather than whichever dialog happens to be on top.
    dialog_focus: Option<FocusHandle>,
    deferred_dialog_close: Option<Subscription>,
}

impl ResourceCreation {
    pub(crate) const fn creation_context(&self) -> Option<&CreateResourceContext> {
        self.context.as_ref()
    }

    /// The plugin name Claude Code shows before the new Resource's name.
    pub(crate) const fn plugin_name(&self) -> &SharedString {
        &self.plugin_name
    }

    pub(crate) fn begin_creation(&mut self, context: CreateResourceContext) {
        self.context = Some(context);
        self.plugin_name = crate::routes::settings::plugin_name_settings::current_name().into();
    }

    pub(crate) fn end_creation(&mut self) {
        self.context = None;
    }

    pub(crate) fn track_create_dialog(&mut self, focus: FocusHandle) {
        self.deferred_dialog_close = None;
        self.dialog_focus = Some(focus);
    }

    pub(crate) const fn create_dialog_open(&self) -> bool {
        self.dialog_focus.is_some()
    }

    pub(crate) fn take_create_dialog(&mut self) -> Option<FocusHandle> {
        self.deferred_dialog_close = None;
        self.dialog_focus.take()
    }

    pub(crate) fn defer_create_dialog_close(&mut self, subscription: Subscription) {
        self.deferred_dialog_close = Some(subscription);
    }

    pub(crate) fn finish_deferred_create_dialog_close(&mut self) {
        self.deferred_dialog_close = None;
    }

    pub(crate) fn set_create_model_invocation(&mut self, enabled: bool) {
        if let Some(context) = self.context.as_mut()
            && context.kind != ResourceKind::Instruction
        {
            context.model_invocation = enabled;
        }
    }

    pub(crate) const fn set_creation_kind(&mut self, kind: ResourceKind) {
        if let Some(context) = self.context.as_mut() {
            context.kind = kind;
        }
    }
}

/// Submits a change to Resources ([`LibrarySessionController::submit_resource_change`]). The
/// editor sheet, the inspector, Delete, Turn off and Usage submit here; the window shows the
/// change's expected result from the next frame, and its commit invalidates the reads it changed.
pub(crate) fn submit_resource_mutation(
    library: &Entity<LibrarySessionController>,
    mutation: LibraryMutation,
    cx: &mut App,
) -> Result<
    (
        LibraryOperationAdmission,
        async_channel::Receiver<LibraryMutationUpdate>,
    ),
    LibraryMutationSubmissionError,
> {
    Ok(library
        .update(cx, |library, cx| {
            library.submit_resource_change(mutation, cx)
        })?
        .into_parts())
}

impl ResourceEditorController {
    pub(crate) fn set_editor_kind(&mut self, kind: ResourceKind, cx: &mut Context<Self>) {
        if self.state.update(cx, |state, cx| state.set_kind(kind, cx)) {
            self.creation.set_creation_kind(kind);
        }
    }

    pub(crate) fn new_resource_of_kind(
        &mut self,
        kind: ResourceKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.intent(cx).is_some()
            || self
                .resource_route
                .read(cx)
                .edit_session()
                .is_some_and(|session| session.status() != ResourceEditStatus::Clean)
        {
            return;
        }
        let (return_scope, workspace) = {
            let model = self.library_route.read(cx).model();
            (model.kind_filter, model.workspace_selection.clone())
        };
        if !self.state.update(cx, |state, cx| {
            state.start_editor(
                ResourceAuthoringIntent::Create,
                &EditorDraft::empty(kind),
                window,
                cx,
            )
        }) {
            return;
        }
        self.creation
            .begin_creation(CreateResourceContext::new(kind, return_scope, workspace));
        self.state
            .update(cx, |state, cx| state.clear_placeholders(window, cx));
        self.open_resource_create_dialog(window, cx);
    }

    pub(crate) fn set_create_model_invocation(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.creation.set_create_model_invocation(enabled);
        // The create dialog body observes only the editor state, so signal it. A Skill invoked
        // only by hand may go without a description, so its message goes.
        self.state.update(cx, |state, cx| {
            if !enabled {
                state.clear_description_error();
            }
            cx.notify();
        });
    }

    /// Opens the creation flow using the same composable editor surface as Resource updates.
    pub(crate) fn open_resource_create_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity();
        let state = self.state.clone();
        let body = cx.new(|cx| {
            ResourceEditorBodyView::new(
                view.downgrade(),
                &state,
                ResourceEditorMode::CreateDialog,
                ResourceEditorHost::Overlay,
                cx,
            )
        });
        window.open_dialog(cx, move |dialog, window, cx| {
            let body_view = body.clone();
            let cancel_view = view.clone();
            let save_view = view.clone();
            dialog
                // The plain-text title names the dialog.
                .title("New resource")
                .w(px(RESOURCE_EDITOR_DIALOG_WIDTH))
                .max_w(window.bounds().size.width - px(32.))
                // Placed by the dialog layer's rule, as every dialog is: a tenth of the window
                // down, below the toolbar row. It fills the window below that, short of the
                // layer's margin, so its scrolling body and footer stay whole.
                .h({
                    let viewport = window.viewport_size().height;
                    (viewport - viewport / 10. - cx.theme().spacing_tokens().lg)
                        .min(px(RESOURCE_EDITOR_DIALOG_HEIGHT))
                })
                .overlay(true)
                .overlay_closable(false)
                .close_button(false)
                .on_ok(move |_, window, cx| {
                    save_view.update(cx, |this, cx| this.save_resource(window, cx));
                    false
                })
                .on_cancel(move |_, window, cx| {
                    cancel_view.update(cx, |this, cx| this.cancel_editor(window, cx));
                    false
                })
                .content(move |content, window, _| {
                    // Cached, so a dialog re-render (a keystroke, a caret blink) reuses the body
                    // unless the editor state it observes changed.
                    content.min_h_0().child(cached_unless_a11y(
                        body_view.clone(),
                        StyleRefinement::default().w_full().flex_1().min_h_0(),
                        window,
                    ))
                })
                .footer(render_resource_create_dialog_footer(&view, cx))
        });
        if let Some(dialog_focus) = window.focused(cx) {
            self.creation.track_create_dialog(dialog_focus);
        }
        self.state
            .read(cx)
            .name
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
    }

    /// Closes the create dialog this editor opened. `close_dialog` only closes the top dialog, so
    /// when another dialog (search, a confirmation) was opened over it, that dialog stays open and
    /// the create dialog closes once focus returns to it. Returns whether a create dialog was open.
    pub(crate) fn close_resource_create_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(dialog) = self.creation.take_create_dialog() else {
            return false;
        };
        if create_dialog_is_on_top(&dialog, window, cx) {
            window.close_dialog(cx);
        } else {
            let subscription = cx.on_focus_in(&dialog, window, |_, window, cx| {
                cx.defer_in(window, |this, window, cx| {
                    this.creation.finish_deferred_create_dialog_close();
                    window.close_dialog(cx);
                });
            });
            self.creation.defer_create_dialog_close(subscription);
        }
        true
    }

    /// Opens the editor for the Settings instruction page waiting on the selected detail, while
    /// the window still shows Settings.
    pub(crate) fn finish_harness_instruction_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pending = self.settings_route.read(cx).pending_instruction().cloned();
        let Some((Some(resource_id), harness)) = pending else {
            return;
        };
        let on_settings = self.shell_state.read(cx).route() == Route::Settings;
        if !on_settings || self.settings_route.read(cx).page() != SettingsPage::Harnesses {
            self.settings_route
                .update(cx, SettingsRoute::drop_pending_instruction);
            return;
        }
        if self
            .resource_route
            .read(cx)
            .selected_detail()
            .is_none_or(|detail| detail.resource.id != resource_id)
        {
            return;
        }
        let Some(context) = self.global_instruction_context(&resource_id, Some(harness), cx) else {
            return;
        };
        self.settings_route.update(cx, |route, cx| {
            route.instruction_editor_opened((Some(resource_id.clone()), harness), cx);
        });
        let sources = self
            .resource_route
            .read(cx)
            .selected_detail()
            .map_or_default(|detail| detail.resource.sources.clone());
        self.edit_resource(window, cx);
        if matches!(self.intent(cx), Some(ResourceAuthoringIntent::Update { resource_id: id, .. }) if id == resource_id)
        {
            self.update_state(cx, |state| state.instruction_context = Some(context));
            self.preload_instruction_history(resource_id, sources, cx);
        }
    }

    /// The instruction editor's context when `resource_id` is user-wide instructions: read by
    /// `harness`, or else by the first harness that reads them, and shared with the rest.
    fn global_instruction_context(
        &self,
        resource_id: &ResourceId,
        harness: Option<HarnessId>,
        cx: &App,
    ) -> Option<InstructionEditorContext> {
        let entry = crate::routes::library::library_projection::global_instruction_summaries_from_read_model(
            self.library_route
                .read(cx)
                .model()
                .library_status_read_model
                .as_deref(),
            harness,
        )
        .into_iter()
        .find(|entry| entry.id == *resource_id)?;
        let harness = harness.or_else(|| entry.harnesses.first().copied())?;
        Some(InstructionEditorContext {
            harness,
            shared_with: entry
                .harnesses
                .into_iter()
                .filter(|other| *other != harness)
                .collect(),
            file_name: Some(entry.filename),
        })
    }

    pub(crate) fn add_harness_instruction(
        &mut self,
        harness: domain::harness::HarnessId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.intent(cx).is_some() {
            return;
        }
        self.settings_route
            .update(cx, |route, cx| route.start_new_instruction(harness, cx));
        let draft = EditorDraft {
            name: format!(
                "{} instructions",
                runtime::harness_catalog::display_name(harness)
            ),
            ..EditorDraft::empty(ResourceKind::Instruction)
        };
        if !self.state.update(cx, |state, cx| {
            let started = state.start_editor(ResourceAuthoringIntent::Create, &draft, window, cx);
            if started {
                state.instruction_context = Some(InstructionEditorContext {
                    harness,
                    shared_with: Vec::new(),
                    file_name: None,
                });
            }
            started
        }) {
            return;
        }
        self.creation.end_creation();
        if self.settings_route.read(cx).instruction_target().is_none() {
            Self::defer_editor_sheet(window, cx);
        }
    }

    /// Opens the selected Resource in the editor sheet, or on its Settings instruction page.
    pub(crate) fn edit_resource(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_resource_editor(true, window, cx);
    }

    /// Opens the selected Resource in the editor; `offer_draft` offers a stored draft to restore.
    /// Returns whether the editor opened.
    pub(crate) fn open_resource_editor(
        &mut self,
        offer_draft: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.intent(cx).is_some() {
            window.push_notification(Notification::error("Close the open editor first."), cx);
            return false;
        }
        let detail = self.resource_route.read(cx).selected_detail().cloned();
        let Some(detail) = detail else {
            window.push_notification(Notification::error("Select an item to edit"), cx);
            return false;
        };
        if self
            .library_route
            .read(cx)
            .resource_mutation_pending(&detail.resource.id.clone())
        {
            window.push_notification(
                Notification::error("This one already has a change in progress."),
                cx,
            );
            return false;
        }
        self.creation.end_creation();
        self.state
            .update(cx, |state, cx| state.set_edit_placeholders(window, cx));
        let typed_resource_id = detail.resource.id.clone();
        let sources = detail.resource.sources.clone();
        let Ok(draft_id) = new_app_draft_id() else {
            window.push_notification(Notification::error("Could not start a local draft"), cx);
            return false;
        };
        let resource = detail.resource;
        let draft = EditorDraft {
            kind: resource.kind,
            name: resource.name.clone(),
            description: resource.description.clone(),
            tags: resource.tags.join(", "),
            content: domain::skill_frontmatter::editable_entrypoint(&resource),
        };
        let intent = ResourceAuthoringIntent::Update {
            resource_id: resource.id.clone(),
            expected_head_revision_id: detail.head_revision_id,
            base_bundle_digest: resource.bundle_digest.to_string(),
            invocation_policy: resource.invocation_policy,
        };
        if !self.state.update(cx, |state, cx| {
            let started = state.start_editor(intent, &draft, window, cx);
            if started {
                state.set_draft_id(draft_id);
            }
            started
        }) {
            return false;
        }
        if self.settings_route.read(cx).instruction_target().is_none() {
            // User-wide instructions open in the instruction editor wherever they are edited
            // from: the Library never lists them, so its Resource fields mean nothing for them.
            if let Some(context) = self.global_instruction_context(&typed_resource_id, None, cx) {
                self.update_state(cx, |state| state.instruction_context = Some(context));
                self.preload_instruction_history(typed_resource_id.clone(), sources, cx);
            }
            Self::defer_editor_sheet(window, cx);
        }
        if offer_draft {
            let handle = self.library.read(cx).request_handle();
            self.state.update(cx, |state, cx| {
                state.request_draft_restore(&typed_resource_id, handle, window, cx);
            });
        }
        true
    }

    pub(crate) fn clear_editor(&self, cx: &mut Context<Self>) {
        self.update_state(cx, |state| {
            state.clear();
            state.clear_error();
        });
        self.settings_route
            .update(cx, SettingsRoute::instruction_editor_closed);
    }

    pub(crate) fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_route.read(cx).instruction_target().is_some() {
            self.clear_editor(cx);
            return;
        }
        if matches!(self.intent(cx), Some(ResourceAuthoringIntent::Create))
            && self.state.read(cx).instruction_context.is_none()
        {
            self.close_resource_create_dialog(window, cx);
        } else {
            window.close_sheet(cx);
        }
        self.clear_editor(cx);
    }

    /// Closes the editor once its local draft is gone, then hands the shell the navigation the
    /// discard prompt held. A refused or failed discard drops it.
    fn discard_editor_changes(
        &mut self,
        sheet_is_closed: bool,
        held: Option<HeldNavigation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft_identity = {
            let editor = self.state.read(cx);
            match (editor.intent(), editor.draft_id().cloned()) {
                (Some(ResourceAuthoringIntent::Update { resource_id, .. }), Some(draft_id)) => {
                    Some((resource_id.clone(), draft_id))
                }
                _ => None,
            }
        };
        let Some((resource_id, draft_id)) = draft_identity else {
            self.discard.end();
            if sheet_is_closed {
                self.clear_editor(cx);
            } else {
                self.close_editor(window, cx);
            }
            cx.emit(ResourceEditorEvent::Discarded { resume: held });
            return;
        };
        let Some(cleared) = clear_resource_draft(
            self.library.read(cx).request_handle(),
            resource_id,
            draft_id,
        ) else {
            self.discard.end();
            self.update_state(cx, |state| {
                state.set_draft_error("Your Library is busy. The local draft was not discarded.");
            });
            if sheet_is_closed {
                Self::defer_editor_sheet(window, cx);
            }
            return;
        };
        self.discard.clearing();
        let ticket = self.begin_mutation(cx);
        let library = self.library.read(cx).session().begin_operation();
        cx.spawn_in(window, async move |view, cx| {
            let result = cleared.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.finish_mutation(ticket, cx);
                // A switch already dropped this editor and its discard; any editor open now is
                // the new Library's.
                if !this.library.read(cx).session().same_library(library) {
                    return;
                }
                this.discard.end();
                match result {
                    Ok(()) => {
                        if sheet_is_closed {
                            this.clear_editor(cx);
                        } else {
                            this.close_editor(window, cx);
                        }
                        cx.emit(ResourceEditorEvent::Discarded { resume: held });
                    }
                    Err(error) => {
                        this.update_state(cx, |state| {
                            state.set_draft_error(error.clone());
                        });
                        window.push_notification(Notification::error(error), cx);
                        if sheet_is_closed {
                            Self::defer_editor_sheet(window, cx);
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn defer_editor_sheet(window: &Window, cx: &mut Context<Self>) {
        let view = cx.entity();
        window.defer(cx, move |window, cx| {
            Self::open_editor_sheet(view, window, cx);
        });
    }

    pub(crate) fn open_editor_sheet(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let state = view.read(cx).state.clone();
        let (editor_name, instruction): (AnyInputState, bool) = {
            let state = state.read(cx);
            if state.instruction_context.is_some() {
                (state.content.clone().into(), true)
            } else {
                (state.name.clone().into(), false)
            }
        };
        if instruction {
            editor_name.set_placeholder(
                "For example: Explain your changes and use plain language.",
                window,
                cx,
            );
        }
        let body = cx.new(|cx| {
            ResourceEditorBodyView::new(
                view.downgrade(),
                &state,
                ResourceEditorMode::EditSheet,
                ResourceEditorHost::Overlay,
                cx,
            )
        });
        window.open_sheet(cx, move |sheet, window, cx| {
            let title = {
                let editor = state.read(cx);
                match &editor.instruction_context {
                    // Saved instructions are named by their file and the harnesses that read it.
                    Some(context) if let Some(file_name) = &context.file_name => h_flex()
                        .w_full()
                        .items_start()
                        .gap_3()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(file_name.clone())
                                .child(
                                    div()
                                        .text_sm()
                                        .font_normal()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(instruction_used_by(context)),
                                ),
                        )
                        .children(instruction_history_button(&view, cx))
                        .into_any_element(),
                    Some(context) => format!(
                        "Instructions for {}",
                        runtime::harness_catalog::display_name(context.harness)
                    )
                    .into_any_element(),
                    None => editor_title(editor.intent(), editor.kind()).into_any_element(),
                }
            };
            let close_view = view.clone();
            sheet
                .title(title)
                .size(px(760.))
                .resizable(true)
                .overlay(true)
                .overlay_closable(false)
                .p_6()
                // Cached, so a sheet re-render (a keystroke, a caret blink) reuses the body
                // unless the editor state it observes changed.
                .child(cached_unless_a11y(
                    body.clone(),
                    StyleRefinement::default().w_full().flex_1().min_h_0(),
                    window,
                ))
                .footer(render_editor_sheet_footer(&view, cx))
                .on_close(move |_, window, cx| {
                    close_view.update(cx, |this, cx| {
                        this.editor_sheet_dismissed(window, cx);
                    });
                })
        });
        editor_name.focus_handle(cx).focus(window, cx);
    }

    pub(crate) fn editor_sheet_dismissed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.intent(cx).is_none() {
            return;
        }
        if self.state.read(cx).is_saving() {
            Self::defer_editor_sheet(window, cx);
            return;
        }
        if !self.is_dirty(cx) {
            self.clear_editor(cx);
            return;
        }
        if !self.discard.begin() {
            Self::defer_editor_sheet(window, cx);
            return;
        }
        let discard = confirm_discard_changes(RESOURCE_DISCARD_DETAIL, window, cx);
        cx.spawn_in(window, async move |view, cx| {
            let discarded = discard.await;
            let _ = view.update_in(cx, |this, window, cx| {
                if discarded {
                    this.discard_editor_changes(true, None, window, cx);
                } else {
                    this.discard.end();
                    if this.intent(cx).is_some() {
                        Self::defer_editor_sheet(window, cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn cancel_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.read(cx).is_saving() || self.intent(cx).is_none() {
            return;
        }
        if !self.is_dirty(cx) {
            self.close_editor(window, cx);
            return;
        }
        self.confirm_discard(None, window, cx);
    }

    /// Asks to discard the unsaved changes, holding `held` until the answer: Discard resumes it,
    /// Keep editing drops it. Nothing is asked, and nothing held, while a save is in flight.
    fn confirm_discard(
        &mut self,
        held: Option<HeldNavigation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.read(cx).is_saving() {
            window.push_notification(Notification::error("Wait for the save to finish."), cx);
            return;
        }
        if !self.discard.begin() {
            window.push_notification(Notification::error("Wait for the discard to finish."), cx);
            return;
        }
        let discard = confirm_discard_changes(RESOURCE_DISCARD_DETAIL, window, cx);
        cx.spawn_in(window, async move |view, cx| {
            let discarded = discard.await;
            let _ = view.update_in(cx, |this, window, cx| {
                if discarded {
                    this.discard_editor_changes(false, held, window, cx);
                } else {
                    this.discard.end();
                }
            });
        })
        .detach();
    }
}

/// The Settings harness instruction page's editor: opening, retrying, and leaving an instruction,
/// each settling an open editor first.
impl ResourceEditorController {
    /// Opens `harness`'s instruction page on its first instruction, or a new one when it has none.
    pub(crate) fn open_harness_instruction_page(
        &mut self,
        harness: HarnessId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let resource_id = crate::routes::library::library_projection::global_instruction_summaries_from_read_model(
            self.library_route
                .read(cx)
                .model()
                .library_status_read_model
                .as_deref(),
            Some(harness),
        )
        .into_iter()
        .next()
        .map(|entry| entry.id);
        if let Some(resource_id) = resource_id {
            self.open_harness_instruction(harness, resource_id, window, cx);
        } else {
            self.add_harness_instruction(harness, window, cx);
        }
    }

    pub(crate) fn retry_harness_instruction(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((resource_id, harness)) =
            self.settings_route.read(cx).instruction_target().cloned()
        else {
            return;
        };
        let Some(resource_id) = resource_id else {
            return;
        };
        self.settings_route.update(cx, |route, cx| {
            route.await_instruction_detail((Some(resource_id.clone()), harness), cx);
        });
        self.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id), cx);
            route.request_detail(window, cx);
        });
    }

    /// Back to the Harnesses list, settling an open instruction editor first.
    pub(crate) fn leave_harness_instruction(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.intent(cx).is_some() {
            self.cancel_editor(window, cx);
        } else {
            self.settings_route
                .update(cx, SettingsRoute::close_instruction);
        }
    }

    pub(crate) fn open_harness_instruction(
        &mut self,
        harness: HarnessId,
        resource_id: ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.intent(cx).is_some() {
            if self.is_dirty(cx) {
                let held = HeldNavigation::Instruction((Some(resource_id), harness));
                self.confirm_discard(Some(held), window, cx);
                return;
            }
            self.clear_editor(cx);
        }
        self.settings_route.update(cx, |route, cx| {
            route.open_instruction((Some(resource_id.clone()), harness), cx);
        });
        self.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id), cx);
            route.request_detail(window, cx);
        });
        self.finish_harness_instruction_open(window, cx);
    }

    /// Settles an open instruction editor before navigation leaves its Settings page. Returns
    /// whether unsaved changes stop the navigation: it waits behind the discard prompt as
    /// `held`, or, while a save is in flight, is refused.
    pub(crate) fn settle_instruction_editor(
        &mut self,
        held: HeldNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.settings_route.read(cx).instruction_target().is_none() || self.intent(cx).is_none()
        {
            return false;
        }
        if self.is_dirty(cx) {
            self.confirm_discard(Some(held), window, cx);
            return true;
        }
        self.clear_editor(cx);
        false
    }
}

/// Importing a file as a Resource.
impl ResourceEditorController {
    pub(crate) fn import_resource(window: &Window, cx: &Context<Self>) {
        let selection = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Import".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let selected = selection
                .await
                .map_err(|error| error.to_string())
                .and_then(|paths| paths.map_err(|error| error.to_string()));
            let path = match selected {
                Ok(paths) => paths.and_then(|paths| paths.into_iter().next()),
                Err(error) => {
                    let _ = view.update_in(cx, |_, window, cx| {
                        let message = user_operation_error("choose a file", &error);
                        window.push_notification(Notification::error(message), cx);
                    });
                    return;
                }
            };
            let Some(path) = path else {
                return;
            };
            let _ = view.update_in(cx, |this, window, cx| {
                this.open_import_path(&path, window, cx);
            });
        })
        .detach();
    }

    /// Imports what the person chose or dropped at `path`: a skill folder or a shared skill
    /// (`.zip`) opens the Install sheet, which shows what it holds and asks about each
    /// permission; any other file is imported as it is.
    pub(crate) fn open_import_path(
        &self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if path.is_dir() {
            self.library.update(cx, |library, cx| {
                library.open_install_sheet(path, window, cx);
            });
        } else if crate::routes::library::install_sheet::is_zip(path) {
            self.library.update(cx, |library, cx| {
                library.open_archive_sheet(path, window, cx);
            });
        } else {
            self.import_resource_from_path(path, window, cx);
        }
    }

    /// Imports the file at `path`; the shell shows the imported Resource once it commits.
    pub(crate) fn import_resource_from_path(
        &self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let operation =
            self.library
                .read(cx)
                .session()
                .submit_mutation(LibraryMutation::ImportResource {
                    input: ImportResourceInput {
                        path: path.to_string_lossy().into_owned(),
                    },
                });
        let operation = match operation {
            Ok(operation) => operation,
            Err(error) => {
                window.push_notification(
                    Notification::error(crate::presenters::submission_error_message(error)),
                    cx,
                );
                return;
            }
        };
        let (admission, receiver) = operation.into_parts();
        let ticket = self.begin_mutation(cx);
        cx.spawn_in(window, async move |view, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| LibraryMutationError::rejected("This action was cancelled"));
            let _ = view.update_in(cx, |this, window, cx| {
                this.finish_mutation(ticket, cx);
                if !this.library.read(cx).session().same_library(admission) {
                    return;
                }
                match result {
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome: MutationOutcome::Resource { resource_id },
                        ..
                    }) => {
                        cx.emit(ResourceEditorEvent::Imported {
                            resource_id,
                            read_model,
                        });
                        let has_active_harnesses = !cx
                            .global::<ApplicationSupervisor>()
                            .active_harnesses(cx)
                            .is_empty();
                        window.push_notification(
                            Notification::success(imported_resource_notification(
                                has_active_harnesses,
                            )),
                            cx,
                        );
                    }
                    Ok(LibraryMutationUpdate::Completed { .. }) => {
                        window.push_notification(
                            Notification::error("Import did not finish. Try again."),
                            cx,
                        );
                    }
                    Ok(LibraryMutationUpdate::Error(error)) | Err(error) => {
                        let message = user_operation_error("import that file", &error);
                        window.push_notification(Notification::error(message), cx);
                    }
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests;
