//! Renders the inspector's version history: one list of versions, newest first. An earlier
//! version expands in place to show what using it would change (each file's summary in words,
//! the first changed lines, and all of them on request) with Use this version. The detail pane
//! draws the header (back, the Resource's name, close) and the Version history label above it.

use crate::routes::resources::resource_presenters::RESOURCE_CONTENT_HORIZONTAL_PADDING_PX;
use crate::routes::resources::version_history::{
    AttemptGroup, FocusRow, HistoryRow, NO_CHANGES, OTHER_FORMAT, RestoreState, TRIED_ON_EARLIER,
    VERSION_DIFF_LOAD_FAILED, VERSION_DIFF_LOAD_FAILED_DESCRIPTION, VersionDiffState,
    VersionHistory, VersionHistoryEvent, VersionHistoryItem, VersionListState, VersionUse,
    diff_line_text, file_change_summary, version_accessible_name,
};
use desktop_app::revision_diff::{DiffLine, FileChange, FileDiff};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use gpui::{
    App, Axis, Context, IntoElement, ListAlignment, ListState, Render, Role, SharedString, Window,
    div, list, prelude::*, px,
};
use gpui_base::{RovingFocus, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Disableable as _, StyledExt, alert::Alert, h_flex,
    scroll::ScrollableElement as _, spinner::Spinner, v_flex,
};
use std::rc::Rc;

/// Changed lines the preview shows per file before "… N more changed lines".
pub(crate) const PREVIEW_LINES_PER_FILE: usize = 3;
/// Diff lines listed per file under Show all changes; the rest are summarized to keep the pane
/// responsive.
const MAX_RENDERED_DIFF_LINES: usize = 1_000;
/// Height laid out beyond the visible diff so scrolling does not pop rows in.
const DIFF_OVERDRAW: f32 = 200.;
/// The height of Show all changes, which scrolls on its own inside the list of versions.
const ALL_CHANGES_HEIGHT: f32 = 360.;

const EXPANDED_HEADING: &str = "If you use this version";
const SHOW_ALL_CHANGES: &str = "Show all changes";
const SHOW_FEWER_CHANGES: &str = "Show fewer changes";

