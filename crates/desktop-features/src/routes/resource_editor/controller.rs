//! Resource editor create, import, harness instruction, and sheet lifecycle workflows.

use crate::presenters::user_operation_error;
use crate::routes::instructions::instructions_route::{
    InstructionFile, InstructionState, InstructionsRoute,
};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::drafts::clear_resource_draft;
use crate::routes::resource_editor::editor_controller::{
    ResourceEditorController, ResourceEditorEvent,
};
use crate::routes::resource_editor::state::{EditorDraft, EditorSurface, InstructionEditorContext};
use crate::routes::resource_editor::{
    ResourceEditorBodyView, ResourceEditorHost, ResourceEditorMode, fields::editor_title,
    instruction_history_button, instruction_open_in_editor_button, instruction_used_by,
    render_editor_sheet_footer, render_resource_create_dialog_footer,
};
use crate::routes::settings::settings_route::HeldNavigation;
use crate::shell::native_sheet::{NativeSheetSpec, open_native_sheet, push_host_notification};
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
    App, Context, Entity, Focusable as _, PathPromptOptions, PromptButton, PromptLevel,
    SharedString, StyleRefinement, Window, div, prelude::*, px, size,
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

const RESOURCE_EDITOR_SHEET_WIDTH: f32 = 660.;
const RESOURCE_EDITOR_SHEET_HEIGHT: f32 = 720.;
const RESOURCE_EDITOR_SHEET_MIN_WIDTH: f32 = 520.;
const RESOURCE_EDITOR_SHEET_MIN_HEIGHT: f32 = 460.;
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

pub(crate) const RESOURCE_DISCARD_DETAIL: &str = "Your edits have not been saved.";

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
    pub(crate) workspace: WorkspaceSelection,
    pub(crate) model_invocation: bool,
    /// Whether the sheet shows its tags and automatic loading.
    pub(crate) options_open: bool,
}

