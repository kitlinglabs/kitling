//! Draws the skills an eval can be added to: the toolbar's popover, and the page Evals opens on
//! while no skill has one.

use super::evals_presenters::{self as copy, EvalsPage};
use super::evals_render::INSPECTOR_MAX_WIDTH;
use super::evals_view::EvalsView;
use super::skill_picker::{self, Picker, PickerMatches, PickerRow};
use crate::features::collection_route::search_field;
use desktop_ui::keyed_id;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::selectable_surface::focus_band;
use desktop_ui::primitives::status::{muted_line, text_line};
use desktop_ui::primitives::windowed_rows::windowed_rows;
use desktop_ui::tokens;
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, IntoElement, Pixels, Role, SharedString,
    WeakEntity, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::command::{Command, CommandGroup, CommandItem, CommandState};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, h_flex, popover::Popover, scroll::ScrollableElement as _,
    v_flex,
};
use std::rc::Rc;

const PICKER_WIDTH: f32 = 400.;
const PICKER_LIST_MAX_HEIGHT: f32 = 320.;
const PICKER_LEAD_MAX_WIDTH: f32 = 640.;
const PICKER_SEARCH_WIDTH: f32 = 260.;
const PICKER_USAGE_WIDTH: f32 = 180.;

/// A list row with only its name, or its name over its usage when compact: the text, its
/// padding and the line above it.
const PICKER_ROW_HEIGHT: f32 = 47.5;
const PICKER_COMPACT_ROW_HEIGHT: f32 = 69.;

impl EvalsView {
    pub(super) fn render_add_eval(
        &self,
        page: &EvalsPage,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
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
                        .aria_label(skill_picker::PICKER_LABEL)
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
                                .child(skill_picker::PICKER_NOTE),
                        )
                })
                .into_any_element(),
        )
    }

    fn render_picker_suggested_card(&self, row: &PickerRow, cx: &Context<Self>) -> AnyElement {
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
            .when_some(self.row_focus.get(&row.resource_id), |this, focus| {
                this.track_focus(focus)
            })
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
            .focus_visible(|style| style.border_color(theme.ring).shadow(focus_band(cx)))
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
        &self,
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
            .when_some(self.row_focus.get(&row.resource_id), |this, focus| {
                this.track_focus(focus)
            })
            .w_full()
            .when_some(height, Styled::h)
            .px_4()
            .py_3()
            .cursor_pointer()
            .when(!first, |this| this.border_t_1().border_color(theme.border))
            .focus_visible(|style| style.shadow(focus_band(cx)))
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
        &self,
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
                        .map(|row| self.render_picker_suggested_card(row, cx)),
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
                        .map(|row| self.render_picker_suggested_card(row, cx)),
                )
                .into_any_element()
        };
        v_flex()
            .id("evals-picker-suggested-section")
            .w_full()
            .gap_2p5()
            .child(
                heading(
                    "evals-picker-suggested-heading",
                    skill_picker::PICKER_SUGGESTED,
                    3,
                )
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
        &self,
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
            &self.picker_scroll,
            move |index, _, cx| {
                let row = &picker.all[places[index]];
                let first = index == 0 && !follows;
                view.update(cx, |view, cx| {
                    view.render_picker_list_row(row, first, compact, Some(height), cx)
                })
                .unwrap_or_else(|_| gpui::Empty.into_any_element())
            },
        )
    }

    fn render_picker_all_section(
        &self,
        picker: &Rc<Picker>,
        matches: PickerMatches,
        search: &gpui::Entity<gpui_component::input::InputState>,
        compact: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let nothing = matches.is_empty();
        let search_input = search_field(
            "evals-picker-search",
            search,
            skill_picker::SEARCH_SKILLS,
            cx,
        );
        let header = if compact {
            v_flex()
                .w_full()
                .gap_2()
                .child(
                    heading("evals-picker-all-heading", skill_picker::PICKER_ALL, 3)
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
                    heading("evals-picker-all-heading", skill_picker::PICKER_ALL, 3)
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
            .aria_label(skill_picker::PICKER_ALL)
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
                                .child(skill_picker::PICKER_COL_USAGE),
                        )
                        .child(div().w(px(14.)).flex_none()),
                )
            })
            .when(nothing, |this| {
                this.child(div().px_4().py_6().child(muted_line(
                    "evals-picker-none",
                    skill_picker::NO_MATCHING_SKILL,
                    cx,
                )))
            })
            .children(matches.suggested.iter().enumerate().map(|(index, place)| {
                let row = &picker.suggested[*place];
                self.render_picker_list_row(row, index == 0, compact, None, cx)
            }))
            .child(self.render_picker_rows(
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

    pub(super) fn render_picker_page(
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
                                this.child(self.render_picker_suggested_section(
                                    &page.picker.suggested,
                                    compact,
                                    cx,
                                ))
                            })
                            .when(show_all_section, |this| {
                                this.child(self.render_picker_all_section(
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
        (skill_picker::PICKER_SUGGESTED, &picker.suggested),
        (skill_picker::PICKER_ALL, &picker.all),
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
        .placeholder(skill_picker::SEARCH_SKILLS)
        .max_h(max_list_height)
        .bordered(bordered)
        .empty(move |_, _, cx| {
            div().p_2().child(muted_line(
                SharedString::from(format!("{id}-none")),
                skill_picker::NO_MATCHING_SKILL,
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
