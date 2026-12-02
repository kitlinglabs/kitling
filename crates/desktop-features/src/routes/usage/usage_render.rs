//! Lays out the Usage page: a centred column with the period control, then any notice, the
//! headline over one bar per harness of what loads at session start (each part's tokens printed
//! in its stretch), What you can trim as one table per tab, Instructions, and the footnote.
//! All copy comes from [`super::usage_presenters`].

use super::usage_presenters::{
    self as copy, BarSegment, ChangeDirection, ContextChange, ContextSummary, HarnessBar, Headline,
    InstructionRow, PERIODS, Trend, TrimColumns, TrimGroup, TrimGroupKind, TrimRow, TrimSection,
    UsageNotice, UsagePage,
};
use super::usage_view::{TrimSort, UsageView, UsageViewEvent};
use crate::features::harness_icons::{
    icon as harness_icon, icon_with_size as harness_icon_with_size,
};
use crate::features::resource_components::resource_kind_icon;
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, toolbar_button};
use desktop_ui::primitives::error_state::ErrorState;
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::primitives::status::announce;
use desktop_ui::tokens;
use domain::identifiers::ResourceId;
use gpui::{
    AnyElement, App, Context, FontWeight, Hsla, IntoElement, Render, Role, SharedString, Window,
    div, prelude::*, px, relative,
};
use gpui_base::{TestSupportExt as _, Toolbar};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
    alert::Alert,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    group_box::{GroupBox, GroupBoxVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    skeleton::Skeleton,
    spinner::Spinner,
    tab::{Tab, TabBar},
    table::{Table, TableBody, TableCell, TableHead, TableHeader, TableRow},
    tooltip::Tooltip,
    v_flex,
};
use std::collections::BTreeSet;

/// The page column's widest extent.
const PAGE_MAX_WIDTH: f32 = 960.;
/// A row's name column; the bar takes what is left.
const ROW_NAME_WIDTH: f32 = 240.;
/// A row's right-aligned token column.
const ROW_TOKENS_WIDTH: f32 = 104.;
/// What you can trim's fixed columns: the checkbox, the detail (trend and words), Every session
/// (its bar and number), Each use, and the ⋯ menu. The name takes what is left.
const TRIM_SELECT_WIDTH: f32 = 36.;
const TRIM_DETAIL_WIDTH: f32 = 140.;
const TRIM_EVERY_SESSION_WIDTH: f32 = 112.;
const TRIM_EACH_USE_WIDTH: f32 = 128.;
const MENU_WIDTH: f32 = 44.;
/// The Type column: its icon and name, or its icon alone in a narrow window (see
/// [`TYPE_LABELS_MIN_WINDOW_WIDTH`]).
const TRIM_TYPE_WIDTH: f32 = 104.;
const TRIM_TYPE_ICON_WIDTH: f32 = 48.;
/// The narrowest window whose trim table names each type beside its icon; narrower, the icon
/// alone leaves the name its room.
const TYPE_LABELS_MIN_WINDOW_WIDTH: f32 = 1_100.;
/// A harness icon beside a detail's count.
const DETAIL_ICON_SIZE: f32 = 14.;
/// The listing bar beside each row's Every session number, and that number's width.
const TRIM_LISTING_BAR_WIDTH: f32 = 40.;
const TRIM_LISTING_WIDTH: f32 = 44.;
/// A harness bar's name column and total column.
const HARNESS_NAME_WIDTH: f32 = 120.;
const HARNESS_TOTAL_WIDTH: f32 = 48.;
/// The suggested part of a bar: its colour at this opacity inside an outline of the full colour,
/// so it differs by lightness as well as by its legend entry.
const SUGGESTED_FILL_OPACITY: f32 = 0.35;
/// Instructions' columns: the name and harnesses, the length in lines, what it adds to every
/// session, and Edit. The length bar takes what is left.
const INSTRUCTION_NAME_WIDTH: f32 = 260.;
const INSTRUCTION_LENGTH_WIDTH: f32 = 96.;
const INSTRUCTION_TOKENS_WIDTH: f32 = 88.;
const EDIT_WIDTH: f32 = 44.;
/// A trim row's height: one line, or two for a suggested row's reason.
const TRIM_ROW_HEIGHT: f32 = 32.;
/// A harness bar's change column, drawn when any harness has a baseline.
const HARNESS_CHANGE_WIDTH: f32 = 64.;
/// Row bars, and the taller bar of what loads at session start, tall enough for its numbers.
const BAR_HEIGHT: f32 = 6.;
const CONTEXT_BAR_HEIGHT: f32 = 20.;
/// The relative luminance above which a stretch's number is black, below it white: where the
/// two contrast alike, so either is the better one.
const DARK_LABEL_LUMINANCE: f32 = 0.179;
/// A trend's height and the width of each of its bars.
const TREND_HEIGHT: f32 = 16.;
const TREND_BAR_WIDTH: f32 = 4.;
const TREND_GAP: f32 = 2.;
/// A trend's whole width, reserved in Used even when a row draws none (loads without their own
/// times), so its words line up.
#[allow(
    clippy::cast_precision_loss,
    reason = "LOAD_BUCKETS is a small bar count"
)]
const TREND_WIDTH: f32 = ((engine::insights::usage_overview::LOAD_BUCKETS - 1) as f32).mul_add(
    TREND_GAP,
    engine::insights::usage_overview::LOAD_BUCKETS as f32 * TREND_BAR_WIDTH,
);
/// The surface gap between the context bar's segments.
const SEGMENT_GAP: f32 = 2.;
/// A neutral bar's fill, as an opacity of the muted foreground: an Instruction within the
/// guidance.
const NEUTRAL_BAR_OPACITY: f32 = 0.7;
/// Placeholder rows for the trim groups still to come while history is read.
const TRIM_PLACEHOLDER_BANDS: usize = 2;
/// Placeholder rows per section while the first read runs.
const SKELETON_ROWS: usize = 3;

