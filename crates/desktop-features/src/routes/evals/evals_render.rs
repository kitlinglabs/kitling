//! Lays out the Evals page: the list of skills grouped by whether they need the person, and the
//! inspector for the selected skill. Everything it draws is already in words in the page model
//! ([`super::evals_presenters::EvalsPage`]); rendering formats nothing.

use super::evals_presenters::{
    self as copy, Callout, CalloutAction, CheckKind, EvalRow, EvalsPage, FailureGroup, FooterLine,
    HarnessGrid, Inspector, Picker, PickerRow, QueuedLine, ReasonGroup, RowGroup, RowRunMark,
    ScoreTile, SheetAction, Stat, StatusKind, StepLine, StepStyle, StoppedStrip, Tests, TryColumn,
    TryModel,
};
use super::evals_view::{EVALS_CONTEXT, EvalsView, TRY_VIEWER_CONTEXT};
use super::run_strip::{self, RunningStrip};
use crate::actions::{
    CloseTry, NextTry, OpenTry, PreviousTry, RunEvals, SelectNextResource, SelectPreviousResource,
    StopEvals,
};
use crate::features::harness_icons::icon_with_size;
use crate::routes::paged_query_collection::{REFRESH_FAILED, TRY_AGAIN};
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, icon_button, toolbar_button,
};
use desktop_ui::primitives::empty_state::EmptyState;
use desktop_ui::primitives::feedback::loading_panel;
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{
    Tone, busy_line, muted_line, plain_status_line, status_line, text_line,
};
use desktop_ui::tokens;
use engine::eval_records::CheckSwitch;
use engine::eval_scoring::ScoreBand;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, FontWeight, Hsla, IntoElement, Pixels, Render,
    Role, SharedString, Size, WeakEntity, Window, div, prelude::*, px, size,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName,
    alert::Alert,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    collapsible::Collapsible,
    command::{Command, CommandGroup, CommandItem, CommandState},
    h_flex,
    popover::Popover,
    progress::Progress,
    scroll::ScrollableElement as _,
    tab::{Tab, TabBar},
    v_flex, v_virtual_list,
};
use gpui_component::{Selectable as _, Sizable as _};
use runtime::harness_catalog::display_name;

/// The list pane's width.
const LIST_WIDTH: f32 = 320.;
/// A stat of the stat bar, at its narrowest.
const STAT_MIN_WIDTH: f32 = 96.;
/// The score's popover.
const HOW_WIDTH: f32 = 340.;
/// Judge reasoning longer than this is clamped to two lines, with More.
const LONG_REASON: usize = 160;
/// A case's row under What failed and All.
const CASE_ROW_HEIGHT: f32 = 32.;
/// A list row: the name over its status.
const ROW_HEIGHT: f32 = 52.;
/// The inspector column's widest extent.
const INSPECTOR_MAX_WIDTH: f32 = 680.;
/// A harness column of the By harness grid.
const GRID_CELL_WIDTH: f32 = 96.;
/// The picker's width, in the empty page and the header's popover.
const PICKER_WIDTH: f32 = 400.;
/// The header popover's list scrolls past this height.
const PICKER_LIST_MAX_HEIGHT: f32 = 320.;
/// The empty page's list scrolls past this height.
const PICKER_PAGE_LIST_MAX_HEIGHT: f32 = 480.;

/// A group's heading in the list: its title, with room above.
const GROUP_HEADING_HEIGHT: f32 = 35.5;

/// One entry of the list: a group's heading, or a row of it (group, row).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ListEntry {
    Heading(usize),
    Row(usize, usize),
}

/// The list as its virtual list draws it: each group's heading then its rows, with their
/// heights. Laid out once per derived page.
#[derive(Default)]
pub(super) struct ListLayout {
    entries: Vec<ListEntry>,
    sizes: Rc<Vec<Size<Pixels>>>,
}

