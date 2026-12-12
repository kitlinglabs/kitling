//! Rendering of the Prompts route: a resizable split of the prompt list and the open prompt,
//! laid out like a native notes app, or one of the two with a back control when the content
//! column is too narrow for both. Creating a prompt is the window toolbar's compose action.

use super::{PROMPT_EDITOR_CONTEXT, PROMPT_LIST_CONTEXT, PromptPane, PromptView, prompt_words};
use crate::actions::{CancelEditor, SaveResource};
use crate::features::collection_route::{
    ListColumn, ListColumnIds, PaneLayout, PaneWidths, StackedPane, centered_pane, centered_state,
    collection_row, first_read_loading, pane_toolbar, render_list_column, route_root,
    split_or_stacked, with_back_header,
};
use crate::features::menu::{more_actions_button, view_item};
use crate::features::retry::load_failed;
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::{
    ButtonRole, binding_keystroke, button as app_button, icon_button, quiet_open_button,
};
use desktop_ui::primitives::copy::copy_button;
use desktop_ui::primitives::empty_state::EmptyState;
use desktop_ui::primitives::error_state::ErrorState;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::status::text_line;
use desktop_ui::primitives::tab_focus::tab_moves_focus;
use desktop_ui::tokens::{PAGE_GUTTER, RESOURCE_COMPACT_ROW_HEIGHT};
use domain::identifiers::PromptId;
use gpui::{
    AnyElement, Context, Div, Focusable as _, IntoElement, Render, Role, SharedString, Stateful,
    Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _,
    alert::Alert,
    h_flex,
    input::{Input, Textarea},
    kbd::Kbd,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu},
};

const PROMPT_ROW_HEIGHT: f32 = RESOURCE_COMPACT_ROW_HEIGHT;
const PROMPT_PANES: PaneWidths = PaneWidths {
    list: 280.,
    list_min: 200.,
    list_max: 440.,
    detail_min: 360.,
};
const ADD_NAME_TO_SAVE: &str = "Add a name to save";
const PROMPT_READER_MAX_WIDTH: f32 = 760.;
const PROMPTS_LOAD_FAILED: &str = "Couldn’t load prompts";
const PROMPT_LOAD_FAILED: &str = "Couldn’t open this prompt";

