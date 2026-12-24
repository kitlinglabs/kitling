//! The collection's toolbar: the page's name with its count, or its On | Off choice, then search,
//! Filter, and Sort. Active filters show as removable chips on a strip below it.

use super::{CollectionEmitter, ResourceCollectionEvent, ResourceCollectionView};
use crate::features::collection_route::search_field;
use crate::features::harness_icons::icon as harness_icon;
use crate::features::menu::checked_items;
use crate::features::resource_components::{off_icon, tag_icon};
use crate::routes::library::library_presenters::selection_bar_labels;
use crate::routes::library::library_presenters::{
    ResourceListPresentation, activity_window_label, kind_count_label, resource_count_label,
    resource_sort_label, resource_sort_uses_activity,
};
use crate::routes::library::library_projection::{KindFilter, ResourceListView};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::tag_presenters::{
    REMOVE_SOURCE_FILTER, REMOVE_TAG_FILTER, TAG, UNTAGGED, source_filter_label, tag_count_label,
    tag_filter_label,
};
use crate::routes::resources::selection::ManySelection;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, icon_button, quiet_button};
use desktop_ui::primitives::controls::{segmented_choice, segmented_radio_group};
use desktop_ui::primitives::status::announce;
use desktop_ui::tokens::{PAGE_GUTTER, WINDOW_TOOLBAR_HEIGHT};
use domain::harness::HarnessId;
use engine::{
    insights::{activity::ActivityWindow, resource_ordering::ResourceSort},
    queries::ResourceTagFilter,
};
use gpui::{
    App, Context, Entity, Focusable as _, IntoElement, Role, SharedString, Window, div, prelude::*,
    px,
};
use gpui_base::{RadioGroup, TestSupportExt as _, Toolbar};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::InputState,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
};

const FILTER_ICON_PATH: &str = "ui/list-filter.svg";
pub(crate) const FILTER: &str = "Filter";
const ON: &str = "On";
const OFF: &str = "Off";
/// One side of the On | Off choice: with its group's inset, as tall as the search field.
const STATUS_CHOICE_HEIGHT: f32 = 22.;
pub(crate) const CLEAR_ALL: &str = "Clear all";

/// Below this page width the toolbar drops the period from a usage sort, so the On | Off choice,
/// the search field and Filter keep their room. Beside the details the list pane is always
/// narrower than this (`RESOURCE_LIST_MAX_WIDTH`), so there the period always goes.
const TIGHT_TOOLBAR_WIDTH: f32 = 700.;

pub(super) fn harness_filter_label(harness: Option<HarnessId>) -> String {
    harness.map_or_else(
        || "Available in: All".to_owned(),
        |harness| {
            format!(
                "Available in: {}",
                runtime::harness_catalog::display_name(harness)
            )
        },
    )
}

/// The page's name over its rows: a kind's own page, or nothing where a header already names
/// the page (a Project, a tag).
pub(crate) const fn page_title(kind: KindFilter) -> Option<&'static str> {
    match kind {
        KindFilter::Skill => Some("Skills"),
        KindFilter::Agent => Some("Agents"),
        KindFilter::Command => Some("Commands"),
        KindFilter::All | KindFilter::Instruction => None,
    }
}

/// What the page lists, for its search field's placeholder.
pub(crate) fn search_placeholder(kind: KindFilter) -> SharedString {
    page_title(kind).map_or_else(
        || "Search".into(),
        |title| format!("Search {}", title.to_lowercase()).into(),
    )
}

/// How many filters the Filter menu has narrowed the page by: a harness, a tag, a source, and Off
/// where the menu offers it (`with_status`).
fn active_filter_count(route: &LibraryRoute, with_status: bool) -> usize {
    let model = route.model();
    usize::from(with_status && model.only_off)
        + usize::from(model.harness_filter.is_some())
        + usize::from(model.tag_filter.is_some() && !model.tag_page)
        + usize::from(model.source_filter.is_some())
}