/// One row of the full diff: a file header, one line, or the count of a file's lines past
/// [`MAX_RENDERED_DIFF_LINES`].
enum DiffRow {
    File {
        index: usize,
        path: SharedString,
        summary: String,
    },
    Line {
        /// The file the line belongs to, for its accessible name: the flat virtualized list
        /// cannot nest lines inside their file's group.
        path: SharedString,
        text: SharedString,
        kind: DiffLineKind,
        first: bool,
        last: bool,
    },
    Hidden(usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DiffLineKind {
    Added,
    Removed,
    Context,
    Skipped,
}

impl DiffLineKind {
    const fn of(line: &DiffLine) -> Self {
        match line {
            DiffLine::Added(_) => Self::Added,
            DiffLine::Removed(_) => Self::Removed,
            DiffLine::Context(_) => Self::Context,
            DiffLine::Skipped(_) => Self::Skipped,
        }
    }
}

/// One changed line of the preview.
pub(crate) struct PreviewLine {
    pub(crate) text: SharedString,
    kind: DiffLineKind,
}

/// One changed file of the preview: its path, what using the version does to it in words, its
/// first changed lines, and how many more there are.
pub(crate) struct FileSummary {
    pub(crate) path: SharedString,
    pub(crate) summary: String,
    pub(crate) preview: Vec<PreviewLine>,
    pub(crate) more: usize,
}

/// A loaded comparison: the changed files' preview, and the full diff flattened into rows once,
/// with the scroll state of its virtualized list. Wrapped lines differ in height, so it uses a
/// measured `list` rather than `uniform_list`.
pub(crate) struct DiffListing {
    files: Vec<FileSummary>,
    rows: Rc<[DiffRow]>,
    state: ListState,
}

/// A comparison's files and rows, built off the UI thread (it holds no UI state), then turned
/// into a [`DiffListing`].
pub(crate) struct DiffRows {
    files: Vec<FileSummary>,
    rows: Vec<DiffRow>,
}

impl DiffRows {
    pub(crate) fn build(files: &[FileDiff]) -> Self {
        let mut summaries = Vec::new();
        let mut rows = Vec::new();
        for file in files {
            let Some(summary) = file_change_summary(&file.change) else {
                continue;
            };
            let path: SharedString = file.relative_path.clone().into();
            let lines = match &file.change {
                FileChange::TextChanged(lines) => lines.as_slice(),
                _ => &[],
            };
            let mut changed = lines.iter().filter(|line| {
                matches!(
                    DiffLineKind::of(line),
                    DiffLineKind::Added | DiffLineKind::Removed
                )
            });
            let preview = changed
                .by_ref()
                .take(PREVIEW_LINES_PER_FILE)
                .map(|line| PreviewLine {
                    text: diff_line_text(line).into(),
                    kind: DiffLineKind::of(line),
                })
                .collect();
            rows.push(DiffRow::File {
                index: summaries.len(),
                path: path.clone(),
                summary: summary.clone(),
            });
            let hidden = lines.len().saturating_sub(MAX_RENDERED_DIFF_LINES);
            let shown = lines.len() - hidden;
            rows.extend(
                lines
                    .iter()
                    .take(shown)
                    .enumerate()
                    .map(|(line_index, line)| DiffRow::Line {
                        path: path.clone(),
                        text: diff_line_text(line).into(),
                        kind: DiffLineKind::of(line),
                        first: line_index == 0,
                        last: hidden == 0 && line_index + 1 == shown,
                    }),
            );
            if hidden > 0 {
                rows.push(DiffRow::Hidden(hidden));
            }
            summaries.push(FileSummary {
                path,
                summary,
                preview,
                more: changed.count(),
            });
        }
        Self {
            files: summaries,
            rows,
        }
    }
}

impl DiffListing {
    /// The listing of `diff`; only its scroll state is made here, on the UI thread.
    pub(crate) fn new(diff: DiffRows) -> Self {
        let state = ListState::new(diff.rows.len(), ListAlignment::Top, px(DIFF_OVERDRAW));
        Self {
            files: diff.files,
            rows: diff.rows.into(),
            state,
        }
    }

    pub(crate) fn files(&self) -> &[FileSummary] {
        &self.files
    }

    /// Whether every file matches the current version's.
    pub(crate) const fn unchanged(&self) -> bool {
        self.files.is_empty()
    }

    /// Whether the preview leaves changed lines out, so Show all changes has more to show.
    pub(crate) fn has_more(&self) -> bool {
        self.files.iter().any(|file| file.more > 0)
    }
}

impl Render for VersionHistory {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match self.list() {
            VersionListState::Idle | VersionListState::Loading => {
                render_loading("version-history-loading", "Loading versions", cx)
                    .flex_1()
                    .into_any_element()
            }
            VersionListState::Error(error) => render_error(
                "version-history-error",
                "The version history couldn’t be loaded",
                error.clone(),
                cx,
            )
            .child(
                app_button("retry-version-history", ButtonRole::Neutral)
                    .label("Try again")
                    .on_click(cx.listener(|this, _, _, cx| this.request_list(cx))),
            )
            .into_any_element(),
            VersionListState::Loaded(_) => self.render_list(window, cx).into_any_element(),
        };
        v_flex()
            .id("version-history")
            .test_support()
            .track_focus(&self.focus_handle)
            .flex_1()
            .min_h_0()
            .w_full()
            .child(body)
    }
}

impl VersionHistory {
    /// One scrolling list, newest first, with a single Tab stop: Up and Down move between the
    /// earlier versions and the attempt groups, and Enter, Space, or a click expands or
    /// collapses one. The current version has nothing to use, so it is no control. An agent's
    /// unpublished attempts sit in one shut group under the version they were tried against.
    fn render_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = self.shared_items();
        let rows = self.rows();
        let expanded = self.selected_index();
        let expanded_row = expanded.and_then(|expanded| {
            rows.iter()
                .position(|row| *row == HistoryRow::Version(expanded))
        });
        let restore_pending = self.restore_pending();
        let roving = RovingFocus::new(
            "version-history-rows",
            Some(Axis::Vertical),
            rows.iter()
                .map(|row| {
                    restore_pending
                        || matches!(row, HistoryRow::Version(index) if items[*index].is_current)
                })
                .collect(),
            window,
            cx,
        );
        let tab_stop = roving.tab_stop(expanded_row);
        self.move_focus(&items, &rows, expanded_row, &roving, window, cx);
        let elements = rows
            .iter()
            .enumerate()
            .map(|(position, row)| match row {
                HistoryRow::Attempts(group) => self
                    .render_attempt_group(position, group, &roving, tab_stop, cx)
                    .into_any_element(),
                HistoryRow::Version(index) => {
                    let item = &items[*index];
                    let is_expanded = expanded == Some(*index);
                    let row = if item.is_current {
                        render_current_row(*index, item, cx).into_any_element()
                    } else {
                        let revision_id = item.revision_id.clone();
                        gpui_base::Button::new(("version-history-row", *index))
                            .accessibility_label(version_accessible_name(item))
                            .aria_expanded(is_expanded)
                            .disabled(restore_pending)
                            .track_focus(roving.focus_handle(position))
                            .tab_stop(tab_stop == Some(position))
                            .claim_activation_keys(true)
                            .w_full()
                            .px_3()
                            .py_2()
                            .rounded_lg()
                            .border_1()
                            .border_color(cx.theme().transparent)
                            .when(!is_expanded, |this| {
                                this.hover(|style| style.bg(cx.theme().list_hover))
                            })
                            .focus_visible(|style| style.border_color(cx.theme().ring))
                            .cursor_pointer()
                            .child(render_row_text(item, Some(is_expanded), cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_version(revision_id.clone(), cx);
                            }))
                            .into_any_element()
                    };
                    v_flex()
                        .id(("version-history-item", *index))
                        .role(Role::ListItem)
                        .w_full()
                        // An attempt sits inside its group.
                        .when(item.attempt.is_some(), gpui::Styled::pl_8)
                        .when(is_expanded, |this| {
                            this.my_1()
                                .rounded_lg()
                                .border_1()
                                .border_color(cx.theme().border)
                                .bg(cx.theme().secondary.opacity(0.5))
                        })
                        .child(row)
                        .when(is_expanded, |this| this.child(self.render_expanded(cx)))
                        .into_any_element()
                }
            })
            .collect::<Vec<_>>();
        v_flex()
            .id("version-history-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .id("version-history-list")
                    .role(Role::List)
                    .aria_label("Versions, newest first")
                    .w_full()
                    .px(px(RESOURCE_CONTENT_HORIZONTAL_PADDING_PX - 12.))
                    .py_2()
                    .on_key_down(move |event, window, cx| {
                        if let Some(target) = roving.target(&event.keystroke, window) {
                            cx.stop_propagation();
                            roving.focus_handle(target).focus(window, cx);
                        }
                    })
                    .children(elements),
            )
    }

    /// One agent's attempts on the version above, as a row that opens and shuts them: "Claude
    /// tried 4 versions · best: Better on evals".
    fn render_attempt_group(
        &self,
        position: usize,
        group: &AttemptGroup,
        roving: &RovingFocus,
        tab_stop: Option<usize>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let key = group.key.clone();
        let open = group.open;
        div()
            .id(("version-history-attempts-item", position))
            .role(Role::ListItem)
            .w_full()
            .pl_4()
            .child(
                gpui_base::Button::new(("version-history-attempts", position))
                    .accessibility_label(format!("{}, not published", group.summary))
                    .aria_expanded(open)
                    .disabled(self.restore_pending())
                    .track_focus(roving.focus_handle(position))
                    .tab_stop(tab_stop == Some(position))
                    .claim_activation_keys(true)
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().transparent)
                    .hover(|style| style.bg(cx.theme().list_hover))
                    .focus_visible(|style| style.border_color(cx.theme().ring))
                    .cursor_pointer()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_3()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(group.summary.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(if open { "▾" } else { "▸" }),
                            ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_attempts(key.clone(), cx);
                    })),
            )
    }

    /// Opening moves focus from the history region onto the expanded row; after Use this
    /// version, focus goes to the used version's row, as its button is gone.
    fn move_focus(
        &mut self,
        items: &[VersionHistoryItem],
        rows: &[HistoryRow],
        expanded: Option<usize>,
        roving: &RovingFocus,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.focus_row.take() else {
            return;
        };
        let index = match &target {
            FocusRow::Expanded => expanded.filter(|_| self.focus_handle.is_focused(window)),
            FocusRow::Version(revision_id) => rows.iter().position(|row| {
                matches!(row, HistoryRow::Version(index) if &items[*index].revision_id == revision_id)
            }),
        };
        if let Some(index) = index {
            let row = roving.focus_handle(index).clone();
            window.defer(cx, move |window, cx| row.focus(window, cx));
        }
    }

    /// The expanded version: what using it would change, then Show all changes and Use this
    /// version.
    fn render_expanded(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let listing = match self.diff() {
            VersionDiffState::Loaded => self.diff_listing.as_ref(),
            _ => None,
        };
        let show_all = listing.is_some_and(DiffListing::has_more);
        v_flex()
            .id("version-history-selection")
            .w_full()
            .gap_3()
            .px_3()
            .pb_3()
            .child(
                div()
                    .id("version-history-expanded-heading")
                    .test_support()
                    .role(Role::Heading)
                    .aria_label(EXPANDED_HEADING)
                    .text_sm()
                    .font_semibold()
                    .child(EXPANDED_HEADING),
            )
            .children(self.render_restore_notes(cx))
            .child(self.render_diff_state(cx))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(if show_all {
                        let open = self.shows_all_changes();
                        app_button("version-history-show-all", ButtonRole::Neutral)
                            .label(if open {
                                SHOW_FEWER_CHANGES
                            } else {
                                SHOW_ALL_CHANGES
                            })
                            .aria_expanded(open)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_all_changes(cx)))
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .child(self.render_use_button(cx)),
            )
            .into_any_element()
    }

    fn render_use_button(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let unusable = match self.selected_item().map(|item| item.use_state) {
            Some(VersionUse::OtherFormat) => Some(OTHER_FORMAT),
            Some(VersionUse::TriedOnEarlier) => Some(TRIED_ON_EARLIER),
            Some(VersionUse::Available) | None => None,
        };
        if let Some(reason) = unusable {
            return div()
                .id("version-history-other-format")
                .test_support()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(reason)
                .into_any_element();
        }
        // In the Library, unsaved edits do not block: activating asks whether to discard them
        // first. The instruction editor blocks instead, and says why beside the button.
        if let Some(reason) = self.use_blocked() {
            return v_flex()
                .items_end()
                .gap_1()
                .child(
                    app_button("use-this-version", ButtonRole::Primary)
                        .label("Use this version")
                        .disabled(true)
                        .accessibility_label(format!("Use this version. {reason}")),
                )
                .child(
                    div()
                        .id("use-this-version-blocked")
                        .test_support()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(reason.clone()),
                )
                .into_any_element();
        }
        app_button("use-this-version", ButtonRole::Primary)
            .label("Use this version")
            .loading(self.restore_pending())
            .on_click(cx.listener(|_, _, _, cx| cx.emit(VersionHistoryEvent::UseVersion)))
            .into_any_element()
    }

    /// Why the last Use this version failed, with Reload when the head moved.
    fn render_restore_notes(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let RestoreState::Failed { message, stale } = self.restore_state() else {
            return None;
        };
        Some(
            v_flex()
                .gap_2()
                .child(Alert::error(
                    "version-history-restore-error",
                    message.clone(),
                ))
                .when(*stale, |this| {
                    this.child(
                        app_button("reload-version-history", ButtonRole::Neutral)
                            .label("Reload history")
                            .self_start()
                            .on_click(cx.listener(|this, _, _, cx| this.request_list(cx))),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_diff_state(&self, cx: &Context<Self>) -> gpui::AnyElement {
        match self.diff() {
            VersionDiffState::Idle => div().into_any_element(),
            VersionDiffState::Loading => {
                render_loading("version-history-diff-loading", "Loading changes", cx)
                    .w_full()
                    .py_3()
                    .into_any_element()
            }
            VersionDiffState::Error => {
                let selected = self.selected_item().map(|item| item.revision_id.clone());
                render_error(
                    "version-history-diff-error",
                    VERSION_DIFF_LOAD_FAILED,
                    VERSION_DIFF_LOAD_FAILED_DESCRIPTION.into(),
                    cx,
                )
                .w_full()
                .child(
                    app_button("retry-version-history-diff", ButtonRole::Neutral)
                        .label("Try again")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(selected) = selected.clone() {
                                this.select_version(selected, cx);
                            }
                        })),
                )
                .into_any_element()
            }
            VersionDiffState::Loaded => match self.diff_listing.as_ref() {
                None => div().into_any_element(),
                Some(listing) if listing.unchanged() => div()
                    .id("version-history-no-changes")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(NO_CHANGES)
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(NO_CHANGES)
                    .into_any_element(),
                Some(listing) if self.shows_all_changes() => render_all_changes(listing),
                Some(listing) => render_preview(listing, cx),
            },
        }
    }
}

/// A version's origin and date, with the Current badge or the expand mark.
fn render_row_text(item: &VersionHistoryItem, expanded: Option<bool>, cx: &App) -> gpui::Div {
    h_flex()
        .w_full()
        .gap_3()
        .items_center()
        .justify_between()
        .child(
            v_flex()
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .font_medium()
                        .text_color(cx.theme().foreground)
                        .child(item.label.clone()),
                )
                .when(!item.when.is_empty(), |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(item.when.clone()),
                    )
                }),
        )
        .map(|this| match expanded {
            Some(expanded) => this.child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(if expanded { "▾" } else { "▸" }),
            ),
            None => this,
        })
}

