//! Search, filter, sort, and layout controls owned by the Resource collection view.

use super::{CollectionEmitter, ResourceCollectionEvent, ResourceCollectionView};
use crate::features::{
    collection_route::search_field,
    harness_icons::icon as harness_icon,
    resource_components::{power_icon, resource_kind_icon, tag_icon},
};
use crate::routes::library::library_presenters::selection_bar_labels;
use crate::routes::library::library_presenters::{
    ResourceListPresentation, activity_window_label, resource_count_label, resource_sort_label,
    resource_sort_uses_activity,
};
use crate::routes::library::library_projection::{KindFilter, ResourceListView};
use crate::routes::library::library_route::{LibraryCollectionView, LibraryRoute};
use crate::routes::library::tag_presenters::{
    REMOVE_SOURCE_FILTER, REMOVE_TAG_FILTER, TAG, UNTAGGED, sidebar_tag_label, source_filter_label,
    tag_filter_label,
};
use crate::routes::resources::resource_presenters::OFF;
use crate::routes::resources::selection::ManySelection;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::button::{icon_button, toolbar_button};
use desktop_ui::primitives::status::announce;
use domain::harness::HarnessId;
use engine::{
    insights::{activity::ActivityWindow, resource_ordering::ResourceSort},
    queries::{ResourceFilterOperator, ResourceTagFilter},
};
use gpui::{
    App, Context, Entity, Focusable as _, IntoElement, Role, WeakEntity, Window, div, prelude::*,
    px,
};
use gpui_base::{TestSupportExt as _, Toolbar};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::InputState,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    tab::{Tab, TabBar},
    tooltip::Tooltip,
};
use runtime::harness_catalog::harnesses as supported_harnesses;

/// The selection bar keeps the toolbar's height, so the list does not jump when it replaces it.
const SELECTION_BAR_HEIGHT: f32 = 45.;

/// The two filter properties a query chip can express.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResourceFilterProperty {
    Resource,
    Harness,
}

impl ResourceFilterProperty {
    const fn label(self) -> &'static str {
        match self {
            Self::Resource => "Resource",
            Self::Harness => "Harness",
        }
    }
}

pub(crate) fn resource_filter_button(
    id: &'static str,
    label: impl Into<gpui::SharedString>,
    cx: &App,
) -> Button {
    toolbar_button(id, cx).px_2().label(label)
}

fn resource_query_chip(
    id: &'static str,
    label: &'static str,
    segments: [gpui::AnyElement; 4],
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .role(Role::Group)
        .aria_label(label)
        .flex_shrink_0()
        .rounded(px(6.))
        .bg(cx.theme().muted.opacity(0.55))
        .text_sm()
        .children(segments)
}

const fn resource_operator_label(operator: ResourceFilterOperator) -> &'static str {
    match operator {
        ResourceFilterOperator::Is => "is",
        ResourceFilterOperator::IsNot => "is not",
    }
}

const fn resource_kind_filter_label(filter: KindFilter) -> &'static str {
    match filter {
        KindFilter::All => "All kinds",
        KindFilter::Skill => "Skills",
        KindFilter::Agent => "Agents",
        KindFilter::Command => "Commands",
        KindFilter::Instruction => "Instructions",
    }
}

fn resource_filter_icon(filter: KindFilter) -> Icon {
    filter.resource_kind().map_or_else(
        || Icon::new(IconName::LayoutDashboard),
        |kind| Icon::new(resource_kind_icon(kind)),
    )
}

pub(super) fn harness_filter_label(
    harness: Option<HarnessId>,
    operator: ResourceFilterOperator,
) -> String {
    harness.map_or_else(
        || "Available in: All".to_owned(),
        |harness| {
            format!(
                "{}: {}",
                if operator == ResourceFilterOperator::Is {
                    "Available in"
                } else {
                    "Not available in"
                },
                runtime::harness_catalog::display_name(harness)
            )
        },
    )
}

/// The Library views in switcher order.
const RESOURCE_LAYOUTS: [LibraryCollectionView; 3] = [
    LibraryCollectionView::List,
    LibraryCollectionView::CompactList,
    LibraryCollectionView::Grid,
];

