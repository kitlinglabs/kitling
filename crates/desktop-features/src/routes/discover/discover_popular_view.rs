//! Popular (design spec S7c): the Kitling directory, one card per repository, ordered by one public
//! number at a time, under the picks on the same page. It shares the search's results, so its
//! cards' focus, ↑/↓, Show more, and detail are the search's; only the heading above them, and a
//! bundle's own page, are its own.

use super::discover_layout::{TileSize, Trust};
use super::discover_picks::{POPULAR_ROWS, ResultInstall};
use super::discover_presenters::{
    CHECK_BEFORE_INSTALL_ALL, NOT_REVIEWED_BY_KITLING, POPULAR, POPULAR_SORTS, SORT, SORT_TIP,
    bundle_number, bundle_preview, collection_line, install_all_count, show_more_page_label,
    skills_heading, sort_label,
};
use super::discover_search::DiscoverResult;
use super::discover_view::{
    DISCOVER_RESULTS_CONTEXT, DiscoverView, DiscoverViewEvent, RepositoryInstall, bundle_install,
    flag_pills,
};
use crate::routes::library::add_from_git::GETTING_FILES;
use crate::routes::library::library_collection_view::toolbar::resource_filter_button;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::muted_line;
use domain::trust::visible_text;
use gpui::{AnyElement, Context, Role, SharedString, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    IconName, StyledExt as _, h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use runtime::discovery::Bundle;
use std::sync::Arc;

impl DiscoverView {
    /// A section's name over its rows.
    pub(super) fn section_heading(text: &'static str) -> AnyElement {
        div()
            .id(SharedString::from(text))
            .test_support()
            .role(Role::Heading)
            .aria_label(text)
            .text_base()
            .font_semibold()
            .child(text)
            .into_any_element()
    }

    /// A section's name that is counted, "37 skills", over its rows.
    pub(super) fn section_heading_text(id: &'static str, text: String) -> AnyElement {
        div()
            .id(id)
            .test_support()
            .role(Role::Heading)
            .aria_label(text.clone())
            .text_base()
            .font_semibold()
            .child(text)
            .into_any_element()
    }

    /// The menu that orders Popular, the Library's sort control, named for what it is set to.
    pub(super) fn sort_menu(&self, cx: &Context<Self>) -> AnyElement {
        let selected = self.picks.read(cx).sort();
        let state = self.picks.clone();
        resource_filter_button("discover-sort", sort_label(selected), cx)
            .icon(IconName::ChevronsUpDown)
            .tooltip(SORT_TIP)
            .accessibility_label(format!("{SORT}: {}", sort_label(selected)))
            .dropdown_menu(move |menu, _, _| {
                POPULAR_SORTS.iter().copied().fold(menu, |menu, sort| {
                    let state = state.clone();
                    menu.item(
                        PopupMenuItem::new(sort_label(sort))
                            .checked(sort == selected)
                            .on_click(move |_, _, cx| {
                                state.update(cx, |picks, cx| picks.select_sort(sort, cx));
                            }),
                    )
                })
            })
            .into_any_element()
    }

    /// Popular's name, with a caption under it saying nothing here was reviewed, and the sort at
    /// the far side: it orders only Popular.
    fn popular_heading(&self, cx: &Context<Self>) -> AnyElement {
        Self::section_header(
            "discover-sort-row",
            POPULAR,
            ("discover-popular-caveat", NOT_REVIEWED_BY_KITLING),
            vec![self.sort_menu(cx)],
            cx,
        )
    }

    /// The rows shown of `results`, with their group's name for `VoiceOver`.
    fn result_rows(
        &self,
        results: &[DiscoverResult],
        label: &'static str,
        cx: &Context<Self>,
    ) -> AnyElement {
        self.card_grid(
            "discover-popular",
            results.iter().map(|result| self.result_row(result, cx)),
        )
        .key_context(DISCOVER_RESULTS_CONTEXT)
        .role(Role::Group)
        .aria_label(label)
        .into_any_element()
    }

    /// The Discover page with a directory: its one sentence, the picks and what a harness already
    /// has, then Popular, [`POPULAR_ROWS`] cards at a time.
    pub(super) fn popular_content(
        &self,
        results: &[DiscoverResult],
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let limit = self.picks.read(cx).limit().min(results.len());
        let more = results.len() - limit;
        let mut content = self.landing(cx);
        content.push(
            v_flex()
                .gap_3()
                .child(self.popular_heading(cx))
                .child(self.result_rows(&results[..limit], POPULAR, cx))
                .children(self.show_more_page(
                    "discover-popular-more",
                    limit,
                    more,
                    show_more_page_label(more, POPULAR_ROWS),
                ))
                .into_any_element(),
        );
        content
    }

    /// Install all: everything the repository holds, shown in the sheet. Busy while it is fetched.
    pub(super) fn install_all(
        &self,
        id: SharedString,
        install: &RepositoryInstall,
        label: String,
        cx: &Context<Self>,
    ) -> AnyElement {
        let fetching = matches!(
            self.picks.read(cx).install(),
            Some(ResultInstall::Fetching { key, .. }) if *key == install.key
        );
        let install = install.clone();
        app_button(id, ButtonRole::Primary)
            .label(if fetching {
                GETTING_FILES.to_owned()
            } else {
                label
            })
            .loading(fetching)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(DiscoverViewEvent::InstallRepository(Box::new(
                    install.clone(),
                )));
            }))
            .into_any_element()
    }

    /// A bundle's page: its tile and repository, what it is and its best skill's number, the
    /// skills it holds by name; its source link and Install all at the far side; the trust note;
    /// then its skills in a list.
    pub(super) fn bundle_content(
        &self,
        bundle: &Arc<Bundle>,
        results: &[DiscoverResult],
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let picks = self.picks.read(cx);
        let limit = picks.limit().min(results.len());
        let more = results.len() - limit;
        let flags = picks.bundle_flags().to_vec();
        let sort = picks.sort();
        let install = bundle_install(bundle, &flags);
        let identity = visible_text(&bundle.identity());
        let skills = bundle.members.len();
        let mut content = vec![
            h_flex()
                .id("discover-bundle-header")
                .flex_wrap()
                .gap(px(14.))
                .items_start()
                .child(Self::tile(&identity, TileSize::Page, cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(160.))
                        .gap(px(4.))
                        .child(Self::heading(identity.clone()))
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(muted_line(
                                    "discover-bundle-collection",
                                    collection_line(skills),
                                    cx,
                                ))
                                .child(Self::stat(&bundle_number(bundle, sort), cx)),
                        )
                        .child(div().pt_1().text_sm().child(bundle_preview(bundle))),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .children(flag_pills("discover-bundle", &flags))
                        .child(Self::source_link(
                            "discover-bundle-address",
                            &bundle.source.url.identity(),
                            bundle.source.url.web_page(),
                            cx,
                        ))
                        .child(self.install_all(
                            "discover-bundle-install".into(),
                            &install,
                            install_all_count(skills),
                            cx,
                        )),
                )
                .into_any_element(),
        ];
        content.extend(self.install_failure(&install, cx));
        content.push(Self::trust_note(
            &Trust::Unreviewed(CHECK_BEFORE_INSTALL_ALL),
            cx,
        ));
        content.push(
            v_flex()
                .gap(px(12.))
                .child(Self::section_heading_text(
                    "discover-bundle-heading",
                    skills_heading(skills),
                ))
                .child(
                    Self::row_list(
                        "discover-popular",
                        results[..limit]
                            .iter()
                            .enumerate()
                            .map(|(index, result)| self.result_item(result, index == 0, cx)),
                        cx,
                    )
                    .key_context(DISCOVER_RESULTS_CONTEXT)
                    .role(Role::Group)
                    .aria_label(POPULAR),
                )
                .into_any_element(),
        );
        content.extend(self.show_more_page(
            "discover-bundle-more",
            limit,
            more,
            show_more_page_label(more, POPULAR_ROWS),
        ));
        content
    }
}

#[cfg(test)]
#[path = "discover_popular_view_tests.rs"]
mod tests;