/// The current version: its words and a bordered Current badge, so it never relies on colour.
fn render_current_row(index: usize, item: &VersionHistoryItem, cx: &App) -> impl IntoElement {
    div()
        .id(("version-history-row", index))
        .test_support()
        .role(Role::Group)
        .aria_label(version_accessible_name(item))
        .w_full()
        .px_3()
        .py_2()
        .border_1()
        .border_color(cx.theme().transparent)
        .child(
            render_row_text(item, None, cx).child(
                div()
                    .id(("version-history-current-badge", index))
                    .test_support()
                    .role(Role::Label)
                    .aria_label("Current")
                    .flex_none()
                    .px_2()
                    .rounded_full()
                    .border_1()
                    .border_color(cx.theme().muted_foreground)
                    .text_xs()
                    .font_medium()
                    .child("Current"),
            ),
        )
}

fn render_loading(id: &'static str, label: &'static str, cx: &App) -> gpui::Stateful<gpui::Div> {
    v_flex()
        .id(id)
        .role(Role::Status)
        .aria_label(label)
        .items_center()
        .justify_center()
        .gap_3()
        .child(Spinner::new().color(cx.theme().muted_foreground))
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
}

fn render_error(
    id: &'static str,
    title: &'static str,
    message: SharedString,
    cx: &App,
) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
    v_flex()
        .id(id)
        .test_support()
        .role(Role::Alert)
        .aria_label(SharedString::from(format!("{title}. {message}")))
        .items_center()
        .justify_center()
        .gap_3()
        .m_3()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().danger.opacity(0.45))
        .bg(cx.theme().danger.opacity(0.08))
        .child(div().font_medium().child(title))
        .child(
            div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(message),
        )
}

