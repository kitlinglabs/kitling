//! The global search dialog's content: the route's results as a `gpui_component` command
//! palette, whose confirmed row the route reports for the shell to open.

use crate::features::resource_components::resource_kind_icon;
use crate::features::sidebar::{EVALS_ICON_PATH, PROMPTS_ICON_PATH, USAGE_ICON_PATH};
use crate::routes::paged_query_collection::TRY_AGAIN;
use crate::routes::resources::resource_presenters::OFF;
use crate::routes::search::global_search_route::{
    GlobalSearchEntry, GlobalSearchRoute, GlobalSearchRouteEvent, GlobalSearchTarget,
};
use desktop_app::navigation::Route;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::{Tone as StatusTone, announce, badge as status_badge};
use desktop_ui::tokens::SIDEBAR_ROW_HEIGHT;
use domain::resource::ResourceKind;
use gpui::{App, Entity, Role, SharedString, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_base::actions::Confirm;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, WindowExt as _,
    command::{Command, CommandGroup, CommandItem, CommandState},
    h_flex, v_flex,
};

const SEARCH_RESULT_HEIGHT: f32 = SIDEBAR_ROW_HEIGHT + 12.;
const SEARCH_RESULTS_MAX_HEIGHT: f32 = SEARCH_RESULT_HEIGHT * 7.;
// Includes the dialog's 80-point top margin, query field, group heading, footer, gaps, and a
// bottom window inset. Each source error adds a row and gap.
const SEARCH_DIALOG_CHROME_HEIGHT: f32 = 240.;
const SEARCH_SOURCE_ERROR_HEIGHT: f32 = 56.;

/// The mark of a result with no Resource kind: a page's is its sidebar icon.
fn target_icon(target: &GlobalSearchTarget) -> Icon {
    let route = match target {
        GlobalSearchTarget::Settings(page) => return Icon::empty().path(page.icon_path()),
        GlobalSearchTarget::Context(_) => return Icon::new(IconName::FolderOpen),
        GlobalSearchTarget::Prompt(_) | GlobalSearchTarget::LibraryResource(_) => {
            return Icon::new(IconName::File);
        }
        GlobalSearchTarget::Page(route) => route,
    };
    match route {
        Route::Agents => Icon::new(resource_kind_icon(ResourceKind::Agent)),
        Route::Commands => Icon::new(resource_kind_icon(ResourceKind::Command)),
        Route::Instructions => Icon::new(resource_kind_icon(ResourceKind::Instruction)),
        Route::Prompts => Icon::empty().path(PROMPTS_ICON_PATH),
        Route::Contexts => Icon::new(IconName::FolderOpen),
        Route::Discover => Icon::new(IconName::Globe),
        Route::Usage => Icon::empty().path(USAGE_ICON_PATH),
        Route::Evals => Icon::empty().path(EVALS_ICON_PATH),
        Route::Skills | Route::Project | Route::Setup | Route::Settings => {
            Icon::new(resource_kind_icon(ResourceKind::Skill))
        }
    }
}

fn results_height(viewport_height: f32, failed_sources: u8) -> f32 {
    f32::from(failed_sources)
        .mul_add(
            -SEARCH_SOURCE_ERROR_HEIGHT,
            viewport_height - SEARCH_DIALOG_CHROME_HEIGHT,
        )
        .clamp(SEARCH_RESULT_HEIGHT, SEARCH_RESULTS_MAX_HEIGHT)
}

#[derive(Clone, gpui::IntoElement)]
pub struct GlobalSearchView {
    route: Entity<GlobalSearchRoute>,
    command: Entity<CommandState>,
}

impl GlobalSearchView {
    pub const fn new(route: Entity<GlobalSearchRoute>, command: Entity<CommandState>) -> Self {
        Self { route, command }
    }

    fn open_result(&self, index: usize, window: &mut Window, cx: &mut App) {
        let Some(target) = self
            .route
            .read(cx)
            .entry(index)
            .map(|entry| entry.target.clone())
        else {
            return;
        };
        window.close_dialog(cx);
        self.route.update(cx, |_, cx| {
            cx.emit(GlobalSearchRouteEvent::OpenTarget(target));
        });
    }