impl CreateResourceContext {
    pub(crate) const fn new(kind: ResourceKind, workspace: WorkspaceSelection) -> Self {
        Self {
            kind,
            workspace,
            model_invocation: matches!(kind, ResourceKind::Skill),
            options_open: false,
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

#[derive(Default)]
pub(crate) struct ResourceCreation {
    context: Option<CreateResourceContext>,
    plugin_name: SharedString,
}

impl ResourceCreation {
    pub(crate) const fn creation_context(&self) -> Option<&CreateResourceContext> {
        self.context.as_ref()
    }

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
    const fn toggle_options(&mut self) {
        if let Some(context) = self.context.as_mut() {
            context.options_open = !context.options_open;
        }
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

    /// The create sheet's kind switcher: the name's example follows the kind.
    pub(crate) fn choose_create_kind(
        &mut self,
        kind: ResourceKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_editor_kind(kind, cx);
        self.state
            .update(cx, |state, cx| state.set_create_placeholders(window, cx));
    }

    /// The create sheet's Prompt or Context: this sheet gives way to that page's own new
    /// draft, asking first if anything was typed here.
    pub(crate) fn create_elsewhere(
        &mut self,
        held: HeldNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_dirty(cx) {
            self.confirm_discard(Some(held), window, cx);
            return;
        }
        self.close_editor(cx);
        cx.emit(ResourceEditorEvent::Discarded { resume: Some(held) });
    }

    /// The Project a create sheet adds to, by name, when it was opened from one.
    pub(super) fn create_project_name(&self, cx: &App) -> Option<String> {
        let context = self.creation.creation_context()?;
        let WorkspaceSelection::Project(id) = &context.workspace else {
            return None;
        };
        self.library_route
            .read(cx)
            .model()
            .library_status_read_model
            .as_deref()?
            .projects
            .iter()
            .find(|project| project.id == *id)
            .map(|project| project.name.clone())
    }

    pub(crate) fn toggle_create_options(&mut self, cx: &mut Context<Self>) {
        self.creation.toggle_options();
        // The create sheet's body observes only the editor state.
        self.state.update(cx, |_, cx| cx.notify());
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
        let workspace = self
            .library_route
            .read(cx)
            .model()
            .workspace_selection
            .clone();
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
            .begin_creation(CreateResourceContext::new(kind, workspace));
        self.state
            .update(cx, |state, cx| state.set_create_placeholders(window, cx));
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

    pub(crate) fn has_open_sheet(&self, cx: &App) -> bool {
        self.active_sheet
            .as_ref()
            .is_some_and(|sheet| sheet.is_open(cx))
    }

    pub(crate) fn close_active_sheet(&mut self, cx: &mut Context<Self>) -> bool {
        self.active_sheet
            .take()
            .is_some_and(|sheet| sheet.close(cx))
    }

    pub(crate) fn open_resource_create_dialog(&mut self, window: &Window, cx: &mut Context<Self>) {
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
        let footer_view = view.clone();
        let save_view = view.clone();
        let cancel_view = view.clone();
        let focus_state = state.clone();
        let spec = NativeSheetSpec::new(
            "New resource",
            size(
                px(RESOURCE_EDITOR_SHEET_WIDTH),
                px(RESOURCE_EDITOR_SHEET_HEIGHT),
            ),
            move |window, _| {
                cached_unless_a11y(
                    body.clone(),
                    StyleRefinement::default().w_full().flex_1().min_h_0(),
                    window,
                )
                .into_any_element()
            },
        )
        .id("create-resource-sheet")
        .min_size(size(
            px(RESOURCE_EDITOR_SHEET_MIN_WIDTH),
            px(RESOURCE_EDITOR_SHEET_MIN_HEIGHT),
        ))
        .resizable(true)
        .footer(move |_, cx| render_resource_create_dialog_footer(&footer_view, cx))
        .on_ok(move |window, cx| {
            save_view.update(cx, |this, cx| this.save_resource(window, cx));
            false
        })
        .on_cancel(move |window, cx| {
            cancel_view.update(cx, |this, cx| this.cancel_editor(window, cx));
            false
        })
        .initial_focus(move |_, cx| Some(focus_state.read(cx).name.read(cx).focus_handle(cx)));

        match open_native_sheet(window, cx, spec) {
            Ok(handle) => {
                self.active_sheet = Some(handle);
            }
            Err(error) => {
                tracing::warn!(error = %error, "failed to open New resource sheet");
            }
        }
    }

    pub(crate) fn finish_harness_instruction_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let InstructionState::Opening(file) = self.instructions_route.read(cx).state().clone()
        else {
            return;
        };
        let InstructionFile {
            resource_id,
            harness,
        } = file.clone();
        if self.shell_state.read(cx).route() != Route::Instructions {
            self.instructions_route.update(cx, InstructionsRoute::close);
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
        // The file cannot open for editing while a change to it is still writing: it stays
        // pending, and the Library settling that change opens it.
        if self
            .library_route
            .read(cx)
            .resource_mutation_pending(&resource_id)
        {
            return;
        }
        let Some(context) = self.global_instruction_context(&resource_id, Some(harness), cx) else {
            return;
        };
        self.instructions_route
            .update(cx, |route, cx| route.opened(&file, cx));
        let (name, sources) = self
            .resource_route
            .read(cx)
            .selected_detail()
            .map_or_default(|detail| {
                (
                    detail.resource.name.clone().into(),
                    detail.resource.sources.clone(),
                )
            });
        self.edit_resource(window, cx);
        if matches!(self.intent(cx), Some(ResourceAuthoringIntent::Update { resource_id: id, .. }) if id == resource_id)
        {
            self.update_state(cx, |state| state.instruction_context = Some(context));
            // An instruction file opens to read, as a Resource's details do; Edit changes it.
            self.state.update(cx, |state, cx| {
                state.set_surface(EditorSurface::Preview, window, cx);
            });
            self.preload_instruction_history(resource_id, name, sources, cx);
        }
    }

    /// Edit on an instruction file: its Markdown, focused.
    pub(crate) fn edit_instruction(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            state.set_surface(EditorSurface::Markdown, window, cx);
        });
    }

    /// Cancel on an instruction file: back to reading it when nothing changed; otherwise asks
    /// first, as Cancel in the Library does, and reopens it to read once discarded.
    pub(crate) fn read_instruction(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let reading_back = !self.is_dirty(cx)
            && !state.is_saving()
            && matches!(state.intent(), Some(ResourceAuthoringIntent::Update { .. }));
        if reading_back {
            self.state.update(cx, |state, cx| {
                state.set_surface(EditorSurface::Preview, window, cx);
            });
        } else {
            self.cancel_editor(window, cx);
        }
    }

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
        // The file this harness reads, else any copy of it.
        let path = self
            .resource_route
            .read(cx)
            .selected_detail()
            .filter(|detail| detail.resource.id == *resource_id)
            .and_then(|detail| {
                let sources = &detail.resource.sources;
                sources
                    .iter()
                    .find(|source| source.harness == harness)
                    .or_else(|| sources.first())
                    .map(|source| source.logical_path.clone())
            });
        Some(InstructionEditorContext {
            path,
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
        self.instructions_route
            .update(cx, |route, cx| route.start_new(harness, cx));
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
                    path: None,
                });
            }
            started
        }) {
            return;
        }
        self.creation.end_creation();
        if !self.instructions_route.read(cx).is_active() {
            Self::defer_editor_sheet(window, cx);
        }
    }

    pub(crate) fn edit_resource(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_resource_editor(true, window, cx);
    }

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
        // The editor opens on the version in use, so a version preview in the details ends.
        self.resource_route
            .update(cx, |route, cx| route.leave_version_preview(cx));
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
        if !self.instructions_route.read(cx).is_active() {
            // User-wide instructions open in the instruction editor wherever they are edited
            // from: the Library never lists them, so its Resource fields mean nothing for them.
            if let Some(context) = self.global_instruction_context(&typed_resource_id, None, cx) {
                self.update_state(cx, |state| state.instruction_context = Some(context));
                self.preload_instruction_history(
                    typed_resource_id.clone(),
                    draft.name.clone().into(),
                    sources,
                    cx,
                );
            }
            Self::defer_editor_sheet(window, cx);
        }
        if offer_draft {
            let handle = self.library.read(cx).request_handle(cx);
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
        self.instructions_route.update(cx, InstructionsRoute::close);
    }

    pub(crate) fn close_editor(&mut self, cx: &mut Context<Self>) {
        if self.instructions_route.read(cx).is_active() {
            self.clear_editor(cx);
            return;
        }
        self.close_active_sheet(cx);
        self.clear_editor(cx);
    }

    fn discard_editor_changes(
        &mut self,
        held: Option<HeldNavigation>,
        window: &Window,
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
            self.close_editor(cx);
            cx.emit(ResourceEditorEvent::Discarded { resume: held });
            return;
        };
        let Some(cleared) = clear_resource_draft(
            self.library.read(cx).request_handle(cx),
            resource_id,
            draft_id,
        ) else {
            self.discard.end();
            self.update_state(cx, |state| {
                state.set_draft_error("Your Library is busy. The local draft was not discarded.");
            });
            return;
        };
        self.discard.clearing();
        let ticket = self.begin_mutation(cx);
        let library = self.library.read(cx).session().read(cx).begin_operation();
        crate::shell::native_sheet::detach_in_host(window, cx, async move |view, cx| {
            let result = cleared.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.finish_mutation(ticket, cx);
                // A switch already dropped this editor and its discard; any editor open now is
                // the new Library's.
                if !this
                    .library
                    .read(cx)
                    .session()
                    .read(cx)
                    .same_library(library)
                {
                    return;
                }
                this.discard.end();
                match result {
                    Ok(()) => {
                        this.close_editor(cx);
                        cx.emit(ResourceEditorEvent::Discarded { resume: held });
                    }
                    Err(error) => {
                        this.update_state(cx, |state| {
                            state.set_draft_error(error.clone());
                        });
                        push_host_notification(window, Notification::error(error), cx);
                    }
                }
            });
        });
    }

    pub(crate) fn defer_editor_sheet(window: &Window, cx: &mut Context<Self>) {
        let view = cx.entity();
        window.defer(cx, move |window, cx| {
            Self::open_editor_sheet(&view, window, cx);
        });
    }

    #[allow(clippy::too_many_lines)] // Sheet header, body, footer, and lifecycle wiring.
    pub(crate) fn open_editor_sheet(view: &Entity<Self>, window: &mut Window, cx: &mut App) {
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
        let title_state = state.clone();
        let header_state = state.clone();
        let header_view = view.clone();
        let footer_view = view.clone();
        let cancel_view = view.clone();
        let focus_input = editor_name.clone();
        let spec = NativeSheetSpec::with_dynamic_title(
            move |cx| {
                let editor = title_state.read(cx);
                match &editor.instruction_context {
                    Some(context) if let Some(file_name) = &context.file_name => {
                        file_name.clone().into()
                    }
                    Some(context) => format!(
                        "Instructions for {}",
                        runtime::harness_catalog::display_name(context.harness)
                    )
                    .into(),
                    None => editor_title(editor.intent(), editor.kind()).into(),
                }
            },
            size(
                px(RESOURCE_EDITOR_SHEET_WIDTH),
                px(RESOURCE_EDITOR_SHEET_HEIGHT),
            ),
            move |window, _| {
                cached_unless_a11y(
                    body.clone(),
                    StyleRefinement::default().w_full().flex_1().min_h_0(),
                    window,
                )
                .into_any_element()
            },
        )
        .id("edit-resource-sheet")
        .min_size(size(
            px(RESOURCE_EDITOR_SHEET_MIN_WIDTH),
            px(RESOURCE_EDITOR_SHEET_MIN_HEIGHT),
        ))
        .resizable(true)
        .header(move |_, cx| {
            let editor = header_state.read(cx);
            match &editor.instruction_context {
                // Saved instructions are named by their file and the harnesses that read it,
                // beside Open in the person's editor and Version history.
                Some(context) if let Some(file_name) = &context.file_name => h_flex()
                    .w_full()
                    .items_start()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_base()
                                    .font_semibold()
                                    .line_height(gpui::relative(1.25))
                                    .child(file_name.clone()),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_normal()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(instruction_used_by(context)),
                            ),
                    )
                    .children(instruction_open_in_editor_button(context, cx))
                    .children(instruction_history_button(&header_view, cx))
                    .into_any_element(),
                Some(context) => div()
                    .text_base()
                    .font_semibold()
                    .line_height(gpui::relative(1.25))
                    .child(format!(
                        "Instructions for {}",
                        runtime::harness_catalog::display_name(context.harness)
                    ))
                    .into_any_element(),
                None => div()
                    .text_base()
                    .font_semibold()
                    .line_height(gpui::relative(1.25))
                    .child(editor_title(editor.intent(), editor.kind()))
                    .into_any_element(),
            }
        })
        .footer(move |_, cx| render_editor_sheet_footer(&footer_view, cx))
        .on_cancel(move |window, cx| {
            cancel_view.update(cx, |this, cx| this.cancel_editor(window, cx));
            false
        })
        .initial_focus(move |_, cx| Some(focus_input.focus_handle(cx)));

        match open_native_sheet(window, cx, spec) {
            Ok(handle) => {
                view.update(cx, |this, _| {
                    this.active_sheet = Some(handle);
                });
            }
            Err(error) => {
                tracing::warn!(error = %error, "failed to open Edit sheet");
            }
        }
    }
    pub(crate) fn cancel_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.read(cx).is_saving() || self.intent(cx).is_none() {
            return;
        }
        if !self.is_dirty(cx) {
            self.close_editor(cx);
            return;
        }
        self.confirm_discard(None, window, cx);
    }

    fn confirm_discard(
        &mut self,
        held: Option<HeldNavigation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.read(cx).is_saving() {
            push_host_notification(
                window,
                Notification::error("Wait for the save to finish."),
                cx,
            );
            return;
        }
        if !self.discard.begin() {
            push_host_notification(
                window,
                Notification::error("Wait for the discard to finish."),
                cx,
            );
            return;
        }
        let discard = confirm_discard_changes(RESOURCE_DISCARD_DETAIL, window, cx);
        crate::shell::native_sheet::detach_in_host(window, cx, async move |view, cx| {
            let discarded = discard.await;
            let _ = view.update_in(cx, |this, window, cx| {
                if discarded {
                    this.discard_editor_changes(held, window, cx);
                } else {
                    this.discard.end();
                }
            });
        });
    }
}

