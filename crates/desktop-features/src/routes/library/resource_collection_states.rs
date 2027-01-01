//! What the collection shows in place of its rows, or above them: the empty and no-results
//! states, a failed load or refresh, and the Off banner.

use super::{
    CollectionEmitter, CreateIntent, ResourceCollectionEvent, ResourceCollectionView, toolbar,
};
use crate::actions::ShowSetup;
use crate::features::resource_components::{off_icon, resource_kind_icon};
use crate::features::retry::{load_failed, refresh_failed};
use crate::presenters::FINISH_SETUP;
use crate::routes::library::library_presenters::{
    SetupEmptyState, decisions_line, kind_count_label, kind_nouns, new_kind_label,
    setup_empty_state,
};
use crate::routes::library::library_projection::{KindFilter, ResourceListView};
use crate::routes::library::library_status::RefreshFailureCopy;
use desktop_app::library_status::LibraryDataErrorKind;
use desktop_app::setup_stage::SetupStage;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, disclosure_button};
use desktop_ui::primitives::empty_state::EmptyState;
use desktop_ui::primitives::error_state::ErrorState;
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::tokens::PAGE_GUTTER;
use domain::{harness::HarnessId, resource::ResourceKind};
use gpui::{App, Context, IntoElement, Role, SharedString, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use runtime::harness_catalog::supports_kind as supports_resource_kind;

const PROJECT_EMPTY_TITLE: &str = "Nothing just for this project yet";
const PROJECT_EMPTY_DESCRIPTION: &str =
    "Skills and agents saved in this repository's agent folders show here.";

const ITEMS_LOAD_FAILED: &str = "Couldn’t load resources";
const LIBRARY_UNUSABLE: &str = "Kitling stopped using this Library";
const QUIT_AND_REOPEN: &str = "Quit and reopen Kitling.";
const UPDATING: &str = "Updating";
const UNREADABLE_FOLDERS_SHOW: &str = "Show folders";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum NoResultsCriteria {
    Search(String),
    Filters,
    SearchAndFilters(String),
    NothingOff,
    /// The page lists only what needs a decision, and nothing does.
    AllDecided,
    AllOff(usize),
    /// A search that only off ones match, while the page lists the ones that are on.
    OffMatches(String, usize),
}

const ALL_DECIDED_TITLE: &str = "Nothing needs a decision";
const SHOW_ALL: &str = "Show all";
const NOTHING_OFF_TITLE: &str = "Nothing is off";
const NOTHING_OFF_DESCRIPTION: &str =
    "A skill, agent or command you turn off stays here, and no AI harness loads it.";
const ALL_OFF_TITLE: &str = "Everything is turned off";
const SHOW_OFF: &str = "Show off";
const SHOW_ON: &str = "Show on";
const CLEAR_SEARCH: &str = "Clear search";
const CLEAR_FILTERS: &str = "Clear filters";
const CLEAR_SEARCH_AND_FILTERS: &str = "Clear search and filters";
const OFF_BANNER: &str =
    "Stored in your Library with history, evals, and tags. Not delivered to any AI harness.";

fn all_off_description(count: usize, kind: KindFilter) -> String {
    let counted = kind_count_label(kind, count);
    if count == 1 {
        format!("{counted} stays in your Library and isn’t delivered to any AI harness.")
    } else {
        format!("{counted} stay in your Library and aren’t delivered to any AI harness.")
    }
}

fn no_results_title(kind: KindFilter) -> String {
    format!("No {} found", kind_nouns(kind).1)
}

impl NoResultsCriteria {
    pub(super) fn new(query: &str, other_filters: bool, only_off: bool, off_count: usize) -> Self {
        let query = query.trim();
        let filtered = other_filters || only_off;
        match (query.is_empty(), filtered) {
            (false, _) if !only_off && off_count > 0 => {
                Self::OffMatches(query.to_owned(), off_count)
            }
            (false, false) => Self::Search(query.to_owned()),
            (false, true) => Self::SearchAndFilters(query.to_owned()),
            (true, _) if only_off && !other_filters => Self::NothingOff,
            (true, _) if !only_off && off_count > 0 => Self::AllOff(off_count),
            (true, _) => Self::Filters,
        }
    }

    fn title(&self, kind: KindFilter) -> String {
        match self {
            Self::NothingOff => NOTHING_OFF_TITLE.to_owned(),
            Self::AllDecided => ALL_DECIDED_TITLE.to_owned(),
            _ => no_results_title(kind),
        }
    }

    /// What a page of `kind` says, and its button.
    fn copy(&self, kind: KindFilter) -> (String, &'static str) {
        let (_, nouns) = kind_nouns(kind);
        match self {
            Self::Search(query) => (format!("No {nouns} match “{query}”."), CLEAR_SEARCH),
            Self::Filters => (format!("No {nouns} match these filters."), CLEAR_FILTERS),
            Self::NothingOff => (NOTHING_OFF_DESCRIPTION.to_owned(), SHOW_ON),
            Self::AllDecided => (
                format!(
                    "When an AI harness has something else with the name of one of your {nouns}, \
                     it shows here."
                ),
                SHOW_ALL,
            ),
            Self::AllOff(count) => (all_off_description(*count, kind), SHOW_OFF),
            Self::OffMatches(query, count) => (
                format!(
                    "No matches for “{query}” are on. {count} {} off.",
                    if *count == 1 { "is" } else { "are" }
                ),
                SHOW_OFF,
            ),
            Self::SearchAndFilters(query) => (
                format!("No {nouns} match “{query}” with these filters."),
                CLEAR_SEARCH_AND_FILTERS,
            ),
        }
    }

    /// Beside Show off, the way out of the search or the filters that leave only off ones.
    const fn clear_beside_show_off(&self, other_filters: bool) -> Option<&'static str> {
        match (self, other_filters) {
            (Self::OffMatches(..), true) => Some(CLEAR_SEARCH_AND_FILTERS),
            (Self::OffMatches(..), false) => Some(CLEAR_SEARCH),
            (_, true) => Some(CLEAR_FILTERS),
            (_, false) => None,
        }
    }
}