fn count_item(
    label: &str,
    count: usize,
    checked: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> PopupMenuItem {
    let shown: SharedString = label.to_owned().into();
    let accessible = format!("{label}, {}", resource_count_label(count));
    PopupMenuItem::element(move |_, cx| {
        h_flex()
            .w_full()
            .gap_4()
            .justify_between()
            .child(shown.clone())
            .child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(count.to_string()),
            )
    })
    .accessibility_label(accessible)
    .checked(checked)
    .on_click(on_click)
}

/// Active harnesses eligible for the current page's Filter menu.
///
/// Only harnesses enabled and active in Kitling are offered (inactive harnesses can never
/// return matches). On a single-kind page, harnesses that do not support that kind are omitted.
/// Any currently selected harness filter stays listed so the user can still uncheck it if that
/// harness was later turned off in Settings.
fn filter_harnesses(route: &LibraryRoute, cx: &App) -> Vec<HarnessId> {
    let model = route.model();
    let kind = model.kind_filter.resource_kind();
    let mut harnesses: Vec<HarnessId> = with_candidate_harnesses(route, cx, |candidates| {
        candidates
            .filter(|harness| fits_page(*harness, kind))
            .collect()
    });
    if let Some(selected) = model.harness_filter
        && !harnesses.contains(&selected)
    {
        harnesses.push(selected);
    }
    harnesses
}

/// Whether [`filter_harnesses`] lists any harness, without collecting them.
fn offers_harnesses(route: &LibraryRoute, cx: &App) -> bool {
    let model = route.model();
    let kind = model.kind_filter.resource_kind();
    model.harness_filter.is_some()
        || with_candidate_harnesses(route, cx, |mut candidates| {
            Iterator::any(&mut candidates, |harness| fits_page(harness, kind))
        })
}

/// The harnesses the Filter menu can offer before the page's kind narrows them: the active
/// ones, or without a supervisor the ones the page counts.
fn with_candidate_harnesses<R>(
    route: &LibraryRoute,
    cx: &App,
    read: impl FnOnce(&mut dyn Iterator<Item = HarnessId>) -> R,
) -> R {
    match cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>() {
        Some(supervisor) => read(
            &mut supervisor
                .harness_availability()
                .read(cx)
                .read_model()
                .harnesses
                .iter()
                .filter(|state| state.active)
                .map(|state| state.harness),
        ),
        None => read(
            &mut route
                .model()
                .library_resource_page
                .as_deref()
                .into_iter()
                .flat_map(|page| page.harness_counts.iter().map(|(harness, _)| *harness)),
        ),
    }
}

/// Whether `harness` can hold the page's `kind` (every harness fits a page of all kinds).
fn fits_page(harness: HarnessId, kind: Option<domain::resource::ResourceKind>) -> bool {
    kind.is_none_or(|kind| runtime::harness_catalog::supports_kind(harness, kind))
}

/// Tag counts and untagged count for the current page's Filter menu, scoped to its resource
/// kind, project, status, and other active filters.
fn filter_tags(route: &LibraryRoute) -> (Vec<(String, usize)>, usize, Option<ResourceTagFilter>) {
    let model = route.model();
    // On a tag's page the page names its tag; a tag chosen here leaves the page.
    let selected = (!model.tag_page)
        .then(|| model.tag_filter.clone())
        .flatten();
    let page = route.projected_resource_rows().map(|(page, _)| page);
    let (mut tags, untagged) = page.as_deref().map_or_else(
        || (Vec::new(), 0),
        |page| (page.tag_counts.clone(), page.untagged_count),
    );
    if let Some(ResourceTagFilter::Tag(name)) = &selected
        && !tags.iter().any(|(tag, _)| tag == name)
    {
        let pos = tags.partition_point(|(tag, _)| tag.as_str() < name.as_str());
        tags.insert(pos, (name.clone(), 0));
    }
    (tags, untagged, selected)
}

/// Whether [`filter_tags`] gives the menu a Tag section: a tag on the page, or one chosen.
fn offers_tags(route: &LibraryRoute) -> bool {
    let model = route.model();
    (!model.tag_page && model.tag_filter.is_some())
        || route
            .projected_resource_rows()
            .is_some_and(|(page, _)| !page.tag_counts.is_empty())
}

