//! Discover's search, as drawn (design spec S7b): the results replace the lists, [`MAX_CARDS`]
//! at a time, under a heading that counts them. All of it is local: nothing typed leaves the Mac.
//!
//! [`MAX_CARDS`]: super::discover_picks::MAX_CARDS
//!
//! - **Cards.** The same card as Popular, which itself opens the result: its tile, name, and who
//!   made it or what it is; its line; a plugin's fit line; then its number and one action:
//!   Install for one skill, a chevron for what stands for several (a collection or a marketplace,
//!   which open their own page), or "Added". Flag pills ("⚑ Lookalike") carry their reason as
//!   the tooltip and accessible description, and are Tab stops. While an install has failed, its
//!   recovery takes the action's place. Matching picks lead, captioned as reviewed; the rest
//!   follow, captioned as not. The arrow keys move between cards; ↑ and ↓ by a row of the grid.
//! - **No matches.** A message in the middle of the page, with Clear search.
//! - **Detail.** The description verbatim and the instructions; at the side Install, where it
//!   goes, the trust note, its facts, and its source. A repository result's Install fetches it
//!   anonymously and shows busy; a failure shows inline with one recovery.

use super::discover_layout::{DetailPage, RowParts, Trust};
use super::discover_picks::{InstructionsState, ResultInstall};
use super::discover_presenters::{
    CHECK_PLUGINS, CLEAR_SEARCH, COULDNT_LOAD_INSTRUCTIONS, INSTRUCTIONS, INSTRUCTIONS_SHORTENED,
    KITLING_PICKS, LOADING_INSTRUCTIONS, NO_MATCHES_HINT, NOT_REVIEWED_BY_KITLING,
    READ_BEFORE_INSTALL, RESULTS, SHOW_ALL, SHOW_PLUGINS, bundle_number, bundle_preview,
    collection_line, detail_facts, entry_kind_line, install_entry_text, install_result_label,
    instructions_link, marketplace_address, no_matches_title, plugin_collection_line, plugin_fit,
    plugin_page, popular_label, popular_title, result_label, results_heading, show_plugins_label,
    sort_number, source_page,
};
use super::discover_search::{
    DiscoverResult, Follows, ResultFilter, ResultKind, follows_repository, pick_in_library,
    popular_number, skill_in_library,
};
use super::discover_view::{
    DISCOVER_RESULTS_CONTEXT, DiscoverView, DiscoverViewEvent, RepositoryInstall, RowText,
    SourceAddress, flag_pills, spinner,
};
use crate::routes::library::add_from_git::{GETTING_FILES, Recovery};
use crate::routes::library::install_sheet_presenters::{KITLING_PICK, RETRY};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resources::resource_presenters::{resource_markdown, resource_text_style};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::empty_state::EmptyState;
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::muted_line;
use domain::trust::visible_text;
use gpui::{AnyElement, Context, Role, SharedString, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Sizable as _, StyledExt as _, h_flex,
    skeleton::Skeleton,
    tab::{Tab, TabBar},
    v_flex,
};
use runtime::discovery::{DirectoryEntry, EntryKind, PopularSort, instructions_url};
use std::rc::Rc;
use std::sync::Arc;

/// What opening a result's card or row does.
type OpenResult = Rc<dyn Fn(&mut DiscoverView, &mut Window, &mut Context<DiscoverView>)>;

/// A result detail's control and source address.
type DetailParts = (AnyElement, Option<SourceAddress>);

/// Whether a repository's Install button leads its detail page as Primary, or is demoted to
/// Neutral when its instructions could not be loaded ("Read its instructions before you install
/// it.").
const fn repository_detail_install_role(instructions: Option<&InstructionsState>) -> ButtonRole {
    match instructions {
        Some(InstructionsState::Failed) => ButtonRole::Neutral,
        _ => ButtonRole::Primary,
    }
}

/// What Install on a repository result asks for.
fn repository_install(result: &DiscoverResult, repository: &DirectoryEntry) -> RepositoryInstall {
    RepositoryInstall {
        key: result.key.clone(),
        source: repository.source.clone(),
        flags: result.flags.clone(),
    }
}

