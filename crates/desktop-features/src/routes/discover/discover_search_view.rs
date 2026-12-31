//! Discover's search results, drawn in place of the lists, and a result's detail page.

use super::discover_layout::{DetailPage, RowParts, Trust};
use super::discover_picks::{InstructionsState, ResultInstall};
use super::discover_presenters::{
    CHECK_BEFORE_INSTALL_ALL, CHECK_PLUGINS, CLEAR_SEARCH, COULDNT_LOAD_INSTRUCTIONS,
    COULDNT_LOAD_SKILLS, INSTRUCTIONS, INSTRUCTIONS_SHORTENED, KITLING_PICKS, LOADING_INSTRUCTIONS,
    NAME_IN_LIBRARY, NO_MATCHES_HINT, NOT_REVIEWED_BY_KITLING, READ_BEFORE_INSTALL, RESULTS,
    SHOW_ALL, SHOW_PLUGINS, SKILLS_INSIDE, bundle_number, collection_line, detail_facts,
    entry_kind_line, install_entry_text, install_result_label, instructions_link,
    marketplace_address, no_matches_title, plugin_collection_line, plugin_fit, plugin_kind,
    plugin_page, popular_label, popular_title, result_label, results_heading, show_plugins_label,
    sort_number, source_page, whole_description,
};
use super::discover_search::{
    DiscoverResult, Follows, ResultFilter, ResultKind, follows_repository, pick_in_library,
    popular_number, skill_in_library,
};
use super::discover_view::{
    DISCOVER_RESULTS_CONTEXT, DiscoverView, DiscoverViewEvent, RepositoryInstall, RowText,
    SourceAddress, flag_pills, spinner,
};
use crate::routes::discover::install::install_sheet_presenters::{KITLING_PICK, RETRY};
use crate::routes::discover::sources::add_from_git::{GETTING_FILES, Recovery};
use crate::routes::resources::resource_presenters::{resource_markdown, resource_text_style};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::empty_state::EmptyState;
use desktop_ui::primitives::hidden_heading::hidden_heading;
use desktop_ui::primitives::status::announce;
use desktop_ui::primitives::status::{Tone, muted_line, status_line};
use domain::trust::visible_text;
use engine::marketplace::CatalogPlugin;
use gpui::{AnyElement, Context, Role, SharedString, Window, div, prelude::*, px};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, StyledExt as _, h_flex,
    skeleton::Skeleton,
    tab::{Tab, TabBar},
    v_flex,
};
use runtime::discovery::{DirectoryEntry, EntryKind, PopularSort, contents_url, instructions_url};
use runtime::sources::Marketplace;
use std::rc::Rc;
use std::sync::Arc;

type OpenResult = Rc<dyn Fn(&mut DiscoverView, &mut Window, &mut Context<DiscoverView>)>;

type DetailParts = (AnyElement, Option<SourceAddress>);

/// What heads the panel under a result, and the page its links start from: a skill's own
/// instructions, or a repository's skills.
fn contents_heading(kind: &ResultKind) -> (&'static str, Option<String>) {
    match kind {
        ResultKind::Repository(repository) => (
            if repository.kind == EntryKind::Skill {
                INSTRUCTIONS
            } else {
                SKILLS_INSIDE
            },
            Some(source_page(&repository.source)),
        ),
        _ => (INSTRUCTIONS, None),
    }
}

const fn repository_trust(kind: EntryKind) -> Trust {
    match kind {
        EntryKind::Skill => Trust::Unreviewed(READ_BEFORE_INSTALL),
        EntryKind::Marketplace | EntryKind::Repository => {
            Trust::Unreviewed(CHECK_BEFORE_INSTALL_ALL)
        }
    }
}

const fn repository_detail_install_role(instructions: Option<&InstructionsState>) -> ButtonRole {
    match instructions {
        Some(InstructionsState::Failed) => ButtonRole::Neutral,
        _ => ButtonRole::Primary,
    }
}

fn repository_install(result: &DiscoverResult, repository: &DirectoryEntry) -> RepositoryInstall {
    RepositoryInstall {
        key: result.key.clone(),
        source: repository.source.clone(),
        flags: result.flags.clone(),
    }
}

impl DiscoverView {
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
                    line: String::new(),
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

    pub(super) fn result_name(result: &DiscoverResult) -> String {
        match &result.kind {
            ResultKind::Repository(repository) => popular_title(repository),
            _ => result.name.clone(),
        }
    }

    fn is_collection_with_follow(
        result: &DiscoverResult,
        repository: &DirectoryEntry,
        follow: Follows,
    ) -> bool {
        repository.kind == EntryKind::Repository || Self::shows_plugins_with_follow(result, follow)
    }

