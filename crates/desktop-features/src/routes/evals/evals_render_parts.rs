use super::evals_presenters::{
    self as copy, CheckKind, EvalGroup, EvalRow, Picker, PickerRow, RowRunMark, ScoreTile,
    SheetAction, Stat, StatusKind, StepLine, StepStyle,
};
use super::evals_view::EvalsView;
use crate::features::harness_icons::icon_with_size;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, disclosure_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::status::{Tone, muted_line, plain_status_line, status_line, text_line};
use engine::eval_records::CheckSwitch;
use engine::eval_scoring::ScoreBand;
use gpui::{
    AnyElement, App, ClickEvent, Entity, FontWeight, Hsla, IntoElement, Pixels, Role, SharedString,
    WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::Sizable as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName,
    checkbox::Checkbox,
    collapsible::Collapsible,
    command::{Command, CommandGroup, CommandItem, CommandState},
    h_flex,
    popover::Popover,
    v_flex,
};
use runtime::harness_catalog::display_name;

const STAT_MIN_WIDTH: f32 = 96.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TileSize {
    Inspector,
}

impl TileSize {
    const fn side(self) -> f32 {
        match self {
            Self::Inspector => 84.,
        }
    }
}

pub(super) fn band_color(band: Option<ScoreBand>, cx: &App) -> Hsla {
    let theme = cx.theme();
    match band {
        Some(ScoreBand::Great | ScoreBand::Good) => theme.success,
        Some(ScoreBand::NeedsWork) => theme.warning,
        Some(ScoreBand::Poor) => theme.danger,
        None => theme.muted_foreground,
    }
}

pub(super) const fn status_icon(kind: StatusKind) -> (IconName, Tone) {
    match kind {
        StatusKind::Better => (IconName::ArrowUp, Tone::Success),
        StatusKind::Worse => (IconName::ArrowDown, Tone::Error),
        StatusKind::Problem => (IconName::TriangleAlert, Tone::Warning),
        StatusKind::Danger => (IconName::TriangleAlert, Tone::Error),
        StatusKind::Neutral => (IconName::Minus, Tone::Neutral),
    }
}

pub(super) fn kind_status_line(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    kind: StatusKind,
    cx: &App,
) -> AnyElement {
    let (icon, tone) = status_icon(kind);
    if kind == StatusKind::Neutral {
        plain_status_line(id, label, tone, cx).into_any_element()
    } else {
        status_line(id, label, tone, icon, cx).into_any_element()
    }
}

pub(super) const fn pass_icon(passed: bool) -> (IconName, Tone) {
    if passed {
        (IconName::CircleCheck, Tone::Success)
    } else {
        (IconName::CircleX, Tone::Error)
    }
}

/// Work in flight that changes as it goes ("Running, 4 min left"): a spinner and a label that
/// is read when reached, never announced as it changes.
pub(super) fn running_line(
    id: impl Into<gpui::ElementId>,
    label: SharedString,
    cx: &App,
) -> AnyElement {
    row_run_line(
        id,
        label,
        gpui_component::spinner::Spinner::new()
            .xsmall()
            .into_any_element(),
        cx,
    )
}

pub(super) fn row_run_status(
    id: impl Into<gpui::ElementId>,
    mark: RowRunMark,
    label: SharedString,
    cx: &App,
) -> AnyElement {
    match mark {
        RowRunMark::Going => running_line(id, label, cx),
        RowRunMark::Paused => row_run_line(id, label, pause_mark(cx), cx),
        RowRunMark::Queued => row_run_line(
            id,
            label,
            Icon::empty()
                .path(crate::features::sidebar::QUEUED_ICON_PATH)
                .xsmall()
                .into_any_element(),
            cx,
        ),
    }
}

pub(super) fn row_run_line(
    id: impl Into<gpui::ElementId>,
    label: SharedString,
    mark: AnyElement,
    cx: &App,
) -> AnyElement {
    h_flex()
        .gap_1()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(mark)
        .child(text_line(id, label).min_w_0())
        .into_any_element()
}

pub(super) fn pause_mark(cx: &App) -> AnyElement {
    Icon::empty()
        .path(crate::features::sidebar::PAUSE_ICON_PATH)
        .xsmall()
        .text_color(cx.theme().warning)
        .into_any_element()
}

/// The run strip's lead line ("Standard: 3 of 6 trials", "Paused at 3 of 6 trials: …"): its
/// `mark` and words at body size, the strip's main fact, wrapping in a narrow window rather
/// than losing its end.
pub(super) fn strip_line(
    id: impl Into<gpui::ElementId>,
    label: SharedString,
    mark: AnyElement,
) -> AnyElement {
    h_flex()
        .min_w_0()
        .gap_1()
        .items_center()
        .text_sm()
        .child(div().flex_none().child(mark))
        .child(text_line(id, label).min_w_0())
        .into_any_element()
}

