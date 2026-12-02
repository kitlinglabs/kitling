//! Renders the inspector's version history: one list of versions, newest first. A version
//! expands in place to show what it changed from the version before it (L5 in
//! `design/library-control/wireframes.html`): each changed file with its +/− counts, then the
//! unified diff, its first lines and all of them on request; an earlier version also offers Use
//! this version. The detail pane draws the header (back, the Resource's name, close) and the
//! Version history label above it.

use crate::routes::resources::resource_presenters::RESOURCE_CONTENT_HORIZONTAL_PADDING_PX;
use crate::routes::resources::version_history::{
    AttemptGroup, CHANGED_FROM_BEFORE, CHANGED_FROM_CURRENT, DESCRIPTION_PATH, FIRST_VERSION_FILES,
    FocusRow, HistoryRow, LINES_CUT_SHORT, NO_CHANGES, NO_WAITING_UPDATE, OTHER_FORMAT,
    PREVIEW_DIFF_LINES, RestoreState, TRIED_ON_EARLIER, VERSION_DIFF_LOAD_FAILED,
    VERSION_DIFF_LOAD_FAILED_DESCRIPTION, VersionDiffState, VersionHistory, VersionHistoryEvent,
    VersionHistoryItem, VersionListState, VersionUse, WAITING_UPDATE_ROW, binary_file_line,
    diff_line_text, file_change_summary, same_text_line, version_accessible_name,
};
use desktop_ui::primitives::button::ClaimActivationKeys as _;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::roving_focus::RovingFocus;
use engine::revision_changes::{
    ChangedLine, ContentChanges, FileChanges, RevisionChanges, TextChanges,
};
use gpui::{
    App, Axis, Context, IntoElement, ListAlignment, ListState, Render, Role, SharedString, Window,
    div, list, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, StyledExt, alert::Alert, h_flex,
    scroll::ScrollableElement as _, spinner::Spinner, v_flex,
};
use std::rc::Rc;

/// Height laid out beyond the visible diff so scrolling does not pop rows in.
const DIFF_OVERDRAW: f32 = 200.;
/// The height of Show all, which scrolls on its own inside the list of versions.
const ALL_CHANGES_HEIGHT: f32 = 360.;

pub(crate) const SHOW_ALL: &str = "Show all";
pub(crate) const SHOW_FEWER: &str = "Show fewer";

