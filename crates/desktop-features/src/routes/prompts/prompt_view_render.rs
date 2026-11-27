//! Rendering of the Prompts route: a resizable split of the prompt list and the open prompt,
//! laid out like a native notes app, or one of the two with a back control when the content
//! column is too narrow for both. Creating a prompt is the window toolbar's compose action.

use super::{
    PROMPT_EDITOR_CONTEXT, PROMPT_LIST_CONTEXT, PromptPane, PromptView, prompt_command,
    prompt_words,
};
use crate::actions::{CancelEditor, SaveResource};
use crate::features::collection_route::{
    COLLECTION_HEADER_HEIGHT, PaneLayout, StackedPane, back_to_list_button,
    choose_library_empty_state, collection_row, list_box, list_column, list_status,
    load_more_button, load_more_footer, refresh_failed_row, search_header, toolbar_drag_band,
};
use crate::routes::paged_query_collection::{LOAD_FAILED_DESCRIPTION, TRY_AGAIN};
use desktop_ui::primitives::button::{
    ButtonRole, binding_keystroke, button as app_button, icon_button, toolbar_button,
};
use desktop_ui::primitives::empty_state::EmptyState;
use desktop_ui::primitives::error_state::ErrorState;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::hidden_heading::hidden_page_heading;
use desktop_ui::tokens::RESOURCE_COMPACT_ROW_HEIGHT;
use domain::identifiers::PromptId;
use gpui::{
    AnyElement, Context, Div, Focusable as _, IntoElement, Render, Role, SharedString, Stateful,
    Window, div, prelude::*, px, uniform_list,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    alert::Alert,
    button::ButtonVariants as _,
    h_flex,
    input::{IndentInline, Input, OutdentInline, Textarea},
    kbd::Kbd,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    resizable::{h_resizable, resizable_panel},
    scroll::ScrollableElement as _,
};
use std::ops::Range;

/// A one-line row, as in the Library's compact list; the virtual list needs one fixed height.
const PROMPT_ROW_HEIGHT: f32 = RESOURCE_COMPACT_ROW_HEIGHT;
const PROMPT_LIST_WIDTH: f32 = 280.;
const PROMPT_LIST_MIN_WIDTH: f32 = 200.;
const PROMPT_LIST_MAX_WIDTH: f32 = 440.;
/// Why Save is disabled when the prompt has text but no name.
const ADD_NAME_TO_SAVE: &str = "Add a name to save";
/// Wide enough for the toolbar's Cancel, Save, Copy, and "⋯".
const PROMPT_EDITOR_MIN_WIDTH: f32 = 360.;
/// The editor keeps a readable line length however wide the window is.
const PROMPT_READER_MAX_WIDTH: f32 = 760.;
/// The page's error when the first read of the prompts failed.
const PROMPTS_LOAD_FAILED: &str = "Couldn’t load prompts";
/// The pane's error when the chosen prompt's read failed.
const PROMPT_LOAD_FAILED: &str = "Couldn’t open this prompt";

impl PromptView {
    /// The list keeps keyboard focus on its container (one Tab stop) and marks the active row;
    /// as in the Library, the ring shows only while the keyboard drives the list.
    pub(super) fn shows_list_focus_ring(&self, window: &Window) -> bool {
        window.last_input_was_keyboard() && self.list_focus_handle.is_focused(window)
    }