impl ListLayout {
    pub(super) fn of(page: &EvalsPage) -> Self {
        let entries = page
            .groups
            .iter()
            .enumerate()
            .flat_map(|(group, rows)| {
                std::iter::once(ListEntry::Heading(group))
                    .chain((0..rows.rows.len()).map(move |row| ListEntry::Row(group, row)))
            })
            .collect::<Vec<_>>();
        let sizes = entries
            .iter()
            .map(|entry| {
                let height = match entry {
                    ListEntry::Heading(_) => GROUP_HEADING_HEIGHT,
                    ListEntry::Row(..) => ROW_HEIGHT,
                };
                size(px(0.), px(height))
            })
            .collect();
        Self {
            entries,
            sizes: Rc::new(sizes),
        }
    }

    /// Where `resource_id`'s row is among the entries.
    pub(super) fn entry_of(
        &self,
        page: &EvalsPage,
        resource_id: &domain::identifiers::ResourceId,
    ) -> Option<usize> {
        self.entries.iter().position(|entry| {
            matches!(*entry, ListEntry::Row(group, row)
                if page.groups[group].rows[row].resource_id == *resource_id)
        })
    }
}

/// A score tile's size: the row's small one, or the inspector's, which adds the band word.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TileSize {
    Row,
    Inspector,
}

impl TileSize {
    const fn side(self) -> f32 {
        match self {
            Self::Row => 40.,
            Self::Inspector => 84.,
        }
    }
}

fn band_color(band: Option<ScoreBand>, cx: &App) -> Hsla {
    let theme = cx.theme();
    match band {
        Some(ScoreBand::Great | ScoreBand::Good) => theme.success,
        Some(ScoreBand::NeedsWork) => theme.warning,
        Some(ScoreBand::Poor) => theme.danger,
        None => theme.muted_foreground,
    }
}

const fn status_icon(kind: StatusKind) -> (IconName, Tone) {
    match kind {
        StatusKind::Better => (IconName::ArrowUp, Tone::Success),
        StatusKind::Worse => (IconName::ArrowDown, Tone::Error),
        StatusKind::Problem => (IconName::TriangleAlert, Tone::Warning),
        StatusKind::Neutral => (IconName::Minus, Tone::Neutral),
    }
}

/// A status line for `kind`. A neutral one ("First run", "No flags") is not news, so it has no
/// mark: a dash read as a stray character, and an empty slot as an odd indent.
fn kind_status_line(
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

/// A passed or failed mark.
const fn pass_icon(passed: bool) -> (IconName, Tone) {
    if passed {
        (IconName::CircleCheck, Tone::Success)
    } else {
        (IconName::CircleX, Tone::Error)
    }
}

/// Work in flight that changes as it goes ("Running · 4 min left"): a spinner and a label that
/// is read when reached, never announced as it changes.
fn running_line(id: impl Into<gpui::ElementId>, label: SharedString, cx: &App) -> AnyElement {
    row_run_line(
        id,
        label,
        gpui_component::spinner::Spinner::new()
            .xsmall()
            .into_any_element(),
        cx,
    )
}

/// A list row's run status beside its mark: a spinner while it goes, a pause glyph while it
/// waits on a limit, a clock while it's queued.
fn row_run_status(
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

/// A small muted line led by `mark`.
fn row_run_line(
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

/// The pause glyph, in the warning color beside words that say why the run waits.
fn pause_mark(cx: &App) -> AnyElement {
    Icon::empty()
        .path(crate::features::sidebar::PAUSE_ICON_PATH)
        .xsmall()
        .text_color(cx.theme().warning)
        .into_any_element()
}

/// The run strip's lead line ("Standard · 3 of 6 trials", "Paused at 3 of 6 trials: …"): its
/// `mark` and words at body size, the strip's main fact, wrapping in a narrow window rather
/// than losing its end.
fn strip_line(id: impl Into<gpui::ElementId>, label: SharedString, mark: AnyElement) -> AnyElement {
    h_flex()
        .min_w_0()
        .gap_1()
        .items_center()
        .text_sm()
        .child(div().flex_none().child(mark))
        .child(text_line(id, label).min_w_0())
        .into_any_element()
}

/// The score with its band word; color only tints it, the word says it.
fn score_tile(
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
        .bg(color.opacity(0.08))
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
                    .child(tile.word),
            )
        })
        .into_any_element()
}