/// Whether the header offers the period: without a Library, or with no usage to read, a period
/// changes nothing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PeriodControl {
    Shown,
    Hidden,
}

impl PeriodControl {
    fn for_page(has_library: bool, page: Option<&UsagePage>) -> Self {
        if !has_library || page.is_some_and(|page| page.notice == Some(UsageNotice::Unavailable)) {
            Self::Hidden
        } else {
            Self::Shown
        }
    }
}

impl UsageView {
    fn header(&self, period_control: PeriodControl, cx: &Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        h_flex()
            .id("usage-header")
            .w_full()
            .justify_between()
            .items_center()
            .gap_4()
            .child(
                div()
                    .id("usage-title")
                    .test_support()
                    .role(Role::Heading)
                    .aria_label(copy::PAGE_TITLE)
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(copy::PAGE_TITLE),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    // The first read shows skeletons; one for a new period keeps the numbers
                    // and says so.
                    .children(
                        self.read
                            .is_loading_another_period(self.period)
                            .then(|| RefreshStatus::updating("usage-updating", copy::UPDATING)),
                    )
                    // A refresh that failed keeps the numbers and says so in the same spot.
                    .children(
                        self.read
                            .error()
                            .filter(|_| self.read.shown_for(self.period).is_some())
                            .map(|_| {
                                let view = view.clone();
                                RefreshStatus::failed(
                                    "usage-refresh-failed",
                                    copy::REFRESH_FAILED,
                                    Button::new("usage-refresh-retry")
                                        .label(copy::TRY_AGAIN)
                                        .on_click(move |_, _, cx| {
                                            let _ = view.update(cx, Self::refresh);
                                        }),
                                )
                            }),
                    )
                    .when(period_control == PeriodControl::Shown, |controls| {
                        controls.child(
                            TabBar::new("usage-period")
                                .segmented()
                                .when_some(
                                    PERIODS.iter().position(|period| *period == self.period),
                                    TabBar::selected_index,
                                )
                                .children(
                                    PERIODS
                                        .map(|period| Tab::new().label(copy::period_label(period))),
                                )
                                .on_click(move |index, _, cx| {
                                    if let Some(period) = PERIODS.get(*index).copied() {
                                        let _ = view
                                            .update(cx, |view, cx| view.choose_period(period, cx));
                                    }
                                }),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The page's first answer: the headline, then one bar per harness of what it loads at
    /// session start, and their legend.
    fn context(
        headline: Option<&Headline>,
        context: Option<&ContextSummary>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let headline_label = headline.map_or_else(SharedString::default, |headline| {
            SharedString::from(format!("{}. {}", headline.title, headline.detail))
        });
        v_flex()
            .id("usage-context")
            .test_support()
            .role(Role::Group)
            .aria_label(headline_label)
            .gap_3()
            .children(headline.map(|headline| {
                v_flex()
                    .id("usage-headline")
                    .test_support()
                    .gap_1()
                    .child(
                        div()
                            .id("usage-headline-title")
                            .test_support()
                            .role(Role::Heading)
                            .aria_label(SharedString::from(headline.title.clone()))
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(headline.warning, |title| title.text_color(theme.warning))
                            .child(headline.title.clone()),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(headline.detail.clone()),
                    )
            }))
            .children(context.map(|context| Self::context_panel(context, cx)))
            .into_any_element()
    }

    /// One bar per harness on one scale, and the legend.
    fn context_panel(context: &ContextSummary, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let any_change = context.bars.iter().any(|bar| bar.change.is_some());
        let bars = v_flex()
            .id("usage-context-bars")
            .test_support()
            .gap_2()
            .children(
                context
                    .bars
                    .iter()
                    .map(|bar| harness_bar(bar, any_change, cx)),
            );
        let legend = h_flex()
            .id("usage-context-legend")
            .gap_4()
            .flex_wrap()
            .children(context.legend.iter().map(|entry| {
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_sm()
                    .child(
                        swatch(entry.part, entry.suggested, cx)
                            .size(px(8.))
                            .rounded_xs(),
                    )
                    .child(div().text_color(theme.muted_foreground).child(entry.label))
            }));
        panel(
            "usage-context-panel",
            v_flex().gap_3().child(legend).child(bars),
            cx,
        )
    }

    /// What you can trim: while history is read, a status line; the groups as tabs; the shown
    /// group's description and table; then Show all, the selection bar, and how much a capped
    /// group shows.
    fn trim(&self, trim: &TrimSection, unavailable: bool, cx: &Context<Self>) -> AnyElement {
        let (heading, description) = if unavailable {
            (copy::COST_HEADING, copy::COST_DESCRIPTION)
        } else {
            (copy::TRIM_HEADING, copy::TRIM_DESCRIPTION)
        };
        let kinds = trim
            .groups
            .iter()
            .map(|group| group.kind)
            .collect::<Vec<_>>();
        let shown = self
            .trim_tab_among(&kinds)
            .and_then(|kind| trim.groups.iter().find(|group| group.kind == kind));
        let view = cx.weak_entity();
        // One group has nothing to switch to: its own line says what it holds.
        let tabs = (trim.groups.len() > 1).then(|| {
            let theme = cx.theme();
            TabBar::new("usage-trim-tabs")
                .underline()
                .when_some(
                    shown.and_then(|shown| kinds.iter().position(|kind| *kind == shown.kind)),
                    TabBar::selected_index,
                )
                .children(trim.groups.iter().map(|group| {
                    Tab::new().label(group.heading).suffix(
                        div()
                            .pl_1()
                            .text_color(theme.muted_foreground)
                            .child(group.count.clone()),
                    )
                }))
                .on_click(move |index, _, cx| {
                    if let Some(kind) = kinds.get(*index).copied() {
                        let _ = view.update(cx, |view, cx| view.choose_trim_tab(kind, cx));
                    }
                })
        });
        section(
            "usage-trim",
            heading,
            description,
            panel(
                "usage-trim-panel",
                v_flex()
                    .gap_3()
                    .children(trim.status.as_ref().map(|status| trim_status(status, cx)))
                    .children(tabs)
                    .children(shown.map(|group| self.trim_group(group, trim.columns, cx)))
                    .children(trim.status.is_some().then(|| trim_placeholders(cx))),
                cx,
            ),
            cx,
        )
    }

    /// The shown group: its description, its table (sorted as the person chose), Show all, the
    /// selection bar in Suggested to delete, and how much a capped group shows.
    fn trim_group(
        &self,
        group: &TrimGroup,
        columns: TrimColumns,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let kind = group.kind;
        let slug = kind.slug();
        let selecting = kind == TrimGroupKind::Suggested;
        // The sorted orders were worked out when the page was derived.
        let rows = match self.trim_sort {
            Some(TrimSort::EverySession) => group
                .by_every_session
                .iter()
                .map(|&place| &group.rows[place])
                .collect::<Vec<_>>(),
            Some(TrimSort::EachUse) => group
                .by_each_use
                .iter()
                .map(|&place| &group.rows[place])
                .collect(),
            None => group.rows.iter().collect(),
        };
        let show_all = self.trim_show_all.contains(&kind);
        let shown = if show_all {
            rows.len()
        } else {
            copy::TRIM_ROWS_SHOWN.min(rows.len())
        };
        let trend_slot = group
            .rows
            .iter()
            .any(|row| matches!(row.trend, Trend::Bars(_)));
        let table = Table::new()
            .small()
            .accessibility_label(SharedString::from(group.title.clone()))
            .rounded(theme.radius)
            .child(TableHeader::new().child(self.trim_header(kind, columns, cx)))
            .child(
                TableBody::new().children(rows.iter().take(shown).flat_map(|row| {
                    let open = self.row_actions.as_ref() == Some(&row.resource_id);
                    std::iter::once(self.trim_row(row, columns, selecting, trend_slot, cx))
                        .chain(open.then(|| Self::row_actions_line(row, cx)))
                })),
            );
        let mut content = v_flex()
            .id(SharedString::from(format!("usage-trim-{slug}")))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(group.title.clone()))
            .gap_2()
            .children(group.description.as_ref().map(|description| {
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(description.clone())
            }))
            .when(!group.reasons.is_empty(), |this| {
                this.child(Self::trim_reasons(slug, &group.reasons, cx))
            })
            .child(table);
        if group.rows.len() > copy::TRIM_ROWS_SHOWN {
            let view = cx.weak_entity();
            content = content.child(
                h_flex().child(
                    Button::new(SharedString::from(format!("usage-trim-show-all-{slug}")))
                        .link()
                        .small()
                        .label(if show_all {
                            SharedString::from(copy::SHOW_FEWER)
                        } else {
                            SharedString::from(group.show_all.clone())
                        })
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |view, cx| {
                                view.show_all_in(kind, !show_all, cx);
                            });
                        }),
                ),
            );
        }
        if selecting && !self.selected.is_empty() {
            content = content.child(self.selection_bar(cx));
        }
        if let Some(showing) = &group.showing {
            let showing = SharedString::from(showing.clone());
            content = content.child(
                div()
                    .id(SharedString::from(format!("usage-trim-showing-{slug}")))
                    .test_support()
                    .role(Role::Status)
                    .aria_label(showing.clone())
                    .child(announce(
                        SharedString::from(format!("usage-trim-showing-{slug}")),
                        showing.clone(),
                    ))
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(showing),
            );
        }
        content.into_any_element()
    }

    /// Why a group's rows have no verdict: one short muted line a reason, bulleted when there
    /// are several.
    fn trim_reasons(
        slug: &'static str,
        reasons: &[String],
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let bullet = if reasons.len() > 1 { "• " } else { "" };
        v_flex()
            .id(SharedString::from(format!("usage-trim-reasons-{slug}")))
            .test_support()
            .role(Role::List)
            .aria_label("Why")
            .gap_1()
            .children(reasons.iter().enumerate().map(|(index, reason)| {
                let reason = SharedString::from(reason.clone());
                div()
                    .id((slug, index))
                    .test_support()
                    .role(Role::ListItem)
                    .aria_label(reason.clone())
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(format!("{bullet}{reason}"))
            }))
    }

    /// The column names: Select all in Suggested to delete, Name, the group's detail column,
    /// then Every session and Each use, which sort the table largest first.
    fn trim_header(
        &self,
        kind: TrimGroupKind,
        columns: TrimColumns,
        cx: &Context<Self>,
    ) -> TableRow {
        let theme = cx.theme();
        let sort_head = |id: &'static str, label: &'static str, sort: TrimSort, width: f32| {
            let view = cx.weak_entity();
            let active = self.trim_sort == Some(sort);
            fixed_head(width)
                .text_right()
                .accessibility_label(label)
                .child(
                    Button::new(id)
                        .ghost()
                        .xsmall()
                        .label(label)
                        .when(active, |button| button.icon(IconName::ArrowDown))
                        .accessibility_label(copy::sort_label(label, active))
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |view, cx| view.sort_trim(sort, cx));
                        }),
                )
        };
        let mut header = TableRow::new().text_xs().text_color(theme.muted_foreground);
        if kind == TrimGroupKind::Suggested {
            let view = cx.weak_entity();
            header = header.child(
                fixed_head(TRIM_SELECT_WIDTH).child(
                    Checkbox::new("usage-trim-select-all")
                        .small()
                        .accessibility_label(copy::SELECT_ALL)
                        .checked(self.all_selected())
                        .on_click(move |checked, _, cx| {
                            let checked = *checked;
                            let _ = view.update(cx, |view, cx| view.select_all(checked, cx));
                        }),
                ),
            );
        }
        header = header
            .child(
                TableHead::new()
                    .flex_1()
                    .min_w_0()
                    .accessibility_label(copy::NAME_COLUMN)
                    .child(copy::NAME_COLUMN),
            )
            .child(
                fixed_head(self.type_width())
                    .accessibility_label(copy::TYPE_COLUMN)
                    .child(copy::TYPE_COLUMN),
            );
        if columns.usage.is_shown() {
            header = header.child(
                fixed_head(TRIM_DETAIL_WIDTH)
                    .accessibility_label(kind.detail_column())
                    .child(kind.detail_column()),
            );
        }
        if columns.every_session.is_shown() {
            header = header.child(sort_head(
                "usage-trim-sort-every-session",
                copy::EVERY_SESSION_COLUMN,
                TrimSort::EverySession,
                TRIM_EVERY_SESSION_WIDTH,
            ));
        }
        header
            .child(sort_head(
                "usage-trim-sort-each-use",
                copy::EACH_USE_COLUMN,
                TrimSort::EachUse,
                TRIM_EACH_USE_WIDTH,
            ))
            .child(fixed_head(MENU_WIDTH).accessibility_label(copy::ACTIONS_COLUMN))
    }

    /// The Type column's width: its icon and name, or in a narrow window its icon alone.
    const fn type_width(&self) -> f32 {
        if self.type_labels {
            TRIM_TYPE_WIDTH
        } else {
            TRIM_TYPE_ICON_WIDTH
        }
    }

    /// A row's type: its icon and name, or in a narrow window its icon with the name as its
    /// tooltip. The cell says the name to a screen reader either way.
    fn type_cell(&self, row: &TrimRow, cx: &Context<Self>) -> TableCell {
        let kind = SharedString::from(row.kind);
        let labels = self.type_labels;
        fixed_cell(self.type_width())
            .accessibility_label(kind.clone())
            .child(
                h_flex()
                    .id(keyed_id(
                        "usage-trim-type",
                        row.resource_id.as_str().to_owned(),
                    ))
                    .min_w_0()
                    .gap_1p5()
                    .items_center()
                    .text_color(cx.theme().muted_foreground)
                    .child(Icon::new(resource_kind_icon(row.resource_kind)).size_4())
                    .map(|cell| {
                        if labels {
                            cell.child(div().truncate().child(kind))
                        } else {
                            cell.tooltip(move |window, cx| {
                                Tooltip::new(kind.clone()).build(window, cx)
                            })
                        }
                    }),
            )
    }

    /// One row: its checkbox in Suggested to delete; its name (opens it in the Library) and
    /// kind; the detail, after a trend in Used; what its listing costs every session, on the
    /// list's scale; what one use loads; and the ⋯ menu.
    fn trim_row(
        &self,
        row: &TrimRow,
        columns: TrimColumns,
        selecting: bool,
        trend_slot: bool,
        cx: &Context<Self>,
    ) -> TableRow {
        let theme = cx.theme();
        let mut line = TableRow::new().min_h(px(TRIM_ROW_HEIGHT));
        if selecting {
            let view = cx.weak_entity();
            let toggle_id = row.resource_id.clone();
            line = line.child(
                fixed_cell(TRIM_SELECT_WIDTH).child(
                    Checkbox::new(keyed_id(
                        "usage-trim-select",
                        row.resource_id.as_str().to_owned(),
                    ))
                    .small()
                    .accessibility_label(copy::select_row_label(&row.name))
                    .checked(self.selected.contains(&row.resource_id))
                    .on_click(move |checked, _, cx| {
                        let checked = *checked;
                        let _ = view.update(cx, |view, cx| {
                            view.set_selected(&toggle_id, checked, cx);
                        });
                    }),
                ),
            );
        }
        line = line.child(
            TableCell::new()
                .flex_1()
                .min_w_0()
                .child(Self::trim_name_cell(row, cx)),
        );
        line = line.child(self.type_cell(row, cx));
        if columns.usage.is_shown() {
            line = line.child(Self::trim_detail_cell(row, trend_slot, cx));
        }
        if columns.every_session.is_shown() {
            line = line.child(
                fixed_cell(TRIM_EVERY_SESSION_WIDTH)
                    .text_right()
                    .accessibility_label(row.listing_label.clone())
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            // An unknown listing size draws no bar, not an empty track.
                            .when(row.idle_tokens > 0, |cell| {
                                cell.child(
                                    h_flex()
                                        .w(px(TRIM_LISTING_BAR_WIDTH))
                                        .flex_shrink_0()
                                        .child(bar(
                                            row.fraction,
                                            if row.candidate {
                                                theme.progress_bar
                                            } else {
                                                theme.muted_foreground
                                            },
                                            cx,
                                        )),
                                )
                            })
                            .child(number_cell(row.listing.clone(), TRIM_LISTING_WIDTH)),
                    ),
            );
        }
        line.child(
            fixed_cell(TRIM_EACH_USE_WIDTH)
                .text_right()
                .text_color(theme.muted_foreground)
                .accessibility_label(row.each_use_label.clone())
                .child(row.each_use.clone()),
        )
        .child(
            fixed_cell(MENU_WIDTH)
                .text_right()
                .child(self.trim_menu(row, cx)),
        )
    }

    /// The Usage cell: the trend in Used, the harness it was last used in, then the detail,
    /// in full colour on a suggested row.
    fn trim_detail_cell(row: &TrimRow, trend_slot: bool, cx: &Context<Self>) -> TableCell {
        let theme = cx.theme();
        fixed_cell(TRIM_DETAIL_WIDTH)
            .accessibility_label(row.detail_label.clone())
            .child(
                h_flex()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .when(trend_slot, |cell| {
                        cell.child(trend(
                            keyed_id("usage-trim-trend", row.resource_id.as_str().to_owned()),
                            row,
                            cx,
                        ))
                    })
                    .children(row.detail_harness.map(|harness| {
                        harness_icon_with_size(harness, theme.mode.is_dark(), px(DETAIL_ICON_SIZE))
                    }))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(if row.candidate {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            })
                            .child(row.detail.clone()),
                    ),
            )
    }

    /// A listed row's name (opens it in the Library), its evidence as its tooltip, and a
    /// suggested copy's reason under it, named by the name and the reason; the other cells say
    /// the rest of the row.
    fn trim_name_cell(row: &TrimRow, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let evidence = SharedString::from(row.evidence.clone());
        v_flex()
            .id(keyed_id(
                "usage-trim-row",
                row.resource_id.as_str().to_owned(),
            ))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(row.label.clone()))
            .w_full()
            .min_w_0()
            .child(
                h_flex()
                    .id(keyed_id(
                        "usage-trim-detail",
                        row.resource_id.as_str().to_owned(),
                    ))
                    .min_w_0()
                    .gap_2()
                    .items_baseline()
                    .tooltip(move |window, cx| Tooltip::new(evidence.clone()).build(window, cx))
                    .child(div().min_w_0().truncate().child(open_link(
                        keyed_id("usage-trim-open", row.resource_id.as_str().to_owned()),
                        &row.name,
                        &row.resource_id,
                        None,
                        cx,
                    ))),
            )
            .children(row.note.as_ref().map(|note| {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .truncate()
                    .child(note.clone())
            }))
            .into_any_element()
    }

    /// A listed row's ⋯: Keep for a suggested one, Edit description, Open in Library, and
    /// Delete.
    /// A listed row's ⋯: opens, or closes, the row's actions on a line under it. A line, not a
    /// popup, so the rows and numbers around it are never covered.
    fn trim_menu(&self, row: &TrimRow, cx: &Context<Self>) -> impl IntoElement {
        let open = self.row_actions.as_ref() == Some(&row.resource_id);
        let resource_id = row.resource_id.clone();
        toolbar_button(
            keyed_id("usage-trim-more", row.resource_id.as_str().to_owned()),
            cx,
        )
        .icon(IconName::Ellipsis)
        .small()
        .accessibility_label(copy::more_label(&row.name))
        .aria_expanded(open)
        .on_click(cx.listener(move |view, _, _, cx| {
            view.row_actions = if view.row_actions.as_ref() == Some(&resource_id) {
                None
            } else {
                Some(resource_id.clone())
            };
            cx.notify();
        }))
    }

    /// The opened row's actions, on a line of its own under it: Keep for a suggested one, Edit
    /// description, Open in Library, Turn off (not for an Instruction), and Delete. Each names
    /// its row for a screen reader, and closes the line as it acts.
    fn row_actions_line(row: &TrimRow, cx: &Context<Self>) -> TableRow {
        let resource_id = row.resource_id.clone();
        let name = row.name.clone();
        let only = BTreeSet::from([resource_id.clone()]);
        let key = resource_id.as_str().to_owned();
        let action = |id: &'static str, label: &str, a11y: String, role: ButtonRole| {
            app_button(keyed_id(id, key.clone()), role)
                .small()
                .label(label.to_owned())
                .accessibility_label(a11y)
        };
        let keep = row.candidate.then(|| {
            let only = only.clone();
            action(
                "usage-row-keep",
                copy::KEEP,
                format!("Keep {name}"),
                ButtonRole::Neutral,
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                view.row_actions = None;
                view.keep(&only, window, cx);
            }))
        });
        let edit = {
            let resource_id = resource_id.clone();
            action(
                "usage-row-edit",
                row.edit,
                format!("{} of {name}", row.edit),
                ButtonRole::Neutral,
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                view.row_actions = None;
                cx.emit(UsageViewEvent::EditResource(resource_id.clone()));
            }))
        };
        let open = {
            action(
                "usage-row-open",
                copy::OPEN_IN_LIBRARY,
                format!("Open {name} in Library"),
                ButtonRole::Neutral,
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                view.row_actions = None;
                cx.emit(UsageViewEvent::OpenResource(resource_id.clone()));
            }))
        };
        let turn_off = row.turn_off.map(|label| {
            let resource_id = row.resource_id.clone();
            let turn_on = row.off;
            action(
                "usage-row-turn-off",
                label,
                format!("{label} {name}"),
                ButtonRole::Neutral,
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                view.row_actions = None;
                view.turn_off(&resource_id, turn_on, cx);
            }))
        });
        let delete = action(
            "usage-row-delete",
            copy::DELETE,
            format!("Delete {name}"),
            ButtonRole::Destructive,
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            view.row_actions = None;
            view.delete(&only, cx);
        }));
        TableRow::new().child(
            TableCell::new().w_full().child(
                Toolbar::new(keyed_id(
                    "usage-row-actions",
                    row.resource_id.as_str().to_owned(),
                ))
                .flex()
                .flex_row()
                .items_center()
                .aria_label(SharedString::from(format!("Actions for {name}")))
                .w_full()
                .py_1()
                .gap_2()
                .justify_end()
                .children(keep)
                .child(edit)
                .child(open)
                .children(turn_off)
                .child(delete),
            ),
        )
    }

    /// Under the rows while any is selected: what deleting them frees, Keep, and Delete N.
    fn selection_bar(&self, cx: &Context<Self>) -> AnyElement {
        let count = self.selected.len();
        let summary =
            SharedString::from(copy::selection_summary(count, self.selected_idle_tokens()));
        // A change in flight shows as busy: the selection can't start another until it ends.
        let busy = self.is_busy(cx);
        let keep_view = cx.weak_entity();
        let delete_view = cx.weak_entity();
        Toolbar::new("usage-selection-bar")
            .flex()
            .flex_row()
            .items_center()
            .aria_label(summary.clone())
            .w_full()
            .pt_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .gap_2()
            .items_center()
            .child(div().flex_1().min_w_0().text_sm().child(summary))
            .child(
                app_button("usage-selection-keep", ButtonRole::Neutral)
                    .small()
                    .label(copy::KEEP)
                    .disabled(busy)
                    .on_click(move |_, window, cx| {
                        let _ = keep_view.update(cx, |view, cx| {
                            let selected = view.selected.clone();
                            view.keep(&selected, window, cx);
                        });
                    }),
            )
            .child(
                app_button("usage-selection-delete", ButtonRole::Destructive)
                    .small()
                    .label(copy::delete_count_label(count))
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        let _ = delete_view.update(cx, |view, cx| {
                            let selected = view.selected.clone();
                            view.delete(&selected, cx);
                        });
                    }),
            )
            .into_any_element()
    }

    /// Instructions as a table like What you can trim's: the column names, then a row each.
    fn instructions_panel(rows: &[InstructionRow], cx: &Context<Self>) -> AnyElement {
        let header = h_flex()
            .id("usage-instructions-header")
            .w_full()
            .gap_3()
            .items_center()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .whitespace_nowrap()
            .child(div().w(px(INSTRUCTION_NAME_WIDTH)).flex_shrink_0())
            .child(div().flex_1().child(copy::LENGTH_COLUMN))
            .child(number_cell(copy::EVERY_SESSION_COLUMN, INSTRUCTION_TOKENS_WIDTH).text_xs())
            .child(div().w(px(EDIT_WIDTH)).flex_shrink_0());
        panel(
            "usage-instructions-panel",
            v_flex().gap_1().child(header).children(
                rows.iter()
                    .enumerate()
                    .map(|(index, row)| Self::instruction_row(index, row, cx)),
            ),
            cx,
        )
    }

    /// One Instruction on one line: its name and the harnesses that load it, its length against
    /// the guidance as a bar and in lines, what it adds to every session, and Edit.
    fn instruction_row(index: usize, row: &InstructionRow, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let view = cx.weak_entity();
        let resource_id = row.resource_id.clone();
        let over = row.lines.is_some_and(|lines| lines.over);
        h_flex()
            .id(("usage-instructions-row", index))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(row.label.clone()))
            .w_full()
            .min_h(px(TRIM_ROW_HEIGHT))
            .gap_3()
            .items_center()
            .child(
                h_flex()
                    .w(px(INSTRUCTION_NAME_WIDTH))
                    .flex_shrink_0()
                    .min_w_0()
                    .gap_2()
                    .items_baseline()
                    .child(div().flex_shrink_0().child(open_link(
                        ("usage-instructions-open", index).into(),
                        &row.name,
                        &row.resource_id,
                        Some(&row.evidence),
                        cx,
                    )))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(row.harnesses.clone()),
                    ),
            )
            // An unknown length keeps the slot, so the costs still line up.
            .child(row.lines.map_or_else(
                || div().flex_1().into_any_element(),
                |lines| {
                    bar(
                        lines.fraction,
                        if lines.over {
                            theme.warning
                        } else {
                            theme.muted_foreground.opacity(NEUTRAL_BAR_OPACITY)
                        },
                        cx,
                    )
                    .into_any_element()
                },
            ))
            .child(
                div()
                    .w(px(INSTRUCTION_LENGTH_WIDTH))
                    .flex_shrink_0()
                    .text_right()
                    .text_xs()
                    .whitespace_nowrap()
                    .text_color(if over {
                        theme.warning
                    } else {
                        theme.muted_foreground
                    })
                    .children(row.length.clone()),
            )
            .child(number_cell(row.tokens.clone(), INSTRUCTION_TOKENS_WIDTH))
            .child(
                app_button(
                    SharedString::from(format!("usage-instructions-edit-{index}")),
                    ButtonRole::Neutral,
                )
                .small()
                .label(copy::EDIT)
                .accessibility_label(copy::edit_label(&row.name))
                .on_click(move |_, _, cx| {
                    let event = UsageViewEvent::EditResource(resource_id.clone());
                    let _ = view.update(cx, |_, cx| cx.emit(event));
                }),
            )
            .into_any_element()
    }

    fn content(&self, page: &UsagePage, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut content = Vec::new();
        if let Some(notice) = page.notice {
            content.push(notice_alert(notice));
        }
        if page.headline.is_some() || page.context.is_some() {
            content.push(Self::context(
                page.headline.as_ref(),
                page.context.as_ref(),
                cx,
            ));
        }
        if let Some(trim) = &page.trim {
            content.push(self.trim(trim, page.notice == Some(UsageNotice::Unavailable), cx));
        }
        if !page.instructions.is_empty() {
            content.push(section(
                "usage-instructions",
                copy::INSTRUCTIONS,
                copy::INSTRUCTIONS_DESCRIPTION,
                Self::instructions_panel(&page.instructions, cx),
                cx,
            ));
        }
        if let Some(footnote) = &page.footnote {
            content.push(
                div()
                    .id("usage-footnote")
                    .test_support()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(footnote.clone())
                    .into_any_element(),
            );
        }
        content
    }

    /// The first read's placeholder: the headline's and the bar's shapes, then What you can
    /// trim's heading over skeleton rows, so the page does not move when the numbers arrive.
    fn loading(cx: &Context<Self>) -> Vec<AnyElement> {
        let rows = panel(
            "usage-trim-skeleton",
            v_flex().gap_4().children((0..SKELETON_ROWS).map(|_| {
                h_flex()
                    .gap_4()
                    .items_center()
                    .child(Skeleton::new().w(px(ROW_NAME_WIDTH)).h_4())
                    .child(Skeleton::new().secondary().flex_1().h(px(BAR_HEIGHT)))
                    .child(Skeleton::new().w(px(ROW_TOKENS_WIDTH)).h_4())
            })),
            cx,
        );
        vec![
            v_flex()
                .id("usage-loading")
                .test_support()
                .role(Role::Status)
                .aria_label(copy::LOADING)
                .gap_6()
                .child(
                    v_flex()
                        .gap_3()
                        .child(Skeleton::new().w(px(420.)).h_6())
                        .child(Skeleton::new().secondary().w(px(320.)).h_4())
                        .child(panel(
                            "usage-context-skeleton",
                            Skeleton::new()
                                .secondary()
                                .w_full()
                                .h(px(CONTEXT_BAR_HEIGHT)),
                            cx,
                        )),
                )
                .child(section(
                    "usage-trim",
                    copy::TRIM_HEADING,
                    copy::TRIM_DESCRIPTION,
                    rows,
                    cx,
                ))
                .into_any_element(),
        ]
    }

    /// The first read failed with nothing to show: what failed, that nothing changed, and a
    /// retry.
    fn failed(title: &SharedString, cx: &Context<Self>) -> Vec<AnyElement> {
        let view = cx.weak_entity();
        vec![
            ErrorState::new("usage-error", title.clone(), copy::LOAD_FAILED_DESCRIPTION)
                .action(
                    app_button("usage-retry", ButtonRole::Neutral)
                        .label(copy::TRY_AGAIN)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, Self::refresh);
                        }),
                )
                .into_any_element(),
        ]
    }
}

