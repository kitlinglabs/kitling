//! Rendering of the Contexts route: a resizable split of the Context list and the open Context,
//! like the Prompts page, or one of the two with a back control when the content column is too
//! narrow for both. The open Context shows its notes and files, what loading it costs, and
//! the note being edited.

use super::{
    CONTEXT_LIST_CONTEXT, ContextView, Copied, DetailFailure, FileRow, NoteRow, SAVE_CONTEXT_LEAD,
    SAVE_CONTEXT_REQUEST, load_command,
};
use crate::features::collection_route::{
    COLLECTION_HEADER_HEIGHT, ListMove, PaneLayout, StackedPane, back_to_list_button,
    choose_library_empty_state, collection_row, list_box, list_column, list_status,
    load_more_button, load_more_footer, move_list_focus, refresh_failed_row, search_header,
    toolbar_drag_band,
};
use crate::presenters::token_label;
use crate::routes::paged_query_collection::{LOAD_FAILED_DESCRIPTION, REFRESH_FAILED, TRY_AGAIN};
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, icon_button, toolbar_button,
};
use desktop_ui::primitives::empty_state::EmptyState;
use desktop_ui::primitives::error_state::ErrorState;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::hidden_heading::hidden_page_heading;
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::primitives::status::{Tone, badge, text_line};
use desktop_ui::tokens::RESOURCE_COMPACT_ROW_HEIGHT;
use domain::prompt_context::ContextFileStatus;
use gpui::{
    AnyElement, App, Context, Div, IntoElement, Render, Role, SharedString, Stateful, Window, div,
    prelude::*, px, uniform_list,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    StyledExt as _,
    alert::Alert,
    button::Button,
    h_flex,
    input::{IndentInline, OutdentInline, Textarea},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    resizable::{h_resizable, resizable_panel},
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use std::ops::Range;

const CONTEXT_ROW_HEIGHT: f32 = RESOURCE_COMPACT_ROW_HEIGHT;
const CONTEXT_LIST_WIDTH: f32 = 280.;
const CONTEXT_LIST_MIN_WIDTH: f32 = 200.;
const CONTEXT_LIST_MAX_WIDTH: f32 = 440.;
/// Wide enough for the toolbar's Copy, Copy command, and "⋯", or Dismiss and Save all.
const CONTEXT_DETAIL_MIN_WIDTH: f32 = 380.;
const CONTEXT_READER_MAX_WIDTH: f32 = 820.;
/// The notes and files lists stop growing here so the editor below keeps its room.
const CONTEXT_PARTS_MAX_HEIGHT: f32 = 300.;
/// The page's error when the first read of the Contexts failed.
const CONTEXTS_LOAD_FAILED: &str = "Couldn’t load contexts";
/// The pane's error when the chosen Context's read failed.
const CONTEXT_LOAD_FAILED: &str = "Couldn’t open this context";

impl ContextView {
    fn shows_list_focus_ring(&self, window: &Window) -> bool {
        window.last_input_was_keyboard() && self.list_focus_handle.is_focused(window)
    }

    /// One list row: the Context's title and its size. Right-click copies its load command.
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
        let tokens = self.listed_token_count(item);
        let slug = item.slug.clone();
        Some(
            div()
                .id(("context-row", index))
                .w_full()
                .h(px(CONTEXT_ROW_HEIGHT))
                .relative()
                .child(
                    collection_row(
                        ("context-row-item", index),
                        format!(
                            "{title}, ~{}{}",
                            token_label(tokens),
                            if unsaved { ", unsaved changes" } else { "" }
                        ),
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
                    .child(token_count_badge(("context-row-tokens", index), tokens, cx))
                    .context_menu(Self::row_context_menu(slug, cx)),
                ),
        )
    }

    /// A listed Context's size: for the open Context, the loaded total its header shows; for
    /// the others, their notes and files as recorded, since the loaded total needs a render.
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
            let view = view.clone();
            let slug = slug.clone();
            menu.item(
                PopupMenuItem::new("Copy load command").on_click(move |_, _, cx| {
                    let _ =
                        view.update(cx, |this, cx| this.copy_text(load_command(&slug), None, cx));
                }),
            )
        }
    }

    /// The Context list column: a search field over the virtualized rows. The list keeps keyboard
    /// focus as one Tab stop and moves the active row with the arrow keys, Home, and End; Enter
    /// opens it.
    fn render_list_column(&self, window: &Window, cx: &Context<Self>) -> Div {
        let count = self.visible.len();
        let list_has_focus = self.list_focus_handle.is_focused(window);
        let focus_ring = self.shows_list_focus_ring(window);
        let list_scroll = self.list_scroll.clone();
        let list_label = self.list_focus_index.and_then(|index| {
            self.visible_collection(index).map(|context| {
                format!("Contexts, item {} of {count}, {}", index + 1, context.title)
            })
        });
        let searching = !self.query.read(cx).value().trim().is_empty();
        let header = search_header("context-search-control", &self.query, "Search contexts", cx);
        let rows = uniform_list(
            "context-list-rows",
            count,
            cx.processor(move |this, range: Range<usize>, _, cx| {
                range
                    .filter_map(|index| {
                        this.render_context_row(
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
        .size_full();
        list_column(self.window_drag.apply(header), cx)
            // A re-read that failed keeps the Contexts listed and says so above them.
            .when(self.collections.error().is_some(), |this| {
                this.child(refresh_failed_row(
                    "contexts-refresh-failed",
                    "contexts-refresh-retry",
                    cx.listener(|this, _, _, cx| this.retry_collections(cx)),
                ))
            })
            .when(
                count == 0 && !self.collections.is_loading() && self.collections.error().is_none(),
                |this| {
                    this.child(list_status(
                        "contexts-list-empty",
                        if searching {
                            "No matching contexts"
                        } else {
                            "No contexts in this project"
                        },
                        cx,
                    ))
                },
            )
            .child(
                list_box(
                    "context-list",
                    list_label.unwrap_or_else(|| "Contexts".to_owned()),
                    &self.list_focus_handle,
                    CONTEXT_LIST_CONTEXT,
                    Self::open_focused_context,
                    Self::move_list_focus,
                    cx,
                )
                .child(rows)
                .vertical_scrollbar(&list_scroll),
            )
            .when(self.collections.has_more(), |this| {
                this.child(load_more_footer(
                    load_more_button(
                        "load-more-contexts",
                        "Load more",
                        "contexts",
                        self.collections.entries().len(),
                        self.collections.total_count(),
                        self.collections.is_loading(),
                        cx.listener(|this, _, _, cx| this.load_more_collections(cx)),
                    ),
                    cx,
                ))
            })
    }

    /// The "⋯" menu of the open Context: rename, describe, move between projects, delete.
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
        toolbar_button("context-more-actions", cx)
            .icon(IconName::Ellipsis)
            .tooltip("More actions")
            .accessibility_label("More actions")
            .dropdown_menu(move |menu, _, _| {
                let action =
                    |label: &'static str, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                        let view = view.clone();
                        PopupMenuItem::new(label)
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                let _ = view.update(cx, |this, cx| run(this, window, cx));
                            })
                    };
                let mut menu = menu
                    .item(action("Copy for other AI harnesses", |this, _, cx| {
                        this.copy_load_words(cx);
                    }))
                    .separator()
                    .item(action("Rename", |this, window, cx| {
                        this.rename_collection(window, cx);
                    }))
                    .item(action("Edit description", |this, window, cx| {
                        this.edit_description(window, cx);
                    }))
                    .separator()
                    .label("Project");
                let no_project = {
                    let view = view.clone();
                    PopupMenuItem::new("No project")
                        .checked(current.is_none())
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| this.set_project(None, window, cx));
                        })
                };
                menu = menu.item(no_project);
                for (id, name) in &projects {
                    let view = view.clone();
                    let id = id.clone();
                    menu = menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(current.as_deref() == Some(id.as_str()))
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.set_project(Some(id.clone()), window, cx);
                                });
                            }),
                    );
                }
                menu.separator()
                    .item(action("Delete context", |this, window, cx| {
                        this.delete_collection(window, cx);
                    }))
            })
    }

    /// The detail's toolbar: Copy, Copy command, and "⋯" for a saved Context.
    fn render_detail_toolbar(&self, cx: &Context<Self>) -> Div {
        let actions = h_flex().flex_none().gap_1();
        let actions = if self.detail.is_some() {
            actions
                .child(
                    if self.shows_copied(Copied::Context) {
                        icon_button(
                            "copy-context",
                            "Copied",
                            Icon::new(IconName::Check).text_color(cx.theme().success),
                            cx,
                        )
                    } else {
                        icon_button("copy-context", "Copy context", IconName::Copy, cx)
                    }
                    .tooltip("Copy the context as it loads into a session")
                    .on_click(cx.listener(|this, _, _, cx| this.copy_context(cx))),
                )
                .child(
                    // The command itself is the label, so the page says how to use the context
                    // without a click; the click copies it.
                    app_button("copy-context-command", ButtonRole::Neutral)
                        .small()
                        .label(if self.shows_copied(Copied::Command) {
                            gpui::SharedString::from("Copied")
                        } else {
                            self.detail.as_ref().map_or_else(
                                || gpui::SharedString::from("Copy command"),
                                |detail| {
                                    format!(
                                        "In Claude Code: {}",
                                        crate::routes::contexts::context_view::load_command(
                                            &detail.slug,
                                        )
                                    )
                                    .into()
                                },
                            )
                        })
                        .accessibility_label(if self.shows_copied(Copied::Command) {
                            "Copied"
                        } else {
                            "Copy command"
                        })
                        .tooltip("Copy the Claude Code command")
                        .on_click(cx.listener(|this, _, _, cx| this.copy_load_command(cx))),
                )
                .child(self.render_context_menu(cx))
        } else {
            actions
        };
        self.window_drag.apply(
            div()
                .flex()
                .items_center()
                .flex_none()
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
            back_to_list_button("back-to-contexts", "Back to contexts", cx)
                .on_click(cx.listener(|this, _, window, cx| this.show_list(window, cx)))
        })
    }

    /// The title, description, and size line of the open Context.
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
            .join(" · ");
        v_flex()
            .gap_1()
            .child(div().text_2xl().font_semibold().child(title))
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

    /// Approximate tokens of the Context as it would load: the render when current, else the
    /// notes and files as recorded.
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
            .claim_activation_keys(true)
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

    /// A file's "⋯": Mark current when it changed, Reveal in Finder, and Remove.
    fn render_file_menu(
        &self,
        id: String,
        path: String,
        status: Option<ContextFileStatus>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let view = cx.weak_entity();
        let busy = self.is_loading();
        toolbar_button(SharedString::from(format!("context-file-menu-{id}")), cx)
            .icon(IconName::Ellipsis)
            .small()
            .accessibility_label(format!("Actions for {path}"))
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                if status == Some(ContextFileStatus::Changed) {
                    let view = view.clone();
                    let id = id.clone();
                    menu = menu.item(PopupMenuItem::new("Mark current").disabled(busy).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.mark_file_current(id.clone(), window, cx);
                            });
                        },
                    ));
                }
                if status != Some(ContextFileStatus::Missing) {
                    let view = view.clone();
                    let path = path.clone();
                    menu = menu.item(PopupMenuItem::new("Reveal in Finder").on_click(
                        move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| this.reveal_file(&path, cx));
                        },
                    ));
                }
                let view = view.clone();
                let id = id.clone();
                menu.item(PopupMenuItem::new("Remove").disabled(busy).on_click(
                    move |_, window, cx| {
                        let _ =
                            view.update(cx, |this, cx| this.remove_file(id.clone(), window, cx));
                    },
                ))
            })
    }

    /// Files come from a project folder: this button chooses one, or opens a folder as a new
    /// project when the Library has none to choose.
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
                    let view = view.clone();
                    let id = id.clone();
                    menu = menu.item(PopupMenuItem::new(name.clone()).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.set_project(Some(id.clone()), window, cx);
                            });
                        },
                    ));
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

    /// The notes and files of the open Context, with their sizes and status.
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
                    .px_2()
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
                    .px_2()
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
                .capture_action(|_: &IndentInline, window, cx| {
                    cx.stop_propagation();
                    window.focus_next(cx);
                })
                .capture_action(|_: &OutdentInline, window, cx| {
                    cx.stop_propagation();
                    window.focus_prev(cx);
                })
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
                                    toolbar_button("context-note-more-actions", cx)
                                        .icon(IconName::Ellipsis)
                                        .accessibility_label("Note actions")
                                        .dropdown_menu(move |menu, _, _| {
                                            let rename = view.clone();
                                            let delete = view.clone();
                                            menu.item(
                                                PopupMenuItem::new("Rename note")
                                                    .disabled(busy || dirty)
                                                    .on_click(move |_, window, cx| {
                                                        let _ = rename.update(cx, |this, cx| {
                                                            this.rename_document(window, cx);
                                                        });
                                                    }),
                                            )
                                            .item(
                                                PopupMenuItem::new("Delete note")
                                                    .disabled(busy)
                                                    .on_click(move |_, window, cx| {
                                                        let _ = delete.update(cx, |this, cx| {
                                                            this.delete_document(window, cx);
                                                        });
                                                    }),
                                            )
                                        }),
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

    /// The pane while no Context is shown: the chosen one's read running or failed, or nothing
    /// chosen. A message with nothing chosen takes the empty state's place, since an alert
    /// beside "No context open" would contradict it.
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
            return ErrorState::new(
                "context-load-error",
                CONTEXT_LOAD_FAILED,
                LOAD_FAILED_DESCRIPTION,
            )
            .action(
                app_button("context-retry", ButtonRole::Neutral)
                    .label(TRY_AGAIN)
                    .on_click(cx.listener(|this, _, _, cx| this.retry_detail(cx))),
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

    /// The open Context in a centred reading column.
    fn render_detail(&self, cx: &Context<Self>) -> AnyElement {
        if self.detail.is_none() {
            let body = div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .p_6()
                .child(self.render_detail_placeholder(cx));
            return div()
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
                .into_any_element();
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
                    .px_8()
                    .pb_6()
                    // A re-read that failed keeps the Context shown and says so above it.
                    .when(
                        self.detail_failure == Some(DetailFailure::Refresh),
                        |this| {
                            this.child(
                                div().pb_3().child(RefreshStatus::failed(
                                    "context-refresh-failed",
                                    REFRESH_FAILED,
                                    Button::new("context-refresh-retry")
                                        .label(TRY_AGAIN)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.retry_detail(cx)),
                                        ),
                                )),
                            )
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

    /// The whole route's empty state: the Library prerequisite, or how to make a first Context.
    fn render_empty_library(has_library: bool, cx: &Context<Self>) -> Div {
        if !has_library {
            return div().child(choose_library_empty_state(
                "contexts-empty-state",
                "contexts",
                "choose-library-for-contexts",
            ));
        }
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

    /// Moves the active row and keeps it scrolled into view.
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
        let route = div()
            .id("contexts-route")
            .role(Role::Main)
            .aria_label("Contexts")
            .child(hidden_page_heading("contexts-page-heading", "Contexts"))
            .relative()
            .flex()
            .size_full()
            .min_w_0()
            .min_h_0();
        if !has_contexts && self.collections.is_loading() && !searching {
            return route
                .child(toolbar_drag_band("contexts-titlebar", &self.window_drag))
                // Inset under the toolbar, as the page's content is, not against its edges.
                .child(
                    div()
                        .flex_1()
                        .px_4()
                        .pt(px(desktop_ui::tokens::WINDOW_TOOLBAR_HEIGHT))
                        .child(loading_panel("contexts-loading", "Loading contexts", cx)),
                )
                .into_any_element();
        }
        // A first read that failed is an error, never "No contexts yet".
        if has_library && !has_contexts && !searching && self.collections.error().is_some() {
            return route
                .items_center()
                .justify_center()
                .child(toolbar_drag_band("contexts-titlebar", &self.window_drag))
                .child(
                    ErrorState::new(
                        "contexts-load-error",
                        CONTEXTS_LOAD_FAILED,
                        LOAD_FAILED_DESCRIPTION,
                    )
                    .action(
                        app_button("contexts-retry", ButtonRole::Neutral)
                            .label(TRY_AGAIN)
                            .on_click(cx.listener(|this, _, _, cx| this.retry_collections(cx))),
                    ),
                )
                .into_any_element();
        }
        if !has_library || (!has_contexts && !searching) {
            // An action's message (an import that failed, say) stays above the invitation.
            return route
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .child(toolbar_drag_band("contexts-titlebar", &self.window_drag))
                .when_some(self.error.clone(), |this, error| {
                    this.child(
                        div()
                            .max_w(px(520.))
                            .child(Alert::error("contexts-error", error)),
                    )
                })
                .child(Self::render_empty_library(has_library, cx))
                .into_any_element();
        }
        if self.pane_layout == PaneLayout::Stacked {
            let detail =
                self.stacked_pane == StackedPane::Detail && self.selected_collection_id.is_some();
            return route
                .child(if detail {
                    self.render_detail(cx)
                } else {
                    self.render_list_column(window, cx).into_any_element()
                })
                .into_any_element();
        }
        route
            .child(
                h_resizable("context-panes")
                    .with_state(&self.panel_sizes)
                    .child(
                        resizable_panel()
                            .flex_none()
                            .size(px(CONTEXT_LIST_WIDTH))
                            .size_range(px(CONTEXT_LIST_MIN_WIDTH)..px(CONTEXT_LIST_MAX_WIDTH))
                            .child(self.render_list_column(window, cx)),
                    )
                    .child(
                        resizable_panel()
                            .size_range(px(CONTEXT_DETAIL_MIN_WIDTH)..gpui::Pixels::MAX)
                            .child(self.render_detail(cx)),
                    ),
            )
            .into_any_element()
    }
}

/// A size, "17 tokens", whose accessible name and tooltip say it is approximate: "~17 tokens".
fn token_count_badge(id: impl Into<gpui::ElementId>, count: u64, cx: &App) -> impl IntoElement {
    let label: SharedString = format!("~{}", token_label(count)).into();
    div()
        .id(id)
        .test_support()
        .role(Role::Label)
        .aria_label(label.clone())
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .flex_none()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(token_label(count))
}
