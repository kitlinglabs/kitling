//! Resource editor form fields, status badges, and surface tabs: the `RenderOnce` pieces of
//! the editor body that `render_resource_editor_body` composes.

use crate::features::resource_components::resource_kind_icon;
use crate::routes::library::library_projection::kind_index;
use crate::routes::resource_editor::editor_controller::ResourceEditorController;
use crate::routes::resource_editor::state::EditorSurface;
use crate::routes::resource_editor::state::{ResourceEditorState, invocation_line};
use crate::routes::resources::resource_presenters::resource_kind_label;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use desktop_app::resource_edit_session::drafts::DraftPersistence;
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::status::{Tone as StatusTone, badge as status_badge};
use domain::resource::ResourceKind;
use gpui::{
    App, Axis, Entity, Focusable as _, IntoElement, Role, SharedString, Window, div, prelude::*, px,
};
use gpui_base::{Radio, RadioGroup};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    alert::Alert,
    box_shadow,
    checkbox::Checkbox,
    form, h_flex,
    input::{Input, Textarea},
    tab::{Tab, TabBar},
    tooltip::Tooltip,
};

pub(crate) fn editor_title(intent: Option<&ResourceAuthoringIntent>, kind: ResourceKind) -> String {
    let kind = resource_kind_label(kind).to_lowercase();
    match intent {
        Some(ResourceAuthoringIntent::Create) => format!("New {kind}"),
        Some(ResourceAuthoringIntent::Update { .. }) => format!("Edit {kind}"),
        None => "Editor".to_owned(),
    }
}

pub(super) fn description_tab_navigation(
    input: gpui::Stateful<gpui::Div>,
    previous: gpui::FocusHandle,
    next: gpui::FocusHandle,
) -> gpui::Stateful<gpui::Div> {
    input
        .capture_action(move |_: &gpui_component::input::IndentInline, window, cx| {
            next.focus(window, cx);
            cx.stop_propagation();
        })
        .capture_action(
            move |_: &gpui_component::input::OutdentInline, window, cx| {
                previous.focus(window, cx);
                cx.stop_propagation();
            },
        )
}

pub(super) fn tags_tab_navigation(
    input: gpui::Stateful<gpui::Div>,
    previous: gpui::FocusHandle,
) -> gpui::Stateful<gpui::Div> {
    input.capture_action(
        move |_: &gpui_component::input::OutdentInline, window, cx| {
            previous.focus(window, cx);
            cx.stop_propagation();
        },
    )
}

/// Frames an editor input for the create dialog. Callers turn off the input's own appearance
/// (and give a flexible multi-line input full height) when `create_dialog` is set.
pub(super) fn render_editor_input(
    id: &'static str,
    focus_handle: &gpui::FocusHandle,
    input: impl IntoElement,
    create_dialog: bool,
    flexible: bool,
    tab_neighbors: Option<(gpui::FocusHandle, gpui::FocusHandle)>,
    cx: &App,
) -> gpui::AnyElement {
    if !create_dialog {
        return input.into_any_element();
    }

    let ring = cx.theme().ring;
    div()
        .id(id)
        .track_focus(focus_handle)
        .w_full()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().input)
        .bg(cx.theme().background)
        .flex_shrink_0()
        .when(flexible, |this| this.flex_1().min_h_0())
        .when_some(tab_neighbors, |this, (previous, next)| {
            description_tab_navigation(
                this.key_context("CreateResourceDescriptionInput"),
                previous,
                next,
            )
        })
        .focus(move |style| {
            style
                .border_color(ring)
                .shadow(vec![box_shadow(0., 0., 4., 2., ring.opacity(0.3))])
        })
        .child(input)
        .into_any_element()
}

pub(super) fn render_editor_kind(
    view: &Entity<ResourceEditorController>,
    selected_kind: ResourceKind,
    disabled: bool,
    label: &'static str,
    kind: ResourceKind,
    cx: &App,
) -> Radio {
    let icon = Icon::new(resource_kind_icon(kind));
    let view = view.clone();
    choice(
        ("editor-kind", kind_index(kind)),
        label,
        selected_kind == kind,
        disabled,
        cx,
    )
    .h_9()
    .px_3()
    .flex()
    .items_center()
    .text_sm()
    .on_change(move |_, _, _, cx| {
        view.update(cx, |this, cx| {
            this.set_editor_kind(kind, cx);
        });
    })
    .gap_2()
    .child(icon.size_4())
    .child(label)
}