pub(super) fn library_is_genuinely_empty(
    view: &ResourceListView,
    narrowed: bool,
    query: &str,
) -> bool {
    // A kind's page (or a Project's kind tab) is not a filter: no skills yet is an empty page.
    !view.loading
        && !narrowed
        && query.trim().is_empty()
        && view.total_count == 0
        && view.off_count == 0
}

impl ResourceCollectionView {
    fn notice_slot(
        id: &'static str,
        cx: &App,
    ) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
        h_flex()
            .id(id)
            .test_support()
            .role(Role::Status)
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .px(px(PAGE_GUTTER))
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().colors.list)
            .text_sm()
            .text_color(cx.theme().muted_foreground)
    }

    pub(super) fn render_off_banner(cx: &App) -> gpui::AnyElement {
        Self::notice_slot("resource-off-banner", cx)
            .aria_label(OFF_BANNER)
            .child(off_icon().size_3p5().flex_none())
            .child(div().min_w_0().child(OFF_BANNER))
            .into_any_element()
    }

    /// How many items the whole page has that need a decision; `None` for none, and where a
    /// search or a filter, or selecting several, already narrows what the person looks at.
    pub(super) fn undecided(&self, view: &ResourceListView, cx: &App) -> Option<usize> {
        let model = self.library_route.read(cx).model();
        let count = view.page.as_ref()?.not_synced_count;
        (count > 0
            && model.workspace_selection.project_id().is_none()
            && !model.only_off
            && !toolbar::has_filter_chips(self.library_route.read(cx))
            && model.search.read(cx).value().is_empty()
            && self.selection.read(cx).many().is_none())
        .then_some(count)
    }

    pub(super) fn render_decisions_line(
        kind: KindFilter,
        count: usize,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let line = decisions_line(kind, count);
        Self::notice_slot("resource-decisions", cx)
            .aria_label(line.clone())
            .text_color(cx.theme().foreground)
            .child(
                Icon::new(IconName::TriangleAlert)
                    .size_3p5()
                    .flex_none()
                    .text_color(cx.theme().warning),
            )
            .child(div().flex_1().min_w_0().child(line))
            .child(
                app_button("resource-show-decisions", ButtonRole::Neutral)
                    .label("Review")
                    .accessibility_label("Review what needs a decision")
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(ResourceCollectionEvent::NotSyncedFilter(true));
                    })),
            )
            .into_any_element()
    }

    pub(super) fn render_left_out_line(off_count: usize, cx: &Context<Self>) -> gpui::AnyElement {
        let line = format!("{off_count} turned off");
        Self::notice_slot("resource-left-out", cx)
            .aria_label(line.clone())
            .child(off_icon().size_3p5().flex_none())
            .child(div().flex_1().min_w_0().child(line))
            .child(
                app_button("resource-show-left-out", ButtonRole::Neutral)
                    .label("Show")
                    .accessibility_label("Show what is turned off")
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(ResourceCollectionEvent::OffFilter(true));
                    })),
            )
            .into_any_element()
    }

    fn render_add_resource_button(
        id: &'static str,
        page_kind: Option<ResourceKind>,
        harness: Option<HarnessId>,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        // A kind's own page creates that kind.
        if let Some(kind) = page_kind {
            return app_button(id, ButtonRole::Primary)
                .label(format!(
                    "Create {}",
                    crate::features::resource_components::kind_label(kind).to_lowercase()
                ))
                .icon(IconName::Plus)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(ResourceCollectionEvent::Create(CreateIntent::Resource(
                        kind,
                    )));
                }))
                .into_any_element();
        }
        let trigger = app_button(id, ButtonRole::Primary)
            .label("New resource")
            .icon(IconName::Plus)
            .dropdown_caret(true);
        let emit = CollectionEmitter::new(cx);
        trigger
            .dropdown_menu(move |menu, _window, _cx| {
                let create = |emit: &CollectionEmitter, intent| {
                    let emit = emit.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        emit.emit(ResourceCollectionEvent::Create(intent), cx);
                    }
                };
                let menu = [
                    ("New skill", ResourceKind::Skill),
                    ("New agent", ResourceKind::Agent),
                    ("New command", ResourceKind::Command),
                    ("New instruction", ResourceKind::Instruction),
                ]
                .into_iter()
                .filter(|(_, kind)| {
                    if *kind == ResourceKind::Instruction {
                        harness.is_some_and(|harness| supports_resource_kind(harness, *kind))
                    } else {
                        harness.is_none_or(|harness| supports_resource_kind(harness, *kind))
                    }
                })
                .fold(menu, |menu, (label, kind)| {
                    menu.item(
                        PopupMenuItem::new(label)
                            .icon(resource_kind_icon(kind))
                            .on_click(create(&emit, CreateIntent::Resource(kind))),
                    )
                })
                .item(PopupMenuItem::separator());
                let menu = menu.when(harness.is_none(), |menu| {
                    menu.item(
                        PopupMenuItem::new("New prompt")
                            .on_click(create(&emit, CreateIntent::Prompt)),
                    )
                    .item(
                        PopupMenuItem::new("New context")
                            .on_click(create(&emit, CreateIntent::Context)),
                    )
                    .item(PopupMenuItem::separator())
                });
                menu.item(
                    PopupMenuItem::new("Import file").on_click(create(&emit, CreateIntent::Import)),
                )
            })
            .into_any_element()
    }

    fn retry_library_data(&mut self, cx: &mut Context<Self>) {
        let page_failed = self
            .library_route
            .read(cx)
            .resource_page_failure()
            .is_some();
        self.data_error_banner.retry();
        cx.notify();
        cx.emit(if page_failed {
            ResourceCollectionEvent::RetryResourcePage
        } else {
            ResourceCollectionEvent::Reload
        });
    }

    pub(super) fn render_load_failed(
        kind: LibraryDataErrorKind,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        if kind == LibraryDataErrorKind::Unusable {
            // Trying again can only fail the same way once the Library is unusable.
            return ErrorState::new("resources-unusable", LIBRARY_UNUSABLE, QUIT_AND_REOPEN)
                .into_any_element();
        }
        load_failed(
            "resources-load-error",
            ITEMS_LOAD_FAILED,
            "resources-retry",
            cx.listener(|this, _, _, cx| this.retry_library_data(cx)),
        )
        .into_any_element()
    }

    pub(super) fn render_refresh_status(
        &self,
        retrying: bool,
        copy: RefreshFailureCopy,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        if retrying {
            return div()
                .px(px(PAGE_GUTTER))
                .py_2()
                .child(RefreshStatus::updating("resources-updating", UPDATING))
                .into_any_element();
        }
        let open = self.unreadable_folders_open;
        let entity = cx.entity().downgrade();
        v_flex()
            .px(px(PAGE_GUTTER))
            .py_2()
            .gap_1()
            .child(refresh_failed(
                "resources-refresh-failed",
                copy.message,
                "resources-refresh-retry",
                cx.listener(|this, _, _, cx| this.retry_library_data(cx)),
            ))
            .when(!copy.folders.is_empty(), |this| {
                this.child(
                    disclosure_button(
                        "resources-unreadable-folders-toggle",
                        UNREADABLE_FOLDERS_SHOW,
                        open,
                        cx,
                    )
                    .self_start()
                    .ml_neg_2p5()
                    .on_click(move |_, _, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.unreadable_folders_open = !this.unreadable_folders_open;
                            cx.notify();
                        });
                    }),
                )
                .when(open, |this| {
                    this.child(
                        v_flex()
                            .id("resources-unreadable-folders")
                            .test_support()
                            .role(Role::List)
                            .pl_4()
                            .gap_0p5()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .children(copy.folders.into_iter().enumerate().map(
                                |(index, folder)| {
                                    let folder = SharedString::from(folder);
                                    div()
                                        .id(("resources-unreadable-folder", index))
                                        .test_support()
                                        .role(Role::ListItem)
                                        .aria_label(folder.clone())
                                        .child(folder)
                                },
                            )),
                    )
                })
            })
            .into_any_element()
    }

    /// An empty page whose emptiness comes from where Setup is: Finish setup before it is
    /// confirmed, and New … while no harness is chosen.
    fn render_setup_empty_state(state: SetupEmptyState, cx: &Context<Self>) -> gpui::AnyElement {
        let new_kind = |kind: ResourceKind, role| {
            app_button("empty-add-resource", role)
                .label(new_kind_label(kind))
                .icon(IconName::Plus)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(ResourceCollectionEvent::Create(CreateIntent::Resource(
                        kind,
                    )));
                }))
        };
        let actions = match state {
            SetupEmptyState::FinishSetup { new_kind: kind } => h_flex()
                .gap_2()
                .child(
                    app_button("resource-finish-setup", ButtonRole::Primary)
                        .label(FINISH_SETUP)
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(ShowSetup), cx)),
                )
                .children(kind.map(|kind| new_kind(kind, ButtonRole::Neutral))),
            SetupEmptyState::LibraryOnly { kind } => h_flex()
                .gap_2()
                .child(new_kind(kind, ButtonRole::Primary))
                .children(browse_discover(Some(kind))),
        };
        EmptyState::new("resource-empty-state", state.title(), state.description())
            .action(actions)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_empty_state(
        page_kind: Option<ResourceKind>,
        kind: KindFilter,
        library_is_empty: bool,
        on_project_page: bool,
        other_filters: bool,
        harness: Option<HarnessId>,
        criteria: &NoResultsCriteria,
        stage: SetupStage,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        if let Some(state) = setup_empty_state(stage, page_kind, library_is_empty, on_project_page)
        {
            return Self::render_setup_empty_state(state, cx);
        }
        let (description, clear_label) = criteria.copy(kind);
        // A Project page with nothing of its own: its header already says everything in Resources
        // works there, so the empty state says only where its own files come from.
        if on_project_page && library_is_empty {
            return EmptyState::new(
                "resource-empty-state",
                PROJECT_EMPTY_TITLE,
                PROJECT_EMPTY_DESCRIPTION,
            )
            .into_any_element();
        }
        let nothing_off = *criteria == NoResultsCriteria::NothingOff;
        let title_over_off = match criteria {
            NoResultsCriteria::AllOff(_) => Some(ALL_OFF_TITLE.to_owned()),
            NoResultsCriteria::OffMatches(..) => Some(no_results_title(kind)),
            _ => None,
        };
        let only_off_match = title_over_off.is_some();
        let (empty_title, empty_description) = if let Some(title) = title_over_off {
            (title, description)
        } else {
            match harness {
                Some(harness) => (
                    format!(
                        "Nothing is available in {} yet",
                        runtime::harness_catalog::display_name(harness)
                    ),
                    "Create or update an item in your Library to make it available here."
                        .to_owned(),
                ),
                None if library_is_empty => page_kind.map_or_else(
                    || {
                        (
                            "Your Library is empty".to_owned(),
                            "Create a skill, agent, command, or import an existing file."
                                .to_owned(),
                        )
                    },
                    |kind| {
                        let noun =
                            crate::features::resource_components::kind_label(kind).to_lowercase();
                        (
                            format!("No {noun}s yet"),
                            format!("Create a {noun}, or import an existing file."),
                        )
                    },
                ),
                None => (criteria.title(kind), description),
            }
        };
        let mut actions = h_flex().gap_2();
        if only_off_match {
            actions = actions.child(
                app_button("show-off-resources", ButtonRole::Neutral)
                    .label(SHOW_OFF)
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(ResourceCollectionEvent::OffFilter(true));
                    })),
            );
            if let Some(clear) = criteria.clear_beside_show_off(other_filters) {
                actions = actions.child(
                    app_button("clear-library-filters", ButtonRole::Neutral)
                        .label(clear)
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(ResourceCollectionEvent::ClearFilters);
                        })),
                );
            }
        } else if !library_is_empty {
            actions = actions.child(
                app_button("clear-library-filters", ButtonRole::Neutral)
                    .label(clear_label)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(if nothing_off {
                            ResourceCollectionEvent::OffFilter(false)
                        } else {
                            ResourceCollectionEvent::ClearFilters
                        });
                    })),
            );
        }
        // An empty Library, or a harness with nothing in it, leads to creating something.
        if library_is_empty || (harness.is_some() && !only_off_match) {
            actions = actions.child(Self::render_add_resource_button(
                "empty-add-resource",
                page_kind,
                harness,
                cx,
            ));
        }
        if library_is_empty && !on_project_page {
            actions = actions.children(browse_discover(page_kind));
        }
        EmptyState::new("resource-empty-state", empty_title, empty_description)
            .action(actions)
            .into_any_element()
    }
}

