//! Rendering of the Contexts route: a resizable split of the Context list and the open Context,
//! like the Prompts page, or one of the two with a back control when the content column is too
//! narrow for both. The open Context shows its notes and files, what loading it costs, and
//! the note being edited.

use super::{
    CONTEXT_LIST_CONTEXT, ContextView, Copied, DetailFailure, FileRow, NoteRow, SAVE_CONTEXT_LEAD,
    SAVE_CONTEXT_REQUEST, load_command,
};
use crate::features::collection_route::{
    COLLECTION_HEADER_HEIGHT, ListColumn, ListColumnIds, ListMove, PaneLayout, PaneWidths,
    StackedPane, centered_pane, centered_state, collection_row, first_read_loading,
    move_list_focus, pane_toolbar, render_list_column, route_root, split_or_stacked,
};
use crate::features::menu::{more_actions_button, view_item};
use crate::features::retry::{load_failed, refresh_failed};
use crate::presenters::token_label;
use crate::routes::paged_query_collection::REFRESH_FAILED;
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::ClaimActivationKeys as _;
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, icon_button, toolbar_button,
};
use desktop_ui::primitives::copy::{COPIED, copy_button};
use desktop_ui::primitives::empty_state::EmptyState;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::status::{Tone, badge, text_line};
use desktop_ui::primitives::tab_focus::tab_moves_focus;
use desktop_ui::tokens::{PAGE_GUTTER, RESOURCE_COMPACT_ROW_HEIGHT};
use domain::prompt_context::ContextFileStatus;
use gpui::{
    AnyElement, App, Context, Div, IntoElement, Render, Role, SharedString, Stateful, Window, div,
    prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    StyledExt as _,
    alert::Alert,
    h_flex,
    input::Textarea,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};

const CONTEXT_ROW_HEIGHT: f32 = RESOURCE_COMPACT_ROW_HEIGHT;
const CONTEXT_PANES: PaneWidths = PaneWidths {
    list: 280.,
    list_min: 200.,
    list_max: 440.,
    detail_min: 380.,
};
const CONTEXT_READER_MAX_WIDTH: f32 = 820.;
const CONTEXT_PARTS_MAX_HEIGHT: f32 = 300.;
const CONTEXTS_LOAD_FAILED: &str = "Couldn’t load contexts";
const CONTEXT_LOAD_FAILED: &str = "Couldn’t open this context";