/// One flat menu, every choice visible at once: Harness, then Tag. `status` (how many are on, and
/// off) leads it beside the details, where the toolbar has no room for its On | Off choice.
fn filter_menu(
    menu: PopupMenu,
    route: &LibraryRoute,
    status: Option<(usize, usize)>,
    emit: &CollectionEmitter,
    cx: &App,
) -> PopupMenu {
    let model = route.model();
    let only_off = model.only_off;
    let harness = model.harness_filter;
    let mut has_section = false;
    let menu = menu.when_some(status, |menu, (on, off)| {
        has_section = true;
        let item = |label, count, show_off: bool| {
            let emit = emit.clone();
            count_item(label, count, only_off == show_off, move |_, _, cx| {
                emit.emit(ResourceCollectionEvent::OffFilter(show_off), cx);
            })
        };
        menu.label("Status")
            .item(item(ON, on, false))
            .item(item(OFF, off, true))
    });
    let harnesses = filter_harnesses(route, cx);
    let menu = if harnesses.is_empty() {
        menu
    } else {
        let menu = if has_section { menu.separator() } else { menu };
        has_section = true;
        harnesses
            .into_iter()
            .fold(menu.label("Harness"), |menu, candidate| {
                let emit = emit.clone();
                let chosen = harness == Some(candidate);
                menu.item(
                    PopupMenuItem::new(runtime::harness_catalog::display_name(candidate))
                        .checked(chosen)
                        .on_click(move |_, _, cx| {
                            emit.emit(
                                ResourceCollectionEvent::HarnessFilter(
                                    (!chosen).then_some(candidate),
                                ),
                                cx,
                            );
                        }),
                )
            })
    };
    let (tags, untagged, selected) = filter_tags(route);
    let show_untagged = untagged > 0 || matches!(selected, Some(ResourceTagFilter::Untagged));
    if tags.is_empty() && !matches!(selected, Some(ResourceTagFilter::Untagged)) {
        return menu;
    }
    let menu = if has_section { menu.separator() } else { menu };
    resource_tag_menu(
        menu.label(TAG),
        &tags,
        show_untagged.then_some(untagged),
        selected.as_ref(),
        emit,
    )
}

fn resource_tag_menu(
    menu: PopupMenu,
    tags: &[(String, usize)],
    untagged: Option<usize>,
    selected: Option<&ResourceTagFilter>,
    emit: &CollectionEmitter,
) -> PopupMenu {
    let item = |filter: ResourceTagFilter, name: String, count: usize, label: String| {
        let emit = emit.clone();
        let checked = selected == Some(&filter);
        let shown = name;
        PopupMenuItem::element(move |_, cx| {
            h_flex()
                .w_full()
                .gap_4()
                .justify_between()
                .child(shown.clone())
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(count.to_string()),
                )
        })
        .accessibility_label(label)
        .checked(checked)
        .on_click(move |_, _, cx| {
            // Choosing the checked tag again clears it.
            let chosen = (!checked).then(|| filter.clone());
            emit.emit(ResourceCollectionEvent::TagFilter(chosen), cx);
        })
    };
    let menu = tags.iter().fold(menu, |menu, (name, count)| {
        menu.item(item(
            ResourceTagFilter::Tag(name.clone()),
            name.clone(),
            *count,
            tag_count_label(name, *count),
        ))
    });
    let Some(untagged) = untagged else {
        return menu;
    };
    let menu = if tags.is_empty() {
        menu
    } else {
        menu.item(PopupMenuItem::separator())
    };
    menu.item(item(
        ResourceTagFilter::Untagged,
        UNTAGGED.to_owned(),
        untagged,
        format!("{UNTAGGED}, {}", resource_count_label(untagged)),
    ))
}