/// Each changed file with its summary in words and its first changed lines. Preview lines are
/// numbered across files, so every one has its own element id.
fn render_preview(listing: &DiffListing, cx: &App) -> gpui::AnyElement {
    let mut line_index = 0_usize;
    v_flex()
        .id("version-history-diff")
        .test_support()
        .role(Role::Region)
        .aria_label(EXPANDED_HEADING)
        .w_full()
        .gap_2()
        .children(listing.files().iter().enumerate().map(|(index, file)| {
            let lines = file
                .preview
                .iter()
                .map(|line| {
                    let id = ("version-history-preview-line", line_index);
                    line_index += 1;
                    tinted_line(mono_line(cx), line.kind, cx)
                        .id(id)
                        .test_support()
                        .role(Role::Label)
                        .aria_label(diff_line_label(&file.path, line.kind, &line.text))
                        .child(line.text.clone())
                        .into_any_element()
                })
                .collect::<Vec<_>>();
            v_flex()
                .w_full()
                .rounded_md()
                .border_1()
                .border_color(cx.theme().border)
                .overflow_hidden()
                .pb_1()
                .child(render_file_header(
                    index,
                    &file.path,
                    &file.summary,
                    |header| header.px_2().py_1().bg(cx.theme().secondary),
                    cx,
                ))
                .children(lines)
                .when(file.more > 0, |this| {
                    this.child(
                        mono_line(cx)
                            .text_color(cx.theme().muted_foreground)
                            .child(more_changed_lines(file.more)),
                    )
                })
        }))
        .into_any_element()
}