/// One row of the diff: a file header, one line, or a note in words (a binary file, a file that
/// only became a program, lines cut short).
enum DiffRow {
    File {
        index: usize,
        path: SharedString,
    },
    Line {
        /// Its accessible name, naming its file and change in words ([`diff_line_label`]),
        /// made once when the rows are built: the flat virtualized list cannot nest lines
        /// inside their file's group.
        label: SharedString,
        text: SharedString,
        kind: DiffLineKind,
        first: bool,
        last: bool,
    },
    Note {
        text: SharedString,
        first: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DiffLineKind {
    Added,
    Removed,
    Context,
    Skipped,
}

impl DiffLineKind {
    const fn of(line: &ChangedLine) -> Self {
        match line {
            ChangedLine::Added(_) => Self::Added,
            ChangedLine::Removed(_) => Self::Removed,
            ChangedLine::Unchanged(_) => Self::Context,
            ChangedLine::Skipped(_) => Self::Skipped,
        }
    }
}

/// One changed file in the list above the diff: its path, what the version did to it in words,
/// and whether Allow stands beside it (its permissions are not allowed yet).
pub(crate) struct FileSummary {
    pub(crate) path: SharedString,
    pub(crate) summary: String,
    pub(crate) allow: bool,
}

/// A loaded comparison: the changed files, the diff flattened into rows once, how many rows
/// show before Show all, and the scroll state of Show all's virtualized list. Wrapped lines
/// differ in height, so it uses a measured `list` rather than `uniform_list`.
pub(crate) struct DiffListing {
    files: Vec<FileSummary>,
    rows: Rc<[DiffRow]>,
    preview_rows: usize,
    /// The version is a first version, compared with nothing: every file is new.
    first_version: bool,
    state: ListState,
}

/// A comparison's files and rows, built off the UI thread (it holds no UI state), then turned
/// into a [`DiffListing`].
pub(crate) struct DiffRows {
    files: Vec<FileSummary>,
    rows: Vec<DiffRow>,
    preview_rows: usize,
    first_version: bool,
}

impl DiffRows {
    /// The rows of `changes`, the description first. `not_allowed` are the paths whose
    /// permissions are declined, which say so and offer Allow.
    pub(crate) fn build(changes: &RevisionChanges, not_allowed: &[String]) -> Self {
        let mut files = Vec::new();
        let mut rows = Vec::new();
        if let Some(description) = &changes.description {
            let path: SharedString = DESCRIPTION_PATH.into();
            let summary = format!("+{} −{}", description.added, description.removed);
            push_file(&mut files, &mut rows, path, summary, false);
            push_lines(&mut rows, DESCRIPTION_PATH, description);
        }
        for file in &changes.files {
            let allow = not_allowed.contains(&file.path);
            let path: SharedString = file.path.clone().into();
            push_file(
                &mut files,
                &mut rows,
                path,
                file_change_summary(file, allow),
                allow,
            );
            push_file_body(&mut rows, file);
        }
        // Lines count toward the preview; headers and notes ride along with them.
        let mut lines = 0;
        let preview_rows = rows
            .iter()
            .position(|row| {
                if matches!(row, DiffRow::Line { .. }) {
                    lines += 1;
                }
                lines > PREVIEW_DIFF_LINES
            })
            .unwrap_or(rows.len());
        Self {
            files,
            rows,
            preview_rows,
            first_version: changes.revision_id.is_some() && changes.base.is_none(),
        }
    }
}

fn push_file(
    files: &mut Vec<FileSummary>,
    rows: &mut Vec<DiffRow>,
    path: SharedString,
    summary: String,
    allow: bool,
) {
    rows.push(DiffRow::File {
        index: files.len(),
        path: path.clone(),
    });
    files.push(FileSummary {
        path,
        summary,
        allow,
    });
}

/// What shows under a file's header: its lines, or a note for a binary file or a file whose
/// bytes are the same and only became, or stopped being, a program.
fn push_file_body(rows: &mut Vec<DiffRow>, file: &FileChanges) {
    match &file.content {
        ContentChanges::Text(text) => push_lines(rows, &file.path, text),
        ContentChanges::Binary => rows.push(DiffRow::Note {
            text: binary_file_line(&file.path, file.presence).into(),
            first: true,
        }),
        ContentChanges::Same => rows.push(DiffRow::Note {
            text: same_text_line(file.executable_change).into(),
            first: true,
        }),
    }
}

fn push_lines(rows: &mut Vec<DiffRow>, path: &str, text: &TextChanges) {
    let count = text.lines.len();
    rows.extend(text.lines.iter().enumerate().map(|(index, line)| {
        let kind = DiffLineKind::of(line);
        let shown = diff_line_text(line);
        DiffRow::Line {
            label: diff_line_label(path, kind, &shown).into(),
            text: shown.into(),
            kind,
            first: index == 0,
            last: !text.truncated && index + 1 == count,
        }
    }));
    if text.truncated {
        rows.push(DiffRow::Note {
            text: LINES_CUT_SHORT.into(),
            first: count == 0,
        });
    }
}

impl DiffListing {
    /// The listing of `diff`; only its scroll state is made here, on the UI thread.
    pub(crate) fn new(diff: DiffRows) -> Self {
        let state = ListState::new(diff.rows.len(), ListAlignment::Top, px(DIFF_OVERDRAW));
        Self {
            files: diff.files,
            rows: diff.rows.into(),
            preview_rows: diff.preview_rows,
            first_version: diff.first_version,
            state,
        }
    }

    pub(crate) fn files(&self) -> &[FileSummary] {
        &self.files
    }

    /// Whether nothing changed.
    pub(crate) const fn unchanged(&self) -> bool {
        self.files.is_empty()
    }

    /// Whether the version is a first version, compared with nothing.
    pub(crate) const fn first_version(&self) -> bool {
        self.first_version
    }

    /// Whether the first lines leave some out, so Show all has more to show.
    pub(crate) fn has_more(&self) -> bool {
        self.preview_rows < self.rows.len()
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
    /// versions and the attempt groups, and Enter, Space, or a click expands or collapses one.
    /// An agent's unpublished attempts sit in one shut group under the version they were tried
    /// against. Opened from See changes on a waiting update, its row leads the list.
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
            rows.iter().map(|_| restore_pending).collect(),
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
                    let revision_id = item.revision_id.clone();
                    let row = gpui_base::Button::new(("version-history-row", *index))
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
                        .child(render_row_text(
                            &item.label,
                            &item.when,
                            item.is_current.then_some(*index),
                            is_expanded,
                            cx,
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_version(revision_id.clone(), cx);
                        }));
                    v_flex()
                        .id(("version-history-item", *index))
                        .role(Role::ListItem)
                        .w_full()
                        // An attempt sits inside its group.
                        .when(item.attempt.is_some(), gpui::Styled::pl_8)
                        .when(is_expanded, |this| expanded_frame(this, cx))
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
                    .children(
                        self.shows_waiting_update()
                            .then(|| self.render_waiting_row(cx)),
                    )
                    .children(elements),
            )
    }