impl Render for UsageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.type_labels = window.viewport_size().width >= px(TYPE_LABELS_MIN_WINDOW_WIDTH);
        let page = self.page(cx);
        let body: Vec<AnyElement> = if let Some(page) = &page {
            self.content(page, cx)
        } else if let Some(error) = self.read.error().cloned() {
            Self::failed(&error, cx)
        } else {
            Self::loading(cx)
        };
        let period_control = PeriodControl::for_page(self.has_library(), page.as_deref());
        v_flex()
            .id("usage-route")
            .test_support()
            .role(Role::Main)
            .aria_label(copy::PAGE_TITLE)
            .size_full()
            .text_sm()
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("usage-body")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(
                                v_flex()
                                    .w_full()
                                    .max_w(px(PAGE_MAX_WIDTH))
                                    .mx_auto()
                                    .px_6()
                                    .py_6()
                                    .gap_6()
                                    .child(self.header(period_control, cx))
                                    .children(body),
                            ),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

/// A section: its heading and one muted line over its panel.
fn section(
    id: &'static str,
    heading: &'static str,
    description: impl Into<SharedString>,
    panel: AnyElement,
    cx: &App,
) -> AnyElement {
    v_flex()
        .id(id)
        .test_support()
        .role(Role::Group)
        .aria_label(heading)
        .gap_3()
        .child(
            v_flex()
                .min_w_0()
                .gap_0p5()
                .child(section_heading(id, heading))
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(description.into()),
                ),
        )
        .child(panel)
        .into_any_element()
}