impl ResourceCollectionView {
    fn render_filter_button(
        &self,
        status: Option<(usize, usize)>,
        disabled: bool,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        let route = self.library_route.downgrade();
        let route_ref = self.library_route.read(cx);
        let active = active_filter_count(route_ref, status.is_some());
        // With nothing in the menu there is nothing to filter by.
        let disabled = disabled
            || (active == 0
                && status.is_none()
                && !offers_harnesses(route_ref, cx)
                && !offers_tags(route_ref));
        let label: SharedString = if active == 0 {
            FILTER.into()
        } else {
            crate::presenters::counted(active, "filter", "filters").into()
        };
        crate::features::menu::filter_button("resource-filter", label, cx)
            .icon(Icon::empty().path(FILTER_ICON_PATH))
            // A narrowed page says so in the accent, never in the primary fill.
            .when(active > 0, |button| {
                button
                    .bg(cx.theme().accent)
                    .text_color(cx.theme().accent_foreground)
            })
            .disabled(disabled)
            .accessibility_label(if active == 0 {
                FILTER.to_owned()
            } else {
                format!("{FILTER}, {active} active")
            })
            .tooltip(if status.is_some() {
                "Filter by status, harness, or tag"
            } else {
                "Filter by harness or tag"
            })
            .dropdown_menu(move |menu, _, cx| {
                let Some(route) = route.upgrade() else {
                    return menu;
                };
                filter_menu(menu, route.read(cx), status, &emit, cx)
            })
            .into_any_element()
    }