impl ResourceEditorController {
    pub(crate) fn open_harness_instruction_page(
        &mut self,
        harness: HarnessId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let resource_id = crate::routes::instructions::instructions_route::first_instruction_files(
            self.library_route
                .read(cx)
                .model()
                .library_status_read_model
                .as_deref(),
        )
        .into_iter()
        .find_map(|(reader, entry)| (reader == harness).then_some(entry.id));
        if let Some(resource_id) = resource_id {
            self.open_harness_instruction(harness, resource_id, window, cx);
        } else {
            self.add_harness_instruction(harness, window, cx);
        }
    }

    pub(crate) fn retry_harness_instruction(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(InstructionFile { resource_id, .. }) =
            self.instructions_route.update(cx, InstructionsRoute::retry)
        else {
            return;
        };
        self.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id), cx);
            route.request_detail(window, cx);
        });
    }

    /// New instructions for `harness`, in place of the file open: unsaved changes there are
    /// settled first.
    pub(crate) fn new_harness_instruction(
        &mut self,
        harness: HarnessId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.intent(cx).is_some() {
            if self.is_dirty(cx) {
                let held = HeldNavigation::NewInstruction(harness);
                self.confirm_discard(Some(held), window, cx);
                return;
            }
            self.clear_editor(cx);
        }
        self.add_harness_instruction(harness, window, cx);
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
                let held = HeldNavigation::OpenInstruction(InstructionFile {
                    resource_id,
                    harness,
                });
                self.confirm_discard(Some(held), window, cx);
                return;
            }
            self.clear_editor(cx);
        }
        self.instructions_route.update(cx, |route, cx| {
            route.open(
                InstructionFile {
                    resource_id: resource_id.clone(),
                    harness,
                },
                cx,
            );
        });
        self.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id), cx);
            route.request_detail(window, cx);
        });
        self.finish_harness_instruction_open(window, cx);
    }

    pub(crate) fn settle_instruction_editor(
        &mut self,
        held: HeldNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.instructions_route.read(cx).is_active() || self.intent(cx).is_none() {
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

    pub(crate) fn open_import_path(
        &self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if path.is_dir() {
            let install = self.library.read(cx).services().install;
            install.update(cx, |flow, cx| flow.open_install_sheet(path, window, cx));
        } else if crate::routes::discover::install::install_sheet::is_zip(path) {
            let install = self.library.read(cx).services().install;
            install.update(cx, |flow, cx| flow.open_archive_sheet(path, window, cx));
        } else {
            self.import_resource_from_path(path, window, cx);
        }
    }

    pub(crate) fn import_resource_from_path(
        &self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let operation = self.library.read(cx).session().read(cx).submit_mutation(
            LibraryMutation::ImportResource {
                input: ImportResourceInput {
                    path: path.to_string_lossy().into_owned(),
                },
            },
        );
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
                if !this
                    .library
                    .read(cx)
                    .session()
                    .read(cx)
                    .same_library(admission)
                {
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