impl ContextView {
    fn render_context_row(
        &self,
        index: usize,
        keyboard_active: bool,
        focus_ring: bool,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let item = self.visible_collection(index)?;
        let selected = self.selected_collection_id.as_deref() == Some(item.id.as_str());
        let unsaved = selected && self.has_unsaved_changes();
        let theme = cx.theme();
        let id = item.id.to_string();
        let title: SharedString = item.title.clone().into();
        let has_content = item.document_count > 0 || item.file_count > 0;
        let tokens = self.listed_token_count(item);
        let slug = item.slug.clone();
        let row_label = if has_content {
            format!("{title}, ~{}", token_label(tokens))
        } else {
            title.to_string()
        };
        Some(
            div()
                .id(keyed_id("context-row", id.clone()))
                .w_full()
                .h(px(CONTEXT_ROW_HEIGHT))
                .relative()
                .child(
                    collection_row(
                        keyed_id("context-row-item", id.clone()),
                        row_label,
                        title,
                        selected,
                        unsaved,
                        cx,
                    )
                    .when(
                        keyboard_active,
                        gpui::StatefulInteractiveElement::aria_active_descendant,
                    )
                    .when(focus_ring, |this| this.border_1().border_color(theme.ring))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.list_focus_index = Some(index);
                        this.open_collection(&id, window, cx);
                    }))
                    .when(has_content, |this| {
                        this.child(token_count_badge(
                            keyed_id("context-row-tokens", item.id.to_string()),
                            tokens,
                            cx,
                        ))
                    })
                    .context_menu(Self::row_context_menu(slug, cx)),
                ),
        )
    }

    fn listed_token_count(&self, item: &domain::prompt_context::ContextCollectionSummary) -> u64 {
        match &self.rendered {
            Some(rendered) if rendered.id == item.id.as_str() => rendered.token_count,
            _ => item.token_count,
        }
    }

    fn row_context_menu(
        slug: String,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let view = cx.weak_entity();
        move |menu, _, _| {
            let slug = slug.clone();
            menu.item(view_item(&view, "Copy load command", move |this, _, cx| {
                if let Some(command) = this
                    .load_client()
                    .and_then(|client| load_command(client, &slug))
                {
                    this.copy_text(command, None, cx);
                }
            }))
        }
    }

    fn render_list_column(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let count = self.visible.len();
        let list_label = self
            .list_focus_index
            .and_then(|index| {
                self.visible_collection(index).map(|context| {
                    format!("Contexts, item {} of {count}, {}", index + 1, context.title)
                })
            })
            .unwrap_or_else(|| "Contexts".to_owned());
        let searching = !self.query.read(cx).value().trim().is_empty();
        let empty_status =
            (count == 0 && !self.collections.is_loading() && self.collections.error().is_none())
                .then_some((
                    "contexts-list-empty",
                    if searching {
                        "No matching contexts"
                    } else {
                        "No contexts in this project"
                    },
                ));
        render_list_column(
            ListColumn {
                ids: ListColumnIds {
                    search: "context-search-control",
                    search_label: "Search contexts",
                    refresh_failed: "contexts-refresh-failed",
                    refresh_retry: "contexts-refresh-retry",
                    list: "context-list",
                    rows: "context-list-rows",
                    load_more: "load-more-contexts",
                    load_more_noun: "contexts",
                    key_context: CONTEXT_LIST_CONTEXT,
                },
                window_drag: &self.window_drag,
                query: &self.query,
                collection: &self.collections,
                count,
                list_label,
                focus_handle: &self.list_focus_handle,
                focus_index: self.list_focus_index,
                scroll: &self.list_scroll,
                empty_status,
                leading_row: None,
                render_row: Self::render_context_row,
                open_focused: Self::open_focused_context,
                move_focus: Self::move_list_focus,
                retry: Self::retry_collections,
                load_more: Self::load_more_collections,
            },
            window,
            cx,
        )
    }

    fn render_context_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let busy = self.is_loading();
        let current = self
            .detail
            .as_ref()
            .and_then(|detail| detail.project_id.as_ref().map(ToString::to_string));
        let projects = self
            .projects
            .iter()
            .map(|project| (project.id.clone(), project.name.clone()))
            .collect::<Vec<_>>();
        more_actions_button("context-more-actions", "More actions", cx).dropdown_menu(
            move |menu, _, _| {
                let mut menu = menu
                    .item(
                        view_item(&view, "Copy for other AI harnesses", |this, _, cx| {
                            this.copy_load_words(cx);
                        })
                        .disabled(busy),
                    )
                    .separator()
                    .item(
                        view_item(&view, "Rename", |this, window, cx| {
                            this.rename_collection(window, cx);
                        })
                        .disabled(busy),
                    )
                    .item(
                        view_item(&view, "Edit description", |this, window, cx| {
                            this.edit_description(window, cx);
                        })
                        .disabled(busy),
                    )
                    .separator()
                    .label("Project")
                    .item(
                        view_item(&view, "No project", |this, window, cx| {
                            this.set_project(None, window, cx);
                        })
                        .checked(current.is_none())
                        .disabled(busy),
                    );
                for (id, name) in &projects {
                    let id = id.clone();
                    let checked = current.as_deref() == Some(id.as_str());
                    menu = menu.item(
                        view_item(&view, name.clone(), move |this, window, cx| {
                            this.set_project(Some(id.clone()), window, cx);
                        })
                        .checked(checked)
                        .disabled(busy),
                    );
                }
                menu.separator().item(
                    view_item(&view, "Delete context", |this, window, cx| {
                        this.delete_collection(window, cx);
                    })
                    .disabled(busy),
                )
            },
        )
    }

    fn render_detail_toolbar(&self, cx: &Context<Self>) -> Div {
        let actions = h_flex().flex_none().gap_1();
        let actions = if self.detail.is_some() {
            actions
                .child(
                    copy_button(
                        "copy-context",
                        "Copy context",
                        self.shows_copied(Copied::Context),
                        cx,
                    )
                    .tooltip("Copy the context as it loads into a session")
                    .on_click(cx.listener(|this, _, _, cx| this.copy_context(cx))),
                )
                .child({
                    // The command itself is the label, so the page says how to use the context
                    // without a click; the click copies it. Accessible name includes the visible
                    // label (WCAG 2.5.3).
                    let copied = self.shows_copied(Copied::Command);
                    let client = self.load_client();
                    let command_text =
                        client
                            .zip(self.detail.as_ref())
                            .and_then(|(client, detail)| {
                                load_command(client, &detail.slug)
                                    .map(|command| format!("In {}: {command}", client.label()))
                            });
                    let visible_label: SharedString = if copied {
                        COPIED.into()
                    } else {
                        command_text
                            .clone()
                            .map_or_else(|| "Copy command".into(), SharedString::from)
                    };
                    let accessible_label: SharedString = if copied {
                        COPIED.into()
                    } else {
                        command_text.as_ref().map_or_else(
                            || "Copy command".into(),
                            |text| format!("{text}, copy command").into(),
                        )
                    };
                    app_button("copy-context-command", ButtonRole::Neutral)
                        .small()
                        .when(command_text.is_some() && !copied, |this| {
                            this.font_family(cx.theme().mono_font_family.clone())
                        })
                        .label(visible_label)
                        .accessibility_label(accessible_label)
                        .when_some(client, |this, client| {
                            this.tooltip(format!("Copy the {} command", client.label()))
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.copy_load_command(cx)))
                })
                .child(self.render_context_menu(cx))
        } else {
            actions
        };
        pane_toolbar(&self.window_drag, self.render_back_to_list(cx), actions)
    }

    fn render_back_to_list(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        (self.pane_layout == PaneLayout::Stacked).then(|| {
            icon_button(
                "back-to-contexts",
                "Back to contexts",
                IconName::ArrowLeft,
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| this.show_list(window, cx)))
        })
    }

    fn render_heading(&self, notes: &[NoteRow], files: &[FileRow], cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let (title, description) = self.detail.as_ref().map_or_else(
            || (String::new(), String::new()),
            |detail| (detail.title.clone(), detail.description.clone()),
        );
        // An empty Context loads only its wrapper: the size waits until there is content.
        let size = (!notes.is_empty() || !files.is_empty())
            .then(|| format!("~{}", token_label(self.loaded_token_count(notes, files))));
        let info = [self.project_label(), size]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ");
        v_flex()
            .gap_1()
            .child(
                heading("context-detail-title", title, 2)
                    .text_2xl()
                    .font_semibold()
                    .track_focus(&self.detail_title_focus),
            )
            .when(!description.trim().is_empty(), |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(description),
                )
            })
            .child(
                div()
                    .id("context-info-line")
                    // Named by its line; with nothing to say it is no status at all.
                    .when(!info.is_empty(), |this| {
                        this.role(Role::Status).aria_label(info.clone())
                    })
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(info),
            )
    }

    pub(super) fn loaded_token_count(&self, notes: &[NoteRow], files: &[FileRow]) -> u64 {
        if let Some(rendered) = &self.rendered {
            return rendered.token_count;
        }
        notes.iter().map(|row| row.token_count).sum::<u64>()
            + files.iter().map(|row| row.token_count).sum::<u64>()
    }

    fn render_section_header(
        title: &'static str,
        action: Option<AnyElement>,
        cx: &Context<Self>,
    ) -> Div {
        h_flex()
            .justify_between()
            .items_center()
            .mt_4()
            .mb_1()
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(cx.theme().muted_foreground)
                    .child(title),
            )
            .children(action)
    }

    pub(super) fn render_note_row(
        &self,
        row: &NoteRow,
        index: usize,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let selected = row.document_id.is_some()
            && row.document_id.as_deref() == self.selected_document_id.as_deref();
        let theme = cx.theme();
        let document_id = row.document_id.clone();
        let name = row.path.clone();
        // The row is a button, so Tab reaches it and Enter or Space opens the note.
        let open = toolbar_button(("context-note", index), cx)
            .flex_1()
            .min_w_0()
            .h(px(CONTEXT_ROW_HEIGHT))
            .justify_start()
            .accessibility_label(name.clone())
            .claim_activation_keys()
            .selected(selected)
            .when(selected, |this| this.bg(theme.list_active))
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(id) = &document_id {
                    this.select_document(id, window, cx);
                }
            }))
            .child(
                Icon::new(IconName::File)
                    .small()
                    .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .text_left()
                    .truncate()
                    .child(row.path.clone()),
            )
            .child(token_count_badge(
                ("context-note-tokens", index),
                row.token_count,
                cx,
            ));
        div()
            .id(("context-note-row", index))
            .role(Role::ListItem)
            .aria_label(name)
            .aria_selected(selected)
            .flex()
            .items_center()
            .gap_1()
            .h(px(CONTEXT_ROW_HEIGHT))
            .child(open)
    }

    fn render_file_row(&self, row: &FileRow, index: usize, cx: &Context<Self>) -> Stateful<Div> {
        let theme = cx.theme();
        let status = match row.status {
            Some(ContextFileStatus::Changed) => Some(("Changed", Tone::Warning)),
            Some(ContextFileStatus::Missing) => Some(("Missing", Tone::Error)),
            Some(ContextFileStatus::NotText) => Some(("Not text", Tone::Neutral)),
            Some(ContextFileStatus::Current) | None => None,
        };
        div()
            .id(("context-file-row", index))
            .role(Role::ListItem)
            .aria_label(
                [
                    Some(row.path.clone()),
                    status.map(|(label, _)| label.to_owned()),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(", "),
            )
            .flex()
            .items_center()
            .gap_2()
            .h(px(CONTEXT_ROW_HEIGHT))
            .px_2()
            .rounded(theme.radius)
            .hover(|style| style.bg(theme.list_hover))
            .child(
                Icon::new(IconName::FolderClosed)
                    .small()
                    .text_color(theme.muted_foreground),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .truncate()
                    .child(row.path.clone()),
            )
            .children(
                status.map(|(label, tone)| badge(("context-file-status", index), label, tone)),
            )
            .child(token_count_badge(
                ("context-file-tokens", index),
                row.token_count,
                cx,
            ))
            .children(
                row.file_id
                    .clone()
                    .map(|id| self.render_file_menu(id, row.path.clone(), row.status, cx)),
            )
    }

    fn render_file_menu(
        &self,
        id: String,
        path: String,
        status: Option<ContextFileStatus>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let view = cx.weak_entity();
        let busy = self.is_loading();
        more_actions_button(
            SharedString::from(format!("context-file-menu-{id}")),
            format!("Actions for {path}"),
            cx,
        )
        .small()
        .dropdown_menu(move |menu, _, _| {
            let mut menu = menu;
            if status == Some(ContextFileStatus::Changed) {
                let id = id.clone();
                menu = menu.item(
                    view_item(&view, "Mark current", move |this, window, cx| {
                        this.mark_file_current(id.clone(), window, cx);
                    })
                    .disabled(busy),
                );
            }
            if status != Some(ContextFileStatus::Missing) {
                let path = path.clone();
                menu = menu.item(view_item(&view, "Reveal in Finder", move |this, _, cx| {
                    this.reveal_file(&path, cx);
                }));
            }
            let id = id.clone();
            menu.item(
                view_item(&view, "Remove", move |this, window, cx| {
                    this.remove_file(id.clone(), window, cx);
                })
                .disabled(busy),
            )
        })
    }

    fn render_choose_project(&self, cx: &Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        let projects = self
            .projects
            .iter()
            .map(|project| (project.id.clone(), project.name.clone()))
            .collect::<Vec<_>>();
        app_button("choose-context-project", ButtonRole::Neutral)
            .small()
            .label("Choose project")
            .disabled(self.is_loading())
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                for (id, name) in &projects {
                    let id = id.clone();
                    menu = menu.item(view_item(&view, name.clone(), move |this, window, cx| {
                        this.set_project(Some(id.clone()), window, cx);
                    }));
                }
                if !projects.is_empty() {
                    menu = menu.separator();
                }
                menu.item(
                    PopupMenuItem::new(crate::shell::project_menu::ADD_PROJECT_LABEL).on_click(
                        |_, window, cx| {
                            window
                                .dispatch_action(Box::new(crate::actions::ChooseProjectFolder), cx);
                        },
                    ),
                )
            })
            .into_any_element()
    }

    fn render_parts(
        &self,
        notes: &[NoteRow],
        files: &[FileRow],
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let has_project = self.project_root().is_some();
        let add_note = self.detail.is_some().then(|| {
            app_button("add-context-note", ButtonRole::Neutral)
                .small()
                .icon(IconName::Plus)
                .label("Note")
                .disabled(self.is_loading())
                .on_click(cx.listener(|this, _, window, cx| this.create_document(window, cx)))
                .into_any_element()
        });
        let add_files = self.detail.is_some().then(|| {
            if has_project {
                app_button("add-context-files", ButtonRole::Neutral)
                    .small()
                    .icon(IconName::Plus)
                    .label("Add files")
                    .disabled(self.is_loading())
                    .on_click(cx.listener(|this, _, window, cx| this.add_files(window, cx)))
                    .into_any_element()
            } else {
                self.render_choose_project(cx)
            }
        });
        let theme = cx.theme();
        div()
            .id("context-parts")
            .flex()
            .flex_col()
            .flex_none()
            .max_h(px(CONTEXT_PARTS_MAX_HEIGHT))
            .overflow_y_scroll()
            .child(Self::render_section_header("Notes", add_note, cx))
            .child(
                div()
                    .id("context-notes")
                    .role(Role::List)
                    .aria_label("Notes")
                    .flex()
                    .flex_col()
                    .children(
                        notes
                            .iter()
                            .enumerate()
                            .map(|(index, row)| self.render_note_row(row, index, cx)),
                    ),
            )
            .when(notes.is_empty(), |this| {
                this.child(
                    text_line(
                        "context-notes-empty",
                        "No notes yet. Add what a session needs to know: the goal, rules, and mistakes to avoid.",
                    )
                    .text_sm()
                    .text_color(theme.muted_foreground),
                )
            })
            .child(Self::render_section_header("Files", add_files, cx))
            .child(
                div()
                    .id("context-files")
                    .role(Role::List)
                    .aria_label("Files")
                    .flex()
                    .flex_col()
                    .children(
                        files
                            .iter()
                            .enumerate()
                            .map(|(index, row)| self.render_file_row(row, index, cx)),
                    ),
            )
            .when(files.is_empty(), |this| {
                this.child(
                    text_line(
                        "context-files-empty",
                        if has_project {
                            "No files. Files you add are read fresh every time the context loads."
                        } else {
                            "Files come from a project folder. Choose a project to add them."
                        },
                    )
                    .text_sm()
                    .text_color(theme.muted_foreground),
                )
            })
    }

    /// The note in the editor: its name, Discard and Save while edited, and "⋯". Tab and
    /// Shift-Tab move focus on from the note instead of indenting it, as in the Prompt editor,
    /// so the keyboard is never trapped there.
    fn render_note_editor(&self, cx: &Context<Self>) -> Option<Div> {
        let document = self.authoring.baseline()?;
        let name = document.relative_path.to_string();
        let dirty = self.authoring.is_dirty();
        let saving = self.authoring.is_saving();
        let theme = cx.theme();
        let view = cx.weak_entity();
        let busy = self.is_loading() || saving;
        Some(
            v_flex()
                .map(tab_moves_focus)
                .flex_1()
                .min_h_0()
                .mt_4()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .h(px(COLLECTION_HEADER_HEIGHT))
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(div().text_sm().font_semibold().truncate().child(name))
                        .child(
                            h_flex()
                                .gap_1()
                                .when(dirty && !saving, |this| {
                                    this.child(
                                        app_button("discard-context-note", ButtonRole::Neutral)
                                            .label("Discard")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.discard_note_changes(window, cx);
                                            })),
                                    )
                                })
                                .when(dirty || saving, |this| {
                                    this.child(
                                        app_button("save-context-document", ButtonRole::Primary)
                                            .label(if saving { "Saving" } else { "Save" })
                                            .disabled(saving || !dirty)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.save_document(window, cx);
                                            })),
                                    )
                                })
                                .child(
                                    more_actions_button(
                                        "context-note-more-actions",
                                        "Note actions",
                                        cx,
                                    )
                                    .dropdown_menu(
                                        move |menu, _, _| {
                                            menu.item(
                                                view_item(
                                                    &view,
                                                    "Rename note",
                                                    |this, window, cx| {
                                                        this.rename_document(window, cx);
                                                    },
                                                )
                                                .disabled(busy || dirty),
                                            )
                                            .item(
                                                view_item(
                                                    &view,
                                                    "Delete note",
                                                    |this, window, cx| {
                                                        this.delete_document(window, cx);
                                                    },
                                                )
                                                .disabled(busy),
                                            )
                                        },
                                    ),
                                ),
                        ),
                )
                .child(
                    Textarea::new(&self.document_body)
                        .aria_label("Note")
                        .appearance(false)
                        .disabled(busy)
                        .flex_1()
                        .min_h(px(200.)),
                ),
        )
    }

    fn render_detail_placeholder(&self, cx: &Context<Self>) -> AnyElement {
        if self.selected_collection_id.is_none() {
            return self.error.clone().map_or_else(
                || {
                    EmptyState::new(
                        "context-pane-empty",
                        "No context open",
                        "Choose a context from the list.",
                    )
                    .into_any_element()
                },
                |error| Alert::error("context-error", error).into_any_element(),
            );
        }
        if self.detail_failure == Some(DetailFailure::Load) {
            return load_failed(
                "context-load-error",
                CONTEXT_LOAD_FAILED,
                "context-retry",
                cx.listener(|this, _, _, cx| this.retry_detail(cx)),
            )
            .into_any_element();
        }
        v_flex()
            .items_center()
            .gap_3()
            .when_some(self.error.clone(), |this, error| {
                this.child(Alert::error("context-error", error))
            })
            .child(loading_panel("context-loading", "Loading context", cx))
            .into_any_element()
    }

    fn render_detail(&self, cx: &Context<Self>) -> AnyElement {
        if self.detail.is_none() {
            return centered_pane(
                &self.window_drag,
                self.render_back_to_list(cx),
                self.render_detail_placeholder(cx),
            );
        }
        // Built when the open Context changed: the heading and the lists read the same rows.
        let notes = self.note_rows();
        let files = self.file_rows();
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .child(self.render_detail_toolbar(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .max_w(px(CONTEXT_READER_MAX_WIDTH))
                    .self_center()
                    .px(px(PAGE_GUTTER))
                    .pb_6()
                    // A re-read that failed keeps the Context shown and says so above it.
                    .when(
                        self.detail_failure == Some(DetailFailure::Refresh),
                        |this| {
                            this.child(div().pb_3().child(refresh_failed(
                                "context-refresh-failed",
                                REFRESH_FAILED,
                                "context-refresh-retry",
                                cx.listener(|this, _, _, cx| this.retry_detail(cx)),
                            )))
                        },
                    )
                    .when_some(self.error.clone(), |this, error| {
                        this.child(div().pb_3().child(Alert::error("context-error", error)))
                    })
                    .child(self.render_heading(notes, files, cx))
                    .child(self.render_parts(notes, files, cx))
                    .children(self.render_note_editor(cx)),
            )
            .into_any_element()
    }

    fn render_empty_library(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        v_flex()
            .items_center()
            .gap_4()
            .max_w(px(520.))
            .child(
                EmptyState::new(
                    "contexts-empty-state",
                    "No contexts yet",
                    "Save the background a task needs, like a project’s rules and files, and load it into any AI session.",
                )
                .action(
                    h_flex()
                        .gap_2()
                        .child(
                            app_button("import-first-context", ButtonRole::Primary)
                                .label("Import folder")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.import_folder(window, cx);
                                })),
                        )
                        .child(
                            app_button("create-first-context", ButtonRole::Neutral)
                                .icon(IconName::Plus)
                                .label("New context")
                                .track_focus(&self.empty_action_focus)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.create_collection(window, cx);
                                })),
                        ),
                ),
            )
            .child(
                h_flex()
                    .id("save-context-hint")
                    .test_support()
                    .role(Role::Note)
                    .aria_label(format!("{SAVE_CONTEXT_LEAD} {SAVE_CONTEXT_REQUEST}"))
                    .gap_2()
                    .items_center()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(SAVE_CONTEXT_LEAD)
                    // Words to say, not code to type: quoted in the body font.
                    .child(
                        div()
                            .text_color(theme.foreground)
                            .child(format!("“{SAVE_CONTEXT_REQUEST}”")),
                    )
                    .child(
                        icon_button(
                            "copy-save-context-request",
                            "Copy the request",
                            IconName::Copy,
                            cx,
                        )
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.copy_text(SAVE_CONTEXT_REQUEST.to_owned(), None, cx);
                        })),
                    ),
            )
    }

    fn move_list_focus(&mut self, movement: ListMove, cx: &mut Context<Self>) {
        let count = self.visible.len();
        move_list_focus(
            &mut self.list_focus_index,
            &self.list_scroll,
            movement,
            count,
            cx,
        );
    }

    fn open_focused_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self
            .list_focus_index
            .and_then(|index| self.visible_collection(index))
            .map(|context| context.id.to_string())
        else {
            cx.propagate();
            return;
        };
        self.open_collection(&id, window, cx);
    }
}

