//! The Discover page's state: the Kitling picks by category, the last refresh, and the [`Scope`].
//!
//! Which picks the Library has comes from the window's sources
//! ([`crate::routes::discover::sources::sources_state::SourcesState`]). A failed refresh never
//! blanks the page: the saved or bundled picks stay. Search is local: nothing typed leaves the
//! Mac.

use super::discover_search::{ResultFilter, directory_result_key, known_owners, owner_flags};
use crate::routes::discover::sources::add_from_git::Recovery;
use desktop_app::catalog::RefreshFailure;
use desktop_ui::primitives::copy::CopiedFeedback;
use domain::catalog::{Catalog, CatalogCategory, CatalogEntry};
use domain::discover_link::DiscoverLink;
use domain::harness::HarnessId;
use engine::marketplace::{CatalogFlag, CatalogPlugin};
use engine::upstream::UpstreamSourceStatus;
use gpui::{Context, EventEmitter};
use runtime::discovery::{
    Bundle, DirectoryEntry, Instructions, LinkedEntry, PopularSort, linked_entry,
};
use runtime::sources::Marketplace;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) fn merged_flags(first: &[CatalogFlag], then: &[CatalogFlag]) -> Vec<CatalogFlag> {
    let mut flags = first.to_vec();
    for flag in then {
        if !flags.contains(flag) {
            flags.push(flag.clone());
        }
    }
    flags
}

pub(crate) const MAX_SEEN_MARKETPLACES: usize = 16;

pub(crate) const MAX_CARDS: usize = 12;

