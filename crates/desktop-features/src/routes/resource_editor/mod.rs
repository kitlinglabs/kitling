//! The Resource editor: the sheet and create dialog that author one Resource, their
//! state and local drafts, and the save workflow. This module renders the editor body and
//! footers; the submodules hold the rest.

pub(crate) mod controller;
pub(crate) mod drafts;
pub(crate) mod editor_controller;
pub(crate) mod fields;
mod instruction_history;
mod save;
#[cfg(test)]
mod save_tests;
pub(crate) mod state;

use crate::{
    actions::CancelEditor,
    actions::SaveResource,
    routes::resources::resource_presenters::resource_kind_label,
    routes::usage::usage_presenters::{join_names, lines_label},
};
use controller::resource_editor_scroll_host;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use desktop_ui::primitives::button::{
    ButtonRole, binding_keystroke, button as app_button, icon_button,
};
use desktop_ui::primitives::document_accessibility::document_accessibility;
use desktop_ui::primitives::heading::heading;
use editor_controller::ResourceEditorController;
use engine::insights::usage_overview::INSTRUCTION_LINES_GUIDANCE;
use gpui::{
    App, Context, Entity, Focusable as _, IntoElement, Render, Role, SharedString, Subscription,
    WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::button::Button;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    alert::Alert,
    h_flex,
    input::{IndentInline, OutdentInline, Textarea},
    kbd::Kbd,
    text::{TextView, TextViewStyle},
    v_flex,
};
use state::EditorSurface;

use fields::{EditorFields, EditorSurfaceTabs, editor_title, render_editor_input};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResourceEditorMode {
    CreateDialog,
    EditSheet,
}

/// Where a [`ResourceEditorBodyView`] is shown, which decides what it draws around the body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResourceEditorHost {
    /// The create dialog or the editor sheet, which own the footer. The host lays the cached
    /// view out at its content size, so the view scrolls the body itself.
    Overlay,
    /// The Settings harness instruction page, which shows the body and its footer inline.
    InlinePage,
}

/// The editor body, for the create dialog, the editor sheet, and the Settings instruction page.
/// It re-renders from the editor state it observes and holds the editor only weakly, so host
/// re-renders (a keystroke in another input, a caret blink) do not rebuild it and an open dialog
/// does not keep the editor alive.
pub(crate) struct ResourceEditorBodyView {
    view: WeakEntity<ResourceEditorController>,
    mode: ResourceEditorMode,
    host: ResourceEditorHost,
    _subscription: Subscription,
}

impl ResourceEditorBodyView {
    pub(crate) fn new(
        view: WeakEntity<ResourceEditorController>,
        resource_editor_state: &Entity<state::ResourceEditorState>,
        mode: ResourceEditorMode,
        host: ResourceEditorHost,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            view,
            mode,
            host,
            _subscription: cx.observe(resource_editor_state, |_, _, cx| cx.notify()),
        }
    }
}

impl Render for ResourceEditorBodyView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(view) = self.view.upgrade() else {
            return div().into_any_element();
        };
        let body = render_resource_editor_body(&view, self.mode, cx);
        match self.host {
            ResourceEditorHost::Overlay => resource_editor_scroll_host(body).into_any_element(),
            ResourceEditorHost::InlinePage => v_flex()
                .w_full()
                .flex_1()
                .min_h_0()
                .gap_4()
                .child(body)
                .child(render_editor_sheet_footer(&view, cx))
                .into_any_element(),
        }
    }
}