    fn result_control(
        &self,
        id: &str,
        result: &DiscoverResult,
        repository_follow: Option<Follows>,
        cx: &Context<Self>,
    ) -> AnyElement {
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
                let follow = repository_follow.unwrap_or_else(|| self.repository_follow(entry, cx));
                if follow == Follows::Added {
                    Self::added(id)
                } else if Self::is_collection_with_follow(result, entry, follow) {
                    if self.installing(&result.key, cx) {
                        spinner(SharedString::from(format!("{id}-fetching")), GETTING_FILES)
                    } else {
                        Self::chevron(cx)
                    }
                } else {
                    self.repository_control(result, entry, follow, id, None, cx)
                }
            }
        }
    }

    fn repository_follow(&self, repository: &DirectoryEntry, cx: &Context<Self>) -> Follows {
        follows_repository(
            self.sources.read(cx).statuses(),
            self.picks.read(cx).catalog(),
            repository,
        )
    }

    fn shows_plugins_with_follow(result: &DiscoverResult, follow: Follows) -> bool {
        result.is_marketplace() || follow == Follows::Marketplace
    }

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
        let repo_follow = match &result.kind {
            ResultKind::Repository(entry) => Some(self.repository_follow(entry, cx)),
            _ => None,
        };
        // Once the Library has it, "Added" is the answer, whatever an earlier try said.
        let install = match (&result.kind, repo_follow) {
            (ResultKind::Repository(_), Some(Follows::Added)) => None,
            (ResultKind::Repository(entry), _) => Some(repository_install(result, entry)),
            _ => None,
        };
        let (below, action) = match install
            .as_ref()
            .and_then(|install| self.install_failure_parts(install, cx))
        {
            Some((status, Some(recovery))) => (Some(status), Some(recovery)),
            Some((status, None)) => (
                Some(status),
                Some(self.result_control(&id, result, repo_follow, cx)),
            ),
            None => (
                None,
                Some(self.result_control(&id, result, repo_follow, cx)),
            ),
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
                if install.is_some()
                    && repo_follow
                        .is_some_and(|follow| Self::shows_plugins_with_follow(result, follow)) =>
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

    pub(super) fn results_content(
        &self,
        results: &[DiscoverResult],
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let limit = self.picks.read(cx).limit().min(results.len());
        let query = self.picks.read(cx).query().to_owned();
        let filter = self.picks.read(cx).filter();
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
                    .child(Self::row_list(
                        id,
                        rows.iter()
                            .enumerate()
                            .map(|(index, result)| self.result_item(result, index == 0, cx)),
                    ))
            })
        };
        let mut content = vec![
            v_flex()
                .id("discover-results")
                .key_context(DISCOVER_RESULTS_CONTEXT)
                .role(Role::Group)
                .aria_label(RESULTS)
                .gap_3()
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

    /// `detail` is how much the button leads on the entry's own page; `None` in a list.
    fn repository_control(
        &self,
        result: &DiscoverResult,
        repository: &DirectoryEntry,
        follow: Follows,
        id: &str,
        detail: Option<ButtonRole>,
        cx: &Context<Self>,
    ) -> AnyElement {
        if follow == Follows::Added {
            let catalog = self.picks.read(cx).catalog();
            return self.in_library(
                id,
                if detail.is_some() {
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
        if named.is_some() && detail.is_none() {
            return Self::in_your_library(id);
        }
        let fetching = self.installing(&result.key, cx);
        let install = repository_install(result, repository);
        let (label, name) = if Self::shows_plugins_with_follow(result, follow) {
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
        let leads = detail.filter(|_| named.is_none());
        let install_leads = leads.is_some();
        if install_leads {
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
                if detail.is_some() {
                    app_button(
                        SharedString::from(format!("{id}-install")),
                        leads.unwrap_or(ButtonRole::Neutral),
                    )
                } else {
                    Self::install_button(format!("{id}-install"), ButtonRole::Neutral, cx)
                }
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
                .when(install_leads, |button| {
                    button.track_focus(&self.install_focus)
                })
                .loading(fetching)
                .disabled(self.another_installs(&result.key, cx))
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
                        crate::routes::discover::sources::sources_controller::DiscoverFlow::install_command_line_tools(cx);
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

    fn repository_parts(
        &self,
        result: &DiscoverResult,
        repository: &DirectoryEntry,
        follow: Follows,
        cx: &Context<Self>,
    ) -> DetailParts {
        let role = repository_detail_install_role(self.picks.read(cx).instructions(&result.key));
        (
            self.repository_control(
                result,
                repository,
                follow,
                "discover-detail",
                Some(role),
                cx,
            ),
            Some(SourceAddress {
                text: visible_text(&repository.source.url.identity()),
                page: Some(source_page(&repository.source)),
            }),
        )
    }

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
        if (instructions_url(&entry).is_some() || contents_url(&entry).is_some())
            && self
                .picks
                .update(cx, |picks, cx| picks.begin_instructions(key, cx))
        {
            cx.emit(DiscoverViewEvent::ReadInstructions(key.to_owned(), entry));
        }
    }

    /// A skill's instructions, rendered as the Library renders an installed skill's.
    /// Their links go through [`instructions_link`], since the text is untrusted. Lines while
    /// they load, and one line with Retry if they could not be read. Nothing for what has none.
    fn instructions_section(
        &self,
        key: &str,
        title: &'static str,
        folder: Option<String>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.picks.read(cx).instructions(key)?.clone();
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
                    .child(status_line(
                        "discover-instructions-failed",
                        if title == SKILLS_INSIDE {
                            COULDNT_LOAD_SKILLS
                        } else {
                            COULDNT_LOAD_INSTRUCTIONS
                        },
                        Tone::Warning,
                        IconName::TriangleAlert,
                        cx,
                    ))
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
                .aria_label(title)
                .w_full()
                .gap_3()
                // Instructions speak for themselves; what a repository holds is named.
                .child(if title == SKILLS_INSIDE {
                    Self::section_heading("discover-instructions-label", title)
                } else {
                    hidden_heading("discover-instructions-label", title, 2).into_any_element()
                })
                .child(body)
                .into_any_element(),
        )
    }

    /// The advice to read a plugin first, until it is installed.
    pub(super) fn plugin_trust(
        &self,
        marketplace: &Marketplace,
        plugin: &CatalogPlugin,
        cx: &Context<Self>,
    ) -> Option<Trust> {
        let installed = plugin_kind(marketplace, plugin)
            .is_some_and(|kind| self.sources.read(cx).has_plugin(&kind));
        (!installed).then_some(Trust::Unreviewed(CHECK_PLUGINS))
    }

    fn detail_description(&self, result: &DiscoverResult, cx: &Context<Self>) -> String {
        let read = match self.picks.read(cx).instructions(&result.key) {
            Some(InstructionsState::Loaded(read)) => read.description.as_deref(),
            _ => None,
        };
        whole_description(&result.description, read).to_owned()
    }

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
        let (control, address, trust): (AnyElement, Option<SourceAddress>, Option<Trust>) =
            match &result.kind {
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
                        Some(Trust::Reviewed),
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
                        self.plugin_trust(&plugin.marketplace, entry, cx),
                    )
                }
                ResultKind::Marketplace(marketplace) => {
                    added = true;
                    let (control, address) = Self::marketplace_parts(result, marketplace, cx);
                    (control, address, Some(Trust::Unreviewed(CHECK_PLUGINS)))
                }
                ResultKind::Member => {
                    added = true;
                    (
                        Self::added(id),
                        Some(SourceAddress {
                            text: result.identity.clone(),
                            page: None,
                        }),
                        None,
                    )
                }
                ResultKind::Repository(repository) => {
                    let follow = self.repository_follow(repository, cx);
                    added = follow == Follows::Added;
                    named = skill_in_library(self.sources.read(cx), repository).is_some();
                    by = Some(visible_text(&repository.owner));
                    facts = detail_facts(repository);
                    status
                        .extend(self.install_failure(&repository_install(result, repository), cx));
                    let (control, address) = self.repository_parts(result, repository, follow, cx);
                    (
                        control,
                        address,
                        (!added).then(|| repository_trust(repository.kind)),
                    )
                }
                ResultKind::Bundle(_) => return Vec::new(),
            };
        let control = h_flex()
            .gap(px(8.))
            .items_center()
            .flex_wrap()
            .children(flag_pills(id, &result.flags))
            .child(control)
            .into_any_element();
        let (title, folder) = contents_heading(&result.kind);
        Self::detail(
            DetailPage {
                name: Self::result_name(result),
                by,
                line: self.detail_description(result, cx),
                address,
                control,
                caption: (named && !added).then_some(NAME_IN_LIBRARY),
                trust,
                facts,
                status,
                body: self.instructions_section(&result.key, title, folder, cx),
            },
            cx,
        )
    }
}

#[cfg(test)]
#[path = "discover_search_view_tests.rs"]
mod tests;