pub(super) fn render_editor_type_field(
    view: &Entity<ResourceEditorController>,
    selected_kind: ResourceKind,
    disabled: bool,
    kind_is_locked: bool,
    cx: &App,
) -> gpui::AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(div().text_sm().font_semibold().child("Type"))
        .when(kind_is_locked, |this| {
            this.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .p_3()
                    .rounded_md()
                    .bg(cx.theme().muted.opacity(0.55))
                    .child(
                        h_flex()
                            .px_3()
                            .py_1()
                            .gap_2()
                            .rounded_md()
                            .text_sm()
                            .font_semibold()
                            .bg(cx.theme().secondary)
                            .child(Icon::new(resource_kind_icon(selected_kind)).size_4())
                            .child(resource_kind_label(selected_kind)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Type cannot be changed after saving."),
                    ),
            )
        })
        .when(!kind_is_locked, |this| {
            this.child(
                RadioGroup::new("editor-kind-group")
                    .accessibility_label("Resource type")
                    .axis(Axis::Horizontal)
                    .w_auto()
                    .self_start()
                    .flex()
                    .gap_1()
                    .p_1()
                    .rounded_lg()
                    .bg(cx.theme().muted.opacity(0.5))
                    .radio(render_editor_kind(
                        view,
                        selected_kind,
                        disabled,
                        "Skill",
                        ResourceKind::Skill,
                        cx,
                    ))
                    .radio(render_editor_kind(
                        view,
                        selected_kind,
                        disabled,
                        "Agent",
                        ResourceKind::Agent,
                        cx,
                    ))
                    .radio(render_editor_kind(
                        view,
                        selected_kind,
                        disabled,
                        "Command",
                        ResourceKind::Command,
                        cx,
                    ))
                    .radio(render_editor_kind(
                        view,
                        selected_kind,
                        disabled,
                        "Instruction",
                        ResourceKind::Instruction,
                        cx,
                    )),
            )
        })
        .into_any_element()
}

pub(super) fn render_create_options(
    view: &Entity<ResourceEditorController>,
    context: &crate::routes::resource_editor::controller::CreateResourceContext,
    mutation_busy: bool,
    cx: &App,
) -> gpui::AnyElement {
    let model_invocation_enabled = context.model_invocation;
    let invocation_description =
        crate::routes::resources::resource_presenters::resource_model_invocation_description();
    let invocation_view = view.clone();
    h_flex()
        .id("create-resource-model-invocation")
        .role(Role::Group)
        .aria_label("Automatic invocation")
        .aria_description(invocation_description)
        .min_h_8()
        .pt_1()
        .justify_between()
        .gap_3()
        .child(
            h_flex()
                .gap_2()
                .child(
                    Checkbox::new("create-resource-model-invocation-checkbox")
                        .small()
                        .checked(model_invocation_enabled)
                        .disabled(mutation_busy)
                        .label("Allow automatic invocation")
                        .tooltip(invocation_description)
                        .on_click(move |enabled, _, cx| {
                            invocation_view.update(cx, |this, cx| {
                                this.set_create_model_invocation(*enabled, cx);
                            });
                        }),
                )
                .child(
                    div()
                        .id("create-resource-model-invocation-help")
                        .text_color(cx.theme().muted_foreground)
                        .child(Icon::new(IconName::Info).size_3p5())
                        .tooltip(move |window, cx| {
                            Tooltip::new(invocation_description).build(window, cx)
                        }),
                ),
        )
        .into_any_element()
}

/// The Preview / Markdown tabs. Version history lives in the inspector, not the sheet.
#[derive(IntoElement)]
pub(super) struct EditorSurfaceTabs {
    pub(super) view: Entity<ResourceEditorController>,
    pub(super) selected: EditorSurface,
}