fn section_heading(id: &'static str, heading: &'static str) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("{id}-heading")))
        .test_support()
        .role(Role::Heading)
        .aria_label(heading)
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(heading)
}

fn panel(id: &'static str, content: impl IntoElement, cx: &App) -> AnyElement {
    // Observed by its id; full width, as the `GroupBox` is, so it sits where the box did.
    div()
        .id(id)
        .test_support()
        .w_full()
        .child(
            GroupBox::new()
                .fill()
                .content_style(tokens::panel_content_style(cx.theme()))
                .child(content),
        )
        .into_any_element()
}

/// While session history is read, faint rows where the groups still to come will appear, so the
/// table doesn't jump when they do. Decorative: the status line says the same in words.
fn trim_placeholders(cx: &App) -> AnyElement {
    v_flex()
        .id("usage-trim-placeholders")
        .test_support()
        .gap_2()
        .children((0..TRIM_PLACEHOLDER_BANDS).map(|_| {
            Skeleton::new()
                .secondary()
                .w_full()
                .h(px(TRIM_ROW_HEIGHT))
                .rounded(cx.theme().radius)
        }))
        .into_any_element()
}

/// The trim table's first line while session history is read: a muted spinner beside its first
/// line and what is still to come, which wraps inside the panel; announced once as a status.
fn trim_status(status: &str, cx: &App) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    h_flex()
        .id("usage-trim-status")
        .test_support()
        .role(Role::Status)
        .aria_label(SharedString::from(status.to_owned()))
        .child(announce("usage-trim-status", status.to_owned()))
        .px_2()
        .pb_2()
        .gap_2()
        .items_start()
        .text_sm()
        .text_color(muted)
        // As tall as one line of text_sm, so the spinner centres on the first line.
        .child(
            h_flex()
                .flex_none()
                .h_5()
                .child(Spinner::new().small().color(muted)),
        )
        // Shrinkable, so a long status wraps inside the panel instead of running past it.
        .child(
            div()
                .id("usage-trim-status-text")
                .test_support()
                .flex_1()
                .min_w_0()
                .child(status.to_owned()),
        )
        .into_any_element()
}