    /// The waiting update's row, above the current version: it is not a version until it
    /// applies, so it opens to what it would change and has nothing to use.
    fn render_waiting_row(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let open = self.waiting_update_open();
        v_flex()
            .id("version-history-waiting-item")
            .role(Role::ListItem)
            .w_full()
            .when(open, |this| expanded_frame(this, cx))
            .child(
                gpui_base::Button::new("version-history-waiting-row")
                    .accessibility_label(WAITING_UPDATE_ROW)
                    .aria_expanded(open)
                    .disabled(self.restore_pending())
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().transparent)
                    .when(!open, |this| {
                        this.hover(|style| style.bg(cx.theme().list_hover))
                    })
                    .focus_visible(|style| style.border_color(cx.theme().ring))
                    .cursor_pointer()
                    .child(render_row_text(WAITING_UPDATE_ROW, "", None, open, cx))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_waiting_update(cx))),
            )
            .when(open, |this| this.child(self.render_expanded(cx)))
            .into_any_element()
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
        let usable = !self.waiting_update_open()
            && self.selected_item().is_some_and(|item| !item.is_current);
        let heading = self.expanded_heading();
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
                    .aria_label(heading)
                    .text_sm()
                    .font_semibold()
                    .child(heading),
            )
            .children(self.render_restore_notes(cx))
            .child(self.render_diff_state(cx))
            .when(show_all || usable, |this| {
                this.child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(if show_all {
                            let open = self.shows_all_changes();
                            app_button("version-history-show-all", ButtonRole::Neutral)
                                .label(if open { SHOW_FEWER } else { SHOW_ALL })
                                .aria_expanded(open)
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_all_changes(cx)))
                                .into_any_element()
                        } else {
                            div().into_any_element()
                        })
                        .when(usable, |this| this.child(self.render_use_button(cx))),
                )
            })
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
            VersionDiffState::Error => render_error(
                "version-history-diff-error",
                VERSION_DIFF_LOAD_FAILED,
                VERSION_DIFF_LOAD_FAILED_DESCRIPTION.into(),
                cx,
            )
            .w_full()
            .child(
                app_button("retry-version-history-diff", ButtonRole::Neutral)
                    .label("Try again")
                    .on_click(cx.listener(|this, _, _, cx| this.retry_diff(cx))),
            )
            .into_any_element(),
            VersionDiffState::NothingWaiting => {
                muted_status("version-history-nothing-waiting", NO_WAITING_UPDATE, cx)
            }
            VersionDiffState::Loaded => match self.diff_listing.as_ref() {
                None => div().into_any_element(),
                Some(listing) if listing.unchanged() => {
                    muted_status("version-history-no-changes", NO_CHANGES, cx)
                }
                Some(listing) => v_flex()
                    .w_full()
                    .gap_3()
                    .child(Self::render_file_list(listing, cx))
                    .child(if self.shows_all_changes() {
                        render_all_changes(listing)
                    } else {
                        render_preview(listing, cx)
                    })
                    .into_any_element(),
            },
        }
    }

    /// The changed files, each with what the version did to it in words, and Allow beside a
    /// file whose permissions are not allowed yet.
    fn render_file_list(listing: &DiffListing, cx: &Context<Self>) -> gpui::AnyElement {
        v_flex()
            .id("version-history-files")
            .test_support()
            .role(Role::List)
            .aria_label("Changed files")
            .w_full()
            .gap_1()
            .children(listing.files().iter().enumerate().map(|(index, file)| {
                h_flex()
                    .id(("version-history-file", index))
                    .test_support()
                    .role(Role::ListItem)
                    .aria_label(format!("{}, {}", file.path, file.summary))
                    .w_full()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .text_sm()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(file.path.clone()),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(file.summary.clone()),
                            )
                            .when(file.allow, |this| {
                                this.child(
                                    app_button(
                                        ("version-history-allow", index),
                                        ButtonRole::Neutral,
                                    )
                                    .label(crate::routes::library::install_sheet_presenters::ALLOW)
                                    .xsmall()
                                    .on_click(cx.listener(
                                        |_, _, _, cx| {
                                            cx.emit(VersionHistoryEvent::AllowPermissions);
                                        },
                                    )),
                                )
                            }),
                    )
            }))
            .into_any_element()
    }

    /// The expanded row's heading: what it is compared with.
    const fn expanded_heading(&self) -> &'static str {
        if self.waiting_update_open() {
            return CHANGED_FROM_CURRENT;
        }
        match (self.diff(), self.diff_listing.as_ref()) {
            (VersionDiffState::Loaded, Some(listing)) if listing.first_version() => {
                FIRST_VERSION_FILES
            }
            _ => CHANGED_FROM_BEFORE,
        }
    }
}