/// "… 1 more changed line", "… 36 more changed lines".
fn more_changed_lines(more: usize) -> String {
    if more == 1 {
        "… 1 more changed line".to_owned()
    } else {
        format!("… {more} more changed lines")
    }
}

/// A file's path and what using the version does to it, named together for screen readers.
/// `frame` places it: in the preview's box, or between the full diff's files.
fn render_file_header(
    index: usize,
    path: &SharedString,
    summary: &str,
    frame: impl FnOnce(gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div>,
    cx: &App,
) -> impl IntoElement {
    frame(h_flex().id(("version-history-diff-file", index)))
        .test_support()
        .role(Role::Group)
        .aria_label(format!("{path}, {summary}"))
        .w_full()
        .justify_between()
        .gap_3()
        .text_sm()
        .child(div().min_w_0().truncate().font_medium().child(path.clone()))
        .child(
            div()
                .flex_none()
                .text_color(cx.theme().muted_foreground)
                .child(summary.to_owned()),
        )
}

/// Show all changes: every line of every changed file, in its own scrolling box.
fn render_all_changes(listing: &DiffListing) -> gpui::AnyElement {
    let rows = Rc::clone(&listing.rows);
    v_flex()
        .id("version-history-all-changes")
        .test_support()
        .role(Role::Region)
        .aria_label(EXPANDED_HEADING)
        .h(px(ALL_CHANGES_HEIGHT))
        .w_full()
        .child(
            list(listing.state.clone(), move |index, _, cx| {
                rows.get(index).map_or_else(
                    || div().into_any_element(),
                    |row| render_diff_row(index, row, cx),
                )
            })
            .size_full(),
        )
        .vertical_scrollbar(&listing.state)
        .into_any_element()
}

/// File headers keep their named group; the lines that follow sit inside the diff region.
fn render_diff_row(index: usize, row: &DiffRow, cx: &App) -> gpui::AnyElement {
    match row {
        DiffRow::File {
            index: file,
            path,
            summary,
        } => render_file_header(*file, path, summary, |header| header.pt_3().pb_1(), cx)
            .into_any_element(),
        DiffRow::Line {
            path,
            text,
            kind,
            first,
            last,
        } => tinted_line(diff_line_frame(*first, *last, cx), *kind, cx)
            .id(("version-history-diff-line", index))
            .role(Role::Label)
            .aria_label(diff_line_label(path, *kind, text))
            .child(text.clone())
            .into_any_element(),
        DiffRow::Hidden(hidden) => diff_line_frame(false, true, cx)
            .text_color(cx.theme().muted_foreground)
            .child(format!("{hidden} more lines aren’t shown."))
            .into_any_element(),
    }
}

/// A line's tint: what comes back reads as success, what goes as danger. The `+`/`−` mark and
/// the accessible name say the same in words.
fn tinted_line(line: gpui::Div, kind: DiffLineKind, cx: &App) -> gpui::Div {
    match kind {
        DiffLineKind::Added => line
            .bg(cx.theme().success.opacity(0.12))
            .text_color(cx.theme().success),
        DiffLineKind::Removed => line
            .bg(cx.theme().danger.opacity(0.12))
            .text_color(cx.theme().danger),
        DiffLineKind::Context => line.text_color(cx.theme().foreground),
        DiffLineKind::Skipped => line.text_color(cx.theme().muted_foreground),
    }
}

/// A diff line's accessible name: its file and change in words, since the `+`/`−` glyphs and
/// colors don't read aloud.
fn diff_line_label(path: &str, kind: DiffLineKind, text: &str) -> String {
    let change = match kind {
        DiffLineKind::Added => "Added",
        DiffLineKind::Removed => "Removed",
        DiffLineKind::Context => "Unchanged",
        DiffLineKind::Skipped => return format!("In {path}: {}", text.trim_start_matches("⋯ ")),
    };
    let line = text
        .strip_prefix("+ ")
        .or_else(|| text.strip_prefix("− "))
        .or_else(|| text.strip_prefix("  "))
        .unwrap_or(text);
    format!("{change} in {path}: {line}")
}

/// One monospaced line of a diff.
fn mono_line(cx: &App) -> gpui::Div {
    div()
        .w_full()
        .px_2()
        .font_family(cx.theme().mono_font_family.clone())
        .text_xs()
}

/// One line of a file's bordered line box under Show all changes; the first and last rows close
/// the box.
fn diff_line_frame(first: bool, last: bool, cx: &App) -> gpui::Div {
    mono_line(cx)
        .border_x_1()
        .border_color(cx.theme().border)
        .when(first, |this| this.border_t_1().rounded_t_md().pt_1())
        .when(last, |this| this.border_b_1().rounded_b_md().pb_1())
}

#[cfg(test)]
mod tests {
    use super::{DiffLineKind, DiffListing, DiffRows, PREVIEW_LINES_PER_FILE, diff_line_label};
    use desktop_app::revision_diff::{DiffLine, FileChange, FileDiff};

    /// The preview lists only changed files, each with its summary in words and its first few
    /// changed lines; the rest are counted, and Show all changes is offered only when some are
    /// left out.
    #[test]
    fn the_preview_shows_the_first_changed_lines_of_each_changed_file() {
        let mut lines = vec![DiffLine::Context("# Study".into())];
        lines.extend((0..5).map(|index| DiffLine::Added(format!("back {index}"))));
        lines.push(DiffLine::Removed("gone".into()));
        let listing = DiffListing::new(DiffRows::build(&[
            FileDiff {
                relative_path: "SKILL.md".into(),
                change: FileChange::TextChanged(lines),
            },
            FileDiff {
                relative_path: "notes.md".into(),
                change: FileChange::Unchanged,
            },
            FileDiff {
                relative_path: "extra.md".into(),
                change: FileChange::Added,
            },
        ]));
        let files = listing.files();
        assert_eq!(files.len(), 2, "unchanged files are left out");
        assert_eq!(files[0].path.as_ref(), "SKILL.md");
        assert_eq!(files[0].summary, "+5 added · −1 removed");
        assert_eq!(
            files[0]
                .preview
                .iter()
                .map(|line| line.text.as_ref())
                .collect::<Vec<_>>(),
            ["+ back 0", "+ back 1", "+ back 2"]
        );
        assert_eq!(files[0].preview.len(), PREVIEW_LINES_PER_FILE);
        assert_eq!(files[0].more, 3);
        assert_eq!(files[1].summary, "Added");
        assert!(listing.has_more());
        assert!(!listing.unchanged());

        let short = DiffListing::new(DiffRows::build(&[FileDiff {
            relative_path: "SKILL.md".into(),
            change: FileChange::TextChanged(vec![DiffLine::Removed("gone".into())]),
        }]));
        assert!(
            !short.has_more(),
            "nothing is left out, so there is no Show all"
        );

        let same = DiffListing::new(DiffRows::build(&[FileDiff {
            relative_path: "SKILL.md".into(),
            change: FileChange::Unchanged,
        }]));
        assert!(same.unchanged());
    }

    #[test]
    fn diff_line_labels_name_the_file_and_change_in_words() {
        assert_eq!(
            diff_line_label("SKILL.md", DiffLineKind::Added, "+ new line"),
            "Added in SKILL.md: new line"
        );
        assert_eq!(
            diff_line_label("SKILL.md", DiffLineKind::Removed, "− old line"),
            "Removed in SKILL.md: old line"
        );
        assert_eq!(
            diff_line_label("a/b.md", DiffLineKind::Context, "  same"),
            "Unchanged in a/b.md: same"
        );
        assert_eq!(
            diff_line_label("SKILL.md", DiffLineKind::Skipped, "⋯ 3 unchanged lines"),
            "In SKILL.md: 3 unchanged lines"
        );
    }
}