/// An icon-only layout tab: its accessible name is also its tooltip.
fn resource_layout_tab(label: &'static str, icon: Icon) -> Tab {
    Tab::new()
        .icon(icon)
        .aria_label(label)
        .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
}

fn resource_harness_menu(
    menu: PopupMenu,
    harness: Option<HarnessId>,
    emit: &CollectionEmitter,
) -> PopupMenu {
    let all = emit.clone();
    let menu = menu.item(
        PopupMenuItem::new("All harnesses")
            .checked(harness.is_none())
            .on_click(move |_, _, cx| {
                all.emit(
                    ResourceCollectionEvent::HarnessFilter {
                        harness: None,
                        reset_kind: false,
                    },
                    cx,
                );
            }),
    );
    let menu = supported_harnesses()
        .into_iter()
        .fold(menu, |menu, candidate| {
            let emit = emit.clone();
            menu.item(
                PopupMenuItem::new(runtime::harness_catalog::display_name(candidate))
                    .checked(harness == Some(candidate))
                    .on_click(move |_, _, cx| {
                        emit.emit(
                            ResourceCollectionEvent::HarnessFilter {
                                harness: Some(candidate),
                                reset_kind: false,
                            },
                            cx,
                        );
                    }),
            )
        })
        .item(PopupMenuItem::separator());
    let manage = emit.clone();
    menu.item(
        PopupMenuItem::new("Manage harnesses")
            .icon(IconName::Settings)
            .on_click(move |_, _, cx| {
                manage.emit(ResourceCollectionEvent::ManageHarnesses, cx);
            }),
    )
}

fn resource_kind_menu(
    menu: PopupMenu,
    replacing: Option<ResourceFilterProperty>,
    emit: &CollectionEmitter,
    selected: KindFilter,
) -> PopupMenu {
    [
        KindFilter::All,
        KindFilter::Skill,
        KindFilter::Agent,
        KindFilter::Command,
        KindFilter::Instruction,
    ]
    .into_iter()
    .fold(menu, |menu, filter| {
        let emit = emit.clone();
        menu.item(
            PopupMenuItem::new(resource_kind_filter_label(filter))
                .icon(resource_filter_icon(filter))
                .checked(filter == selected)
                .on_click(move |_, _, cx| {
                    emit.emit(
                        ResourceCollectionEvent::KindFilter {
                            filter,
                            clear_harness: replacing == Some(ResourceFilterProperty::Harness),
                        },
                        cx,
                    );
                }),
        )
    })
}

/// Filters › Tag: each tag with how many carry it, then Untagged.
fn resource_tag_menu(
    menu: PopupMenu,
    tags: &[engine::read_models::TagSummary],
    untagged: usize,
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
            emit.emit(ResourceCollectionEvent::TagFilter(Some(filter.clone())), cx);
        })
    };
    tags.iter()
        .fold(menu, |menu, tag| {
            menu.item(item(
                ResourceTagFilter::Tag(tag.name.clone()),
                tag.name.clone(),
                tag.resource_count,
                sidebar_tag_label(tag),
            ))
        })
        .item(PopupMenuItem::separator())
        .item(item(
            ResourceTagFilter::Untagged,
            UNTAGGED.to_owned(),
            untagged,
            format!("{UNTAGGED}, {}", resource_count_label(untagged)),
        ))
}

