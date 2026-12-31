//! Lays out the Usage page. All copy comes from [`super::usage_presenters`].

use super::usage_presenters::{
    self as copy, BarPart, BarSegment, ChangeDirection, ChoiceKind, ContextChange, ContextSummary,
    GroupKind, HarnessBar, Headline, KindFilter, LoadGroup, LoadRow, LoadsIntro, LoadsSection,
    PERIODS, RowAction, UsageNotice, UsageNoticeAction, UsagePage,
};
use super::usage_summary::{
    BACK, FIXES_HEADING, FixCard, FixOpen, REVIEW_EMPTY, Review, Summary, USED_COLUMN_AT_START,
    USED_COLUMN_HOW_OFTEN, USED_COLUMN_KIND, USED_COLUMN_NAME, USED_COLUMN_PER_USE,
    USED_COLUMN_TREND, UsedRow, UsedSection, UsedSort,
};
use super::usage_view::{Fold, UsageView, UsageViewEvent, WindowWidth};
use crate::features::harness_icons::icon as harness_icon;
use crate::features::menu::more_actions_button;
use crate::features::resource_components::power_icon;
use crate::features::retry::{load_failed, refresh_failed};
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, disclosure_button, icon_button, quiet_button,
    quiet_open_button, toolbar_button,
};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::primitives::status::muted_line;
use desktop_ui::primitives::windowed_rows::windowed_rows;
use desktop_ui::tokens::{
    LIBRARY_COMPACT_WIDTH, PAGE_GUTTER, SIDEBAR_MEASUREMENTS, WINDOW_TOOLBAR_HEIGHT,
};
use domain::identifiers::ResourceId;
use domain::resource::ResourceKind;
use gpui::{
    AnyElement, App, Context, FontWeight, Hsla, IntoElement, Render, Role, SharedString, Window,
    div, prelude::*, px, relative,
};
use gpui_base::{TestSupportExt as _, Toolbar};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
    checkbox::Checkbox,
    h_flex,
    scroll::ScrollableElement as _,
    skeleton::Skeleton,
    tab::{Tab, TabBar},
    tooltip::Tooltip,
    v_flex,
};
use std::collections::BTreeSet;
use std::rc::Rc;

const LOAD_ROW_HEIGHT: f32 = 40.;
/// A row and its checkbox, which shows in the gutter while the row is hovered.
const CHECK_GROUP: &str = "usage-check";
const CHECK_SIZE: f32 = 16.;
/// Wide enough for "Tokens at start" on one line.
const LOAD_COST_WIDTH: f32 = 124.;
/// The actions beside a row: its one icon action and its menu, or its menu alone.
const ROW_ACTIONS_WIDTH: f32 = 72.;
/// Wide enough for "Instruction" on one line.
const KIND_WIDTH: f32 = 80.;
/// Share of the middle columns given to Name in a review table so Kind doesn't hug the far right.
const REVIEW_NAME_SHARE: f32 = 0.56;
/// Share of the middle columns given to Name in Still loading while off (which adds Still in).
const STILL_LOADING_NAME_SHARE: f32 = 0.42;
/// A fix's words never narrow past this: below it, what it saves and its button wrap under them.
const FIX_TEXT_MIN_WIDTH: f32 = 280.;
/// A used row's trend: one bar per slice of the period.
const TREND_WIDTH: f32 = 96.;
const TREND_HEIGHT: f32 = 18.;
const TREND_GAP: f32 = 2.;
/// A slice with any loads never draws shorter than this share of the tallest.
const TREND_MIN_SHARE: f32 = 0.15;
const NAME_SHARE: f32 = 0.38;
/// The name column never gives way past this; the harnesses column narrows first, truncating.
const NAME_MIN_WIDTH: f32 = 140.;
const MENU_WIDTH: f32 = 44.;
/// Below this window width the rows leave out their kind.
const NARROW_WINDOW_WIDTH: f32 = 1_100.;
const HARNESS_NAME_WIDTH: f32 = 272.;
const HARNESS_TOTAL_WIDTH: f32 = 48.;
const HARNESS_WARNING_WIDTH: f32 = 128.;
const HARNESS_CHANGE_WIDTH: f32 = 64.;
const HARNESS_ROW_GAP: f32 = 12.;
const CHART_ROW_BESIDE_BAR: f32 = PAGE_GUTTER
    + PAGE_GUTTER
    + HARNESS_NAME_WIDTH
    + HARNESS_TOTAL_WIDTH
    + HARNESS_ROW_GAP
    + HARNESS_ROW_GAP;
const LISTED_FILL_OPACITY: f32 = 0.35;
const CONTEXT_BAR_HEIGHT: f32 = 20.;
const DARK_LABEL_LUMINANCE: f32 = 0.179;
const SEGMENT_GAP: f32 = 2.;
/// A count printed in a stretch of a bar: about this wide a character at `text_xs`, plus the
/// stretch's own padding. A stretch narrower than its count prints none rather than clipping it.
const SEGMENT_LABEL_CHAR_WIDTH: f32 = 7.;
const SEGMENT_LABEL_PADDING: f32 = 12.;
const SKELETON_ROWS: usize = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PeriodControl {
    Shown,
    Hidden,
}

impl PeriodControl {
    const fn for_page(has_library: bool, page: Option<&UsagePage>, has_shown: bool) -> Self {
        if !has_library {
            return Self::Hidden;
        }
        match page {
            Some(UsagePage {
                notice: Some(_), ..
            }) => Self::Hidden,
            Some(_) => Self::Shown,
            None if has_shown => Self::Shown,
            None => Self::Hidden,
        }
    }
}

/// Which of the page's lists a row is drawn from.
#[derive(Clone, Copy)]
enum LoadRows {
    Group(GroupKind),
    Review(Review),
}

impl LoadRows {
    fn of(self, page: &UsagePage) -> &[LoadRow] {
        match self {
            Self::Group(kind) => page
                .loads
                .as_ref()
                .and_then(|loads| loads.groups.iter().find(|group| group.kind == kind)),
            Self::Review(review) => page
                .summary
                .as_ref()
                .and_then(|summary| summary.group(review)),
        }
        .map_or(&[], |group| &group.rows)
    }
}