/// A row's words and date, the Current badge on the current version (words, not colour), and
/// the expand mark.
fn render_row_text(
    label: &str,
    when: &str,
    current: Option<usize>,
    expanded: bool,
    cx: &App,
) -> gpui::Div {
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
                        .child(label.to_owned()),
                )
                .when(!when.is_empty(), |this| {
                    this.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(when.to_owned()),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_none()
                .gap_2()
                .items_center()
                .when_some(current, |this, index| {
                    this.child(
                        div()
                            .id(("version-history-current-badge", index))
                            .test_support()
                            .role(Role::Label)
                            .aria_label("Current")
                            .px_2()
                            .rounded_full()
                            .border_1()
                            .border_color(cx.theme().muted_foreground)
                            .text_xs()
                            .font_medium()
                            .child("Current"),
                    )
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(if expanded { "▾" } else { "▸" }),
                ),
        )
}

/// The box around an expanded row and what it shows.
fn expanded_frame(row: gpui::Stateful<gpui::Div>, cx: &App) -> gpui::Stateful<gpui::Div> {
    row.my_1()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary.opacity(0.5))
}

/// One muted line in words, announced as a status.
fn muted_status(id: &'static str, text: &'static str, cx: &App) -> gpui::AnyElement {
    div()
        .id(id)
        .test_support()
        .role(Role::Status)
        .aria_label(text)
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text)
        .into_any_element()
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

/// The diff's first lines (up to [`PREVIEW_DIFF_LINES`]), laid out in place; Show all lists the
/// rest. The last line shown closes its file's box.
fn render_preview(listing: &DiffListing, cx: &App) -> gpui::AnyElement {
    let shown = listing.preview_rows;
    v_flex()
        .id("version-history-diff")
        .test_support()
        .role(Role::Region)
        .aria_label("Changed lines")
        .w_full()
        .children(
            listing.rows[..shown]
                .iter()
                .enumerate()
                .map(|(index, row)| render_diff_row(index, row, index + 1 == shown, cx)),
        )
        .into_any_element()
}

/// The path that heads a file's lines in the diff; the file list above says what changed.
fn render_file_header(index: usize, path: &SharedString) -> impl IntoElement {
    div()
        .id(("version-history-diff-file", index))
        .test_support()
        .role(Role::Group)
        .aria_label(path.clone())
        .w_full()
        .min_w_0()
        .truncate()
        .pt_3()
        .pb_1()
        .text_sm()
        .font_medium()
        .child(path.clone())
}

/// Show all: every listed line of every changed file, in its own scrolling box.
fn render_all_changes(listing: &DiffListing) -> gpui::AnyElement {
    let rows = Rc::clone(&listing.rows);
    v_flex()
        .id("version-history-all-changes")
        .test_support()
        .role(Role::Region)
        .aria_label("Changed lines")
        .h(px(ALL_CHANGES_HEIGHT))
        .w_full()
        .child(
            list(listing.state.clone(), move |index, _, cx| {
                rows.get(index).map_or_else(
                    || div().into_any_element(),
                    |row| render_diff_row(index, row, false, cx),
                )
            })
            .size_full(),
        )
        .vertical_scrollbar(&listing.state)
        .into_any_element()
}