    pub(crate) fn result_item(entry: &GlobalSearchEntry) -> CommandItem {
        let name = entry.name.clone();
        let detail = entry.detail.clone();
        let kind = entry.kind;
        let off = entry.off;
        // Only an off row shows the badge this names.
        let off_id: Option<SharedString> = off.then(|| match &entry.target {
            GlobalSearchTarget::LibraryResource(id) => format!("global-search-off-{id}").into(),
            GlobalSearchTarget::Prompt(id) => format!("global-search-off-prompt-{id}").into(),
            GlobalSearchTarget::Context(id) => format!("global-search-off-context-{id}").into(),
            GlobalSearchTarget::Page(_) | GlobalSearchTarget::Settings(_) => {
                "global-search-off-page".into()
            }
        });
        let target = entry.target.clone();
        CommandItem::new()
            .label(name.clone())
            .child(move |_, cx| {
                // The palette tints a selected row's text with the accent; as in the Library list,
                // only the kind icon takes it, and the name keeps the foreground.
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_3()
                    .child(
                        div().flex_none().when(off, |icon| icon.opacity(0.6)).child(
                            kind.map_or_else(
                                || target_icon(&target),
                                |kind| Icon::new(resource_kind_icon(kind)),
                            )
                            .size_4(),
                        ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(if off {
                                                cx.theme().muted_foreground
                                            } else {
                                                cx.theme().foreground
                                            })
                                            .child(name.clone()),
                                    )
                                    .when_some(off_id.clone(), |this, off_id| {
                                        this.child(
                                            status_badge(off_id, OFF, StatusTone::Neutral)
                                                .flex_none(),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(detail.clone()),
                            ),
                    )
            })
            // The row is drawn from the entry alone, and the route builds its items once per
            // result change: the palette keeps their measured rows instead of laying out every
            // result on every frame it draws (each keystroke, cursor blink, and spinner frame).
            .stable_child()
    }

    fn source_failures(route: &GlobalSearchRoute) -> [Option<(&'static str, SharedString)>; 3] {
        [
            route
                .resource_failure()
                .cloned()
                .map(|failure| ("global-search-resource-error", failure)),
            route
                .prompt_failure()
                .cloned()
                .map(|failure| ("global-search-prompt-error", failure)),
            route
                .context_failure()
                .cloned()
                .map(|failure| ("global-search-context-error", failure)),
        ]
    }

    fn render_empty(
        message: Option<SharedString>,
        discover: Option<(String, Entity<GlobalSearchRoute>)>,
        cx: &App,
    ) -> impl IntoElement + use<> {
        v_flex()
            .py_6()
            .w_full()
            .gap_3()
            .items_center()
            .child(
                div()
                    .id("global-search-empty")
                    .test_support()
                    .role(Role::Status)
                    .child(announce(
                        "global-search-empty",
                        message.clone().unwrap_or_default(),
                    ))
                    .when_some(
                        message.clone(),
                        gpui::StatefulInteractiveElement::aria_label,
                    )
                    .text_center()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .children(message),
            )
            .children(discover.map(|(query, route)| {
                gpui_component::Sizable::small(app_button(
                    "global-search-discover",
                    ButtonRole::Neutral,
                ))
                .label(format!("Search Discover for ‘{query}’"))
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    let query = query.clone();
                    route.update(cx, |_, cx| {
                        cx.emit(GlobalSearchRouteEvent::SearchDiscover(query));
                    });
                })
            }))
    }

    fn render_source_error(
        id: &'static str,
        failure: &SharedString,
        route: Entity<GlobalSearchRoute>,
        cx: &App,
    ) -> gpui::AnyElement {
        div()
            .id(id)
            .test_support()
            .role(Role::Alert)
            .aria_label(failure.clone())
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_lg()
            .bg(cx.theme().danger.opacity(0.10))
            .text_sm()
            .child(div().flex_1().min_w_0().truncate().child(failure.clone()))
            .child(
                app_button(
                    SharedString::from(format!("retry-{id}")),
                    ButtonRole::Neutral,
                )
                .label(TRY_AGAIN)
                // The Library requests the current query's pages again.
                .on_click(move |_, _, cx| route.update(cx, GlobalSearchRoute::retry)),
            )
            .into_any_element()
    }
}

impl gpui::RenderOnce for GlobalSearchView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let route = self.route.read(cx);
        let command = self.command.clone();
        let query = route.query(cx);
        let searching = route.searching(cx);
        let items = route.items();
        let failures = Self::source_failures(route);
        let has_source_failure = failures.iter().any(Option::is_some);
        let results_height = results_height(
            f32::from(window.viewport_size().height),
            u8::try_from(failures.iter().flatten().count()).unwrap_or(u8::MAX),
        );
        // The palette spins while a typed query is answered and shows its empty slot only
        // once it is not.
        command.update(cx, |state, cx| {
            if state.is_loading() != searching {
                state.set_loading(searching, window, cx);
            }
        });
        let query = query.trim().to_owned();
        let empty_message: Option<SharedString> = if query.is_empty() {
            Some("Start typing to search your Library".into())
        } else if has_source_failure {
            None
        } else {
            Some(format!("No results for ‘{query}’").into())
        };
        let discover =
            (!query.is_empty() && !has_source_failure).then(|| (query.clone(), self.route.clone()));
        let query_route = self.route.clone();
        let footer_route = self.route.clone();
        let confirm_route = self.route.clone();
        let confirm_view = self;

