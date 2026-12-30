//! Renders the inspector's version history.
//!
//! A version expands in place to show what it changed from the version before it: each changed
//! file with its +/− counts, then the unified diff, its first lines and all of them on request.
//! The detail pane draws the header, titled Version history, above it.

use crate::routes::paged_query_collection::TRY_AGAIN;
use crate::routes::resources::version_history::{
    CHANGED_FROM_CURRENT, DESCRIPTION_PATH, FILES_CHANGED_BY_UPDATE, FILES_CHANGED_FROM_BEFORE,
    FIRST_VERSION_FILES, FileChangeSummary, FocusRow, HistoryScope, LINES_CUT_SHORT, NO_CHANGES,
    NO_WAITING_UPDATE, OTHER_FORMAT, PREVIEW_DIFF_LINES, RestoreState, TRIED_ON_EARLIER,
    VERSION_DIFF_LOAD_FAILED, VERSION_DIFF_LOAD_FAILED_DESCRIPTION, VersionDiffState,
    VersionHistory, VersionHistoryEvent, VersionHistoryItem, VersionListState, VersionUse,
    WAITING_UPDATE_ROW, binary_file_line, current_attempts_summary, diff_line_text, same_text_line,
    version_accessible_name,
};
use desktop_ui::primitives::button::ClaimActivationKeys as _;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, quiet_open_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::roving_focus::RovingFocus;
use desktop_ui::primitives::status::{Tone, badge, plain_status_line};
use engine::revision_changes::{
    ChangedLine, ContentChanges, FileChanges, RevisionChanges, TextChanges,
};
use gpui::{
    App, Axis, Context, IntoElement, ListAlignment, ListState, Render, Role, SharedString, Window,
    div, list, prelude::*, px, rems,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt, alert::Alert,
    h_flex, scroll::ScrollableElement as _, spinner::Spinner, v_flex,
};
use std::rc::Rc;

const DIFF_OVERDRAW: f32 = 200.;
const ALL_CHANGES_HEIGHT: f32 = 360.;

pub(crate) const SHOW_ALL: &str = "Show all";
pub(crate) const SHOW_FEWER: &str = "Show fewer";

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

pub(crate) struct FileSummary {
    pub(crate) path: SharedString,
    pub(crate) summary: FileChangeSummary,
    pub(crate) allow: bool,
}

/// A loaded comparison: the changed files, the diff flattened into rows once, how many rows
/// show before Show all, and the scroll state of Show all's virtualized list. Wrapped lines
/// differ in height, so it uses a measured `list` rather than `uniform_list`.
pub(crate) struct DiffListing {
    files: Vec<FileSummary>,
    rows: Rc<[DiffRow]>,
    preview_rows: usize,
    first_version: bool,
    state: ListState,
}

pub(crate) struct DiffRows {
    files: Vec<FileSummary>,
    rows: Vec<DiffRow>,
    preview_rows: usize,
    first_version: bool,
}

impl DiffRows {
    pub(crate) fn build(changes: &RevisionChanges, not_allowed: &[String]) -> Self {
        let first_version = changes.revision_id.is_some() && changes.base.is_none();
        let mut files = Vec::new();
        let mut rows = Vec::new();
        if let Some(description) = &changes.description {
            let path: SharedString = DESCRIPTION_PATH.into();
            let summary = FileChangeSummary {
                words: Vec::new(),
                added: description.added,
                removed: description.removed,
            };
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
                FileChangeSummary::of(file, first_version, allow),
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
            first_version,
        }
    }
}

impl DiffRows {
    /// For a diff shown under the list of its files: a single file is named there, right above
    /// its lines, so the diff does not name it again.
    pub(crate) fn under_file_list(mut self) -> Self {
        if self.files.len() == 1 {
            self.rows.remove(0);
            self.preview_rows -= 1;
        }
        self
    }
}

