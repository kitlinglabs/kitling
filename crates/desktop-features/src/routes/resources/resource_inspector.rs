use crate::debounce::Debounced;
use desktop_ui::primitives::input_state::AnyInputStateExt as _;
use domain::{
    prompt_context::ContentFormat,
    resource::{RepresentationFormat, Resource},
};
use engine::read_models::ResourceDetail;
use gpui::{
    AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, ListAlignment, ListState,
    ScrollHandle, SharedString, Subscription, Window, px,
};
use gpui_component::input::{AnyInputState, InputEvent, InputState, TextareaState};
use gpui_component::text::TextViewState;
use std::time::Duration;

const RESOURCE_DESCRIPTION_EDITOR_MAX_ROWS: usize = 6;
/// The body editor grows with a short document and scrolls inside itself past this many rows:
/// the input lays out the rows it shows on every keystroke and caret blink, so an editor as
/// tall as a long document would lay the whole document out each time.
const RESOURCE_BODY_EDITOR_MAX_ROWS: usize = 32;
const SAVED_FEEDBACK_DURATION: Duration = Duration::from_secs(3);
const COPIED_FEEDBACK_DURATION: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceInspectorField {
    Name,
    Description,
    Content,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceInspectorEvent {
    InputChanged(ResourceInspectorField),
    SavedFeedbackChanged,
    /// Edit was left: commit the edit as a version.
    CommitRequested,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceContentKind {
    Markdown,
    PlainText,
    Structured,
}

impl ResourceContentKind {
    pub(crate) fn for_resource(resource: &Resource) -> Self {
        let media_type = resource
            .files
            .iter()
            .find(|file| file.relative_path == resource.entrypoint_path)
            .map(|file| file.media_type.as_str());
        Self::from_media_type_or_format(media_type, resource.format, &resource.entrypoint_path)
    }

    fn from_media_type_or_format(
        media_type: Option<&str>,
        format: RepresentationFormat,
        entrypoint_path: &str,
    ) -> Self {
        if let Some(media_type) = media_type {
            let media_type = media_type.to_ascii_lowercase();
            if media_type.contains("markdown") {
                return Self::Markdown;
            }
            if media_type == "text/plain" {
                return Self::PlainText;
            }
            return Self::Structured;
        }

        match format
            .content_format()
            .unwrap_or_else(|| ContentFormat::from_path(entrypoint_path))
        {
            ContentFormat::Markdown => Self::Markdown,
            ContentFormat::PlainText | ContentFormat::Xml => Self::Structured,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Markdown => "Markdown",
            Self::PlainText => "text",
            Self::Structured => "file",
        }
    }

    fn preview_text(self, content: &str) -> String {
        let content = match self {
            Self::Markdown => {
                crate::routes::resources::resource_presenters::resource_content_body(content)
            }
            Self::PlainText | Self::Structured => content,
        };
        if content.trim().is_empty() {
            return "_No content yet._".to_owned();
        }
        if self == Self::Markdown {
            return content.to_owned();
        }

        let fence = if content.contains("```") {
            "````"
        } else {
            "```"
        };
        format!("{fence}text\n{content}\n{fence}")
    }
}

/// GPUI-owned state for the Resource inspector route.
///
/// The application session owns identity, admission, and the verified domain payload. This entity
/// owns the `TextView` entity and all inspector presentation state.
#[allow(clippy::struct_excessive_bools)] // Independent display facts, not a state machine.
pub struct ResourceInspectorView {
    name: Entity<InputState>,
    description: Entity<TextareaState>,
    saved_feedback: bool,
    saved_feedback_generation: u64,
    saved_feedback_timer: Debounced,
    invocation_copied: bool,
    invocation_copied_generation: u64,
    invocation_copied_timer: Debounced,
    body_scroll: ScrollHandle,
    preview_scroll: ListState,
    content: Entity<TextareaState>,
    content_text: Entity<TextViewState>,
    rendered_preview: Option<SharedString>,
    /// Whether the summary lists every file the Resource is installed at.
    locations_expanded: bool,
    /// Whether the own copies banner's Details lists each copy with its own choices.
    own_copies_open: bool,
    /// The reason (ⓘ) on the plugin line a Remove copy started from, where focus lands when
    /// the action it had is gone.
    plugin_reason_focus: FocusHandle,
    content_truncated: bool,
    content_kind: ResourceContentKind,
    /// Edit is on: the name, description, and body show as fields.
    editing: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ResourceInspectorEvent> for ResourceInspectorView {}

impl ResourceInspectorView {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Resource name"));
        let description = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, RESOURCE_DESCRIPTION_EDITOR_MAX_ROWS)
                .placeholder("Describe when this Resource is useful")
        });
        let content = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(16, RESOURCE_BODY_EDITOR_MAX_ROWS)
                .placeholder("Write the instructions")
        });
        let content_text = cx.new(|cx| TextViewState::markdown("", cx));
        let input_subscriptions: Vec<Subscription> = vec![
            cx.subscribe(&name, |inspector, _, event, cx| {
                on_input_event(inspector, ResourceInspectorField::Name, event, cx);
            }),
            cx.subscribe(&description, |inspector, _, event, cx| {
                on_input_event(inspector, ResourceInspectorField::Description, event, cx);
            }),
            cx.subscribe(&content, |inspector, _, event, cx| {
                on_input_event(inspector, ResourceInspectorField::Content, event, cx);
            }),
        ];
        Self {
            name,
            description,
            saved_feedback: false,
            saved_feedback_generation: 0,
            saved_feedback_timer: Debounced::default(),
            invocation_copied: false,
            invocation_copied_generation: 0,
            invocation_copied_timer: Debounced::default(),
            body_scroll: ScrollHandle::new(),
            preview_scroll: ListState::new(2, ListAlignment::Top, px(300.))
                .with_uniform_item_height(px(80.)),
            content,
            content_text,
            rendered_preview: None,
            locations_expanded: false,
            own_copies_open: false,
            plugin_reason_focus: cx.focus_handle().tab_stop(true),
            content_truncated: false,
            content_kind: ResourceContentKind::Markdown,
            editing: false,
            _subscriptions: input_subscriptions,
        }
    }

    pub(crate) const fn name(&self) -> &Entity<InputState> {
        &self.name
    }

    pub(crate) const fn description(&self) -> &Entity<TextareaState> {
        &self.description
    }

    pub(crate) const fn saved_feedback(&self) -> bool {
        self.saved_feedback
    }

    pub(crate) const fn invocation_copied(&self) -> bool {
        self.invocation_copied
    }

    /// Shows a short "Copied" confirmation on the invocation command's copy button.
    pub(crate) fn show_invocation_copied(&mut self, cx: &mut Context<Self>) {
        self.invocation_copied_generation = self.invocation_copied_generation.wrapping_add(1);
        let generation = self.invocation_copied_generation;
        self.invocation_copied = true;
        self.invocation_copied_timer.schedule(
            COPIED_FEEDBACK_DURATION,
            cx,
            move |inspector, cx| {
                if inspector.invocation_copied_generation != generation {
                    return;
                }
                inspector.invocation_copied = false;
                inspector.invocation_copied_timer.cancel();
                cx.notify();
            },
        );
        cx.notify();
    }

    /// Shows a short confirmation after a committed edit. The generation guard prevents a
    /// timer from an earlier Resource from hiding feedback for a newly selected Resource.
    pub(crate) fn show_saved_feedback(&mut self, cx: &mut Context<Self>) {
        self.saved_feedback_generation = self.saved_feedback_generation.wrapping_add(1);
        let generation = self.saved_feedback_generation;
        self.saved_feedback = true;
        self.saved_feedback_timer
            .schedule(SAVED_FEEDBACK_DURATION, cx, move |inspector, cx| {
                inspector.expire_saved_feedback(generation, cx);
            });
        cx.notify();
    }

    fn expire_saved_feedback(&mut self, generation: u64, cx: &mut Context<Self>) {
        if self.saved_feedback_generation != generation {
            return;
        }
        self.saved_feedback = false;
        self.saved_feedback_timer.cancel();
        cx.emit(ResourceInspectorEvent::SavedFeedbackChanged);
        cx.notify();
    }

    /// The preview text currently shown in the document, for accessibility.
    pub(crate) fn rendered_preview(&self) -> SharedString {
        self.rendered_preview.clone().unwrap_or_default()
    }

    pub(crate) const fn locations_expanded(&self) -> bool {
        self.locations_expanded
    }

    /// Shows or hides the locations list (More actions → Show files). The summary is the preview
    /// list's first item, so it is remeasured.
    pub(crate) fn set_locations_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        self.locations_expanded = expanded;
        self.remeasure_summary();
        cx.notify();
    }

    pub(crate) const fn own_copies_open(&self) -> bool {
        self.own_copies_open
    }

    /// Opens or closes the own copies banner's Details. The summary is the preview list's first
    /// item, so it is remeasured.
    pub(crate) fn toggle_own_copies(&mut self, cx: &mut Context<Self>) {
        self.own_copies_open = !self.own_copies_open;
        self.remeasure_summary();
        cx.notify();
    }

    pub(crate) const fn plugin_reason_focus(&self) -> &FocusHandle {
        &self.plugin_reason_focus
    }

    pub(crate) const fn body_scroll(&self) -> &ScrollHandle {
        &self.body_scroll
    }

    pub(crate) fn preview_scroll(&self) -> ListState {
        self.preview_scroll.clone()
    }

    /// In Preview the summary (identity row and description) is the preview list's first item,
    /// whose height the list caches; anything that resizes it remeasures it.
    fn remeasure_summary(&self) {
        self.preview_scroll.remeasure_items(0..1);
    }

    pub(crate) const fn content(&self) -> &Entity<TextareaState> {
        &self.content
    }

    pub(crate) const fn content_text(&self) -> &Entity<TextViewState> {
        &self.content_text
    }

    pub(crate) const fn content_kind(&self) -> ResourceContentKind {
        self.content_kind
    }

    pub(crate) const fn editing(&self) -> bool {
        self.editing
    }

    /// Edit: the name, description, and body become fields, with the body's source focused.
    ///
    /// This is intentionally idempotent: repeated activation keeps editing instead of toggling
    /// back to reading.
    pub(crate) fn start_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = true;
        self.content.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Done: back to reading, with the preview rendered from the current source. Leaving Edit
    /// commits the edit.
    ///
    /// Refreshing an already-visible preview is safe and keeps the existing `TextViewState`
    /// entity, including its scroll/selection state where GPUI can preserve it.
    pub(crate) fn finish_editing(&mut self, cx: &mut Context<Self>) {
        let leaving_edit = self.editing;
        self.editing = false;
        let content = self.content.read(cx).value();
        self.replace_preview(&content, cx);
        if leaving_edit {
            cx.emit(ResourceInspectorEvent::CommitRequested);
        }
        cx.notify();
    }

    /// Shows `value` in `field` without reporting it as an edit: `set_value` emits no
    /// `InputEvent::Change`.
    pub(crate) fn set_field_value(
        &self,
        field: ResourceInspectorField,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = match field {
            ResourceInspectorField::Name => AnyInputState::from(self.name.clone()),
            ResourceInspectorField::Description => AnyInputState::from(self.description.clone()),
            ResourceInspectorField::Content => AnyInputState::from(self.content.clone()),
        };
        input.set_value(value, window, cx);
        cx.notify();
    }

    pub(crate) fn replace_detail(
        &mut self,
        detail: &ResourceDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        AnyInputState::from(self.name.clone()).set_value(&detail.resource.name, window, cx);
        AnyInputState::from(self.description.clone()).set_value(
            &detail.resource.description,
            window,
            cx,
        );
        let body = domain::skill_frontmatter::editable_entrypoint(&detail.resource);
        AnyInputState::from(self.content.clone()).set_value(&body, window, cx);
        self.content_kind = ResourceContentKind::for_resource(&detail.resource);
        self.replace_preview(&body, cx);
        self.remeasure_summary();
    }

    pub(crate) fn replace_edit_snapshot(
        &mut self,
        snapshot: &desktop_app::resource_edit_session::ResourceEditSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        AnyInputState::from(self.name.clone()).set_value(snapshot.name(), window, cx);
        AnyInputState::from(self.description.clone()).set_value(snapshot.description(), window, cx);
        AnyInputState::from(self.content.clone()).set_value(snapshot.content(), window, cx);
        self.replace_preview(snapshot.content(), cx);
    }

    /// Rehydrates the rendered preview from the existing editor value without replacing local
    /// edits. This is used after route transitions clear the presentation document while the edit
    /// session intentionally retains its current snapshot.
    pub(crate) fn rehydrate_preview(&mut self, detail: &ResourceDetail, cx: &mut Context<Self>) {
        self.content_kind = ResourceContentKind::for_resource(&detail.resource);
        let content = self.content.read(cx).value();
        self.replace_preview(&content, cx);
    }

    pub(crate) fn replace_preview(&mut self, content: &str, cx: &mut Context<Self>) {
        let anchor = self.preview_scroll.logical_scroll_top();
        let (preview, truncated) =
            crate::routes::resources::resource_presenters::detail_content_preview(content);
        let preview = self.content_kind.preview_text(&preview);
        let preview = if self.content_kind == ResourceContentKind::Markdown {
            let name = self.name.read(cx).value();
            crate::routes::resources::resource_presenters::without_repeated_title(&preview, &name)
                .to_owned()
        } else {
            preview
        };
        if self.rendered_preview.as_deref() == Some(preview.as_str())
            && self.content_truncated == truncated
        {
            return;
        }
        self.content_text.update(cx, |state, cx| {
            state.set_text(&preview, cx);
        });

        // The outer list owns the summary, body label, whole-document preview, and optional footer.
        // Keep that one content item stable so the TextViewState remains the sole selection owner.
        let old_item_count = self.preview_scroll.item_count();
        let new_item_count = 1 + usize::from(truncated);
        self.preview_scroll
            .splice(2..old_item_count, new_item_count);
        self.preview_scroll.remeasure_items(2..3);
        self.preview_scroll.scroll_to(anchor);
        self.content_truncated = truncated;
        self.rendered_preview = Some(preview.into());
    }

    /// The selection moved on while the detail being left stays on screen as a stand-in: ends
    /// what belonged to it (Edit, the saved notice, shown files) but keeps its rendered name and
    /// content, which [`Self::clear_detail`] drops once the stand-in goes.
    pub(crate) fn leave_detail(&mut self) {
        self.saved_feedback_generation = self.saved_feedback_generation.wrapping_add(1);
        self.saved_feedback = false;
        self.saved_feedback_timer.cancel();
        self.invocation_copied_generation = self.invocation_copied_generation.wrapping_add(1);
        self.invocation_copied = false;
        self.invocation_copied_timer.cancel();
        self.locations_expanded = false;
        self.own_copies_open = false;
        self.editing = false;
    }

    pub(crate) fn clear_detail(&mut self, cx: &mut Context<Self>) {
        self.leave_detail();
        self.content_text.update(cx, |state, cx| {
            state.set_text("", cx);
        });
        self.rendered_preview = None;
        self.preview_scroll.reset_with_uniform_height(2, px(80.));
        self.content_truncated = false;
        self.content_kind = ResourceContentKind::Markdown;
        self.body_scroll = ScrollHandle::new();
    }

    pub(crate) fn clear_detail_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        AnyInputState::from(self.name.clone()).set_value("", window, cx);
        AnyInputState::from(self.description.clone()).set_value("", window, cx);
        AnyInputState::from(self.content.clone()).set_value("", window, cx);
        self.clear_detail(cx);
    }
}

/// Reports an edit in one of the inspector inputs. Only the user's edits emit `Change`; the
/// inspector's own `set_value` calls emit nothing.
fn on_input_event(
    inspector: &ResourceInspectorView,
    field: ResourceInspectorField,
    event: &InputEvent,
    cx: &mut Context<ResourceInspectorView>,
) {
    if !matches!(event, InputEvent::Change) {
        return;
    }
    // An edited description can change the summary's height.
    if matches!(field, ResourceInspectorField::Description) {
        inspector.remeasure_summary();
    }
    cx.emit(ResourceInspectorEvent::InputChanged(field));
    cx.notify();
}

#[cfg(test)]
#[path = "resource_inspector_tests.rs"]
mod tests;
