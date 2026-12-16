//! Lays out the Usage page: a toolbar with the title, any status, and the period; one line
//! while nothing can be judged at all; then the page itself. It leads with what a harness
//! starts every session with (one bar per harness, harnesses that load the same sharing a row),
//! says once what the person set aside, then lists what went unused, each with Turn off and a
//! menu of its other answers, then folds what was used, what Kitling can't judge yet, and the
//! Instructions that are always loaded. All copy comes from [`super::usage_presenters`].

use super::usage_presenters::{
    self as copy, AlwaysLoaded, BarPart, BarSegment, ChangeDirection, ChoiceKind, ContextChange,
    ContextSummary, GroupKind, HarnessBar, Headline, InstructionRow, LoadGroup, LoadRow,
    LoadsIntro, LoadsSection, PERIODS, RowAction, UsageNotice, UsagePage,
};
use super::usage_summary::{
    BACK, FIXES_HEADING, FixCard, REVIEW_EMPTY, REVIEW_INSTRUCTIONS, Review, Summary, USED_SHOWN,
    UsedRow, UsedSection,
};
use super::usage_view::{Fold, UsageView, UsageViewEvent, WindowWidth};
use crate::features::harness_icons::icon as harness_icon;
use crate::features::menu::more_actions_button;
use crate::features::retry::{load_failed, refresh_failed};
use crate::routes::library::harness_line::SET_UP_HARNESSES;
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, disclosure_button, quiet_button, quiet_open_button,
};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::tokens::{PAGE_GUTTER, SIDEBAR_MEASUREMENTS, WINDOW_TOOLBAR_HEIGHT};
use domain::identifiers::ResourceId;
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
    table::{Table, TableBody, TableCell, TableHead, TableHeader, TableRow},
    tooltip::Tooltip,
    v_flex,
};
use std::collections::BTreeSet;

const LOAD_ROW_HEIGHT: f32 = 40.;
const LOAD_COST_WIDTH: f32 = 96.;
/// The actions beside a row: its one action and its menu, or its menu alone.
const ROW_ACTIONS_WIDTH: f32 = 196.;
const KIND_WIDTH: f32 = 56.;
/// A fix's words never narrow past this: below it, what it saves and its button wrap under them.
const FIX_TEXT_MIN_WIDTH: f32 = 280.;
/// A used row's trend: one bar per slice of the period.
const TREND_WIDTH: f32 = 96.;
const TREND_HEIGHT: f32 = 18.;
const TREND_GAP: f32 = 2.;
/// A slice with any loads never draws shorter than this share of the tallest.
const TREND_MIN_SHARE: f32 = 0.15;
/// The share of a row's words the name column takes.
const NAME_SHARE: f32 = 0.38;
/// The name column never gives way past this; the harnesses column narrows first, truncating.
const NAME_MIN_WIDTH: f32 = 140.;
const EVERY_SESSION_WIDTH: f32 = 112.;
const MENU_WIDTH: f32 = 44.;
const INSTRUCTION_ROW_HEIGHT: f32 = 32.;
/// Below this window width the rows leave out their kind, and Instructions its harnesses.
const NARROW_WINDOW_WIDTH: f32 = 1_100.;
const HARNESS_NAME_WIDTH: f32 = 272.;
const HARNESS_TOTAL_WIDTH: f32 = 48.;
const HARNESS_WARNING_WIDTH: f32 = 128.;
const HARNESS_CHANGE_WIDTH: f32 = 64.;
const HARNESS_ROW_GAP: f32 = 12.;
/// What a chart row spends beside its bar: the gutters, its name and total, and their gaps.
const CHART_ROW_BESIDE_BAR: f32 = PAGE_GUTTER
    + PAGE_GUTTER
    + HARNESS_NAME_WIDTH
    + HARNESS_TOTAL_WIDTH
    + HARNESS_ROW_GAP
    + HARNESS_ROW_GAP;
