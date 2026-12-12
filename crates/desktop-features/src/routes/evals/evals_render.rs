//! Lays out the Evals page: the list of skills grouped by whether they need the person, and the
//! inspector for the selected skill. Everything it draws is already in words in the page model
//! ([`super::evals_presenters::EvalsPage`]); rendering formats nothing.

use super::evals_presenters::{
    self as copy, Callout, CalloutAction, EvalRow, EvalsPage, FailureGroup, FooterLine,
    HarnessGrid, Inspector, QueuedLine, ReasonGroup, RowGroup, SheetAction, StatusKind,
    StoppedStrip, Tests, TryColumn, TryModel,
};
use super::evals_view::{EVALS_CONTEXT, EvalsView, TRY_VIEWER_CONTEXT};
use super::run_strip::{self, RunningStrip};
use crate::actions::{
    CloseTry, NextTry, OpenTry, PreviousTry, RunEvals, SelectNextResource, SelectPreviousResource,
    StopEvals,
};
use crate::features::retry::{load_failed, refresh_failed};
use crate::routes::paged_query_collection::REFRESH_FAILED;
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, disclosure_button, icon_button, toolbar_button,
};
use desktop_ui::primitives::empty_state::EmptyState;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::hidden_heading::hidden_page_heading;
use desktop_ui::primitives::list_row::list_row_selection;
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{Tone, busy_line, muted_line, status_line, text_line};
use desktop_ui::tokens;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, FontWeight, IntoElement, Render, Role, SharedString, Window, div,
    prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName,
    alert::Alert,
    h_flex,
    popover::Popover,
    progress::Progress,
    scroll::ScrollableElement as _,
    tab::{Tab, TabBar},
    v_flex, v_virtual_list,
};
use gpui_component::{Selectable as _, Sizable as _};

const LIST_WIDTH: f32 = 320.;
const HOW_WIDTH: f32 = 340.;
const LONG_REASON: usize = 160;
const CASE_ROW_HEIGHT: f32 = 32.;
const ROW_HEIGHT: f32 = 52.;
const INSPECTOR_MAX_WIDTH: f32 = 680.;
const GRID_CELL_WIDTH: f32 = 96.;
const PICKER_WIDTH: f32 = 400.;
const PICKER_LIST_MAX_HEIGHT: f32 = 320.;
const PICKER_PAGE_LIST_MAX_HEIGHT: f32 = 480.;

use super::evals_render_parts::{
    GROUP_HEADING_HEIGHT, ListEntry, TileSize, disclosure, harness_name, kind_status_line,
    pass_icon, pause_mark, picker, render_step, row_run_status, score_tile, section,
    small_harness_icon, stat_item, stat_value, status_icon, strip_line, tag,
};
pub(super) use super::evals_render_parts::{ListLayout, automatic_runs};