pub(crate) const POPULAR_ROWS: usize = 21;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Pending {
    pub(crate) spinner: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PicksRefresh {
    #[default]
    Idle,
    Refreshing(Pending),
    Offline,
    Failed,
}

#[derive(Clone, Debug, Default)]
enum Scope {
    #[default]
    Picks,
    /// A marketplace's plugins, `limit` of them as cards; Escape returns to the search `back` (the
    /// words that opened it), else to the picks.
    Marketplace {
        marketplace: Arc<Marketplace>,
        flags: Vec<CatalogFlag>,
        limit: usize,
        back: Option<String>,
    },
    Search {
        query: String,
        limit: usize,
    },
    Bundle {
        bundle: Arc<Bundle>,
        flags: Vec<CatalogFlag>,
        limit: usize,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DiscoverLocation {
    scope: LocationScope,
    detail: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum LocationScope {
    #[default]
    Lists,
    Search(String),
    Marketplace {
        marketplace: Arc<Marketplace>,
        flags: Vec<CatalogFlag>,
        back: Option<String>,
    },
    Bundle {
        bundle: Arc<Bundle>,
        flags: Vec<CatalogFlag>,
    },
}

impl DiscoverLocation {
    pub(crate) const fn lists() -> Self {
        Self {
            scope: LocationScope::Lists,
            detail: None,
        }
    }

    /// Whether moving between the two is a step in history. Typing in the search field stays on
    /// one page, so a search doesn't add a step per keystroke.
    pub(crate) fn same_page(&self, other: &Self) -> bool {
        self.detail == other.detail
            && match (&self.scope, &other.scope) {
                (
                    LocationScope::Lists | LocationScope::Search(_),
                    LocationScope::Lists | LocationScope::Search(_),
                ) => self.detail.is_none() || self.scope == other.scope,
                // Its plugins change order in place, once those that are new are known.
                (
                    LocationScope::Marketplace {
                        marketplace: left,
                        flags: left_flags,
                        back: left_back,
                    },
                    LocationScope::Marketplace {
                        marketplace: right,
                        flags: right_flags,
                        back: right_back,
                    },
                ) => {
                    left.source == right.source
                        && left.commit == right.commit
                        && left_flags == right_flags
                        && left_back == right_back
                }
                (left, right) => left == right,
            }
    }
}

/// Where keyboard focus goes on the next render (once), so it never stays on a control that is
/// no longer drawn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DiscoverFocus {
    Marketplace,
    Picks,
    Item(usize),
    Pick(usize),
    /// The search field (Escape left the search).
    Search,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Selected<'a> {
    Pick(&'a CatalogEntry),
    Plugin(&'a Arc<Marketplace>, &'a CatalogPlugin),
}

#[derive(Clone, Debug)]
pub(crate) struct ResultFetch(Arc<AtomicBool>);

impl ResultFetch {
    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

impl PartialEq for ResultFetch {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ResultFetch {}

pub(crate) fn pick_install_key(id: &str) -> String {
    format!("pick:{id}")
}

pub(crate) fn plugin_install_key(name: &str) -> String {
    format!("plugin:{name}")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResultInstall {
    Fetching {
        key: String,
        fetch: ResultFetch,
    },
    Failed {
        key: String,
        message: String,
        recovery: Option<Recovery>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum InstructionsState {
    Loading,
    Loaded(Arc<Instructions>),
    Failed,
}

const MAX_INSTRUCTIONS_KEPT: usize = 64;

#[derive(Default)]
pub(crate) struct DiscoverPicks {
    catalog: Option<Arc<Catalog>>,
    refresh: PicksRefresh,
    instructions: HashMap<String, InstructionsState>,
    category: CatalogCategory,
    extra_picks: usize,
    scope: Scope,
    selected: Option<String>,
    focus: Option<DiscoverFocus>,
    started: bool,
    directory: Vec<Arc<DirectoryEntry>>,
    sort: PopularSort,
    extra_popular: usize,
    harnesses: Vec<HarnessId>,
    /// The command whose Copy command button confirms the copy.
    copied: CopiedFeedback<String>,
    seen_marketplaces: Vec<Arc<Marketplace>>,
    followed_marketplaces: Vec<Arc<Marketplace>>,
    followed_read: bool,
    install: Option<ResultInstall>,
    follow: FollowState,
    filter: ResultFilter,
    results_revision: u64,
    pending_link: Option<PendingLink>,
}

struct PendingLink {
    link: DiscoverLink,
    sources: Vec<UpstreamSourceStatus>,
}

pub(crate) struct DiscoverLinkMissed;

impl EventEmitter<DiscoverLinkMissed> for DiscoverPicks {}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum FollowState {
    #[default]
    Unknown,
    Reading(String),
    /// Not read again until the marketplace is opened again.
    Failed(String),
    Known(MarketplaceFollow),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MarketplaceFollow {
    pub(crate) key: String,
    pub(crate) following: bool,
    pub(crate) new_plugins: std::collections::BTreeSet<String>,
    pub(crate) saving: bool,
}

impl DiscoverPicks {
    pub(crate) fn begin_follow_read(&mut self) -> Option<Arc<Marketplace>> {
        let marketplace = self.marketplace()?;
        let key = engine::marketplace_follow::marketplace_key(&marketplace.source);
        match &self.follow {
            FollowState::Reading(read) | FollowState::Failed(read) if *read == key => None,
            FollowState::Known(known) if known.key == key => None,
            _ => {
                let marketplace = Arc::clone(marketplace);
                self.follow = FollowState::Reading(key);
                Some(marketplace)
            }
        }
    }

    /// Takes the answer to a read still waited for; returns whether it was. Another marketplace
    /// may have been opened since.
    pub(crate) fn set_follow(&mut self, follow: MarketplaceFollow, cx: &mut Context<Self>) -> bool {
        if !matches!(&self.follow, FollowState::Reading(read) if *read == follow.key) {
            return false;
        }
        if !follow.new_plugins.is_empty()
            && let Scope::Marketplace { marketplace, .. } = &mut self.scope
            && engine::marketplace_follow::marketplace_key(&marketplace.source) == follow.key
        {
            let mut reordered = (**marketplace).clone();
            reordered
                .catalog
                .plugins
                .sort_by_key(|plugin| !follow.new_plugins.contains(plugin.name.as_str()));
            *marketplace = Arc::new(reordered);
            self.results_changed();
        }
        self.follow = FollowState::Known(follow);
        cx.notify();
        true
    }

    /// The read of `key` failed: it can begin again when `retry` is set.
    pub(crate) fn follow_failed(&mut self, key: &str, retry: bool) {
        if matches!(&self.follow, FollowState::Reading(read) if read == key) {
            self.follow = if retry {
                FollowState::Unknown
            } else {
                FollowState::Failed(key.to_owned())
            };
        }
    }

    pub(crate) fn follow(&self) -> Option<&MarketplaceFollow> {
        let marketplace = self.marketplace()?;
        match &self.follow {
            FollowState::Known(known)
                if known.key
                    == engine::marketplace_follow::marketplace_key(&marketplace.source) =>
            {
                Some(known)
            }
            _ => None,
        }
    }

    /// The marketplace `key` is being followed or unfollowed; `following` once that ended.
    pub(crate) fn follow_saving(
        &mut self,
        key: &str,
        following: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        if let FollowState::Known(known) = &mut self.follow
            && known.key == key
        {
            match following {
                Some(following) => {
                    known.following = following;
                    known.saving = false;
                }
                None => known.saving = true,
            }
            cx.notify();
        }
    }

    pub(crate) fn is_new_plugin(&self, plugin: &str) -> bool {
        self.follow()
            .is_some_and(|follow| follow.new_plugins.contains(plugin))
    }

    pub(crate) const fn begin_first_load(&mut self) -> bool {
        if self.started {
            return false;
        }
        self.started = true;
        true
    }

    /// The first read of the catalog could not run (no catalog service): the page says the
    /// picks couldn't load, with Retry, instead of showing skeleton cards forever. Retry starts
    /// the first load again.
    pub(crate) fn first_load_failed(&mut self, cx: &mut Context<Self>) {
        self.started = false;
        self.refresh = PicksRefresh::Failed;
        cx.notify();
    }

    pub(crate) const fn loaded(&self) -> bool {
        self.catalog.is_some()
    }

    pub(crate) const fn refresh_state(&self) -> PicksRefresh {
        self.refresh
    }

    pub(crate) const fn category(&self) -> CatalogCategory {
        self.category
    }

    pub(crate) const fn take_focus(&mut self) -> Option<DiscoverFocus> {
        self.focus.take()
    }

    pub(crate) const fn results_revision(&self) -> u64 {
        self.results_revision
    }

    const fn results_changed(&mut self) {
        self.results_revision = self.results_revision.wrapping_add(1);
    }

    pub(crate) fn receive_catalog(&mut self, catalog: Arc<Catalog>, cx: &mut Context<Self>) {
        self.catalog = Some(catalog);
        self.results_changed();
        self.open_pending_link(cx);
        cx.notify();
    }

    pub(crate) fn begin_refresh(&mut self, cx: &mut Context<Self>) -> bool {
        if matches!(self.refresh, PicksRefresh::Refreshing(_)) {
            return false;
        }
        self.refresh = PicksRefresh::Refreshing(Pending::default());
        cx.notify();
        true
    }

    pub(crate) fn show_refresh_spinner(&mut self, cx: &mut Context<Self>) {
        if let PicksRefresh::Refreshing(pending) = &mut self.refresh
            && !pending.spinner
        {
            pending.spinner = true;
            cx.notify();
        }
    }

    pub(crate) fn receive_refresh(
        &mut self,
        result: Result<Arc<Catalog>, RefreshFailure>,
        cx: &mut Context<Self>,
    ) {
        let on_a_pick = self.selected().is_some();
        self.refresh = match result {
            Ok(catalog) => {
                self.catalog = Some(catalog);
                self.results_changed();
                PicksRefresh::Idle
            }
            Err(RefreshFailure::Offline) => PicksRefresh::Offline,
            Err(RefreshFailure::Failed) => PicksRefresh::Failed,
        };
        // A pick the new catalog dropped closes its detail; a directory row's stays open.
        if on_a_pick && self.selected().is_none() {
            self.selected = None;
        }
        cx.notify();
    }

    pub(crate) fn select_category(&mut self, category: CatalogCategory, cx: &mut Context<Self>) {
        if self.category != category {
            self.category = category;
            self.extra_picks = 0;
            cx.notify();
        }
    }

    pub(crate) fn picks(&self) -> Vec<&CatalogEntry> {
        self.catalog.as_deref().map_or_default(|catalog| {
            catalog
                .in_category(self.category)
                .take(MAX_CARDS + self.extra_picks)
                .collect()
        })
    }

    pub(crate) fn more_picks(&self) -> usize {
        self.catalog.as_deref().map_or(0, |catalog| {
            catalog
                .in_category(self.category)
                .count()
                .saturating_sub(MAX_CARDS + self.extra_picks)
        })
    }

    pub(crate) fn catalog_empty(&self) -> bool {
        self.catalog
            .as_deref()
            .is_some_and(|catalog| catalog.entries.is_empty())
    }

    pub(crate) const fn popular(&self) -> bool {
        matches!(self.scope, Scope::Picks) && !self.directory.is_empty()
    }

    pub(crate) const fn listing(&self) -> bool {
        self.searching() || self.popular() || self.bundle().is_some()
    }

    pub(crate) const fn bundle(&self) -> Option<&Arc<Bundle>> {
        match &self.scope {
            Scope::Bundle { bundle, .. } => Some(bundle),
            _ => None,
        }
    }

    pub(crate) fn bundle_flags(&self) -> &[CatalogFlag] {
        match &self.scope {
            Scope::Bundle { flags, .. } => flags,
            _ => &[],
        }
    }

    pub(crate) fn open_bundle(
        &mut self,
        bundle: Arc<Bundle>,
        flags: Vec<CatalogFlag>,
        cx: &mut Context<Self>,
    ) {
        self.scope = Scope::Bundle {
            bundle,
            flags,
            limit: POPULAR_ROWS,
        };
        self.results_changed();
        self.selected = None;
        self.drop_install();
        self.focus = Some(DiscoverFocus::Marketplace);
        cx.notify();
    }

    pub(crate) fn instructions(&self, key: &str) -> Option<&InstructionsState> {
        self.instructions.get(key)
    }

    pub(crate) fn begin_instructions(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if matches!(
            self.instructions.get(key),
            Some(InstructionsState::Loading | InstructionsState::Loaded(_))
        ) {
            return false;
        }
        if self.instructions.len() >= MAX_INSTRUCTIONS_KEPT {
            self.instructions
                .retain(|_, state| *state == InstructionsState::Loading);
        }
        self.instructions
            .insert(key.to_owned(), InstructionsState::Loading);
        cx.notify();
        true
    }

    pub(crate) fn receive_instructions(
        &mut self,
        key: &str,
        read: Option<Instructions>,
        cx: &mut Context<Self>,
    ) {
        self.instructions.insert(
            key.to_owned(),
            read.map_or(InstructionsState::Failed, |read| {
                InstructionsState::Loaded(Arc::new(read))
            }),
        );
        cx.notify();
    }

    pub(crate) fn leave_bundle(&mut self, cx: &mut Context<Self>) {
        if self.bundle().is_some() {
            self.scope = Scope::Picks;
            self.results_changed();
            self.selected = None;
            self.drop_install();
            self.focus = Some(DiscoverFocus::Picks);
            cx.notify();
        }
    }

    pub(crate) const fn sort(&self) -> PopularSort {
        self.sort
    }

    pub(crate) fn select_sort(&mut self, sort: PopularSort, cx: &mut Context<Self>) {
        if self.sort != sort {
            self.sort = sort;
            self.results_changed();
            self.extra_popular = 0;
            cx.notify();
        }
    }

    pub(crate) fn selected(&self) -> Option<Selected<'_>> {
        let key = self.selected.as_deref()?;
        match &self.scope {
            Scope::Picks => self
                .catalog
                .as_deref()?
                .entries
                .iter()
                .find(|entry| entry.id.as_str() == key)
                .map(Selected::Pick),
            Scope::Marketplace { marketplace, .. } => marketplace
                .catalog
                .plugins
                .iter()
                .find(|plugin| plugin.name.as_str() == key)
                .map(|plugin| Selected::Plugin(marketplace, plugin)),
            Scope::Search { .. } | Scope::Bundle { .. } => None,
        }
    }

    pub(crate) fn show_marketplace(
        &mut self,
        marketplace: Arc<Marketplace>,
        flags: Vec<CatalogFlag>,
        cx: &mut Context<Self>,
    ) {
        let identity = marketplace.source.url.identity();
        self.seen_marketplaces
            .retain(|seen| seen.source.url.identity() != identity);
        self.seen_marketplaces.insert(0, Arc::clone(&marketplace));
        self.seen_marketplaces.truncate(MAX_SEEN_MARKETPLACES);
        let back = match &self.scope {
            Scope::Search { query, .. } => Some(query.clone()),
            Scope::Marketplace { back, .. } => back.clone(),
            Scope::Picks | Scope::Bundle { .. } => None,
        };
        self.scope = Scope::Marketplace {
            marketplace,
            flags,
            limit: MAX_CARDS,
            back,
        };
        // Each opening reads whether it is followed and what is new since the last visit.
        self.follow = FollowState::Unknown;
        self.results_changed();
        self.selected = None;
        self.drop_install();
        self.focus = Some(DiscoverFocus::Marketplace);
        cx.notify();
    }

    /// Back from a marketplace (its Back button, or Escape with no detail open): to the search
    /// that opened it, else to the picks; focus moves to them. Nothing happens outside a
    /// marketplace.
    pub(crate) fn leave_marketplace(&mut self, cx: &mut Context<Self>) {
        let Scope::Marketplace { back, .. } = &self.scope else {
            return;
        };
        self.scope = back.clone().map_or(Scope::Picks, |query| Scope::Search {
            query,
            limit: MAX_CARDS,
        });
        self.results_changed();
        self.selected = None;
        self.focus = Some(DiscoverFocus::Picks);
        cx.notify();
    }

    pub(crate) fn switch_library(&mut self, cx: &mut Context<Self>) {
        self.leave_marketplace(cx);
        self.leave_bundle(cx);
        self.seen_marketplaces.clear();
        self.followed_marketplaces.clear();
        self.follow = FollowState::Unknown;
        self.results_changed();
        self.followed_read = false;
        self.selected = None;
        self.drop_install();
        if let Scope::Search { limit, .. } = &mut self.scope {
            *limit = MAX_CARDS;
        }
        cx.notify();
    }

    pub(crate) const fn marketplace(&self) -> Option<&Arc<Marketplace>> {
        match &self.scope {
            Scope::Marketplace { marketplace, .. } => Some(marketplace),
            Scope::Picks | Scope::Search { .. } | Scope::Bundle { .. } => None,
        }
    }

    pub(crate) fn marketplace_flags(&self) -> Vec<CatalogFlag> {
        match &self.scope {
            Scope::Marketplace {
                marketplace, flags, ..
            } => merged_flags(&marketplace.catalog.flags, flags),
            Scope::Picks | Scope::Search { .. } | Scope::Bundle { .. } => Vec::new(),
        }
    }

    pub(crate) fn plugin_flags(&self, plugin: &CatalogPlugin) -> Vec<CatalogFlag> {
        match &self.scope {
            Scope::Marketplace { flags, .. } => merged_flags(&plugin.flags, flags),
            Scope::Picks | Scope::Search { .. } | Scope::Bundle { .. } => plugin.flags.clone(),
        }
    }

    pub(crate) fn plugins(&self) -> &[CatalogPlugin] {
        match &self.scope {
            Scope::Marketplace {
                marketplace, limit, ..
            } => {
                let plugins = marketplace.catalog.plugins.as_slice();
                &plugins[..plugins.len().min(*limit)]
            }
            Scope::Picks | Scope::Search { .. } | Scope::Bundle { .. } => &[],
        }
    }

    pub(crate) fn more_plugins(&self) -> usize {
        self.marketplace().map_or(0, |marketplace| {
            marketplace.catalog.plugins.len() - self.plugins().len()
        })
    }

    pub(crate) fn show_more(&mut self, shown: usize, cx: &mut Context<Self>) {
        if self.marketplace().is_some() && self.more_plugins() == 0 {
            return;
        }
        if self.popular() {
            self.extra_popular = shown;
            self.focus = Some(DiscoverFocus::Item(shown));
            cx.notify();
            return;
        }
        if matches!(self.scope, Scope::Picks) {
            self.show_more_picks(shown, cx);
            return;
        }
        if let Scope::Bundle { limit, .. } = &mut self.scope {
            *limit = shown + POPULAR_ROWS;
            self.focus = Some(DiscoverFocus::Item(shown));
            cx.notify();
        } else if let Scope::Marketplace { limit, .. } | Scope::Search { limit, .. } =
            &mut self.scope
        {
            *limit = shown + MAX_CARDS;
            self.focus = Some(DiscoverFocus::Item(shown));
            cx.notify();
        }
    }

    pub(crate) fn show_more_picks(&mut self, shown: usize, cx: &mut Context<Self>) {
        if self.more_picks() > 0 {
            self.extra_picks = shown;
            self.focus = Some(DiscoverFocus::Pick(shown));
            cx.notify();
        }
    }

    pub(crate) const fn limit(&self) -> usize {
        match &self.scope {
            Scope::Marketplace { limit, .. }
            | Scope::Search { limit, .. }
            | Scope::Bundle { limit, .. } => *limit,
            Scope::Picks if self.popular() => POPULAR_ROWS + self.extra_popular,
            Scope::Picks => MAX_CARDS + self.extra_picks,
        }
    }

    pub(crate) fn shown(&self) -> Vec<String> {
        match self.scope {
            Scope::Picks => self
                .picks()
                .iter()
                .map(|entry| entry.id.to_string())
                .collect(),
            Scope::Marketplace { .. } => self
                .plugins()
                .iter()
                .map(|plugin| plugin.name.to_string())
                .collect(),
            Scope::Search { .. } | Scope::Bundle { .. } => Vec::new(),
        }
    }

    pub(crate) fn selected_key(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub(crate) fn detail_shown(&self) -> bool {
        if self.listing() {
            self.selected.is_some()
        } else {
            self.selected().is_some()
        }
    }

    pub(crate) fn open_detail(&mut self, key: String, cx: &mut Context<Self>) {
        self.selected = Some(key);
        cx.notify();
    }

    /// Opens the page a Discover link (`kitling://discover/…`) names, as a click on Popular
    /// would: an entry's page, a repository's skills, or one skill's page among them. A link
    /// opened before the directory is read waits for it. One the directory doesn't list leaves
    /// the page as it is and says so ([`DiscoverLinkMissed`]). A link never installs anything.
    pub(crate) fn open_link(
        &mut self,
        link: DiscoverLink,
        sources: Vec<UpstreamSourceStatus>,
        cx: &mut Context<Self>,
    ) {
        self.pending_link = Some(PendingLink { link, sources });
        if self.loaded() {
            self.open_pending_link(cx);
        }
    }

    fn open_pending_link(&mut self, cx: &mut Context<Self>) {
        let Some(PendingLink { link, sources }) = self.pending_link.take() else {
            return;
        };
        let known = known_owners(&sources, self.catalog());
        match linked_entry(&self.directory, &link) {
            None => cx.emit(DiscoverLinkMissed),
            Some(LinkedEntry::Entry(entry)) => self.restore_location(
                &DiscoverLocation {
                    scope: LocationScope::Lists,
                    detail: Some(directory_result_key(&entry)),
                },
                cx,
            ),
            Some(LinkedEntry::Bundle(bundle)) => {
                let flags = owner_flags(&bundle.identity(), &known);
                self.open_bundle(bundle, flags, cx);
            }
            Some(LinkedEntry::Skill { bundle, skill }) => {
                let flags = owner_flags(&bundle.identity(), &known);
                self.open_bundle(bundle, flags, cx);
                // The skill's page is shown at once, as one opened from history: focus stays.
                self.selected = Some(directory_result_key(&skill));
                self.focus = None;
                cx.notify();
            }
        }
    }

    pub(crate) fn close_detail(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        cx.notify();
    }

    pub(crate) fn location(&self) -> DiscoverLocation {
        DiscoverLocation {
            scope: match &self.scope {
                Scope::Picks => LocationScope::Lists,
                Scope::Search { query, .. } => LocationScope::Search(query.clone()),
                Scope::Marketplace {
                    marketplace,
                    flags,
                    back,
                    ..
                } => LocationScope::Marketplace {
                    marketplace: Arc::clone(marketplace),
                    flags: flags.clone(),
                    back: back.clone(),
                },
                Scope::Bundle { bundle, flags, .. } => LocationScope::Bundle {
                    bundle: Arc::clone(bundle),
                    flags: flags.clone(),
                },
            },
            detail: self.selected.clone(),
        }
    }

    pub(crate) fn restore_location(&mut self, location: &DiscoverLocation, cx: &mut Context<Self>) {
        self.scope = match &location.scope {
            LocationScope::Lists => Scope::Picks,
            LocationScope::Search(query) => Scope::Search {
                query: query.clone(),
                limit: MAX_CARDS,
            },
            LocationScope::Marketplace {
                marketplace,
                flags,
                back,
            } => Scope::Marketplace {
                marketplace: Arc::clone(marketplace),
                flags: flags.clone(),
                limit: MAX_CARDS,
                back: back.clone(),
            },
            LocationScope::Bundle { bundle, flags } => Scope::Bundle {
                bundle: Arc::clone(bundle),
                flags: flags.clone(),
                limit: POPULAR_ROWS,
            },
        };
        self.results_changed();
        self.selected.clone_from(&location.detail);
        self.drop_install();
        self.focus = location.detail.is_none().then_some(DiscoverFocus::Picks);
        cx.notify();
    }

    pub(crate) fn return_to_list(&mut self, cx: &mut Context<Self>) {
        self.restore_location(&DiscoverLocation::lists(), cx);
    }

    pub(crate) fn query(&self) -> &str {
        match &self.scope {
            Scope::Search { query, .. } => query,
            Scope::Picks | Scope::Marketplace { .. } | Scope::Bundle { .. } => "",
        }
    }

    pub(crate) const fn filter(&self) -> ResultFilter {
        self.filter
    }

    pub(crate) fn select_filter(&mut self, filter: ResultFilter, cx: &mut Context<Self>) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        if let Scope::Search { limit, .. } = &mut self.scope {
            *limit = MAX_CARDS;
        }
        self.results_changed();
        cx.notify();
    }

    pub(crate) const fn searching(&self) -> bool {
        matches!(self.scope, Scope::Search { .. })
    }

    pub(crate) fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        let normalised = query.split_whitespace().collect::<Vec<_>>().join(" ");
        let scoped = matches!(self.scope, Scope::Marketplace { .. } | Scope::Bundle { .. });
        if (scoped && normalised.is_empty()) || (!scoped && normalised == self.query()) {
            return;
        }
        if normalised.is_empty() {
            self.filter = ResultFilter::All;
        }
        self.scope = if normalised.is_empty() {
            Scope::Picks
        } else {
            Scope::Search {
                query: normalised,
                limit: MAX_CARDS,
            }
        };
        self.results_changed();
        self.selected = None;
        self.drop_install();
        cx.notify();
    }

    /// Escape in a search: back to the picks, focus in the (emptied) field.
    pub(crate) fn clear_query(&mut self, cx: &mut Context<Self>) {
        if self.searching() {
            self.set_query("", cx);
            self.focus = Some(DiscoverFocus::Search);
        }
    }

    pub(crate) fn marketplaces(&self) -> Vec<Arc<Marketplace>> {
        let mut marketplaces: Vec<Arc<Marketplace>> = Vec::new();
        for marketplace in self
            .seen_marketplaces
            .iter()
            .chain(&self.followed_marketplaces)
        {
            let identity = marketplace.source.url.identity();
            if !marketplaces
                .iter()
                .any(|kept| kept.source.url.identity() == identity)
            {
                marketplaces.push(Arc::clone(marketplace));
            }
        }
        marketplaces
    }

    pub(crate) const fn begin_followed_read(&mut self) -> bool {
        if self.followed_read {
            return false;
        }
        self.followed_read = true;
        true
    }

    pub(crate) fn receive_followed(
        &mut self,
        marketplaces: Vec<Arc<Marketplace>>,
        cx: &mut Context<Self>,
    ) {
        self.followed_marketplaces = marketplaces;
        self.results_changed();
        cx.notify();
    }

    pub(crate) fn harnesses(&self) -> &[HarnessId] {
        &self.harnesses
    }

    pub(crate) fn set_harnesses(&mut self, harnesses: Vec<HarnessId>, cx: &mut Context<Self>) {
        if self.harnesses != harnesses {
            self.harnesses = harnesses;
            cx.notify();
        }
    }

    pub(crate) fn copied(&self, command: &String) -> bool {
        self.copied.shows(command)
    }

    pub(crate) fn mark_copied(&mut self, command: String, cx: &mut Context<Self>) {
        self.copied.show(command, |picks| &mut picks.copied, cx);
    }

    pub(crate) fn directory(&self) -> &[Arc<DirectoryEntry>] {
        &self.directory
    }

    pub(crate) fn receive_directory(
        &mut self,
        directory: Vec<Arc<DirectoryEntry>>,
        cx: &mut Context<Self>,
    ) {
        self.directory = directory;
        self.results_changed();
        cx.notify();
    }

    pub(crate) fn catalog(&self) -> Option<&Catalog> {
        self.catalog.as_deref()
    }

    pub(crate) fn shared_catalog(&self) -> Option<Arc<Catalog>> {
        self.catalog.clone()
    }

    pub(crate) const fn install(&self) -> Option<&ResultInstall> {
        self.install.as_ref()
    }

    /// The key of the one install that fetches now.
    pub(crate) fn fetching(&self) -> Option<&str> {
        match &self.install {
            Some(ResultInstall::Fetching { key, .. }) => Some(key),
            Some(ResultInstall::Failed { .. }) | None => None,
        }
    }

    pub(crate) fn begin_install(
        &mut self,
        key: &str,
        cx: &mut Context<Self>,
    ) -> Option<ResultFetch> {
        if matches!(self.install, Some(ResultInstall::Fetching { .. })) {
            return None;
        }
        let fetch = ResultFetch(Arc::default());
        self.install = Some(ResultInstall::Fetching {
            key: key.to_owned(),
            fetch: fetch.clone(),
        });
        cx.notify();
        Some(fetch)
    }

    pub(crate) fn is_installing(&self, fetch: &ResultFetch) -> bool {
        matches!(&self.install, Some(ResultInstall::Fetching { fetch: current, .. }) if current == fetch)
    }

    pub(crate) fn install_ended(&mut self, fetch: &ResultFetch, cx: &mut Context<Self>) {
        if self.is_installing(fetch) {
            self.install = None;
            cx.notify();
        }
    }

    pub(crate) fn install_failed(
        &mut self,
        fetch: &ResultFetch,
        message: String,
        recovery: Option<Recovery>,
        cx: &mut Context<Self>,
    ) {
        let Some(ResultInstall::Fetching {
            key,
            fetch: current,
        }) = &self.install
        else {
            return;
        };
        if current != fetch {
            return;
        }
        self.install = Some(ResultInstall::Failed {
            key: key.clone(),
            message,
            recovery,
        });
        cx.notify();
    }

    fn drop_install(&mut self) {
        if let Some(ResultInstall::Fetching { fetch, .. }) = self.install.take() {
            fetch.0.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use domain::upstream::UpstreamName;
    use gpui::{AppContext as _, TestAppContext};

    pub(crate) fn entry(id: &str, name: &str, category: CatalogCategory) -> CatalogEntry {
        serde_json::from_value::<CatalogEntry>(serde_json::json!({
            "id": id,
            "name": name,
            "summary": format!("{name} in one line."),
            "category": category,
            "source": "https://github.com/acme/skills",
            "path": format!("skills/{id}"),
            "commit": "a".repeat(40),
            "upstreamDigest": format!("sha256:{}", "0".repeat(64)),
            "licence": "MIT",
            "reviewed": "2026-10-30"
        }))
        .unwrap_or_else(|error| panic!("entry: {error}"))
    }

    pub(crate) fn catalog(entries: &[(&str, &str, CatalogCategory)]) -> Arc<Catalog> {
        Arc::new(Catalog {
            sequence: 1,
            published: "2026-10-31".into(),
            entries: entries
                .iter()
                .map(|(id, name, category)| entry(id, name, *category))
                .collect(),
        })
    }

    pub(crate) fn name(value: &str) -> UpstreamName {
        UpstreamName::parse(value).unwrap_or_else(|error| panic!("name: {error}"))
    }

    #[gpui::test]
    fn a_copied_command_is_confirmed_for_a_moment(cx: &mut TestAppContext) {
        let picks = cx.new(|_| DiscoverPicks::default());
        let [one, two] = ["one", "two"].map(|marketplace| {
            format!("claude plugin install review --marketplace https://github.com/{marketplace}")
        });
        picks.update(cx, |picks, cx| picks.mark_copied(one.clone(), cx));
        let confirmed = |cx: &TestAppContext| {
            picks.read_with(cx, |picks, _| [picks.copied(&one), picks.copied(&two)])
        };
        assert_eq!(
            confirmed(cx),
            [true, false],
            "another marketplace's plugin of the same name was not copied"
        );
        cx.executor()
            .advance_clock(desktop_ui::primitives::copy::COPIED_DURATION);
        cx.run_until_parked();
        assert_eq!(confirmed(cx), [false, false]);
    }

    fn directory(entries: &[(&str, &str, &str, &str, u64)]) -> Vec<Arc<DirectoryEntry>> {
        let entries: Vec<serde_json::Value> = entries
            .iter()
            .map(|(kind, owner, repository, name, installs)| {
                serde_json::json!({
                    "kind": kind,
                    "name": name,
                    "owner": owner,
                    "repository": repository,
                    "path": (*kind == "skill").then(|| format!("skills/{name}")),
                    "description": "",
                    "licence": "MIT",
                    "installs": (*kind == "skill").then_some(*installs),
                    "stars": 5,
                    "active_weeks": 1,
                })
            })
            .collect();
        let file = serde_json::json!({
            "format": "kitling-directory/1",
            "collected": "2026-11-07",
            "entries": entries,
        });
        runtime::discovery::parse_directory(file.to_string().as_bytes())
    }

    fn link(owner: &str, repository: &str, skill: Option<&str>) -> DiscoverLink {
        DiscoverLink::new(owner, repository, skill).unwrap_or_else(|error| panic!("{error}"))
    }

    fn load(
        picks: &mut DiscoverPicks,
        directory: Vec<Arc<DirectoryEntry>>,
        cx: &mut Context<DiscoverPicks>,
    ) {
        picks.receive_directory(directory, cx);
        picks.receive_catalog(catalog(&[]), cx);
    }

    #[gpui::test]
    fn a_link_waits_for_the_directory_then_opens_its_skill(cx: &mut TestAppContext) {
        let picks = cx.new(|_| DiscoverPicks::default());
        let entries = directory(&[
            ("skill", "mattpocock", "skills", "grill-me", 90),
            ("skill", "mattpocock", "skills", "tdd", 50),
        ]);
        let grill_me = Arc::clone(&entries[0]);
        picks.update(cx, |picks, cx| {
            picks.open_link(
                link("MattPocock", "Skills", Some("grill-me")),
                Vec::new(),
                cx,
            );
            assert_eq!(
                picks.bundle(),
                None,
                "nothing opens before the directory is read"
            );
            load(picks, entries, cx);
            assert_eq!(
                picks.bundle().map(|bundle| bundle.identity()).as_deref(),
                Some("mattpocock/skills")
            );
            assert_eq!(
                picks.selected_key(),
                Some(directory_result_key(&grill_me).as_str()),
                "the skill's page is open"
            );
            assert_eq!(
                picks.take_focus(),
                None,
                "focus stays on the page it opened"
            );
        });
    }

    #[gpui::test]
    fn a_link_opens_the_page_popular_opens(cx: &mut TestAppContext) {
        let maker = engine::marketplace::MAKER_OWNERS[0];
        let lookalike = format!("{maker}x");
        let entries = directory(&[
            ("marketplace", "acme", "plugins", "plugins", 0),
            ("skill", &lookalike, "kit", "one", 20),
            ("skill", &lookalike, "kit", "two", 10),
        ]);
        let marketplace = Arc::clone(&entries[0]);
        let picks = cx.new(|_| DiscoverPicks::default());
        picks.update(cx, |picks, cx| {
            load(picks, entries, cx);
            picks.open_link(link("acme", "plugins", None), Vec::new(), cx);
            assert!(picks.popular(), "the page lists Popular");
            assert_eq!(
                picks.selected_key(),
                Some(directory_result_key(&marketplace).as_str())
            );

            picks.open_link(link(&lookalike, "kit", None), Vec::new(), cx);
            assert_eq!(
                picks.selected_key(),
                None,
                "the list of its skills, no page open"
            );
            assert_eq!(picks.bundle().map(|bundle| bundle.members.len()), Some(2));
            assert_eq!(
                picks.bundle_flags(),
                [CatalogFlag::LookalikeOwner {
                    known: maker.to_owned()
                }]
            );
        });
    }

    #[gpui::test]
    fn a_link_the_directory_does_not_list_leaves_the_page(cx: &mut TestAppContext) {
        let entries = directory(&[("skill", "acme", "kit", "one", 10)]);
        let picks = cx.new(|_| DiscoverPicks::default());
        let missed = std::rc::Rc::new(std::cell::Cell::new(0));
        let _subscription = cx.update(|cx| {
            let missed = std::rc::Rc::clone(&missed);
            cx.subscribe(&picks, move |_, _: &DiscoverLinkMissed, _| {
                missed.set(missed.get() + 1);
            })
        });
        picks.update(cx, |picks, cx| {
            load(picks, entries, cx);
            picks.open_link(link("acme", "kit", Some("two")), Vec::new(), cx);
            picks.open_link(link("elsewhere", "kit", None), Vec::new(), cx);
            assert_eq!(picks.selected_key(), None);
            assert_eq!(picks.bundle(), None);
        });
        cx.run_until_parked();
        assert_eq!(missed.get(), 2, "each link that names nothing says so");
    }

    #[gpui::test]
    fn picks_follow_the_category_and_survive_a_failed_refresh(cx: &mut TestAppContext) {
        let picks = cx.new(|_| DiscoverPicks::default());
        picks.update(cx, |picks, cx| {
            assert!(picks.begin_first_load());
            assert!(!picks.begin_first_load(), "the first load starts once");
            assert!(!picks.loaded(), "skeleton cards until the catalog is read");
            picks.receive_catalog(
                catalog(&[
                    ("notes", "Release notes", CatalogCategory::Writing),
                    ("sql", "SQL helper", CatalogCategory::Data),
                ]),
                cx,
            );
            let names = |picks: &DiscoverPicks| {
                picks
                    .picks()
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(names(picks), vec!["Release notes"]);
            picks.select_category(CatalogCategory::Research, cx);
            assert!(picks.picks().is_empty(), "an empty category");
            picks.select_category(CatalogCategory::Data, cx);
            assert_eq!(names(picks), vec!["SQL helper"]);

            assert!(picks.begin_refresh(cx));
            assert!(!picks.begin_refresh(cx), "one refresh at a time");
            assert_eq!(
                picks.refresh_state(),
                PicksRefresh::Refreshing(Pending { spinner: false }),
                "no spinner for the first 300 ms"
            );
            picks.show_refresh_spinner(cx);
            assert_eq!(
                picks.refresh_state(),
                PicksRefresh::Refreshing(Pending { spinner: true })
            );
            picks.receive_refresh(Err(RefreshFailure::Offline), cx);
            assert_eq!(picks.refresh_state(), PicksRefresh::Offline);
            assert_eq!(names(picks), vec!["SQL helper"], "offline keeps the picks");
            assert!(picks.begin_refresh(cx));
            picks.receive_refresh(Err(RefreshFailure::Failed), cx);
            assert_eq!(picks.refresh_state(), PicksRefresh::Failed);
            assert_eq!(
                names(picks),
                vec!["SQL helper"],
                "a failure keeps the picks"
            );
        });
    }

    #[gpui::test]
    fn show_more_reveals_every_pick_of_a_category(cx: &mut TestAppContext) {
        let ids: Vec<String> = (0..MAX_CARDS + 2)
            .map(|index| format!("pick-{index}"))
            .collect();
        let entries: Vec<(&str, &str, CatalogCategory)> = ids
            .iter()
            .map(|id| (id.as_str(), id.as_str(), CatalogCategory::Writing))
            .collect();
        let picks = cx.new(|_| DiscoverPicks::default());
        picks.update(cx, |picks, cx| {
            picks.receive_catalog(catalog(&entries), cx);
            assert_eq!(picks.picks().len(), MAX_CARDS);
            assert_eq!(picks.more_picks(), 2);
            picks.show_more(picks.picks().len(), cx);
            assert_eq!(picks.picks().len(), MAX_CARDS + 2);
            assert_eq!(picks.more_picks(), 0);
            assert_eq!(picks.take_focus(), Some(DiscoverFocus::Pick(MAX_CARDS)));
            picks.show_more(picks.picks().len(), cx);
            assert_eq!(picks.take_focus(), None, "nothing more to reveal");

            picks.select_category(CatalogCategory::Data, cx);
            picks.select_category(CatalogCategory::Writing, cx);
            assert_eq!(picks.picks().len(), MAX_CARDS, "a new category starts over");
        });
    }

    #[gpui::test]
    fn a_detail_closes_when_its_pick_leaves_the_catalog(cx: &mut TestAppContext) {
        let picks = cx.new(|_| DiscoverPicks::default());
        picks.update(cx, |picks, cx| {
            picks.receive_catalog(
                catalog(&[("notes", "Release notes", CatalogCategory::Writing)]),
                cx,
            );
            picks.open_detail("notes".into(), cx);
            assert!(matches!(
                picks.selected(),
                Some(Selected::Pick(entry)) if entry.name == "Release notes"
            ));
            assert!(picks.begin_refresh(cx));
            picks.receive_refresh(Ok(catalog(&[])), cx);
            assert!(picks.selected().is_none());
        });
    }

    pub(crate) fn marketplace(count: usize) -> Arc<Marketplace> {
        let plugins = (0..count)
            .map(|index| format!(r#"{{"name": "tool-{index}", "source": "./plugins/{index}"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        Arc::new(Marketplace {
            source: domain::upstream::ProposedSource::parse(
                "https://github.com/acme/plugins",
                None,
                None,
            )
            .unwrap_or_else(|error| panic!("{error}")),
            commit: domain::upstream::CommitId::parse(&"a".repeat(40))
                .unwrap_or_else(|error| panic!("{error}")),
            catalog: harnesses::marketplace::catalog::parse_catalog(
                format!(r#"{{"name": "acme", "plugins": [{plugins}]}}"#).as_bytes(),
                "github.com/acme/plugins",
            )
            .unwrap_or_else(|error| panic!("{error}")),
            harness: domain::harness::HarnessId::ClaudeCode,
            anonymous: false,
        })
    }

    #[gpui::test]
    fn a_marketplace_follow_state_is_read_once_and_marks_new_plugins(cx: &mut TestAppContext) {
        const KEY: &str = "github.com/acme/plugins";
        let picks = cx.new(|_| DiscoverPicks::default());
        picks.update(cx, |picks, cx| {
            assert!(picks.begin_follow_read().is_none(), "no marketplace shown");
            picks.show_marketplace(marketplace(3), Vec::new(), cx);
            let shown = picks.begin_follow_read();
            assert!(shown.is_some());
            assert!(picks.begin_follow_read().is_none(), "already being read");
            assert!(picks.follow().is_none(), "not known yet");
            let opened = picks.location();

            let followed = MarketplaceFollow {
                key: KEY.into(),
                following: true,
                new_plugins: std::collections::BTreeSet::from(["tool-2".to_owned()]),
                saving: false,
            };
            let other = MarketplaceFollow {
                key: "github.com/acme/other".into(),
                ..followed.clone()
            };
            assert!(!picks.set_follow(other, cx), "the one opened before it");
            assert_eq!(picks.follow, FollowState::Reading(KEY.into()));
            assert!(picks.set_follow(followed, cx));
            assert!(picks.follow().is_some_and(|follow| follow.following));
            assert!(picks.is_new_plugin("tool-2"));
            assert!(!picks.is_new_plugin("tool-1"));
            assert_eq!(
                picks.plugins()[0].name.as_str(),
                "tool-2",
                "new plugins come first"
            );
            assert!(
                picks.location().same_page(&opened),
                "a new order is no step to go back over"
            );
            assert!(picks.begin_follow_read().is_none(), "read once");

            picks.follow_saving("github.com/acme/other", Some(false), cx);
            assert!(picks.follow().is_some_and(|follow| follow.following));
            picks.follow_saving(KEY, None, cx);
            assert!(picks.follow().is_some_and(|follow| follow.saving));
            picks.follow_saving(KEY, Some(false), cx);
            assert!(
                picks
                    .follow()
                    .is_some_and(|follow| !follow.following && !follow.saving)
            );

            picks.leave_marketplace(cx);
            assert!(picks.follow().is_none(), "nothing shown, nothing to follow");
            assert!(!picks.is_new_plugin("tool-2"));
            picks.show_marketplace(marketplace(3), Vec::new(), cx);
            assert!(
                picks.begin_follow_read().is_some(),
                "opening it again reads what is new since"
            );
        });
    }

    #[gpui::test]
    fn a_marketplace_shows_a_page_of_plugins_at_a_time_and_moves_focus(cx: &mut TestAppContext) {
        let picks = cx.new(|_| DiscoverPicks::default());
        picks.update(cx, |picks, cx| {
            picks.show_marketplace(marketplace(MAX_CARDS + 2), Vec::new(), cx);
            assert_eq!(picks.take_focus(), Some(DiscoverFocus::Marketplace));
            assert_eq!(picks.take_focus(), None, "once");
            assert_eq!(picks.plugins().len(), MAX_CARDS);
            assert_eq!(picks.more_plugins(), 2);
            picks.show_more(picks.plugins().len(), cx);
            assert_eq!(picks.plugins().len(), MAX_CARDS + 2);
            assert_eq!(picks.more_plugins(), 0);
            assert_eq!(picks.take_focus(), Some(DiscoverFocus::Item(MAX_CARDS)));
            picks.show_more(picks.plugins().len(), cx);
            assert_eq!(picks.take_focus(), None, "nothing more to reveal");

            picks.open_detail("tool-1".into(), cx);
            assert!(matches!(
                picks.selected(),
                Some(Selected::Plugin(_, plugin)) if plugin.name == name("tool-1")
            ));
            picks.close_detail(cx);
            picks.leave_marketplace(cx);
            assert!(picks.marketplace().is_none());
            assert!(picks.selected().is_none());
            assert_eq!(picks.take_focus(), Some(DiscoverFocus::Picks));
            picks.leave_marketplace(cx);
            assert_eq!(picks.take_focus(), None, "already on the picks");
        });
    }

    #[gpui::test]
    fn back_from_a_marketplace_returns_to_its_search_and_a_switch_forgets(cx: &mut TestAppContext) {
        let picks = cx.new(|_| DiscoverPicks::default());
        picks.update(cx, |picks, cx| {
            picks.set_query("tools", cx);
            picks.show_marketplace(marketplace(2), Vec::new(), cx);
            assert!(!picks.searching());
            picks.leave_marketplace(cx);
            assert_eq!(picks.query(), "tools", "back to the search that opened it");
            assert_eq!(picks.take_focus(), Some(DiscoverFocus::Picks));
            assert_eq!(picks.marketplaces().len(), 1);
            picks.receive_followed(vec![marketplace(1)], cx);
            assert_eq!(picks.marketplaces().len(), 1, "each marketplace once");
            picks.open_detail("repository-acme/x".into(), cx);
            assert!(picks.begin_install("repository-acme/x", cx).is_some());
            assert!(
                picks.begin_install("repository-acme/y", cx).is_none(),
                "one fetch at a time"
            );
            picks.switch_library(cx);
            assert!(picks.marketplaces().is_empty());
            assert!(picks.selected_key().is_none());
            assert!(picks.install().is_none());
            assert!(
                picks.begin_followed_read(),
                "the new Library's are read again"
            );
        });
    }
}