/// A table head of a fixed `width`. Table cells shrink by default, so a fixed column would
/// otherwise give way to the name column.
fn fixed_head(width: f32) -> TableHead {
    TableHead::new().w(px(width)).flex_shrink_0().min_w_0()
}

/// A table cell of a fixed `width`; see [`fixed_head`].
fn fixed_cell(width: f32) -> TableCell {
    TableCell::new().w(px(width)).flex_shrink_0().min_w_0()
}

/// A right-aligned number column of `width`.
fn number_cell(text: impl Into<SharedString>, width: f32) -> gpui::Div {
    div()
        .w(px(width))
        .flex_shrink_0()
        .text_right()
        .text_sm()
        .child(text.into())
}

/// A Resource's name, which opens it in the Library; `evidence` is its tooltip.
fn open_link(
    id: gpui::ElementId,
    name: &str,
    resource_id: &ResourceId,
    evidence: Option<&String>,
    cx: &Context<UsageView>,
) -> impl IntoElement {
    let view = cx.weak_entity();
    let resource_id = resource_id.clone();
    Button::new(id)
        .link()
        .small()
        .max_w_full()
        .label(name.to_owned())
        .when_some(evidence.cloned(), Button::tooltip)
        .on_click(move |_, _, cx| {
            let event = UsageViewEvent::OpenResource(resource_id.clone());
            let _ = view.update(cx, |_, cx| cx.emit(event));
        })
}

