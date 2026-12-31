//! The Resource editor: the sheet and create dialog that author one Resource.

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
    features::document_canvas::{
        CONTROL_GLYPH_INSET, canvas_divider, canvas_header, canvas_title, reader_column,
        warning_strip, warning_words,
    },
    features::harness_stack::HarnessAvatarStack,
    features::menu::more_actions_button,
    features::resource_components::kind_label,
    presenters::join_names,
    routes::resources::resource_presenters::{self, SHOW_IN_FINDER, some_harnesses},
};
use controller::resource_editor_scroll_host;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use desktop_ui::primitives::button::{
    ButtonRole, CHIP_HEIGHT, binding_keystroke, button as app_button, icon_button, quiet_button,
    quiet_chip_button, toolbar_button,
};
use desktop_ui::primitives::document_accessibility::document_accessibility;
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::sheet_footer::sheet_footer;
use desktop_ui::primitives::sheet_window::grouped_form_section;
use desktop_ui::primitives::tab_focus::tab_moves_focus;
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::tokens::{LIBRARY_COMPACT_WIDTH, PAGE_GUTTER};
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
    menu::{DropdownMenu as _, PopupMenuItem},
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

pub(crate) struct ResourceEditorBodyView {
    view: WeakEntity<ResourceEditorController>,
    mode: ResourceEditorMode,
    host: ResourceEditorHost,
    window_drag: WindowDrag,
    _subscriptions: Vec<Subscription>,
}

impl ResourceEditorBodyView {
    pub(crate) fn new(
        view: WeakEntity<ResourceEditorController>,
        resource_editor_state: &Entity<state::ResourceEditorState>,
        mode: ResourceEditorMode,
        host: ResourceEditorHost,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = vec![cx.observe(resource_editor_state, |_, _, cx| cx.notify())];
        let page_shows_versions_fact = host == ResourceEditorHost::InlinePage;
        if page_shows_versions_fact && let Some(controller) = view.upgrade() {
            let (route, history) = {
                let controller = controller.read(cx);
                (
                    controller.resource_route.clone(),
                    controller.instruction_history.clone(),
                )
            };
            subscriptions.push(cx.observe(&route, |_, _, cx| cx.notify()));
            subscriptions.push(cx.observe(&history, |_, _, cx| cx.notify()));
        }
        Self {
            view,
            mode,
            host,
            window_drag: WindowDrag::default(),
            _subscriptions: subscriptions,
        }
    }
}

impl Render for ResourceEditorBodyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let compact = window.viewport_size().width < px(LIBRARY_COMPACT_WIDTH);
        let Some(view) = self.view.upgrade() else {
            return div().into_any_element();
        };
        let body = render_resource_editor_body(
            &view,
            self.mode,
            self.host,
            (self.host == ResourceEditorHost::InlinePage).then_some(&self.window_drag),
            compact,
            cx,
        );
        match self.host {
            ResourceEditorHost::Overlay => resource_editor_scroll_host(body).into_any_element(),
            ResourceEditorHost::InlinePage => v_flex()
                .size_full()
                .min_h_0()
                .child(body)
                .into_any_element(),
        }
    }
}

fn render_resource_editor_body(
    view: &Entity<ResourceEditorController>,
    mode: ResourceEditorMode,
    host: ResourceEditorHost,
    window_drag: Option<&WindowDrag>,
    compact: bool,
    cx: &App,
) -> gpui::AnyElement {
    let editor = view.read(cx).state.read(cx);
    if let Some(context) = &editor.instruction_context {
        return render_instruction_editor(view, editor, context, host, window_drag, compact, cx);
    }
    let create_dialog = mode == ResourceEditorMode::CreateDialog;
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
        })
        .child(render_editor_content(view, editor, create_dialog, cx))
        .when_some(editor.draft_error(), |this, error| {
            this.child(Alert::error("resource-editor-draft-error", error))
        })
        .into_any_element()
}