impl DiscoverView {
    /// A card's text: its title, who made it or what it is, the line under them, its number,
    /// and its spoken name. On Popular or in a bundle the number is the one the list sorts by.
    fn row_text(&self, result: &DiscoverResult, cx: &Context<Self>) -> RowText {
        let picks = self.picks.read(cx);
        let sort = picks.sort();
        let in_bundle = picks.bundle().is_some();
        let numbers = !picks.searching();
        match &result.kind {
            ResultKind::Repository(entry) => RowText {
                name: popular_title(entry),
                // A bundle's page already says the repository.
                sub: (!in_bundle).then(|| entry_kind_line(entry)),
                meta: if in_bundle {
                    Some(sort_number(entry, sort))
                } else if numbers {
                    popular_number(result, sort)
                } else {
                    Some(sort_number(entry, PopularSort::MostInstalls))
                },
                line: result.description.clone(),
                label: if numbers {
                    popular_label(entry)
                } else {
                    result_label(&result.name, &result.identity)
                },
            },
            ResultKind::Bundle(bundle) => {
                let sub = collection_line(bundle.members.len());
                let meta = bundle_number(bundle, sort);
                RowText {
                    label: format!("{}, {sub}, {}", result.name, meta.words()),
                    name: result.name.clone(),
                    sub: Some(sub),
                    meta: Some(meta),
                    line: bundle_preview(bundle),
                }
            }
            ResultKind::Pick(_) => RowText {
                name: result.name.clone(),
                sub: Some(KITLING_PICK.to_owned()),
                meta: None,
                line: result.description.clone(),
                label: result_label(&result.name, KITLING_PICK),
            },
            ResultKind::Marketplace(marketplace) => RowText {
                name: result.name.clone(),
                sub: Some(result.identity.clone()),
                meta: None,
                line: plugin_collection_line(marketplace.catalog.plugins.len()),
                label: result_label(&result.name, &result.identity),
            },
            _ => RowText {
                name: result.name.clone(),
                sub: Some(result.identity.clone()),
                meta: None,
                line: result.description.clone(),
                label: result_label(&result.name, &result.identity),
            },
        }
    }

    /// A result's name on its page and its crumb: a repository goes by owner/repository, as on
    /// its card, since "skills" alone says nothing.
    pub(super) fn result_name(result: &DiscoverResult) -> String {
        match &result.kind {
            ResultKind::Repository(repository) => popular_title(repository),
            _ => result.name.clone(),
        }
    }

    /// Whether a repository result stands for several things, so its card opens a page rather
    /// than installing: a marketplace, or a repository of skills.
    fn is_collection(
        &self,
        result: &DiscoverResult,
        repository: &DirectoryEntry,
        cx: &Context<Self>,
    ) -> bool {
        repository.kind == EntryKind::Repository || self.shows_plugins(result, repository, cx)
    }

    /// A card's one action: Install for one skill, the chevron of a card that opens a page of
    /// several (busy while a marketplace is fetched), or "Added".
    fn result_control(&self, id: &str, result: &DiscoverResult, cx: &Context<Self>) -> AnyElement {
        match &result.kind {
            ResultKind::Pick(entry) => self.pick_control(entry, id, ButtonRole::Neutral, cx),
            ResultKind::Plugin(plugin) => plugin
                .marketplace
                .catalog
                .plugin(&plugin.plugin)
                .map_or_else(
                    || div().into_any_element(),
                    |entry| {
                        self.plugin_control(
                            &plugin.marketplace,
                            entry,
                            result.flags.clone(),
                            id,
                            ButtonRole::Neutral,
                            cx,
                        )
                    },
                ),
            ResultKind::Marketplace(_) | ResultKind::Bundle(_) => Self::chevron(cx),
            ResultKind::Member => Self::added(id),
            ResultKind::Repository(entry) => {
                if self.repository_follow(entry, cx) == Follows::Added {
                    Self::added(id)
                } else if self.is_collection(result, entry, cx) {
                    let fetching = matches!(
                        self.picks.read(cx).install(),
                        Some(ResultInstall::Fetching { key, .. }) if *key == result.key
                    );
                    if fetching {
                        spinner(SharedString::from(format!("{id}-fetching")), GETTING_FILES)
                    } else {
                        Self::chevron(cx)
                    }
                } else {
                    self.repository_control(result, entry, id, false, ButtonRole::Neutral, cx)
                }
            }
        }
    }