/// Compact inline score pill for overview list rows: score number in a tinted badge beside the
/// band word, so color never carries the meaning alone.
pub(super) fn score_pill(id: impl Into<gpui::ElementId>, tile: &ScoreTile, cx: &App) -> AnyElement {
    let color = band_color(tile.band, cx);
    h_flex()
        .id(id)
        .test_support()
        .role(Role::Image)
        .aria_label(tile.label.clone())
        .gap_2()
        .items_center()
        .child(
            div()
                .px_1p5()
                .py(px(1.))
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(color.opacity(0.45))
                .bg(cx.theme().colors.list.blend(color.opacity(0.1)))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(tile.score.clone()),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .truncate()
                .child(tile.word),
        )
        .into_any_element()
}

/// Consistent status icon + label for overview list rows.
pub(super) fn overview_row_status(
    id: impl Into<gpui::ElementId>,
    row: &EvalRow,
    cx: &App,
) -> AnyElement {
    if let Some((mark, running)) = &row.running {
        return row_run_status(id, *mark, running.clone(), cx);
    }
    if row.group == EvalGroup::Stopped {
        return row_run_line(id, row.status.clone(), pause_mark(cx), cx);
    }
    if row.kind != StatusKind::Neutral {
        return kind_status_line(id, row.status.clone(), row.kind, cx);
    }
    if matches!(row.group, EvalGroup::Tested | EvalGroup::QuickChecks) {
        return status_line(
            id,
            row.status.clone(),
            Tone::Success,
            IconName::CircleCheck,
            cx,
        )
        .into_any_element();
    }
    plain_status_line(id, row.status.clone(), Tone::Neutral, cx).into_any_element()
}

pub(super) fn score_tile(
    id: impl Into<gpui::ElementId>,
    tile: &ScoreTile,
    size: TileSize,
    cx: &App,
) -> AnyElement {
    let color = band_color(tile.band, cx);
    let large = size == TileSize::Inspector;
    v_flex()
        .id(id)
        .test_support()
        .role(Role::Image)
        .aria_label(tile.label.clone())
        .flex_none()
        .size(px(size.side()))
        .items_center()
        .justify_center()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(color.opacity(0.5))
        .bg(cx.theme().colors.list.blend(color.opacity(0.08)))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .when(large, gpui::Styled::text_2xl)
                .when(!large, gpui::Styled::text_sm)
                .child(tile.score.clone()),
        )
        .when(large, |this| {
            this.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tile.change.clone().unwrap_or_else(|| tile.word.into())),
            )
        })
        .into_any_element()
}

pub(super) fn stat_item(stat: &Stat, value: AnyElement, cx: &App) -> AnyElement {
    v_flex()
        .id(stat.id)
        .test_support()
        .role(Role::Group)
        .aria_label(stat.spoken.clone())
        .min_w(px(STAT_MIN_WIDTH))
        // Its value keeps its own width: a button never stretches across the column.
        .items_start()
        .gap_0p5()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(stat.label),
        )
        .child(value)
        .children(stat.note.clone().map(|note| {
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(note)
        }))
        .into_any_element()
}

pub(super) fn stat_value(stat: &Stat, cx: &App) -> AnyElement {
    let value = div()
        .text_base()
        .font_weight(FontWeight::MEDIUM)
        .child(stat.value.clone());
    if stat.kind == StatusKind::Neutral {
        return value.into_any_element();
    }
    let (icon, tone) = status_icon(stat.kind);
    let color = tone.text_color(cx);
    h_flex()
        .gap_1()
        .items_center()
        .child(Icon::new(icon).size_3p5().text_color(color))
        .child(value)
        .into_any_element()
}

pub(super) fn tag(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    cx: &App,
) -> AnyElement {
    let label = label.into();
    div()
        .id(id)
        .flex_none()
        .px_1p5()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(label)
        .into_any_element()
}

/// An inspector section: a group named by its level 3 heading.
pub(super) fn section(
    id: &'static str,
    heading_text: SharedString,
    body: Vec<AnyElement>,
    cx: &App,
) -> AnyElement {
    v_flex()
        .id(id)
        .test_support()
        .role(Role::Group)
        .aria_label(heading_text.clone())
        .gap_2()
        .child(
            heading(SharedString::from(format!("{id}-heading")), heading_text, 2)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground),
        )
        .children(body)
        .into_any_element()
}