#[expect(clippy::too_many_lines, reason = "One page, read top to bottom")]
fn render_instruction_editor(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    context: &state::InstructionEditorContext,
    host: ResourceEditorHost,
    window_drag: Option<&WindowDrag>,
    compact: bool,
    cx: &App,
) -> gpui::AnyElement {
    if editor.instruction_history_open {
        return render_instruction_history(view, host, window_drag, compact, cx);
    }
    let inline = host == ResourceEditorHost::InlinePage;
    let mutation_busy = editor.authoring.is_saving();
    let save_view = view.clone();
    let cancel_view = view.clone();
    let textarea = Textarea::new(&editor.content)
        .aria_label("Instructions")
        .disabled(mutation_busy)
        .font_family(cx.theme().mono_font_family.clone())
        .h(gpui::relative(1.))
        .min_h(px(160.));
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
            save_view.update(cx, |this, cx| instruction_save_key(this, host, window, cx));
        })
        .on_action(move |_: &CancelEditor, window, cx| {
            cancel_view.update(cx, |this, cx| {
                instruction_cancel_key(this, host, window, cx);
            });
        })
        .map(tab_moves_focus)
        .map(|this| {
            if !inline {
                // The sheet's own header and footer hold the actions: the body is the text alone.
                return this.map(|this| match editor.surface {
                    EditorSurface::Markdown => this.child(textarea.flex_1()),
                    EditorSurface::Preview => {
                        this.child(render_instruction_reading(editor, false, compact, cx))
                    }
                });
            }
            // Reading, the summary scrolls with the text; editing, it stays above the field,
            // which scrolls itself. The field pads its own text, so its column is wider by
            // that much and the text keeps the page's left edge.
            let this = this.child(render_instruction_header(
                view,
                editor,
                context,
                window_drag,
                compact,
                cx,
            ));
            match editor.surface {
                EditorSurface::Markdown => this
                    .child(render_instruction_summary(
                        view, editor, context, compact, cx,
                    ))
                    .child(
                        reader_column(compact)
                            .px(px(PAGE_GUTTER) - gpui_component::Size::Medium.input_px())
                            .flex_1()
                            .min_h_0()
                            .pt_2()
                            .pb_4()
                            .child(textarea.appearance(false)),
                    ),
                EditorSurface::Preview => this.child(
                    v_flex()
                        .id("instruction-scroll")
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_y_scroll()
                        .child(render_instruction_summary(
                            view, editor, context, compact, cx,
                        ))
                        .child(render_instruction_reading(editor, true, compact, cx)),
                ),
            }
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
                    .child(conflict_notice(view)),
            )
        })
        .into_any_element()
}

/// What a conflicted editor offers besides Cancel, which gives the edit up.
fn conflict_notice(view: &Entity<ResourceEditorController>) -> gpui::AnyElement {
    let view = view.clone();
    v_flex()
        .gap_2()
        .child(Alert::error(
            "editor-conflict",
            "A newer version was saved elsewhere. Keep yours to replace it; it stays in Version history.",
        ))
        .child(
            h_flex().justify_end().child(
                app_button("editor-keep-own-version", ButtonRole::Neutral)
                    .label("Keep my version")
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.keep_own_version(window, cx));
                    }),
            ),
        )
        .into_any_element()
}

fn instruction_save_key(
    controller: &ResourceEditorController,
    host: ResourceEditorHost,
    window: &mut Window,
    cx: &mut Context<ResourceEditorController>,
) {
    let editor = controller.state.read(cx);
    let editing = host == ResourceEditorHost::Overlay || editor.surface == EditorSurface::Markdown;
    let changed =
        matches!(editor.intent(), Some(ResourceAuthoringIntent::Create)) || editor.is_dirty(cx);
    if editing && changed {
        controller.save_resource(window, cx);
    }
}

fn instruction_cancel_key(
    controller: &mut ResourceEditorController,
    host: ResourceEditorHost,
    window: &mut Window,
    cx: &mut Context<ResourceEditorController>,
) {
    match host {
        ResourceEditorHost::InlinePage => controller.read_instruction(window, cx),
        ResourceEditorHost::Overlay => controller.cancel_editor(window, cx),
    }
}

fn instruction_title(context: &state::InstructionEditorContext) -> SharedString {
    context.file_name.clone().map_or_else(
        || {
            format!(
                "New instructions for {}",
                runtime::harness_catalog::display_name(context.harness)
            )
            .into()
        },
        SharedString::from,
    )
}

/// Open in the person's editor, for the sheet's header: a file on disk only.
pub(crate) fn instruction_open_in_editor_button(
    context: &state::InstructionEditorContext,
    cx: &App,
) -> Option<gpui::AnyElement> {
    let path = std::path::PathBuf::from(context.path.clone()?);
    Some(
        quiet_button("instruction-open-in-editor", cx)
            .label(desktop_app::editors::open_with(&path, cx).label())
            .on_click(move |_, _, cx| {
                desktop_app::editors::open(&path, cx);
            })
            .into_any_element(),
    )
}

const UNSAVED_CHANGES: &str = "Unsaved changes";