    /// One list row: the prompt's name. Its copy button shows on hover,
    /// and right-click offers the same action. The list keeps keyboard focus and marks the
    /// active row, so rows are not Tab stops.
    fn render_prompt_row(
        &self,
        index: usize,
        keyboard_active: bool,
        focus_ring: bool,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let item = self.prompts.entries().get(index)?;
        let name = self.prompt_rows.get(index)?;
        let selected = self.selected_prompt_id() == Some(&item.id);
        let unsaved = selected && self.authoring.is_dirty();
        let open_id = item.id.clone();
        let theme = cx.theme();
        let group = SharedString::from(format!("prompt-row-{index}"));
        Some(
            div()
                .id(("prompt-row", index))
                .flex()
                .flex_col()
                .w_full()
                .h(px(PROMPT_ROW_HEIGHT))
                .when(index + 1 < self.prompt_rows.len(), |this| {
                    this.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_4()
                            .right_4()
                            .h_px()
                            .bg(theme.border.opacity(0.7)),
                    )
                })
                .relative()
                .child(
                    collection_row(
                        ("prompt-row-item", index),
                        if unsaved {
                            format!("{name}, unsaved changes").into()
                        } else {
                            name.clone()
                        },
                        name.clone(),
                        selected,
                        unsaved,
                        cx,
                    )
                    .group(group.clone())
                    .when(
                        keyboard_active,
                        gpui::StatefulInteractiveElement::aria_active_descendant,
                    )
                    .when(focus_ring, |this| this.border_1().border_color(theme.ring))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.list_focus_index = Some(index);
                        this.choose_prompt(&open_id, window, cx);
                    }))
                    .child(Self::render_row_copy_button(
                        index,
                        name,
                        item.id.clone(),
                        group,
                        cx,
                    ))
                    .context_menu(Self::row_context_menu(item.id.clone(), cx)),
                ),
        )
    }

    /// A row's Copy button, shown while the row is hovered.
    fn render_row_copy_button(
        index: usize,
        name: &SharedString,
        id: PromptId,
        group: SharedString,
        cx: &Context<Self>,
    ) -> Div {
        div()
            .flex_shrink_0()
            .invisible()
            .group_hover(group, gpui::Styled::visible)
            .child(
                icon_button(
                    ("copy-prompt-row", index),
                    format!("Copy {name}"),
                    IconName::Copy,
                    cx,
                )
                .small()
                .tab_stop(false)
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.copy_prompt(&id, window, cx);
                })),
            )
    }

    /// A row's right-click menu, which offers the same Copy.
    fn row_context_menu(
        id: PromptId,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let view = cx.weak_entity();
        move |menu, _, _| {
            let view = view.clone();
            let id = id.clone();
            menu.item(
                PopupMenuItem::new("Copy prompt").on_click(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| this.copy_prompt(&id, window, cx));
                }),
            )
        }
    }

    /// The new prompt being written, as the list's selected first row: its typed name, or
    /// "New prompt" until it has one. It goes when the draft is saved or discarded.
    fn render_draft_row(&self, cx: &Context<Self>) -> Option<Div> {
        if !self.pane.is_editing() || self.authoring.baseline().is_some() {
            return None;
        }
        let typed = self.title.read(cx).value();
        let name = SharedString::from(match typed.trim() {
            "" => "New prompt".to_owned(),
            name => name.to_owned(),
        });
        let unsaved = self.authoring.is_dirty();
        let theme = cx.theme();
        Some(
            div()
                .relative()
                .flex()
                .flex_col()
                .flex_none()
                .w_full()
                .h(px(PROMPT_ROW_HEIGHT))
                .when(!self.prompt_rows.is_empty(), |this| {
                    this.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_4()
                            .right_4()
                            .h_px()
                            .bg(theme.border.opacity(0.7)),
                    )
                })
                .child(
                    collection_row(
                        "prompt-draft-row",
                        if unsaved {
                            format!("{name}, unsaved changes").into()
                        } else {
                            name.clone()
                        },
                        name,
                        true,
                        unsaved,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.stacked_pane = StackedPane::Detail;
                        this.title.read(cx).focus_handle(cx).focus(window, cx);
                        cx.notify();
                    })),
                ),
        )
    }

    /// The prompt list column: a search field over the virtualized rows. The list keeps keyboard
    /// focus as one Tab stop and moves the active row with the arrow keys, Home, and End; Enter
    /// opens it.
    fn render_list_column(&self, window: &Window, cx: &Context<Self>) -> Div {
        let prompt_count = self.prompts.entries().len();
        let list_has_focus = self.list_focus_handle.is_focused(window);
        let focus_ring = self.shows_list_focus_ring(window);
        let list_scroll = self.list_scroll.clone();
        let list_label = self.list_focus_index.and_then(|index| {
            self.prompts.entries().get(index).map(|prompt| {
                format!(
                    "Prompts, item {} of {prompt_count}, {}",
                    index + 1,
                    prompt.name
                )
            })
        });
        let searching = !self.query.read(cx).value().trim().is_empty();
        let header = search_header("prompt-search-control", &self.query, "Search prompts", cx);
        let rows = uniform_list(
            "prompt-list-rows",
            prompt_count,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range
                    .filter_map(|index| {
                        this.render_prompt_row(
                            index,
                            list_has_focus && this.list_focus_index == Some(index),
                            focus_ring && this.list_focus_index == Some(index),
                            cx,
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&list_scroll)
        .flex_1()
        .min_h_0()
        .w_full();
        list_column(self.window_drag.apply(header), cx)
            // A re-read that failed keeps the prompts listed and says so above them.
            .when(self.prompts.error().is_some(), |this| {
                this.child(refresh_failed_row(
                    "prompts-refresh-failed",
                    "prompts-refresh-retry",
                    cx.listener(|this, _, _, cx| this.retry_prompts(cx)),
                ))
            })
            .when(
                prompt_count == 0
                    && searching
                    && !self.prompts.is_loading()
                    && self.prompts.error().is_none(),
                |this| {
                    this.child(list_status(
                        "prompts-search-empty",
                        "No matching prompts",
                        cx,
                    ))
                },
            )
            .child(
                list_box(
                    "prompt-list",
                    list_label.unwrap_or_else(|| "Prompts".to_owned()),
                    &self.list_focus_handle,
                    PROMPT_LIST_CONTEXT,
                    Self::open_focused_prompt,
                    Self::move_list_focus,
                    cx,
                )
                .flex()
                .flex_col()
                .children(self.render_draft_row(cx))
                .child(rows)
                .vertical_scrollbar(&list_scroll),
            )
            .when(self.prompts.has_more(), |this| {
                this.child(load_more_footer(
                    load_more_button(
                        "load-more-prompts",
                        "Load more",
                        "prompts",
                        self.prompts.entries().len(),
                        self.prompts.total_count(),
                        self.prompts.is_loading(),
                        cx.listener(|this, _, _, cx| this.load_more_prompts(cx)),
                    ),
                    cx,
                ))
            })
    }

    /// The "⋯" menu of a saved prompt: Delete.
    fn render_more_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let busy = self.is_busy();
        toolbar_button("prompt-more-actions", cx)
            .icon(IconName::Ellipsis)
            .tooltip("More actions")
            .accessibility_label("More actions")
            .dropdown_menu(move |menu, _, _| {
                let view = view.clone();
                menu.item(PopupMenuItem::new("Delete prompt").disabled(busy).on_click(
                    move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| this.delete_prompt(window, cx));
                    },
                ))
            })
    }

    /// The editor's one toolbar row, right-aligned: Cancel and Save while there is something to
    /// save (their appearing is the unsaved signal), then Copy and, for a saved prompt, the "⋯"
    /// menu.
    fn render_editor_toolbar(&self, cx: &Context<Self>) -> Div {
        let dirty = self.authoring.is_dirty();
        let saving = self.authoring.is_saving();
        let busy = self.is_busy();
        let can_save = self.data_root.is_some() && !busy && self.authoring.can_save();
        // Only a missing name is worth explaining: written text with no name cannot be saved.
        let needs_name = !can_save
            && self.data_root.is_some()
            && !busy
            && self.title.read(cx).value().trim().is_empty()
            && !self.body.read(cx).value().is_empty();
        let save_shortcut = binding_keystroke(&SaveResource, "Kitling", cx);
        let actions = h_flex()
            .flex_none()
            .gap_1()
            .when(dirty && !saving, |this| {
                this.child(
                    app_button("cancel-prompt-changes", ButtonRole::Neutral)
                        .label("Cancel")
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_changes(window, cx);
                        })),
                )
            })
            .when(dirty || saving, |this| {
                this.child(
                    app_button("save-prompt", ButtonRole::Primary)
                        .label(if saving { "Saving" } else { "Save" })
                        .disabled(!can_save)
                        .when_some(save_shortcut, |button, keystroke| {
                            button
                                .aria_keyshortcuts(keystroke.unparse())
                                .child(Kbd::new(keystroke).appearance(false))
                        })
                        .when(needs_name, |button| {
                            button
                                .tooltip(ADD_NAME_TO_SAVE)
                                .aria_description(ADD_NAME_TO_SAVE)
                        })
                        .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                )
            })
            .child(
                if self.shows_copied() {
                    // Success green marks the completed copy; the icon change and the "Copied"
                    // name carry it without colour.
                    icon_button(
                        "copy-prompt",
                        "Copied",
                        Icon::new(IconName::Check).text_color(cx.theme().success),
                        cx,
                    )
                } else {
                    icon_button("copy-prompt", "Copy prompt", IconName::Copy, cx)
                }
                // Nothing to copy until the draft has instructions.
                .disabled(self.body.read(cx).value().trim().is_empty())
                .on_click(cx.listener(|this, _, _, cx| this.copy_open_prompt(cx))),
            )
            .when(self.authoring.baseline().is_some(), |this| {
                this.child(self.render_more_menu(cx))
            });
        self.window_drag.apply(
            div()
                .flex()
                .items_center()
                .h(px(COLLECTION_HEADER_HEIGHT))
                .px_3()
                .gap_2()
                .children(self.render_back_to_list(cx))
                .child(div().flex_1())
                .child(actions),
        )
    }

    /// The one-pane layout's way back to the list; the split layout shows both and needs none.
    fn render_back_to_list(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        (self.pane_layout == PaneLayout::Stacked).then(|| {
            back_to_list_button("back-to-prompts", "Back to prompts", cx)
                .on_click(cx.listener(|this, _, window, cx| this.show_list(window, cx)))
        })
    }

    /// The open prompt as a document: a borderless title and description over its
    /// instructions, in a centred reading column. Escape leaves it, and Tab moves on from the
    /// instructions instead of indenting them, so the keyboard is never trapped there.
    fn render_editor(&self, cx: &Context<Self>) -> Div {
        div()
            .key_context(PROMPT_EDITOR_CONTEXT)
            .on_action(cx.listener(|this, _: &CancelEditor, window, cx| {
                this.leave_editor(window, cx);
            }))
            .capture_action(|_: &IndentInline, window, cx| {
                cx.stop_propagation();
                window.focus_next(cx);
            })
            .capture_action(|_: &OutdentInline, window, cx| {
                cx.stop_propagation();
                window.focus_prev(cx);
            })
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .child(self.render_editor_toolbar(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(px(PROMPT_READER_MAX_WIDTH))
                    .self_center()
                    .px_8()
                    .pb_6()
                    .when_some(self.error.clone(), |this, error| {
                        this.child(div().pb_3().child(Alert::error("prompt-error", error)))
                    })
                    .child(
                        Input::new(&self.title)
                            .aria_label("Prompt name")
                            .appearance(false)
                            .large()
                            .px(gpui_component::Size::Medium.input_px())
                            .text_xl()
                            .font_semibold(),
                    )
                    .child(
                        Input::new(&self.description)
                            .aria_label("Prompt description")
                            .appearance(false)
                            .small()
                            .px(gpui_component::Size::Medium.input_px())
                            .text_color(cx.theme().muted_foreground),
                    )
                    .children(self.render_usage(cx))
                    .child(div().h_px().my_3().bg(cx.theme().border))
                    .child(
                        Textarea::new(&self.body)
                            .aria_label("Prompt instructions")
                            .appearance(false)
                            .flex_1()
                            .min_h(px(200.)),
                    ),
            )
    }

    /// The pane beside the list: the open prompt, its read running or failed, or nothing open.
    /// A message with nothing open (a row's copy failing, say) takes the empty state's place,
    /// since an alert beside "No prompt open" would contradict it.
    fn render_pane(&self, cx: &Context<Self>) -> AnyElement {
        let content = match &self.pane {
            PromptPane::Editing(_) => return self.render_editor(cx).into_any_element(),
            PromptPane::Loading(_) => {
                return self.with_back_header(
                    loading_panel("prompt-loading", "Loading prompt", cx).flex_1(),
                    cx,
                );
            }
            PromptPane::LoadFailed { .. } => ErrorState::new(
                "prompt-load-error",
                PROMPT_LOAD_FAILED,
                LOAD_FAILED_DESCRIPTION,
            )
            .action(
                app_button("prompt-retry", ButtonRole::Neutral)
                    .label(TRY_AGAIN)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.retry_failed_prompt(window, cx);
                    })),
            )
            .into_any_element(),
            PromptPane::Empty => self.error.clone().map_or_else(
                || {
                    EmptyState::new(
                        "prompt-pane-empty",
                        "No prompt open",
                        "Choose a prompt from the list, or start a new one.",
                    )
                    .action(
                        app_button("new-prompt-from-pane", ButtonRole::Primary)
                            .icon(IconName::Plus)
                            .label("New prompt")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_prompt(window, cx)),
                            ),
                    )
                    .into_any_element()
                },
                |error| Alert::error("prompt-error", error).into_any_element(),
            ),
        };
        let body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .p_6()
            .child(content);
        self.with_back_header(body, cx)
    }

    /// The page when the first read of the prompts failed: what failed and a retry.
    fn render_load_failed(cx: &Context<Self>) -> ErrorState {
        ErrorState::new(
            "prompts-load-error",
            PROMPTS_LOAD_FAILED,
            LOAD_FAILED_DESCRIPTION,
        )
        .action(
            app_button("prompts-retry", ButtonRole::Neutral)
                .label(TRY_AGAIN)
                .on_click(cx.listener(|this, _, _, cx| this.retry_prompts(cx))),
        )
    }

    /// `body` under the one-pane layout's back control, or alone beside the list.
    fn with_back_header(&self, body: impl IntoElement, cx: &Context<Self>) -> AnyElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(self.render_back_to_list(cx).map(|back| {
                self.window_drag.apply(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(COLLECTION_HEADER_HEIGHT))
                        .px_3()
                        .child(back),
                )
            }))
            .child(body)
            .into_any_element()
    }

    /// How to use the saved prompt open in the editor: Claude Code's command, plain words for
    /// any other harness, and, while no harness is connected, the way to connect one.
    fn render_usage(&self, cx: &Context<Self>) -> Option<Div> {
        let prompt = self.authoring.baseline()?;
        let line = |id: &'static str, text: String| {
            let text = SharedString::from(text);
            div()
                .id(id)
                .test_support()
                .role(Role::Label)
                .aria_label(text.clone())
                .child(text)
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .pt_2()
                .px(gpui_component::Size::Medium.input_px())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(line(
                    "prompt-claude-command",
                    format!("In Claude Code: {}", prompt_command(prompt.slug.as_str())),
                ))
                .child(line(
                    "prompt-plain-words",
                    format!(
                        "In other AI harnesses: {}",
                        prompt_words(prompt.name.as_str())
                    ),
                ))
                .when(self.harness_connected == Some(false), |this| {
                    this.child(
                        h_flex()
                            .gap_1()
                            .child("No AI harness is connected to Kitling yet.")
                            .child(
                                gpui_component::button::Button::new("prompt-agent-access-link")
                                    .link()
                                    .xsmall()
                                    .label("Connect one in Settings → Agent access")
                                    .on_click(
                                        cx.listener(|_, _, _, cx| Self::open_agent_access(cx)),
                                    ),
                            ),
                    )
                }),
        )
    }

    /// The whole route's empty state: the Library prerequisite or the first-prompt invitation.
    fn render_empty_library(has_library: bool, cx: &Context<Self>) -> EmptyState {
        if !has_library {
            return choose_library_empty_state(
                "prompts-empty-state",
                "prompts",
                "choose-library-for-prompts",
            );
        }
        EmptyState::new(
            "prompts-empty-state",
            "No prompts yet",
            "Save a request you make often, like a daily standup, and use it by name in the AI harnesses connected to Kitling.",
        )
        .action(
            app_button("create-first-prompt", ButtonRole::Primary)
                .icon(IconName::Plus)
                .label("New prompt")
                .on_click(cx.listener(|this, _, window, cx| this.new_prompt(window, cx))),
        )
    }
}