pub(super) fn disclosure(
    id: &'static str,
    label: SharedString,
    open: bool,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    content: impl FnOnce() -> AnyElement,
    cx: &App,
) -> Collapsible {
    Collapsible::new()
        .open(open)
        .items_start()
        .gap_1()
        .child(
            // Pulled out by the button's padding, so its chevron lines up with the text above
            // and below it.
            disclosure_button(id, label, open, cx)
                .ml_neg_2p5()
                .on_click(on_toggle),
        )
        .when(open, |this| this.content(content()))
}

const ASK_WIDTH: f32 = 400.;

/// One of the skill's automatic runs, as a checkbox: `enabled` is false while the eval it runs
/// can't be read. Unticking switches it off at once; ticking asks first, in a popover over the
/// Edit eval sheet's footer, what each run does and costs, and only Turn on switches it
/// on.
pub(super) fn check_box(
    id: &'static str,
    label: &'static str,
    checked: bool,
    enabled: bool,
    check: CheckKind,
    view: &EvalsView,
    weak: WeakEntity<EvalsView>,
) -> AnyElement {
    let checkbox = Checkbox::new(id)
        .label(label)
        .checked(checked)
        .disabled(!enabled);
    if checked || !enabled {
        return checkbox
            .on_click(move |checked, _, cx| {
                let on = CheckSwitch::from(*checked);
                let _ = weak.update(cx, |view, cx| view.set_check(check, on, cx));
            })
            .into_any_element();
    }
    let ask = view
        .asking
        .as_ref()
        .filter(|ask| ask.check == check)
        .cloned();
    let (toggled, ticked) = (weak.clone(), weak.clone());
    Popover::new(("evals-check-ask", check as usize))
        .open(ask.is_some())
        .anchor(gpui::Anchor::BottomLeft)
        .on_open_change(move |open, _, cx| {
            let _ = toggled.update(cx, |view, cx| {
                if *open {
                    view.ask_automatic_run(check, cx);
                } else {
                    view.cancel_automatic_run(cx);
                }
            });
        })
        .trigger(checkbox.on_click(move |_, _, cx| {
            let _ = ticked.update(cx, |view, cx| view.ask_automatic_run(check, cx));
        }))
        // Focus moves into the ask, where Cancel and Turn on are a Tab away.
        .track_focus(&view.ask_focus)
        .content({
            let focus = view.ask_focus.clone();
            move |_, _, _| {
                ask.as_ref().map_or_else(
                    || div().into_any_element(),
                    |ask| ask_content(ask, &weak, &focus),
                )
            }
        })
        .into_any_element()
}

pub(super) fn ask_content(
    ask: &copy::AutomaticRunAsk,
    view: &WeakEntity<EvalsView>,
    focus: &gpui::FocusHandle,
) -> AnyElement {
    let (cancel, turn_on) = (view.clone(), view.clone());
    v_flex()
        .id("evals-check-ask-body")
        .test_support()
        .track_focus(focus)
        .w(px(ASK_WIDTH))
        .gap_3()
        .child(heading("evals-check-ask-title", ask.title, 2).font_weight(FontWeight::SEMIBOLD))
        .child(text_line("evals-check-ask-does", ask.does.clone()))
        .children(ask.costs.clone().map(|costs| {
            text_line("evals-check-ask-costs", costs).font_weight(FontWeight::SEMIBOLD)
        }))
        .child(
            h_flex()
                .gap_2()
                .justify_end()
                .child(
                    app_button("evals-check-ask-cancel", ButtonRole::Neutral)
                        .label(super::run_popover::CANCEL)
                        .on_click(move |_, _, cx| {
                            let _ = cancel.update(cx, EvalsView::cancel_automatic_run);
                        }),
                )
                .child(
                    app_button("evals-check-ask-turn-on", ButtonRole::Primary)
                        .label(copy::TURN_ON)
                        .on_click(move |_, _, cx| {
                            let _ = turn_on.update(cx, EvalsView::turn_on_automatic_run);
                        }),
                ),
        )
        .into_any_element()
}

pub(super) fn render_step(id: &str, index: usize, step: &StepLine, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let id = SharedString::from(format!("{id}-step-{index}"));
    match step.style {
        StepStyle::Line => text_line(id, step.text.clone()).into_any_element(),
        StepStyle::Said | StepStyle::Ran => {
            let body = div()
                .id(SharedString::from(format!("{id}-text")))
                .test_support()
                .role(Role::Label)
                .aria_label(format!("{}: {}", step.label, step.text))
                .text_sm();
            let body = if step.style == StepStyle::Ran {
                body.px_2()
                    .py_1p5()
                    .rounded(theme.radius)
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(theme.border)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
            } else {
                body.pl_2().border_l_2().border_color(theme.border)
            };
            v_flex()
                .id(id)
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(step.label),
                )
                .child(body.child(step.text.clone()))
                .into_any_element()
        }
    }
}

