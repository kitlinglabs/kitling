//! Virtualized list rows and grid cards of the Resource collection view.

use super::{
    CollectionEmitter, ResourceCollectionEvent, ResourceCollectionView, ResourceRowAction,
};
use crate::features::{
    resource_components::kind_tile as resource_kind_tile, resource_components::resource_kind_icon,
};
use crate::routes::library::library_presenters::{
    EditLead, ResourceRowLabels, resource_grid_row_count, resource_sort_shows_usage,
    resource_usage_caption, resource_usage_level, row_description, rows_show_kind_icon,
};
use crate::routes::library::library_projection::ResourceListView;
use crate::routes::library::library_route::LibraryCollectionView;
use crate::routes::library::request_presenters::WANTS_MORE_TOOLS;
use crate::routes::library::share_sheet::{SHARE, SharedSkill};
use crate::routes::library::tag_presenters::TAG;
use crate::routes::resources::resource_presenters::{
    COPY_INVOCATION, NOT_INSTALLED_ANYWHERE_LABEL, SHOW_IN_FINDER, current_plugin_name,
    resource_invocation_command, resource_row_local_path, turn_off_label,
};
use crate::routes::resources::resource_route::turn_off::TurnOffTarget;
use crate::routes::resources::selection::SelectedResource;
use desktop_ui::primitives::selectable_surface::{SelectableSurface as _, SurfaceFill};
use desktop_ui::primitives::status::{Tone as StatusTone, badge as status_badge};
use desktop_ui::tokens::RESOURCE_COMPACT_ROW_HEIGHT;
use desktop_ui::tokens::RESOURCE_GRID_CARD_HEIGHT;
use desktop_ui::tokens::RESOURCE_GRID_COLUMNS;
use desktop_ui::tokens::RESOURCE_GRID_COLUMNS_U16;
use desktop_ui::tokens::RESOURCE_GRID_ROW_HEIGHT;
use desktop_ui::tokens::RESOURCE_ROW_HEIGHT;
use domain::resource::ResourceKind;
use engine::insights::activity::ResourceInsightSummary;
use engine::read_models::{ResourceListEntry, ResourcePage};
use gpui::{
    App, Context, ElementId, IntoElement, Pixels, Role, SharedString, Window, div, prelude::*, px,
    uniform_list,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, StyledExt as _,
    checkbox::Checkbox,
    h_flex,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
};
use std::{ops::Range, rc::Rc};

/// Per-frame display choices shared by every visible row or card.
#[derive(Clone, Copy)]
struct RowDisplay {
    show_usage: bool,
    show_kind: bool,
    compact: bool,
}

/// One page entry with the labels projected for its row or card.
#[derive(Clone, Copy)]
struct ProjectedRow<'a>(&'a ResourceListEntry, &'a ResourceRowLabels);

/// A card's description leading: two lines fit between its name row and its usage row.
const GRID_DESCRIPTION_LINE_HEIGHT: f32 = 16.;
/// The usage meter's slot: its count ("999+ uses" at most) and three 4 px bars with 2 px between
/// them, right-aligned. A row without a meter keeps this slot empty, so rows stay aligned.
const USAGE_METER_WIDTH: f32 = 76.;
/// An empty usage bar's fill, as an opacity of the muted foreground.
const EMPTY_BAR_OPACITY: f32 = 0.35;
/// About 70 characters of `text_xs` description, beside the name in a compact row.
const RESOURCE_COMPACT_DESCRIPTION_MAX_WIDTH: f32 = 420.;
/// About 150 characters of `text_xs` description, under the name in a regular row: a wide
/// window shows most of a description, and the line still ends before it gets hard to follow.
const RESOURCE_DESCRIPTION_MAX_WIDTH: f32 = 960.;
/// The description tooltip's widest line: about 55 characters of `text_sm`, a readable measure
/// for a hover preview that never spans the window.
const DESCRIPTION_TOOLTIP_MAX_WIDTH: f32 = 360.;
/// The description tooltip's tallest: a preview of the description's lead, not the whole text. A
/// longer description ends in an ellipsis; the Resource's page shows all of it.
const DESCRIPTION_TOOLTIP_MAX_LINES: usize = 8;
/// An Off row's kind icon, dimmed: only the icon dims, and "Off" in words carries the meaning.
const OFF_KIND_ICON_OPACITY: f32 = 0.4;

/// A row or card's element id, keyed by its Resource rather than its position, so element state
/// (pressed, hovered, a tooltip) stays with the Resource when the page shifts.
fn resource_item_id(kind: &'static str, labels: &ResourceRowLabels) -> ElementId {
    (ElementId::from(kind), labels.accessibility_id.clone()).into()
}

fn projected_row<'a>(
    page: &'a ResourcePage,
    rows: &'a [ResourceRowLabels],
    index: usize,
) -> Option<ProjectedRow<'a>> {
    Some(ProjectedRow(page.entries.get(index)?, rows.get(index)?))
}