fn resource_property_menu(
    menu: PopupMenu,
    replacing: Option<ResourceFilterProperty>,
    route: &Entity<LibraryRoute>,
    emit: &CollectionEmitter,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let route = route.read(cx);
    let kind = route.model().kind_filter;
    let harness = route.model().harness_filter;
    let only_off = route.model().only_off;
    let tags = route
        .model()
        .library_status_read_model
        .as_deref()
        .map(|status| (route.shown_tags().into_owned(), status.untagged_count))
        .filter(|(tags, _)| !tags.is_empty());
    // On a tag's page the page names its tag; Filters › Tag then leaves the page.
    let tag_filter = (!route.model().tag_page)
        .then(|| route.model().tag_filter.clone())
        .flatten();
    let kind_emit = emit.clone();
    let harness_emit = emit.clone();
    let menu = menu
        .submenu("Resource", window, cx, move |menu, _, _| {
            resource_kind_menu(menu, replacing, &kind_emit, kind)
        })
        .submenu("Harness", window, cx, move |menu, _, _| {
            supported_harnesses()
                .into_iter()
                .fold(menu, |menu, candidate| {
                    let emit = harness_emit.clone();
                    menu.item(
                        PopupMenuItem::new(runtime::harness_catalog::display_name(candidate))
                            .checked(harness == Some(candidate))
                            .on_click(move |_, _, cx| {
                                emit.emit(
                                    ResourceCollectionEvent::HarnessFilter {
                                        harness: Some(candidate),
                                        reset_kind: replacing
                                            == Some(ResourceFilterProperty::Resource),
                                    },
                                    cx,
                                );
                            }),
                    )
                })
        });
    // Filters (not a chip's property menu) also offers the Tag and Off filters,
    // which have no property or operator of their own.
    if replacing.is_some() {
        return menu;
    }
    let tag_emit = emit.clone();
    let menu = match tags {
        Some((tags, untagged)) => menu.submenu(TAG, window, cx, move |menu, _, _| {
            resource_tag_menu(menu, &tags, untagged, tag_filter.as_ref(), &tag_emit)
        }),
        None => menu,
    };
    let off_emit = emit.clone();
    menu.item(PopupMenuItem::separator()).item(
        PopupMenuItem::new(OFF)
            .icon(power_icon())
            .checked(only_off)
            .on_click(move |_, _, cx| {
                off_emit.emit(ResourceCollectionEvent::OffFilter(!only_off), cx);
            }),
    )
}