impl UsageView {
    /// The rows at `places` of one of `page`'s lists, each drawn by `row`; `actions` go below
    /// the row whose place among `places` they come with.
    fn windowed(
        &self,
        slug: &str,
        page: &Rc<UsagePage>,
        places: Vec<usize>,
        actions: Option<(usize, AnyElement)>,
        row: impl Fn(&Self, &UsagePage, usize, &Context<Self>) -> Option<AnyElement> + 'static,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let places = Rc::<[usize]>::from(places);
        let row = Rc::new(row);
        let view = cx.weak_entity();
        let scroll = &self.scroll;
        let rows = |part: &str, range: std::ops::Range<usize>| {
            let (page, places, row, view) = (
                Rc::clone(page),
                Rc::clone(&places),
                Rc::clone(&row),
                view.clone(),
            );
            let first = range.start;
            windowed_rows(
                SharedString::from(format!("usage-rows-{slug}-{part}")),
                range.len(),
                px(LOAD_ROW_HEIGHT),
                scroll,
                move |index, _, cx| {
                    let place = places[first + index];
                    view.update(cx, |view, cx| row(view, &page, place, cx))
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| gpui::Empty.into_any_element())
                },
            )
            .into_any_element()
        };
        match actions {
            Some((open, actions)) => vec![
                rows("above", 0..open + 1),
                actions,
                rows("below", open + 1..places.len()),
            ],
            None => vec![rows("above", 0..places.len())],
        }
    }

    fn toolbar(
        &self,
        period_control: PeriodControl,
        reading: Option<&str>,
        notice: Option<UsageNotice>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let view = cx.weak_entity();
        self.window_drag
            .apply(h_flex().id("usage-toolbar"))
            .flex_none()
            .h(px(WINDOW_TOOLBAR_HEIGHT))
            .gap_3()
            .px(px(PAGE_GUTTER))
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.review.map_or_else(
                || {
                    heading("usage-title", copy::PAGE_TITLE, 1)
                        .flex_shrink_0()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .into_any_element()
                },
                |review| {
                    let theme = cx.theme();
                    h_flex()
                        .id("usage-crumbs")
                        .test_support()
                        .role(Role::Navigation)
                        .aria_label("Breadcrumb")
                        .min_w_0()
                        .gap_1()
                        .items_center()
                        .child(
                            toolbar_button("usage-review-back", cx)
                                .label(copy::PAGE_TITLE)
                                .accessibility_label(BACK)
                                .ml_neg_2()
                                .on_click(cx.listener(|view, _, _, cx| view.open_review(None, cx))),
                        )
                        .child(
                            Icon::new(IconName::ChevronRight)
                                .size_3p5()
                                .text_color(theme.muted_foreground),
                        )
                        .child(
                            heading("usage-review-title", review.title(), 1)
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .into_any_element()
                },
            ))
            .child(div().flex_1())
            .children(notice.map(|notice| {
                muted_line("usage-notice", notice.text(), cx)
                    .text_xs()
                    .role(Role::Note)
            }))
            // Session history is read once; the tabs that need it appear when it's done.
            .children(reading.map(|status| {
                RefreshStatus::updating("usage-reading", SharedString::from(status.to_owned()))
            }))
            // The first read shows skeletons; one for a new period keeps the numbers and says so.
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
                        refresh_failed(
                            "usage-refresh-failed",
                            copy::REFRESH_FAILED,
                            "usage-refresh-retry",
                            move |_, _, cx| {
                                let _ = view.update(cx, Self::refresh);
                            },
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
                            PERIODS.map(|period| Tab::new().label(copy::period_label(period))),
                        )
                        .on_click(move |index, _, cx| {
                            if let Some(period) = PERIODS.get(*index).copied() {
                                let _ = view.update(cx, |view, cx| view.choose_period(period, cx));
                            }
                        }),
                )
            })
            .into_any_element()
    }

    fn notice_line(notice: UsageNotice, cx: &Context<Self>) -> AnyElement {
        let text = SharedString::from(notice.text());
        h_flex()
            .id("usage-notice")
            .test_support()
            .role(Role::Note)
            .aria_label(text.clone())
            .flex_none()
            .items_center()
            .gap_2()
            .px(px(PAGE_GUTTER))
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().colors.list)
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(Icon::new(IconName::Info).size_4().flex_none())
            // Shrinkable, so a long line wraps inside the window instead of running past it.
            .child(div().min_w_0().child(text))
            .when_some(notice.action(), |line, action| {
                line.child(match action {
                    UsageNoticeAction::ChooseHarnesses => {
                        quiet_open_button("usage-choose-harnesses", action.label(), cx)
                            .flex_none()
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(UsageViewEvent::ManageHarnesses);
                            }))
                    }
                })
            })
            .into_any_element()
    }

    fn startup(
        headline: &Headline,
        context: &ContextSummary,
        set_aside: Option<&str>,
        track_width: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (any_change, any_warning, track_width) = Self::bar_columns(context, track_width);
        let title = SharedString::from(headline.title.clone());
        let legend = Self::legend("usage-context-legend", &context.legend, set_aside, cx);
        let bars = v_flex()
            .id("usage-context-bars")
            .test_support()
            .gap_2()
            .children(
                context
                    .bars
                    .iter()
                    .map(|bar| harness_bar(bar, any_change, any_warning, track_width, cx)),
            );
        v_flex()
            .id("usage-context")
            .test_support()
            .role(Role::Group)
            .aria_label(copy::STARTUP_HEADING)
            .gap_4()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        heading("usage-headline", title, 2)
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .children(headline.facts.as_ref().map(|facts| {
                        div()
                            .id("usage-headline-facts")
                            .test_support()
                            .role(Role::Note)
                            .aria_label(SharedString::from(facts.clone()))
                            .text_color(theme.muted_foreground)
                            .child(facts.clone())
                    })),
            )
            .child(bars)
            .child(legend)
            .into_any_element()
    }

    /// Whether any bar, tracked or not, shows a change or a warning, and the track width left
    /// once their columns are taken: every bar on the page shares one scale and one set of
    /// columns.
    fn bar_columns(context: &ContextSummary, track_width: f32) -> (bool, bool, f32) {
        let every_bar = || context.bars.iter().chain(&context.untracked);
        let any_change = every_bar().any(|bar| bar.change.is_some());
        let any_warning = every_bar().any(|bar| bar.warning.is_some());
        let track_width = track_width
            - if any_change {
                HARNESS_CHANGE_WIDTH + HARNESS_ROW_GAP
            } else {
                0.
            }
            - if any_warning {
                HARNESS_WARNING_WIDTH + HARNESS_ROW_GAP
            } else {
                0.
            };
        (any_change, any_warning, track_width)
    }

    /// The harnesses that don't report usage, last on the page: what they load, on the chart's
    /// scale, with nothing to act on.
    fn untracked(
        context: &ContextSummary,
        track_width: f32,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let theme = cx.theme();
        let (any_change, any_warning, track_width) = Self::bar_columns(context, track_width);
        (!context.untracked.is_empty()).then(|| {
            v_flex()
                .id("usage-untracked")
                .test_support()
                .role(Role::Group)
                .aria_label(copy::UNTRACKED_HEADING)
                .gap_2()
                .pt_4()
                .border_t_1()
                .border_color(theme.border)
                .child(
                    v_flex()
                        .gap_0p5()
                        .child(
                            heading("usage-untracked-heading", copy::UNTRACKED_HEADING, 3)
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(copy::UNTRACKED_NOTE),
                        ),
                )
                .children(
                    context
                        .untracked
                        .iter()
                        .map(|bar| harness_bar(bar, any_change, any_warning, track_width, cx)),
                )
                .child(div().pt_2().child(Self::legend(
                    "usage-untracked-legend",
                    &context.untracked_legend,
                    None,
                    cx,
                )))
                .into_any_element()
        })
    }

    /// A group of bars' key. Under the chart it also says what the person set aside, where it's
    /// seen without scrolling.
    fn legend(
        id: &'static str,
        parts: &[BarPart],
        set_aside: Option<&str>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .id(id)
            .gap_4()
            .flex_wrap()
            .items_center()
            .children(parts.iter().map(|part| {
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .child(swatch(*part, cx).size(px(8.)).rounded_xs())
                    .child(div().text_color(theme.muted_foreground).child(part.label()))
            }))
            .children(set_aside.map(|text| Self::set_aside(text, cx)))
    }

    fn set_aside(text: &str, cx: &Context<Self>) -> AnyElement {
        let text = SharedString::from(text.to_owned());
        div()
            .id("usage-set-aside")
            .test_support()
            .role(Role::Note)
            .aria_label(text.clone())
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(text)
            .into_any_element()
    }

    /// A row's or a group's checkbox, in the gutter so the names keep the page's edge. It shows
    /// on hover, and on every row while [`UsageView::show_checks`].
    fn gutter_check(&self, checkbox: Checkbox) -> AnyElement {
        h_flex()
            .absolute()
            .left_0()
            .top_0()
            .h_full()
            .w(px(PAGE_GUTTER))
            .pl(px((PAGE_GUTTER - CHECK_SIZE) / 2.))
            .when(!self.show_checks, |check| {
                check
                    .opacity(0.)
                    .group_hover(CHECK_GROUP, |style| style.opacity(1.))
            })
            .child(checkbox)
            .into_any_element()
    }

    /// Opens or closes a row's actions on a line under it rather than in a popup so the rows
    /// and numbers around it stay visible.
    fn row_menu(
        &self,
        id: gpui::ElementId,
        name: &str,
        resource_id: &ResourceId,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let open = self.row_actions.as_ref() == Some(resource_id);
        let resource_id = resource_id.clone();
        more_actions_button(id, copy::more_label(name), cx)
            .small()
            .aria_expanded(open)
            .on_click(cx.listener(move |view, _, _, cx| {
                view.open_row(&resource_id, cx);
            }))
    }

    /// A row's actions, on a line under it while its menu is open. An unused row's own button
    /// already turns it off, so its line offers the other answers instead.
    fn load_row_actions(row: &LoadRow, cx: &Context<Self>) -> AnyElement {
        div()
            .w_full()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                actions_toolbar(
                    keyed_id("usage-row-actions", row.resource_id.as_str().to_owned()),
                    &row.name,
                )
                .children(Self::row_buttons(
                    row,
                    row.action.is_none() || row.off,
                    cx,
                )),
            )
            .into_any_element()
    }

    /// An unused row's choices (Only when I ask, Keep listed), then Edit, Open in Library, Turn
    /// off (or on) when `with_turn_off`, and Delete.
    #[expect(
        clippy::too_many_lines,
        reason = "builds the row's action buttons in display order"
    )]
    fn row_buttons(row: &LoadRow, with_turn_off: bool, cx: &Context<Self>) -> Vec<AnyElement> {
        let resource_id = row.resource_id.clone();
        let name = row.name.clone();
        let key = resource_id.as_str().to_owned();
        let action = |id: &'static str, label: &str, a11y: String, role: ButtonRole| {
            app_button(keyed_id(id, key.clone()), role)
                .small()
                .label(label.to_owned())
                .accessibility_label(a11y)
        };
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
            let resource_id = resource_id.clone();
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
        let turn_off = row.turn_off.filter(|_| with_turn_off).map(|label| {
            let ids = BTreeSet::from([resource_id.clone()]);
            let turn_on = row.off;
            action(
                "usage-row-turn-off",
                label,
                format!("{label} {name}"),
                ButtonRole::Neutral,
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                view.row_actions = None;
                view.turn_off(&ids, turn_on, cx);
            }))
        });
        let trash_copy = (row.off && !row.plugin_only).then(|| {
            let ids = BTreeSet::from([resource_id.clone()]);
            action(
                "usage-row-trash-copy",
                copy::TRASH_HARNESS_COPY,
                format!("{} of {name}", copy::TRASH_HARNESS_COPY),
                ButtonRole::Neutral,
            )
            .on_click(cx.listener(move |view, _, window, cx| {
                view.row_actions = None;
                view.trash_off_copies(&ids, window, cx);
            }))
        });
        let reveal = row.reveal_path.as_ref().map(|path| {
            let path = path.clone();
            action(
                "usage-row-reveal",
                copy::REVEAL_IN_FINDER,
                format!("{} for {name}", copy::REVEAL_IN_FINDER),
                ButtonRole::Neutral,
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                view.row_actions = None;
                Self::reveal_in_finder(&path, cx);
            }))
        });
        let only = BTreeSet::from([resource_id]);
        let delete_label = if row.off {
            copy::DELETE_FROM_LIBRARY
        } else {
            copy::DELETE
        };
        let delete = action(
            "usage-row-delete",
            delete_label,
            format!("Delete {name}"),
            ButtonRole::Destructive,
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            view.row_actions = None;
            view.delete(&only, cx);
        }));
        let choices = row.choices.iter().map(|&choice| {
            let ids = BTreeSet::from([row.resource_id.clone()]);
            app_button(keyed_id(choice.id(), key.clone()), ButtonRole::Neutral)
                .small()
                .label(choice.label())
                .accessibility_label(format!("{} {name}", choice.label()))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.row_actions = None;
                    match choice {
                        ChoiceKind::TurnOffAutomaticInvocation => {
                            view.set_automatic_invocation(&ids, false, window, cx);
                        }
                        ChoiceKind::Keep => view.keep(&ids, window, cx),
                    }
                }))
                .into_any_element()
        });
        let mut buttons = choices.collect::<Vec<_>>();
        buttons.extend(trash_copy.map(IntoElement::into_any_element));
        buttons.extend(reveal.map(IntoElement::into_any_element));
        buttons.extend([edit.into_any_element(), open.into_any_element()]);
        buttons.extend(turn_off.map(IntoElement::into_any_element));
        buttons.push(delete.into_any_element());
        buttons
    }

    fn selection_bar(&self, page: Option<&UsagePage>, cx: &Context<Self>) -> AnyElement {
        let count = self.selected.len();
        let facts = self.selection_facts(page);
        let summary = SharedString::from(copy::selection_summary(count, facts.idle_tokens));
        // A change in flight shows as busy: the selection can't start another until it ends.
        let busy = self.is_busy(cx);
        let view = cx.weak_entity();
        let with_selection =
            move |act: fn(&mut Self, BTreeSet<ResourceId>, &mut Window, &mut Context<Self>)| {
                let view = view.clone();
                move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                    let _ = view.update(cx, |view, cx| {
                        let selected = view.selected.clone();
                        act(view, selected, window, cx);
                    });
                }
            };
        Toolbar::new("usage-selection-bar")
            .flex()
            .flex_row()
            .items_center()
            .aria_label(summary.clone())
            .flex_none()
            .w_full()
            .px(px(PAGE_GUTTER))
            .py_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().colors.list)
            .gap_2()
            .child(div().flex_1().min_w_0().text_sm().child(summary))
            .when(self.review == Some(Review::StillLoading), |bar| {
                bar.child(
                    app_button("usage-selection-turn-on", ButtonRole::Neutral)
                        .small()
                        .label(copy::turn_on_count_label(count))
                        .disabled(busy)
                        .on_click(with_selection(|view, selected, _, cx| {
                            view.turn_off(&selected, true, cx);
                        })),
                )
                .child(
                    app_button("usage-selection-trash-copies", ButtonRole::Primary)
                        .small()
                        .label(copy::trash_copies_count_label(count))
                        .disabled(busy)
                        .on_click(with_selection(|view, selected, window, cx| {
                            view.trash_off_copies(&selected, window, cx);
                        })),
                )
            })
            .when(self.review != Some(Review::StillLoading), |bar| {
                bar
                    // Only what wasn't picked up can be kept listed.
                    .when(facts.can_keep, |bar| {
                        bar.child(
                            app_button("usage-selection-keep", ButtonRole::Neutral)
                                .small()
                                .label(copy::KEEP)
                                .disabled(busy)
                                .on_click(with_selection(|view, selected, window, cx| {
                                    view.keep(&selected, window, cx);
                                })),
                        )
                    })
                    .when(facts.can_turn_off_automatic_invocation, |bar| {
                        bar.child(
                            app_button(
                                "usage-selection-automatic-invocation-off",
                                ButtonRole::Neutral,
                            )
                            .small()
                            .label(copy::ONLY_WHEN_I_ASK)
                            .disabled(busy)
                            .on_click(with_selection(
                                |view, selected, window, cx| {
                                    view.set_automatic_invocation(&selected, false, window, cx);
                                },
                            )),
                        )
                    })
                    .child(
                        app_button("usage-selection-delete", ButtonRole::Destructive)
                            .small()
                            .label(copy::delete_count_label(count))
                            .disabled(busy)
                            .on_click(with_selection(|view, selected, _, cx| {
                                view.delete(&selected, cx);
                            })),
                    )
                    .child(
                        app_button("usage-selection-turn-off", ButtonRole::Primary)
                            .small()
                            .label(copy::turn_off_count_label(count))
                            .disabled(busy)
                            .on_click(with_selection(|view, selected, _, cx| {
                                view.turn_off(&selected, false, cx);
                            })),
                    )
            })
            .into_any_element()
    }

    fn loads(&self, page: &Rc<UsagePage>, loads: &LoadsSection, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let intro = loads.intro.as_ref().map(|intro| match intro {
            LoadsIntro::Reading => Skeleton::new()
                .secondary()
                .w_full()
                .h(px(LOAD_ROW_HEIGHT * 2.))
                .rounded(theme.radius_lg)
                .into_any_element(),
            LoadsIntro::Note { text, all_used } => h_flex()
                .id("usage-loads-note")
                .test_support()
                .role(Role::Note)
                .aria_label(SharedString::from(text.clone()))
                .gap_2()
                .items_center()
                .when(*all_used, |note| note.text_color(theme.success))
                .when(!*all_used, |note| note.text_color(theme.muted_foreground))
                .child(if *all_used {
                    Icon::new(IconName::Check).size_4()
                } else {
                    Icon::new(IconName::Info).size_4()
                })
                .child(div().min_w_0().child(text.clone()))
                .into_any_element(),
        });
        v_flex()
            .id("usage-loads")
            .test_support()
            .gap_6()
            .children(intro)
            .child(
                v_flex().gap_4().children(
                    loads
                        .groups
                        .iter()
                        .map(|group| self.load_group(page, group, None, cx)),
                ),
            )
            .into_any_element()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one group: its header, explainer, reasons, rows, and how many it shows"
    )]
    fn load_group(
        &self,
        page: &Rc<UsagePage>,
        group: &LoadGroup,
        review: Option<Review>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let kind = group.kind;
        let slug = kind.slug();
        // A review shows its list whole: it never folds, and every row shows.
        let in_review = review.is_some();
        let folds = !in_review && kind.folds();
        let open = !folds || self.is_open(Fold::Group(kind), group.open);
        let show_all = in_review || self.show_all.contains(&kind);
        let shown = if show_all {
            group.rows.len()
        } else {
            copy::ROWS_SHOWN.min(group.rows.len())
        };
        let more_view = cx.weak_entity();
        let rows = open.then(|| {
            let source = review.map_or(LoadRows::Group(kind), LoadRows::Review);
            // A review filtered by kind holds some of its list's rows; every other group is whole.
            let kind_shown = self.review_kind.filter(|_| in_review);
            let places = source
                .of(page)
                .iter()
                .enumerate()
                .filter(|(_, row)| kind_shown.is_none_or(|kind| row.resource_kind == kind))
                .map(|(place, _)| place)
                .take(shown)
                .collect();
            let actions = self.row_actions.as_ref().and_then(|open| {
                let at = group.rows[..shown]
                    .iter()
                    .position(|row| row.resource_id == *open)?;
                Some((at, Self::load_row_actions(&group.rows[at], cx)))
            });
            self.windowed(
                slug,
                page,
                places,
                actions,
                move |view, page, place, cx| {
                    let row = source.of(page).get(place)?;
                    Some(view.load_row(row, in_review, cx))
                },
                cx,
            )
        });
        v_flex()
            .id(SharedString::from(format!("usage-group-{slug}")))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(group.title.clone()))
            .child(if in_review {
                self.review_table_header(group, shown, cx)
            } else {
                self.group_header(group, open, folds, shown, cx)
                    .into_any_element()
            })
            .children(
                group
                    .explainer
                    .as_ref()
                    .filter(|_| !in_review && (open || !folds))
                    .map(|explainer| {
                        div()
                            .id(SharedString::from(format!("usage-group-explainer-{slug}")))
                            .test_support()
                            .role(Role::Note)
                            .aria_label(SharedString::from(explainer.clone()))
                            .pb_2()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(explainer.clone())
                    }),
            )
            .when(!group.reasons.is_empty(), |content| {
                content.child(
                    v_flex()
                        .id(SharedString::from(format!("usage-group-reasons-{slug}")))
                        .test_support()
                        .role(Role::List)
                        .aria_label(SharedString::from(format!(
                            "Why Kitling can’t tell: {}",
                            group.reasons.join(". ")
                        )))
                        .pl_6()
                        .pb_2()
                        .gap_0p5()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .children(
                            group
                                .reasons
                                .iter()
                                .map(|reason| div().child(reason.clone())),
                        ),
                )
            })
            .when_some(rows, |content, rows| {
                content
                    .children(rows)
                    .when(
                        !in_review && group.rows.len() > copy::ROWS_SHOWN,
                        |content| {
                            content.child(
                                h_flex().pt_2().child(
                                    disclosure_button(
                                        SharedString::from(format!("usage-group-show-all-{slug}")),
                                        if show_all {
                                            SharedString::from(copy::SHOW_FEWER)
                                        } else {
                                            SharedString::from(copy::show_more_label(
                                                group.rows.len() - copy::ROWS_SHOWN,
                                            ))
                                        },
                                        show_all,
                                        cx,
                                    )
                                    .ml_neg_2p5()
                                    .on_click(
                                        move |_, _, cx| {
                                            let _ = more_view.update(cx, |view, cx| {
                                                view.show_all_in(kind, !show_all, cx);
                                            });
                                        },
                                    ),
                                ),
                            )
                        },
                    )
                    // Past what the engine sent, said rather than offered, once every row it sent
                    // shows.
                    .children(
                        group
                            .capped
                            .as_ref()
                            .filter(|_| shown == group.rows.len())
                            .map(|capped| {
                                div()
                                    .id(SharedString::from(format!("usage-group-capped-{slug}")))
                                    .test_support()
                                    .role(Role::Note)
                                    .aria_label(SharedString::from(capped.clone()))
                                    .pt_2()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(capped.clone())
                            }),
                    )
            })
            .into_any_element()
    }

    fn review_table_header(
        &self,
        group: &LoadGroup,
        shown: usize,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let kind = group.kind;
        let still_loading = self.review == Some(Review::StillLoading);
        let ids = group.rows[..shown]
            .iter()
            .filter(|row| !row.plugin_only)
            .map(|row| row.resource_id.clone())
            .collect::<Vec<_>>();
        let all_selected = !ids.is_empty() && ids.iter().all(|id| self.selected.contains(id));
        let select_view = cx.weak_entity();
        let name_share = if still_loading {
            STILL_LOADING_NAME_SHARE
        } else {
            REVIEW_NAME_SHARE
        };
        h_flex()
            .w_full()
            .gap_3()
            .items_center()
            .pb_2()
            .text_xs()
            .text_color(theme.muted_foreground)
            .border_b_1()
            .border_color(theme.border)
            .child(
                Checkbox::new(SharedString::from(format!(
                    "usage-group-select-{}",
                    kind.slug()
                )))
                .small()
                .disabled(ids.is_empty())
                .accessibility_label(copy::select_group_label(
                    &group.title,
                    ids.len(),
                    group.rows.len(),
                ))
                .checked(all_selected)
                .on_click(move |checked, _, cx| {
                    let checked = *checked;
                    let ids = ids.clone();
                    let _ = select_view.update(cx, |view, cx| {
                        view.select_rows(ids, checked, cx);
                    });
                }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_6()
                    .items_center()
                    .child(
                        div()
                            .when(self.width == WindowWidth::Regular, |name| {
                                name.flex_none()
                                    .w(relative(name_share))
                                    .min_w(px(NAME_MIN_WIDTH))
                            })
                            .when(self.width != WindowWidth::Regular, |name| {
                                name.flex_1().min_w_0()
                            })
                            .child(USED_COLUMN_NAME),
                    )
                    .when(
                        still_loading && self.width == WindowWidth::Regular,
                        |line| line.child(div().flex_1().min_w_0().child(copy::STILL_IN_COLUMN)),
                    )
                    .when(self.width == WindowWidth::Regular, |line| {
                        line.child(
                            div()
                                .when(still_loading, |kind| kind.w(px(KIND_WIDTH)).flex_none())
                                .when(!still_loading, |kind| kind.flex_1().min_w(px(KIND_WIDTH)))
                                .child(USED_COLUMN_KIND),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(LOAD_COST_WIDTH))
                    .flex_shrink_0()
                    .mr_3()
                    .text_right()
                    .whitespace_nowrap()
                    .child(USED_COLUMN_AT_START),
            )
            .child(div().w(px(ROW_ACTIONS_WIDTH)).flex_shrink_0())
            .into_any_element()
    }

    /// A group's heading and count, with what it adds up to. Unused has a checkbox that selects
    /// the `shown` rows, never ones folded behind "Show more"; the other groups fold.
    fn group_header(
        &self,
        group: &LoadGroup,
        open: bool,
        folds: bool,
        shown: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let kind = group.kind;
        let ids = group.rows[..shown]
            .iter()
            .map(|row| row.resource_id.clone())
            .collect::<Vec<_>>();
        let all_selected = !ids.is_empty() && ids.iter().all(|id| self.selected.contains(id));
        let select_view = cx.weak_entity();
        h_flex()
            .group(CHECK_GROUP)
            .relative()
            .mx(px(-PAGE_GUTTER))
            .px(px(PAGE_GUTTER))
            .gap_3()
            .items_center()
            .py_1()
            .when(open, |header| {
                header.child(
                    self.gutter_check(
                        Checkbox::new(SharedString::from(format!(
                            "usage-group-select-{}",
                            kind.slug()
                        )))
                        .small()
                        .accessibility_label(copy::select_group_label(
                            &group.title,
                            shown,
                            group.rows.len(),
                        ))
                        .checked(all_selected)
                        .on_click(move |checked, _, cx| {
                            let checked = *checked;
                            let ids = ids.clone();
                            let _ = select_view.update(cx, |view, cx| {
                                view.select_rows(ids, checked, cx);
                            });
                        }),
                    ),
                )
            })
            .child(if folds {
                disclosure_button(
                    SharedString::from(format!("usage-fold-{}", kind.slug())),
                    SharedString::from(format!("{} {}", group.heading, group.count)),
                    open,
                    cx,
                )
                .ml_neg_2p5()
                .font_weight(FontWeight::SEMIBOLD)
                .accessibility_label(group.title.clone())
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.toggle(Fold::Group(kind), cx);
                }))
                .into_any_element()
            } else {
                h_flex()
                    .gap_2()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        heading(
                            SharedString::from(format!("usage-group-heading-{}", kind.slug())),
                            group.heading,
                            2,
                        )
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::NORMAL)
                            .text_color(theme.muted_foreground)
                            .child(group.count.clone()),
                    )
                    .into_any_element()
            })
            .child(div().flex_1())
            .children(group.meta.as_ref().map(|meta| {
                div()
                    .flex_none()
                    .text_sm()
                    .when(kind == GroupKind::NotPickedUp, |meta| {
                        meta.text_color(theme.foreground)
                    })
                    .when(kind != GroupKind::NotPickedUp, |meta| {
                        meta.text_color(theme.muted_foreground)
                    })
                    .child(meta.clone())
            }))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one row: its selection, name, kind, reason, cost, and actions"
    )]
    fn load_row(&self, row: &LoadRow, in_review: bool, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let key = row.resource_id.as_str().to_owned();
        let toggle_view = cx.weak_entity();
        let toggle_id = row.resource_id.clone();
        let actions = h_flex()
            .w(px(ROW_ACTIONS_WIDTH))
            .flex_shrink_0()
            .gap_1()
            .justify_end()
            .map(|actions| match row.action {
                Some(action) => {
                    let ids = BTreeSet::from([row.resource_id.clone()]);
                    let resource_id = row.resource_id.clone();
                    let icon = match action {
                        RowAction::TurnOff => power_icon(),
                        RowAction::DeleteCopy | RowAction::TrashOffCopy => {
                            Icon::new(IconName::Delete)
                        }
                    };
                    let tooltip = row
                        .action_tooltip
                        .clone()
                        .unwrap_or_else(|| format!("{} {}", action.label(), row.name));
                    actions
                        .child(
                            icon_button(
                                keyed_id("usage-row-action", key.clone()),
                                tooltip,
                                icon,
                                cx,
                            )
                            .small()
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.row_actions = None;
                                    match action {
                                        RowAction::TurnOff => view.turn_off(&ids, false, cx),
                                        RowAction::DeleteCopy => view.delete(&ids, cx),
                                        RowAction::TrashOffCopy => {
                                            view.trash_off_copies(&ids, window, cx);
                                        }
                                    }
                                },
                            )),
                        )
                        .child(self.row_menu(
                            keyed_id("usage-row-more", key.clone()),
                            &row.name,
                            &resource_id,
                            cx,
                        ))
                        .into_any_element()
                }
                None => actions
                    .child(self.row_menu(
                        keyed_id("usage-row-more", key.clone()),
                        &row.name,
                        &row.resource_id,
                        cx,
                    ))
                    .into_any_element(),
            });
        let checkbox = Checkbox::new(keyed_id("usage-row-select", key.clone()))
            .small()
            .disabled(row.plugin_only)
            .accessibility_label(copy::select_row_label(&row.name))
            .checked(self.selected.contains(&row.resource_id))
            .on_click(move |checked, _, cx| {
                let checked = *checked;
                let _ = toggle_view.update(cx, |view, cx| {
                    view.set_selected(&toggle_id, checked, cx);
                });
            });
        let line = h_flex()
            .id(keyed_id("usage-row", key.clone()))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(row.label.clone()))
            .min_h(px(LOAD_ROW_HEIGHT))
            .gap_3()
            .items_center()
            .map(|line| {
                // A review is for selecting: its checkboxes are a column of their own.
                if in_review {
                    line.w_full()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(checkbox)
                } else {
                    line.group(CHECK_GROUP)
                        .relative()
                        .mx(px(-PAGE_GUTTER))
                        .px(px(PAGE_GUTTER))
                        .child(self.gutter_check(checkbox))
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left(px(PAGE_GUTTER))
                                .right(px(PAGE_GUTTER))
                                .h_px()
                                .bg(theme.border),
                        )
                }
            })
            .child({
                let still_loading = in_review && self.review == Some(Review::StillLoading);
                let review_name_share = if still_loading {
                    STILL_LOADING_NAME_SHARE
                } else {
                    REVIEW_NAME_SHARE
                };
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .when(in_review, gpui::Styled::gap_6)
                    .when(!in_review, gpui::Styled::gap_3)
                    .items_center()
                    // In a review the 3rd column is omitted (or replaced by Still in for off
                    // copies); Name takes a balanced share so Kind sits in the middle.
                    .child(
                        h_flex()
                            .when(in_review && self.width == WindowWidth::Regular, |name| {
                                name.flex_none()
                                    .w(relative(review_name_share))
                                    .min_w(px(NAME_MIN_WIDTH))
                            })
                            .when(in_review && self.width != WindowWidth::Regular, |name| {
                                name.flex_1().min_w_0()
                            })
                            .when(!in_review, |name| {
                                name.flex_none()
                                    .w(relative(NAME_SHARE))
                                    .min_w(px(NAME_MIN_WIDTH))
                            })
                            .justify_start()
                            .ml_neg_2()
                            .overflow_hidden()
                            .child(open_link(
                                keyed_id("usage-row-name", key),
                                &row.name,
                                &row.resource_id,
                                Some(row.evidence.as_str()),
                                cx,
                            )),
                    )
                    .when(
                        still_loading && self.width == WindowWidth::Regular,
                        |line| {
                            line.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(row.still_in.clone().unwrap_or_default()),
                            )
                        },
                    )
                    .when(self.width == WindowWidth::Regular, |line| {
                        line.child(
                            div()
                                .when(in_review && !still_loading, |kind| {
                                    kind.flex_1().min_w(px(KIND_WIDTH))
                                })
                                .when(!in_review || still_loading, |kind| {
                                    kind.w(px(KIND_WIDTH)).flex_none()
                                })
                                .whitespace_nowrap()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(row.kind),
                        )
                    })
                    .when(!in_review, |line| {
                        line.child(
                            h_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .items_center()
                                .text_color(theme.muted_foreground)
                                .child(div().min_w_0().truncate().child(row.detail.clone())),
                        )
                    })
            })
            .child(
                number_cell(row.cost.clone(), LOAD_COST_WIDTH).when(in_review, gpui::Styled::mr_3),
            )
            .child(actions);
        // A column stretches the line past its own edges, out to the page's.
        v_flex().w_full().child(line).into_any_element()
    }

    fn content(
        &self,
        page: &Rc<UsagePage>,
        track_width: f32,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut content = Vec::new();
        // A review has the page to itself: the chart gives way to what its selection saves.
        if let (Some(summary), Some(review)) = (&page.summary, self.review) {
            content.push(self.review(page, summary, review, cx));
            return content;
        }
        let set_aside = page
            .summary
            .as_ref()
            .map_or(&page.set_aside, |summary| &summary.set_aside)
            .as_deref();
        if let (Some(headline), Some(context)) = (&page.headline, &page.context) {
            content.push(Self::startup(headline, context, set_aside, track_width, cx));
        } else if let Some(set_aside) = set_aside {
            content.push(Self::set_aside(set_aside, cx));
        }
        if let Some(summary) = &page.summary {
            content.push(self.summary(page, summary, cx));
        } else if let Some(loads) = &page.loads {
            content.push(self.loads(page, loads, cx));
        }
        content.extend(
            page.context
                .as_ref()
                .and_then(|context| Self::untracked(context, track_width, cx)),
        );
        content
    }

    fn summary(&self, page: &Rc<UsagePage>, summary: &Summary, cx: &Context<Self>) -> AnyElement {
        let earning = page.loads.as_ref().and_then(|loads| {
            loads
                .groups
                .iter()
                .find(|group| group.kind == GroupKind::Earning)
        });
        let theme = cx.theme();
        v_flex()
            .id("usage-summary")
            .test_support()
            .gap_10()
            .when(!summary.fixes.is_empty(), |page| {
                page.child(
                    v_flex()
                        .id("usage-fixes")
                        .test_support()
                        .role(Role::Group)
                        .aria_label(FIXES_HEADING)
                        .gap_3()
                        .child(
                            heading("usage-fixes-heading", FIXES_HEADING, 2)
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            v_flex()
                                .w_full()
                                .rounded(theme.radius_lg)
                                .bg(theme.colors.list)
                                .border_1()
                                .border_color(theme.border)
                                .overflow_hidden()
                                .children(
                                    summary
                                        .fixes
                                        .iter()
                                        .enumerate()
                                        .map(|(index, fix)| Self::fix_card(fix, index == 0, cx)),
                                ),
                        ),
                )
            })
            .children(summary.all_clear.as_ref().map(|text| {
                h_flex()
                    .id("usage-all-clear")
                    .test_support()
                    .role(Role::Note)
                    .aria_label(SharedString::from(text.clone()))
                    .gap_2()
                    .items_center()
                    .text_color(theme.success)
                    .child(Icon::new(IconName::Check).size_4())
                    .child(div().min_w_0().child(text.clone()))
            }))
            .children(
                summary
                    .used
                    .as_ref()
                    .map(|used| self.used_section(page, used, earning, cx)),
            )
            .into_any_element()
    }

    fn fix_card(fix: &FixCard, first: bool, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let slug = fix.slug();
        let open = fix.open.clone();
        let a11y_label = [
            Some(fix.title.as_str()),
            fix.note.as_deref(),
            fix.saves.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ");
        quiet_button(SharedString::from(format!("usage-fix-open-{slug}")), cx)
            .w_full()
            .h_auto()
            .px_4()
            .py_2p5()
            .rounded(px(0.))
            .when(!first, |row| row.border_t_1().border_color(theme.border))
            .accessibility_label(a11y_label)
            .on_click(cx.listener(move |view, _, _, cx| match &open {
                FixOpen::Review(review) => view.open_review(Some(*review), cx),
                FixOpen::Edit(resource_id) => {
                    cx.emit(UsageViewEvent::EditResource(resource_id.clone()));
                }
            }))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_x_6()
                    .gap_y_1()
                    .items_center()
                    .min_h(px(24.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(FIX_TEXT_MIN_WIDTH))
                            .text_left()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(fix.title.clone()),
                    )
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("usage-fix-facts-{slug}")))
                            .test_support()
                            .max_w_full()
                            .flex_wrap()
                            .gap_x_3()
                            .gap_y_1()
                            .items_center()
                            .children(fix.note.as_ref().map(|note| {
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(note.clone())
                            }))
                            .children(fix.saves.as_ref().map(|saves| {
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(saves.clone())
                            }))
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .size_3p5()
                                    .flex_none()
                                    .text_color(theme.muted_foreground),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// What was used in the period, most used first: how often, its trend, and its cost. Its
    /// first rows show; the rest open in place, in the same rows. A row's menu acts on it as
    /// the lists' do, with the actions of its row in `earning`.
    fn used_section(
        &self,
        page: &Rc<UsagePage>,
        used: &UsedSection,
        earning: Option<&LoadGroup>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let mixed = used.mixed_kinds();
        let places = used.shown(self.used_sort, self.used_kind);
        let menus = earning.map_or(0, |group| group.rows.len());
        let actions = self.row_actions.as_ref().and_then(|open| {
            let at = places
                .iter()
                .position(|place| used.rows[*place].resource_id == *open)?;
            let load = earning?.rows.get(used.rows[places[at]].earning?)?;
            Some((at, Self::load_row_actions(load, cx)))
        });
        let rows = self.windowed(
            "used",
            page,
            places,
            actions,
            move |view, page, place, cx| {
                let row = page.summary.as_ref()?.used.as_ref()?.rows.get(place)?;
                let with_menu = row.earning.is_some_and(|earning| earning < menus);
                Some(view.used_row(row, mixed, with_menu, cx))
            },
            cx,
        );
        v_flex()
            .id("usage-used")
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(used.heading.clone()))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .pb_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_baseline()
                            .child(
                                heading("usage-used-heading", used.heading.clone(), 2)
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(
                                div()
                                    .id("usage-used-count")
                                    .test_support()
                                    .text_lg()
                                    .text_color(theme.muted_foreground)
                                    .child(used.count.clone()),
                            ),
                    )
                    .child(div().flex_1())
                    .child(self.used_sort_bar(cx)),
            )
            .when(mixed, |section| {
                section.child(h_flex().pb_2().child(Self::kind_filter_bar(
                    "usage-used-kinds",
                    &used.kinds,
                    self.used_kind,
                    Self::filter_used,
                    cx,
                )))
            })
            .child(self.used_columns(mixed, cx))
            .children(rows)
            .into_any_element()
    }

    fn used_sort_bar(&self, cx: &Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        TabBar::new("usage-used-sort")
            .segmented()
            .when_some(
                UsedSort::ALL
                    .iter()
                    .position(|sort| *sort == self.used_sort),
                TabBar::selected_index,
            )
            .children(UsedSort::ALL.map(|sort| Tab::new().label(sort.label())))
            .on_click(move |index, _, cx| {
                if let Some(sort) = UsedSort::ALL.get(*index).copied() {
                    let _ = view.update(cx, |view, cx| view.sort_used(sort, cx));
                }
            })
            .into_any_element()
    }

    /// The used table's column headings, in the cells' widths. Each row's own name already says
    /// its values with their units, so the headings are for the eye only.
    fn used_columns(&self, mixed: bool, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let regular = self.width == WindowWidth::Regular;
        h_flex()
            .id("usage-used-columns")
            .test_support()
            .aria_hidden(true)
            .w_full()
            .gap_3()
            .pb_1()
            .border_b_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_3()
                    .child(
                        div()
                            .flex_none()
                            .w(relative(NAME_SHARE))
                            .min_w(px(NAME_MIN_WIDTH))
                            .child(USED_COLUMN_NAME),
                    )
                    .when(regular && mixed, |cells| {
                        cells.child(
                            div()
                                .w(px(KIND_WIDTH))
                                .flex_shrink_0()
                                .child(USED_COLUMN_KIND),
                        )
                    })
                    .child(div().flex_1().min_w_0().child(USED_COLUMN_HOW_OFTEN)),
            )
            .when(regular, |cells| {
                cells.child(
                    div()
                        .w(px(TREND_WIDTH))
                        .flex_shrink_0()
                        .child(USED_COLUMN_TREND),
                )
            })
            .child(
                div()
                    .w(px(LOAD_COST_WIDTH))
                    .flex_shrink_0()
                    .text_right()
                    .child(USED_COLUMN_AT_START),
            )
            .child(
                div()
                    .w(px(LOAD_COST_WIDTH))
                    .flex_shrink_0()
                    .text_right()
                    .child(USED_COLUMN_PER_USE),
            )
            .child(div().w(px(MENU_WIDTH)).flex_shrink_0())
            .into_any_element()
    }

    fn used_row(
        &self,
        row: &UsedRow,
        mixed: bool,
        with_menu: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let key = row.resource_id.as_str().to_owned();
        let resource_id = &row.resource_id;
        let regular = self.width == WindowWidth::Regular;
        h_flex()
            .id(keyed_id("usage-used-row", key.clone()))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(row.label.clone()))
            .w_full()
            .min_h(px(LOAD_ROW_HEIGHT))
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_3()
                    .child(
                        h_flex()
                            .flex_none()
                            .w(relative(NAME_SHARE))
                            .min_w(px(NAME_MIN_WIDTH))
                            .justify_start()
                            .ml_neg_2()
                            .overflow_hidden()
                            .child(open_link(
                                keyed_id("usage-used-name", key),
                                &row.name,
                                resource_id,
                                None,
                                cx,
                            )),
                    )
                    .when(regular && mixed, |row_line| {
                        row_line.child(
                            div()
                                .w(px(KIND_WIDTH))
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(row.kind),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(row.how_often.clone()),
                    ),
            )
            .when(regular, |line| {
                line.child(
                    h_flex()
                        .w(px(TREND_WIDTH))
                        .flex_shrink_0()
                        .h(px(TREND_HEIGHT))
                        .gap(px(TREND_GAP))
                        .items_end()
                        .children(row.trend.iter().map(|share| {
                            let drawn = *share > 0.;
                            div()
                                .flex_1()
                                .rounded_xs()
                                .when(drawn, |bar| {
                                    bar.h(relative(share.max(TREND_MIN_SHARE)))
                                        .bg(theme.chart_2)
                                })
                                .when(!drawn, |bar| bar.h(px(2.)).bg(theme.border))
                        })),
                )
            })
            .child(number_cell(row.startup.clone(), LOAD_COST_WIDTH).text_color(theme.foreground))
            .child(
                number_cell(row.per_use.clone().unwrap_or_default(), LOAD_COST_WIDTH)
                    .text_color(theme.muted_foreground),
            )
            .child(
                h_flex()
                    .w(px(MENU_WIDTH))
                    .flex_shrink_0()
                    .justify_end()
                    .when(with_menu, |menu| {
                        menu.child(self.row_menu(
                            keyed_id("usage-used-more", row.resource_id.as_str().to_owned()),
                            &row.name,
                            &row.resource_id,
                            cx,
                        ))
                    }),
            )
            .into_any_element()
    }

    /// A list the summary opened in its place, on a page of its own: what the selection saves,
    /// a filter by kind, then every row.
    fn review(
        &self,
        page: &Rc<UsagePage>,
        summary: &Summary,
        review: Review,
        cx: &Context<Self>,
    ) -> AnyElement {
        let whole = summary.group(review);
        let filters = whole.map_or_else(Vec::new, |group| {
            copy::kind_filters(group.rows.iter().map(|row| row.resource_kind))
        });
        let list = whole.map(|group| {
            self.review_kind.map_or_else(
                || self.load_group(page, group, Some(review), cx),
                |kind| {
                    let mut group = group.clone();
                    group.rows.retain(|row| row.resource_kind == kind);
                    self.load_group(page, &group, Some(review), cx)
                },
            )
        });
        let theme = cx.theme();
        v_flex()
            .id(SharedString::from(format!(
                "usage-review-{}",
                review.slug()
            )))
            .test_support()
            .gap_4()
            .when_some(
                whole.filter(|group| group.explainer.is_some() || group.meta.is_some()),
                |content, group| {
                    content.child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .gap_x_6()
                            .gap_y_1()
                            .items_baseline()
                            .justify_between()
                            .children(group.explainer.as_ref().map(|explainer| {
                                div()
                                    .id(SharedString::from(format!(
                                        "usage-group-explainer-{}",
                                        group.kind.slug()
                                    )))
                                    .test_support()
                                    .role(Role::Note)
                                    .aria_label(SharedString::from(explainer.clone()))
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(explainer.clone())
                            }))
                            .children(group.meta.as_ref().map(|meta| {
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(meta.clone())
                            })),
                    )
                },
            )
            .when(!filters.is_empty(), |content| {
                content.child(Self::kind_filter_bar(
                    "usage-review-kinds",
                    &filters,
                    self.review_kind,
                    Self::filter_review,
                    cx,
                ))
            })
            .child(list.unwrap_or_else(|| {
                div()
                    .id("usage-review-empty")
                    .test_support()
                    .role(Role::Note)
                    .aria_label(REVIEW_EMPTY)
                    .text_color(theme.muted_foreground)
                    .child(REVIEW_EMPTY)
                    .into_any_element()
            }))
            .into_any_element()
    }

    fn kind_filter_bar(
        id: &'static str,
        filters: &[KindFilter],
        current: Option<ResourceKind>,
        pick: fn(&mut Self, Option<ResourceKind>, &mut Context<Self>),
        cx: &Context<Self>,
    ) -> AnyElement {
        let view = cx.weak_entity();
        let kinds = filters.iter().map(|filter| filter.kind).collect::<Vec<_>>();
        let selected = kinds.iter().position(|kind| *kind == current);
        h_flex()
            .child(
                TabBar::new(id)
                    .segmented()
                    .when_some(selected, TabBar::selected_index)
                    .children(
                        filters.iter().map(|filter| {
                            Tab::new().label(SharedString::from(filter.label.clone()))
                        }),
                    )
                    .on_click(move |index, _, cx| {
                        if let Some(kind) = kinds.get(*index).copied() {
                            let _ = view.update(cx, |view, cx| pick(view, kind, cx));
                        }
                    }),
            )
            .into_any_element()
    }

    fn loading(cx: &Context<Self>) -> Vec<AnyElement> {
        vec![
            v_flex()
                .id("usage-loading")
                .test_support()
                .role(Role::Status)
                .aria_label(copy::LOADING)
                .gap_8()
                .child(
                    v_flex()
                        .gap_3()
                        .child(Skeleton::new().w(px(360.)).h_6())
                        .child(Skeleton::new().secondary().w(px(280.)).h_4())
                        .children((0..SKELETON_ROWS).map(|_| {
                            Skeleton::new()
                                .secondary()
                                .w_full()
                                .h(px(CONTEXT_BAR_HEIGHT))
                        })),
                )
                .child(
                    v_flex()
                        .id("usage-loads-skeleton")
                        .gap_3()
                        .child(Skeleton::new().w(px(160.)).h_5())
                        .children((0..SKELETON_ROWS).map(|_| {
                            Skeleton::new()
                                .secondary()
                                .w_full()
                                .h(px(LOAD_ROW_HEIGHT))
                                .rounded(cx.theme().radius)
                        })),
                )
                .into_any_element(),
        ]
    }

    fn failed(title: &SharedString, cx: &Context<Self>) -> Vec<AnyElement> {
        let view = cx.weak_entity();
        vec![
            load_failed(
                "usage-error",
                title.clone(),
                "usage-retry",
                move |_, _, cx| {
                    let _ = view.update(cx, Self::refresh);
                },
            )
            .into_any_element(),
        ]
    }
}