/// Discover's button on the empty Skills page: skills are what it mostly offers.
fn browse_discover(page: Option<ResourceKind>) -> Option<gpui_component::button::Button> {
    (page == Some(ResourceKind::Skill)).then(|| {
        app_button("empty-browse-discover", ButtonRole::Neutral)
            .label(crate::presenters::BROWSE_DISCOVER)
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(crate::actions::ShowDiscover), cx);
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_results_copy_names_only_the_active_criteria() {
        assert_eq!(
            NoResultsCriteria::new(" zzz ", false, false, 0).copy(KindFilter::Skill),
            ("No skills match “zzz”.".to_owned(), "Clear search")
        );
        assert_eq!(
            NoResultsCriteria::new("", true, false, 0).copy(KindFilter::Skill),
            ("No skills match these filters.".to_owned(), "Clear filters")
        );
        assert_eq!(
            NoResultsCriteria::new("zzz", true, false, 0).copy(KindFilter::Skill),
            (
                "No skills match “zzz” with these filters.".to_owned(),
                "Clear search and filters"
            )
        );
        assert_eq!(
            NoResultsCriteria::new("", false, true, 0).copy(KindFilter::Skill),
            (
                "A skill, agent or command you turn off stays here, and no AI harness loads it."
                    .to_owned(),
                SHOW_ON
            )
        );
        assert_eq!(
            NoResultsCriteria::new("zzz", true, false, 2).copy(KindFilter::Skill),
            (
                "No matches for “zzz” are on. 2 are off.".to_owned(),
                SHOW_OFF
            )
        );
        assert_eq!(
            NoResultsCriteria::new("zzz", false, true, 0),
            NoResultsCriteria::SearchAndFilters("zzz".to_owned()),
            "a search with the Off filter names the search"
        );
        assert_eq!(
            NoResultsCriteria::new("", false, false, 1).copy(KindFilter::Skill),
            (
                "1 skill stays in your Library and isn’t delivered to any AI harness.".to_owned(),
                SHOW_OFF
            )
        );
        assert_eq!(
            NoResultsCriteria::new("", false, false, 3).copy(KindFilter::Skill),
            (
                "3 skills stay in your Library and aren’t delivered to any AI harness.".to_owned(),
                SHOW_OFF
            )
        );
        assert_eq!(
            [KindFilter::Agent, KindFilter::Command, KindFilter::All]
                .map(|kind| NoResultsCriteria::new("x", false, false, 0).copy(kind).0),
            [
                "No agents match “x”.",
                "No commands match “x”.",
                "No resources match “x”."
            ]
        );
        assert_eq!(no_results_title(KindFilter::Agent), "No agents found");
        assert_eq!(
            NoResultsCriteria::new("", true, true, 2),
            NoResultsCriteria::Filters,
            "Off filter with another filter that matches nothing is Filters, never AllOff"
        );
    }

    #[test]
    fn only_an_unfiltered_query_represents_an_empty_page() {
        let empty = ResourceListView::default();
        assert!(library_is_genuinely_empty(&empty, false, ""));
        assert!(!library_is_genuinely_empty(&empty, false, "missing"));
        assert!(!library_is_genuinely_empty(&empty, true, ""));

        let loading = ResourceListView {
            loading: true,
            ..ResourceListView::default()
        };
        assert!(!library_is_genuinely_empty(&loading, false, ""));

        let all_off = ResourceListView {
            off_count: 2,
            ..ResourceListView::default()
        };
        assert!(
            !library_is_genuinely_empty(&all_off, false, ""),
            "turning off every resource must not read as an empty Library"
        );
    }
}