impl Render for ContextView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_library = self.data_root.is_some();
        let has_contexts = !self.collections.entries().is_empty();
        let searching = !self.query.read(cx).value().trim().is_empty();
        let route = route_root("contexts-route", "contexts-page-heading", "Contexts");
        if !has_contexts && self.collections.is_loading() && !searching && self.detail.is_none() {
            return first_read_loading(
                route,
                "contexts-titlebar",
                &self.window_drag,
                "contexts-loading",
                "Loading contexts",
                cx,
            );
        }
        // A first read that failed is an error, never "No contexts yet".
        if has_library && !has_contexts && !searching && self.collections.error().is_some() {
            return centered_state(
                route,
                "contexts-titlebar",
                &self.window_drag,
                None,
                load_failed(
                    "contexts-load-error",
                    CONTEXTS_LOAD_FAILED,
                    "contexts-retry",
                    cx.listener(|this, _, _, cx| this.retry_collections(cx)),
                ),
            );
        }
        if !has_library || (!has_contexts && !searching && self.detail.is_none()) {
            // An action's message (an import that failed, say) stays above the invitation.
            let banner = self.error.clone().map(|error| {
                div()
                    .max_w(px(520.))
                    .child(Alert::error("contexts-error", error))
                    .into_any_element()
            });
            return centered_state(
                route,
                "contexts-titlebar",
                &self.window_drag,
                banner,
                self.render_empty_library(cx),
            );
        }
        let show_detail =
            self.stacked_pane == StackedPane::Detail && self.selected_collection_id.is_some();
        split_or_stacked(
            route,
            self.pane_layout,
            show_detail,
            "context-panes",
            &self.panel_sizes,
            CONTEXT_PANES,
            || self.render_list_column(window, cx),
            || self.render_detail(cx),
        )
    }
}

fn token_count_badge(id: impl Into<gpui::ElementId>, count: u64, cx: &App) -> impl IntoElement {
    let label: SharedString = format!("~{}", token_label(count)).into();
    let tooltip_label = label.clone();
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(label.clone())
        .tooltip(move |window, cx| Tooltip::new(tooltip_label.clone()).build(window, cx))
        .flex_none()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(label)
}
