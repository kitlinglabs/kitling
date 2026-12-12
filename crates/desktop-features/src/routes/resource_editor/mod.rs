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
    actions::CancelEditor, actions::SaveResource, features::resource_components::kind_label,
    routes::usage::usage_presenters::join_names,
};
use controller::resource_editor_scroll_host;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use desktop_ui::primitives::button::{
    ButtonRole, binding_keystroke, button as app_button, icon_button, quiet_button, toolbar_button,
};
use desktop_ui::primitives::document_accessibility::document_accessibility;
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::sheet_footer::sheet_footer;
use desktop_ui::primitives::sheet_window::grouped_form_section;
use desktop_ui::primitives::tab_focus::tab_moves_focus;
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::tokens::{PAGE_GUTTER, WINDOW_TOOLBAR_HEIGHT};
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
    input::Textarea,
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResourceEditorHost {
    Overlay,
    InlinePage,
}

const INSTRUCTION_EDITOR_MAX_WIDTH: f32 = 820.;

pub(crate) struct ResourceEditorBodyView {
    view: WeakEntity<ResourceEditorController>,
    mode: ResourceEditorMode,
    host: ResourceEditorHost,
    window_drag: WindowDrag,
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
            window_drag: WindowDrag::default(),
            _subscription: cx.observe(resource_editor_state, |_, _, cx| cx.notify()),
        }
    }
}

impl Render for ResourceEditorBodyView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(view) = self.view.upgrade() else {
            return div().into_any_element();
        };
        let body = render_resource_editor_body(
            &view,
            self.mode,
            self.host,
            (self.host == ResourceEditorHost::InlinePage).then_some(&self.window_drag),
            cx,
        );
        match self.host {
            ResourceEditorHost::Overlay => resource_editor_scroll_host(body).into_any_element(),
            ResourceEditorHost::InlinePage => v_flex()
                .size_full()
                .min_h_0()
                .child(body)
                .child(render_instruction_footer(&view, cx))
                .into_any_element(),
        }
    }
}

fn render_resource_editor_body(
    view: &Entity<ResourceEditorController>,
    mode: ResourceEditorMode,
    host: ResourceEditorHost,
    window_drag: Option<&WindowDrag>,
    cx: &App,
) -> gpui::AnyElement {
    let editor = view.read(cx).state.read(cx);
    if let Some(context) = &editor.instruction_context {
        return render_instruction_editor(view, editor, context, host, window_drag, cx);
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
            format!("New {}", kind_label(editor.kind()))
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
        .pb(if create_dialog { px(4.) } else { px(24.) })
        .when(create_dialog, |this| this.flex_1().min_h_0())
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

fn render_instruction_editor(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    context: &state::InstructionEditorContext,
    host: ResourceEditorHost,
    window_drag: Option<&WindowDrag>,
    cx: &App,
) -> gpui::AnyElement {
    if editor.instruction_history_open {
        return render_instruction_history(view, host, window_drag, cx);
    }
    let inline = host == ResourceEditorHost::InlinePage;
    let mutation_busy = editor.authoring.is_saving();
    let save_view = view.clone();
    let cancel_view = view.clone();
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
        .when(!inline, gpui::Styled::gap_3)
        .w_full()
        .flex_1()
        .min_h_0()
        .on_action(move |_: &SaveResource, window, cx| {
            save_view.update(cx, |this, cx| this.save_resource(window, cx));
        })
        .on_action(move |_: &CancelEditor, window, cx| {
            cancel_view.update(cx, |this, cx| this.cancel_editor(window, cx));
        })
        .map(tab_moves_focus)
        .child(render_instruction_toolbar(
            view,
            editor,
            context,
            inline,
            window_drag,
            cx,
        ))
        .when(editor.surface == EditorSurface::Markdown, |this| {
            let textarea = Textarea::new(&editor.content)
                .aria_label("Instructions")
                .disabled(mutation_busy)
                .font_family(cx.theme().mono_font_family.clone())
                .h(gpui::relative(1.))
                .min_h(px(160.));
            if inline {
                this.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .px(px(PAGE_GUTTER))
                        .pt_4()
                        .pb_4()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(INSTRUCTION_EDITOR_MAX_WIDTH))
                                .h_full()
                                .child(textarea),
                        ),
                )
            } else {
                this.child(textarea.flex_1())
            }
        })
        .when(editor.surface == EditorSurface::Preview, |this| {
            this.child(render_instruction_reading(editor, inline, cx))
        })
        .when_some(editor.error.clone(), |this, error| {
            this.child(
                div()
                    .when(inline, |this| this.px(px(PAGE_GUTTER)).pb_3())
                    .child(Alert::error("instruction-save-error", error)),
            )
        })
        .when_some(editor.draft_error(), |this, error| {
            this.child(
                div()
                    .when(inline, |this| this.px(px(PAGE_GUTTER)).pb_3())
                    .child(Alert::error("instruction-draft-error", error)),
            )
        })
        .when(editor.authoring.is_conflicted(), |this| {
            this.child(
                div()
                    .when(inline, |this| this.px(px(PAGE_GUTTER)).pb_3())
                    .child(Alert::error(
                        "instruction-conflict",
                        "These instructions changed elsewhere. Reopen them before saving.",
                    )),
            )
        })
        .into_any_element()
}