fn render_instruction_header(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    context: &state::InstructionEditorContext,
    window_drag: Option<&WindowDrag>,
    compact: bool,
    cx: &App,
) -> gpui::AnyElement {
    let changed =
        matches!(editor.intent(), Some(ResourceAuthoringIntent::Create)) || editor.is_dirty(cx);
    let unsaved = editor.is_saving() || changed;
    let header = canvas_header("instruction-toolbar")
        .when(compact, gpui::Styled::max_w_full)
        .child(canvas_title(
            "instruction-title",
            instruction_title(context),
        ))
        .child(
            h_flex()
                .flex_none()
                .items_center()
                .gap_3()
                .when(unsaved, |this| {
                    this.child(
                        div()
                            .id("instruction-unsaved")
                            .test_support()
                            .role(Role::Status)
                            .aria_label(UNSAVED_CHANGES)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(UNSAVED_CHANGES),
                    )
                })
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .children(instruction_edit_actions(view, editor, changed, cx))
                        .children(instruction_more_actions(context, cx)),
                ),
        );
    match window_drag {
        Some(drag) => drag.apply(header).into_any_element(),
        None => header.into_any_element(),
    }
}

fn instruction_more_actions(
    context: &state::InstructionEditorContext,
    cx: &App,
) -> Option<gpui::AnyElement> {
    let path = std::path::PathBuf::from(context.path.clone()?);
    Some(
        more_actions_button("instruction-more-actions", "More actions", cx)
            .mr(px(-CONTROL_GLYPH_INSET))
            .dropdown_menu(move |menu, _, cx| {
                let reveal = path.clone();
                let open = path.clone();
                menu.item(
                    PopupMenuItem::new(SHOW_IN_FINDER)
                        .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
                )
                .item(
                    PopupMenuItem::new(desktop_app::editors::open_with(&path, cx).label())
                        .on_click(move |_, _, cx| desktop_app::editors::open(&open, cx)),
                )
            })
            .into_any_element(),
    )
}

/// The file's one bar of facts (who reads it, where it is, its size, its versions), a warning
/// when it is long, and the hairline the text starts below.
fn render_instruction_summary(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    context: &state::InstructionEditorContext,
    compact: bool,
    cx: &App,
) -> gpui::AnyElement {
    let state::InstructionLength { lines, tokens } = editor.instruction_length;
    let length = instruction_length_label(lines, tokens);
    let used_by = context.used_by();
    let readers = SharedString::from(some_harnesses(
        &used_by
            .iter()
            .map(|harness| runtime::harness_catalog::display_name(*harness))
            .collect::<Vec<_>>(),
    ));
    let path = context.path.as_deref().map(|path| {
        SharedString::from(resource_presenters::home_shortened(
            path,
            resource_presenters::display_home(cx).as_deref(),
        ))
    });
    reader_column(compact)
        .flex()
        .flex_col()
        .flex_none()
        .gap_3()
        .child(
            h_flex()
                .id("instruction-facts")
                .test_support()
                .role(Role::Group)
                .aria_label("Instruction file")
                .flex_wrap()
                .items_center()
                .gap_x_4()
                .min_h(px(CHIP_HEIGHT))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    h_flex()
                        .min_w_0()
                        .gap_1p5()
                        .child(
                            HarnessAvatarStack::new("instruction-harnesses-stack", used_by)
                                .small()
                                .cutout(cx.theme().colors.list),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(cx.theme().foreground)
                                .child(readers),
                        ),
                )
                .when_some(path, |this, path| {
                    this.child(
                        div()
                            .id("instruction-path")
                            .test_support()
                            .role(Role::Label)
                            .aria_label(path.clone())
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(path),
                    )
                })
                .child(
                    div()
                        .id("instruction-length")
                        .test_support()
                        .role(Role::Label)
                        .aria_label(length.clone())
                        .child(length),
                )
                .children(instruction_versions_fact(view, editor, cx)),
        )
        .when(lines > INSTRUCTION_LINES_GUIDANCE, |this| {
            this.child(
                warning_strip(h_flex(), cx)
                    .id("instruction-long")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(LONG_INSTRUCTIONS)
                    .text_xs()
                    .child(warning_words(LONG_INSTRUCTIONS, cx)),
            )
        })
        .child(canvas_divider(cx).mt_1())
        .into_any_element()
}