/// How a row stands in the selection: selected (alone, or among several), whether it is the
/// keyboard's row, and whether several are being selected (rows then carry a checkbox).
#[derive(Clone, Copy)]
struct RowSelection {
    selected: bool,
    active: bool,
    selecting: bool,
}

impl ResourceCollectionView {
    fn row_selection(&self, id: &str, cx: &App) -> RowSelection {
        let selection = self.selection.read(cx);
        selection.many().map_or_else(
            || {
                let selected = selection.is_selected(id);
                RowSelection {
                    selected,
                    active: selected,
                    selecting: false,
                }
            },
            |many| RowSelection {
                selected: many.contains(id),
                active: many.cursor().is_some_and(|cursor| cursor.as_str() == id),
                selecting: true,
            },
        )
    }

    /// A row's checkbox while several are being selected. It is not a tab stop: the list is one,
    /// and Space toggles its row.
    fn render_row_checkbox(
        id: &'static str,
        row: &ResourceListEntry,
        labels: &ResourceRowLabels,
        checked: bool,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let resource_id = row.id.clone();
        div()
            .flex_none()
            .child(
                Checkbox::new(resource_item_id(id, labels))
                    .tab_stop(false)
                    .accessibility_label(format!("Select {}", labels.name))
                    .checked(checked)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // The row's own click would toggle it back.
                        cx.stop_propagation();
                        this.click_resource(
                            resource_id.clone(),
                            gpui::Modifiers::default(),
                            window,
                            cx,
                        );
                    })),
            )
            .into_any_element()
    }

    fn row_display(&self, cx: &App) -> RowDisplay {
        let model = self.library_route.read(cx).model();
        RowDisplay {
            show_usage: resource_sort_shows_usage(model.resource_sort),
            show_kind: rows_show_kind_icon(model.kind_filter, model.kind_operator),
            compact: model.preferred_collection_view == LibraryCollectionView::CompactList,
        }
    }

    pub(super) fn render_list_rows(
        &self,
        visible_count: usize,
        view: &ResourceListView,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let page_entries = view.page.clone();
        let rows = Rc::clone(&view.rows);
        let scroll = self
            .library_route
            .read(cx)
            .model()
            .resource_list_scroll
            .clone();
        div()
            .size_full()
            .child(
                uniform_list(
                    "resource-rows",
                    visible_count,
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        let focus_ring = this.focus_ring(window, cx);
                        let display = this.row_display(cx);
                        range
                            .filter_map(|index| {
                                let row = projected_row(page_entries.as_ref()?, &rows, index)?;
                                Some(this.render_resource_row(
                                    index,
                                    visible_count,
                                    row,
                                    focus_ring,
                                    display,
                                    cx,
                                ))
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&scroll)
                .w_full()
                .h_full(),
            )
            .vertical_scrollbar(&scroll)
            .into_any_element()
    }

    pub(super) fn render_grid_rows(
        &self,
        visible_count: usize,
        view: &ResourceListView,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let page_entries = view.page.clone();
        let rows = Rc::clone(&view.rows);
        let scroll = self
            .library_route
            .read(cx)
            .model()
            .resource_grid_scroll
            .clone();
        div()
            .size_full()
            .child(
                uniform_list(
                    "resource-grid-rows",
                    resource_grid_row_count(visible_count),
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        let focus_ring = this.focus_ring(window, cx);
                        let display = this.row_display(cx);
                        range
                            .map(|row_index| {
                                let cards = (0..RESOURCE_GRID_COLUMNS)
                                    .map(|column_index| {
                                        let index =
                                            row_index * RESOURCE_GRID_COLUMNS + column_index;
                                        if index >= visible_count {
                                            return div()
                                                .h(px(RESOURCE_GRID_CARD_HEIGHT))
                                                .into_any_element();
                                        }
                                        page_entries
                                            .as_ref()
                                            .and_then(|page| projected_row(page, &rows, index))
                                            .map_or_else(
                                                || div().into_any_element(),
                                                |row| {
                                                    this.render_grid_card(
                                                        row_index,
                                                        column_index,
                                                        row,
                                                        focus_ring,
                                                        display,
                                                        cx,
                                                    )
                                                },
                                            )
                                    })
                                    .collect::<Vec<_>>();
                                div()
                                    .id(("resource-grid-row", row_index))
                                    .role(Role::Row)
                                    .aria_row_index(row_index + 1)
                                    .grid()
                                    .grid_cols(RESOURCE_GRID_COLUMNS_U16)
                                    .gap_3()
                                    .w_full()
                                    .h(px(RESOURCE_GRID_ROW_HEIGHT))
                                    .px_4()
                                    .py_2()
                                    .children(cards)
                                    .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&scroll)
                .w_full()
                .h_full(),
            )
            .vertical_scrollbar(&scroll)
            .into_any_element()
    }

    /// "From plugin release-tools" when `row`'s Resource came from a marketplace plugin, then
    /// "Updates paused" or "Update available" when its source's updates wait, or why its update
    /// waits on its eval check and for how long ("Update waits: checking · about 4 min", E12).
    fn plugin_line(&self, row: &ResourceListEntry, cx: &App) -> Option<String> {
        let sources = self.library.read(cx).sources().read(cx);
        let update_check = sources.eval_runs().and_then(|runs| {
            let runs = runs.read(cx);
            crate::routes::evals::waiting_update::library_row(
                runs.waiting_update(&row.id)?,
                runs.run_of(&row.id),
                crate::features::relative_time::now_ms(cx),
                crate::features::relative_time::zone(cx),
            )
        });
        sources.row_line(&row.id, update_check)
    }

    /// Whether `row`'s Resource waits for a yes on more tools: its "Wants more tools" marker.
    fn wants_more_tools(&self, row: &ResourceListEntry, cx: &App) -> bool {
        self.library
            .read(cx)
            .requests()
            .read(cx)
            .wants_more_tools(&row.id)
    }

    /// "● Wants more tools" after the name: words, with a small dot so it catches the eye in a
    /// long list. Never colour alone.
    fn render_request_marker(cx: &App) -> gpui::AnyElement {
        h_flex()
            .id("resource-request-marker")
            .test_support()
            .role(Role::Label)
            .aria_label(WANTS_MORE_TOOLS)
            .flex_none()
            .items_center()
            .gap_1()
            .text_xs()
            .font_medium()
            .text_color(cx.theme().warning)
            .child(div().size(px(6.)).rounded_full().bg(cx.theme().warning))
            .child(WANTS_MORE_TOOLS)
            .into_any_element()
    }

    fn row_label_with_marker(
        labels: &ResourceRowLabels,
        plugin: Option<&str>,
        wants_more_tools: bool,
    ) -> SharedString {
        let label = Self::row_label(labels, plugin);
        if wants_more_tools {
            format!("{label}, {}", WANTS_MORE_TOOLS.to_lowercase()).into()
        } else {
            label
        }
    }

    fn description_line(labels: &ResourceRowLabels, plugin: Option<&str>) -> SharedString {
        Self::with_plugin(&labels.description, plugin)
    }

    fn with_plugin(description: &SharedString, plugin: Option<&str>) -> SharedString {
        plugin.map_or_else(
            || description.clone(),
            |plugin| row_description(description, plugin).into(),
        )
    }

    /// A row's lead for an edit made in a harness folder, with a separator before the
    /// description when one follows.
    fn render_edit_lead(
        lead: &EditLead,
        has_description: bool,
        labels: &ResourceRowLabels,
        cx: &App,
    ) -> gpui::AnyElement {
        let text: SharedString = if has_description {
            format!("{} ·", lead.text).into()
        } else {
            lead.text.clone()
        };
        h_flex()
            .id(resource_item_id("resource-row-edit", labels))
            .flex_shrink_0()
            .gap_1()
            .text_xs()
            .when(lead.needs_you, |this| {
                this.child(
                    Icon::new(IconName::TriangleAlert)
                        .size_3()
                        .flex_none()
                        .text_color(cx.theme().warning),
                )
                .font_medium()
                .text_color(cx.theme().warning)
            })
            .when(!lead.needs_you, |this| {
                this.text_color(cx.theme().foreground)
            })
            .child(text)
            .into_any_element()
    }

    fn row_label(labels: &ResourceRowLabels, plugin: Option<&str>) -> SharedString {
        plugin.map_or_else(
            || labels.accessible_label.clone(),
            |plugin| format!("{}, {plugin}", labels.accessible_label).into(),
        )
    }

    /// A list row's accessible name and its copy, both naming its plugin.
    fn row_parts(
        &self,
        projected: ProjectedRow<'_>,
        display: RowDisplay,
        cx: &App,
    ) -> (SharedString, gpui::AnyElement) {
        let ProjectedRow(row, labels) = projected;
        let plugin = self.plugin_line(row, cx);
        let wants_more_tools = self.wants_more_tools(row, cx);
        (
            Self::row_label_with_marker(labels, plugin.as_deref(), wants_more_tools),
            Self::render_resource_row_copy(
                projected,
                plugin.as_deref(),
                wants_more_tools,
                display,
                cx,
            ),
        )
    }

    fn render_resource_row_copy(
        ProjectedRow(row, labels): ProjectedRow<'_>,
        plugin: Option<&str>,
        wants_more_tools: bool,
        display: RowDisplay,
        cx: &App,
    ) -> gpui::AnyElement {
        let id = labels.accessibility_id.clone();
        let name = h_flex()
            .min_w_0()
            .gap_2()
            .child(
                div()
                    .debug_selector(move || format!("resource-row-name-{id}"))
                    .min_w_0()
                    .text_sm()
                    .font_semibold()
                    .truncate()
                    .child(labels.name.clone()),
            )
            .when(wants_more_tools, |this| {
                this.child(Self::render_request_marker(cx))
            });
        // One muted line (about 70 characters in a compact row, about 100 in a regular one), so
        // the eye scans names; the tooltip previews more of the description. A row without one
        // draws none, so its name centres on the kind icon instead of an empty line.
        let description_text = Self::description_line(labels, plugin);
        let has_description = !description_text.is_empty();
        let description = has_description.then(|| {
            let full = Self::with_plugin(&labels.full_description, plugin);
            div()
                .id(resource_item_id("resource-row-description", labels))
                .max_w(px(if display.compact {
                    RESOURCE_COMPACT_DESCRIPTION_MAX_WIDTH
                } else {
                    RESOURCE_DESCRIPTION_MAX_WIDTH
                }))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .truncate()
                .tooltip(move |window, cx| {
                    let full = full.clone();
                    Tooltip::element(move |_, _| {
                        div()
                            .max_w(px(DESCRIPTION_TOOLTIP_MAX_WIDTH))
                            .line_clamp(DESCRIPTION_TOOLTIP_MAX_LINES)
                            .text_ellipsis()
                            .child(full.clone())
                    })
                    .build(window, cx)
                })
                .child(description_text)
        });
        // An edit made in a harness folder leads the line, in its own colour: the foreground for
        // an edit taken in, the warning colour beside a warning icon for one that needs the user.
        let description = match &labels.edit_lead {
            Some(lead) => Some(
                h_flex()
                    .min_w_0()
                    .gap_1()
                    .child(Self::render_edit_lead(lead, has_description, labels, cx))
                    .children(description.map(|description| description.flex_1().min_w_0()))
                    .into_any_element(),
            ),
            None => description.map(IntoElement::into_any_element),
        };
        h_flex()
            .flex_1()
            .min_w_0()
            .gap_3()
            .map(|this| {
                if display.compact {
                    // Name keeps its full width up to a limit; the description takes the rest.
                    this.child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_3()
                            .child(name.flex_shrink_0().max_w(px(280.)))
                            .children(
                                description
                                    .map(|description| div().flex_1().min_w_0().child(description)),
                            ),
                    )
                } else {
                    this.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(name)
                            .children(description),
                    )
                }
            })
            .when(display.show_usage, |this| {
                this.child(Self::render_usage(labels, &row.insights, Some(px(28.)), cx))
            })
            .into_any_element()
    }

    /// The activity-level bars shared by list rows and grid cards, after a short count of uses
    /// (none when nothing was used); the full count and period are in the tooltip and accessible
    /// name. With nothing reporting the Resource's usage it draws nothing in the meter's place,
    /// so the row keeps its layout.
    fn render_usage(
        labels: &ResourceRowLabels,
        insights: &ResourceInsightSummary,
        height: Option<Pixels>,
        cx: &App,
    ) -> gpui::AnyElement {
        let Some(filled) = resource_usage_level(insights) else {
            return div()
                .flex_shrink_0()
                .w(px(USAGE_METER_WIDTH))
                .when_some(height, gpui::Styled::h)
                .into_any_element();
        };
        let label = labels.usage.clone();
        h_flex()
            .id("resource-usage")
            .when_some(height, gpui::Styled::h)
            .test_support()
            .role(Role::Image)
            .aria_label(label.clone())
            .w(px(USAGE_METER_WIDTH))
            .justify_end()
            .gap_1p5()
            .flex_shrink_0()
            .children(resource_usage_caption(insights.load_count).map(|caption| {
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(caption)
            }))
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .child(
                div().flex().items_end().gap(px(2.)).h(px(14.)).children(
                    [6., 10., 14.]
                        .into_iter()
                        .enumerate()
                        .map(|(index, height)| {
                            div()
                                .w(px(4.))
                                .h(px(height))
                                .rounded(px(1.))
                                // Neutral: the accent is reserved for selection.
                                // An empty bar is a fainter muted fill, visible on every row
                                // surface; the hairline border colour all but vanished.
                                .bg(if index < filled {
                                    cx.theme().muted_foreground
                                } else {
                                    cx.theme().muted_foreground.opacity(EMPTY_BAR_OPACITY)
                                })
                        }),
                ),
            )
            .into_any_element()
    }

    /// Every copy of the resource was removed outside Kitling; it stays in the Library.
    fn render_installed_nowhere_badge() -> gpui::AnyElement {
        status_badge(
            "resource-not-installed-anywhere",
            NOT_INSTALLED_ANYWHERE_LABEL,
            StatusTone::Neutral,
        )
        .into_any_element()
    }

    #[allow(clippy::too_many_lines)] // One card, read top to bottom.
    fn render_grid_card(
        &self,
        row_index: usize,
        column_index: usize,
        ProjectedRow(row, labels): ProjectedRow<'_>,
        focus_ring: bool,
        display: RowDisplay,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let RowSelection {
            selected,
            active,
            selecting,
        } = self.row_selection(row.id.as_str(), cx);
        let resource_id = row.id.clone();
        let plugin = self.plugin_line(row, cx);
        let wants_more_tools = self.wants_more_tools(row, cx);
        div()
            .id(resource_item_id("resource-card", labels))
            .test_support()
            .role(Role::GridCell)
            .accessibility_id(labels.accessibility_id.clone())
            .aria_label(Self::row_label_with_marker(
                labels,
                plugin.as_deref(),
                wants_more_tools,
            ))
            .aria_selected(selected)
            .aria_row_index(row_index + 1)
            .aria_column_index(column_index + 1)
            .when(
                active,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .flex()
            .flex_col()
            .gap_1p5()
            .min_w_0()
            .h(px(RESOURCE_GRID_CARD_HEIGHT))
            .overflow_hidden()
            .p_3()
            .selectable_surface(SurfaceFill::Flush, selected, false, cx)
            .when(active && focus_ring, |this| {
                this.border_color(cx.theme().ring)
            })
            .child(Self::render_card_title(
                row,
                labels,
                RowSelection {
                    selected,
                    active,
                    selecting,
                },
                display,
                wants_more_tools,
                cx,
            ))
            .child(
                // A card has room for two lines of description; list rows keep one.
                div()
                    .id(resource_item_id("resource-card-description", labels))
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .text_xs()
                    .line_height(px(GRID_DESCRIPTION_LINE_HEIGHT))
                    .text_color(cx.theme().muted_foreground)
                    // A clamped line that still overflows ends in an ellipsis, not a cut glyph.
                    .line_clamp(2)
                    .text_ellipsis()
                    // A card words an edit made in a harness ahead of its description.
                    .child(labels.edit_lead.as_ref().map_or_else(
                        || Self::description_line(labels, plugin.as_deref()),
                        |lead| {
                            row_description(
                                &Self::description_line(labels, plugin.as_deref()),
                                &lead.text,
                            )
                            .into()
                        },
                    )),
            )
            .when(labels.metadata.is_some() || display.show_usage, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .children(labels.metadata.clone()),
                        )
                        .when(display.show_usage, |this| {
                            this.child(Self::render_usage(labels, &row.insights, None, cx))
                        }),
                )
            })
            .block_mouse_except_scroll()
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    let modifiers = event.modifiers();
                    if this.selection.read(cx).many().is_some()
                        || modifiers.platform
                        || modifiers.shift
                    {
                        this.click_resource(resource_id.clone(), modifiers, window, cx);
                    } else {
                        this.activate_grid_card(resource_id.clone(), row_index, cx);
                    }
                }),
            )
            .context_menu(self.row_context_menu(row, cx))
            .into_any_element()
    }

    /// A card's first line: its checkbox while selecting, kind, name, and markers.
    fn render_card_title(
        row: &ResourceListEntry,
        labels: &ResourceRowLabels,
        RowSelection {
            selected,
            selecting,
            ..
        }: RowSelection,
        display: RowDisplay,
        wants_more_tools: bool,
        cx: &Context<Self>,
    ) -> gpui::Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .when(selecting, |this| {
                this.child(Self::render_row_checkbox(
                    "resource-card-check",
                    row,
                    labels,
                    selected,
                    cx,
                ))
            })
            .when(display.show_kind, |this| {
                this.child(
                    div()
                        .flex_none()
                        .when(labels.off, |tile| tile.opacity(OFF_KIND_ICON_OPACITY))
                        .child(resource_kind_tile(row.kind, selected, cx)),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .font_semibold()
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(labels.name.clone()),
            )
            .when(wants_more_tools, |this| {
                this.child(Self::render_request_marker(cx))
            })
            .when(labels.installed_nowhere, |this| {
                this.child(Self::render_installed_nowhere_badge())
            })
    }

    /// The kind icon at a row's leading edge, tinted to match the row's selection, and dimmed
    /// on an Off row, whose description says "Off" in words.
    fn render_row_kind_icon(
        kind: ResourceKind,
        labels: &ResourceRowLabels,
        selected: bool,
        cx: &App,
    ) -> gpui::Div {
        let icon_selector = format!("resource-row-icon-{}", labels.accessibility_id);
        div()
            .debug_selector(move || icon_selector)
            .flex()
            .items_center()
            .justify_center()
            .size(px(24.))
            .flex_none()
            .rounded_md()
            .text_color(if selected {
                cx.theme().accent_foreground
            } else {
                cx.theme().muted_foreground
            })
            .when(labels.off, |this| this.opacity(OFF_KIND_ICON_OPACITY))
            .child(Icon::new(resource_kind_icon(kind)).size_4())
    }

    #[allow(clippy::too_many_lines)] // One list row, read top to bottom.
    fn render_resource_row(
        &self,
        index: usize,
        count: usize,
        projected: ProjectedRow<'_>,
        focus_ring: bool,
        display: RowDisplay,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let ProjectedRow(row, labels) = projected;
        let RowSelection {
            selected,
            active,
            selecting,
        } = self.row_selection(row.id.as_str(), cx);
        let resource_id = row.id.clone();
        let (label, copy) = self.row_parts(projected, display, cx);
        div()
            .id(resource_item_id("resource-row", labels))
            .test_support()
            .role(Role::ListBoxOption)
            .accessibility_id(labels.accessibility_id.clone())
            .aria_label(label)
            .aria_selected(selected)
            .aria_position_in_set(index + 1)
            .aria_size_of_set(count)
            .when(
                active,
                gpui::StatefulInteractiveElement::aria_active_descendant,
            )
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .h(px(if display.compact {
                RESOURCE_COMPACT_ROW_HEIGHT
            } else {
                RESOURCE_ROW_HEIGHT
            }))
            .flex_none()
            .relative()
            .overflow_hidden()
            .cursor_pointer()
            .when(active && focus_ring, |this| {
                this.border_1().border_color(cx.theme().ring)
            })
            .when(selected, |this| {
                // A brand-orange edge marks the selection; it carries no text, so the bright
                // brand shade is safe here.
                this.bg(cx.theme().list_active).child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(3.))
                        .bg(cx.theme().list_active_border),
                )
            })
            .when(!selected, |this| {
                this.hover(|style| style.bg(cx.theme().list_hover))
                    .active(|style| style.bg(cx.theme().secondary_active))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .gap_3()
                    .w_full()
                    .min_w_0()
                    .px_4()
                    .py_1()
                    .when(selecting, |this| {
                        this.child(Self::render_row_checkbox(
                            "resource-row-check",
                            row,
                            labels,
                            selected,
                            cx,
                        ))
                    })
                    .when(display.show_kind, |this| {
                        this.child(Self::render_row_kind_icon(row.kind, labels, selected, cx))
                    })
                    .child(copy)
                    .when(labels.installed_nowhere, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .self_center()
                                .child(Self::render_installed_nowhere_badge()),
                        )
                    }),
            )
            .when(index + 1 < count, |this| {
                this.child(
                    div()
                        .mx_4()
                        .h(px(1.))
                        .flex_none()
                        .bg(cx.theme().border.opacity(0.7)),
                )
            })
            .block_mouse_except_scroll()
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    this.click_resource(resource_id.clone(), event.modifiers(), window, cx);
                }),
            )
            .context_menu(self.row_context_menu(row, cx))
            .into_any_element()
    }

    /// Per-row right-click context menu for a Resource list row or grid card. Every item acts on
    /// this specific Resource regardless of what is currently selected.
    #[allow(clippy::too_many_lines)] // One flat menu, read top to bottom.
    fn row_context_menu(
        &self,
        row: &ResourceListEntry,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let emit = CollectionEmitter::new(cx);
        let mutation_pending = self
            .library_route
            .read(cx)
            .resource_mutation_pending(&row.id);
        let has_invocation =
            resource_invocation_command(&current_plugin_name(cx), row.kind, row.slug.as_str())
                .is_some();
        let data_root = self.library.read(cx).data_root();
        let has_local_path =
            resource_row_local_path(row.id.as_str(), row.origin_summary.as_deref(), data_root)
                .is_some();
        let resource_id = row.id.clone();
        let slug = row.slug.clone();
        let name = row.name.clone();
        let kind = row.kind;
        let off = row.off;
        let origin_summary = row.origin_summary.clone();
        let deletable = SelectedResource::from_entry(row);

        move |menu, _, _| {
            let emit_row = |action: ResourceRowAction| {
                let emit = emit.clone();
                move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                    emit.emit(ResourceCollectionEvent::RowAction(action.clone()), cx);
                }
            };
            let menu = menu.item(PopupMenuItem::new("Edit").on_click(emit_row(
                ResourceRowAction::Edit {
                    resource_id: resource_id.clone(),
                },
            )));
            let menu = if has_invocation {
                menu.item(PopupMenuItem::new(COPY_INVOCATION).on_click(emit_row(
                    ResourceRowAction::CopyInvocation {
                        kind,
                        slug: slug.clone(),
                    },
                )))
            } else {
                menu
            };
            let menu = menu.separator();
            let menu = if kind == ResourceKind::Instruction {
                menu
            } else {
                menu.item(
                    PopupMenuItem::new(turn_off_label(off))
                        .disabled(mutation_pending)
                        .on_click(emit_row(ResourceRowAction::SetOff {
                            target: TurnOffTarget {
                                resource_id: resource_id.clone(),
                                name: name.clone(),
                                kind,
                            },
                            turn_on: off,
                        })),
                )
            };
            let menu = menu.item(PopupMenuItem::new(TAG).on_click(emit_row(
                ResourceRowAction::Tag {
                    resource_id: resource_id.clone(),
                    name: name.clone(),
                },
            )));
            let menu =
                if kind == ResourceKind::Skill {
                    menu.item(PopupMenuItem::new(SHARE).on_click(emit_row(
                        ResourceRowAction::Share(SharedSkill {
                            resource_id: resource_id.clone(),
                            name: name.clone(),
                            slug: slug.as_str().to_owned(),
                        }),
                    )))
                } else {
                    menu
                };
            let menu = menu.item(PopupMenuItem::new("Version history").on_click(emit_row(
                ResourceRowAction::VersionHistory {
                    resource_id: resource_id.clone(),
                },
            )));
            let menu = if has_local_path {
                menu.item(PopupMenuItem::new(SHOW_IN_FINDER).on_click(emit_row(
                    ResourceRowAction::ShowInFinder {
                        resource_id: resource_id.clone(),
                        origin_summary: origin_summary.clone(),
                    },
                )))
            } else {
                menu
            };
            if let Some(selected) = deletable.clone() {
                menu.separator().item(
                    PopupMenuItem::new("Delete")
                        .disabled(mutation_pending)
                        .on_click(emit_row(ResourceRowAction::Delete(selected))),
                )
            } else {
                menu
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::test_harness::frame_harness;
    use desktop_app::navigation::Route;

    /// A row without a description centres its name on the kind icon, as a row with one
    /// centres its two lines.
    #[gpui::test]
    fn a_row_without_a_description_centres_its_name_on_its_icon(cx: &mut gpui::TestAppContext) {
        let (view, cx) = frame_harness(Route::Resources, cx);
        let id = view.read_with(cx, |view, cx| {
            view.library_route
                .read(cx)
                .model()
                .library_resource_page
                .as_ref()
                .and_then(|page| page.entries.first())
                .map_or_else(
                    || panic!("the seeded page lists rows"),
                    |entry| format!("resource-{}", entry.id),
                )
        });
        let bounds = |selector: String, cx: &mut gpui::VisualTestContext| {
            cx.debug_bounds(Box::leak(selector.into_boxed_str()))
                .unwrap_or_else(|| panic!("the first row draws its name and icon"))
        };
        let name = bounds(format!("resource-row-name-{id}"), cx);
        let icon = bounds(format!("resource-row-icon-{id}"), cx);
        let offset = (name.center().y - icon.center().y).abs();
        assert!(
            offset <= gpui::px(1.),
            "the name sits {offset:?} off the icon's centre (name {name:?}, icon {icon:?})"
        );
    }

    /// The selected Resources' ids while several are selected, or `None` while not selecting.
    fn many_ids(
        view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
        cx: &gpui::VisualTestContext,
    ) -> Option<Vec<String>> {
        view.read_with(cx, |view, cx| {
            view.resource_route
                .read(cx)
                .selection()
                .read(cx)
                .many()
                .map(|many| many.ids().map(ToString::to_string).collect())
        })
    }

    fn ids(names: &[usize]) -> Vec<String> {
        names
            .iter()
            .map(|index| format!("resource-{index}"))
            .collect()
    }

    /// The keyboard selects several: Shift+↓ starts a range at the selected row, Space toggles
    /// the keyboard's row, ⌘A takes every row, and Escape leaves selecting with the details
    /// reopening on the anchor; a second Escape closes them as before.
    #[gpui::test]
    fn the_keyboard_selects_several_resources(cx: &mut gpui::TestAppContext) {
        let (view, cx) = frame_harness(Route::Resources, cx);
        cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
        view.update_in(cx, |view, window, cx| {
            view.focus_library_collection(window, cx);
        });
        cx.simulate_keystrokes("down");
        crate::test_harness::settle(cx);
        assert_eq!(
            many_ids(&view, cx),
            None,
            "an arrow moves the single selection"
        );

        cx.simulate_keystrokes("shift-down shift-down");
        crate::test_harness::settle(cx);
        assert_eq!(many_ids(&view, cx), Some(ids(&[0, 1, 2])));
        let details_open = |view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
                            cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, cx| {
                let selection = view.resource_route.read(cx).selection().read(cx);
                selection
                    .selected_id()
                    .map(ToString::to_string)
                    .filter(|_| selection.inspector_visible())
            })
        };
        assert_eq!(
            details_open(&view, cx),
            None,
            "the details close while selecting"
        );

        cx.simulate_keystrokes("shift-up space");
        crate::test_harness::settle(cx);
        assert_eq!(
            many_ids(&view, cx),
            Some(ids(&[0])),
            "Space takes the keyboard's row out"
        );

        cx.simulate_keystrokes("down down space");
        crate::test_harness::settle(cx);
        assert_eq!(many_ids(&view, cx), Some(ids(&[0, 3])));

        cx.simulate_keystrokes("cmd-a");
        crate::test_harness::settle(cx);
        assert_eq!(many_ids(&view, cx), Some(ids(&[0, 3, 1, 2, 4, 5])));

        cx.simulate_keystrokes("escape");
        crate::test_harness::settle(cx);
        assert_eq!(many_ids(&view, cx), None);
        assert_eq!(
            details_open(&view, cx).as_deref(),
            Some("resource-3"),
            "the details reopen on the anchor"
        );
        cx.simulate_keystrokes("escape");
        crate::test_harness::settle(cx);
        assert_eq!(details_open(&view, cx), None, "the next Escape closes them");
    }

    /// Right-clicking a Resource row opens a row-scoped context menu (not the collection's
    /// New resource / Import menu) whose actions operate on that specific row, even while
    /// another row is selected; right-clicking empty canvas still opens New resource / Import.
    #[allow(clippy::too_many_lines)] // End-to-end context menu flow across row and empty canvas.
    #[gpui::test]
    fn right_clicking_a_row_opens_row_context_menu_and_acts_on_that_row(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::routes::resources::resource_presenters::{COPY_INVOCATION, SHOW_IN_FINDER};
        use crate::test_harness::{TempLibrary, open_library, settle_library};

        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let alpha = library
            .create_skill("Alpha", "# Alpha")
            .unwrap_or_else(|error| panic!("{error}"));
        let beta = library
            .create_skill("Beta", "# Beta")
            .unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        // Wide window so both the collection list and Alpha's detail pane stay visible.
        let window_handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_resize(window_handle, gpui::size(gpui::px(1200.), gpui::px(760.)));
        settle_library(cx);

        // Select Alpha first, then right-click Beta.
        view.update_in(cx, |view, window, cx| {
            view.resource_route.update(cx, |route, cx| {
                route.select(Some(alpha.clone()), cx);
                route.set_inspector_visible(true, cx);
                route.request_detail(window, cx);
            });
        });
        settle_library(cx);

        let snapshots = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                gpui_base::test_support::snapshots(window)
            })
        };
        let all_nodes = snapshots(cx);
        let beta_row = all_nodes
            .iter()
            .find(|node| node.label().is_some_and(|label| label.starts_with("Beta")))
            .cloned()
            .unwrap_or_else(|| {
                let labels: Vec<_> = all_nodes.iter().filter_map(|n| n.label()).collect();
                panic!("Beta row is not drawn; labels={labels:?}")
            });

        let right_click = |pos: gpui::Point<gpui::Pixels>, cx: &mut gpui::VisualTestContext| {
            cx.simulate_mouse_move(pos, None, gpui::Modifiers::default());
            cx.simulate_mouse_down(pos, gpui::MouseButton::Right, gpui::Modifiers::default());
            cx.simulate_mouse_up(pos, gpui::MouseButton::Right, gpui::Modifiers::default());
            settle_library(cx);
        };

        right_click(beta_row.bounds().center(), cx);
        let menu_nodes: Vec<_> = snapshots(cx)
            .into_iter()
            .filter(|node| node.role() == Some(gpui::Role::MenuItem))
            .collect();
        let menu_labels: Vec<String> = menu_nodes
            .iter()
            .filter_map(|node| node.label().map(str::to_owned))
            .collect();
        for expected in [
            "Edit",
            COPY_INVOCATION,
            "Turn off",
            "Tag",
            "Share",
            "Version history",
            SHOW_IN_FINDER,
            "Delete",
        ] {
            assert!(
                menu_labels.iter().any(|label| label == expected),
                "row context menu missing {expected:?}: {menu_labels:?}"
            );
        }
        assert!(
            !menu_labels
                .iter()
                .any(|label| label == "New resource" || label == "Import"),
            "collection menu leaked onto row right-click: {menu_labels:?}"
        );

        // Click `Copy invocation` on Beta: clipboard receives Beta's command, not Alpha's.
        let copy_item = menu_nodes
            .iter()
            .find(|node| node.label() == Some(COPY_INVOCATION))
            .unwrap_or_else(|| panic!("Copy invocation menu item not found"));
        cx.simulate_click(copy_item.bounds().center(), gpui::Modifiers::default());
        settle_library(cx);
        let clipboard = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(clipboard.as_deref(), Some("/kitling:beta"));

        // Right-click Beta again and choose `Edit`: Beta opens in inline Edit mode.
        right_click(beta_row.bounds().center(), cx);
        let edit_item = snapshots(cx)
            .into_iter()
            .find(|node| node.role() == Some(gpui::Role::MenuItem) && node.label() == Some("Edit"))
            .unwrap_or_else(|| panic!("Edit menu item not found"));
        cx.simulate_click(edit_item.bounds().center(), gpui::Modifiers::default());
        settle_library(cx);
        let (selected, editing) = view.read_with(cx, |view, cx| {
            let route = view.resource_route.read(cx);
            (
                route.selected_id_cloned(cx),
                route
                    .inspector_view()
                    .is_some_and(|inspector| inspector.read(cx).editing()),
            )
        });
        assert_eq!(selected.as_ref(), Some(&beta));
        assert!(
            editing,
            "Edit from row context menu enters inline Edit mode"
        );

        // Right-click empty canvas below the two rows: collection menu opens.
        let empty_pos = gpui::point(
            beta_row.bounds().center().x,
            beta_row.bounds().bottom() + gpui::px(80.),
        );
        right_click(empty_pos, cx);
        let empty_labels: Vec<String> = snapshots(cx)
            .into_iter()
            .filter(|node| node.role() == Some(gpui::Role::MenuItem))
            .filter_map(|node| node.label().map(str::to_owned))
            .collect();
        assert!(
            empty_labels.iter().any(|label| label == "New resource")
                && empty_labels.iter().any(|label| label == "Import"),
            "empty-canvas right-click did not open collection menu: {empty_labels:?}"
        );
    }
}