const CANT_TELL_FILL_OPACITY: f32 = 0.35;
const INSTRUCTION_HARNESSES_WIDTH: f32 = 200.;
const INSTRUCTION_LINES_WIDTH: f32 = 96.;
const CONTEXT_BAR_HEIGHT: f32 = 20.;
const WATCHING_BAR_HEIGHT: f32 = 6.;
const DARK_LABEL_LUMINANCE: f32 = 0.179;
const SEGMENT_GAP: f32 = 2.;
/// A count printed in a stretch of a bar: about this wide a character at `text_xs`, plus the
/// stretch's own padding. A stretch narrower than its count prints none rather than clipping it.
const SEGMENT_LABEL_CHAR_WIDTH: f32 = 7.;
const SEGMENT_LABEL_PADDING: f32 = 12.;
/// The small table's cell padding: tables sit on the page pulled out by it, so their text
/// lines up with the headings above them.
const TABLE_CELL_INSET: f32 = 6.;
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

impl UsageView {
    /// The page's titlebar row: its title, then what's in flight, then the period.
    fn toolbar(
        &self,
        period_control: PeriodControl,
        reading: Option<&str>,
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
            .child(
                heading("usage-title", copy::PAGE_TITLE, 1)
                    .flex_shrink_0()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(div().flex_1())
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

    /// The one line under the toolbar while nothing can be judged at all.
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
            .when(notice.offers_setup(), |line| {
                line.child(
                    quiet_open_button("usage-set-up-harnesses", SET_UP_HARNESSES, cx)
                        .flex_none()
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(UsageViewEvent::ManageHarnesses);
                        })),
                )
            })
            .into_any_element()
    }

    /// What a harness starts every session with, and one bar per harness.
    fn startup(
        headline: &Headline,
        context: &ContextSummary,
        summary: Option<&Summary>,
        track_width: f32,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let any_change = context.bars.iter().any(|bar| bar.change.is_some());
        let any_warning = context.bars.iter().any(|bar| bar.warning.is_some());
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
        let title = SharedString::from(headline.title.clone());
        let legend = Self::legend(context, summary, cx);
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

    /// The bars' key. With the summary shown it also opens the lists the summary has no fix
    /// for, and says what the person set aside, where both are seen without scrolling.
    fn legend(
        context: &ContextSummary,
        summary: Option<&Summary>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let links = summary.map_or(&[][..], |summary| summary.legend.as_slice());
        h_flex()
            .id("usage-context-legend")
            .gap_4()
            .flex_wrap()
            .items_center()
            .children(context.legend.iter().map(|part| {
                let link = links.iter().find(|link| link.part == *part);
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .child(swatch(*part, cx).size(px(8.)).rounded_xs())
                    .child(link.map_or_else(
                        || {
                            div()
                                .text_color(theme.muted_foreground)
                                .child(part.label())
                                .into_any_element()
                        },
                        |link| {
                            let review = link.review;
                            quiet_open_button(
                                SharedString::from(format!("usage-legend-{}", review.slug())),
                                link.label.clone(),
                                cx,
                            )
                            .xsmall()
                            .ml_neg_1()
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.open_review(Some(review), cx);
                            }))
                            .into_any_element()
                        },
                    ))
            }))
            .children(
                summary
                    .and_then(|summary| summary.set_aside.as_ref())
                    .map(|text| {
                        h_flex().flex_1().justify_end().child(
                            div()
                                .id("usage-set-aside")
                                .test_support()
                                .role(Role::Note)
                                .aria_label(SharedString::from(text.clone()))
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(text.clone()),
                        )
                    }),
            )
    }

    /// What the person set aside, said once.
    fn set_aside(text: &str, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let text = SharedString::from(text.to_owned());
        h_flex()
            .id("usage-set-aside")
            .test_support()
            .role(Role::Note)
            .aria_label(text.clone())
            .gap_2()
            .items_center()
            .px_3()
            .py_2()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .text_color(theme.muted_foreground)
            .child(
                Icon::new(IconName::Check)
                    .size_4()
                    .flex_none()
                    .text_color(theme.success),
            )
            .child(div().min_w_0().child(text))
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
                .children(Self::row_buttons(row, row.action.is_none(), cx)),
            )
            .into_any_element()
    }

    /// An unused row's choices (Only when I ask, Keep listed), then Edit, Open in Library, Turn
    /// off (or on) when `with_turn_off`, and Delete.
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
        let only = BTreeSet::from([resource_id]);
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
        buttons.extend([edit.into_any_element(), open.into_any_element()]);
        buttons.extend(turn_off.map(IntoElement::into_any_element));
        buttons.push(delete.into_any_element());
        buttons
    }

    fn selection_bar(&self, page: Option<&UsagePage>, cx: &Context<Self>) -> AnyElement {
        let count = self.selected.len();
        let summary =
            SharedString::from(copy::selection_summary(count, self.selected_idle_tokens()));
        // A change in flight shows as busy: the selection can't start another until it ends.
        let busy = self.is_busy(cx);
        let saves_without_automatic_invocation = |id: &ResourceId| {
            page.and_then(|page| page.loads.as_ref())
                .into_iter()
                .flat_map(|loads| &loads.groups)
                .flat_map(|group| &group.rows)
                .any(|row| &row.resource_id == id && row.saves_without_automatic_invocation)
        };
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
            // Only what wasn't picked up can be kept listed.
            .when(self.selection_is_not_picked_up(), |bar| {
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
            .when(
                self.selection_can_turn_off_automatic_invocation(
                    saves_without_automatic_invocation,
                ),
                |bar| {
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
                },
            )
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
            .into_any_element()
    }

    /// The Instructions, folded under Always loaded.
    fn always_loaded(&self, always: &AlwaysLoaded, cx: &Context<Self>) -> AnyElement {
        let open = self.is_open(Fold::AlwaysLoaded, false);
        let theme = cx.theme();
        v_flex()
            .id("usage-instructions")
            .test_support()
            .role(Role::Group)
            .aria_label(copy::ALWAYS_LOADED)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .py_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        disclosure_button(
                            "usage-fold-always-loaded",
                            copy::ALWAYS_LOADED,
                            open,
                            cx,
                        )
                        .ml_neg_2p5()
                        .font_weight(FontWeight::SEMIBOLD)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.toggle(Fold::AlwaysLoaded, cx);
                        })),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.muted_foreground)
                            .child(always.meta.clone()),
                    )
                    .child(div().flex_1())
                    .when(self.width == WindowWidth::Regular, |header| {
                        header.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(copy::ALWAYS_LOADED_NOTE),
                        )
                    }),
            )
            .when(open, |section| {
                section.child(self.instructions(&always.rows, cx))
            })
            .into_any_element()
    }

    fn instructions(&self, rows: &[InstructionRow], cx: &Context<Self>) -> AnyElement {
        let header = TableRow::new()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(
                TableHead::new()
                    .flex_1()
                    .min_w(px(NAME_MIN_WIDTH))
                    .accessibility_label(copy::NAME_COLUMN)
                    .child(copy::NAME_COLUMN),
            )
            .when(self.width == WindowWidth::Regular, |header| {
                header.child(
                    narrowing_head(INSTRUCTION_HARNESSES_WIDTH)
                        .accessibility_label(copy::HARNESSES_COLUMN)
                        .child(div().truncate().child(copy::HARNESSES_COLUMN)),
                )
            })
            .child(
                fixed_head(INSTRUCTION_LINES_WIDTH)
                    .accessibility_label(copy::LINES_COLUMN)
                    .child(copy::LINES_COLUMN),
            )
            .child(
                fixed_head(EVERY_SESSION_WIDTH)
                    .text_right()
                    .accessibility_label(copy::EVERY_SESSION_COLUMN)
                    .child(copy::EVERY_SESSION_COLUMN),
            )
            .child(fixed_head(MENU_WIDTH).accessibility_label(copy::ACTIONS_COLUMN));
        flat(
            Table::new()
                .small()
                .accessibility_label("Instructions")
                .bg(gpui::transparent_black())
                .child(
                    TableHeader::new()
                        .bg(gpui::transparent_black())
                        .child(header),
                )
                .child(TableBody::new().children(rows.iter().enumerate().flat_map(
                    |(index, row)| {
                        let open = self.row_actions.as_ref() == Some(&row.resource_id);
                        std::iter::once(self.instruction_row(index, row, cx))
                            .chain(open.then(|| Self::instruction_actions(index, row, cx)))
                    },
                ))),
        )
    }

    fn instruction_row(&self, index: usize, row: &InstructionRow, cx: &Context<Self>) -> TableRow {
        let theme = cx.theme();
        TableRow::new()
            .min_h(px(INSTRUCTION_ROW_HEIGHT))
            .child(
                TableCell::new().flex_1().min_w(px(NAME_MIN_WIDTH)).child(
                    div()
                        .id(("usage-instructions-row", index))
                        .test_support()
                        .role(Role::Group)
                        .aria_label(SharedString::from(row.label.clone()))
                        .min_w_0()
                        .ml_neg_2()
                        .truncate()
                        .child(open_link(
                            ("usage-instructions-open", index).into(),
                            &row.name,
                            &row.resource_id,
                            Some(row.evidence.as_str()),
                            cx,
                        )),
                ),
            )
            .when(self.width == WindowWidth::Regular, |line| {
                line.child(
                    narrowing_cell(INSTRUCTION_HARNESSES_WIDTH)
                        .text_color(theme.muted_foreground)
                        .child(div().min_w_0().truncate().child(row.harnesses.clone())),
                )
            })
            .child(
                fixed_cell(INSTRUCTION_LINES_WIDTH)
                    .text_color(if row.over {
                        theme.warning
                    } else {
                        theme.muted_foreground
                    })
                    .children(row.length.clone()),
            )
            .child(
                fixed_cell(EVERY_SESSION_WIDTH)
                    .text_right()
                    .child(row.tokens.clone()),
            )
            .child(fixed_cell(MENU_WIDTH).text_right().child(self.row_menu(
                ("usage-instructions-more", index).into(),
                &row.name,
                &row.resource_id,
                cx,
            )))
    }

    fn instruction_actions(index: usize, row: &InstructionRow, cx: &Context<Self>) -> TableRow {
        let name = &row.name;
        let edit = {
            let resource_id = row.resource_id.clone();
            app_button(
                SharedString::from(format!("usage-instructions-edit-{index}")),
                ButtonRole::Neutral,
            )
            .small()
            .label(copy::EDIT)
            .accessibility_label(copy::edit_label(name))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.row_actions = None;
                cx.emit(UsageViewEvent::EditResource(resource_id.clone()));
            }))
        };
        let open = {
            let resource_id = row.resource_id.clone();
            app_button(
                SharedString::from(format!("usage-instructions-open-in-library-{index}")),
                ButtonRole::Neutral,
            )
            .small()
            .label(copy::OPEN_IN_LIBRARY)
            .accessibility_label(format!("Open {name} in Library"))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.row_actions = None;
                cx.emit(UsageViewEvent::OpenResource(resource_id.clone()));
            }))
        };
        actions_line(
            actions_toolbar(("usage-instructions-actions", index).into(), name)
                .child(edit)
                .child(open),
        )
    }

    /// The list: what leads it (a note, or what Kitling waits for), then every group.
    fn loads(&self, loads: &LoadsSection, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let intro = loads.intro.as_ref().map(|intro| match intro {
            LoadsIntro::Reading => Skeleton::new()
                .secondary()
                .w_full()
                .h(px(LOAD_ROW_HEIGHT * 2.))
                .rounded(theme.radius_lg)
                .into_any_element(),
            LoadsIntro::Watching {
                progress,
                fraction,
                text,
            } => v_flex()
                .id("usage-watching")
                .test_support()
                .role(Role::Group)
                .aria_label(SharedString::from(format!(
                    "{}, {progress}. {text}",
                    copy::WATCHING_HEADING
                )))
                .gap_2()
                .child(
                    h_flex()
                        .gap_3()
                        .items_baseline()
                        .child(
                            heading("usage-watching-heading", copy::WATCHING_HEADING, 2)
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_color(theme.muted_foreground)
                                .child(progress.clone()),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(WATCHING_BAR_HEIGHT))
                        .rounded_full()
                        .bg(theme.muted)
                        .child(
                            div()
                                .h_full()
                                .w(relative(*fraction))
                                .rounded_full()
                                .bg(theme.chart_2),
                        ),
                )
                .child(div().text_color(theme.muted_foreground).child(text.clone()))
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
                        .map(|group| self.load_group(group, true, cx)),
                ),
            )
            .into_any_element()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one group: its header, explainer, reasons, rows, and how many it shows"
    )]
    fn load_group(&self, group: &LoadGroup, folds: bool, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let kind = group.kind;
        let slug = kind.slug();
        // A review shows its list whole: it never folds.
        let folds = folds && kind.folds();
        let open = !folds || self.is_open(Fold::Group(kind), group.open);
        let show_all = self.show_all.contains(&kind);
        let shown = if show_all {
            group.rows.len()
        } else {
            copy::ROWS_SHOWN.min(group.rows.len())
        };
        let more_view = cx.weak_entity();
        v_flex()
            .id(SharedString::from(format!("usage-group-{slug}")))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(group.title.clone()))
            .child(self.group_header(group, open, folds, shown, cx))
            .children(
                group
                    .explainer
                    .as_ref()
                    .filter(|_| open || !folds)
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
            .when(open, |content| {
                content
                    .children(group.rows.iter().take(shown).flat_map(|row| {
                        let open = self.row_actions.as_ref() == Some(&row.resource_id);
                        std::iter::once(self.load_row(row, cx))
                            .chain(open.then(|| Self::load_row_actions(row, cx)))
                    }))
                    .when(group.rows.len() > copy::ROWS_SHOWN, |content| {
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
                                .on_click(move |_, _, cx| {
                                    let _ = more_view.update(cx, |view, cx| {
                                        view.show_all_in(kind, !show_all, cx);
                                    });
                                }),
                            ),
                        )
                    })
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
            .gap_3()
            .items_center()
            .py_1()
            .when(folds, |header| {
                header.border_t_1().border_color(theme.border)
            })
            .when(open, |header| {
                header.child(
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
                )
            })
            .child(if folds {
                disclosure_button(
                    SharedString::from(format!("usage-fold-{}", kind.slug())),
                    SharedString::from(format!("{} {}", group.heading, group.count)),
                    open,
                    cx,
                )
                .when(!open, gpui::Styled::ml_neg_2p5)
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

    /// One row, alike in every group: select it, open it by its name, see why it's here and
    /// what it adds to every session, then act on it.
    #[expect(
        clippy::too_many_lines,
        reason = "one row: its selection, name, kind, reason, cost, and actions"
    )]
    fn load_row(&self, row: &LoadRow, cx: &Context<Self>) -> AnyElement {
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
                    actions
                        .child(
                            app_button(
                                keyed_id("usage-row-action", key.clone()),
                                ButtonRole::Neutral,
                            )
                            .small()
                            .label(action.label())
                            .accessibility_label(format!("{} {}", action.label(), row.name))
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.row_actions = None;
                                    match action {
                                        RowAction::TurnOff => view.turn_off(&ids, false, cx),
                                        RowAction::DeleteCopy => view.delete(&ids, cx),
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
        h_flex()
            .id(keyed_id("usage-row", key.clone()))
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
                Checkbox::new(keyed_id("usage-row-select", key.clone()))
                    .small()
                    .accessibility_label(copy::select_row_label(&row.name))
                    .checked(self.selected.contains(&row.resource_id))
                    .on_click(move |checked, _, cx| {
                        let checked = *checked;
                        let _ = toggle_view.update(cx, |view, cx| {
                            view.set_selected(&toggle_id, checked, cx);
                        });
                    }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_3()
                    .items_center()
                    // Names share one column so kinds and reasons line up; a long name truncates.
                    .child(
                        h_flex()
                            .flex_none()
                            .w(relative(NAME_SHARE))
                            .min_w(px(NAME_MIN_WIDTH))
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
                    .when(self.width == WindowWidth::Regular, |line| {
                        line.child(
                            div()
                                .w(px(KIND_WIDTH))
                                .flex_none()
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
                            .text_color(theme.muted_foreground)
                            .child(row.detail.clone()),
                    ),
            )
            .child(number_cell(row.cost.clone(), LOAD_COST_WIDTH))
            .child(actions)
            .into_any_element()
    }

    fn content(&self, page: &UsagePage, track_width: f32, cx: &Context<Self>) -> Vec<AnyElement> {
        let mut content = Vec::new();
        if let (Some(headline), Some(context)) = (&page.headline, &page.context) {
            content.push(Self::startup(
                headline,
                context,
                page.summary.as_ref(),
                track_width,
                cx,
            ));
        }
        if let Some(summary) = &page.summary {
            content.push(self.review.map_or_else(
                || self.summary(page, summary, cx),
                |review| self.review(page, summary, review, cx),
            ));
            return content;
        }
        if let Some(set_aside) = &page.set_aside {
            content.push(Self::set_aside(set_aside, cx));
        }
        if page.loads.is_some() || page.always_loaded.is_some() {
            content.push(
                v_flex()
                    .children(page.loads.as_ref().map(|loads| self.loads(loads, cx)))
                    .children(
                        page.always_loaded
                            .as_ref()
                            .map(|always| v_flex().mt_4().child(self.always_loaded(always, cx))),
                    )
                    .into_any_element(),
            );
        }
        content
    }

    /// Below the chart once usage can be judged: what to fix, what was used, and a line to the
    /// rest.
    fn summary(&self, page: &UsagePage, summary: &Summary, cx: &Context<Self>) -> AnyElement {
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
                        .children(summary.fixes.iter().map(|fix| Self::fix_card(fix, cx))),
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
                    .map(|used| self.used_section(used, earning, cx)),
            )
            .into_any_element()
    }

    /// One fix: what's wrong and why, what fixing it saves, and the list that fixes it.
    fn fix_card(fix: &FixCard, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let slug = fix.review.slug();
        let review = fix.review;
        h_flex()
            .id(SharedString::from(format!("usage-fix-{slug}")))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(fix.title.clone()))
            .flex_wrap()
            .gap_x_6()
            .gap_y_3()
            .items_center()
            .p_4()
            .rounded(theme.radius_lg)
            .border_1()
            .border_color(theme.border)
            .bg(theme.colors.list)
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(FIX_TEXT_MIN_WIDTH))
                    .gap_1()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(fix.title.clone()),
                    )
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(fix.body.clone()),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_4()
                    .items_center()
                    .children(
                        fix.saves.as_ref().map(|saves| {
                            div().font_weight(FontWeight::SEMIBOLD).child(saves.clone())
                        }),
                    )
                    .child(
                        app_button(
                            SharedString::from(format!("usage-fix-open-{slug}")),
                            ButtonRole::Neutral,
                        )
                        .small()
                        .label(fix.action.clone())
                        .accessibility_label(format!("{}: {}", fix.action, fix.title))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.open_review(Some(review), cx);
                        })),
                    ),
            )
            .into_any_element()
    }

    /// What was used in the period, most used first: how often, its trend, and its cost. Its
    /// first rows show; the rest open in place, in the same rows. A row's menu acts on it as
    /// the lists' do, with the actions of its row in `earning`.
    fn used_section(
        &self,
        used: &UsedSection,
        earning: Option<&LoadGroup>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let show_all = self.show_all.contains(&GroupKind::Earning);
        let shown = if show_all {
            used.rows.len()
        } else {
            USED_SHOWN.min(used.rows.len())
        };
        let actions_of = |row: &UsedRow| {
            earning.and_then(|group| {
                group
                    .rows
                    .iter()
                    .find(|load| load.resource_id == row.resource_id)
            })
        };
        v_flex()
            .id("usage-used")
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(used.heading.clone()))
            .child(
                h_flex()
                    .gap_3()
                    .items_baseline()
                    .pb_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        heading("usage-used-heading", used.heading.clone(), 2)
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .child(used.meta.clone()),
                    ),
            )
            .children(used.rows.iter().take(shown).flat_map(|row| {
                let load = actions_of(row);
                let open = self.row_actions.as_ref() == Some(&row.resource_id);
                std::iter::once(self.used_row(row, load.is_some(), cx)).chain(
                    load.filter(|_| open)
                        .map(|load| Self::load_row_actions(load, cx)),
                )
            }))
            .when(used.rows.len() > USED_SHOWN, |section| {
                section.child(
                    h_flex().pt_2().child(
                        disclosure_button(
                            "usage-used-all",
                            if show_all {
                                SharedString::from(copy::SHOW_FEWER)
                            } else {
                                SharedString::from(copy::show_more_label(
                                    used.rows.len() - USED_SHOWN,
                                ))
                            },
                            show_all,
                            cx,
                        )
                        .ml_neg_2p5()
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.show_all_in(GroupKind::Earning, !show_all, cx);
                        })),
                    ),
                )
            })
            // Past what the engine sent, said once every row it sent shows.
            .children(
                used.capped
                    .as_ref()
                    .filter(|_| shown == used.rows.len())
                    .map(|capped| {
                        div()
                            .id("usage-used-capped")
                            .test_support()
                            .role(Role::Note)
                            .aria_label(SharedString::from(capped.clone()))
                            .pt_2()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(capped.clone())
                    }),
            )
            .into_any_element()
    }

    fn used_row(&self, row: &UsedRow, with_menu: bool, cx: &Context<Self>) -> AnyElement {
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
                    .when(regular, |row_line| {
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
                            .text_color(theme.muted_foreground)
                            .child(row.usage.clone()),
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
            .child(
                number_cell(row.startup.clone().unwrap_or_default(), LOAD_COST_WIDTH)
                    .text_color(theme.foreground),
            )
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

    /// A list the summary opened in its place, under a way back.
    fn review(
        &self,
        page: &UsagePage,
        summary: &Summary,
        review: Review,
        cx: &Context<Self>,
    ) -> AnyElement {
        let list = match review {
            Review::Instructions => page.always_loaded.as_ref().map(|always| {
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_baseline()
                            .child(
                                heading("usage-review-heading", REVIEW_INSTRUCTIONS, 2)
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(always.meta.clone()),
                            ),
                    )
                    .child(self.instructions(&always.rows, cx))
                    .into_any_element()
            }),
            review => page
                .loads
                .as_ref()
                .and_then(|loads| summary.group(loads, review))
                .map(|group| self.load_group(group, false, cx)),
        };
        v_flex()
            .id(SharedString::from(format!(
                "usage-review-{}",
                review.slug()
            )))
            .test_support()
            .gap_4()
            .child(
                h_flex().child(
                    quiet_button("usage-review-back", cx)
                        .icon(IconName::ArrowLeft)
                        .label(BACK)
                        .ml_neg_2p5()
                        .on_click(cx.listener(|view, _, _, cx| view.open_review(None, cx))),
                ),
            )
            .child(list.unwrap_or_else(|| {
                div()
                    .id("usage-review-empty")
                    .test_support()
                    .role(Role::Note)
                    .aria_label(REVIEW_EMPTY)
                    .text_color(cx.theme().muted_foreground)
                    .child(REVIEW_EMPTY)
                    .into_any_element()
            }))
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
        let page = self.page(cx);
        // How wide a bar of the largest harness draws, at least: the window less the sidebar
        // (as if shown), the gutters, and the row's name and total. It decides which stretches
        // are wide enough to print their count.
        let track_width = f32::from(window.viewport_size().width)
            - f32::from(SIDEBAR_MEASUREMENTS.width(false))
            - CHART_ROW_BESIDE_BAR;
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
        v_flex()
            .id("usage-route")
            .test_support()
            .role(Role::Main)
            .aria_label(copy::PAGE_TITLE)
            .size_full()
            .text_sm()
            .bg(cx.theme().background)
            .child(self.toolbar(period_control, reading, cx))
            .children(
                page.as_deref()
                    .and_then(|page| page.notice.as_ref())
                    .map(|notice| Self::notice_line(*notice, cx)),
            )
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

/// A table drawn on the page, pulled out by its cells' padding so its text lines up with the
/// heading above it.
fn flat(table: impl IntoElement) -> AnyElement {
    div()
        .mx(px(-TABLE_CELL_INSET))
        .child(table)
        .into_any_element()
}

/// A row's actions, named for the row they act on.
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

/// The line under a row while its menu is open.
fn actions_line(actions: Toolbar) -> TableRow {
    TableRow::new().child(TableCell::new().w_full().child(actions))
}

/// A table head of a fixed `width`. Table cells shrink by default, so a fixed column would
/// otherwise give way to the name column.
fn fixed_head(width: f32) -> TableHead {
    TableHead::new().w(px(width)).flex_shrink_0().min_w_0()
}

fn fixed_cell(width: f32) -> TableCell {
    TableCell::new().w(px(width)).flex_shrink_0().min_w_0()
}

/// The words column: `width` while there's room, narrower (its text truncating) before the
/// name column would go under its minimum.
fn narrowing_head(width: f32) -> TableHead {
    TableHead::new().w(px(width)).min_w_0()
}

fn narrowing_cell(width: f32) -> TableCell {
    TableCell::new().w(px(width)).min_w_0()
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
    quiet_open_button(id, name.to_owned(), cx)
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
/// what can't be told is the picked-up colour, faint and outlined.
fn part_fill(part: BarPart, cx: &App) -> Hsla {
    let theme = cx.theme();
    match part {
        BarPart::Instructions => theme.chart_3,
        BarPart::PickedUp | BarPart::CantTell => theme.chart_2,
        BarPart::NotPickedUp => theme.chart_1,
    }
}

fn swatch(part: BarPart, cx: &App) -> gpui::Div {
    let fill = part_fill(part, cx);
    if part == BarPart::CantTell {
        div()
            .bg(fill.opacity(CANT_TELL_FILL_OPACITY))
            .border_1()
            .border_color(fill)
    } else {
        div().bg(fill)
    }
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

/// One stretch of a bar; it prints its count only when the count fits, never clipped.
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
        .text_color(if segment.part == BarPart::CantTell {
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