/// The detail pane's 44px bar: the file's name on the left, then quiet secondary actions
/// (Open in editor, Version history) and the solid Edit button flush-right (or Cancel and
/// primary Save while editing).
fn render_instruction_toolbar(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    context: &state::InstructionEditorContext,
    inline: bool,
    window_drag: Option<&WindowDrag>,
    cx: &App,
) -> impl IntoElement {
    let title: SharedString = context.file_name.clone().map_or_else(
        || {
            format!(
                "New instructions for {}",
                runtime::harness_catalog::display_name(context.harness)
            )
            .into()
        },
        SharedString::from,
    );
    let path = context.path.clone();
    let bar = h_flex()
        .id("instruction-toolbar")
        .w_full()
        .flex_none()
        .items_center()
        .justify_between()
        .gap_3()
        .when(inline, |this| {
            this.h(px(WINDOW_TOOLBAR_HEIGHT))
                .px(px(PAGE_GUTTER))
                .border_b_1()
                .border_color(cx.theme().border)
        })
        .child(
            div().flex_1().min_w_0().child(
                heading("instruction-title", title, 2)
                    .text_base()
                    .font_semibold()
                    .truncate(),
            ),
        )
        .child(
            h_flex()
                .flex_none()
                .items_center()
                .gap_1p5()
                .when_some(path, |this, path| {
                    let path = std::path::PathBuf::from(path);
                    this.child(
                        quiet_button("instruction-open-in-editor", cx)
                            .label(desktop_app::editors::open_with(&path, cx).label())
                            .on_click(move |_, _, cx| {
                                desktop_app::editors::open(&path, cx);
                            }),
                    )
                })
                .children(instruction_history_button(view, cx))
                .children(instruction_edit_actions(view, editor, cx)),
        );
    if let Some(drag) = window_drag {
        drag.apply(bar)
    } else {
        bar
    }
}

/// As a Resource's details do: reading offers Edit; editing, Cancel (read again, asking first
/// when something changed) and Save, which waits for a change.
fn instruction_edit_actions(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    cx: &App,
) -> Vec<gpui::AnyElement> {
    if editor.surface == EditorSurface::Preview {
        let view = view.clone();
        return vec![
            app_button("instruction-edit", ButtonRole::Neutral)
                .label("Edit")
                .on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| this.edit_instruction(window, cx));
                })
                .into_any_element(),
        ];
    }
    let saving = editor.is_saving();
    let creates = matches!(editor.intent(), Some(ResourceAuthoringIntent::Create));
    let changed = creates || editor.is_dirty(cx);
    let cancel_view = view.clone();
    let save_shortcut = binding_keystroke(&SaveResource, "ResourceEditor", cx);
    let os = cx.platform_info().os;
    vec![
        toolbar_button("instruction-cancel", cx)
            .label("Cancel")
            .disabled(saving)
            .tooltip_with_action("Cancel", &CancelEditor, Some("ResourceEditor"))
            .on_click(move |_, window, cx| {
                cancel_view.update(cx, |this, cx| this.read_instruction(window, cx));
            })
            .into_any_element(),
        save_editor_button(view, "instruction-save", "Save")
            .disabled(!changed && !saving)
            .loading(saving)
            .when_some(save_shortcut, |button, keystroke| {
                button
                    .aria_keyshortcuts(keystroke.unparse(os))
                    .child(Kbd::new(keystroke).appearance(false))
            })
            .tooltip_with_action("Save", &SaveResource, Some("ResourceEditor"))
            .into_any_element(),
    ]
}

