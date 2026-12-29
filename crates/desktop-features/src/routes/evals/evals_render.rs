//! Lays out the Evals page: the list of skills grouped by whether they need the person, and the
//! inspector for the selected skill. Everything it draws is already in words in the page model
//! ([`super::evals_presenters::EvalsPage`]); rendering formats nothing.

use super::evals_presenters::{
    self as copy, Callout, CalloutAction, EvalRow, EvalsPage, FailureGroup, FooterLine,
    HarnessGrid, Inspector, OverviewFilter, Picker, PickerMatches, PickerRow, QueuedLine,
    ReasonGroup, SheetAction, StatusKind, StoppedStrip, Tests, TryColumn, TryModel,
};
use super::evals_view::{EVALS_CONTEXT, EvalsView, TRY_VIEWER_CONTEXT};
use super::run_strip::{self, RunningStrip};
use crate::actions::{
    CloseTry, NextTry, OpenTry, PreviousTry, RunEvals, SelectNextResource, SelectPreviousResource,
    StopEvals,
};
use crate::features::collection_route::search_field;
use crate::features::retry::{load_failed, refresh_failed};
use crate::routes::paged_query_collection::REFRESH_FAILED;
use crate::routes::settings::settings_view::settings_error;
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, disclosure_button, icon_button, toolbar_button,
};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{Tone, busy_line, muted_line, status_line, text_line};
use desktop_ui::primitives::windowed_rows::windowed_rows;
use desktop_ui::tokens;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, FontWeight, IntoElement, Pixels, Render, Role, SharedString, Window,
    div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName,
    alert::Alert,
    h_flex,
    popover::Popover,
    progress::Progress,
    scroll::ScrollableElement as _,
    skeleton::Skeleton,
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_component::{Selectable as _, Sizable as _};

const THREE_COLUMNS_FROM: f32 = 1040.;
const TWO_COLUMNS_FROM: f32 = 640.;
const HOW_WIDTH: f32 = 340.;
const LONG_REASON: usize = 160;
const CASE_ROW_HEIGHT: f32 = 32.;
const INSPECTOR_MAX_WIDTH: f32 = 1160.;
const DETAIL_SIDEBAR_WIDTH: f32 = 280.;
/// Window width at which the detail workspace has room for a main column and a right rail
/// alongside the app sidebar without cramping case prompts or wrapping the stat bar.
const DETAIL_TWO_COLUMNS_FROM: f32 = 1140.;
const OVERVIEW_STATUS_WIDTH: f32 = 190.;
const OVERVIEW_RESULT_WIDTH: f32 = 156.;
const OVERVIEW_LAST_RUN_WIDTH: f32 = 104.;
const GRID_CELL_WIDTH: f32 = 96.;
const PICKER_WIDTH: f32 = 400.;
const PICKER_LIST_MAX_HEIGHT: f32 = 320.;
const PICKER_LEAD_MAX_WIDTH: f32 = 640.;
const PICKER_SEARCH_WIDTH: f32 = 260.;
const PICKER_USAGE_WIDTH: f32 = 180.;
/// A list row with only its name, or its name over its usage when compact: the text, its
/// padding and the line above it.
const PICKER_ROW_HEIGHT: f32 = 47.5;
const PICKER_COMPACT_ROW_HEIGHT: f32 = 69.;

use super::evals_render_parts::automatic_runs;
use super::evals_render_parts::{
    TileSize, disclosure, harness_name, kind_status_line, overview_row_status, pass_icon,
    pause_mark, picker, render_step, score_pill, score_tile, section, small_harness_icon,
    stat_item, stat_value, status_icon, strip_line, tag,
};