    /// How the Library already holds this repository.
    fn repository_follow(&self, repository: &DirectoryEntry, cx: &Context<Self>) -> Follows {
        follows_repository(
            self.sources.read(cx).statuses(),
            self.picks.read(cx).catalog(),
            repository,
        )
    }

    /// Whether this repository's action shows plugins to choose from, rather than installing.
    fn shows_plugins(
        &self,
        result: &DiscoverResult,
        repository: &DirectoryEntry,
        cx: &Context<Self>,
    ) -> bool {
        result.is_marketplace() || self.repository_follow(repository, cx) == Follows::Marketplace
    }

    /// What a result's card or row shows besides its text, and what opening it does: a bundle
    /// opens its page, a marketplace its plugins (a listed one is fetched first), anything else
    /// its own page. A failed install says why in place of its line, and its recovery takes the
    /// action's place.
    fn result_parts(
        &self,
        result: &DiscoverResult,
        cx: &Context<Self>,
    ) -> (RowText, RowParts, OpenResult) {
        let id = format!("discover-result-{}", result.key);
        let fit = match &result.kind {
            ResultKind::Plugin(plugin) => plugin
                .marketplace
                .catalog
                .plugin(&plugin.plugin)
                .and_then(|entry| plugin_fit(&plugin.marketplace, entry).line())
                .map(|(line, _)| line),
            _ => None,
        };
        let leading = flag_pills(&id, &result.flags);
        // Once the Library has it, "Added" is the answer, whatever an earlier try said.
        let install = match &result.kind {
            ResultKind::Repository(entry)
                if self.repository_follow(entry, cx) == Follows::Added =>
            {
                None
            }
            ResultKind::Repository(entry) => Some(repository_install(result, entry)),
            _ => None,
        };
        let (below, action) = match install
            .as_ref()
            .and_then(|install| self.install_failure_parts(install, cx))
        {
            Some((status, Some(recovery))) => (Some(status), Some(recovery)),
            Some((status, None)) => (Some(status), Some(self.result_control(&id, result, cx))),
            None => (None, Some(self.result_control(&id, result, cx))),
        };
        let mut text = self.row_text(result, cx);
        if let Some(fit) = &fit {
            text.label = format!("{}, {fit}", text.label);
        }
        let key = result.key.clone();
        let open: OpenResult = match &result.kind {
            ResultKind::Bundle(bundle) => {
                let (bundle, flags) = (Arc::clone(bundle), result.flags.clone());
                Rc::new(move |this, _, cx| {
                    this.picks.update(cx, |picks, cx| {
                        picks.open_bundle(Arc::clone(&bundle), flags.clone(), cx);
                    });
                })
            }
            ResultKind::Marketplace(marketplace) => {
                let (marketplace, flags) = (Arc::clone(marketplace), result.flags.clone());
                Rc::new(move |_, _, cx| {
                    cx.emit(DiscoverViewEvent::OpenMarketplace(
                        Arc::clone(&marketplace),
                        flags.clone(),
                    ));
                })
            }
            ResultKind::Repository(entry)
                if install.is_some() && self.shows_plugins(result, entry, cx) =>
            {
                let install = repository_install(result, entry);
                Rc::new(move |_, _, cx| {
                    cx.emit(DiscoverViewEvent::InstallRepository(Box::new(
                        install.clone(),
                    )));
                })
            }
            _ => Rc::new(move |this, window, cx| this.open_detail(key.clone(), window, cx)),
        };
        (
            text,
            RowParts {
                fit: fit.map(|fit| div().child(fit).into_any_element()),
                leading,
                action,
                below,
            },
            open,
        )
    }

    /// One card of Popular or a search.
    pub(super) fn result_row(&self, result: &DiscoverResult, cx: &Context<Self>) -> AnyElement {
        let (text, parts, open) = self.result_parts(result, cx);
        self.list_row(
            &format!("discover-result-{}", result.key),
            &result.key,
            text,
            parts,
            move |this, window, cx| open(this, window, cx),
            cx,
        )
    }

    /// One row of a collection's list.
    pub(super) fn result_item(
        &self,
        result: &DiscoverResult,
        first: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (text, parts, open) = self.result_parts(result, cx);
        self.list_item(
            &format!("discover-result-{}", result.key),
            &result.key,
            text,
            first,
            parts,
            move |this, window, cx| open(this, window, cx),
            cx,
        )
    }