pub(crate) fn render_resource_editor_body(
    view: &Entity<ResourceEditorController>,
    mode: ResourceEditorMode,
    cx: &App,
) -> gpui::AnyElement {
    let editor = view.read(cx).state.read(cx);
    if let Some(context) = &editor.instruction_context {
        return render_instruction_editor(view, editor, context, cx);
    }
    let create_dialog = mode == ResourceEditorMode::CreateDialog;
    let kind_is_locked = matches!(
        editor.intent(),
        Some(ResourceAuthoringIntent::Update { .. })
    );
    let save_view = view.clone();
    let cancel_view = view.clone();

    div()
        .id("resource-editor")
        .role(Role::Group)
        .aria_label(if create_dialog {
            format!("New {}", resource_kind_label(editor.kind()))
        } else {
            editor_title(editor.intent(), editor.kind())
        })
        .key_context(if create_dialog {
            "CreateResourceEditor"
        } else {
            "ResourceEditor"
        })
        .on_action(move |_: &SaveResource, window, cx| {
            save_view.update(cx, |this, cx| {
                this.save_resource(window, cx);
            });
        })
        .on_action(move |_: &CancelEditor, window, cx| {
            cancel_view.update(cx, |this, cx| {
                this.cancel_editor(window, cx);
            });
        })
        .flex()
        .flex_col()
        .gap(px(if create_dialog { 12. } else { 20. }))
        .pb(if create_dialog { px(16.) } else { px(24.) })
        .when(create_dialog, |this| this.flex_1().min_h(px(560.)))
        .child(EditorFields {
            view: view.clone(),
            create_dialog,
            kind_is_locked,
        })
        .child(render_editor_content(view, editor, create_dialog, cx))
        .when_some(editor.draft_error(), |this, error| {
            this.child(Alert::error("resource-editor-draft-error", error))
        })
        .into_any_element()
}

/// The editor for a harness's instructions, on the Settings page and in the sheet: one text
/// area, no fields, and its length against the guidance as you type. Tab and Shift-Tab move
/// focus on from it, as in the Prompt editor.
fn render_instruction_editor(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    context: &state::InstructionEditorContext,
    cx: &App,
) -> gpui::AnyElement {
    if editor.instruction_history_open {
        return render_instruction_history(view, cx);
    }
    let mutation_busy = editor.authoring.is_saving();
    let save_view = view.clone();
    let cancel_view = view.clone();
    let lines = editor.content.read(cx).value().lines().count() as u64;
    let over = lines > INSTRUCTION_LINES_GUIDANCE;
    v_flex()
        .id("harness-instruction-editor")
        .key_context("ResourceEditor")
        .role(Role::Group)
        .aria_label(context.file_name.clone().unwrap_or_else(|| {
            format!(
                "Instructions for {}",
                runtime::harness_catalog::display_name(context.harness)
            )
        }))
        .gap_3()
        .w_full()
        .flex_1()
        .min_h_0()
        .on_action(move |_: &SaveResource, window, cx| {
            save_view.update(cx, |this, cx| this.save_resource(window, cx));
        })
        .on_action(move |_: &CancelEditor, window, cx| {
            cancel_view.update(cx, |this, cx| this.cancel_editor(window, cx));
        })
        .capture_action(|_: &IndentInline, window, cx| {
            cx.stop_propagation();
            window.focus_next(cx);
        })
        .capture_action(|_: &OutdentInline, window, cx| {
            cx.stop_propagation();
            window.focus_prev(cx);
        })
        .child(
            Textarea::new(&editor.content)
                .aria_label("Instructions")
                .disabled(mutation_busy)
                .font_family(cx.theme().mono_font_family.clone())
                .h(gpui::relative(1.))
                .flex_1()
                .min_h(px(160.)),
        )
        .child(
            h_flex()
                .id("instruction-length")
                .test_support()
                .role(Role::Label)
                .aria_label(lines_label(lines))
                .gap_1p5()
                .items_center()
                .text_xs()
                .text_color(if over {
                    cx.theme().warning
                } else {
                    cx.theme().muted_foreground
                })
                .when(over, |this| {
                    this.child(Icon::new(IconName::TriangleAlert).xsmall())
                })
                .child(lines_label(lines)),
        )
        .when_some(editor.error.clone(), |this, error| {
            this.child(Alert::error("instruction-save-error", error))
        })
        .when_some(editor.draft_error(), |this, error| {
            this.child(Alert::error("instruction-draft-error", error))
        })
        .when(editor.authoring.is_conflicted(), |this| {
            this.child(Alert::error(
                "instruction-conflict",
                "These instructions changed elsewhere. Reopen them before saving.",
            ))
        })
        .into_any_element()
}