impl PromptView {
    #[cfg(test)]
    pub(super) fn shows_list_focus_ring(&self, window: &Window) -> bool {
        crate::features::collection_route::list_focus_ring(&self.list_focus_handle, window)
    }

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
        let key = item.id.to_string();
        let group = SharedString::from(format!("prompt-row-{key}"));
        Some(
            div()
                .id(keyed_id("prompt-row", key.clone()))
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
                        keyed_id("prompt-row-item", key.clone()),
                        name.clone(),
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
                        key,
                        name,
                        item.id.clone(),
                        group,
                        cx,
                    ))
                    .context_menu(Self::row_context_menu(item.id.clone(), cx)),
                ),
        )
    }

    fn render_row_copy_button(
        key: String,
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
                    keyed_id("copy-prompt-row", key),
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

    fn row_context_menu(
        id: PromptId,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let view = cx.weak_entity();
        move |menu, _, _| {
            let id = id.clone();
            menu.item(view_item(&view, "Copy prompt", move |this, window, cx| {
                this.copy_prompt(&id, window, cx);
            }))
        }
    }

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
                    collection_row("prompt-draft-row", name.clone(), name, true, unsaved, cx)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.stacked_pane = StackedPane::Detail;
                            this.title.read(cx).focus_handle(cx).focus(window, cx);
                            cx.notify();
                        })),
                ),
        )
    }

    fn render_list_column(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let prompt_count = self.prompts.entries().len();
        let list_label = self
            .list_focus_index
            .and_then(|index| {
                self.prompts.entries().get(index).map(|prompt| {
                    format!(
                        "Prompts, item {} of {prompt_count}, {}",
                        index + 1,
                        prompt.name
                    )
                })
            })
            .unwrap_or_else(|| "Prompts".to_owned());
        let searching = !self.query.read(cx).value().trim().is_empty();
        let empty_status = (prompt_count == 0
            && searching
            && !self.prompts.is_loading()
            && self.prompts.error().is_none())
        .then_some(("prompts-search-empty", "No matching prompts"));
        render_list_column(
            ListColumn {
                ids: ListColumnIds {
                    search: "prompt-search-control",
                    search_label: "Search prompts",
                    refresh_failed: "prompts-refresh-failed",
                    refresh_retry: "prompts-refresh-retry",
                    list: "prompt-list",
                    rows: "prompt-list-rows",
                    load_more: "load-more-prompts",
                    load_more_noun: "prompts",
                    key_context: PROMPT_LIST_CONTEXT,
                },
                window_drag: &self.window_drag,
                query: &self.query,
                collection: &self.prompts,
                count: prompt_count,
                list_label,
                focus_handle: &self.list_focus_handle,
                focus_index: self.list_focus_index,
                scroll: &self.list_scroll,
                empty_status,
                leading_row: self.render_draft_row(cx).map(IntoElement::into_any_element),
                render_row: Self::render_prompt_row,
                open_focused: Self::open_focused_prompt,
                move_focus: Self::move_list_focus,
                retry: Self::retry_prompts,
                load_more: Self::load_more_prompts,
            },
            window,
            cx,
        )
    }

    fn render_more_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let busy = self.is_busy();
        more_actions_button("prompt-more-actions", "More actions", cx).dropdown_menu(
            move |menu, _, _| {
                menu.item(
                    view_item(&view, "Delete prompt", |this, window, cx| {
                        this.delete_prompt(window, cx);
                    })
                    .disabled(busy),
                )
            },
        )
    }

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
        let os = cx.platform_info().os;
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
                                .aria_keyshortcuts(keystroke.unparse(os))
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
                copy_button("copy-prompt", "Copy prompt", self.shows_copied(), cx)
                    // Nothing to copy until the draft has instructions.
                    .disabled(self.body.read(cx).value().trim().is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.copy_open_prompt(cx))),
            )
            .when(self.authoring.baseline().is_some(), |this| {
                this.child(self.render_more_menu(cx))
            });
        pane_toolbar(&self.window_drag, self.render_back_to_list(cx), actions)
    }

    fn render_back_to_list(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        (self.pane_layout == PaneLayout::Stacked).then(|| {
            icon_button(
                "back-to-prompts",
                "Back to prompts",
                IconName::ArrowLeft,
                cx,
            )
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
            .map(tab_moves_focus)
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
                    // The fields pad their own text, so together they reach the gutter.
                    .px(px(PAGE_GUTTER) - gpui_component::Size::Medium.input_px())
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
                    .child(
                        div()
                            .h_px()
                            .my_3()
                            .mx(gpui_component::Size::Medium.input_px())
                            .bg(cx.theme().border),
                    )
                    .child(
                        Textarea::new(&self.body)
                            .aria_label("Prompt instructions")
                            .appearance(false)
                            .flex_1()
                            .min_h(px(200.)),
                    ),
            )
    }

    fn render_pane(&self, cx: &Context<Self>) -> AnyElement {
        let content = match &self.pane {
            PromptPane::Editing(_) => return self.render_editor(cx).into_any_element(),
            PromptPane::Loading(_) => {
                return with_back_header(
                    &self.window_drag,
                    self.render_back_to_list(cx),
                    loading_panel("prompt-loading", "Loading prompt", cx).flex_1(),
                );
            }
            PromptPane::LoadFailed { .. } => load_failed(
                "prompt-load-error",
                PROMPT_LOAD_FAILED,
                "prompt-retry",
                cx.listener(|this, _, window, cx| {
                    this.retry_failed_prompt(window, cx);
                }),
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
        centered_pane(&self.window_drag, self.render_back_to_list(cx), content)
    }

    fn render_load_failed(cx: &Context<Self>) -> ErrorState {
        load_failed(
            "prompts-load-error",
            PROMPTS_LOAD_FAILED,
            "prompts-retry",
            cx.listener(|this, _, _, cx| this.retry_prompts(cx)),
        )
    }

    fn render_usage(&self, cx: &Context<Self>) -> Option<Div> {
        let prompt = self.authoring.baseline()?;
        let mono = cx.theme().mono_font_family.clone();
        let commands = self.prompt_clients.iter().filter_map(|client| {
            let command = client.prompt_command(prompt.slug.as_str())?;
            let prefix = format!("In {}: ", client.label());
            let label: SharedString = format!("{prefix}{command}").into();
            Some(
                h_flex()
                    .id(SharedString::from(format!(
                        "prompt-command-{}",
                        client.harness().wire_value()
                    )))
                    .test_support()
                    .role(Role::Label)
                    .aria_label(label)
                    .child(prefix)
                    .child(div().font_family(mono.clone()).child(command)),
            )
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .pt_2()
                .px(gpui_component::Size::Medium.input_px())
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .children(commands)
                .child(text_line(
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
                                quiet_open_button(
                                    "prompt-agent-access-link",
                                    "Connect one in Agent access",
                                    cx,
                                )
                                .xsmall()
                                .on_click(cx.listener(|_, _, _, cx| Self::open_agent_access(cx))),
                            ),
                    )
                }),
        )
    }

    fn render_empty_library(&self, cx: &Context<Self>) -> EmptyState {
        EmptyState::new(
            "prompts-empty-state",
            "No prompts yet",
            "Save a request you make often, like a daily standup, and use it by name in the AI harnesses connected to Kitling.",
        )
        .action(
            app_button("create-first-prompt", ButtonRole::Primary)
                .icon(IconName::Plus)
                .label("New prompt")
                .track_focus(&self.empty_action_focus)
                .on_click(cx.listener(|this, _, window, cx| this.new_prompt(window, cx))),
        )
    }
}

impl Render for PromptView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_library = self.data_root.is_some();
        let has_prompts = !self.prompts.entries().is_empty();
        let searching = !self.query.read(cx).value().trim().is_empty();
        let route = route_root("prompts-route", "prompts-page-heading", "Prompts");
        if !has_prompts && self.prompts.is_loading() && !searching && !self.pane.is_editing() {
            return first_read_loading(
                route,
                "prompts-titlebar",
                &self.window_drag,
                "prompts-loading",
                "Loading prompts",
                cx,
            );
        }
        // A first read that failed is an error, never "No prompts yet". A draft open in the
        // editor keeps the page, with the failure above the list.
        if has_library
            && !has_prompts
            && !searching
            && self.prompts.error().is_some()
            && !self.pane.is_editing()
        {
            return centered_state(
                route,
                "prompts-titlebar",
                &self.window_drag,
                None,
                Self::render_load_failed(cx),
            );
        }
        if !has_library
            || (!has_prompts
                && !searching
                && matches!(self.pane, PromptPane::Empty | PromptPane::LoadFailed { .. }))
        {
            return centered_state(
                route,
                "prompts-titlebar",
                &self.window_drag,
                None,
                self.render_empty_library(cx),
            );
        }
        let show_detail =
            self.stacked_pane == StackedPane::Detail && !matches!(self.pane, PromptPane::Empty);
        split_or_stacked(
            route,
            self.pane_layout,
            show_detail,
            "prompt-panes",
            &self.panel_sizes,
            PROMPT_PANES,
            || self.render_list_column(window, cx),
            || self.render_pane(cx),
        )
    }
}