/// "3 versions, changed 2m ago", which opens Version history; nothing while there is no earlier
/// version to use.
fn instruction_versions_fact(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    cx: &App,
) -> Option<gpui::AnyElement> {
    let Some(ResourceAuthoringIntent::Update { resource_id, .. }) = editor.intent() else {
        return None;
    };
    let controller = view.read(cx);
    let route = controller.resource_route.read(cx);
    if !controller
        .instruction_history
        .read(cx)
        .has_earlier_versions()
        || route
            .selected_detail()
            .is_none_or(|detail| detail.resource.id != *resource_id)
    {
        return None;
    }
    let versions = route.versions_fact(cx)?;
    let view = view.clone();
    Some(
        quiet_chip_button("instruction-version-history", cx)
            .label(versions)
            .child(Icon::new(IconName::ChevronRight).xsmall())
            .tooltip(INSTRUCTION_HISTORY_LABEL)
            // Its words, not its box, sit a gap after the fact before it.
            .ml(px(-desktop_ui::primitives::button::CHIP_PADDING))
            .on_click(move |_, window, cx| {
                view.update(cx, |this, cx| this.open_instruction_history(window, cx));
            })
            .into_any_element(),
    )
}

/// `changed`: a new file, or text that differs from the saved.
fn instruction_edit_actions(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    changed: bool,
    cx: &App,
) -> Vec<gpui::AnyElement> {
    if editor.surface == EditorSurface::Preview {
        let view = view.clone();
        return vec![
            toolbar_button("instruction-edit", cx)
                .label("Edit")
                .on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| this.edit_instruction(window, cx));
                })
                .into_any_element(),
        ];
    }
    let saving = editor.is_saving();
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

fn render_instruction_reading(
    editor: &state::ResourceEditorState,
    inline: bool,
    compact: bool,
    cx: &App,
) -> gpui::AnyElement {
    let content = editor.preview_source.clone();
    let markdown = resource_presenters::resource_markdown(
        &editor.preview,
        resource_presenters::resource_text_style(cx),
    );
    div()
        .id("instruction-content")
        .test_support()
        .role(Role::Document)
        .aria_label("Instructions")
        .a11y_synthetic_children(move |builder| {
            document_accessibility(builder, &content);
        })
        .w_full()
        .map(|this| {
            if inline {
                this.flex_shrink_0()
                    .child(reader_column(compact).pt_5().pb_8().child(markdown))
            } else {
                this.flex_1().min_h_0().overflow_y_scroll().child(
                    div()
                        .w_full()
                        .max_w(px(resource_presenters::RESOURCE_DETAIL_READER_MAX_WIDTH))
                        .pb_8()
                        .child(markdown),
                )
            }
        })
        .into_any_element()
}

/// "111 lines, ~1,400 tokens": every session loads the whole file, so its size is its cost.
fn instruction_length_label(lines: u64, tokens: u64) -> String {
    format!(
        "{} {}, ~{}",
        crate::presenters::grouped_count(lines),
        if lines == 1 { "line" } else { "lines" },
        crate::routes::usage::usage_presenters::tokens_label(tokens),
    )
}

/// Said once a file is longer than the guidance.
const LONG_INSTRUCTIONS: &str = "Every session loads all of this file. Shorter costs less.";

fn render_instruction_history(
    view: &Entity<ResourceEditorController>,
    host: ResourceEditorHost,
    window_drag: Option<&WindowDrag>,
    compact: bool,
    cx: &App,
) -> gpui::AnyElement {
    let inline = host == ResourceEditorHost::InlinePage;
    let back_view = view.clone();
    let cancel_view = view.clone();
    let history = view.read(cx).instruction_history.clone();
    let back = icon_button(
        "instruction-history-back",
        "Back to the instructions",
        IconName::ArrowLeft,
        cx,
    )
    .on_click(move |_, window, cx| {
        back_view.update(cx, |this, cx| this.close_instruction_history(window, cx));
    });
    // The page's title row; in the sheet, which has a title of its own, a plain heading.
    let header = if inline {
        canvas_header("instruction-history-header")
            .when(compact, gpui::Styled::max_w_full)
            .justify_start()
            .gap_1()
            .child(back.ml(px(-CONTROL_GLYPH_INSET)))
            .child(canvas_title(
                "instruction-history-heading",
                INSTRUCTION_HISTORY_LABEL,
            ))
    } else {
        h_flex()
            .id("instruction-history-header")
            .w_full()
            .flex_none()
            .gap_2()
            .child(back)
            .child(
                heading("instruction-history-heading", INSTRUCTION_HISTORY_LABEL, 2)
                    .text_base()
                    .font_semibold(),
            )
    };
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

/// `None` unless there is an earlier version: a history of one version offers nothing to use.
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

const CREATE_CONTENT_MIN_HEIGHT: f32 = 200.;

/// Tab and Shift-Tab move focus on from the Markdown instead of indenting it, so the keyboard
/// is never trapped there.
fn render_editor_content(
    view: &Entity<ResourceEditorController>,
    editor: &state::ResourceEditorState,
    create_dialog: bool,
    cx: &App,
) -> impl IntoElement {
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
                .child("Save,")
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