impl EvalsView {
    fn detail_card(id: impl Into<gpui::ElementId>, cx: &App) -> gpui::Stateful<gpui::Div> {
        v_flex()
            .id(id)
            .w_full()
            .gap_4()
            .p_4()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().colors.list)
    }

    fn render_overview_filters(&self, rows: &[&EvalRow], cx: &Context<Self>) -> Option<AnyElement> {
        if rows.len() < 2 {
            return None;
        }
        let pills: Vec<AnyElement> = OverviewFilter::ALL
            .into_iter()
            .filter_map(|filter| {
                let count = rows.iter().filter(|row| filter.matches(row)).count();
                let active = self.overview_filter == filter;
                if filter != OverviewFilter::All && count == 0 && !active {
                    return None;
                }
                let label = format!("{} ({count})", filter.label());
                Some(
                    app_button(filter.id(), ButtonRole::Neutral)
                        .small()
                        .selected(active)
                        .label(label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.overview_filter = filter;
                            cx.notify();
                        }))
                        .into_any_element(),
                )
            })
            .collect();
        if pills.len() < 2 {
            return None;
        }
        Some(
            h_flex()
                .id("evals-overview-filters")
                .test_support()
                .role(Role::Group)
                .aria_label("Filter evals")
                .gap_2()
                .flex_wrap()
                .children(pills)
                .into_any_element(),
        )
    }

    fn render_list_row(
        row: &EvalRow,
        first: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let key = row.resource_id.as_str();
        let theme = cx.theme();
        let status = overview_row_status(keyed_id("evals-row-status", key.to_owned()), row, cx);
        let result = row.tile.as_ref().map_or_else(
            || {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(row.result.clone())
                    .into_any_element()
            },
            |tile| score_pill(keyed_id("evals-row-score", key.to_owned()), tile, cx),
        );
        let resource_id = row.resource_id.clone();
        let base = div()
            .id(keyed_id("evals-row", key.to_owned()))
            .test_support()
            .role(Role::Link)
            .aria_label(row.label.clone())
            .w_full()
            .px_4()
            .py_3()
            .cursor_pointer()
            .when(!first, |this| this.border_t_1().border_color(theme.border))
            .hover(|style| style.bg(theme.list_hover))
            .active(|style| style.bg(theme.secondary_active))
            .on_click(cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus, cx);
                this.select(resource_id.clone(), cx);
            }));
        if compact {
            return base
                .child(Self::render_list_row_compact(row, status, result, cx))
                .into_any_element();
        }
        base.child(
            h_flex()
                .w_full()
                .gap_4()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(row.name.clone()),
                )
                .child(div().w(px(OVERVIEW_STATUS_WIDTH)).flex_none().child(status))
                .child(div().w(px(OVERVIEW_RESULT_WIDTH)).flex_none().child(result))
                .child(
                    div()
                        .w(px(OVERVIEW_LAST_RUN_WIDTH))
                        .flex_none()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(row.last_run.clone()),
                )
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size_3p5()
                        .flex_none()
                        .text_color(theme.muted_foreground),
                ),
        )
        .into_any_element()
    }

    fn render_list_row_compact(
        row: &EvalRow,
        status: AnyElement,
        result: AnyElement,
        cx: &App,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .w_full()
            .gap_1p5()
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(row.name.clone()),
                    )
                    .child(result)
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size_3p5()
                            .text_color(muted),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .child(div().flex_1().min_w_0().child(status))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(row.last_run.clone()),
                    ),
            )
            .into_any_element()
    }

    fn render_add_eval(&self, page: &EvalsPage, cx: &Context<Self>) -> Option<AnyElement> {
        if page.picker.is_empty() {
            return None;
        }
        let state = self.picker.clone()?;
        let rows = Rc::clone(&page.picker);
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

    fn render_title_toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        self.window_drag
            .apply(h_flex().id("evals-title-toolbar"))
            .flex_none()
            .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
            .px(px(tokens::PAGE_GUTTER))
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                heading("evals-title", copy::PAGE_TITLE, 1)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD),
            )
    }

    fn render_banners(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let refresh = (self.read_failed && self.page.is_some()).then(|| {
            refresh_failed(
                "evals-refresh-failed",
                REFRESH_FAILED,
                "evals-refresh-retry",
                cx.listener(|this, _, _, cx| this.refresh(cx)),
            )
            .into_any_element()
        });
        let setup = self
            .setup_error
            .clone()
            .map(|error| settings_error("evals-setup-error", error).into_any_element());
        [refresh, setup]
            .into_iter()
            .flatten()
            .map(|banner| {
                div()
                    .px(px(tokens::PAGE_GUTTER))
                    .py_2()
                    .child(banner)
                    .into_any_element()
            })
            .collect()
    }

    fn with_title_toolbar(&self, body: AnyElement, cx: &Context<Self>) -> AnyElement {
        v_flex()
            .size_full()
            .min_h_0()
            .child(self.render_title_toolbar(cx))
            .children(self.render_banners(cx))
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_overview_toolbar(&self, page: &EvalsPage, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        self.window_drag
            .apply(h_flex().id("evals-overview-toolbar"))
            .px(px(tokens::PAGE_GUTTER))
            .gap_2()
            .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
            .flex_none()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(theme.border)
            .child(
                heading("evals-title", copy::PAGE_TITLE, 1)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .children(self.render_add_eval(page, cx))
    }

    fn render_overview(&self, page: &EvalsPage, compact: bool, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let all_rows: Vec<&EvalRow> = page.rows().collect();
        let filtered: Vec<&EvalRow> = all_rows
            .iter()
            .copied()
            .filter(|row| self.overview_filter.matches(row))
            .collect();
        let list = v_flex()
            .id("evals-overview-list")
            .test_support()
            .role(Role::List)
            .aria_label(copy::PAGE_TITLE)
            .w_full()
            .overflow_hidden()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.colors.list)
            .when(!compact && !filtered.is_empty(), |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap_4()
                        .px_4()
                        .py_2()
                        .items_center()
                        .border_b_1()
                        .border_color(theme.border)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(div().flex_1().min_w_0().child(copy::OVERVIEW_COL_SKILL))
                        .child(
                            div()
                                .w(px(OVERVIEW_STATUS_WIDTH))
                                .flex_none()
                                .child(copy::OVERVIEW_COL_STATUS),
                        )
                        .child(
                            div()
                                .w(px(OVERVIEW_RESULT_WIDTH))
                                .flex_none()
                                .child(copy::OVERVIEW_COL_RESULT),
                        )
                        .child(
                            div()
                                .w(px(OVERVIEW_LAST_RUN_WIDTH))
                                .flex_none()
                                .child(copy::OVERVIEW_COL_LAST_RUN),
                        )
                        .child(div().w(px(14.)).flex_none()),
                )
            })
            .when(filtered.is_empty(), |this| {
                this.child(div().px_4().py_6().child(muted_line(
                    "evals-filter-empty",
                    copy::FILTER_EMPTY,
                    cx,
                )))
            })
            .children(
                filtered
                    .iter()
                    .enumerate()
                    .map(|(index, row)| Self::render_list_row(row, index == 0, compact, cx)),
            );
        v_flex()
            .id("evals-overview")
            .relative()
            .size_full()
            .min_h_0()
            .child(self.render_overview_toolbar(page, cx))
            .children(self.render_banners(cx))
            .child(
                div()
                    .id("evals-overview-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.overview_scroll)
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(INSPECTOR_MAX_WIDTH))
                            .px(px(tokens::PAGE_GUTTER))
                            .py_6()
                            .gap_4()
                            .children(self.render_overview_filters(&all_rows, cx))
                            .child(list),
                    ),
            )
            .vertical_scrollbar(&self.overview_scroll)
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
        let theme = cx.theme();
        self.window_drag
            .apply(h_flex().id("evals-toolbar"))
            .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
            .flex_none()
            .px(px(tokens::PAGE_GUTTER))
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .id("evals-crumbs")
                    .test_support()
                    .role(Role::Navigation)
                    .aria_label("Breadcrumb")
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .items_center()
                    .child(
                        toolbar_button("evals-back", cx)
                            .label(copy::PAGE_TITLE)
                            .accessibility_label(copy::BACK_TO_EVALS)
                            .ml_neg_2()
                            .on_click(cx.listener(|this, _, _, cx| this.close_detail(cx))),
                    )
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .size_3p5()
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        heading("evals-skill-name", inspector.name.clone(), 1)
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD),
                    ),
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

    fn render_picker_suggested_card(row: &PickerRow, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let resource_id = row.resource_id.clone();
        div()
            .id(keyed_id(
                "evals-picker-suggested",
                resource_id.as_str().to_owned(),
            ))
            .test_support()
            .role(Role::Button)
            .aria_label(row.label.clone())
            .flex()
            .flex_col()
            .justify_between()
            .gap_3()
            .p_4()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.colors.list)
            .cursor_pointer()
            .hover(|style| style.bg(theme.list_hover))
            .active(|style| style.bg(theme.secondary_active))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_sheet(&resource_id, window, cx);
            }))
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(row.name.clone()),
                            )
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .size_3p5()
                                    .flex_none()
                                    .text_color(theme.muted_foreground),
                            ),
                    )
                    .when_some(row.reason.clone(), |this, reason| {
                        this.child(div().text_xs().text_color(theme.foreground).child(reason))
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(row.usage.clone()),
            )
            .into_any_element()
    }

    fn render_picker_list_row_compact(
        row: &PickerRow,
        reason: Option<SharedString>,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(row.name.clone()),
                    )
                    .when_some(reason, |this, reason| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(reason),
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(row.usage.clone()),
                    ),
            )
            .child(
                Icon::new(IconName::ChevronRight)
                    .size_3p5()
                    .flex_none()
                    .text_color(theme.muted_foreground),
            )
            .into_any_element()
    }

    /// A row of the list; `height` when it is one of many drawn at one height.
    fn render_picker_list_row(
        row: &PickerRow,
        first: bool,
        compact: bool,
        height: Option<Pixels>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let resource_id = row.resource_id.clone();
        let reason = row.reason.clone();
        let base = div()
            .id(keyed_id(
                "evals-picker-row",
                resource_id.as_str().to_owned(),
            ))
            .test_support()
            .role(Role::Button)
            .aria_label(row.label.clone())
            .w_full()
            .when_some(height, Styled::h)
            .px_4()
            .py_3()
            .cursor_pointer()
            .when(!first, |this| this.border_t_1().border_color(theme.border))
            .hover(|style| style.bg(theme.list_hover))
            .active(|style| style.bg(theme.secondary_active))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_sheet(&resource_id, window, cx);
            }));
        if compact {
            return base
                .child(Self::render_picker_list_row_compact(row, reason, cx))
                .into_any_element();
        }
        base.child(
            h_flex()
                .w_full()
                .gap_4()
                .items_center()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .child(row.name.clone()),
                        )
                        .when_some(reason, |this, reason| {
                            this.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(reason),
                            )
                        }),
                )
                .child(
                    div()
                        .w(px(PICKER_USAGE_WIDTH))
                        .flex_none()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(row.usage.clone()),
                )
                .child(
                    Icon::new(IconName::ChevronRight)
                        .size_3p5()
                        .flex_none()
                        .text_color(theme.muted_foreground),
                ),
        )
        .into_any_element()
    }

    fn render_picker_suggested_section(
        suggested: &[PickerRow],
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let cards = if compact {
            v_flex()
                .w_full()
                .gap_2()
                .children(
                    suggested
                        .iter()
                        .map(|row| Self::render_picker_suggested_card(row, cx)),
                )
                .into_any_element()
        } else {
            div()
                .w_full()
                .grid()
                .grid_cols(3)
                .gap_3()
                .children(
                    suggested
                        .iter()
                        .map(|row| Self::render_picker_suggested_card(row, cx)),
                )
                .into_any_element()
        };
        v_flex()
            .id("evals-picker-suggested-section")
            .w_full()
            .gap_2p5()
            .child(
                heading("evals-picker-suggested-heading", copy::PICKER_SUGGESTED, 3)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground),
            )
            .child(cards)
            .into_any_element()
    }

    /// The rows at `places` of the skills that are not suggested. None has a reason under its
    /// name, so they share one height, and only those near what shows are drawn.
    fn render_picker_rows(
        picker: &Rc<Picker>,
        places: Vec<usize>,
        follows: bool,
        compact: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let (picker, view) = (Rc::clone(picker), cx.weak_entity());
        let height = px(if compact {
            PICKER_COMPACT_ROW_HEIGHT
        } else {
            PICKER_ROW_HEIGHT
        });
        windowed_rows(
            "evals-picker-rows",
            places.len(),
            height,
            move |index, _, cx| {
                let row = &picker.all[places[index]];
                let first = index == 0 && !follows;
                view.update(cx, |_, cx| {
                    Self::render_picker_list_row(row, first, compact, Some(height), cx)
                })
                .unwrap_or_else(|_| gpui::Empty.into_any_element())
            },
        )
    }

    fn render_picker_all_section(
        picker: &Rc<Picker>,
        matches: PickerMatches,
        search: &gpui::Entity<gpui_component::input::InputState>,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let nothing = matches.is_empty();
        let search_input = search_field("evals-picker-search", search, copy::SEARCH_SKILLS, cx);
        let header = if compact {
            v_flex()
                .w_full()
                .gap_2()
                .child(
                    heading("evals-picker-all-heading", copy::PICKER_ALL, 3)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground),
                )
                .child(search_input.w_full())
                .into_any_element()
        } else {
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    heading("evals-picker-all-heading", copy::PICKER_ALL, 3)
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground),
                )
                .child(search_input.w(px(PICKER_SEARCH_WIDTH)))
                .into_any_element()
        };
        let list = v_flex()
            .id("evals-picker-list")
            .test_support()
            .role(Role::List)
            .aria_label(copy::PICKER_ALL)
            .w_full()
            .overflow_hidden()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.colors.list)
            .when(!compact && !nothing, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .gap_4()
                        .px_4()
                        .py_2()
                        .items_center()
                        .border_b_1()
                        .border_color(theme.border)
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.muted_foreground)
                        .child(div().flex_1().min_w_0().child(copy::OVERVIEW_COL_SKILL))
                        .child(
                            div()
                                .w(px(PICKER_USAGE_WIDTH))
                                .flex_none()
                                .child(copy::PICKER_COL_USAGE),
                        )
                        .child(div().w(px(14.)).flex_none()),
                )
            })
            .when(nothing, |this| {
                this.child(div().px_4().py_6().child(muted_line(
                    "evals-picker-none",
                    copy::NO_MATCHING_SKILL,
                    cx,
                )))
            })
            .children(matches.suggested.iter().enumerate().map(|(index, place)| {
                let row = &picker.suggested[*place];
                Self::render_picker_list_row(row, index == 0, compact, None, cx)
            }))
            .child(Self::render_picker_rows(
                picker,
                matches.all,
                !matches.suggested.is_empty(),
                compact,
                cx,
            ));
        v_flex()
            .id("evals-picker-all-section")
            .w_full()
            .gap_2p5()
            .child(header)
            .child(list)
            .into_any_element()
    }

    fn render_picker_page(
        &self,
        page: &EvalsPage,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(search) = &self.picker_search else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let query = search.read(cx).value().to_string();
        let searching = !query.trim().is_empty();
        let show_suggested = !searching && !page.picker.suggested.is_empty();
        let matches = page.picker.matches(&query);
        let show_all_section = searching || !page.picker.all.is_empty();

        div()
            .id("evals-picker-page")
            .relative()
            .size_full()
            .min_h_0()
            .child(
                div()
                    .id("evals-picker-body")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.picker_scroll)
                    .child(
                        v_flex()
                            .id("evals-picker-panel")
                            .test_support()
                            .role(Role::Region)
                            .aria_label(copy::EMPTY_TITLE)
                            .w_full()
                            .max_w(px(INSPECTOR_MAX_WIDTH))
                            .px(px(tokens::PAGE_GUTTER))
                            .py_6()
                            .gap_6()
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(
                                        heading("evals-picker-title", copy::EMPTY_TITLE, 2)
                                            .text_2xl()
                                            .font_weight(FontWeight::SEMIBOLD),
                                    )
                                    .child(
                                        text_line("evals-picker-lead", page.picker.lead.clone())
                                            .max_w(px(PICKER_LEAD_MAX_WIDTH))
                                            .text_color(theme.muted_foreground),
                                    ),
                            )
                            .when(show_suggested, |this| {
                                this.child(Self::render_picker_suggested_section(
                                    &page.picker.suggested,
                                    compact,
                                    cx,
                                ))
                            })
                            .when(show_all_section, |this| {
                                this.child(Self::render_picker_all_section(
                                    &page.picker,
                                    matches,
                                    search,
                                    compact,
                                    cx,
                                ))
                            }),
                    ),
            )
            .vertical_scrollbar(&self.picker_scroll)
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
                .as_ref()
                .filter(|(about, _)| *about == inspector.resource_id)
                .map(|(_, notice)| notice.clone())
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
            return Some(Self::render_running(strip, run, cx));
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

    fn render_run_counts(strip: &RunningStrip, cx: &Context<Self>) -> Option<AnyElement> {
        if strip.passed.is_none() && strip.failed.is_none() && strip.tokens.is_none() {
            return None;
        }
        Some(
            h_flex()
                .w_full()
                .gap_3()
                .items_center()
                .justify_between()
                .flex_wrap()
                .child(
                    h_flex()
                        .gap_3()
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
                            status_line(
                                "evals-run-failed",
                                failed,
                                Tone::Error,
                                IconName::Close,
                                cx,
                            )
                            .into_any_element()
                        })),
                )
                .children(
                    strip
                        .tokens
                        .clone()
                        .map(|tokens| muted_line("evals-run-tokens", tokens, cx)),
                )
                .into_any_element(),
        )
    }

    fn render_running(
        strip: &RunningStrip,
        run: &desktop_app::eval_runs::EvalRun,
        cx: &Context<Self>,
    ) -> AnyElement {
        let title = if run.stopping {
            SharedString::from(copy::STOPPING)
        } else {
            strip.title.clone()
        };
        let has_right = strip.progress.is_some() || strip.time.is_some();
        v_flex()
            .id("evals-run-strip")
            .test_support()
            .role(Role::Status)
            .aria_label(strip.announcement.clone())
            .child(announce("evals-run-strip", strip.announcement.clone()))
            .gap_2p5()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .child(strip_line(
                        "evals-run-progress",
                        title,
                        if strip.paused && !run.stopping {
                            pause_mark(cx)
                        } else {
                            gpui_component::spinner::Spinner::new()
                                .xsmall()
                                .into_any_element()
                        },
                    ))
                    .when(has_right, |this| {
                        this.child(
                            h_flex()
                                .gap_3()
                                .items_center()
                                .flex_wrap()
                                .children(
                                    strip.progress.clone().map(|progress| {
                                        muted_line("evals-run-trials", progress, cx)
                                    }),
                                )
                                .children(
                                    strip
                                        .time
                                        .clone()
                                        .map(|time| muted_line("evals-run-time-left", time, cx)),
                                ),
                        )
                    }),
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
            .children(Self::render_run_counts(strip, cx))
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
        let has_kicker =
            inspector.status.is_some() || inspector.quick.is_some() || inspector.kicker.is_some();
        let kicker_row = has_kicker.then(|| Self::render_headline_kicker(inspector, cx));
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
                    .children(kicker_row)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .min_w_0()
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
                            .when(!has_kicker && !inspector.run_env.is_empty(), |this| {
                                this.child(Self::render_run_env(&inspector.run_env, cx))
                            }),
                    )
                    .children(
                        inspector
                            .headline_detail
                            .clone()
                            .map(|line| muted_line("evals-headline-detail", line, cx)),
                    )
                    .children(meta)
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

    fn render_run_env(items: &[copy::RunEnvItem], cx: &App) -> AnyElement {
        let label = items
            .iter()
            .map(|item| item.label.as_ref())
            .collect::<Vec<_>>()
            .join("; ");
        h_flex()
            .id("evals-run-env")
            .test_support()
            .role(Role::Label)
            .aria_label(label)
            .gap_3()
            .items_center()
            .flex_wrap()
            .children(items.iter().enumerate().map(|(index, item)| {
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(small_harness_icon(item.harness, cx))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(item.model.clone()),
                    )
                    .children(
                        item.effort
                            .clone()
                            .map(|effort| tag(("evals-run-env-effort", index), effort, cx)),
                    )
            }))
            .into_any_element()
    }

    fn render_headline_kicker(inspector: &Inspector, cx: &App) -> AnyElement {
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .gap_2()
            .flex_wrap()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .children(
                        inspector.status.clone().map(|status| {
                            kind_status_line("evals-status", status, inspector.kind, cx)
                        }),
                    )
                    .children(inspector.quick.as_ref().map(|quick| {
                        muted_line("evals-quick-check-label", quick.label.clone(), cx)
                    }))
                    .children(
                        inspector
                            .kicker
                            .clone()
                            .map(|kicker| muted_line("evals-kicker", kicker, cx)),
                    ),
            )
            .when(!inspector.run_env.is_empty(), |this| {
                this.child(Self::render_run_env(&inspector.run_env, cx))
            })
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
                this.open.tests = Some(true);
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

    fn is_static_check(stat: &super::evals_presenters::Stat) -> bool {
        matches!(stat.id, "evals-quality" | "evals-security")
    }

    fn eval_stat_items(inspector: &Inspector) -> Vec<copy::Stat> {
        let mut stats: Vec<copy::Stat> = inspector
            .breakdown
            .stats
            .iter()
            .filter(|stat| !Self::is_static_check(stat))
            .cloned()
            .collect();
        let ran_label = if inspector.ran_at.as_deref() == Some("Not run") {
            "Status"
        } else {
            "Ran"
        };
        for (id, label, value) in [
            ("evals-version", "Version", inspector.version.clone()),
            ("evals-ran", ran_label, inspector.ran_at.clone()),
            ("evals-duration", "Duration", inspector.duration.clone()),
            ("evals-tokens", "Tokens", inspector.tokens.clone()),
        ] {
            if let Some(value) = value {
                stats.push(copy::Stat {
                    id,
                    label,
                    spoken: format!("{label} {value}").into(),
                    value,
                    note: None,
                    kind: StatusKind::Neutral,
                });
            }
        }
        stats
    }

    fn render_breakdown(inspector: &Inspector, cx: &Context<Self>) -> Option<AnyElement> {
        let breakdown = &inspector.breakdown;
        let eval_stats = Self::eval_stat_items(inspector);
        if eval_stats.is_empty() && breakdown.harnesses.is_empty() && breakdown.committed.is_empty()
        {
            return None;
        }
        Some(
            v_flex()
                .id("evals-breakdown")
                .gap_3()
                .when(!eval_stats.is_empty(), |this| {
                    this.child(
                        h_flex()
                            .id("evals-stat-bar")
                            .flex_wrap()
                            .items_start()
                            .gap_x_8()
                            .gap_y_3()
                            .pt_3()
                            .border_t_1()
                            // A rule below only when something follows it.
                            .when(
                                !breakdown.harnesses.is_empty() || !breakdown.committed.is_empty(),
                                |this| this.pb_3().border_b_1(),
                            )
                            .border_color(cx.theme().border)
                            .children(
                                eval_stats
                                    .iter()
                                    .map(|stat| stat_item(stat, stat_value(stat, cx), cx)),
                            ),
                    )
                })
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
                            .children(breakdown.committed.iter().enumerate().map(
                                |(index, line)| {
                                    muted_line(("evals-committed", index), line.clone(), cx)
                                },
                            )),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_static_checks(
        &self,
        inspector: &Inspector,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let breakdown = &inspector.breakdown;
        let static_stats: Vec<_> = breakdown
            .stats
            .iter()
            .filter(|stat| Self::is_static_check(stat))
            .collect();
        if static_stats.is_empty() {
            return None;
        }
        let items = static_stats.into_iter().map(|stat| {
            let value = if stat.id == "evals-quality" && breakdown.see_checks {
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
        Some(
            v_flex()
                .id("evals-static-checks")
                .test_support()
                .role(Role::Group)
                .aria_label(copy::STATIC_CHECKS)
                .w_full()
                .gap_3()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(copy::STATIC_CHECKS),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_start()
                        .gap_x_8()
                        .gap_y_3()
                        .children(items),
                )
                .when(
                    self.open.checks && !inspector.quality_fixes.is_empty(),
                    |this| this.child(Self::render_quality_fixes(&inspector.quality_fixes, cx)),
                )
                .when(
                    self.open.security && !inspector.security_flags.is_empty(),
                    |this| this.child(Self::render_security_flags(&inspector.security_flags, cx)),
                )
                .into_any_element(),
        )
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
        if let Some(strip) = inspector.running.as_ref() {
            if !strip.cases.is_empty() {
                return Some(self.render_live_cases(strip, cx));
            }
            if !inspector.planned_cases.is_empty() {
                return Some(Self::render_planned_cases(&inspector.planned_cases, cx));
            }
            return None;
        }
        let failures = inspector.failures.as_ref();
        let tests = inspector.tests.as_ref();
        if failures.is_none() && tests.is_none() {
            if inspector.planned_cases.is_empty() {
                return None;
            }
            return Some(Self::render_planned_cases(&inspector.planned_cases, cx));
        }
        let failed_count: usize = failures.map_or(0, |(_, groups)| {
            groups.iter().map(|group| group.rows.len()).sum()
        });
        let passed_count = tests.map_or(0, |tests| {
            tests.rows.iter().filter(|row| row.passed).count()
        });
        let heading_text = failures.map_or(copy::CASES, |(heading, _)| *heading);
        // Default to Passed when nothing failed, and Failed when failures need attention.
        // With nothing failed the tabs are gone, so a choice of Failed made before no longer holds.
        let show_passed =
            tests.is_some() && (failed_count == 0 || self.open.tests.unwrap_or(false));
        // Hide the segmented tabs when nothing failed so there is no empty Failed (0) tab.
        let control = (failed_count > 0 && tests.is_some()).then(|| {
            TabBar::new("evals-cases-tabs")
                .segmented()
                .small()
                .selected_index(usize::from(!show_passed))
                .child(Tab::new().label(copy::passed_tab(passed_count)))
                .child(Tab::new().label(copy::failed_tab(failed_count)))
                .on_click(cx.listener(|this, index: &usize, _, cx| {
                    this.open.tests = Some(*index == 0);
                    cx.notify();
                }))
        });
        let empty_failures = if inspector.stopped.is_some() {
            copy::NO_FAILURES_SO_FAR
        } else {
            copy::NO_CASE_FAILED
        };
        let body = if show_passed {
            tests.map(|tests| Self::render_test_rows(tests, failed_count > 0, cx))
        } else {
            Some(failures.map_or_else(
                || muted_line("evals-no-failures", empty_failures, cx).into_any_element(),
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
                            heading("evals-failures-heading", heading_text, 2)
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .children(control),
                )
                .children(body)
                .into_any_element(),
        )
    }

    fn render_live_failed_case(
        &self,
        current_fail: usize,
        case: &run_strip::LiveCaseRow,
        trailing: Option<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let group = FailureGroup {
            case_id: case.case_id.clone(),
            name: case.name.to_string(),
            tag: case.tag,
            reasons: case.reasons.clone(),
            try_index: case.try_index,
        };
        let open = case
            .try_index
            .map(|comparison| (group.see_label(copy::SEE_A_TRY).into(), comparison));
        v_flex()
            .id(("evals-run-failure", current_fail))
            .test_support()
            .role(Role::Group)
            .aria_label(case.label.clone())
            .px_2p5()
            .py_1p5()
            .rounded_md()
            .bg(theme.danger.opacity(0.06))
            .border_1()
            .border_color(theme.danger.opacity(0.22))
            .gap_1()
            .child(Self::render_case_row(
                ("evals-run-see-try", current_fail),
                &case.name,
                case.tag,
                Some(
                    Icon::new(IconName::CircleX)
                        .size_3p5()
                        .flex_none()
                        .text_color(theme.danger)
                        .into_any_element(),
                ),
                trailing,
                open,
                cx,
            ))
            .children(
                self.render_reasons(current_fail, &group, cx)
                    .map(|reason| div().pl_6().child(reason)),
            )
            .into_any_element()
    }

    fn render_live_case_row(
        &self,
        index: usize,
        fail_index: &mut usize,
        case: &run_strip::LiveCaseRow,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let trailing = (!case.summary.is_empty()).then(|| {
            div()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(case.summary.clone())
                .into_any_element()
        });
        match case.state {
            run_strip::LiveCaseState::Failed => {
                let current_fail = *fail_index;
                *fail_index += 1;
                self.render_live_failed_case(current_fail, case, trailing, cx)
            }
            run_strip::LiveCaseState::Passed => v_flex()
                .id(("evals-live-case", index))
                .test_support()
                .role(Role::Group)
                .aria_label(case.label.clone())
                .child(Self::render_case_row(
                    ("evals-live-case-row", index),
                    &case.name,
                    case.tag,
                    Some(
                        Icon::new(IconName::CircleCheck)
                            .size_3p5()
                            .flex_none()
                            .text_color(theme.success)
                            .into_any_element(),
                    ),
                    trailing,
                    None,
                    cx,
                ))
                .into_any_element(),
            run_strip::LiveCaseState::Pending => {
                let dot = div()
                    .size_3p5()
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_none()
                    .child(
                        div()
                            .size(px(11.))
                            .rounded_full()
                            .border_1()
                            .border_color(theme.muted_foreground)
                            .opacity(0.45),
                    )
                    .into_any_element();
                v_flex()
                    .id(("evals-live-case", index))
                    .test_support()
                    .role(Role::Group)
                    .aria_label(case.label.clone())
                    .text_color(theme.muted_foreground)
                    .child(Self::render_case_row(
                        ("evals-live-case-row", index),
                        &case.name,
                        case.tag,
                        Some(dot),
                        None,
                        None,
                        cx,
                    ))
                    .into_any_element()
            }
        }
    }

    fn render_live_cases(&self, strip: &RunningStrip, cx: &Context<Self>) -> AnyElement {
        let progress_label = format!("{} of {} checked", strip.checked_cases, strip.cases.len());
        let mut fail_index = 0usize;
        let rows: Vec<AnyElement> = strip
            .cases
            .iter()
            .enumerate()
            .map(|(index, case)| self.render_live_case_row(index, &mut fail_index, case, cx))
            .collect();
        v_flex()
            .id("evals-failures")
            .test_support()
            .role(Role::Group)
            .aria_label(copy::CASES)
            .gap_2()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .child(
                        heading("evals-failures-heading", copy::CASES, 2)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(progress_label),
                    ),
            )
            .child(v_flex().id("evals-live-cases").gap_1().children(rows))
            .into_any_element()
    }

    fn render_planned_cases(cases: &[copy::PlannedCase], cx: &Context<Self>) -> AnyElement {
        let count_label = copy::tests(cases.len());
        v_flex()
            .id("evals-failures")
            .test_support()
            .role(Role::Group)
            .aria_label(copy::CASES)
            .gap_2()
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .child(
                        heading("evals-failures-heading", copy::CASES, 2)
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(count_label),
                    ),
            )
            .child(
                v_flex()
                    .id("evals-planned-cases")
                    .children(cases.iter().enumerate().map(|(index, case)| {
                        let dot = div()
                            .size_3p5()
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_none()
                            .child(
                                div()
                                    .size(px(11.))
                                    .rounded_full()
                                    .border_1()
                                    .border_color(cx.theme().muted_foreground)
                                    .opacity(0.6),
                            )
                            .into_any_element();
                        v_flex()
                            .id(("evals-test", index))
                            .test_support()
                            .role(Role::Group)
                            .aria_label(case.label.clone())
                            .child(Self::render_case_row(
                                ("evals-test-row", index),
                                &case.name,
                                case.tag,
                                Some(dot),
                                None,
                                None,
                                cx,
                            ))
                    })),
            )
            .into_any_element()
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

    fn render_test_rows(tests: &Tests, only_passed: bool, cx: &Context<Self>) -> AnyElement {
        let rows: Vec<_> = tests
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !only_passed || row.passed)
            .collect();
        if rows.is_empty() {
            return muted_line("evals-no-passed", "No cases passed.", cx).into_any_element();
        }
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
            .children(rows.into_iter().map(|(index, row)| {
                let (icon, tone) = pass_icon(row.passed);
                let color = if tone == Tone::Success {
                    cx.theme().success
                } else {
                    cx.theme().danger
                };
                let name: SharedString = row.name.clone().into();
                let trailing = tests
                    .marks
                    .then(|| small_harness_icon(row.harness, cx).into_any_element());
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
                        trailing,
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

    fn render_try_toolbar(&self, tries: &TryModel, index: usize, cx: &Context<Self>) -> AnyElement {
        let total = tries.current.len();
        self.window_drag
            .apply(h_flex().id("evals-try-toolbar"))
            .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
            .flex_none()
            .px(px(tokens::PAGE_GUTTER))
            .gap_2()
            .items_center()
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
                .child(self.render_try_toolbar(tries, viewer.index, cx))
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

    /// The inspector's main and side sections, answer first. While a run goes, the run progress
    /// card leads above the cases list, while SKILL.md lint, automation, and metadata live in
    /// the right rail (or stack below on compact widths).
    fn inspector_columns(
        &self,
        inspector: &Inspector,
        cx: &Context<Self>,
    ) -> (Vec<AnyElement>, Vec<AnyElement>) {
        let strip = self.render_run_strip(inspector, cx);
        let callout = inspector
            .callout
            .as_ref()
            .map(|callout| self.render_callout(callout, cx));
        let mut main = Vec::new();
        let running_here = self
            .current_run(cx)
            .is_some_and(|run| run.resource_id == inspector.resource_id);
        if running_here {
            let running_card = Self::detail_card("evals-running-card", cx)
                .children(strip)
                .children(callout);
            main.push(running_card.into_any_element());
        } else {
            // Avoid two competing inline run actions when both quick-run and stale are present.
            let run_standard = inspector
                .stale
                .is_none()
                .then(|| {
                    inspector
                        .quick
                        .as_ref()
                        .and_then(|quick| quick.run_standard.clone())
                })
                .flatten();
            main.push(
                Self::detail_card("evals-results-card", cx)
                    .child(Self::render_headline(inspector, cx))
                    .children(run_standard.map(|label| self.render_run_standard(label, cx)))
                    .children(strip)
                    .children(
                        inspector
                            .stale
                            .as_ref()
                            .map(|stale| self.render_stale(stale, cx)),
                    )
                    .children(callout)
                    .children(Self::render_breakdown(inspector, cx))
                    .into_any_element(),
            );
        }
        let cases = self.render_cases(inspector, cx);
        let attempts = self.render_attempts(cx);
        let grid = inspector
            .grid
            .as_ref()
            .map(|grid| Self::render_grid(grid, cx));
        if cases.is_some() || attempts.is_some() || grid.is_some() {
            main.push(
                Self::detail_card("evals-cases-card", cx)
                    .children(cases)
                    .children(attempts)
                    .children(grid)
                    .into_any_element(),
            );
        }
        let mut side = Vec::new();
        if let Some(static_checks) = self.render_static_checks(inspector, cx) {
            side.push(
                Self::detail_card("evals-static-card", cx)
                    .child(static_checks)
                    .into_any_element(),
            );
        }
        if let Some(checks) = automatic_runs(self, inspector, &cx.weak_entity(), cx) {
            side.push(
                Self::detail_card("evals-auto-card", cx)
                    .child(checks)
                    .into_any_element(),
            );
        }
        if !inspector.footer.is_empty() {
            main.push(Self::render_footer(&inspector.footer, cx));
        }
        (main, side)
    }

    fn render_inspector(
        &self,
        page: &EvalsPage,
        compact: bool,
        two_column_detail: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(inspector) = &page.inspector else {
            return div().flex_1().into_any_element();
        };
        // The trial viewer replaces the inspector: what it covers is not drawn, so no hidden
        // control stays in reach of the keyboard or a screen reader. The scroll handle keeps
        // the inspector's place for when the viewer closes.
        let viewer = self.render_try_viewer(inspector, cx);
        let covered = viewer.is_some();
        let (main, side) = if covered {
            (Vec::new(), Vec::new())
        } else {
            self.inspector_columns(inspector, cx)
        };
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
                    .children(self.render_banners(cx))
            })
            .when(!covered, |this| {
                let content = if two_column_detail && !side.is_empty() {
                    h_flex()
                        .w_full()
                        .max_w(px(INSPECTOR_MAX_WIDTH))
                        .px(px(tokens::PAGE_GUTTER))
                        .py_6()
                        .gap_5()
                        .items_start()
                        .child(v_flex().flex_1().min_w_0().gap_4().children(main))
                        .child(
                            v_flex()
                                .w(px(DETAIL_SIDEBAR_WIDTH))
                                .flex_none()
                                .gap_4()
                                .children(side),
                        )
                        .into_any_element()
                } else {
                    let side_section = (!side.is_empty()).then(|| {
                        if !compact && side.len() > 1 {
                            h_flex()
                                .w_full()
                                .gap_4()
                                .items_stretch()
                                .children(
                                    side.into_iter()
                                        .map(|card| div().flex_1().min_w_0().child(card)),
                                )
                                .into_any_element()
                        } else {
                            v_flex().w_full().gap_4().children(side).into_any_element()
                        }
                    });
                    v_flex()
                        .w_full()
                        .max_w(px(INSPECTOR_MAX_WIDTH))
                        .px(px(tokens::PAGE_GUTTER))
                        .py_6()
                        .gap_4()
                        .children(main)
                        .children(side_section)
                        .into_any_element()
                };
                this.child(
                    div()
                        .id("evals-inspector-body")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.inspector_scroll)
                        .child(content),
                )
            })
            .when(!covered, |this| {
                this.vertical_scrollbar(&self.inspector_scroll)
            })
            .children(viewer)
            .into_any_element()
    }

    fn render_loading_row(index: usize, width: f32, compact: bool, cx: &App) -> AnyElement {
        let base = div().w_full().px_4().py_3().when(index > 0, |this| {
            this.border_t_1().border_color(cx.theme().border)
        });
        if compact {
            return base
                .child(
                    v_flex()
                        .w_full()
                        .gap_2()
                        .child(Skeleton::new().w(px(width)).h_4())
                        .child(Skeleton::new().secondary().w(px(120.)).h_3p5()),
                )
                .into_any_element();
        }
        base.child(
            h_flex()
                .w_full()
                .gap_4()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Skeleton::new().w(px(width)).h_4()),
                )
                .child(
                    div()
                        .w(px(OVERVIEW_STATUS_WIDTH))
                        .flex_none()
                        .child(Skeleton::new().secondary().w(px(108.)).h_4()),
                )
                .child(
                    div()
                        .w(px(OVERVIEW_RESULT_WIDTH))
                        .flex_none()
                        .child(Skeleton::new().secondary().w(px(64.)).h_4()),
                )
                .child(
                    div()
                        .w(px(OVERVIEW_LAST_RUN_WIDTH))
                        .flex_none()
                        .child(Skeleton::new().secondary().w(px(68.)).h_3p5()),
                ),
        )
        .into_any_element()
    }

    fn render_loading(compact: bool, cx: &App) -> AnyElement {
        const ROW_NAME_WIDTHS: [f32; 5] = [148., 116., 172., 132., 160.];
        let rows = ROW_NAME_WIDTHS
            .into_iter()
            .enumerate()
            .map(|(index, width)| Self::render_loading_row(index, width, compact, cx));
        v_flex()
            .id("evals-loading")
            .test_support()
            .role(Role::Status)
            .aria_label(copy::LOADING)
            .w_full()
            .max_w(px(INSPECTOR_MAX_WIDTH))
            .px(px(tokens::PAGE_GUTTER))
            .py_6()
            .gap_4()
            .child(
                h_flex()
                    .gap_2()
                    .children([64., 124., 82.].into_iter().map(|width| {
                        Skeleton::new()
                            .secondary()
                            .w(px(width))
                            .h(px(28.))
                            .rounded(cx.theme().radius_lg)
                    })),
            )
            .child(
                v_flex()
                    .w_full()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().colors.list)
                    .when(!compact, |this| {
                        this.child(
                            h_flex()
                                .w_full()
                                .gap_4()
                                .px_4()
                                .py_2p5()
                                .border_b_1()
                                .border_color(cx.theme().border)
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Skeleton::new().secondary().w(px(36.)).h_3()),
                                )
                                .child(
                                    div()
                                        .w(px(OVERVIEW_STATUS_WIDTH))
                                        .flex_none()
                                        .child(Skeleton::new().secondary().w(px(44.)).h_3()),
                                )
                                .child(
                                    div()
                                        .w(px(OVERVIEW_RESULT_WIDTH))
                                        .flex_none()
                                        .child(Skeleton::new().secondary().w(px(44.)).h_3()),
                                )
                                .child(
                                    div()
                                        .w(px(OVERVIEW_LAST_RUN_WIDTH))
                                        .flex_none()
                                        .child(Skeleton::new().secondary().w(px(52.)).h_3()),
                                ),
                        )
                    })
                    .children(rows),
            )
            .into_any_element()
    }

    fn render_body(
        &self,
        compact: bool,
        two_column_detail: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        // No harness to run in, or no skill: said before Set up evals, which needs both.
        if let Some(empty) = self.empty_state(cx) {
            let view = cx.weak_entity();
            // A direct child of the page's column, as on Usage and Skills, so the empty state
            // (`flex_1`) fills the height under the toolbar and centres in it.
            return v_flex()
                .size_full()
                .min_h_0()
                .child(self.render_title_toolbar(cx))
                .children(self.render_banners(cx))
                .child(crate::features::harness_page_empty::harness_page_empty(
                    "evals-empty-state",
                    empty,
                    move |_, cx| {
                        let _ = view.update(cx, |_, cx| {
                            cx.emit(super::evals_view::EvalsViewEvent::ManageHarnesses);
                        });
                    },
                ))
                .into_any_element();
        }
        // Not set up: Set up evals comes first, whichever way the person came in.
        if let Some((setup, _)) = &self.setup {
            return self.with_title_toolbar(setup.clone().into_any_element(), cx);
        }
        let Some(page) = self.page.clone() else {
            if self.read_failed {
                return self.with_title_toolbar(
                    load_failed(
                        "evals-error",
                        copy::LOAD_FAILED,
                        "evals-retry",
                        cx.listener(|this, _, _, cx| this.retry_first_read(cx)),
                    )
                    .into_any_element(),
                    cx,
                );
            }
            return self.with_title_toolbar(Self::render_loading(compact, cx), cx);
        };
        self.render_page(&page, compact, two_column_detail, cx)
    }

    fn render_page(
        &self,
        page: &EvalsPage,
        compact: bool,
        two_column_detail: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        // A Library without a skill shows the empty state before the page (`render_body`).
        if page.groups.is_empty() {
            return self.with_title_toolbar(self.render_picker_page(page, compact, cx), cx);
        }
        if page.inspector.is_some() {
            self.render_inspector(page, compact, two_column_detail, cx)
        } else {
            self.render_overview(page, compact, cx)
        }
    }
}

impl Render for EvalsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = window.viewport_size().width;
        self.columns.set(if width >= px(THREE_COLUMNS_FROM) {
            tokens::RESOURCE_GRID_COLUMNS_U16
        } else if width >= px(TWO_COLUMNS_FROM) {
            2
        } else {
            1
        });
        self.sync_setup(cx);
        self.derive_if_runs_moved(cx);
        // The shared history follows the selection, outside this frame.
        if self.attempts_to_open(cx).is_some() {
            cx.defer_in(window, |this, _, cx| this.sync_attempts(cx));
        }
        if let Some(page) = self.page.as_ref().filter(|page| !page.picker.is_empty()) {
            if page.groups.is_empty() {
                self.picker_search_state(window, cx);
            } else {
                self.picker_state(window, cx);
            }
        }
        div()
            .id("evals-route")
            .test_support()
            .role(Role::Main)
            .aria_label(copy::PAGE_TITLE)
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
                width < px(tokens::PAGE_COMPACT_WIDTH),
                width >= px(DETAIL_TWO_COLUMNS_FROM),
                cx,
            ))
    }
}