/// The file as it reads, drawn like a Resource's content in the Library.
fn render_instruction_reading(
    editor: &state::ResourceEditorState,
    inline: bool,
    cx: &App,
) -> gpui::AnyElement {
    let content = editor.preview_source.clone();
    div()
        .id("instruction-content")
        .test_support()
        .role(Role::Document)
        .aria_label("Instructions")
        .a11y_synthetic_children(move |builder| {
            document_accessibility(builder, &content);
        })
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .child(
            div()
                .w_full()
                .max_w(px(
                    crate::routes::resources::resource_presenters::RESOURCE_DETAIL_READER_MAX_WIDTH,
                ))
                .when(inline, |this| this.px(px(PAGE_GUTTER)).pt_5())
                .pb_8()
                .child(
                    crate::routes::resources::resource_presenters::resource_markdown(
                        &editor.preview,
                        crate::routes::resources::resource_presenters::resource_text_style(cx),
                    ),
                ),
        )
        .into_any_element()
}

/// "111 lines · ~1.4k idle tokens": every session loads the whole file, so its size is its
/// cost. Past the guidance, a warning says why it matters.
pub(crate) fn instruction_length_label(lines: u64, tokens: u64) -> String {
    let tokens = crate::presenters::token_label(tokens);
    let tokens = tokens.strip_suffix(" tokens").unwrap_or(&tokens);
    let base = format!(
        "{} {} · ~{tokens} idle tokens",
        crate::presenters::grouped_count(lines),
        if lines == 1 { "line" } else { "lines" },
    );
    if lines > INSTRUCTION_LINES_GUIDANCE {
        format!("{base} — long instructions load on every session")
    } else {
        base
    }
}

/// Under the text: its length on the left; on the right, where it was saved while nothing has
/// changed, else that it has unsaved changes (Cancel and Save sit above, as in the Library).
fn render_instruction_footer(
    view: &Entity<ResourceEditorController>,
    cx: &App,
) -> gpui::AnyElement {
    let controller = view.read(cx);
    let editor = controller.state.read(cx);
    if editor.instruction_history_open {
        return div().into_any_element();
    }
    let text = editor.content.read(cx).value();
    let lines = text.lines().count() as u64;
    let tokens = domain::tokens::approximate_tokens(&text);
    let over = lines > INSTRUCTION_LINES_GUIDANCE;
    let length = instruction_length_label(lines, tokens);
    let saving = editor.is_saving();
    let dirty =
        editor.is_dirty(cx) || matches!(editor.intent(), Some(ResourceAuthoringIntent::Create));
    let saved_at = editor.instruction_context.as_ref().and_then(|context| {
        context.path.as_deref().map(|path| {
            crate::routes::resources::resource_presenters::home_shortened(
                path,
                crate::routes::resources::resource_presenters::display_home(cx).as_deref(),
            )
        })
    });
    h_flex()
        .id("instruction-footer")
        .w_full()
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_4()
        .px(px(PAGE_GUTTER))
        .py_2()
        .border_t_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .id("instruction-length")
                .test_support()
                .role(Role::Label)
                .aria_label(length.clone())
                .min_w_0()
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
                .child(div().truncate().child(length)),
        )
        .child(if dirty || saving {
            div()
                .flex_none()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Unsaved changes")
                .into_any_element()
        } else if let Some(path) = saved_at {
            let path: SharedString = path.into();
            h_flex()
                .id("instruction-saved")
                .test_support()
                .role(Role::Status)
                .aria_label(path.clone())
                .flex_none()
                .min_w_0()
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
                .text_color(cx.theme().muted_foreground)
                .child(path)
                .into_any_element()
        } else {
            div().into_any_element()
        })
        .into_any_element()
}