    fn render_chip(
        id: &'static str,
        label: SharedString,
        icon: Option<gpui::AnyElement>,
        remove: (&'static str, SharedString, ResourceCollectionEvent),
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        let (remove_id, remove_label, event) = remove;
        h_flex()
            .id(id)
            .test_support()
            .role(Role::Group)
            .aria_label(format!("{label} filter"))
            .flex_shrink_0()
            .items_center()
            .gap_1p5()
            .pl_2()
            .rounded(px(6.))
            .bg(cx.theme().accent)
            .text_color(cx.theme().accent_foreground)
            .text_sm()
            .children(icon)
            .child(label)
            .child(
                icon_button(remove_id, remove_label, IconName::Close, cx)
                    .text_color(cx.theme().accent_foreground)
                    .on_click(move |_, _, cx| emit.emit(event.clone(), cx)),
            )
            .into_any_element()
    }

    /// The strip under the toolbar naming each active filter, each removable, and Clear all.
    /// Off is the toolbar's own choice, not a chip.
    fn render_filter_chips(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        let model = self.library_route.read(cx).model();
        let harness = model.harness_filter;
        let tag_filter = (!model.tag_page)
            .then(|| model.tag_filter.clone())
            .flatten();
        let source = model
            .source_filter
            .as_ref()
            .map(|filter| filter.name.clone());
        if harness.is_none() && tag_filter.is_none() && source.is_none() {
            return None;
        }
        let dark = cx.theme().mode.is_dark();
        Some(
            h_flex()
                .id("resource-filter-chips")
                .role(Role::Group)
                .aria_label("Active filters")
                .flex_wrap()
                .items_center()
                .gap_1()
                .px(px(PAGE_GUTTER))
                .py_1p5()
                .when_some(harness, |strip, harness| {
                    strip.child(Self::render_chip(
                        "resource-harness-filter-chip",
                        harness_filter_label(Some(harness)).into(),
                        Some(harness_icon(harness, dark).into_any_element()),
                        (
                            "remove-harness-filter",
                            "Remove Harness filter".into(),
                            ResourceCollectionEvent::RemoveHarnessFilter,
                        ),
                        cx,
                    ))
                })
                .when_some(tag_filter, |strip, filter| {
                    strip.child(Self::render_chip(
                        "resource-tag-filter-chip",
                        tag_filter_label(&filter).into(),
                        Some(tag_icon().small().into_any_element()),
                        (
                            "remove-tag-filter",
                            REMOVE_TAG_FILTER.into(),
                            ResourceCollectionEvent::TagFilter(None),
                        ),
                        cx,
                    ))
                })
                .when_some(source, |strip, name| {
                    strip.child(Self::render_chip(
                        "resource-source-filter-chip",
                        source_filter_label(&name).into(),
                        Some(Icon::new(IconName::Globe).small().into_any_element()),
                        (
                            "remove-source-filter",
                            REMOVE_SOURCE_FILTER.into(),
                            ResourceCollectionEvent::RemoveSourceFilter,
                        ),
                        cx,
                    ))
                })
                .child(
                    quiet_button("clear-resource-filters", cx)
                        .small()
                        .label(CLEAR_ALL)
                        .accessibility_label("Clear all filters")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(ResourceCollectionEvent::ClearFilters);
                        })),
                )
                .into_any_element(),
        )
    }

    /// `On 128 | Off 46` beside the page's name: which side the page lists, and how many the search
    /// and filters match on each. `counts` is missing until a page is read.
    fn render_status_choice(
        kind: KindFilter,
        only_off: bool,
        counts: Option<(usize, usize)>,
        cx: &Context<Self>,
    ) -> RadioGroup {
        let side = |id: &'static str, label: &'static str, count: Option<usize>, show_off: bool| {
            let select = cx.listener(move |_, _: &gpui::ClickEvent, _, cx| {
                cx.emit(ResourceCollectionEvent::OffFilter(show_off));
            });
            let accessible = count.map_or_else(
                || label.to_owned(),
                |count| format!("{label}, {}", kind_count_label(kind, count)),
            );
            // The words say which side is which; the dot repeats it in color.
            let dot = if show_off {
                cx.theme().muted_foreground
            } else {
                cx.theme().success
            };
            segmented_choice(id, accessible, only_off == show_off, false, cx)
                .h(px(STATUS_CHOICE_HEIGHT))
                .px_2()
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .whitespace_nowrap()
                .on_change(move |_, event, window, cx| select(event, window, cx))
                .child(div().flex_none().size(px(6.)).rounded_full().bg(dot))
                .child(label)
                .children(count.map(|count| count.to_string()))
        };
        segmented_radio_group("resource-status", "Show", cx)
            .self_center()
            .flex_none()
            .gap_0()
            .p(px(2.))
            .child(side(
                "resource-status-on",
                ON,
                counts.map(|(on, _)| on),
                false,
            ))
            .child(side(
                "resource-status-off",
                OFF,
                counts.map(|(_, off)| off),
                true,
            ))
    }

    #[allow(clippy::too_many_lines)] // One toolbar row, read left to right.
    pub(super) fn render_resource_results_header(
        &self,
        presentation: ResourceListPresentation,
        page_width: gpui::Pixels,
        total_count: Option<usize>,
        (on_count, off_count): (usize, usize),
        library_is_empty: bool,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let route = self.library_route.read(cx);
        let model = route.model();
        let selected_sort = model.resource_sort;
        let selected_window = model.activity_window;
        let only_off = model.only_off;
        let on_tag_page = model.tag_page;
        let on_project_page = model.workspace_selection.project_id().is_some();
        let title = (!on_tag_page
            && matches!(
                model.workspace_selection,
                desktop_app::workspace_selection::WorkspaceSelection::GlobalVault
            ))
        .then(|| page_title(model.kind_filter))
        .flatten();
        let placeholder = search_placeholder(model.kind_filter);
        let search = model.search.clone();
        let unused = nothing_used(route, selected_sort);
        // Beside the details the toolbar is one row: the On | Off choice moves into Filter, and the
        // search field is an icon until it is opened or holds a query.
        let narrow = presentation == ResourceListPresentation::MasterDetail;
        let search_collapsed = narrow && !self.search_open && search.read(cx).value().is_empty();
        // A tag's page lists both sides together. With nothing off there is nothing to choose,
        // except the way back from an empty Off side.
        let show_status = !narrow && (only_off || (!on_tag_page && off_count > 0));
        let kind = model.kind_filter;
        // Before the first page loads, or once it failed, there is no count to give.
        let counts = total_count.map(|_| (on_count, off_count));
        v_flex_header(
            h_flex()
                .id("resource-results-header")
                .test_support()
                .role(Role::Group)
                .aria_label("Library results")
                .items_center()
                .overflow_hidden()
                .gap_2()
                .px(px(PAGE_GUTTER))
                .h(px(WINDOW_TOOLBAR_HEIGHT))
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    h_flex()
                        .id("resource-page-title")
                        .test_support()
                        .min_w_0()
                        .flex_shrink_0()
                        .items_center()
                        .gap_2()
                        .when_some(title, |this, title| {
                            this.child(
                                div()
                                    .id("resource-page-name")
                                    .test_support()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .whitespace_nowrap()
                                    .child(title),
                            )
                        })
                        .when_some(total_count, |this, count| {
                            let summary = div()
                                .id("resource-result-summary")
                                .test_support()
                                .role(Role::Status)
                                .aria_label(resource_count_label(count));
                            this.child(if show_status || on_project_page {
                                // The choice, or a Project's header, shows the count; this only
                                // says it.
                                summary.absolute().size_0().child(announce(
                                    "resource-result-summary",
                                    resource_count_label(count),
                                ))
                            } else {
                                summary
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .whitespace_nowrap()
                                    .child(count.to_string())
                            })
                        })
                        .when(show_status, |this| {
                            this.child(Self::render_status_choice(kind, only_off, counts, cx))
                        }),
                )
                .child(
                    h_flex()
                        .id("resource-display-controls")
                        .role(Role::Group)
                        .aria_label("Search, filter, and sort")
                        .flex_1()
                        // Sort's words, not its button's 8px of padding, end at the gutter.
                        .mr_neg_2()
                        .min_w_0()
                        .justify_end()
                        .gap_1()
                        .map(|bar| {
                            if search_collapsed {
                                bar.child(Self::render_search_toggle(&search, &placeholder, cx))
                            } else {
                                bar.child(
                                    search_field(
                                        "resource-search-control",
                                        &search,
                                        placeholder.clone(),
                                        cx,
                                    )
                                    // Grows into the row's free width up to a readable measure.
                                    .flex_1()
                                    .min_w(px(72.))
                                    .max_w(px(280.))
                                    .test_support(),
                                )
                            }
                        })
                        .child(self.render_filter_button(
                            (narrow && !on_tag_page).then_some((on_count, off_count)),
                            library_is_empty,
                            cx,
                        ))
                        .child(Self::render_resource_sort_filter(
                            selected_sort,
                            selected_window,
                            unused,
                            library_is_empty,
                            narrow || page_width < px(TIGHT_TOOLBAR_WIDTH),
                            cx,
                        )),
                ),
            self.render_filter_chips(cx),
            cx,
        )
    }

    fn render_resource_sort_filter(
        selected: ResourceSort,
        period: ActivityWindow,
        unused: bool,
        disabled: bool,
        tight: bool,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let view = cx.weak_entity();
        let uses_activity = resource_sort_uses_activity(selected);
        let trigger = if uses_activity {
            format!(
                "{} ({})",
                resource_sort_label(selected),
                activity_period_short_label(period)
            )
        } else {
            resource_sort_label(selected).to_owned()
        };
        // Short of width, the menu and the button's name still give the period.
        let shown = if tight {
            resource_sort_label(selected).to_owned()
        } else {
            trigger.clone()
        };
        crate::features::menu::filter_button("resource-sort", shown, cx)
            .icon(IconName::SortAscending)
            .disabled(disabled)
            // Nothing on the page was used in the period: say why the order is by name.
            .tooltip(if unused {
                format!(
                    "Nothing was used in {}, so the list is by name",
                    activity_period_short_label(period).to_lowercase()
                )
            } else {
                "Sort resources".to_owned()
            })
            .accessibility_label(format!("Sort by {trigger}"))
            .dropdown_menu(move |menu, _, _| {
                let menu = checked_items(
                    menu,
                    [
                        ResourceSort::Name,
                        ResourceSort::LastObservedNewest,
                        ResourceSort::LoadsDescending,
                        ResourceSort::CurrentFootprintDescending,
                    ],
                    |sort| *sort == selected,
                    |sort| resource_sort_label(*sort),
                    {
                        let view = view.clone();
                        move |sort, _, cx| {
                            let _ = view.update(cx, |this, cx| this.set_resource_sort(sort, cx));
                        }
                    },
                );
                if !uses_activity {
                    return menu;
                }
                checked_items(
                    menu.item(PopupMenuItem::separator()),
                    [
                        ActivityWindow::Days7,
                        ActivityWindow::Days30,
                        ActivityWindow::Days90,
                        ActivityWindow::Lifetime,
                    ],
                    |candidate| *candidate == period,
                    |candidate| activity_window_label(*candidate),
                    {
                        let view = view.clone();
                        move |candidate, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.set_activity_window(candidate, cx);
                            });
                        }
                    },
                )
            })
            .into_any_element()
    }

    pub(super) fn render_selection_bar(
        &self,
        many: &ManySelection,
        view: &ResourceListView,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let entries = view.page.as_ref().map_or(&[][..], |page| &page.entries[..]);
        let route = self.library_route.read(cx);
        let selection = self.selection.read(cx);
        let members = selection.many_members(route.pending_changes());
        let labels = selection_bar_labels(
            many.len(),
            &members,
            entries.len(),
            many.all_selected(entries.iter().map(|entry| &entry.id)),
        );
        let nothing_to_delete = members.is_empty();
        // A selected Resource's own change in flight holds the switch until it ends.
        let turning_off = many.ids().any(|id| route.resource_mutation_pending(id));
        // Kit's unstyled Toolbar: the toolbar role, and Left and Right moving between its
        // controls. Laid out as the h_flex it replaced.
        Toolbar::new("resource-selection-bar")
            .flex()
            .flex_row()
            // A pane too narrow for one row puts the actions on a second.
            .flex_wrap()
            .aria_label("Selection")
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .px(px(PAGE_GUTTER))
            .py_1()
            .min_h(px(WINDOW_TOOLBAR_HEIGHT))
            .flex_none()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_grow(1.)
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id("resource-selection-summary")
                            .test_support()
                            .role(Role::Status)
                            .aria_label(labels.summary.clone())
                            .child(announce(
                                "resource-selection-summary",
                                labels.summary.clone(),
                            ))
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .whitespace_nowrap()
                            .child(labels.summary),
                    )
                    .when_some(labels.select_all, |bar, select_all| {
                        bar.child(
                            Button::new("resource-select-all")
                                .ghost()
                                .small()
                                .label(select_all)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.select_all(window, cx);
                                })),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .child(self.render_tag_button(nothing_to_delete, cx))
                    .when_some(labels.turn_off, |actions, turn_off| {
                        actions.child(
                            app_button("resource-selection-turn-off", ButtonRole::Neutral)
                                .icon(off_icon())
                                .label(turn_off)
                                .disabled(turning_off)
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(ResourceCollectionEvent::TurnOffSelected);
                                })),
                        )
                    })
                    .child(
                        app_button("resource-selection-delete", ButtonRole::Destructive)
                            .label(labels.delete)
                            .disabled(nothing_to_delete)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ResourceCollectionEvent::DeleteSelected);
                            })),
                    )
                    .child(
                        app_button("resource-selection-done", ButtonRole::Neutral)
                            .label("Done")
                            .accessibility_label("Done selecting")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.finish_selecting(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_search_toggle(
        search: &Entity<InputState>,
        label: &SharedString,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let view = cx.weak_entity();
        let search = search.clone();
        icon_button(
            "resource-search-toggle",
            label.clone(),
            IconName::Search,
            cx,
        )
        .on_click(move |_, window, cx| {
            let _ = view.update(cx, |this, cx| {
                this.search_open = true;
                cx.notify();
            });
            search.read(cx).focus_handle(cx).focus(window, cx);
        })
        .into_any_element()
    }
}

/// The toolbar row and, under it, the active filters' strip, ruled off from the rows.
fn v_flex_header(
    row: impl IntoElement,
    chips: Option<gpui::AnyElement>,
    cx: &App,
) -> gpui::AnyElement {
    gpui_component::v_flex()
        .w_full()
        .child(row)
        .when_some(chips, |this, chips| {
            this.child(
                div()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(chips),
            )
        })
        .into_any_element()
}

fn nothing_used(route: &LibraryRoute, sort: ResourceSort) -> bool {
    resource_sort_uses_activity(sort)
        && crate::routes::library::library_route::project_library_route_resources(route)
            .page
            .is_some_and(|page| {
                !page.entries.is_empty()
                    && page
                        .entries
                        .iter()
                        .all(|entry| entry.insights.last_observed_at_ms.is_none())
            })
}

const fn activity_period_short_label(period: ActivityWindow) -> &'static str {
    match period {
        ActivityWindow::Days7 => "7 days",
        ActivityWindow::Days30 => "30 days",
        ActivityWindow::Days90 => "90 days",
        ActivityWindow::Lifetime => "All time",
    }
}