/// The instruction editor's version history, in place of the text: Back (or Escape) returns to
/// the text. The Save footer is hidden meanwhile, since nothing there acts on a version.
fn render_instruction_history(
    view: &Entity<ResourceEditorController>,
    cx: &App,
) -> gpui::AnyElement {
    let back_view = view.clone();
    let cancel_view = view.clone();
    let history = view.read(cx).instruction_history.clone();
    v_flex()
        .id("instruction-version-history")
        .key_context("ResourceEditor")
        .on_action(move |_: &CancelEditor, window, cx| {
            cancel_view.update(cx, |this, cx| this.close_instruction_history(window, cx));
        })
        .gap_2()
        .w_full()
        .flex_1()
        .min_h_0()
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    icon_button(
                        "instruction-history-back",
                        "Back to the instructions",
                        IconName::ChevronLeft,
                        cx,
                    )
                    .on_click(move |_, window, cx| {
                        back_view.update(cx, |this, cx| this.close_instruction_history(window, cx));
                    }),
                )
                .child(
                    heading("instruction-history-heading", INSTRUCTION_HISTORY_LABEL, 2)
                        .text_sm()
                        .font_medium()
                        .text_color(cx.theme().muted_foreground),
                ),
        )
        .child(history)
        .into_any_element()
}

const INSTRUCTION_HISTORY_LABEL: &str = "Version history";

/// Version history for saved instructions that have an earlier version, while their text
/// shows; `None` otherwise, since a history of one version offers nothing to use.
pub(crate) fn instruction_history_button(
    view: &Entity<ResourceEditorController>,
    cx: &App,
) -> Option<gpui::AnyElement> {
    let controller = view.read(cx);
    let editor = controller.state.read(cx);
    let saved = matches!(
        editor.intent(),
        Some(ResourceAuthoringIntent::Update { .. })
    );
    if !saved
        || editor.instruction_context.is_none()
        || editor.instruction_history_open
        || !controller
            .instruction_history
            .read(cx)
            .has_earlier_versions()
    {
        return None;
    }
    let view = view.clone();
    Some(
        app_button("instruction-version-history", ButtonRole::Neutral)
            .label(INSTRUCTION_HISTORY_LABEL)
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.open_instruction_history(window, cx));
            })
            .into_any_element(),
    )
}

/// "Used by Codex, Cursor, `OpenCode` and Pi": every harness that reads the instructions.
pub(crate) fn instruction_used_by(context: &state::InstructionEditorContext) -> String {
    let names = context
        .used_by()
        .into_iter()
        .map(runtime::harness_catalog::display_name)
        .collect::<Vec<_>>();
    format!("Used by {}", join_names(&names))
}

/// The fixed height of the sheet's content surfaces; the create dialog lets them fill.
const SHEET_CONTENT_HEIGHT: f32 = 440.;

/// The Instructions section: its heading and surface tabs, then the Markdown editor or the
/// preview. Tab and Shift-Tab move focus on from the Markdown instead of indenting it, as in the
/// Prompt editor, so the keyboard is never trapped there.
fn render_editor_content(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    create_dialog: bool,
    cx: &App,
) -> impl IntoElement {
    div()
        .capture_action(|_: &IndentInline, window, cx| {
            cx.stop_propagation();
            window.focus_next(cx);
        })
        .capture_action(|_: &OutdentInline, window, cx| {
            cx.stop_propagation();
            window.focus_prev(cx);
        })
        .border_t_1()
        .border_color(cx.theme().border)
        .pt(if create_dialog { px(16.) } else { px(24.) })
        .flex()
        .flex_col()
        .when(!create_dialog, gpui::Styled::flex_shrink_0)
        // Low enough that the whole form fits the dialog in an 800 px window.
        .when(create_dialog, |this| this.flex_1().min_h(px(192.)))
        .gap(px(if create_dialog { 12. } else { 16. }))
        .child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_base().font_semibold().child("Instructions"))
                        .when(!create_dialog, |this| {
                            this.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Write the Markdown your AI harness should use."),
                            )
                        }),
                )
                .child(h_flex().items_center().gap_1().child(EditorSurfaceTabs {
                    view: view.clone(),
                    selected: editor.surface,
                })),
        )
        .when(editor.surface == EditorSurface::Markdown, |this| {
            this.child(render_editor_input(
                "create-resource-instructions-input",
                &editor.content.read(cx).focus_handle(cx),
                Textarea::new(&editor.content)
                    .aria_label("Instructions")
                    .disabled(editor.authoring.is_saving())
                    .font_family(cx.theme().mono_font_family.clone())
                    .appearance(!create_dialog)
                    .h(if create_dialog {
                        gpui::relative(1.)
                    } else {
                        px(SHEET_CONTENT_HEIGHT).into()
                    }),
                create_dialog,
                create_dialog,
                None,
                cx,
            ))
        })
        .when(editor.surface == EditorSurface::Preview, |this| {
            this.child(render_editor_preview(editor, create_dialog, cx))
        })
        .when(
            editor.surface == EditorSurface::Preview && editor.preview_truncated,
            |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("The preview is bounded to keep editing responsive."),
                )
            },
        )
}