/// "↓ 180" in the success colour when the harness loads less, muted otherwise; announced as
/// words ("180 fewer tokens than 30 days ago"), never the arrow or colour alone.
fn context_change(slug: &str, change: &ContextChange, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .id(SharedString::from(format!("usage-change-{slug}")))
        .test_support()
        .role(Role::Label)
        .aria_label(SharedString::from(change.description.clone()))
        .text_xs()
        .text_color(match change.direction {
            ChangeDirection::Fewer => theme.success,
            ChangeDirection::Same | ChangeDirection::More => theme.muted_foreground,
        })
        .tooltip({
            let description = change.description.clone();
            move |window, cx| Tooltip::new(description.clone()).build(window, cx)
        })
        .child(change.label.clone())
}

/// A used row's loads over the period, oldest first, in a slot of fixed width: empty when it has
/// no trend. The detail says the same in words; the tooltip lists the counts.
fn trend(id: gpui::ElementId, row: &TrimRow, cx: &App) -> impl IntoElement {
    let fill = cx.theme().muted_foreground;
    let label = row.trend_label.clone().map(SharedString::from);
    h_flex()
        .id(id)
        .flex_shrink_0()
        .w(px(TREND_WIDTH))
        .h(px(TREND_HEIGHT))
        .gap(px(TREND_GAP))
        .items_end()
        .when_some(label, |slot, label| {
            slot.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        })
        .children(match &row.trend {
            Trend::Bars(bars) => bars
                .iter()
                .map(|height| {
                    div()
                        .w(px(TREND_BAR_WIDTH))
                        .h(if *height > 0. {
                            relative(height.max(0.15))
                        } else {
                            px(2.).into()
                        })
                        .rounded_xs()
                        .bg(if *height > 0. {
                            fill
                        } else {
                            fill.opacity(0.35)
                        })
                })
                .collect::<Vec<_>>(),
            Trend::None => Vec::new(),
        })
}

