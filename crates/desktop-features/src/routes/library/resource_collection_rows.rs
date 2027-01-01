//! Virtualized list rows and grid cards of the Resource collection view: a checkbox revealed on
//! hover, the name, where it came from and the description (or what needs the person instead),
//! and nothing else but a quiet Off badge.

use super::{
    CollectionEmitter, ResourceCollectionEvent, ResourceCollectionView, ResourceRowAction,
};
use crate::features::resource_components::{
    kind_label, kind_tile as resource_kind_tile, resource_kind_icon,
};
use crate::routes::library::library_presenters::{
    ResourceListPresentation, ResourceRowLabels, ResourceRows, RowFix, resource_grid_row_count,
    resource_sort_uses_activity, resource_usage_caption, resource_usage_level, row_description,
    row_fixes, rows_show_kind_icon,
};
use crate::routes::library::library_projection::ResourceListView;
use crate::routes::library::project_page_header::ProjectKinds;
use crate::routes::library::request_presenters::WANTS_MORE_TOOLS;
use crate::routes::library::tag_presenters::TAG;
use crate::routes::resources::publish::share_sheet::{SHARE, SharedSkill};
use crate::routes::resources::resource_presenters::{
    COPY_INVOCATION, OFF, SHOW_IN_FINDER, resource_row_local_path, turn_off_label,
};
use crate::routes::resources::resource_route::turn_off::TurnOffTarget;
use crate::routes::resources::run_with::row_claude_command;
use crate::routes::resources::selection::SelectedResource;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::list_row::list_row_selection;
use desktop_ui::primitives::selectable_surface::{SelectableSurface as _, SurfaceFill};
use desktop_ui::primitives::status::{Tone as StatusTone, badge as status_badge};
use desktop_ui::tokens::{
    PAGE_GUTTER, RESOURCE_COMPACT_ROW_HEIGHT, RESOURCE_GRID_CARD_HEIGHT, RESOURCE_GRID_ROW_HEIGHT,
    RESOURCE_ROW_HEIGHT,
};
use domain::resource::ResourceKind;
use engine::insights::activity::ResourceInsightSummary;
use engine::read_models::{ResourceListEntry, ResourcePage};
use gpui::{
    App, Context, ElementId, IntoElement, Pixels, Role, SharedString, Window, div, prelude::*, px,
    uniform_list,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    checkbox::Checkbox,
    h_flex,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
};
use std::{ops::Range, rc::Rc};

#[derive(Clone)]
struct RowDisplay {
    show_usage: bool,
    /// Only where kinds mix (a Project's All tab): a single-kind page is its kind.
    show_kind: bool,
    /// Settings › General, Compact list: name and description on one line.
    compact: bool,
    decisions: RowDecisions,
}

/// How much of a decision its row shows.
#[derive(Clone, Copy, Eq, PartialEq)]
enum RowDecisions {
    /// The icon alone: the page lists everything.
    Icon,
    /// Why, in place of the description: beside the details, which offer the ways on.
    Reason,
    ReasonAndFixes,
}

#[derive(Clone, Copy)]
struct ProjectedRow<'a>(&'a ResourceListEntry, &'a ResourceRowLabels);

const GRID_DESCRIPTION_LINE_HEIGHT: f32 = 16.;
const USAGE_METER_WIDTH: f32 = 76.;
const EMPTY_BAR_OPACITY: f32 = 0.35;
const RESOURCE_DESCRIPTION_MAX_WIDTH: f32 = 960.;
const RESOURCE_COMPACT_DESCRIPTION_MAX_WIDTH: f32 = 420.;
const COMPACT_NAME_MAX_WIDTH: f32 = 280.;
const COMPACT_SOURCE_MAX_WIDTH: f32 = 160.;
/// Where a row came from gives up its width before the name gives up any.
const SOURCE_FLEX_SHRINK: f32 = 1000.;
/// The row's hover group: its checkbox shows while the pointer is over it.
const ROW_GROUP: &str = "resource-row";
/// The description tooltip's widest line: about 55 characters of `text_sm`, a readable measure
/// for a hover preview that never spans the window.
const DESCRIPTION_TOOLTIP_MAX_WIDTH: f32 = 360.;
const DESCRIPTION_TOOLTIP_MAX_LINES: usize = 8;
const OFF_KIND_ICON_OPACITY: f32 = 0.6;
const OFF_DESCRIPTION_OPACITY: f32 = 0.75;
const OTHER_VERSION_KEPT: &str = "The other version stays in Version history.";
const OFF_PILL_TOOLTIP: &str = "In your Library only, not delivered to any AI harness";