impl ResourceCollectionView {
    /// Filters, which adds a Resource or Harness filter; `disabled` while there is nothing
    /// to filter.
    fn render_add_resource_filter(&self, disabled: bool, cx: &Context<Self>) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        let route = self.library_route.clone();
        resource_filter_button("add-resource-filter", "Filters", cx)
            .icon(IconName::Plus)
            .disabled(disabled)
            .tooltip("Add a Resource, Harness, Tag or Off filter")
            .dropdown_menu(move |menu, window, cx| {
                resource_property_menu(menu, None, &route, &emit, window, cx)
            })
            .into_any_element()
    }

    fn render_filter_property(
        &self,
        id: &'static str,
        property: ResourceFilterProperty,
        icon: Icon,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        let route = self.library_route.clone();
        resource_filter_button(id, property.label(), cx)
            .icon(icon)
            .accessibility_label(format!("Change {} filter property", property.label()))
            .dropdown_menu(move |menu, window, cx| {
                resource_property_menu(menu, Some(property), &route, &emit, window, cx)
            })
            .into_any_element()
    }

    fn render_filter_operator(
        id: &'static str,
        property: ResourceFilterProperty,
        selected: ResourceFilterOperator,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        resource_filter_button(id, resource_operator_label(selected), cx)
            .text_color(cx.theme().muted_foreground)
            .accessibility_label(format!(
                "{} operator: {}",
                property.label(),
                resource_operator_label(selected)
            ))
            .dropdown_menu(move |menu, _, _| {
                [ResourceFilterOperator::Is, ResourceFilterOperator::IsNot]
                    .into_iter()
                    .fold(menu, |menu, operator| {
                        let emit = emit.clone();
                        menu.item(
                            PopupMenuItem::new(resource_operator_label(operator))
                                .checked(operator == selected)
                                .on_click(move |_, _, cx| {
                                    emit.emit(
                                        ResourceCollectionEvent::FilterOperator {
                                            property,
                                            operator,
                                        },
                                        cx,
                                    );
                                }),
                        )
                    })
            })
            .into_any_element()
    }

    fn render_remove_filter(
        id: &'static str,
        property: ResourceFilterProperty,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        icon_button(
            id,
            format!("Remove {} filter", property.label()),
            IconName::Close,
            cx,
        )
        .text_color(cx.theme().muted_foreground)
        .on_click(move |_, _, cx| {
            emit.emit(
                match property {
                    ResourceFilterProperty::Resource => ResourceCollectionEvent::KindFilter {
                        filter: KindFilter::All,
                        clear_harness: false,
                    },
                    ResourceFilterProperty::Harness => ResourceCollectionEvent::RemoveHarnessFilter,
                },
                cx,
            );
        })
        .into_any_element()
    }

    /// The Tag filter's chip, "Tag is review" or "Untagged", and a remove button.
    fn render_tag_filter(filter: &ResourceTagFilter, cx: &Context<Self>) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        let label = tag_filter_label(filter);
        h_flex()
            .id("resource-tag-filter-chip")
            .test_support()
            .role(Role::Group)
            .aria_label(format!("{label} filter"))
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .pl_2()
            .rounded(px(6.))
            .bg(cx.theme().muted.opacity(0.55))
            .text_sm()
            .child(tag_icon().small())
            .child(label)
            .child(
                icon_button("remove-tag-filter", REMOVE_TAG_FILTER, IconName::Close, cx)
                    .text_color(cx.theme().muted_foreground)
                    .on_click(move |_, _, cx| {
                        emit.emit(ResourceCollectionEvent::TagFilter(None), cx);
                    }),
            )
            .into_any_element()
    }

    /// The Source filter's chip, "Source is rust-skills", and a remove button.
    fn render_source_filter(name: &str, cx: &Context<Self>) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        let label = source_filter_label(name);
        h_flex()
            .id("resource-source-filter-chip")
            .test_support()
            .role(Role::Group)
            .aria_label(format!("{label} filter"))
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .pl_2()
            .rounded(px(6.))
            .bg(cx.theme().muted.opacity(0.55))
            .text_sm()
            .child(Icon::new(IconName::Globe).small())
            .child(label)
            .child(
                icon_button(
                    "remove-source-filter",
                    REMOVE_SOURCE_FILTER,
                    IconName::Close,
                    cx,
                )
                .text_color(cx.theme().muted_foreground)
                .on_click(move |_, _, cx| {
                    emit.emit(ResourceCollectionEvent::RemoveSourceFilter, cx);
                }),
            )
            .into_any_element()
    }

    /// The Off filter's chip: its name and a remove button.
    fn render_off_filter(cx: &Context<Self>) -> gpui::AnyElement {
        Self::render_flag_filter(
            "resource-off-filter-chip",
            OFF,
            power_icon(),
            "remove-off-filter",
            ResourceCollectionEvent::OffFilter(false),
            cx,
        )
    }

    /// A filter that is on or off, with no property or operator: its icon and name, then a
    /// remove button that sends `remove`.
    fn render_flag_filter(
        id: &'static str,
        label: &'static str,
        icon: Icon,
        remove_id: &'static str,
        remove: ResourceCollectionEvent,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        h_flex()
            .id(id)
            .test_support()
            .role(Role::Group)
            .aria_label(format!("{label} filter"))
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .pl_2()
            .rounded(px(6.))
            .bg(cx.theme().muted.opacity(0.55))
            .text_sm()
            .child(icon.small())
            .child(label)
            .child(
                icon_button(
                    remove_id,
                    format!("Remove {label} filter"),
                    IconName::Close,
                    cx,
                )
                .text_color(cx.theme().muted_foreground)
                .on_click(move |_, _, cx| {
                    emit.emit(remove.clone(), cx);
                }),
            )
            .into_any_element()
    }

    /// The harness filter. "Is", as the sidebar sets it, reads as one short chip, the harness
    /// and a remove button, whose menu still offers "Not available in"; "is not" keeps the full
    /// property and operator chip.
    fn render_resource_harness_filter(
        &self,
        harness: HarnessId,
        operator: ResourceFilterOperator,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        let short = operator == ResourceFilterOperator::Is;
        let value = toolbar_button("resource-harness-filter", cx)
            .px_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(harness_icon(harness, cx.theme().mode.is_dark()))
                    .child(runtime::harness_catalog::display_name(harness)),
            )
            .accessibility_label(harness_filter_label(Some(harness), operator))
            .dropdown_menu(move |menu, _, _| {
                let menu = resource_harness_menu(menu, Some(harness), &emit);
                if !short {
                    return menu;
                }
                let exclude = emit.clone();
                menu.item(PopupMenuItem::separator()).item(
                    PopupMenuItem::new(harness_filter_label(
                        Some(harness),
                        ResourceFilterOperator::IsNot,
                    ))
                    .on_click(move |_, _, cx| {
                        exclude.emit(
                            ResourceCollectionEvent::FilterOperator {
                                property: ResourceFilterProperty::Harness,
                                operator: ResourceFilterOperator::IsNot,
                            },
                            cx,
                        );
                    }),
                )
            });
        if short {
            return h_flex()
                .id("resource-harness-filter-chip")
                .role(Role::Group)
                .aria_label("Harness filter")
                .flex_shrink_0()
                .rounded(px(6.))
                .bg(cx.theme().muted.opacity(0.55))
                .text_sm()
                .child(value)
                .child(Self::render_remove_filter(
                    "remove-harness-filter",
                    ResourceFilterProperty::Harness,
                    cx,
                ))
                .into_any_element();
        }
        resource_query_chip(
            "resource-harness-filter-chip",
            "Harness filter",
            [
                self.render_filter_property(
                    "resource-harness-property",
                    ResourceFilterProperty::Harness,
                    Icon::empty().path(crate::features::resource_components::HARNESS_ICON_PATH),
                    cx,
                ),
                Self::render_filter_operator(
                    "resource-harness-operator",
                    ResourceFilterProperty::Harness,
                    operator,
                    cx,
                ),
                value.into_any_element(),
                Self::render_remove_filter(
                    "remove-harness-filter",
                    ResourceFilterProperty::Harness,
                    cx,
                ),
            ],
            cx,
        )
        .into_any_element()
    }

    /// The sort control, named in its menu's words. An activity sort names its period
    /// ("Recently used · 30 days"), chosen in the same menu below the sorts; any other sort
    /// has no period. `disabled` while there is nothing to sort.
    fn render_resource_sort_filter(
        selected: ResourceSort,
        period: ActivityWindow,
        unused: bool,
        disabled: bool,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let view = cx.weak_entity();
        let uses_activity = resource_sort_uses_activity(selected);
        let trigger = if uses_activity {
            format!(
                "{} · {}",
                resource_sort_label(selected),
                activity_period_short_label(period)
            )
        } else {
            resource_sort_label(selected).to_owned()
        };
        resource_filter_button("resource-sort", trigger.clone(), cx)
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
                let menu = [
                    ResourceSort::Name,
                    ResourceSort::LastObservedNewest,
                    ResourceSort::LoadsDescending,
                    ResourceSort::CurrentFootprintDescending,
                ]
                .into_iter()
                .fold(menu, |menu, sort| {
                    let view = view.clone();
                    menu.item(
                        PopupMenuItem::new(resource_sort_label(sort))
                            .checked(sort == selected)
                            .on_click(move |_, _, cx| {
                                let _ =
                                    view.update(cx, |this, cx| this.set_resource_sort(sort, cx));
                            }),
                    )
                });
                if !uses_activity {
                    return menu;
                }
                [
                    ActivityWindow::Days7,
                    ActivityWindow::Days30,
                    ActivityWindow::Days90,
                    ActivityWindow::Lifetime,
                ]
                .into_iter()
                .fold(menu.item(PopupMenuItem::separator()), |menu, candidate| {
                    let view = view.clone();
                    menu.item(
                        PopupMenuItem::new(activity_window_label(candidate))
                            .checked(candidate == period)
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.set_activity_window(candidate, cx);
                                });
                            }),
                    )
                })
            })
            .into_any_element()
    }

    fn render_resource_kind_filter(
        &self,
        selected: KindFilter,
        operator: ResourceFilterOperator,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let emit = CollectionEmitter::new(cx);
        let value = resource_filter_button(
            "resource-kind-filter",
            resource_kind_filter_label(selected),
            cx,
        )
        .accessibility_label(format!(
            "Resource value: {}",
            resource_kind_filter_label(selected)
        ))
        .dropdown_menu(move |menu, _, _| resource_kind_menu(menu, None, &emit, selected));
        resource_query_chip(
            "resource-kind-filter-chip",
            "Resource filter",
            [
                self.render_filter_property(
                    "resource-kind-property",
                    ResourceFilterProperty::Resource,
                    resource_filter_icon(selected),
                    cx,
                ),
                Self::render_filter_operator(
                    "resource-kind-operator",
                    ResourceFilterProperty::Resource,
                    operator,
                    cx,
                ),
                value.into_any_element(),
                Self::render_remove_filter(
                    "remove-kind-filter",
                    ResourceFilterProperty::Resource,
                    cx,
                ),
            ],
            cx,
        )
        .into_any_element()
    }

    /// List · Compact · Grid, a segmented tab bar: one Tab stop, arrow keys move the selection.
    /// It shows only while the collection is alone, where every view fits.
    fn render_layout_switcher(
        selected_collection_view: LibraryCollectionView,
        view: WeakEntity<Self>,
    ) -> impl IntoElement {
        TabBar::new("resource-layout-switcher")
            .segmented()
            .when_some(
                RESOURCE_LAYOUTS
                    .iter()
                    .position(|layout| *layout == selected_collection_view),
                TabBar::selected_index,
            )
            .child(resource_layout_tab(
                "List view",
                Icon::empty().path("ui/list.svg"),
            ))
            .child(resource_layout_tab(
                "Compact list view",
                Icon::empty().path("ui/list-compact.svg"),
            ))
            .child(resource_layout_tab(
                "Grid view",
                Icon::new(IconName::LayoutDashboard),
            ))
            .on_click(move |index, window, cx| {
                let Some(layout) = RESOURCE_LAYOUTS.get(*index).copied() else {
                    return;
                };
                let _ = view.update(cx, |this, cx| {
                    this.set_collection_view(layout, cx);
                    this.focus(window, cx);
                });
            })
    }

    /// The toolbar above the collection. While the Library holds nothing (`library_is_empty`,
    /// not a search or filter that matched nothing), Filters and Sort have nothing to act on and
    /// are disabled, and the view switcher, at the row's end, is left out; search and New
    /// resource stay.
    pub(super) fn render_resource_results_header(
        &self,
        presentation: ResourceListPresentation,
        total_count: Option<usize>,
        library_is_empty: bool,
        rows_shown: bool,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let route = self.library_route.read(cx);
        let selected_sort = route.model().resource_sort;
        let selected_window = route.model().activity_window;
        let selected_collection_view =
            presentation.collection_view(route.model().preferred_collection_view);
        let search = route.model().search.clone();
        // Before the first page loads, or once it failed, there is no count to give.
        let result_summary = total_count.map(resource_count_label);
        let unused = nothing_used(route, selected_sort);
        let view = cx.weak_entity();
        // Beside the details the toolbar is one row: no count or view switcher, and the filter
        // field is an icon until it is opened or holds a query.
        let narrow = presentation == ResourceListPresentation::MasterDetail;
        let search_collapsed = narrow && !self.search_open && search.read(cx).value().is_empty();

        div()
            .id("resource-results-header")
            .role(Role::Group)
            .aria_label("Library results")
            .flex()
            .items_center()
            .when(!narrow, gpui::Styled::flex_wrap)
            .when(narrow, gpui::Styled::overflow_hidden)
            .gap_2()
            .px_4()
            .py_2()
            // The row continues the window's titlebar as one toolbar surface, so only its lower
            // edge is ruled.
            .border_b_1()
            .border_color(cx.theme().border)
            .when_some(
                result_summary.filter(|_| !narrow),
                |this, result_summary| {
                    this.child(
                        div()
                            .id("resource-result-summary")
                            .test_support()
                            .role(Role::Status)
                            .aria_label(result_summary.clone())
                            .child(announce("resource-result-summary", result_summary.clone()))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .whitespace_nowrap()
                            .child(result_summary),
                    )
                },
            )
            .child(self.render_filter_chips(library_is_empty, narrow, cx))
            .child(
                h_flex()
                    .id("resource-display-controls")
                    .role(Role::Group)
                    .aria_label("Sort and display")
                    .flex_1()
                    .when(!narrow, |this| this.min_w(px(220.)).flex_wrap())
                    .justify_end()
                    .gap_1()
                    .map(|bar| {
                        if search_collapsed {
                            bar.child(Self::render_search_toggle(&search, cx))
                        } else {
                            bar.child(library_search_field(&search, cx))
                        }
                    })
                    .child(Self::render_resource_sort_filter(
                        selected_sort,
                        selected_window,
                        unused,
                        library_is_empty,
                        cx,
                    ))
                    // Select starts choosing several Resources, for a bulk Delete.
                    .when(rows_shown, |bar| {
                        bar.child(Self::render_select_button(presentation, cx))
                    })
                    .when(!narrow && !library_is_empty, |bar| {
                        bar.child(Self::render_layout_switcher(selected_collection_view, view))
                    }),
            )
            .into_any_element()
    }

    /// The active filters' chips, then Filters, which adds one. Every kind needs no chip.
    fn render_filter_chips(
        &self,
        library_is_empty: bool,
        narrow: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let model = self.library_route.read(cx).model();
        let (selected_kind, kind_operator) = (model.kind_filter, model.kind_operator);
        let (harness, harness_operator) = (model.harness_filter, model.harness_operator);
        let only_off = model.only_off;
        // A tag's page names its tag in its header, not in a chip.
        let tag_filter = (!model.tag_page)
            .then(|| model.tag_filter.clone())
            .flatten();
        let source_name = model
            .source_filter
            .as_ref()
            .map(|filter| filter.name.clone());
        h_flex()
            .id("resource-filter-chips")
            .role(Role::Group)
            .aria_label("Library filters")
            .when(!narrow, gpui::Styled::flex_wrap)
            .gap_1()
            .when(selected_kind != KindFilter::All, |bar| {
                bar.child(self.render_resource_kind_filter(selected_kind, kind_operator, cx))
            })
            .when_some(harness, |bar, selected| {
                bar.child(self.render_resource_harness_filter(selected, harness_operator, cx))
            })
            .when_some(tag_filter, |bar, filter| {
                bar.child(Self::render_tag_filter(&filter, cx))
            })
            .when_some(source_name, |bar, name| {
                bar.child(Self::render_source_filter(&name, cx))
            })
            .when(only_off, |bar| bar.child(Self::render_off_filter(cx)))
            .child(self.render_add_resource_filter(library_is_empty, cx))
    }

    /// Select, which starts choosing several Resources. Where the collection is not alone
    /// (compact, or beside the details) it is an icon, as search is beside the details, so the
    /// toolbar stays one row; its accessible name is "Select" either way.
    fn render_select_button(
        presentation: ResourceListPresentation,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let button = if presentation == ResourceListPresentation::FullCanvas {
            toolbar_button("resource-select-many", cx)
                .px_2()
                .label("Select")
        } else {
            icon_button("resource-select-many", "Select", IconName::CircleCheck, cx)
        };
        button
            .on_click(cx.listener(|this, _, window, cx| {
                this.start_selecting(window, cx);
            }))
            .into_any_element()
    }

    /// The bar that replaces the toolbar while several Resources are selected: the count and
    /// Select all on the left, Turn off, Delete and Done on the right.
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
            .aria_label("Selection")
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .min_h(px(SELECTION_BAR_HEIGHT))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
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
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child("·"),
                        )
                        .child(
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
            .child(self.render_tag_button(nothing_to_delete, cx))
            .when_some(labels.turn_off, |bar, turn_off| {
                bar.child(
                    app_button("resource-selection-turn-off", ButtonRole::Neutral)
                        .icon(power_icon())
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
            )
            .into_any_element()
    }

    /// The collapsed filter field: an icon that opens the field with focus in it.
    fn render_search_toggle(search: &Entity<InputState>, cx: &Context<Self>) -> gpui::AnyElement {
        let view = cx.weak_entity();
        let search = search.clone();
        icon_button(
            "resource-search-toggle",
            "Search resources",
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

/// Sorted by use while nothing on the page was used in the period, the list is in name order.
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

/// The activity period as the sort control names it.
const fn activity_period_short_label(period: ActivityWindow) -> &'static str {
    match period {
        ActivityWindow::Days7 => "7 days",
        ActivityWindow::Days30 => "30 days",
        ActivityWindow::Days90 => "90 days",
        ActivityWindow::Lifetime => "All time",
    }
}

/// The Library filter field. It narrows only the Resource list, so it sits in the list's own
/// header; the title bar keeps the Library-wide search palette.
fn library_search_field(search: &Entity<InputState>, cx: &App) -> gpui::AnyElement {
    search_field("resource-search-control", search, "Search resources", cx)
        // Grows into the row's free width, so a wrapped row starts flush with the result count
        // rather than leaving the slack on the field's leading side. Its minimum leaves room for
        // the Select icon, so a 720 px window keeps the toolbar on one row.
        .flex_1()
        .min_w(px(120.))
        .max_w(px(360.))
        .test_support()
        .into_any_element()
}