fn render_editor_preview(
    editor: &state::ResourceEditorState,
    create_dialog: bool,
    cx: &App,
) -> impl IntoElement {
    let preview_style = TextViewStyle {
        heading_base_font_size: px(16.),
        highlight_theme: cx.theme().highlight_theme.clone(),
        is_dark: cx.theme().mode.is_dark(),
        ..TextViewStyle::default()
    };
    let content = editor.preview_source.clone();
    div()
        .id("resource-editor-preview")
        .role(Role::Document)
        .aria_label("Markdown preview")
        .a11y_synthetic_children(move |builder| {
            document_accessibility(builder, &content);
        })
        .when(create_dialog, |this| this.flex_1().min_h_0())
        .when(!create_dialog, |this| {
            this.h(px(SHEET_CONTENT_HEIGHT)).flex_shrink_0()
        })
        .overflow_hidden()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .p_4()
        .child(
            TextView::new(&editor.preview)
                .style(preview_style)
                .selectable(true)
                .scrollable(true)
                .size_full(),
        )
}

fn cancel_editor_button(view: &Entity<ResourceEditorController>, id: &'static str) -> Button {
    let view = view.clone();
    app_button(id, ButtonRole::Neutral)
        .label("Cancel")
        .on_click(move |_, window, cx| {
            view.update(cx, |this, cx| this.cancel_editor(window, cx));
        })
}

fn save_editor_button(
    view: &Entity<ResourceEditorController>,
    id: &'static str,
    label: impl Into<SharedString>,
) -> Button {
    let view = view.clone();
    app_button(id, ButtonRole::Primary)
        .label(label)
        .on_click(move |_, window, cx| {
            view.update(cx, |this, cx| this.save_resource(window, cx));
        })
}

pub(crate) fn render_resource_create_dialog_footer(
    view: &Entity<ResourceEditorController>,
    cx: &App,
) -> gpui::AnyElement {
    let kind = view.read(cx).state.read(cx).kind();
    h_flex()
        .w_full()
        .pt_3()
        .border_t_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .justify_end()
        .gap_2()
        .child(cancel_editor_button(view, "cancel-create-resource"))
        .child(save_editor_button(
            view,
            "create-resource",
            format!("Create {}", resource_kind_label(kind).to_lowercase()),
        ))
        .into_any_element()
}

pub(crate) fn render_editor_sheet_footer(
    view: &Entity<ResourceEditorController>,
    cx: &App,
) -> gpui::AnyElement {
    let editor = view.read(cx).state.read(cx);
    if editor.instruction_history_open {
        return div().into_any_element();
    }
    let mutation_busy = editor.is_saving();
    let save_label = if mutation_busy {
        "Saving"
    } else if editor.instruction_context.is_some() {
        "Save changes"
    } else {
        "Save"
    };

    div()
        .flex()
        .items_center()
        .justify_between()
        .flex_shrink_0()
        .gap_4()
        .w_full()
        .child(
            h_flex()
                .gap_1()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .when_some(
                    binding_keystroke(&SaveResource, "ResourceEditor", cx),
                    |this, keystroke| this.child(Kbd::new(keystroke)),
                )
                .child("Save ·")
                .when_some(
                    binding_keystroke(&CancelEditor, "ResourceEditor", cx),
                    |this, keystroke| this.child(Kbd::new(keystroke)),
                )
                .child("Cancel"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    cancel_editor_button(view, "cancel-editor")
                        .disabled(mutation_busy)
                        .tooltip_with_action(
                            "Cancel editing",
                            &CancelEditor,
                            Some("ResourceEditor"),
                        ),
                )
                .child(
                    save_editor_button(view, "save-resource", save_label)
                        .loading(mutation_busy)
                        .tooltip_with_action("Save", &SaveResource, Some("ResourceEditor")),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests;