/// A row's element id, keyed by its Resource rather than its position, so element state
/// (pressed, hovered, a tooltip) stays with the Resource when the page shifts.
fn resource_item_id(kind: &'static str, labels: &ResourceRowLabels) -> ElementId {
    (ElementId::from(kind), labels.accessibility_id.clone()).into()
}

fn projected_row<'a>(
    page: &'a ResourcePage,
    rows: &'a ResourceRows,
    index: usize,
) -> Option<ProjectedRow<'a>> {
    Some(ProjectedRow(page.entries.get(index)?, rows.get(index)?))
}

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
                let active = selection.is_selected(id);
                let selected = active && selection.inspector_visible();
                RowSelection {
                    selected,
                    active,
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

    /// The leading checkbox: shown on hover, and on every row while several are selected.
    /// Checking one starts selecting several with that row.
    fn render_row_checkbox(
        id: &'static str,
        row: &ResourceListEntry,
        labels: &ResourceRowLabels,
        checked: bool,
        selecting: bool,
        place: impl FnOnce(Checkbox) -> Checkbox,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let resource_id = row.id.clone();
        let accessibility_id = labels.accessibility_id.clone();
        div()
            .debug_selector(move || format!("resource-row-check-{accessibility_id}"))
            .size_full()
            .when(!selecting, |this| {
                this.opacity(0.)
                    .group_hover(ROW_GROUP, |style| style.opacity(1.))
            })
            .child(
                place(Checkbox::new(resource_item_id(id, labels)))
                    .tab_stop(false)
                    .accessibility_label(format!("Select {}", labels.name))
                    .checked(checked)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // The row's own click would toggle it back.
                        cx.stop_propagation();
                        this.check_resource(resource_id.clone(), window, cx);
                    })),
            )
            .into_any_element()
    }

    fn row_display(&self, compact: bool, cx: &App) -> RowDisplay {
        let route = self.library_route.read(cx);
        let model = route.model();
        RowDisplay {
            show_usage: resource_sort_uses_activity(model.resource_sort),
            // A Project of one kind has nothing to tell apart.
            show_kind: rows_show_kind_icon(model.kind_filter)
                && route.project_kinds().is_none_or(ProjectKinds::mixed),
            compact,
            decisions: if !model.lists_not_synced() {
                RowDecisions::Icon
            } else if self.presentation == ResourceListPresentation::MasterDetail
                || self.selection.read(cx).many().is_some()
            {
                RowDecisions::Reason
            } else {
                RowDecisions::ReasonAndFixes
            },
        }
    }

    pub(super) fn render_list_rows(
        &self,
        visible_count: usize,
        view: &ResourceListView,
        compact: bool,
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
                        let display = this.row_display(compact, cx);
                        range
                            .filter_map(|index| {
                                let row = projected_row(page_entries.as_ref()?, &rows, index)?;
                                Some(this.render_resource_row(
                                    index,
                                    visible_count,
                                    row,
                                    focus_ring,
                                    &display,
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
        let columns = usize::from(self.grid_columns);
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
                    resource_grid_row_count(visible_count, columns),
                    cx.processor(move |this, range: Range<usize>, window, cx| {
                        let focus_ring = this.focus_ring(window, cx);
                        let display = this.row_display(false, cx);
                        range
                            .map(|row_index| {
                                let cards = (0..columns)
                                    .map(|column_index| {
                                        let index = row_index * columns + column_index;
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
                                                        (row_index, column_index),
                                                        row,
                                                        focus_ring,
                                                        &display,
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
                                    .grid_cols(this.grid_columns)
                                    .gap_3()
                                    .w_full()
                                    .h(px(RESOURCE_GRID_ROW_HEIGHT))
                                    .px(px(PAGE_GUTTER))
                                    .py_2()
                                    .children(cards)
                                    .into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&scroll)
                // With the first row's own, the space between two rows of cards.
                .pt_2()
                .w_full()
                .h_full(),
            )
            .vertical_scrollbar(&scroll)
            .into_any_element()
    }

    /// One card: the checkbox (on hover), kind where kinds mix, the name, and two lines of
    /// description. Like a row, nothing else.
    #[allow(clippy::too_many_lines)] // One card, read top to bottom.
    fn render_grid_card(
        &self,
        (row_index, column_index): (usize, usize),
        projected: ProjectedRow<'_>,
        focus_ring: bool,
        display: &RowDisplay,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let ProjectedRow(row, labels) = projected;
        let RowSelection {
            selected,
            active,
            selecting,
        } = self.row_selection(row.id.as_str(), cx);
        let resource_id = row.id.clone();
        let plugin = self.plugin_line(row, cx);
        let wants_more_tools = self.wants_more_tools(row, cx);
        let dim_off = labels.off;
        let source = self.row_source(row, cx);
        let description: SharedString = labels.edit_lead.as_ref().map_or_else(
            || labels.description.clone(),
            |lead| row_description(&labels.description, lead).into(),
        );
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
            .group(ROW_GROUP)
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
            .relative()
            // In the corner, so the hidden box never pushes the name off its description.
            .child(
                div()
                    .absolute()
                    .top_3()
                    .right_3()
                    .child(Self::render_row_checkbox(
                        "resource-card-check",
                        row,
                        labels,
                        selected && selecting,
                        selecting,
                        |checkbox| checkbox,
                        cx,
                    )),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .pr_6()
                    .when(display.show_kind, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .when(dim_off, |tile| tile.opacity(OFF_KIND_ICON_OPACITY))
                                .child(resource_kind_tile(
                                    resource_item_id("resource-card-kind", labels),
                                    row.kind,
                                    selected,
                                    cx,
                                )),
                        )
                    })
                    .child(
                        Self::render_row_heading(labels, source, wants_more_tools, true, cx)
                            .flex_1(),
                    )
                    .when(display.show_usage, |this| {
                        this.child(Self::render_usage(labels, &row.insights, None, cx))
                    }),
            )
            .child(
                // A card has room for two lines of description; list rows keep one.
                div()
                    .id(resource_item_id("resource-card-description", labels))
                    .test_support()
                    .w_full()
                    .min_w_0()
                    .text_xs()
                    .line_height(px(GRID_DESCRIPTION_LINE_HEIGHT))
                    .text_color(if dim_off {
                        cx.theme().muted_foreground.opacity(OFF_DESCRIPTION_OPACITY)
                    } else {
                        cx.theme().muted_foreground
                    })
                    // A clamped line that still overflows ends in an ellipsis, not a cut glyph.
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(description),
            )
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
        let line = sources.row_line(&row.id, update_check);
        // A plugin's line names it already.
        match self.row_source(row, cx).filter(|_| row.plugin.is_none()) {
            Some(source) => Some(line.map_or_else(
                || format!("From {source}"),
                |line| format!("From {source}. {line}"),
            )),
            None => line,
        }
    }

    /// Where `row` came from: its plugin, or the repository it follows. `None` for an item of
    /// the person's own.
    fn row_source(&self, row: &ResourceListEntry, cx: &App) -> Option<SharedString> {
        if let Some(plugin) = &row.plugin {
            return Some(plugin.clone().into());
        }
        let sources = self.library.read(cx).sources().read(cx);
        let status = sources.for_resource(&row.id)?;
        Some(
            crate::routes::discover::sources::source_presenters::list_name(&status.source.kind)
                .into(),
        )
    }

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

    /// Neutral inline "Off" pill for a mixed list, so Off resources stand apart from
    /// active ones without colour alone.
    fn render_off_pill(id: ElementId) -> gpui::AnyElement {
        div()
            .id((id.clone(), "tooltip"))
            .flex_none()
            .tooltip(|window, cx| Tooltip::new(OFF_PILL_TOOLTIP).build(window, cx))
            .child(status_badge(id, OFF, StatusTone::Neutral))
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

    fn render_edit_lead(
        lead: &SharedString,
        labels: &ResourceRowLabels,
        cx: &App,
    ) -> gpui::AnyElement {
        h_flex()
            .id(resource_item_id("resource-row-edit", labels))
            .flex_shrink_0()
            .gap_1()
            .text_xs()
            .text_color(cx.theme().foreground)
            .child(lead.clone())
            .into_any_element()
    }

    fn row_label(labels: &ResourceRowLabels, plugin: Option<&str>) -> SharedString {
        plugin.map_or_else(
            || labels.accessible_label.clone(),
            |plugin| format!("{}, {plugin}", labels.accessible_label).into(),
        )
    }

    fn row_parts(
        &self,
        projected: ProjectedRow<'_>,
        display: &RowDisplay,
        cx: &App,
    ) -> (SharedString, gpui::AnyElement) {
        let ProjectedRow(row, labels) = projected;
        let plugin = self.plugin_line(row, cx);
        let wants_more_tools = self.wants_more_tools(row, cx);
        let source = self.row_source(row, cx);
        (
            Self::row_label_with_marker(labels, plugin.as_deref(), wants_more_tools),
            Self::render_resource_row_copy(projected, source, wants_more_tools, display, cx),
        )
    }

    /// The name on the left and where it came from on the right.
    fn render_row_heading(
        labels: &ResourceRowLabels,
        source: Option<SharedString>,
        wants_more_tools: bool,
        warns: bool,
        cx: &App,
    ) -> gpui::Div {
        h_flex()
            .min_w_0()
            .gap_3()
            .child(Self::render_row_name(labels, wants_more_tools, warns, cx))
            .children(Self::render_row_source(labels, source, cx).map(gpui::Styled::ml_auto))
    }

    /// The plugin or repository, or the name harnesses use when the search matched only that.
    fn render_row_source(
        labels: &ResourceRowLabels,
        source: Option<SharedString>,
        cx: &App,
    ) -> Option<gpui::Div> {
        let full_name = labels
            .full_name
            .clone()
            .filter(|_| labels.found_by_full_name);
        let mono = full_name.is_some();
        let text = full_name.or(source)?;
        let id = labels.accessibility_id.clone();
        let mut part = div()
            .debug_selector(move || format!("resource-row-source-{id}"))
            .min_w_0()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .when(mono, |this| {
                this.font_family(cx.theme().mono_font_family.clone())
            })
            .truncate()
            .child(text);
        part.style().flex_shrink = Some(SOURCE_FLEX_SHRINK);
        Some(part)
    }

    fn render_row_name(
        labels: &ResourceRowLabels,
        wants_more_tools: bool,
        warns: bool,
        cx: &App,
    ) -> gpui::Div {
        let id = labels.accessibility_id.clone();
        let dim_off = labels.off;
        h_flex()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id(resource_item_id("resource-row-name", labels))
                    .debug_selector(move || format!("resource-row-name-{id}"))
                    .min_w_0()
                    .text_sm()
                    .map(|this| {
                        if dim_off {
                            this.font_medium().text_color(cx.theme().muted_foreground)
                        } else {
                            this.font_semibold()
                        }
                    })
                    .truncate()
                    .when_some(labels.full_name.clone(), |this, full_name| {
                        this.tooltip(move |window, cx| {
                            Tooltip::new(full_name.clone()).build(window, cx)
                        })
                    })
                    .child(labels.name.clone()),
            )
            .when(dim_off, |this| {
                this.child(Self::render_off_pill(resource_item_id(
                    "resource-row-off",
                    labels,
                )))
            })
            .when(wants_more_tools, |this| {
                this.child(Self::render_request_marker(cx))
            })
            // The row's own label ends with it, so the icon isn't read twice.
            .when_some(labels.problem.clone().filter(|_| warns), |this, problem| {
                this.child(
                    div()
                        .id(resource_item_id("resource-row-problem", labels))
                        .debug_selector(|| "resource-row-problem".to_owned())
                        .flex_none()
                        .tooltip(move |window, cx| Tooltip::new(problem.clone()).build(window, cx))
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size_3p5()
                                .text_color(cx.theme().warning),
                        ),
                )
            })
    }

    /// The ways on for a row that needs a decision.
    fn render_row_fixes(
        row: &ResourceListEntry,
        labels: &ResourceRowLabels,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        h_flex()
            .flex_none()
            .gap_2()
            .children(row_fixes(row).into_iter().enumerate().map(|(index, fix)| {
                let label = fix.label();
                let action = match fix {
                    RowFix::Review => ResourceCollectionEvent::Select {
                        resource_id: row.id.clone(),
                    },
                    fix => ResourceCollectionEvent::RowFix(fix),
                };
                app_button(
                    (
                        resource_item_id("resource-row-fix", labels),
                        index.to_string(),
                    ),
                    ButtonRole::Neutral,
                )
                .small()
                .label(label)
                .when(
                    matches!(action, ResourceCollectionEvent::RowFix(RowFix::Use { .. })),
                    |button| button.tooltip(OTHER_VERSION_KEPT),
                )
                .accessibility_label(format!("{label} for {}", labels.name))
                .on_click(cx.listener(move |_, _, _, cx| {
                    // The row's own click would open its details.
                    cx.stop_propagation();
                    cx.emit(action.clone());
                }))
            }))
            .into_any_element()
    }

    /// The name harnesses use, where it is not the title, then more of the description.
    fn description_tooltip(
        labels: &ResourceRowLabels,
    ) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
        let full = labels.full_description.clone();
        let full_name = labels.full_name.clone();
        move |window, cx| {
            let full = full.clone();
            let full_name = full_name.clone();
            Tooltip::element(move |_, cx| {
                div()
                    .max_w(px(DESCRIPTION_TOOLTIP_MAX_WIDTH))
                    .children(full_name.clone().map(|name| {
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(name)
                    }))
                    .child(
                        div()
                            .line_clamp(DESCRIPTION_TOOLTIP_MAX_LINES)
                            .text_ellipsis()
                            .child(full.clone()),
                    )
            })
            .build(window, cx)
        }
    }

    fn render_resource_row_copy(
        ProjectedRow(row, labels): ProjectedRow<'_>,
        source: Option<SharedString>,
        wants_more_tools: bool,
        display: &RowDisplay,
        cx: &App,
    ) -> gpui::AnyElement {
        let dim_off = labels.off;
        // One muted line (about 100 characters), so the eye scans names; the tooltip previews
        // more of the description. A row without one draws none, so its name centres on the row.
        // Where every row has one, the icon would say nothing.
        let warns = display.decisions == RowDecisions::Icon;
        let reason = labels
            .problem
            .as_ref()
            .filter(|_| display.decisions != RowDecisions::Icon);
        let description_text = reason.unwrap_or(&labels.description).clone();
        let has_description = !description_text.is_empty();
        let description = has_description.then(|| {
            let tooltip = Self::description_tooltip(labels);
            div()
                .id(resource_item_id("resource-row-description", labels))
                .max_w(px(if display.compact {
                    RESOURCE_COMPACT_DESCRIPTION_MAX_WIDTH
                } else {
                    RESOURCE_DESCRIPTION_MAX_WIDTH
                }))
                .text_xs()
                .text_color(if reason.is_some() {
                    cx.theme().foreground
                } else if dim_off {
                    cx.theme().muted_foreground.opacity(OFF_DESCRIPTION_OPACITY)
                } else {
                    cx.theme().muted_foreground
                })
                .truncate()
                .tooltip(tooltip)
                .child(description_text)
        });
        // An edit made in a harness folder leads the line in the foreground colour.
        let description = match labels.edit_lead.as_ref().filter(|_| reason.is_none()) {
            Some(lead) => Some(
                h_flex()
                    .min_w_0()
                    .gap_1()
                    .child(Self::render_edit_lead(lead, labels, cx))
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
                    // The name keeps its full width up to a limit; the description takes the rest.
                    this.child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_3()
                            .child(
                                Self::render_row_name(labels, wants_more_tools, warns, cx)
                                    .flex_shrink_0()
                                    .max_w(px(COMPACT_NAME_MAX_WIDTH)),
                            )
                            .child(div().flex_1().min_w_0().children(description))
                            .children(
                                Self::render_row_source(labels, source, cx)
                                    .map(|source| source.max_w(px(COMPACT_SOURCE_MAX_WIDTH))),
                            ),
                    )
                } else {
                    this.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(Self::render_row_heading(
                                labels,
                                source,
                                wants_more_tools,
                                warns,
                                cx,
                            ))
                            .children(description),
                    )
                }
            })
            .when(display.show_usage, |this| {
                this.child(Self::render_usage(labels, &row.insights, Some(px(28.)), cx))
            })
            .into_any_element()
    }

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

    fn render_row_kind_icon(
        kind: ResourceKind,
        labels: &ResourceRowLabels,
        selected: bool,
        dim_off: bool,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let icon_selector = format!("resource-row-icon-{}", labels.accessibility_id);
        div()
            .id(SharedString::from(icon_selector.clone()))
            .debug_selector(move || icon_selector)
            .flex()
            .items_center()
            .w_4()
            .h_6()
            .flex_none()
            .text_color(if selected {
                cx.theme().accent_foreground
            } else {
                cx.theme().muted_foreground
            })
            .when(dim_off, |this| this.opacity(OFF_KIND_ICON_OPACITY))
            .tooltip(move |window, cx| Tooltip::new(kind_label(kind)).build(window, cx))
            .child(Icon::new(resource_kind_icon(kind)).size_4())
    }

    #[allow(clippy::too_many_lines)] // One list row, read top to bottom.
    fn render_resource_row(
        &self,
        index: usize,
        count: usize,
        projected: ProjectedRow<'_>,
        focus_ring: bool,
        display: &RowDisplay,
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
        list_row_selection(
            resource_item_id("resource-row", labels),
            label,
            selected,
            cx,
        )
        .accessibility_id(labels.accessibility_id.clone())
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
        .group(ROW_GROUP)
        .h(px(if display.compact {
            RESOURCE_COMPACT_ROW_HEIGHT
        } else {
            RESOURCE_ROW_HEIGHT
        }))
        .flex_none()
        .overflow_hidden()
        .child(
            div()
                .relative()
                .flex()
                .items_center()
                .flex_1()
                // The header's, so names start under its title.
                .gap_2()
                .w_full()
                .min_w_0()
                .px(px(PAGE_GUTTER))
                .py_1()
                // In the gutter, so showing it moves no text.
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(px(PAGE_GUTTER))
                        .child(Self::render_row_checkbox(
                            "resource-row-check",
                            row,
                            labels,
                            selected && selecting,
                            selecting,
                            |checkbox| checkbox.small().size_full().items_center().justify_center(),
                            cx,
                        )),
                )
                .when(display.show_kind, |this| {
                    this.child(Self::render_row_kind_icon(
                        row.kind, labels, selected, labels.off, cx,
                    ))
                })
                .child(copy)
                .when(
                    display.decisions == RowDecisions::ReasonAndFixes && labels.problem.is_some(),
                    |this| this.child(Self::render_row_fixes(row, labels, cx)),
                ),
        )
        .when(index + 1 < count, |this| {
            this.child(
                div()
                    .mx(px(PAGE_GUTTER))
                    .h(px(1.))
                    .flex_none()
                    .bg(cx.theme().border.opacity(0.7)),
            )
        })
        // Drawn over the row: a border of its own would push the text in.
        .when(active && focus_ring, |this| {
            this.child(
                div()
                    .absolute()
                    .inset_0()
                    .border_1()
                    .border_color(cx.theme().ring),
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
        let invocation = row_claude_command(
            row.kind,
            row.slug.as_str(),
            row.plugin.as_deref(),
            row.plugin_harnesses
                .iter()
                .any(|harness| runtime::harness_catalog::namespaces_by_plugin(*harness)),
        );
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
            let menu = if let Some(command) = &invocation {
                menu.item(PopupMenuItem::new(COPY_INVOCATION).on_click(emit_row(
                    ResourceRowAction::CopyInvocation {
                        command: command.clone(),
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

    #[gpui::test]
    fn a_row_without_a_description_centres_its_name_on_its_checkbox(cx: &mut gpui::TestAppContext) {
        let (view, cx) = frame_harness(Route::Skills, cx);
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
                .unwrap_or_else(|| panic!("the first row draws its name and checkbox"))
        };
        let name = bounds(format!("resource-row-name-{id}"), cx);
        let check = bounds(format!("resource-row-check-{id}"), cx);
        let offset = (name.center().y - check.center().y).abs();
        assert!(
            offset <= gpui::px(1.),
            "the name sits {offset:?} off the checkbox's centre (name {name:?}, box {check:?})"
        );
    }

    #[gpui::test]
    fn where_a_row_came_from_gives_up_its_width_before_the_name(cx: &mut gpui::TestAppContext) {
        use super::ResourceCollectionView;
        use crate::routes::library::library_presenters::ResourceRowLabels;
        use gpui::{IntoElement as _, ParentElement as _, Styled as _, point, px, size};

        cx.update(gpui_component::init);
        let cx = cx.add_empty_window();
        let labels = ResourceRowLabels {
            name: "growth-marketing-strategist".into(),
            accessibility_id: "row".into(),
            ..ResourceRowLabels::default()
        };
        let mut widths = |width: f32| {
            let labels = labels.clone();
            cx.draw(
                point(px(0.), px(0.)),
                size(px(width), px(60.)),
                move |_, cx| {
                    gpui::div()
                        .flex()
                        .flex_col()
                        .w(px(width))
                        .child(ResourceCollectionView::render_row_heading(
                            &labels,
                            Some("a-long-plugin-name-from-somewhere".into()),
                            false,
                            true,
                            cx,
                        ))
                        .into_any_element()
                },
            );
            let mut part = |selector| {
                cx.debug_bounds(selector)
                    .unwrap_or_else(|| panic!("{selector} is drawn"))
            };
            (
                part("resource-row-name-row"),
                part("resource-row-source-row"),
            )
        };
        let (wide_name, wide_source) = widths(700.);
        let (name, source) = widths(300.);
        assert_eq!(wide_source.right(), px(700.), "it keeps to the right edge");
        assert!(source.size.width < wide_source.size.width);
        assert!(
            (name.size.width - wide_name.size.width).abs() < px(1.),
            "the name keeps its width: {wide_name:?}, then {name:?}"
        );
    }

    fn first_row_part(part: &str, cx: &mut gpui::VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
        row_part(0, part, cx)
    }

    fn row_part(
        index: usize,
        part: &str,
        cx: &mut gpui::VisualTestContext,
    ) -> gpui::Bounds<gpui::Pixels> {
        let selector = format!("resource-row-{part}-resource-resource-{index}");
        cx.debug_bounds(Box::leak(selector.into_boxed_str()))
            .unwrap_or_else(|| panic!("row {index} draws its {part}"))
    }

    fn tick(index: usize, cx: &mut gpui::VisualTestContext) {
        let center = row_part(index, "check", cx).center();
        cx.simulate_click(center, gpui::Modifiers::default());
        crate::test_harness::settle(cx);
    }

    fn ticked(name: &str, cx: &mut gpui::VisualTestContext) -> Option<bool> {
        let label = format!("Select {name}");
        cx.update(|window, _| {
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .find(|node| {
                    node.role() == Some(gpui::Role::CheckBox) && node.label() == Some(&label)
                })
                .unwrap_or_else(|| panic!("{label} is not drawn"))
                .checked()
        })
    }

    #[gpui::test]
    fn ticking_the_open_rows_box_checks_it(cx: &mut gpui::TestAppContext) {
        let (view, cx) = frame_harness(Route::Skills, cx);
        view.update(cx, |view, cx| {
            crate::test_harness::select_resource(view, "resource-0", Some(true), cx);
        });
        crate::test_harness::settle(cx);
        tick(0, cx);
        assert_eq!(many_ids(&view, cx), Some(ids(&[0])));
        assert_eq!(ticked("Resource 0", cx), Some(true));
    }

    #[gpui::test]
    fn ticking_a_box_leaves_out_a_selection_that_does_not_show(cx: &mut gpui::TestAppContext) {
        let (view, cx) = frame_harness(Route::Skills, cx);
        view.update(cx, |view, cx| {
            crate::test_harness::select_resource(view, "resource-1", Some(false), cx);
        });
        crate::test_harness::settle(cx);
        tick(0, cx);
        assert_eq!(many_ids(&view, cx), Some(ids(&[0])));
        assert_eq!(ticked("Resource 1", cx), Some(false));
    }

    #[gpui::test]
    fn space_unchecking_the_last_row_ends_selecting(cx: &mut gpui::TestAppContext) {
        let (view, cx) = frame_harness(Route::Skills, cx);
        cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
        view.update_in(cx, |view, window, cx| {
            view.focus_library_collection(window, cx);
        });
        cx.simulate_keystrokes("down space");
        crate::test_harness::settle(cx);
        assert_eq!(many_ids(&view, cx), Some(ids(&[0])));
        cx.simulate_keystrokes("space");
        crate::test_harness::settle(cx);
        assert_eq!(many_ids(&view, cx), None);
    }

    #[gpui::test]
    fn row_names_line_up_with_the_page_name_and_never_move(cx: &mut gpui::TestAppContext) {
        let (view, cx) = frame_harness(Route::Skills, cx);
        cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
        let page_name = cx.update(|window, _| {
            desktop_ui::rendered_node(window, "resource-page-name")
                .bounds()
                .left()
        });
        let rest = first_row_part("name", cx);
        assert_eq!(rest.left(), page_name);
        let check = first_row_part("check", cx);
        assert_eq!(check.right(), rest.left(), "the box fills the gutter");
        assert!(check.size.width >= gpui::px(24.) && check.size.height >= gpui::px(24.));

        cx.simulate_mouse_move(rest.center(), None, gpui::Modifiers::default());
        crate::test_harness::settle(cx);
        assert_eq!(first_row_part("name", cx), rest, "hovered");

        view.update_in(cx, |view, window, cx| {
            view.focus_library_collection(window, cx);
        });
        cx.simulate_keystrokes("down");
        crate::test_harness::settle(cx);
        assert_eq!(first_row_part("name", cx).left(), rest.left(), "ringed");
        cx.simulate_keystrokes("shift-down");
        crate::test_harness::settle(cx);
        assert!(many_ids(&view, cx).is_some());
        assert_eq!(first_row_part("name", cx).left(), rest.left(), "selecting");
    }

    #[gpui::test]
    fn the_whole_gutter_is_the_checkbox(cx: &mut gpui::TestAppContext) {
        let (view, cx) = frame_harness(Route::Skills, cx);
        let corner = first_row_part("check", cx).origin + gpui::point(gpui::px(1.), gpui::px(2.));
        cx.simulate_click(corner, gpui::Modifiers::default());
        crate::test_harness::settle(cx);
        assert_eq!(many_ids(&view, cx), Some(ids(&[0])));
    }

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

    #[gpui::test]
    fn the_keyboard_selects_several_resources(cx: &mut gpui::TestAppContext) {
        let (view, cx) = frame_harness(Route::Skills, cx);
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

    #[allow(clippy::too_many_lines)] // End-to-end context menu flow across row and empty canvas.
    #[gpui::test]
    fn right_clicking_a_row_opens_row_context_menu_and_acts_on_that_row(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::routes::resources::resource_presenters::{COPY_INVOCATION, SHOW_IN_FINDER};
        use crate::test_harness::{TempLibrary, open_library, redraw, settle_library};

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

        view.update_in(cx, |view, window, cx| {
            view.resource_route.update(cx, |route, cx| {
                route.select(Some(alpha.clone()), cx);
                route.set_inspector_visible(true, cx);
                route.request_detail(window, cx);
            });
        });
        settle_library(cx);

        let snapshots = |cx: &mut gpui::VisualTestContext| {
            redraw(cx);
            cx.update(|window, _| gpui_base::test_support::snapshots(window))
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

        let copy_item = menu_nodes
            .iter()
            .find(|node| node.label() == Some(COPY_INVOCATION))
            .unwrap_or_else(|| panic!("Copy invocation menu item not found"));
        cx.simulate_click(copy_item.bounds().center(), gpui::Modifiers::default());
        settle_library(cx);
        let clipboard = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(
            clipboard.as_deref(),
            Some("/beta"),
            "Copy invocation copies the right-clicked row's command, not the selected one's"
        );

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