/// File headers keep their named group; the lines that follow sit inside the diff region.
/// `close` ends a file's box early: the preview stops there.
fn render_diff_row(index: usize, row: &DiffRow, close: bool, cx: &App) -> gpui::AnyElement {
    match row {
        DiffRow::File { index: file, path } => render_file_header(*file, path).into_any_element(),
        DiffRow::Line {
            label,
            text,
            kind,
            first,
            last,
        } => tinted_line(diff_line_frame(*first, *last || close, cx), *kind, cx)
            .id(("version-history-diff-line", index))
            .test_support()
            .role(Role::Label)
            .aria_label(label.clone())
            .child(text.clone())
            .into_any_element(),
        DiffRow::Note { text, first } => diff_line_frame(*first, true, cx)
            .id(("version-history-diff-note", index))
            .role(Role::Label)
            .aria_label(text.clone())
            .text_color(cx.theme().muted_foreground)
            .child(text.clone())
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
    use super::{DiffLineKind, DiffListing, DiffRow, DiffRows, diff_line_label};
    use domain::identifiers::{ResourceId, RevisionId};
    use engine::revision_changes::{
        ChangedLine, ContentChanges, ExecutableChange, FileChanges, FilePresence, RevisionChanges,
        TextChanges,
    };

    fn file(path: &str, presence: FilePresence, content: ContentChanges) -> FileChanges {
        FileChanges {
            path: path.to_owned(),
            presence,
            executable: false,
            executable_change: ExecutableChange::Unchanged,
            runs_code: false,
            content,
        }
    }

    fn text(
        added: usize,
        removed: usize,
        lines: Vec<ChangedLine>,
        truncated: bool,
    ) -> ContentChanges {
        ContentChanges::Text(TextChanges {
            added,
            removed,
            lines,
            truncated,
        })
    }

    fn changes(base: Option<&str>, files: Vec<FileChanges>) -> RevisionChanges {
        let id = |id: &str| RevisionId::try_new(id).unwrap_or_else(|error| panic!("{error}"));
        RevisionChanges {
            resource_id: ResourceId::try_new("review").unwrap_or_else(|error| panic!("{error}")),
            revision_id: Some(id("sha256:new")),
            base: base.map(id),
            description: None,
            files,
        }
    }

    fn row_texts(listing: &DiffListing, rows: usize) -> Vec<String> {
        listing.rows[..rows]
            .iter()
            .map(|row| match row {
                DiffRow::File { path, .. } => format!("[{path}]"),
                DiffRow::Line { text, .. } | DiffRow::Note { text, .. } => text.to_string(),
            })
            .collect()
    }

    /// The open version lists each changed file with its +/− counts in words, a new script
    /// that runs code, Allow on a file whose permissions wait, and a binary file as changed;
    /// the diff under it marks every line with + or −.
    #[test]
    fn the_open_version_lists_its_files_then_their_lines() {
        let mut script = file(
            "scripts/check.sh",
            FilePresence::Added,
            text(1, 0, vec![ChangedLine::Added("make check".into())], false),
        );
        script.runs_code = true;
        let listing = DiffListing::new(DiffRows::build(
            &changes(
                Some("sha256:old"),
                vec![
                    file(
                        "SKILL.md",
                        FilePresence::Kept,
                        text(
                            1,
                            1,
                            vec![
                                ChangedLine::Unchanged("# Review".into()),
                                ChangedLine::Removed("Check errors.".into()),
                                ChangedLine::Added("Check errors and concurrency.".into()),
                                ChangedLine::Skipped(4),
                            ],
                            false,
                        ),
                    ),
                    file("image.png", FilePresence::Kept, ContentChanges::Binary),
                    script,
                ],
            ),
            &["scripts/check.sh".to_owned()],
        ));
        let summaries: Vec<(&str, &str, bool)> = listing
            .files()
            .iter()
            .map(|file| (file.path.as_ref(), file.summary.as_str(), file.allow))
            .collect();
        assert_eq!(
            summaries,
            [
                ("SKILL.md", "+1 −1", false),
                ("image.png", "changed", false),
                (
                    "scripts/check.sh",
                    "new · runs code · not allowed yet",
                    true
                ),
            ]
        );
        assert!(!listing.has_more());
        assert!(!listing.first_version());
        assert_eq!(
            row_texts(&listing, listing.rows.len()),
            [
                "[SKILL.md]",
                "  # Review",
                "− Check errors.",
                "+ Check errors and concurrency.",
                "⋯ 4 unchanged lines",
                "[image.png]",
                "image.png changed",
                "[scripts/check.sh]",
                "+ make check",
            ]
        );
    }

    /// Past 200 lines the rest waits for Show all, and a file the comparison cut short says
    /// so; a first version is compared with nothing.
    #[test]
    fn long_changes_show_their_first_200_lines_then_show_all() {
        let lines: Vec<ChangedLine> = (0..300)
            .map(|line| ChangedLine::Added(format!("line {line}")))
            .collect();
        let listing = DiffListing::new(DiffRows::build(
            &changes(
                None,
                vec![file(
                    "SKILL.md",
                    FilePresence::Added,
                    text(900, 0, lines, true),
                )],
            ),
            &[],
        ));
        assert_eq!(listing.files()[0].summary, "new");
        assert!(listing.first_version());
        assert!(listing.has_more());
        assert_eq!(listing.preview_rows, 201, "the header and 200 lines");
        assert_eq!(
            row_texts(&listing, listing.rows.len())
                .last()
                .map(String::as_str),
            Some(crate::routes::resources::version_history::LINES_CUT_SHORT)
        );

        let same = DiffListing::new(DiffRows::build(
            &changes(Some("sha256:old"), Vec::new()),
            &[],
        ));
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