        div()
            .id("global-search-dialog")
            .role(Role::Group)
            .aria_label("Search Library")
            // Enter typed straight after the query, before it has results, would find no row
            // to confirm; the route opens the first result once they arrive instead.
            .capture_action(move |_: &Confirm, _, cx| {
                if confirm_route.update(cx, |route, cx| route.confirm_before_results(cx)) {
                    cx.stop_propagation();
                }
            })
            .child(
                Command::new(&command)
                    .filterable(false)
                    .bordered(false)
                    // The dialog frame is the one surface; the palette does not paint a card
                    // of its own inside it.
                    .bg(gpui::transparent_black())
                    .placeholder("Search Library")
                    .max_h(px(results_height))
                    .group(
                        CommandGroup::new()
                            .label(if query.is_empty() {
                                "Your Library"
                            } else {
                                "Results"
                            })
                            .items(items.iter().cloned()),
                    )
                    .on_query(move |_, _, cx| {
                        query_route.update(cx, GlobalSearchRoute::query_changed);
                    })
                    .on_confirm(move |index, window, cx| {
                        confirm_view.open_result(index.row, window, cx);
                    })
                    .empty(move |_, _, cx| {
                        Self::render_empty(empty_message.clone(), discover.clone(), cx)
                    })
                    .footer(move |_, _, cx| {
                        v_flex()
                            .when(has_source_failure, |this| {
                                this.gap_2()
                                    .px_2()
                                    .pb_2()
                                    .children(failures.iter().flatten().map(|(id, failure)| {
                                        Self::render_source_error(
                                            id,
                                            failure,
                                            footer_route.clone(),
                                            cx,
                                        )
                                    }))
                            })
                            .child(
                                // Full-width divider; the hint lines up with the query field.
                                div()
                                    .border_t_1()
                                    .border_color(cx.theme().border)
                                    .px_3()
                                    .py_2()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("↑↓ to navigate, ↵ to open, Esc to clear, then close"),
                            )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_results_fit_short_windows_with_independent_source_errors() {
        for failed_sources in 0..=2 {
            let height = results_height(560., failed_sources);
            assert!(height >= SEARCH_RESULT_HEIGHT * 3.);
            assert!(
                f32::from(failed_sources).mul_add(
                    SEARCH_SOURCE_ERROR_HEIGHT,
                    height + SEARCH_DIALOG_CHROME_HEIGHT
                ) <= 560.
            );
        }
        assert!((results_height(900., 2) - SEARCH_RESULTS_MAX_HEIGHT).abs() < f32::EPSILON);
    }
}