/// A proportional bar on the muted track; its number is always printed beside it.
fn bar(fraction: f32, fill: Hsla, cx: &App) -> impl IntoElement {
    div()
        .flex_1()
        .min_w(px(40.))
        .h(px(BAR_HEIGHT))
        .rounded_full()
        .bg(cx.theme().muted)
        .child(div().h_full().w(relative(fraction)).rounded_full().bg(fill))
}

/// A part's colour, whichever part is largest.
fn part_fill(part: usize, cx: &App) -> Hsla {
    let theme = cx.theme();
    [theme.chart_2, theme.chart_1, theme.chart_3]
        .get(part)
        .copied()
        .unwrap_or(theme.muted_foreground)
}

/// A part's fill: solid, or for the suggested deletions within it, lighter inside an outline of
/// the same colour.
fn swatch(part: usize, suggested: bool, cx: &App) -> gpui::Div {
    let fill = part_fill(part, cx);
    if suggested {
        div()
            .bg(fill.opacity(SUGGESTED_FILL_OPACITY))
            .border_1()
            .border_color(fill)
    } else {
        div().bg(fill)
    }
}

/// One harness: its icon and name, its bar on the page's scale (each stretch prints its tokens
/// when wide enough, and names itself on hover), its total, and its change when any harness
/// has one.
fn harness_bar(bar: &HarnessBar, any_change: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let slug = bar.harness.wire_value();
    h_flex()
        .id(SharedString::from(format!("usage-context-bar-{slug}")))
        .test_support()
        .role(Role::Group)
        .aria_label(SharedString::from(bar.label.clone()))
        .w_full()
        .gap_3()
        .items_center()
        .child(
            h_flex()
                .w(px(HARNESS_NAME_WIDTH))
                .flex_shrink_0()
                .min_w_0()
                .gap_2()
                .items_center()
                .child(harness_icon(bar.harness, theme.mode.is_dark()))
                .child(div().truncate().child(bar.name)),
        )
        .child(
            div().flex_1().min_w_0().child(
                h_flex()
                    .w(relative(bar.fraction))
                    .h(px(CONTEXT_BAR_HEIGHT))
                    .gap(px(SEGMENT_GAP))
                    .children(
                        bar.segments
                            .iter()
                            .enumerate()
                            .map(|(index, segment)| segment_element(slug, index, segment, cx)),
                    ),
            ),
        )
        .child(number_cell(bar.total.clone(), HARNESS_TOTAL_WIDTH))
        .children(any_change.then(|| {
            div()
                .w(px(HARNESS_CHANGE_WIDTH))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .children(
                    bar.change
                        .as_ref()
                        .map(|change| context_change(slug, change, cx)),
                )
        }))
        .into_any_element()
}