impl RenderOnce for EditorSurfaceTabs {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        const SURFACES: [EditorSurface; 2] = [EditorSurface::Preview, EditorSurface::Markdown];
        let Self { view, selected } = self;
        TabBar::new("editor-surface-tabs")
            .segmented()
            .small()
            .accessibility_label("Editor surface")
            .when_some(
                SURFACES.iter().position(|surface| *surface == selected),
                TabBar::selected_index,
            )
            .child(Tab::new().label("Preview"))
            .child(Tab::new().label("Markdown"))
            .on_click(move |index, window, cx| {
                let Some(surface) = SURFACES.get(*index).copied() else {
                    return;
                };
                view.update(cx, |this, cx| {
                    this.state.update(cx, |state, cx| {
                        state.set_surface(surface, window, cx);
                    });
                });
            })
    }
}

pub(super) const fn draft_status(
    intent: Option<&ResourceAuthoringIntent>,
    persistence: DraftPersistence,
) -> (&'static str, StatusTone) {
    match persistence {
        DraftPersistence::Clean => {
            if matches!(intent, Some(ResourceAuthoringIntent::Create)) {
                ("Not saved", StatusTone::Neutral)
            } else {
                ("Saved locally", StatusTone::Success)
            }
        }
        DraftPersistence::Dirty => ("Unsaved changes", StatusTone::Warning),
        DraftPersistence::Saving => ("Saving locally", StatusTone::Neutral),
        DraftPersistence::Error => ("Draft save failed", StatusTone::Error),
    }
}

/// The sheet's draft and conflict badges.
#[derive(IntoElement)]
pub(super) struct EditorStatuses {
    draft: (&'static str, StatusTone),
    conflicted: bool,
}

impl EditorStatuses {
    pub(super) const fn new(
        intent: Option<&ResourceAuthoringIntent>,
        persistence: DraftPersistence,
        conflicted: bool,
    ) -> Self {
        Self {
            draft: draft_status(intent, persistence),
            conflicted,
        }
    }
}

impl RenderOnce for EditorStatuses {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let (draft_label, draft_tone) = self.draft;
        h_flex()
            .id("editor-statuses")
            .gap_2()
            .child(status_badge("editor-draft-status", draft_label, draft_tone))
            .when(self.conflicted, |this| {
                this.child(status_badge(
                    "editor-remote-status",
                    "Needs review",
                    StatusTone::Warning,
                ))
            })
    }
}

/// The form above the content: the status badges and heading in the sheet; the type, name,
/// description, and tags; and the create options in the create dialog.
#[derive(IntoElement)]
pub(super) struct EditorFields {
    pub(super) view: Entity<ResourceEditorController>,
    pub(super) create_dialog: bool,
    pub(super) kind_is_locked: bool,
}

impl RenderOnce for EditorFields {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            view,
            create_dialog,
            kind_is_locked,
        } = self;
        let controller = view.read(cx);
        let editor = controller.state.read(cx);
        let mutation_busy = editor.authoring.is_saving();
        let type_field =
            || render_editor_type_field(&view, editor.kind(), mutation_busy, kind_is_locked, cx);
        let create_options = controller
            .creation()
            .creation_context()
            .filter(|context| create_dialog && context.kind != ResourceKind::Instruction)
            .map(|context| render_create_options(&view, context, mutation_busy, cx));
        // The command Claude Code will call it by, as the name is typed.
        let invocation = create_dialog
            .then(|| {
                invocation_line(
                    controller.creation().plugin_name(),
                    editor.kind(),
                    &editor.name.read(cx).value(),
                )
            })
            .flatten()
            .map(SharedString::from);
        div()
            .flex()
            .flex_col()
            .gap(px(if create_dialog { 12. } else { 16. }))
            .when(create_dialog, gpui::Styled::flex_shrink_0)
            .when(!create_dialog, |this| {
                this.child(EditorStatuses::new(
                    editor.intent(),
                    editor.drafts().persistence(),
                    editor.authoring.is_conflicted(),
                ))
                .child(details_heading(cx))
            })
            .when(create_dialog, |this| this.child(type_field()))
            .child(name_field(
                editor,
                create_dialog,
                invocation,
                mutation_busy,
                cx,
            ))
            .when_some(editor.error.clone(), |this, error| {
                this.child(Alert::error("resource-editor-error", error))
            })
            .when(!create_dialog, |this| this.child(type_field()))
            .child(description_field(editor, create_dialog, mutation_busy, cx))
            .child(tags_field(editor, create_dialog, mutation_busy, cx))
            .children(create_options)
    }
}