impl Render for UsageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.width = if window.viewport_size().width < px(NARROW_WINDOW_WIDTH) {
            WindowWidth::Narrow
        } else {
            WindowWidth::Regular
        };
        self.show_checks = !self.selected.is_empty() || window.last_input_was_keyboard();
        // Until Setup delivers to a harness, or while the Library is empty, the page says what
        // it needs in place of its body, whatever usage was read before.
        if let Some(empty) = self.empty_state(cx) {
            return v_flex()
                .id("usage-route")
                .test_support()
                .role(Role::Main)
                .aria_label(copy::PAGE_TITLE)
                .size_full()
                .text_sm()
                .bg(cx.theme().background)
                .child(self.toolbar(PeriodControl::Hidden, None, None, cx))
                .child(crate::features::harness_page_empty::harness_page_empty(
                    "usage-empty-state",
                    empty,
                    {
                        let view = cx.weak_entity();
                        move |_, cx| {
                            let _ =
                                view.update(cx, |_, cx| cx.emit(UsageViewEvent::ManageHarnesses));
                        }
                    },
                ));
        }
        let page = self.page(cx);
        // How wide a bar of the largest harness draws, at least: the window less the sidebar
        // (as if shown, where it sits beside the page), the gutters, and the row's name and
        // total. It decides which stretches are wide enough to print their count.
        let window_width = window.viewport_size().width;
        let sidebar = if window_width < px(LIBRARY_COMPACT_WIDTH) {
            px(0.)
        } else {
            SIDEBAR_MEASUREMENTS.width(false)
        };
        let track_width = f32::from(window_width - sidebar) - CHART_ROW_BESIDE_BAR;
        let body: Vec<AnyElement> = if let Some(page) = &page {
            self.content(page, track_width, cx)
        } else if let Some(error) = self.read.error().cloned() {
            Self::failed(&error, cx)
        } else {
            Self::loading(cx)
        };
        let period_control = PeriodControl::for_page(
            self.has_library(),
            page.as_deref(),
            self.read.shown().is_some(),
        );
        let reading = page
            .as_deref()
            .and_then(|page| page.loads.as_ref())
            .and_then(|loads| loads.status.as_deref());
        // One with something to do is a line of its own; one that only informs is said quietly
        // in the toolbar.
        let (notice_line, quiet_notice) = page.as_deref().and_then(|page| page.notice).map_or(
            (None, None),
            |notice| match notice.action() {
                Some(_) => (Some(notice), None),
                None => (None, Some(notice)),
            },
        );
        v_flex()
            .id("usage-route")
            .test_support()
            .role(Role::Main)
            .aria_label(copy::PAGE_TITLE)
            .size_full()
            .text_sm()
            .bg(cx.theme().background)
            .child(self.toolbar(period_control, reading, quiet_notice, cx))
            .children(notice_line.map(|notice| Self::notice_line(notice, cx)))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        // A scroll area (`Role::ScrollView`), so verification knows a control its
                        // bottom edge cuts is reached by scrolling.
                        div()
                            .id("usage-body")
                            .test_support()
                            .role(Role::ScrollView)
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .bg(cx.theme().colors.list)
                            .child(
                                v_flex()
                                    .w_full()
                                    .px(px(PAGE_GUTTER))
                                    .py_6()
                                    .gap_6()
                                    .children(body),
                            ),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
            // Pinned under the page, so the selection's actions stay in reach wherever it scrolls.
            .when(!self.selected.is_empty(), |route| {
                route.child(self.selection_bar(page.as_deref(), cx))
            })
    }
}