/// The instruction editor's version history, in place of the text: Back (or Escape) returns to
/// the text. The Save footer is hidden meanwhile, since nothing there acts on a version.
fn render_instruction_history(
    view: &Entity<ResourceEditorController>,
    host: ResourceEditorHost,
    window_drag: Option<&WindowDrag>,
    cx: &App,
) -> gpui::AnyElement {
    let inline = host == ResourceEditorHost::InlinePage;
    let back_view = view.clone();
    let cancel_view = view.clone();
    let history = view.read(cx).instruction_history.clone();
    let header = h_flex()
        .id("instruction-history-header")
        .w_full()
        .flex_none()
        .gap_2()
        .items_center()
        .when(inline, |this| {
            this.h(px(WINDOW_TOOLBAR_HEIGHT))
                .px(px(PAGE_GUTTER))
                .border_b_1()
                .border_color(cx.theme().border)
        })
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
                .text_base()
                .font_semibold(),
        );
    let header = if let Some(drag) = window_drag {
        drag.apply(header)
    } else {
        header
    };
    v_flex()
        .id("instruction-version-history")
        .key_context("ResourceEditor")
        .on_action(move |_: &CancelEditor, window, cx| {
            cancel_view.update(cx, |this, cx| this.close_instruction_history(window, cx));
        })
        .when(!inline, gpui::Styled::gap_2)
        .w_full()
        .flex_1()
        .min_h_0()
        .child(header)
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
        quiet_button("instruction-version-history", cx)
            .label(INSTRUCTION_HISTORY_LABEL)
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.open_instruction_history(window, cx));
            })
            .into_any_element(),
    )
}

pub(crate) fn instruction_used_by(context: &state::InstructionEditorContext) -> String {
    let names = context
        .used_by()
        .into_iter()
        .map(runtime::harness_catalog::display_name)
        .collect::<Vec<_>>();
    format!("Used by {}", join_names(&names))
}

const SHEET_CONTENT_HEIGHT: f32 = 440.;

/// The create sheet's Markdown: room for a real first draft.
const CREATE_CONTENT_MIN_HEIGHT: f32 = 200.;

/// The Instructions section: its heading and surface tabs, then the Markdown editor or the
/// preview. Tab and Shift-Tab move focus on from the Markdown instead of indenting it, as in the
/// Prompt editor, so the keyboard is never trapped there.
fn render_editor_content(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    create_dialog: bool,
    cx: &App,
) -> impl IntoElement {
    // The create sheet is flat: a label row, then the bordered text. Editing keeps its card.
    let container = if create_dialog {
        v_flex()
            .id("resource-editor-instructions-group")
            .gap_2()
            .flex_1()
            .min_h(px(CREATE_CONTENT_MIN_HEIGHT))
    } else {
        grouped_form_section("resource-editor-instructions-group", cx).flex_shrink_0()
    };
    container
        .map(tab_moves_focus)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_4()
                .when(!create_dialog, |this| {
                    this.px(px(14.))
                        .py(px(10.))
                        .border_b_1()
                        .border_color(cx.theme().border)
                })
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(div().text_sm().font_semibold().child("Instructions"))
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
        .child(
            v_flex()
                .w_full()
                .when(!create_dialog, |this| this.p(px(12.)))
                .gap_2()
                .when(create_dialog, |this| this.flex_1().min_h_0())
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
                                px(CREATE_CONTENT_MIN_HEIGHT)
                            } else {
                                px(SHEET_CONTENT_HEIGHT)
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
                ),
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
        .when(create_dialog, |this| {
            this.h(px(CREATE_CONTENT_MIN_HEIGHT)).flex_shrink_0()
        })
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
    sheet_footer()
        .child(cancel_editor_button(view, "cancel-create-resource"))
        .child(save_editor_button(
            view,
            "create-resource",
            format!("Create {}", kind_label(kind).to_lowercase()),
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