fn push_file(
    files: &mut Vec<FileSummary>,
    rows: &mut Vec<DiffRow>,
    path: SharedString,
    summary: FileChangeSummary,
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

    pub(crate) const fn unchanged(&self) -> bool {
        self.files.is_empty()
    }

    pub(crate) const fn first_version(&self) -> bool {
        self.first_version
    }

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
                    .label(TRY_AGAIN)
                    .on_click(cx.listener(|this, _, _, cx| this.request_list(cx))),
            )
            .into_any_element(),
            VersionListState::Loaded(_) => self.render_list(window, cx).into_any_element(),
        };
        // Attempts list inside the Evals inspector, which scrolls; the Version history pane
        // fills the detail pane and scrolls itself.
        let published = self.scope() == HistoryScope::Published;
        v_flex()
            .id("version-history")
            .test_support()
            .role(Role::Region)
            .aria_label(if published {
                "Version history"
            } else {
                "Unpublished versions"
            })
            .track_focus(&self.focus_handle)
            .when(published, |this| this.flex_1().min_h_0())
            .w_full()
            .child(body)
    }
}

impl VersionHistory {
    fn render_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = self.shared_items();
        let rows = self.rows();
        let expanded = self.selected_index();
        let expanded_row =
            expanded.and_then(|expanded| rows.iter().position(|index| *index == expanded));
        let restore_pending = self.restore_pending();
        let roving = RovingFocus::new(
            "version-history-rows",
            Some(Axis::Vertical),
            rows.iter().map(|_| restore_pending).collect(),
            window,
            cx,
        );
        let tab_stop = roving.tab_stop(expanded_row);
        // A version on its own is plainly the current one; its accessible name still says so.
        let marks_current = rows.len() > 1 || self.shows_waiting_update();
        self.move_focus(&items, &rows, expanded_row, &roving, window, cx);
        let elements = rows
            .iter()
            .enumerate()
            .map(|(position, index)| {
                let item = &items[*index];
                let is_expanded = expanded == Some(*index);
                let revision_id = item.revision_id.clone();
                let row = gpui_base::Button::new(("version-history-row", *index))
                    .accessibility_label(version_accessible_name(item))
                    .aria_expanded(is_expanded)
                    .disabled(restore_pending)
                    .track_focus(roving.focus_handle(position))
                    .tab_stop(tab_stop == Some(position))
                    .claim_activation_keys()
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
                        (marks_current && item.is_current).then_some(*index),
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
                    .when(is_expanded, |this| expanded_frame(this, cx))
                    .child(row)
                    .when(is_expanded, |this| this.child(self.render_expanded(cx)))
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let published = self.scope() == HistoryScope::Published;
        let list = v_flex()
            .id("version-history-list")
            .role(Role::List)
            .aria_label("Versions, newest first")
            .w_full()
            // A row's chevron lines up with the pane's text; its own padding is 12px. Evals lines
            // its attempts up itself.
            .when(published, |this| {
                this.px(px(desktop_ui::tokens::PAGE_GUTTER - 12.))
            })
            .when(published, gpui::Styled::py_2)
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
            .children(elements)
            .children(self.render_attempts_bridge(&items, cx));
        if !published {
            return list.into_any_element();
        }
        v_flex()
            .id("version-history-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scrollbar()
            .child(list)
            .into_any_element()
    }

    /// "Claude tried 3 versions" with Review in Evals: unpublished attempts on the current version
    /// are reviewed in Evals, not listed among the published versions.
    fn render_attempts_bridge(
        &self,
        items: &[VersionHistoryItem],
        cx: &Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if self.scope() != HistoryScope::Published {
            return None;
        }
        let summary = current_attempts_summary(items)?;
        Some(
            h_flex()
                .id("version-history-attempts-bridge")
                .w_full()
                .flex_wrap()
                .gap_2()
                .items_center()
                .px_3()
                .py_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(summary.clone())
                .child(
                    quiet_open_button("review-attempts-in-evals", "Review in Evals", cx)
                        .accessibility_label(format!("{summary}. Review in Evals"))
                        .on_click(
                            cx.listener(|_, _, _, cx| cx.emit(VersionHistoryEvent::OpenInEvals)),
                        ),
                )
                .into_any_element(),
        )
    }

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

    fn move_focus(
        &mut self,
        items: &[VersionHistoryItem],
        rows: &[usize],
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
            FocusRow::Version(revision_id) => rows
                .iter()
                .position(|index| &items[*index].revision_id == revision_id),
        };
        if let Some(index) = index {
            let row = roving.focus_handle(index).clone();
            window.defer(cx, move |window, cx| row.focus(window, cx));
        }
    }

    fn render_expanded(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let listing = match self.diff() {
            VersionDiffState::Loaded => self.diff_listing.as_ref(),
            _ => None,
        };
        let show_all = listing.is_some_and(DiffListing::has_more);
        let usable = !self.waiting_update_open()
            && self.selected_item().is_some_and(|item| !item.is_current);
        let evaluated = self.scope() == HistoryScope::Published
            && !self.waiting_update_open()
            && self.selected_item().is_some_and(|item| item.evaluated);
        v_flex()
            .id("version-history-selection")
            .w_full()
            .gap_3()
            .px_3()
            .pb_3()
            // A version shows what it changed, as a history does. A waiting update is measured
            // from the version in use instead, so it says so, under the panel's title (level 2).
            .when(self.waiting_update_open(), |this| {
                this.child(
                    heading("version-history-expanded-heading", CHANGED_FROM_CURRENT, 3)
                        .text_sm()
                        .font_semibold(),
                )
            })
            .children(self.render_restore_notes(cx))
            .child(self.render_diff_state(cx))
            .when(evaluated, |this| {
                this.child(
                    quiet_open_button("version-history-open-in-evals", "Open in Evals", cx)
                        .self_start()
                        .on_click(
                            cx.listener(|_, _, _, cx| cx.emit(VersionHistoryEvent::OpenInEvals)),
                        ),
                )
            })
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
                    .label(TRY_AGAIN)
                    .on_click(cx.listener(|this, _, _, cx| this.retry_diff(cx))),
            )
            .into_any_element(),
            VersionDiffState::NothingWaiting => plain_status_line(
                "version-history-nothing-waiting",
                NO_WAITING_UPDATE,
                Tone::Neutral,
                cx,
            )
            .text_sm()
            .into_any_element(),
            VersionDiffState::Loaded => match self.diff_listing.as_ref() {
                None => div().into_any_element(),
                Some(listing) if listing.unchanged() => {
                    plain_status_line("version-history-no-changes", NO_CHANGES, Tone::Neutral, cx)
                        .text_sm()
                        .into_any_element()
                }
                Some(listing) => v_flex()
                    .w_full()
                    .gap_3()
                    .child(self.render_file_list(listing, cx))
                    .child(if self.shows_all_changes() {
                        render_all_changes(listing)
                    } else {
                        render_preview(listing, cx)
                    })
                    .into_any_element(),
            },
        }
    }

    fn render_file_list(&self, listing: &DiffListing, cx: &Context<Self>) -> gpui::AnyElement {
        let label = if self.waiting_update_open() {
            FILES_CHANGED_BY_UPDATE
        } else if listing.first_version() {
            FIRST_VERSION_FILES
        } else {
            FILES_CHANGED_FROM_BEFORE
        };
        v_flex()
            .id("version-history-files")
            .test_support()
            .role(Role::List)
            .aria_label(label)
            .w_full()
            .gap_1()
            .children(listing.files().iter().enumerate().map(|(index, file)| {
                h_flex()
                    .id(("version-history-file", index))
                    .test_support()
                    .role(Role::ListItem)
                    .aria_label(format!("{}, {}", file.path, file.summary.spoken()))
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
                            .when(!file.summary.words.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(file.summary.words.join(", ")),
                                )
                            })
                            .when(file.summary.added > 0, |this| {
                                this.child(
                                    div()
                                        .text_color(cx.theme().success)
                                        .child(format!("+{}", file.summary.added)),
                                )
                            })
                            .when(file.summary.removed > 0, |this| {
                                this.child(
                                    div()
                                        .text_color(cx.theme().danger)
                                        .child(format!("−{}", file.summary.removed)),
                                )
                            })
                            .when(file.allow, |this| {
                                this.child(
                                    app_button(
                                        ("version-history-allow", index),
                                        ButtonRole::Neutral,
                                    )
                                    .label(crate::routes::discover::install::install_sheet_presenters::ALLOW)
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
}

/// A version row: a leading chevron, as on every control that expands in place, then the label
/// over its date. A button sets its text solid, which cuts descenders off, so each line has its
/// own height; the chevron and the badge are centered on the label's.
fn render_row_text(
    label: &str,
    when: &str,
    current: Option<usize>,
    expanded: bool,
    cx: &App,
) -> gpui::Div {
    h_flex()
        .w_full()
        .gap_2()
        .items_start()
        .child(
            h_flex().flex_none().h_5().child(
                Icon::new(if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .xsmall()
                .text_color(cx.theme().muted_foreground),
            ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .line_height(rems(1.25))
                        .font_medium()
                        .text_color(cx.theme().foreground)
                        .child(label.to_owned()),
                )
                .when(!when.is_empty(), |this| {
                    this.child(
                        div()
                            .text_xs()
                            .line_height(rems(1.))
                            .text_color(cx.theme().muted_foreground)
                            .child(when.to_owned()),
                    )
                }),
        )
        .when_some(current, |this, index| {
            this.child(h_flex().flex_none().h_5().child(badge(
                ("version-history-current-badge", index),
                "Current",
                Tone::Neutral,
            )))
        })
}

fn expanded_frame(row: gpui::Stateful<gpui::Div>, cx: &App) -> gpui::Stateful<gpui::Div> {
    row.my_1()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary.opacity(0.5))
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

fn render_file_header(index: usize, path: &SharedString, cx: &App) -> impl IntoElement {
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
        .font_family(cx.theme().mono_font_family.clone())
        .text_sm()
        .font_medium()
        .child(path.clone())
}

/// [`render_all_changes`], as tall as its lines while they are few.
pub(crate) fn render_changes_to_fit(listing: &DiffListing, cx: &App) -> gpui::AnyElement {
    const FEW: usize = 16;
    if listing.rows.len() > FEW {
        return render_all_changes(listing);
    }
    v_flex()
        .id("version-history-all-changes")
        .test_support()
        .role(Role::Region)
        .aria_label("Changed lines")
        .w_full()
        .children(
            listing
                .rows
                .iter()
                .enumerate()
                .map(|(index, row)| render_diff_row(index, row, false, cx)),
        )
        .into_any_element()
}

pub(crate) fn render_all_changes(listing: &DiffListing) -> gpui::AnyElement {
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

fn render_diff_row(index: usize, row: &DiffRow, close: bool, cx: &App) -> gpui::AnyElement {
    match row {
        DiffRow::File { index: file, path } => {
            render_file_header(*file, path, cx).into_any_element()
        }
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

fn mono_line(cx: &App) -> gpui::Div {
    div()
        .w_full()
        .px_2()
        .font_family(cx.theme().mono_font_family.clone())
        .text_xs()
}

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
        let summaries: Vec<(&str, String, bool)> = listing
            .files()
            .iter()
            .map(|file| (file.path.as_ref(), file.summary.spoken(), file.allow))
            .collect();
        assert_eq!(
            summaries,
            [
                ("SKILL.md", "1 line added, 1 line removed".to_owned(), false),
                ("image.png", "changed".to_owned(), false),
                (
                    "scripts/check.sh",
                    "new, runs code, not allowed yet, 1 line added".to_owned(),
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
        assert_eq!(
            listing.files()[0].summary.spoken(),
            "900 lines added",
            "every file of a first version is new"
        );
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
    fn a_diff_under_its_file_list_names_its_files_only_when_there_are_several() {
        let under_list = |paths: &[&str]| {
            let files = paths
                .iter()
                .map(|path| {
                    file(
                        path,
                        FilePresence::Kept,
                        text(1, 0, vec![ChangedLine::Added("new".into())], false),
                    )
                })
                .collect();
            let rows = DiffRows::build(&changes(Some("sha256:old"), files), &[]);
            DiffListing::new(rows.under_file_list())
        };
        let one = under_list(&["SKILL.md"]);
        assert_eq!(row_texts(&one, one.preview_rows), ["+ new"]);
        assert!(!one.has_more());
        let two = under_list(&["SKILL.md", "notes.md"]);
        assert_eq!(
            row_texts(&two, two.preview_rows),
            ["[SKILL.md]", "+ new", "[notes.md]", "+ new"]
        );
        let none = under_list(&[]);
        assert!(none.unchanged());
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