/// One item of the stat bar: its label over its value, and a note under it. `value` is the
/// value as drawn (Quality's opens its checks).
fn stat_item(stat: &Stat, value: AnyElement, cx: &App) -> AnyElement {
    v_flex()
        .id(stat.id)
        .test_support()
        .role(Role::Group)
        .aria_label(stat.spoken.clone())
        .min_w(px(STAT_MIN_WIDTH))
        // Its value keeps its own width: a link never stretches across the column.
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

/// A stat's value at the bar's size, its mark beside it when it is news.
fn stat_value(stat: &Stat, cx: &App) -> AnyElement {
    let value = div()
        .text_base()
        .font_weight(FontWeight::MEDIUM)
        .child(stat.value.clone());
    if stat.kind == StatusKind::Neutral {
        return value.into_any_element();
    }
    let (icon, tone) = status_icon(stat.kind);
    let color = match tone {
        Tone::Success => cx.theme().success,
        Tone::Error => cx.theme().danger,
        _ => cx.theme().warning,
    };
    h_flex()
        .gap_1()
        .items_center()
        .child(Icon::new(icon).size_3p5().text_color(color))
        .child(value)
        .into_any_element()
}

/// A small tag beside a case ("Trigger", "Task") or a result's metadata ("Auto: after save").
fn tag(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>, cx: &App) -> AnyElement {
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

/// An inline link: persimmon at rest, as every link is (DESIGN.md, Persimmon accent).
fn link(id: impl Into<gpui::ElementId>, label: impl Into<SharedString>) -> Button {
    // No padding, so the link lines up with the text it sits among.
    Button::new(id).label(label.into()).link().px_0().h_auto()
}

/// A titled section of the inspector.
fn section(id: &'static str, heading: SharedString, body: Vec<AnyElement>, cx: &App) -> AnyElement {
    v_flex()
        .id(id)
        .test_support()
        .role(Role::Group)
        .aria_label(heading.clone())
        .gap_2()
        .child(
            div()
                .id(SharedString::from(format!("{id}-heading")))
                .role(Role::Heading)
                .aria_label(heading.clone())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().foreground)
                .child(heading),
        )
        .children(body)
        .into_any_element()
}

/// A disclosure: a chevron button that opens `content` under it. `content` is built only while
/// open, so a closed disclosure draws none of its rows.
fn disclosure(
    id: &'static str,
    label: SharedString,
    open: bool,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    content: impl FnOnce() -> AnyElement,
) -> Collapsible {
    Collapsible::new()
        .open(open)
        .items_start()
        .gap_1()
        .child(
            // Pulled out by the ghost button's padding, so its chevron lines up with the text
            // above and below it.
            h_flex().ml_neg_2p5().child(
                app_button(id, ButtonRole::Neutral)
                    .label(label)
                    .icon(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .ghost()
                    .aria_expanded(open)
                    .on_click(on_toggle),
            ),
        )
        .when(open, |this| this.content(content()))
}

/// The ask's width (E11).
const ASK_WIDTH: f32 = 400.;

/// One of the skill's automatic runs, as a checkbox: `enabled` is false while the eval it runs
/// can't be read. Unticking switches it off at once; ticking asks first, in a popover over the
/// Edit eval sheet's footer, what each run does and costs (E11), and only Turn on switches it
/// on.
fn check_box(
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

/// The ask's body: its title, what each run does, what it costs, then Cancel and Turn on.
fn ask_content(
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
        .child(
            div()
                .id("evals-check-ask-title")
                .test_support()
                .role(Role::Heading)
                .aria_label(ask.title)
                .font_weight(FontWeight::SEMIBOLD)
                .child(ask.title),
        )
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

/// One step of a trial: a plain line; what the harness said, under a muted "Said"; or a command
/// it ran, under "Ran", as code.
fn render_step(id: &str, index: usize, step: &StepLine, cx: &App) -> AnyElement {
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

/// Edit eval's Run automatically: the selected skill's automatic runs, ticked on or off at once
/// (switching one on asks first), and the "Auto: …" pill on its result says which are on. None
/// while the sheet drafts a first eval.
pub(super) fn automatic_runs(view: &WeakEntity<EvalsView>, cx: &App) -> Option<AnyElement> {
    let entity = view.upgrade()?;
    let this = entity.read(cx);
    let inspector = this.page.as_ref()?.inspector.as_ref()?;
    if inspector.sheet_action != Some(SheetAction::Edit) {
        return None;
    }
    let checks = inspector.checks;
    let enabled = checks.blocked.is_none();
    Some(
        h_flex()
            .id("evals-checks")
            .test_support()
            .role(Role::Group)
            .aria_label(copy::RUN_AUTOMATICALLY)
            .w_full()
            .items_start()
            .gap_4()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(copy::RUN_AUTOMATICALLY),
            )
            // A narrow sheet wraps the second check under the first, not under the label.
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_x_4()
                            .gap_y_1()
                            .child(check_box(
                                "evals-check-on-save",
                                copy::CHECK_ON_SAVE,
                                checks.on_save,
                                enabled,
                                CheckKind::OnSave,
                                this,
                                view.clone(),
                            ))
                            .child(check_box(
                                "evals-check-before-update",
                                copy::CHECK_BEFORE_UPDATE,
                                checks.before_update,
                                enabled,
                                CheckKind::BeforeUpdate,
                                this,
                                view.clone(),
                            )),
                    )
                    .when_some(checks.blocked, |this, reason| {
                        this.child(muted_line("evals-checks-blocked", reason, cx))
                    }),
            )
            .into_any_element(),
    )
}

/// A harness mark beside its name, at the size of a line of small text.
fn small_harness_icon(harness: domain::harness::HarnessId, cx: &App) -> AnyElement {
    icon_with_size(harness, cx.theme().mode.is_dark(), px(12.))
}

/// A harness mark beside its name.
fn harness_name(harness: domain::harness::HarnessId, cx: &App) -> gpui::Div {
    h_flex()
        .gap_1()
        .child(small_harness_icon(harness, cx))
        .child(display_name(harness))
}

/// The picker: Kit's command palette over the skills an eval can be added to, in its Suggested
/// and All skills groups, each row the skill's name over its usage line. The search matches
/// names; choosing a row (a click, or Return on the highlighted one) opens its sheet. The list
/// scrolls past `max_list_height`. Typing redraws only the palette, never the page.
fn picker(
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

/// A picker row: the skill's name over its usage line, with a chevron. The palette searches,
/// and names the row by, the skill's name.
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

impl EvalsView {
    fn render_row(row: &EvalRow, selected: bool, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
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
        div()
            .id(keyed_id("evals-row", key.to_owned()))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(row.label.clone())
            .aria_selected(selected)
            .relative()
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap_3()
            .px_4()
            .cursor_pointer()
            .when(selected, |this| {
                this.bg(theme.list_active).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(3.))
                        .bg(theme.list_active_border),
                )
            })
            .when(!selected, |this| {
                this.hover(|style| style.bg(theme.list_hover))
                    .active(|style| style.bg(theme.secondary_active))
            })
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
            .px_4()
            .pt_3()
            .pb_1()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(cx.theme().muted_foreground)
            .child(group.title.clone())
            .into_any_element()
    }

    /// The list entries `range` holds, as the virtual list asks for them.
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

    /// The header's Add eval: the picker, as a popover.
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

    /// The list pane's header: the page title and Add eval, over the bands' key.
    fn render_list_header(&self, page: &EvalsPage, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex().child(
            h_flex()
                .px_4()
                .gap_2()
                .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
                .flex_none()
                .items_center()
                .justify_between()
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .id("evals-title")
                        .test_support()
                        .role(Role::Heading)
                        .aria_label(copy::PAGE_TITLE)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(copy::PAGE_TITLE),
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

    fn render_toolbar(&self, inspector: &Inspector, cx: &Context<Self>) -> AnyElement {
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
            None => self.render_run_action(cx),
        };
        h_flex()
            .id("evals-toolbar")
            .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
            .flex_none()
            .px_4()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id("evals-skill-name")
                    .test_support()
                    .role(Role::Heading)
                    .aria_label(inspector.name.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(inspector.name.clone()),
            )
            .when(inspector.sheet_action == Some(SheetAction::Edit), |this| {
                this.child(Self::sheet_button(inspector, ButtonRole::Neutral, cx))
            })
            .child(
                app_button("evals-open-in-library", ButtonRole::Neutral)
                    .label(copy::OPEN_IN_LIBRARY)
                    .on_click(cx.listener(|this, _, _, cx| this.open_selected(cx))),
            )
            .child(action)
            .into_any_element()
    }

    /// Add eval or Edit eval for the selected skill.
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

    /// No skill has an eval yet: the page is the picker.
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
                    .px_4()
                    .py(px(64.))
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_2()
                            .child(
                                div()
                                    .id("evals-picker-title")
                                    .test_support()
                                    .role(Role::Heading)
                                    .aria_label(copy::EMPTY_TITLE)
                                    .text_2xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(copy::EMPTY_TITLE),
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

    /// The run in flight for the selected skill, its queued run, its stopped run, or the last
    /// run's notice.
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

    /// A run of the selected skill waiting behind another (E5 "Another run is going"): when it
    /// starts, and Cancel, which takes it out of the queue.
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

    /// The run's counts so far: passed, failed, and tokens.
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

    /// The person's run as it goes (E6) or waits (E7): one live region that announces its
    /// start and a pause only, the count and time left (or why it waits), a progress bar, the
    /// counts so far, and each failure as it lands.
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

    /// A stopped run: how far it got, its counts so far, and Finish run.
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

    /// The result's headline: the score tile, its eyebrow (the status, or "Quick check"), the
    /// one sentence with the score's help beside it, and what it ran and took in one line.
    fn render_headline(inspector: &Inspector, cx: &App) -> AnyElement {
        // When the headline carries the verdict ("Worse than v2. …") it carries its mark too,
        // so the change never rests on color or on a status line that isn't there.
        let mark = inspector.headline_mark.map(|kind| {
            let (icon, _) = status_icon(kind);
            let color = match kind {
                StatusKind::Better => cx.theme().success,
                StatusKind::Worse => cx.theme().danger,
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

    /// Run standard under a quick check: opens the Run popover set to Standard.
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
                ))
            })
            .into_any_element()
    }

    /// The stat bar (Triggers, Task, Quality, Security), Quality's checks to fix when opened,
    /// then the versions line, the harnesses when more than one ran, and committed results.
    fn render_breakdown(&self, inspector: &Inspector, cx: &Context<Self>) -> AnyElement {
        let breakdown = &inspector.breakdown;
        let stats = breakdown.stats.iter().map(|stat| {
            let value = if stat.id == "evals-quality" && breakdown.see_checks {
                // Quality is advice, its checks one click away, under the bar.
                link("evals-see-checks", format!("{} ›", stat.value))
                    .accessibility_label(copy::SEE_CHECKS)
                    .aria_expanded(self.open.checks)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open.checks = !this.open.checks;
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

    /// The versions line ("v1 68 → v2 68 · Same"); when it has more to say, a disclosure that
    /// opens each measure against the baseline and, with more than one earlier version, the
    /// versions to compare with.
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
                        app_button("evals-versions-toggle", ButtonRole::Neutral)
                            .label(versions.label.clone())
                            .icon(if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .ghost()
                            .aria_expanded(open)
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

    /// Tests × harness, offered when the harnesses disagree on a test.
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

    /// A case's row: its prompt on one line, its tag, what's `trailing` (a result), and a
    /// chevron when the whole row opens its trials (`open` with its accessible name).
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

    /// What a failing case's graders saw, under its row: two lines, then More.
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
                        link(
                            ("evals-failure-more", index),
                            if expanded { copy::LESS } else { copy::MORE },
                        )
                        .aria_expanded(expanded)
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

    /// The result's cases: What failed, grouped by why, beside All, one at a time.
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
        let heading = failures.map_or(copy::CASES, |(heading, _)| *heading);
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
                .aria_label(heading)
                .gap_2()
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .flex_wrap()
                        .child(
                            div()
                                .id("evals-failures-heading")
                                .role(Role::Heading)
                                .aria_label(heading)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(heading),
                        )
                        .children(control),
                )
                .children(body)
                .into_any_element(),
        )
    }

    /// The failing cases under their reasons' titles.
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

    /// How the score works: ⓘ beside the score, its three lines in a popover.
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

    /// One footer line, read as one label. A line in parts wraps between its parts, each part
    /// staying whole while it fits the width.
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

    /// One column of the try viewer: a version's try, its outcome, then its steps.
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

    /// The trial sheet's toolbar: its title, the previous and next trials when there is more
    /// than one, and Close.
    fn render_try_toolbar(tries: &TryModel, index: usize, cx: &Context<Self>) -> AnyElement {
        let total = tries.current.len();
        h_flex()
            .h(px(tokens::WINDOW_TOOLBAR_HEIGHT))
            .flex_none()
            .px_4()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id("evals-try-title")
                    .role(Role::Heading)
                    .aria_label(tries.title.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tries.title.clone()),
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

    /// The trial sheet's body: the case's whole prompt and what it passes on, then this
    /// version's trial beside the baseline's.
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
                    .px_6()
                    .py_5()
                    .gap_5()
                    .children(prompt)
                    .child(columns),
            )
            .into_any_element()
    }

    /// The try viewer, over the inspector: the test's tries, one at a time, with ← → between
    /// them and Esc to close.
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
                        .px_6()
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

    fn render_inspector(&self, page: &EvalsPage, cx: &Context<Self>) -> AnyElement {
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
                this.child(self.render_toolbar(inspector, cx))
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
                                .px_6()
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

    fn render_body(&self, cx: &Context<Self>) -> AnyElement {
        // Not set up: Set up evals comes first, whichever way the person came in.
        if let Some((setup, _)) = &self.setup {
            return setup.clone().into_any_element();
        }
        let Some(page) = self.page.clone() else {
            if let Some(error) = self.error.clone() {
                return v_flex()
                    .p_6()
                    .child(Alert::error("evals-error", error))
                    .into_any_element();
            }
            return v_flex()
                .p_6()
                .child(loading_panel("evals-loading", copy::LOADING, cx))
                .into_any_element();
        };
        let body = self.render_page(&page, cx);
        // A re-read that failed keeps the page and says so above it.
        if self.error.is_none() {
            return body;
        }
        v_flex()
            .size_full()
            .min_h_0()
            .child(
                div().px_4().py_2().child(RefreshStatus::failed(
                    "evals-refresh-failed",
                    REFRESH_FAILED,
                    Button::new("evals-refresh-retry")
                        .label(TRY_AGAIN)
                        .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                )),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    /// The page for a read overview: the list and inspector, the picker, or the empty state.
    fn render_page(&self, page: &EvalsPage, cx: &Context<Self>) -> AnyElement {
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
            .child(self.render_inspector(page, cx))
            .into_any_element()
    }
}

impl Render for EvalsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_setup(cx);
        self.derive_if_runs_moved(cx);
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
            .child(self.render_body(cx))
    }
}