fn actions_toolbar(id: gpui::ElementId, name: &str) -> Toolbar {
    Toolbar::new(id)
        .flex()
        .flex_row()
        .items_center()
        .aria_label(SharedString::from(format!("Actions for {name}")))
        .w_full()
        .py_1()
        .gap_2()
        .justify_end()
}

fn number_cell(text: impl Into<SharedString>, width: f32) -> gpui::Div {
    div()
        .w(px(width))
        .flex_shrink_0()
        .text_right()
        .text_sm()
        .child(text.into())
}

/// The resource's name, opening it in the Library. Its cell pulls it out by the button's
/// padding (`.ml_neg_2()` on the wrapper, which a margin on the button would shrink), so the
/// name lines up with the column's other text.
fn open_link(
    id: gpui::ElementId,
    name: &str,
    resource_id: &ResourceId,
    evidence: Option<&str>,
    cx: &Context<UsageView>,
) -> impl IntoElement {
    let view = cx.weak_entity();
    let resource_id = resource_id.clone();
    quiet_button(id, cx)
        .label(name.to_owned())
        .text_color(cx.theme().foreground)
        .max_w_full()
        .when_some(
            evidence.map(str::to_owned),
            gpui_component::button::Button::tooltip,
        )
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

/// A part's series colour: what was picked up teal, what wasn't orange, Instructions violet;
/// what isn't split by use a faint neutral, since it's no series of its own.
fn part_fill(part: BarPart, cx: &App) -> Hsla {
    let theme = cx.theme();
    match part {
        BarPart::Instructions => theme.chart_3,
        BarPart::PickedUp => theme.chart_2,
        BarPart::NotPickedUp => theme.chart_1,
        BarPart::Listed => theme.muted_foreground.opacity(LISTED_FILL_OPACITY),
    }
}

fn swatch(part: BarPart, cx: &App) -> gpui::Div {
    div().bg(part_fill(part, cx))
}

fn harness_bar(
    bar: &HarnessBar,
    any_change: bool,
    any_warning: bool,
    track_width: f32,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let slug = bar
        .harnesses
        .first()
        .map_or("harness", |harness| harness.wire_value());
    let name = SharedString::from(bar.name.clone());
    let bar_width = track_width * bar.fraction;
    h_flex()
        .id(SharedString::from(format!("usage-context-bar-{slug}")))
        .test_support()
        .role(Role::Group)
        .aria_label(SharedString::from(bar.label.clone()))
        .w_full()
        .gap(px(HARNESS_ROW_GAP))
        .items_center()
        .child(
            h_flex()
                .id(SharedString::from(format!("usage-context-name-{slug}")))
                .w(px(HARNESS_NAME_WIDTH))
                .flex_shrink_0()
                .min_w_0()
                .gap_2()
                .items_center()
                .tooltip({
                    let name = name.clone();
                    move |window, cx| Tooltip::new(name.clone()).build(window, cx)
                })
                .child(
                    h_flex().flex_none().gap_0p5().children(
                        bar.harnesses
                            .iter()
                            .map(|harness| harness_icon(*harness, theme.mode.is_dark())),
                    ),
                )
                .child(div().min_w_0().truncate().child(name)),
        )
        .child(
            div().flex_1().min_w_0().child(
                h_flex()
                    .w(relative(bar.fraction))
                    .h(px(CONTEXT_BAR_HEIGHT))
                    .gap(px(SEGMENT_GAP))
                    .children(bar.segments.iter().enumerate().map(|(index, segment)| {
                        segment_element(slug, index, segment, bar_width, cx)
                    })),
            ),
        )
        .when(any_warning, |row| {
            row.child(
                div()
                    .w(px(HARNESS_WARNING_WIDTH))
                    .flex_shrink_0()
                    .text_xs()
                    .text_right()
                    .text_color(theme.warning)
                    .truncate()
                    .children(bar.warning.clone()),
            )
        })
        .child(number_cell(bar.total.clone(), HARNESS_TOTAL_WIDTH))
        .when(any_change, |row| {
            row.child(
                div()
                    .w(px(HARNESS_CHANGE_WIDTH))
                    .flex_shrink_0()
                    .flex()
                    .justify_end()
                    .children(
                        bar.change
                            .as_ref()
                            .map(|change| context_change(slug, change, cx)),
                    ),
            )
        })
        .into_any_element()
}

fn segment_element(
    slug: &str,
    index: usize,
    segment: &BarSegment,
    bar_width: f32,
    cx: &App,
) -> impl IntoElement {
    let tip = SharedString::from(segment.tip.clone());
    let fill = part_fill(segment.part, cx);
    #[allow(clippy::cast_precision_loss, reason = "a short count's length")]
    let label_width = (segment.label.chars().count() as f32)
        .mul_add(SEGMENT_LABEL_CHAR_WIDTH, SEGMENT_LABEL_PADDING);
    let fits = bar_width * segment.fraction >= label_width;
    swatch(segment.part, cx)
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
        .text_color(if segment.part == BarPart::Listed {
            cx.theme().foreground
        } else {
            label_on(fill)
        })
        .when(fits, |stretch| stretch.child(segment.label.clone()))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
}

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