impl Render for PromptView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_library = self.data_root.is_some();
        let has_prompts = !self.prompts.entries().is_empty();
        let searching = !self.query.read(cx).value().trim().is_empty();
        let route = div()
            .id("prompts-route")
            .role(Role::Main)
            .aria_label("Prompts")
            .child(hidden_page_heading("prompts-page-heading", "Prompts"))
            .relative()
            .flex()
            .size_full()
            .min_w_0()
            .min_h_0();
        if !has_prompts && self.prompts.is_loading() && !searching {
            return route
                .child(toolbar_drag_band("prompts-titlebar", &self.window_drag))
                // Inset under the toolbar, as the page's content is, not against its edges.
                .child(
                    div()
                        .flex_1()
                        .px_4()
                        .pt(px(desktop_ui::tokens::WINDOW_TOOLBAR_HEIGHT))
                        .child(loading_panel("prompts-loading", "Loading prompts", cx)),
                )
                .into_any_element();
        }
        // A first read that failed is an error, never "No prompts yet". A draft open in the
        // editor keeps the page, with the failure above the list.
        if has_library
            && !has_prompts
            && !searching
            && self.prompts.error().is_some()
            && !self.pane.is_editing()
        {
            return route
                .items_center()
                .justify_center()
                .child(toolbar_drag_band("prompts-titlebar", &self.window_drag))
                .child(Self::render_load_failed(cx))
                .into_any_element();
        }
        if !has_library
            || (!has_prompts
                && !searching
                && matches!(self.pane, PromptPane::Empty | PromptPane::LoadFailed { .. }))
        {
            return route
                .items_center()
                .justify_center()
                .child(toolbar_drag_band("prompts-titlebar", &self.window_drag))
                .child(Self::render_empty_library(has_library, cx))
                .into_any_element();
        }
        if self.pane_layout == PaneLayout::Stacked {
            let detail =
                self.stacked_pane == StackedPane::Detail && !matches!(self.pane, PromptPane::Empty);
            return route
                .child(if detail {
                    self.render_pane(cx)
                } else {
                    self.render_list_column(window, cx).into_any_element()
                })
                .into_any_element();
        }
        route
            .child(
                h_resizable("prompt-panes")
                    .with_state(&self.panel_sizes)
                    .child(
                        resizable_panel()
                            .flex_none()
                            .size(px(PROMPT_LIST_WIDTH))
                            .size_range(px(PROMPT_LIST_MIN_WIDTH)..px(PROMPT_LIST_MAX_WIDTH))
                            .child(self.render_list_column(window, cx)),
                    )
                    .child(
                        resizable_panel()
                            .size_range(px(PROMPT_EDITOR_MIN_WIDTH)..gpui::Pixels::MAX)
                            .child(self.render_pane(cx)),
                    ),
            )
            .into_any_element()
    }
}