/// One stretch of a harness's bar: its tokens inside when it has room, and its part and tokens
/// as its tooltip. The bar's label already says every number, so the printed one is
/// decorative.
fn segment_element(slug: &str, index: usize, segment: &BarSegment, cx: &App) -> impl IntoElement {
    let tip = SharedString::from(segment.tip.clone());
    let fill = part_fill(segment.part, cx);
    swatch(segment.part, segment.suggested, cx)
        .id(SharedString::from(format!(
            "usage-context-segment-{slug}-{index}"
        )))
        .h_full()
        .w(relative(segment.fraction))
        .min_w_0()
        .overflow_hidden()
        .rounded_xs()
        .flex()
        .items_center()
        .px_1p5()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .text_color(if segment.suggested {
            cx.theme().foreground
        } else {
            label_on(fill)
        })
        .children(segment.label.clone())
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
}

/// Black or white, whichever contrasts more with `fill`.
fn label_on(fill: Hsla) -> Hsla {
    let rgb = fill.to_rgb();
    let channel = |value: f32| {
        if value <= 0.039_28 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance = 0.0722f32.mul_add(
        channel(rgb.b),
        0.7152f32.mul_add(channel(rgb.g), 0.2126 * channel(rgb.r)),
    );
    if luminance > DARK_LABEL_LUMINANCE {
        gpui::black()
    } else {
        gpui::white()
    }
}

fn notice_alert(notice: UsageNotice) -> AnyElement {
    Alert::info("usage-notice", notice.description())
        .title(notice.title())
        .into_any_element()
}