    /// The search's heading, which counts its results, and the filter by kind at the far side.
    fn results_header(&self, count: usize, cx: &Context<Self>) -> AnyElement {
        let picks = self.picks.read(cx);
        let heading = results_heading(count, picks.query());
        let selected = picks.filter();
        let state = self.picks.clone();
        h_flex()
            .id("discover-results-header")
            .test_support()
            .flex_wrap()
            .gap_3()
            .items_center()
            .justify_between()
            .child(
                div()
                    .id("discover-result-count")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(heading.clone())
                    .child(announce("discover-result-count", heading.clone()))
                    .text_base()
                    .font_semibold()
                    .child(heading),
            )
            .child(
                TabBar::new("discover-filter")
                    .segmented()
                    .small()
                    .when_some(
                        ResultFilter::ALL
                            .iter()
                            .position(|filter| *filter == selected),
                        TabBar::selected_index,
                    )
                    .children(ResultFilter::ALL.map(|filter| Tab::new().label(filter.label())))
                    .on_click(move |index, _, cx| {
                        if let Some(filter) = ResultFilter::ALL.get(*index).copied() {
                            state.update(cx, |picks, cx| picks.select_filter(filter, cx));
                        }
                    }),
            )
            .into_any_element()
    }

    /// The search results in place of the lists, [`MAX_CARDS`] at a time under a heading that
    /// counts them, beside the filter by kind: the matching picks first, then the rest, each
    /// group captioned with whether Kitling reviewed it. With none, a message in the middle of
    /// the page and Clear search; with none of a kind, Show all results.
    pub(super) fn results_content(
        &self,
        results: &[DiscoverResult],
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let limit = self.picks.read(cx).limit().min(results.len());
        let query = self.picks.read(cx).query().to_owned();
        let filter = self.picks.read(cx).filter();
        // While a search is still ranked, an empty list says nothing yet.
        if results.is_empty() {
            if self.ranking() {
                return Vec::new();
            }
            let empty = EmptyState::new(
                "discover-no-matches",
                no_matches_title(filter.noun(), &query),
                NO_MATCHES_HINT,
            );
            if filter == ResultFilter::All {
                return vec![
                    empty
                        .action(
                            app_button("discover-clear-search", ButtonRole::Neutral)
                                .label(CLEAR_SEARCH)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.escape(window, cx)),
                                ),
                        )
                        .into_any_element(),
                ];
            }
            let state = self.picks.clone();
            return vec![
                self.results_header(0, cx),
                empty
                    .pt_16()
                    .action(
                        app_button("discover-show-all", ButtonRole::Neutral)
                            .label(SHOW_ALL)
                            .on_click(move |_, _, cx| {
                                state.update(cx, |picks, cx| {
                                    picks.select_filter(ResultFilter::All, cx);
                                });
                            }),
                    )
                    .into_any_element(),
            ];
        }
        let shown = &results[..limit];
        let picks = shown
            .iter()
            .take_while(|result| matches!(result.kind, ResultKind::Pick(_)))
            .count();
        let group = |id: &'static str, caption: &'static str, rows: &[DiscoverResult]| {
            (!rows.is_empty()).then(|| {
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .id(SharedString::from(format!("{id}-caption")))
                            .test_support()
                            .role(Role::Note)
                            .aria_label(caption)
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().muted_foreground)
                            .child(caption),
                    )
                    .child(
                        self.card_grid(id, rows.iter().map(|result| self.result_row(result, cx))),
                    )
            })
        };
        let mut content = vec![
            v_flex()
                .id("discover-results")
                .key_context(DISCOVER_RESULTS_CONTEXT)
                .role(Role::Group)
                .aria_label(RESULTS)
                .gap_5()
                .child(self.results_header(results.len(), cx))
                .children(group(
                    "discover-result-picks",
                    KITLING_PICKS,
                    &shown[..picks],
                ))
                .children(group(
                    "discover-result-cards",
                    NOT_REVIEWED_BY_KITLING,
                    &shown[picks..],
                ))
                .into_any_element(),
        ];
        content.extend(self.show_more("discover-results-more", limit, results.len() - limit));
        content
    }

    /// A marketplace result's detail parts: Show plugins (Discover scoped to it) and its address.
    fn marketplace_parts(
        result: &DiscoverResult,
        marketplace: &Arc<runtime::sources::Marketplace>,
        cx: &Context<Self>,
    ) -> DetailParts {
        let open = Arc::clone(marketplace);
        let flags = result.flags.clone();
        (
            app_button("discover-detail-open", ButtonRole::Primary)
                .label(SHOW_PLUGINS)
                .accessibility_label(show_plugins_label(&result.name))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(DiscoverViewEvent::OpenMarketplace(
                        Arc::clone(&open),
                        flags.clone(),
                    ));
                }))
                .into_any_element(),
            Some(SourceAddress {
                text: marketplace_address(marketplace),
                page: Some(marketplace.source.url.web_page()),
            }),
        )
    }

    /// A repository result's control, on its card or detail: Install (busy while its repository is
    /// fetched), Show plugins on the detail of a marketplace or one the Library follows a plugin
    /// from, or "Added". A skill whose name a Skill of the Library has shows "In your Library"
    /// on its card, and Open in Library before a neutral Install on its page.
    /// The sheet opens straight from either, and Cancel returns there.
    fn repository_control(
        &self,
        result: &DiscoverResult,
        repository: &DirectoryEntry,
        id: &str,
        detail: bool,
        role: ButtonRole,
        cx: &Context<Self>,
    ) -> AnyElement {
        if self.repository_follow(repository, cx) == Follows::Added {
            let catalog = self.picks.read(cx).catalog();
            return self.in_library(
                id,
                if detail {
                    ButtonRole::Primary
                } else {
                    ButtonRole::Neutral
                },
                |status| {
                    follows_repository(std::slice::from_ref(status), catalog, repository)
                        == Follows::Added
                },
                cx,
            );
        }
        let named = skill_in_library(self.sources.read(cx), repository).cloned();
        if named.is_some() && !detail {
            return Self::in_your_library(id);
        }
        let fetching = matches!(
            self.picks.read(cx).install(),
            Some(ResultInstall::Fetching { key, .. }) if *key == result.key
        );
        let install = repository_install(result, repository);
        let (label, name) = if self.shows_plugins(result, repository, cx) {
            (
                SHOW_PLUGINS.to_owned(),
                show_plugins_label(&popular_title(repository)),
            )
        } else {
            (
                install_entry_text(repository),
                install_result_label(&popular_title(repository)),
            )
        };
        // Open in Library leads a named skill's page and keeps Install's focus.
        let leads = detail && named.is_none();
        if leads {
            self.install_drawn.set(true);
        }
        let button = h_flex()
            .gap(px(8.))
            .items_center()
            .when(fetching, |this| {
                this.child(spinner(
                    SharedString::from(format!("{id}-fetching")),
                    GETTING_FILES,
                ))
            })
            .child(
                app_button(
                    SharedString::from(format!("{id}-install")),
                    if leads { role } else { ButtonRole::Neutral },
                )
                .label(if fetching {
                    GETTING_FILES.to_owned()
                } else {
                    label
                })
                .accessibility_label(if fetching {
                    GETTING_FILES.to_owned()
                } else {
                    name
                })
                .when(leads, |button| button.track_focus(&self.install_focus))
                .loading(fetching)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(DiscoverViewEvent::InstallRepository(Box::new(
                        install.clone(),
                    )));
                })),
            )
            .into_any_element();
        match named {
            Some(resource) => self.named_in_library(id, resource, button, cx),
            None => button,
        }
    }

    /// Why Install on this result failed, inline, with its one recovery beside it.
    pub(super) fn install_failure(
        &self,
        install: &RepositoryInstall,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let (status, recovery) = self.install_failure_parts(install, cx)?;
        Some(
            h_flex()
                .flex_wrap()
                .gap(px(8.))
                .items_center()
                .child(status)
                .children(recovery)
                .into_any_element(),
        )
    }

    /// Why Install on this result failed, as an alert (the person's own Install did not
    /// happen), and its one recovery, if any.
    fn install_failure_parts(
        &self,
        install: &RepositoryInstall,
        cx: &Context<Self>,
    ) -> Option<(AnyElement, Option<AnyElement>)> {
        let Some(ResultInstall::Failed {
            key,
            message,
            recovery,
        }) = self.picks.read(cx).install()
        else {
            return None;
        };
        if *key != install.key {
            return None;
        }
        let retry = install.clone();
        let recovery = recovery.map(|recovery| {
            app_button("discover-install-recovery", ButtonRole::Neutral)
                .label(recovery.label())
                .on_click(cx.listener(move |_, _, _, cx| match recovery {
                    Recovery::Retry => cx.emit(DiscoverViewEvent::InstallRepository(Box::new(
                        retry.clone(),
                    ))),
                    Recovery::InstallTools => {
                        LibrarySessionController::install_command_line_tools(cx);
                    }
                    Recovery::ChangeUrl | Recovery::ChooseFolder | Recovery::ChooseBranch => {
                        cx.emit(DiscoverViewEvent::AddFromGit(Box::new(retry.clone())));
                    }
                }))
                .into_any_element()
        });
        Some((
            muted_line("discover-install-failed", message.clone(), cx)
                .role(Role::Alert)
                .min_w_0()
                .into_any_element(),
            recovery,
        ))
    }

    /// A repository result's detail parts: its control and its address.
    fn repository_parts(
        &self,
        result: &DiscoverResult,
        repository: &DirectoryEntry,
        cx: &Context<Self>,
    ) -> DetailParts {
        let role = repository_detail_install_role(self.picks.read(cx).instructions(&result.key));
        (
            self.repository_control(result, repository, "discover-detail", true, role, cx),
            Some(SourceAddress {
                text: visible_text(&repository.source.url.identity()),
                page: Some(source_page(&repository.source)),
            }),
        )
    }

    /// Asks for the instructions of the result `key`, when it is a skill that has them to read and
    /// they are not already here.
    pub(super) fn read_instructions(&mut self, key: &str, cx: &mut Context<Self>) {
        let results = self.results(cx);
        let Some(entry) = results
            .iter()
            .find(|result| result.key == key)
            .and_then(|result| match &result.kind {
                ResultKind::Repository(entry) => Some(Arc::clone(entry)),
                _ => None,
            })
        else {
            return;
        };
        if instructions_url(&entry).is_some()
            && self
                .picks
                .update(cx, |picks, cx| picks.begin_instructions(key, cx))
        {
            cx.emit(DiscoverViewEvent::ReadInstructions(key.to_owned(), entry));
        }
    }

    /// A skill's instructions in a panel, rendered as the Library renders an installed skill's.
    /// Their links go through [`instructions_link`], since the text is untrusted. Lines while
    /// they load, and one line with Retry if they could not be read. Nothing for what has none.
    fn instructions_section(
        &self,
        key: &str,
        folder: Option<String>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.picks.read(cx).instructions(key)?.clone();
        let theme = cx.theme();
        let body = match state {
            InstructionsState::Loading => v_flex()
                .id("discover-instructions-loading")
                .test_support()
                .role(Role::Status)
                .aria_label(LOADING_INSTRUCTIONS)
                .gap_2()
                .child(Skeleton::new().h(px(12.)).w_full())
                .child(Skeleton::new().h(px(12.)).w_full())
                .child(Skeleton::new().h(px(12.)).w(px(240.)))
                .into_any_element(),
            InstructionsState::Failed => {
                let retry = key.to_owned();
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        muted_line(
                            "discover-instructions-failed",
                            COULDNT_LOAD_INSTRUCTIONS,
                            cx,
                        )
                        .role(Role::Status),
                    )
                    .child(
                        app_button("discover-instructions-retry", ButtonRole::Neutral)
                            .label(RETRY)
                            // Retry goes away when pressed, so focus moves off it first.
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.page_focus.focus(window, cx);
                                this.read_instructions(&retry, cx);
                            })),
                    )
                    .into_any_element()
            }
            InstructionsState::Loaded(read) => v_flex()
                .gap_3()
                .child(
                    div()
                        .id("discover-instructions-text")
                        .test_support()
                        .w_full()
                        .child(
                            resource_markdown(&self.instructions_text, resource_text_style(cx))
                                .on_link_click(move |link, _, _, cx| {
                                    if let Some(page) = folder
                                        .as_deref()
                                        .and_then(|folder| instructions_link(link, folder))
                                    {
                                        cx.open_url(&page);
                                    }
                                }),
                        ),
                )
                .when(read.shortened, |this| {
                    this.child(muted_line(
                        "discover-instructions-shortened",
                        INSTRUCTIONS_SHORTENED,
                        cx,
                    ))
                })
                .into_any_element(),
        };
        Some(
            v_flex()
                .id("discover-instructions")
                .test_support()
                .role(Role::Group)
                .aria_label(INSTRUCTIONS)
                .w_full()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .overflow_hidden()
                .child(
                    div()
                        .id("discover-instructions-label")
                        .role(Role::Heading)
                        .aria_label(INSTRUCTIONS)
                        .px_4()
                        .py_2()
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .text_xs()
                        .font_medium()
                        .text_color(theme.muted_foreground)
                        .child(INSTRUCTIONS),
                )
                .child(div().px_4().py_3().child(body))
                .into_any_element(),
        )
    }

    /// A search result's page: its name and who made it, the description verbatim, its
    /// instructions; at the side its Install (or its state) with flags and where it goes, the
    /// trust note, its facts, and its source.
    pub(super) fn result_detail(
        &self,
        result: &DiscoverResult,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let id = "discover-detail";
        let mut status = Vec::new();
        let mut facts = Vec::new();
        let mut added = false;
        let mut named = false;
        let mut by = (!result.identity.is_empty()).then(|| result.identity.clone());
        let (control, address, trust): (AnyElement, Option<SourceAddress>, Trust) = match &result
            .kind
        {
            ResultKind::Pick(entry) => {
                added = self.sources.read(cx).has_pick(&entry.id);
                named = pick_in_library(self.sources.read(cx), entry).is_some();
                by = Some(visible_text(entry.source.owner()));
                facts = vec![
                    ("Licence", visible_text(&entry.licence)),
                    ("Reviewed", visible_text(&entry.reviewed)),
                ];
                (
                    self.pick_control(entry, id, ButtonRole::Primary, cx),
                    Some(Self::pick_address(entry)),
                    Trust::Reviewed,
                )
            }
            ResultKind::Plugin(plugin) => {
                let Some(entry) = plugin.marketplace.catalog.plugin(&plugin.plugin) else {
                    return Vec::new();
                };
                status.extend(Self::fit_line(&plugin.marketplace, entry, id, cx));
                status.extend(Self::fit_reason(&plugin.marketplace, entry, id, cx));
                (
                    self.plugin_control(
                        &plugin.marketplace,
                        entry,
                        result.flags.clone(),
                        id,
                        ButtonRole::Primary,
                        cx,
                    ),
                    Some(SourceAddress {
                        text: result.identity.clone(),
                        page: Some(plugin_page(&plugin.marketplace, entry)),
                    }),
                    Trust::Unreviewed(CHECK_PLUGINS),
                )
            }
            ResultKind::Marketplace(marketplace) => {
                added = true;
                let (control, address) = Self::marketplace_parts(result, marketplace, cx);
                (control, address, Trust::Unreviewed(CHECK_PLUGINS))
            }
            ResultKind::Member => {
                added = true;
                (
                    Self::added(id),
                    Some(SourceAddress {
                        text: result.identity.clone(),
                        page: None,
                    }),
                    Trust::Unreviewed(READ_BEFORE_INSTALL),
                )
            }
            ResultKind::Repository(repository) => {
                added = self.repository_follow(repository, cx) == Follows::Added;
                named = skill_in_library(self.sources.read(cx), repository).is_some();
                by = Some(visible_text(&repository.owner));
                facts = detail_facts(repository);
                status.extend(self.install_failure(&repository_install(result, repository), cx));
                let (control, address) = self.repository_parts(result, repository, cx);
                (control, address, Trust::Unreviewed(READ_BEFORE_INSTALL))
            }
            // A bundle opens as its own page, never as a detail.
            ResultKind::Bundle(_) => return Vec::new(),
        };
        let control = h_flex()
            .gap(px(8.))
            .items_center()
            .flex_wrap()
            .children(flag_pills(id, &result.flags))
            .child(control)
            .into_any_element();
        let folder = match &result.kind {
            ResultKind::Repository(repository) => Some(source_page(&repository.source)),
            _ => None,
        };
        Self::detail(
            DetailPage {
                name: Self::result_name(result),
                by,
                line: result.description.clone(),
                address,
                control,
                caption: Some(self.install_caption(added, named, cx)),
                trust,
                facts,
                status,
                body: self.instructions_section(&result.key, folder, cx),
            },
            cx,
        )
    }
}

#[cfg(test)]
#[path = "discover_search_view_tests.rs"]
mod tests;