impl EvalsView {
    fn render_row(row: &EvalRow, selected: bool, cx: &Context<Self>) -> AnyElement {
        let key = row.resource_id.as_str();
        // The run's own row says how long is left; the count lives in the strip. Not a live
        // region: a screen reader hears the run's start and end there, never each trial.
        let status = row.running.as_ref().map_or_else(
            || {
                kind_status_line(
                    keyed_id("evals-row-status", key.to_owned()),
                    row.status.clone(),
                    row.kind,
                    cx,
                )
            },
            |(mark, running)| {
                row_run_status(
                    keyed_id("evals-row-status", key.to_owned()),
                    *mark,
                    running.clone(),
                    cx,
                )
            },
        );
        let resource_id = row.resource_id.clone();
        list_row_selection(
            keyed_id("evals-row", key.to_owned()),
            row.label.clone(),
            selected,
            cx,
        )
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex()
        .items_center()
        .gap_3()
        .px(px(tokens::PAGE_GUTTER))
        .on_click(cx.listener(move |this, _, window, cx| {
            window.focus(&this.focus, cx);
            this.select(resource_id.clone(), cx);
        }))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(row.name.clone()),
                )
                .child(status),
        )
        .children(row.tile.as_ref().map(|tile| {
            score_tile(
                keyed_id("evals-row-score", key.to_owned()),
                tile,
                TileSize::Row,
                cx,
            )
        }))
        .into_any_element()
    }

    /// A group's heading in the list, the group's named node: the flat virtual list can't nest
    /// the rows inside it.
    fn render_group_heading(group: &RowGroup, cx: &Context<Self>) -> AnyElement {
        div()
            .id(group.group.id())
            .test_support()
            .role(Role::Group)
            .aria_label(group.group.label())
            .h(px(GROUP_HEADING_HEIGHT))
            .px(px(tokens::PAGE_GUTTER))
            .pt_3()
            .pb_1()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(cx.theme().muted_foreground)
            .child(group.title.clone())
            .into_any_element()
    }

    fn render_list_entries(&self, range: Range<usize>, cx: &Context<Self>) -> Vec<AnyElement> {
        let Some(page) = self.page.clone() else {
            return Vec::new();
        };
        let selected = page.selected();
        self.list
            .entries
            .get(range)
            .unwrap_or_default()
            .iter()
            .map(|entry| match *entry {
                ListEntry::Heading(group) => Self::render_group_heading(&page.groups[group], cx),
                ListEntry::Row(group, row) => {
                    let row = &page.groups[group].rows[row];
                    Self::render_row(row, selected == Some(&row.resource_id), cx)
                }
            })
            .collect()
    }

    fn render_add_eval(&self, page: &EvalsPage, cx: &Context<Self>) -> Option<AnyElement> {
        if page.picker.is_empty() {
            return None;
        }
        let state = self.picker.clone()?;
        let rows = std::rc::Rc::clone(&page.picker);
        let view = cx.weak_entity();
        let toggled = view.clone();
        let focused = state.clone();
        Some(
            Popover::new("evals-add-eval-picker")
                .open(self.picker_open)
                .on_open_change(move |open, window, cx| {
                    let _ = toggled.update(cx, |view, cx| view.set_picker_open(*open, cx));
                    // Opened, the search takes the keys: type to narrow, arrows and Return to
                    // choose.
                    if *open {
                        gpui::Focusable::focus_handle(focused.read(cx), cx).focus(window, cx);
                    }
                })
                .trigger(
                    app_button("evals-add-eval", ButtonRole::Neutral)
                        .label(copy::ADD_EVAL)
                        .icon(IconName::Plus),
                )
                .content(move |_, _, cx| {
                    v_flex()
                        .id("evals-picker-popover")
                        .test_support()
                        .role(Role::Group)
                        .aria_label(copy::PICKER_LABEL)
                        .w(px(PICKER_WIDTH))
                        .gap_2()
                        .child(picker(
                            "evals-picker",
                            &rows,
                            &state,
                            px(PICKER_LIST_MAX_HEIGHT),
                            false,
                            &view,
                        ))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(copy::PICKER_NOTE),
                        )
                })
                .into_any_element(),
        )
    }

    fn render_list_header(&self, page: &EvalsPage, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex().child(
            h_flex()
                .px(px(tokens::PAGE_GUTTER))
                .gap_2()
                .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
                .flex_none()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(theme.border)
                .child(
                    heading("evals-title", copy::PAGE_TITLE, 1).font_weight(FontWeight::SEMIBOLD),
                )
                .children(self.render_add_eval(page, cx)),
        )
    }

    fn render_list(&self, page: &EvalsPage, cx: &Context<Self>) -> AnyElement {
        // Only the entries in view are built: a Library of hundreds of skills draws a screenful.
        let rows = v_virtual_list(
            cx.entity(),
            "evals-list-rows",
            Rc::clone(&self.list.sizes),
            |view, range, _, cx| view.render_list_entries(range, cx),
        )
        .track_scroll(&self.list_scroll);
        v_flex()
            .id("evals-list-pane")
            .w(px(LIST_WIDTH))
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(self.render_list_header(page, cx))
            .child(
                div()
                    .id("evals-list")
                    .test_support()
                    .role(Role::ListBox)
                    .aria_label(copy::LIST_LABEL)
                    .flex_1()
                    .min_h_0()
                    .child(rows),
            )
            .into_any_element()
    }

    fn render_toolbar(
        &self,
        inspector: &Inspector,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let running_here = self
            .current_run(cx)
            .filter(|run| run.resource_id == inspector.resource_id);
        let action = match running_here {
            Some(run) => app_button("evals-stop", ButtonRole::Neutral)
                .label(copy::STOP)
                .icon(IconName::CircleX)
                .disabled(run.stopping)
                .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                .into_any_element(),
            // Nothing to run until cases are added: Add eval takes Run eval's place.
            None if inspector.sheet_action == Some(SheetAction::Add) => {
                Self::sheet_button(inspector, ButtonRole::Primary, cx)
            }
            None if !inspector.has_tests => div().into_any_element(),
            None => self.render_run_action(inspector.stopped.is_none(), cx),
        };
        h_flex()
            .id("evals-toolbar")
            .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
            .flex_none()
            .px(px(tokens::PAGE_GUTTER))
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                heading("evals-skill-name", inspector.name.clone(), 2)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .when(inspector.sheet_action == Some(SheetAction::Edit), |this| {
                this.child(Self::sheet_button(inspector, ButtonRole::Neutral, cx))
            })
            .child(if compact {
                icon_button(
                    "evals-open-in-library",
                    copy::OPEN_IN_LIBRARY,
                    IconName::ArrowRight,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.open_selected(cx)))
                .into_any_element()
            } else {
                app_button("evals-open-in-library", ButtonRole::Neutral)
                    .label(copy::OPEN_IN_LIBRARY)
                    .on_click(cx.listener(|this, _, _, cx| this.open_selected(cx)))
                    .into_any_element()
            })
            .child(action)
            .into_any_element()
    }

    fn sheet_button(inspector: &Inspector, role: ButtonRole, cx: &Context<Self>) -> AnyElement {
        let Some(action) = inspector.sheet_action else {
            return div().into_any_element();
        };
        let resource_id = inspector.resource_id.clone();
        app_button("evals-sheet-action", role)
            .label(action.label())
            .accessibility_label(action.accessible_name(&inspector.name))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_sheet(&resource_id, window, cx);
            }))
            .into_any_element()
    }

    fn render_picker_page(&self, page: &EvalsPage, cx: &Context<Self>) -> AnyElement {
        let Some(state) = &self.picker else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        div()
            .id("evals-picker-page")
            .size_full()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .id("evals-picker-panel")
                    .test_support()
                    .role(Role::Region)
                    .aria_label(copy::EMPTY_TITLE)
                    .w_full()
                    .max_w(px(PICKER_WIDTH))
                    .mx_auto()
                    .px(px(tokens::PAGE_GUTTER))
                    .py(px(64.))
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_2()
                            .child(
                                heading("evals-picker-title", copy::EMPTY_TITLE, 1)
                                    .text_2xl()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(
                                text_line("evals-picker-lead", page.picker.lead.clone())
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .child(picker(
                        "evals-empty-picker",
                        &page.picker,
                        state,
                        px(PICKER_PAGE_LIST_MAX_HEIGHT),
                        true,
                        &cx.weak_entity(),
                    )),
            )
            .into_any_element()
    }

    fn render_run_strip(&self, inspector: &Inspector, cx: &Context<Self>) -> Option<AnyElement> {
        let Some(run) = self
            .current_run(cx)
            .filter(|run| run.resource_id == inspector.resource_id)
        else {
            if let Some(queued) = &inspector.queued {
                return Some(Self::render_queued(queued, cx));
            }
            if let Some(stopped) = &inspector.stopped {
                return Some(self.render_stopped(stopped, cx));
            }
            // A finished run's "Took …" is said once, in the result's metadata.
            return self
                .notice
                .clone()
                .filter(|notice| !(notice.took && inspector.result_label.is_some()))
                .map(|notice| {
                    let line = self.render_notice(notice.message, cx);
                    let Some(detail) = notice.detail else {
                        return line;
                    };
                    v_flex()
                        .id("evals-run-notice-block")
                        .gap_1()
                        .child(line)
                        .child(disclosure(
                            "evals-run-notice-details",
                            copy::DETAILS.into(),
                            self.open.notice,
                            cx.listener(|this, _, _, cx| {
                                this.open.notice = !this.open.notice;
                                cx.notify();
                            }),
                            || {
                                // Kitling's own words for what failed, kept apart from the
                                // sentence above.
                                muted_line("evals-run-notice-details-text", detail, cx)
                                    .role(Role::Note)
                                    .into_any_element()
                            },
                            cx,
                        ))
                        .into_any_element()
                });
        };
        if let Some(strip) = &inspector.running {
            return Some(self.render_running(strip, run, cx));
        }
        Some(
            v_flex()
                .id("evals-run-strip")
                .gap_1()
                .child(busy_line("evals-run-progress", copy::run_line(run), cx))
                .children(run.started_by.as_deref().map(|actor| {
                    let line = SharedString::from(copy::started_by(actor));
                    text_line("evals-run-started-by", line)
                        // As small as the progress line above it: who started the run is a
                        // detail of the run, not news.
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                }))
                .children(run.skipped.iter().enumerate().map(|(index, skipped)| {
                    muted_line(("evals-run-skipped", index), copy::skipped(skipped), cx)
                }))
                .into_any_element(),
        )
    }

    fn render_queued(queued: &QueuedLine, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .id("evals-run-queued")
            .gap_2()
            .items_center()
            .flex_wrap()
            .child(muted_line("evals-run-queued-line", queued.line.clone(), cx))
            .child(
                app_button("evals-run-unqueue", ButtonRole::Neutral)
                    .label(queued.cancel.clone())
                    .accessibility_label(queued.cancel_label.clone())
                    .on_click(cx.listener(|this, _, _, cx| this.unqueue_selected(cx))),
            )
            .into_any_element()
    }

    fn render_run_counts(strip: &RunningStrip, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_2()
            .items_center()
            .flex_wrap()
            .children(strip.passed.clone().map(|passed| {
                status_line(
                    "evals-run-passed",
                    passed,
                    Tone::Success,
                    IconName::Check,
                    cx,
                )
                .into_any_element()
            }))
            .children(strip.failed.clone().map(|failed| {
                status_line("evals-run-failed", failed, Tone::Error, IconName::Close, cx)
                    .into_any_element()
            }))
            .children(
                strip
                    .tokens
                    .clone()
                    .map(|tokens| muted_line("evals-run-tokens", tokens, cx)),
            )
    }

    fn render_running(
        &self,
        strip: &RunningStrip,
        run: &desktop_app::eval_runs::EvalRun,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let line = if run.stopping {
            SharedString::from(copy::STOPPING)
        } else {
            strip.line.clone()
        };
        let counts = Self::render_run_counts(strip, cx);
        v_flex()
            .id("evals-run-strip")
            .test_support()
            .role(Role::Status)
            .aria_label(strip.announcement.clone())
            .child(announce("evals-run-strip", strip.announcement.clone()))
            .gap_1p5()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(strip_line(
                        "evals-run-progress",
                        line,
                        if strip.paused && !run.stopping {
                            pause_mark(cx)
                        } else {
                            gpui_component::spinner::Spinner::new()
                                .xsmall()
                                .into_any_element()
                        },
                    ))
                    .children(
                        strip
                            .time
                            .clone()
                            .map(|time| muted_line("evals-run-time-left", time, cx)),
                    ),
            )
            .children(
                strip
                    .pause_note
                    .clone()
                    .map(|note| muted_line("evals-run-pause-note", note, cx)),
            )
            .child(
                Progress::new("evals-run-progress-bar")
                    .small()
                    .value(f32::from(strip.percent))
                    .accessibility_label(strip.line.clone()),
            )
            .child(counts)
            .children(
                strip
                    .so_far
                    .clone()
                    .map(|so_far| muted_line("evals-run-so-far", so_far, cx)),
            )
            .children(
                strip
                    .harnesses
                    .clone()
                    .map(|harnesses| muted_line("evals-run-harnesses", harnesses, cx)),
            )
            .children(run.skipped.iter().enumerate().map(|(index, skipped)| {
                muted_line(("evals-run-skipped", index), copy::skipped(skipped), cx)
            }))
            .when(!strip.failures.is_empty(), |this| {
                this.child(
                    v_flex()
                        .id("evals-run-failures")
                        .test_support()
                        .role(Role::Group)
                        .aria_label(run_strip::FAILED_SO_FAR)
                        .pt_1()
                        .border_t_1()
                        .border_color(theme.border)
                        .gap_1()
                        .children(strip.failures.iter().enumerate().map(|(index, group)| {
                            self.render_failure(
                                ("evals-run-failure", "evals-run-see-try", copy::SEE_A_TRY),
                                group,
                                index,
                                cx,
                            )
                        })),
                )
            })
            .into_any_element()
    }

    fn render_stopped(&self, stopped: &StoppedStrip, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .id("evals-run-stopped")
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(text_line("evals-run-stopped-line", stopped.line.clone()))
                    .child(
                        app_button("evals-finish-run", ButtonRole::Primary)
                            .label(stopped.finish.clone())
                            .disabled(!self.can_run(cx))
                            .on_click(cx.listener(|this, _, _, cx| this.finish_selected_run(cx))),
                    ),
            )
            .children(
                stopped
                    .counts
                    .clone()
                    .map(|counts| muted_line("evals-run-stopped-counts", counts, cx)),
            )
            .into_any_element()
    }

    fn render_headline(inspector: &Inspector, cx: &App) -> AnyElement {
        // When the headline carries the verdict ("Worse than v2. …") it carries its mark too,
        // so the change never rests on color or on a status line that isn't there.
        let mark = inspector.headline_mark.map(|kind| {
            let (icon, _) = status_icon(kind);
            let color = match kind {
                StatusKind::Better => cx.theme().success,
                StatusKind::Worse | StatusKind::Danger => cx.theme().danger,
                StatusKind::Problem | StatusKind::Neutral => cx.theme().warning,
            };
            Icon::new(icon).size_4().text_color(color)
        });
        let meta = (inspector.result_label.is_some() || inspector.auto.is_some()).then(|| {
            h_flex()
                .id("evals-result-meta")
                .w_full()
                .min_w_0()
                .gap_2()
                .items_center()
                .flex_wrap()
                // A narrow inspector wraps the line, never cuts it.
                .children(inspector.result_label.clone().map(|label| {
                    muted_line("evals-result-label", label, cx)
                        .min_w_0()
                        .flex_shrink(1.)
                }))
                .children(inspector.auto.map(|auto| tag("evals-auto", auto, cx)))
        });
        h_flex()
            .id("evals-headline")
            .gap_4()
            .items_center()
            .children(
                inspector
                    .tile
                    .as_ref()
                    .map(|tile| score_tile("evals-score", tile, TileSize::Inspector, cx)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .children(
                        inspector.status.clone().map(|status| {
                            kind_status_line("evals-status", status, inspector.kind, cx)
                        }),
                    )
                    .children(inspector.quick.as_ref().map(|quick| {
                        muted_line("evals-quick-check-label", quick.label.clone(), cx)
                    }))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .children(mark)
                            .child(
                                div()
                                    .id("evals-headline-text")
                                    .test_support()
                                    .role(Role::Status)
                                    .aria_label(inspector.headline.clone())
                                    .min_w_0()
                                    .text_base()
                                    .child(inspector.headline.clone()),
                            )
                            .when(inspector.tile.is_some(), |this| {
                                this.child(Self::render_how(cx))
                            }),
                    )
                    .children(meta)
                    .children(
                        inspector.quick.as_ref().map(|quick| {
                            muted_line("evals-quick-check-note", quick.note.clone(), cx)
                        }),
                    )
                    .children(
                        inspector
                            .score_from
                            .clone()
                            .map(|line| muted_line("evals-score-from", line, cx)),
                    )
                    .children(
                        inspector
                            .unfinished
                            .clone()
                            .map(|line| muted_line("evals-unfinished", line, cx)),
                    ),
            )
            .into_any_element()
    }

    fn render_run_standard(&self, label: SharedString, cx: &Context<Self>) -> AnyElement {
        h_flex()
            .child(
                app_button("evals-run-standard", ButtonRole::Neutral)
                    .label(label)
                    .disabled(!self.can_run(cx))
                    .on_click(cx.listener(|this, _, _, cx| this.run_standard(cx))),
            )
            .into_any_element()
    }

    fn render_callout_action(action: &CalloutAction, cx: &Context<Self>) -> AnyElement {
        let (id, on_click): (&'static str, fn(&mut Self, &mut Context<Self>)) = match action {
            CalloutAction::UseUpdateAnyway => ("evals-use-update", Self::use_update_anyway),
            CalloutAction::RunCheckAgain => ("evals-run-check-again", Self::run_check_again),
            CalloutAction::SeeCases => ("evals-see-cases", |this, cx| {
                this.open.tests = true;
                cx.notify();
            }),
            CalloutAction::GoBack(_) => ("evals-go-back", Self::go_back),
            CalloutAction::Keep(_) => ("evals-keep", |this, cx| this.keep_head(cx)),
        };
        app_button(id, ButtonRole::Neutral)
            .label(action.label().to_owned())
            .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
            .into_any_element()
    }

    fn render_callout(&self, callout: &Callout, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .id("evals-callout-block")
            .gap_2()
            .when_some(callout.alert.as_ref(), |this, alert| {
                this.child(
                    Alert::warning("evals-callout", alert.message.clone())
                        .title(alert.title.clone()),
                )
            })
            .when(!callout.actions.is_empty(), |this| {
                this.child(
                    h_flex().gap_2().children(
                        callout
                            .actions
                            .iter()
                            .map(|action| Self::render_callout_action(action, cx)),
                    ),
                )
            })
            .when_some(callout.details.clone(), |this, details| {
                this.child(disclosure(
                    "evals-callout-details",
                    copy::DETAILS.into(),
                    self.open.details,
                    cx.listener(|this, _, _, cx| {
                        this.open.details = !this.open.details;
                        cx.notify();
                    }),
                    || {
                        // The reader's own words, kept apart from the sentence above.
                        muted_line("evals-callout-details-text", details, cx)
                            .role(Role::Note)
                            .into_any_element()
                    },
                    cx,
                ))
            })
            .into_any_element()
    }

    fn render_breakdown(&self, inspector: &Inspector, cx: &Context<Self>) -> AnyElement {
        let breakdown = &inspector.breakdown;
        let stats = breakdown.stats.iter().map(|stat| {
            let value = if stat.id == "evals-quality" && breakdown.see_checks {
                // Quality is advice, its checks one click away, under the bar.
                disclosure_button("evals-see-checks", stat.value.clone(), self.open.checks, cx)
                    .accessibility_label(format!("{}, {}", stat.value, copy::SEE_CHECKS))
                    .ml_neg_2p5()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open.checks = !this.open.checks;
                        cx.notify();
                    }))
                    .into_any_element()
            } else if stat.id == "evals-security" && breakdown.see_security {
                disclosure_button(
                    "evals-see-security",
                    stat.value.clone(),
                    self.open.security,
                    cx,
                )
                .accessibility_label(format!("{}, {}", stat.value, copy::SEE_SECURITY_FLAGS))
                .ml_neg_2p5()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open.security = !this.open.security;
                    cx.notify();
                }))
                .into_any_element()
            } else {
                stat_value(stat, cx)
            };
            stat_item(stat, value, cx)
        });
        v_flex()
            .id("evals-breakdown")
            .gap_3()
            .child(
                h_flex()
                    .id("evals-stat-bar")
                    .flex_wrap()
                    .items_start()
                    .gap_x_8()
                    .gap_y_3()
                    .py_3()
                    .border_y_1()
                    .border_color(cx.theme().border)
                    .children(stats),
            )
            .when(
                self.open.checks && !inspector.quality_fixes.is_empty(),
                |this| this.child(Self::render_quality_fixes(&inspector.quality_fixes, cx)),
            )
            .when(
                self.open.security && !inspector.security_flags.is_empty(),
                |this| this.child(Self::render_security_flags(&inspector.security_flags, cx)),
            )
            .children(
                breakdown
                    .versions
                    .as_ref()
                    .map(|versions| self.render_versions(inspector, versions, cx)),
            )
            .when(!breakdown.harnesses.is_empty(), |this| {
                this.child(
                    h_flex()
                        .id("evals-harnesses")
                        .test_support()
                        .role(Role::Group)
                        .aria_label(copy::HARNESSES)
                        .gap_3()
                        .flex_wrap()
                        .text_sm()
                        .child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child(copy::HARNESSES),
                        )
                        .children(
                            breakdown
                                .harnesses
                                .iter()
                                .map(|harness| harness_name(*harness, cx)),
                        ),
                )
            })
            .when(!breakdown.committed.is_empty(), |this| {
                this.child(
                    v_flex()
                        .id("evals-repository")
                        .test_support()
                        .role(Role::Group)
                        .aria_label(copy::COMMITTED)
                        .gap_1()
                        .children(breakdown.committed.iter().enumerate().map(|(index, line)| {
                            muted_line(("evals-committed", index), line.clone(), cx)
                        })),
                )
            })
            .into_any_element()
    }

    fn render_versions(
        &self,
        inspector: &Inspector,
        versions: &copy::Versions,
        cx: &Context<Self>,
    ) -> AnyElement {
        let line = h_flex().gap_3().items_center().child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child(copy::VERSIONS),
        );
        if !versions.opens() {
            return line
                .id("evals-versions")
                .test_support()
                .role(Role::Group)
                .aria_label(versions.label.clone())
                .child(div().child(versions.label.clone()))
                .into_any_element();
        }
        let open = self.open.versions;
        let resource_id = inspector.resource_id.clone();
        v_flex()
            .id("evals-versions")
            .test_support()
            .role(Role::Group)
            .aria_label(copy::VERSIONS)
            .gap_1()
            .child(
                line.child(
                    h_flex().ml_neg_2p5().child(
                        disclosure_button(
                            "evals-versions-toggle",
                            versions.label.clone(),
                            open,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open.versions = !this.open.versions;
                            cx.notify();
                        })),
                    ),
                ),
            )
            .when(open, |this| {
                this.children(versions.lines.iter().enumerate().map(|(index, line)| {
                    muted_line(("evals-version-line", index), line.clone(), cx)
                }))
                .when(versions.options.len() > 1, |this| {
                    this.child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(copy::COMPARE_WITH),
                            )
                            .children(versions.options.iter().enumerate().map(
                                |(index, (revision, label, chosen))| {
                                    let (revision, resource_id) =
                                        (revision.clone(), resource_id.clone());
                                    app_button(("evals-compare", index), ButtonRole::Neutral)
                                        .label(label.clone())
                                        .small()
                                        .selected(*chosen)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.choose_baseline(
                                                resource_id.clone(),
                                                revision.clone(),
                                                cx,
                                            );
                                        }))
                                },
                            )),
                    )
                })
            })
            .into_any_element()
    }

    /// "Unpublished versions (3)": what an agent tried and left unpublished, each with its diff
    /// and Use this version.
    fn render_attempts(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.shows_attempts(cx) {
            return None;
        }
        let count = self.attempts.read(cx).rows().len();
        let open = self.open.attempts;
        Some(
            v_flex()
                .id("evals-attempts")
                .test_support()
                .role(Role::Group)
                .aria_label(copy::UNPUBLISHED_VERSIONS)
                .gap_1()
                .child(
                    h_flex().ml_neg_2p5().child(
                        disclosure_button(
                            "evals-attempts-toggle",
                            format!("{} ({count})", copy::UNPUBLISHED_VERSIONS),
                            open,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open.attempts = !this.open.attempts;
                            cx.notify();
                        })),
                    ),
                )
                .when(open, |this| {
                    this.child(div().ml(px(-12.)).child(self.attempts.clone()))
                })
                .into_any_element(),
        )
    }

    fn render_grid(grid: &HarnessGrid, cx: &App) -> AnyElement {
        let header = h_flex()
            .gap_2()
            .child(div().flex_1())
            .children(
                grid.harnesses
                    .iter()
                    .map(|harness| harness_name(*harness, cx).w(px(GRID_CELL_WIDTH))),
            )
            .into_any_element();
        let rows = grid.rows.iter().enumerate().map(|(index, row)| {
            h_flex()
                .id(("evals-grid-row", index))
                .test_support()
                .role(Role::Group)
                .aria_label(row.label.clone())
                .gap_2()
                .py_1()
                .child(div().flex_1().min_w_0().truncate().child(row.name.clone()))
                .children(
                    row.cells
                        .iter()
                        .map(|cell| div().w(px(GRID_CELL_WIDTH)).text_sm().child(cell.clone())),
                )
                .into_any_element()
        });
        section(
            "evals-by-harness",
            copy::BY_HARNESS.into(),
            std::iter::once(header).chain(rows).collect(),
            cx,
        )
    }

    fn render_case_row(
        id: (&'static str, usize),
        name: &SharedString,
        kind_tag: &'static str,
        leading: Option<AnyElement>,
        trailing: Option<AnyElement>,
        open: Option<(SharedString, usize)>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let content = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .items_center()
            .children(leading)
            .child(div().flex_1().min_w_0().truncate().child(name.clone()))
            .when(!kind_tag.is_empty(), |this| {
                this.child(tag(
                    SharedString::from(format!("{}-tag-{}", id.0, id.1)),
                    kind_tag,
                    cx,
                ))
            })
            .children(trailing);
        let Some((label, comparison)) = open else {
            return div()
                .id(id)
                .w_full()
                .h(px(CASE_ROW_HEIGHT))
                .flex()
                .items_center()
                .child(content)
                .into_any_element();
        };
        // Pulled out by the button's padding, so its text lines up with the text around it.
        div()
            .mx_neg_2()
            .child(
                toolbar_button(id, cx)
                    .w_full()
                    .h(px(CASE_ROW_HEIGHT))
                    .accessibility_label(label)
                    .child(content.child(Icon::new(IconName::ChevronRight).text_color(muted)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_try(comparison, window, cx);
                    })),
            )
            .into_any_element()
    }

    fn render_reasons(
        &self,
        index: usize,
        group: &FailureGroup,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if group.reasons.is_empty() {
            return None;
        }
        let text = group.reasons.join(" ");
        let long = text.chars().count() > LONG_REASON;
        let expanded = self.more.contains(&group.case_id);
        let case_id = group.case_id.clone();
        Some(
            v_flex()
                .items_start()
                .child(
                    div()
                        .id(("evals-failure-reason", index))
                        .test_support()
                        .role(Role::Note)
                        .aria_label(text.clone())
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .when(long && !expanded, |this| this.line_clamp(2))
                        .child(text),
                )
                .when(long, |this| {
                    this.child(
                        // Pulled out by the button's padding, so its chevron lines up with the
                        // reason above it.
                        disclosure_button(
                            ("evals-failure-more", index),
                            if expanded { copy::LESS } else { copy::MORE },
                            expanded,
                            cx,
                        )
                        .ml_neg_2p5()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.more.remove(&case_id) {
                                this.more.insert(case_id.clone());
                            }
                            cx.notify();
                        })),
                    )
                })
                .into_any_element(),
        )
    }

    /// One failing case; `ids` name its group and its row, with the row's word ("See a trial"
    /// while a run goes, "See trials" on a result) in its accessible name, so the run strip's
    /// failures and the result's never share an id.
    fn render_failure(
        &self,
        ids: (&'static str, &'static str, &'static str),
        group: &FailureGroup,
        index: usize,
        cx: &Context<Self>,
    ) -> AnyElement {
        let name: SharedString = group.name.clone().into();
        let open = group
            .try_index
            .map(|comparison| (group.see_label(ids.2).into(), comparison));
        v_flex()
            .id((ids.0, index))
            .test_support()
            .role(Role::Group)
            .aria_label(group.label())
            .child(Self::render_case_row(
                (ids.1, index),
                &name,
                group.tag,
                None,
                None,
                open,
                cx,
            ))
            .children(self.render_reasons(index, group, cx))
            .into_any_element()
    }

    fn render_cases(&self, inspector: &Inspector, cx: &Context<Self>) -> Option<AnyElement> {
        let failures = inspector.failures.as_ref();
        let tests = inspector.tests.as_ref();
        if failures.is_none() && tests.is_none() {
            return None;
        }
        let failed_count: usize = failures.map_or(0, |(_, groups)| {
            groups.iter().map(|group| group.rows.len()).sum()
        });
        // Nothing failed: the section is every case, under a plain heading.
        let heading_text = failures.map_or(copy::CASES, |(heading, _)| *heading);
        // All shows when asked for; Failed (0) says every case passed in one line.
        let all = tests.is_some() && self.open.tests;
        let control = tests.map(|tests| {
            TabBar::new("evals-cases-tabs")
                .segmented()
                .small()
                .selected_index(usize::from(all))
                .child(Tab::new().label(copy::failed_tab(failed_count)))
                .child(Tab::new().label(copy::all_tab(tests.rows.len())))
                .on_click(cx.listener(|this, index: &usize, _, cx| {
                    this.open.tests = *index == 1;
                    cx.notify();
                }))
        });
        let body = if all {
            tests.map(|tests| Self::render_test_rows(tests, cx))
        } else {
            Some(failures.map_or_else(
                || muted_line("evals-no-failures", copy::NO_CASE_FAILED, cx).into_any_element(),
                |(_, groups)| self.render_reason_groups(groups, cx),
            ))
        };
        Some(
            v_flex()
                .id("evals-failures")
                .test_support()
                .role(Role::Group)
                .aria_label(heading_text)
                .gap_2()
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .child(
                            heading("evals-failures-heading", heading_text, 3)
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .children(control),
                )
                .children(body)
                .into_any_element(),
        )
    }

    fn render_reason_groups(&self, groups: &[ReasonGroup], cx: &Context<Self>) -> AnyElement {
        let mut index = 0;
        v_flex()
            .gap_3()
            .children(groups.iter().enumerate().map(|(group_index, group)| {
                let rows: Vec<AnyElement> = group
                    .rows
                    .iter()
                    .map(|row| {
                        let element = self.render_failure(
                            ("evals-failure", "evals-see-try", copy::SEE_TRIALS),
                            row,
                            index,
                            cx,
                        );
                        index += 1;
                        element
                    })
                    .collect();
                v_flex()
                    .id(("evals-failure-reason-group", group_index))
                    .test_support()
                    .role(Role::Group)
                    .aria_label(group.title.clone())
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(group.title.clone()),
                    )
                    .children(rows)
            }))
            .into_any_element()
    }

    fn render_test_rows(tests: &Tests, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .when_some(tests.undecided.clone(), |this, undecided| {
                this.child(
                    div()
                        .id("evals-tests-undecided")
                        .test_support()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(undecided),
                )
            })
            .children(tests.rows.iter().enumerate().map(|(index, row)| {
                let (icon, tone) = pass_icon(row.passed);
                let color = if tone == Tone::Success {
                    cx.theme().success
                } else {
                    cx.theme().danger
                };
                let name: SharedString = row.name.clone().into();
                let trailing = h_flex()
                    .flex_none()
                    .gap_2()
                    .items_center()
                    .when(tests.marks, |this| {
                        this.child(small_harness_icon(row.harness, cx))
                    })
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(row.summary.clone()),
                    )
                    .into_any_element();
                let open = row.try_index.map(|comparison| {
                    (
                        SharedString::from(format!("{}, see trials", row.label)),
                        comparison,
                    )
                });
                v_flex()
                    .id(("evals-test", index))
                    .test_support()
                    .role(Role::Group)
                    .aria_label(row.label.clone())
                    .child(Self::render_case_row(
                        ("evals-test-row", index),
                        &name,
                        row.tag,
                        Some(
                            Icon::new(icon)
                                .size_3p5()
                                .flex_none()
                                .text_color(color)
                                .into_any_element(),
                        ),
                        Some(trailing),
                        open,
                        cx,
                    ))
            }))
            .into_any_element()
    }

    fn render_quality_fixes(fixes: &[String], cx: &App) -> AnyElement {
        v_flex()
            .id("evals-quality-checks")
            .test_support()
            .role(Role::Group)
            .aria_label(copy::QUALITY_CHECKS_TO_FIX)
            .gap_1()
            .children(fixes.iter().enumerate().map(|(index, fix)| {
                status_line(
                    ("evals-check-mark", index),
                    fix.clone(),
                    Tone::Warning,
                    IconName::TriangleAlert,
                    cx,
                )
            }))
            .into_any_element()
    }

    fn render_security_flags(flags: &[String], cx: &App) -> AnyElement {
        v_flex()
            .id("evals-security-flags")
            .test_support()
            .role(Role::Group)
            .aria_label(copy::SECURITY_FLAGS_TITLE)
            .gap_1()
            .children(flags.iter().enumerate().map(|(index, flag)| {
                status_line(
                    ("evals-security-flag", index),
                    flag.clone(),
                    Tone::Error,
                    IconName::TriangleAlert,
                    cx,
                )
            }))
            .into_any_element()
    }

    fn render_how(cx: &App) -> AnyElement {
        Popover::new("evals-how")
            .anchor(gpui::Anchor::TopLeft)
            .trigger(
                icon_button(
                    "evals-how-toggle",
                    copy::HOW_SCORE_WORKS_TITLE,
                    IconName::Info,
                    cx,
                )
                .xsmall(),
            )
            .content(|_, _, cx| {
                v_flex()
                    .id("evals-how-body")
                    .test_support()
                    .role(Role::Group)
                    .aria_label(copy::HOW_SCORE_WORKS_TITLE)
                    .w(px(HOW_WIDTH))
                    .gap_1p5()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(copy::HOW_SCORE_WORKS_TITLE),
                    )
                    .children(
                        copy::how_score_works()
                            .into_iter()
                            .enumerate()
                            .map(|(index, line)| muted_line(("evals-how-line", index), line, cx)),
                    )
            })
            .into_any_element()
    }

    fn render_footer(lines: &[FooterLine], cx: &App) -> AnyElement {
        v_flex()
            .id("evals-footer")
            .gap_1()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .children(
                lines
                    .iter()
                    .enumerate()
                    .map(|(index, line)| Self::render_footer_line(index, line, cx)),
            )
            .into_any_element()
    }

    fn render_footer_line(index: usize, line: &FooterLine, cx: &App) -> AnyElement {
        let id = ("evals-footer-line", index);
        if let [whole] = line.parts.as_slice() {
            return muted_line(id, whole.clone(), cx).into_any_element();
        }
        h_flex()
            .id(id)
            .test_support()
            .role(Role::Label)
            .aria_label(line.text.clone())
            .flex_wrap()
            .gap_x_1()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .children(line.parts.iter().map(|part| div().child(part.clone())))
            .into_any_element()
    }

    fn render_try_column(
        id: &'static str,
        heading: SharedString,
        column: Option<&TryColumn>,
        cx: &App,
    ) -> AnyElement {
        let body: Vec<AnyElement> = column.map_or_else(
            || {
                vec![
                    muted_line(
                        SharedString::from(format!("{id}-none")),
                        copy::NO_BASELINE_TRY,
                        cx,
                    )
                    .into_any_element(),
                ]
            },
            |column| {
                let (icon, tone) = pass_icon(column.passed);
                let mut lines = vec![
                    status_line(
                        SharedString::from(format!("{id}-outcome")),
                        column.outcome.clone(),
                        tone,
                        icon,
                        cx,
                    )
                    .into_any_element(),
                ];
                if column.steps.is_empty() {
                    lines.push(
                        muted_line(
                            SharedString::from(format!("{id}-no-steps")),
                            copy::NO_STEPS,
                            cx,
                        )
                        .into_any_element(),
                    );
                }
                lines.extend(
                    column
                        .steps
                        .iter()
                        .enumerate()
                        .map(|(index, step)| render_step(id, index, step, cx)),
                );
                lines
            },
        );
        v_flex()
            .id(id)
            .test_support()
            .role(Role::Group)
            .aria_label(heading.clone())
            .flex_1()
            .min_w_0()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(heading))
            .children(body)
            .into_any_element()
    }

    fn render_try_toolbar(tries: &TryModel, index: usize, cx: &Context<Self>) -> AnyElement {
        let total = tries.current.len();
        h_flex()
            .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
            .flex_none()
            .px(px(tokens::PAGE_GUTTER))
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                heading("evals-try-title", tries.title.clone(), 2)
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .when(total > 1, |this| {
                this.child(
                    app_button("evals-try-previous", ButtonRole::Neutral)
                        .icon(IconName::ChevronLeft)
                        .accessibility_label(copy::PREVIOUS_TRY)
                        .disabled(index == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.move_try(-1, cx))),
                )
                .child(div().text_sm().child(copy::try_position(index, total)))
                .child(
                    app_button("evals-try-next", ButtonRole::Neutral)
                        .icon(IconName::ChevronRight)
                        .accessibility_label(copy::NEXT_TRY)
                        .disabled(index + 1 >= total)
                        .on_click(cx.listener(|this, _, _, cx| this.move_try(1, cx))),
                )
            })
            .child(
                app_button("evals-try-close", ButtonRole::Neutral)
                    .label(copy::CLOSE)
                    .on_click(cx.listener(|this, _, window, cx| this.close_try(window, cx))),
            )
            .into_any_element()
    }

    fn render_try_body(
        inspector: &Inspector,
        tries: &TryModel,
        index: usize,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        let prompt = tries.prompt.clone().map(|prompt| {
            v_flex()
                .id("evals-try-case")
                .test_support()
                .role(Role::Group)
                .aria_label(copy::PROMPT)
                .gap_1()
                .child(muted_line(
                    ("evals-try-prompt-label", index),
                    copy::PROMPT,
                    cx,
                ))
                .child(
                    div()
                        .id("evals-try-prompt")
                        .test_support()
                        .role(Role::Label)
                        .aria_label(prompt.clone())
                        .p_3()
                        .rounded(theme.radius)
                        .bg(theme.secondary)
                        .child(prompt),
                )
                .children(
                    tries
                        .criterion
                        .clone()
                        .map(|criterion| muted_line("evals-try-criterion", criterion, cx)),
                )
        });
        let columns = h_flex()
            .items_start()
            .gap_6()
            .child(Self::render_try_column(
                "evals-try-current",
                inspector.this_version.clone(),
                tries.current.get(index),
                cx,
            ))
            .when(!tries.baseline.is_empty(), |this| {
                this.child(Self::render_try_column(
                    "evals-try-baseline",
                    inspector.baseline.clone(),
                    tries.baseline.get(index),
                    cx,
                ))
            });
        div()
            .id("evals-try-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .px(px(tokens::PAGE_GUTTER))
                    .py_5()
                    .gap_5()
                    .children(prompt)
                    .child(columns),
            )
            .into_any_element()
    }

    fn render_try_viewer(&self, inspector: &Inspector, cx: &Context<Self>) -> Option<AnyElement> {
        let viewer = self.viewer?;
        let tries = inspector.tries.get(viewer.comparison)?;
        let theme = cx.theme();
        Some(
            v_flex()
                .id("evals-try-viewer")
                .test_support()
                .role(Role::Dialog)
                .aria_label(tries.title.clone())
                .key_context(TRY_VIEWER_CONTEXT)
                .track_focus(&self.viewer_focus)
                .on_action(cx.listener(|this, _: &PreviousTry, _, cx| this.move_try(-1, cx)))
                .on_action(cx.listener(|this, _: &NextTry, _, cx| this.move_try(1, cx)))
                .on_action(cx.listener(|this, _: &CloseTry, window, cx| {
                    this.close_try(window, cx);
                }))
                .absolute()
                .inset_0()
                .bg(theme.background)
                .child(Self::render_try_toolbar(tries, viewer.index, cx))
                .child(Self::render_try_body(inspector, tries, viewer.index, cx))
                .child(
                    div()
                        .px(px(tokens::PAGE_GUTTER))
                        .py_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(muted_line(
                            "evals-transcripts-note",
                            copy::TRANSCRIPTS_NOTE,
                            cx,
                        )),
                )
                .into_any_element(),
        )
    }

    /// The inspector's sections, answer first. While a run of it goes, the run is the headline
    /// and the last result one muted line under it. Otherwise: the headline, what needs doing,
    /// the stat bar, then what failed beside every case, and where it ran.
    fn inspector_sections(&self, inspector: &Inspector, cx: &Context<Self>) -> Vec<AnyElement> {
        let strip = self.render_run_strip(inspector, cx);
        let callout = inspector
            .callout
            .as_ref()
            .map(|callout| self.render_callout(callout, cx));
        let mut body = Vec::new();
        let running_here = self
            .current_run(cx)
            .is_some_and(|run| run.resource_id == inspector.resource_id);
        if running_here {
            body.extend(strip);
            body.extend(
                inspector
                    .last_result
                    .clone()
                    .map(|line| muted_line("evals-last-result", line, cx).into_any_element()),
            );
            body.extend(callout);
            return body;
        }
        body.push(Self::render_headline(inspector, cx));
        body.extend(
            inspector
                .quick
                .as_ref()
                .and_then(|quick| quick.run_standard.clone())
                .map(|label| self.render_run_standard(label, cx)),
        );
        body.extend(strip);
        body.extend(
            inspector
                .stale
                .as_ref()
                .map(|stale| self.render_stale(stale, cx)),
        );
        body.extend(callout);
        body.push(self.render_breakdown(inspector, cx));
        body.extend(self.render_cases(inspector, cx));
        body.extend(self.render_attempts(cx));
        body.extend(
            inspector
                .grid
                .as_ref()
                .map(|grid| Self::render_grid(grid, cx)),
        );
        // An empty footer would leave only its rule, a stray line under the last section.
        if !inspector.footer.is_empty() {
            body.push(Self::render_footer(&inspector.footer, cx));
        }
        body
    }

    fn render_inspector(&self, page: &EvalsPage, compact: bool, cx: &Context<Self>) -> AnyElement {
        let Some(inspector) = &page.inspector else {
            return div().flex_1().into_any_element();
        };
        // The trial viewer replaces the inspector: what it covers is not drawn, so no hidden
        // control stays in reach of the keyboard or a screen reader. The scroll handle keeps
        // the inspector's place for when the viewer closes.
        let viewer = self.render_try_viewer(inspector, cx);
        let covered = viewer.is_some();
        v_flex()
            .id("evals-inspector")
            .test_support()
            .role(Role::Region)
            .aria_label(inspector.region_label.clone())
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .when(!covered, |this| {
                this.child(self.render_toolbar(inspector, compact, cx))
            })
            .when(!covered, |this| {
                this.child(
                    div()
                        .id("evals-inspector-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.inspector_scroll)
                        .child(
                            v_flex()
                                .w_full()
                                .max_w(px(INSPECTOR_MAX_WIDTH))
                                .px(px(tokens::PAGE_GUTTER))
                                .py_5()
                                .gap_5()
                                .children(self.inspector_sections(inspector, cx)),
                        ),
                )
            })
            .when(!covered, |this| {
                this.vertical_scrollbar(&self.inspector_scroll)
            })
            .children(viewer)
            .into_any_element()
    }

    fn render_body(&self, compact: bool, cx: &Context<Self>) -> AnyElement {
        // Not set up: Set up evals comes first, whichever way the person came in.
        if let Some((setup, _)) = &self.setup {
            return setup.clone().into_any_element();
        }
        let Some(page) = self.page.clone() else {
            if self.read_failed {
                return load_failed(
                    "evals-error",
                    copy::LOAD_FAILED,
                    "evals-retry",
                    cx.listener(|this, _, _, cx| this.retry_first_read(cx)),
                )
                .into_any_element();
            }
            return v_flex()
                .p_6()
                .child(loading_panel("evals-loading", copy::LOADING, cx))
                .into_any_element();
        };
        let body = self.render_page(&page, compact, cx);
        // A re-read that failed keeps the page and says so above it.
        if !self.read_failed {
            return body;
        }
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .px(px(tokens::PAGE_GUTTER))
                    .py_2()
                    .child(refresh_failed(
                        "evals-refresh-failed",
                        REFRESH_FAILED,
                        "evals-refresh-retry",
                        cx.listener(|this, _, _, cx| this.refresh(cx)),
                    )),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_page(&self, page: &EvalsPage, compact: bool, cx: &Context<Self>) -> AnyElement {
        if page.groups.is_empty() {
            if !page.picker.is_empty() {
                return self.render_picker_page(page, cx);
            }
            return EmptyState::new("evals-no-tests", copy::EMPTY_TITLE, copy::EMPTY_DESCRIPTION)
                .into_any_element();
        }
        h_flex()
            .size_full()
            .min_h_0()
            .child(self.render_list(page, cx))
            .child(self.render_inspector(page, compact, cx))
            .into_any_element()
    }

    /// Whether the page draws its own level 1 heading: "Evals" over the list, the picker's
    /// title, or setup's.
    fn draws_title(&self) -> bool {
        self.setup.is_some()
            || self
                .page
                .as_ref()
                .is_some_and(|page| !page.groups.is_empty() || !page.picker.is_empty())
    }
}

impl Render for EvalsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_setup(cx);
        self.derive_if_runs_moved(cx);
        // The shared history follows the selection, outside this frame.
        if self.attempts_to_open(cx).is_some() {
            cx.defer_in(window, |this, _, cx| this.sync_attempts(cx));
        }
        if self
            .page
            .as_ref()
            .is_some_and(|page| !page.picker.is_empty())
        {
            self.picker_state(window, cx);
        }
        div()
            .id("evals-route")
            .test_support()
            .role(Role::Main)
            .aria_label(copy::PAGE_TITLE)
            // The list, the picker, and setup draw a title; loading, a failed first read and
            // the empty page are headed by a hidden one.
            .when(!self.draws_title(), |this| {
                this.child(hidden_page_heading("evals-page-heading", copy::PAGE_TITLE))
            })
            .relative()
            .key_context(EVALS_CONTEXT)
            .track_focus(&self.focus.clone().tab_stop(true))
            .on_action(
                cx.listener(|this, _: &SelectPreviousResource, _, cx| this.select_by(-1, cx)),
            )
            .on_action(cx.listener(|this, _: &SelectNextResource, _, cx| this.select_by(1, cx)))
            .on_action(cx.listener(|this, _: &RunEvals, _, cx| this.run_selected(cx)))
            .on_action(cx.listener(|this, _: &StopEvals, _, cx| this.stop(cx)))
            .on_action(cx.listener(|this, _: &OpenTry, window, cx| this.open_try(0, window, cx)))
            .size_full()
            .text_sm()
            .bg(cx.theme().background)
            .child(self.render_body(
                window.viewport_size().width < px(tokens::PAGE_COMPACT_WIDTH),
                cx,
            ))
    }
}