pub(super) fn automatic_runs(
    this: &EvalsView,
    inspector: &super::evals_presenters::Inspector,
    view: &WeakEntity<EvalsView>,
    cx: &App,
) -> Option<AnyElement> {
    if inspector.sheet_action != Some(SheetAction::Edit) {
        return None;
    }
    let checks = inspector.checks;
    let enabled = checks.blocked.is_none();
    Some(
        v_flex()
            .id("evals-checks")
            .test_support()
            .role(Role::Group)
            .aria_label(copy::RUN_AUTOMATICALLY)
            .w_full()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child(copy::RUN_AUTOMATICALLY),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(check_box(
                        "evals-check-on-save",
                        copy::CHECK_ON_SAVE,
                        checks.on_save,
                        enabled,
                        CheckKind::OnSave,
                        this,
                        view.clone(),
                    ))
                    // One left on by a source since removed can still be turned off.
                    .when(checks.follows_source || checks.before_update, |boxes| {
                        boxes.child(check_box(
                            "evals-check-before-update",
                            copy::CHECK_BEFORE_UPDATE,
                            checks.before_update,
                            enabled,
                            CheckKind::BeforeUpdate,
                            this,
                            view.clone(),
                        ))
                    })
                    .when_some(checks.blocked, |this, reason| {
                        this.child(muted_line("evals-checks-blocked", reason, cx))
                    }),
            )
            .into_any_element(),
    )
}

pub(super) fn small_harness_icon(harness: domain::harness::HarnessId, cx: &App) -> AnyElement {
    icon_with_size(harness, cx.theme().mode.is_dark(), px(12.))
}

pub(super) fn harness_name(harness: domain::harness::HarnessId, cx: &App) -> gpui::Div {
    h_flex()
        .gap_1()
        .child(small_harness_icon(harness, cx))
        .child(display_name(harness))
}

/// The picker: Kit's command palette over the skills an eval can be added to, in its Suggested
/// and All skills groups, each row the skill's name over its usage line. The search matches
/// names; choosing a row (a click, or Return on the highlighted one) opens its sheet. The list
/// scrolls past `max_list_height`. Typing redraws only the palette, never the page.
pub(super) fn picker(
    id: &'static str,
    picker: &Picker,
    state: &Entity<CommandState>,
    max_list_height: Pixels,
    bordered: bool,
    view: &WeakEntity<EvalsView>,
) -> AnyElement {
    let groups = [
        (copy::PICKER_SUGGESTED, &picker.suggested),
        (copy::PICKER_ALL, &picker.all),
    ]
    .into_iter()
    .filter(|(_, rows)| !rows.is_empty())
    .collect::<Vec<_>>();
    // A confirmed row's place, its group then its row, names its skill.
    let skills = groups
        .iter()
        .map(|(_, rows)| {
            rows.iter()
                .map(|row| row.resource_id.clone())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let view = view.clone();
    groups
        .into_iter()
        .fold(Command::new(state), |command, (title, rows)| {
            command.group(
                CommandGroup::new()
                    .label(title)
                    .items(rows.iter().map(picker_item)),
            )
        })
        .placeholder(copy::SEARCH_SKILLS)
        .max_h(max_list_height)
        .bordered(bordered)
        .empty(move |_, _, cx| {
            div().p_2().child(muted_line(
                SharedString::from(format!("{id}-none")),
                copy::NO_MATCHING_SKILL,
                cx,
            ))
        })
        .on_confirm(move |at, window, cx| {
            let Some(resource_id) = skills
                .get(at.section)
                .and_then(|rows| rows.get(at.row))
                .cloned()
            else {
                return;
            };
            let _ = view.update(cx, |view, cx| view.open_sheet(&resource_id, window, cx));
        })
        .into_any_element()
}

fn picker_item(row: &PickerRow) -> CommandItem {
    let (name, line) = (row.name.clone(), row.line.clone());
    CommandItem::new()
        .label(row.name.clone())
        .child(move |_, cx| {
            let muted = cx.theme().muted_foreground;
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .gap_2()
                .child(
                    v_flex()
                        .min_w_0()
                        .items_start()
                        .child(div().min_w_0().truncate().child(name.clone()))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(muted)
                                .child(line.clone()),
                        ),
                )
                .child(Icon::new(IconName::ChevronRight).text_color(muted))
        })
}