fn details_heading(cx: &App) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(div().text_base().font_semibold().child("Details"))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Give this item a clear name and purpose."),
        )
}

/// The name, with the command Claude Code calls a new Resource by under it (`invocation`, set
/// only in the create dialog) unless the name's message takes its place.
fn name_field(
    editor: &ResourceEditorState,
    create_dialog: bool,
    invocation: Option<SharedString>,
    mutation_busy: bool,
    cx: &App,
) -> form::Field {
    editor_field(
        "form-field-Name",
        "Name",
        invocation,
        editor.name_error.clone(),
        render_editor_input(
            "create-resource-name-input",
            &editor.name.read(cx).focus_handle(cx),
            Input::new(&editor.name)
                .aria_label("Name")
                .disabled(mutation_busy)
                .appearance(!create_dialog),
            create_dialog,
            false,
            None,
            cx,
        ),
    )
}

fn description_field(
    editor: &ResourceEditorState,
    create_dialog: bool,
    mutation_busy: bool,
    cx: &App,
) -> form::Field {
    editor_field(
        "form-field-Description",
        "Description",
        (!create_dialog).then(|| editor_description_helper(editor.kind()).into()),
        editor.description_error.clone(),
        render_editor_input(
            "create-resource-description-input",
            &editor.description.read(cx).focus_handle(cx),
            Textarea::new(&editor.description)
                .aria_label("Description")
                .disabled(mutation_busy)
                .appearance(!create_dialog)
                .h(px(if create_dialog { 56. } else { 84. })),
            create_dialog,
            false,
            Some((
                editor.name.read(cx).focus_handle(cx),
                editor.tags.read(cx).focus_handle(cx),
            )),
            cx,
        ),
    )
}

fn tags_field(
    editor: &ResourceEditorState,
    create_dialog: bool,
    mutation_busy: bool,
    cx: &App,
) -> form::Field {
    if !create_dialog {
        return editor_field(
            "form-field-Tags (optional)",
            "Tags (optional)",
            Some(
                "Use tags to organize and find this resource in Kitling. They do not affect when an AI harness uses it.".into(),
            ),
            None,
            Input::new(&editor.tags)
                .aria_label("Tags")
                .disabled(mutation_busy),
        );
    }
    editor_field(
        "form-field-Tags (optional)",
        "Tags (optional)",
        None,
        None,
        tags_tab_navigation(
            div().id("create-resource-tags-navigation").w_full(),
            editor.description.read(cx).focus_handle(cx),
        )
        .child(render_editor_input(
            "create-resource-tags-input",
            &editor.tags.read(cx).focus_handle(cx),
            Input::new(&editor.tags)
                .aria_label("Tags")
                .disabled(mutation_busy)
                .appearance(false),
            true,
            false,
            None,
            cx,
        )),
    )
}

/// A labelled editor field: a `form::field` with element `id`, named by `label`, described by
/// `helper`, and showing `error` as an alert below the input.
fn editor_field(
    id: &'static str,
    label: &'static str,
    helper: Option<SharedString>,
    error: Option<SharedString>,
    input: impl IntoElement,
) -> form::Field {
    form::field()
        .id(id)
        .label(label)
        .when_some(helper, form::Field::description)
        .when_some(error, form::Field::error)
        .w_full()
        .flex_initial()
        .child(input)
}

const fn editor_description_helper(kind: ResourceKind) -> &'static str {
    match kind {
        ResourceKind::Skill => "Describe what it does and when a host should load it.",
        ResourceKind::Agent => {
            "Describe the specialist and when a host should delegate work to it."
        }
        ResourceKind::Command => "Describe what it does and when to run it.",
        ResourceKind::Instruction => {
            "Describe the project or task context this guidance applies to."
        }
    }
}
