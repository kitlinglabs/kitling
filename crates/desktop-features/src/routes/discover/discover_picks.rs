//! The Discover page's state (design spec S7a, S7b, and S7c): the Kitling picks shown, by category,
//! how the last refresh went, and what the page is scoped to. Which picks the Library has comes
//! from the window's sources
//! ([`crate::routes::library::sources_state::SourcesState`]).
//!
//! The view observes this entity; the Library session controller loads it (the catalog offline
//! first, then a refresh). A failed refresh never blanks the page: the saved or bundled picks
//! stay.
//!
//! The page shows one [`Scope`] at a time: the picks; a marketplace (Add from Git found one, or
//! a search result opened it), whose plugins replace the picks [`MAX_CARDS`] at a time; or a
//! search, whose results replace the cards. A marketplace has no screen of its own. Opening or
//! leaving a scope asks the view to move focus ([`DiscoverFocus`]), so it never stays on a
//! control that is gone.
//!
//! Search is local: nothing typed leaves the Mac. The directory's entries
//! ([`DiscoverPicks::directory`]) are searched with the rest, and Popular lists them under the
//! picks, on the same page. A bundle (several skills of one repository) opens as a scope of its
//! own, whose skills replace the page.

use super::discover_search::{ResultFilter, directory_result_key, known_owners, owner_flags};
use crate::routes::library::add_from_git::Recovery;
use desktop_app::catalog::RefreshFailure;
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

/// `first` then each of `then` not already among them, so a reason shows once.
pub(crate) fn merged_flags(first: &[CatalogFlag], then: &[CatalogFlag]) -> Vec<CatalogFlag> {
    let mut flags = first.to_vec();
    for flag in then {
        if !flags.contains(flag) {
            flags.push(flag.clone());
        }
    }
    flags
}

/// Most marketplaces kept for search this session (the latest read win).
pub(crate) const MAX_SEEN_MARKETPLACES: usize = 16;

/// Most cards a short list shows, and how many more each Show more reveals: four rows of the
/// three-column grid, whole rows at two columns or one too.
pub(crate) const MAX_CARDS: usize = 12;

/// Cards Popular shows, and how many more each Show more reveals (design spec S7c): seven rows.
pub(crate) const POPULAR_ROWS: usize = 21;

/// Work that shows a spinner only once it has run for 300 ms (design spec States): a refresh of
/// the picks.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Pending {
    /// 300 ms passed: the spinner shows.
    pub(crate) spinner: bool,
}

/// How the last refresh of the picks went.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum PicksRefresh {
    /// No refresh is running and the last one (if any) worked.
    #[default]
    Idle,
    /// A refresh is running; the picks shown stay.
    Refreshing(Pending),
    /// The host could not be reached: the picks shown are saved or bundled ones.
    Offline,
    /// The host answered with an error, or (before any catalog was read) the picks could not
    /// be read at all; Retry asks again.
    Failed,
}

/// What the page shows.
#[derive(Clone, Debug, Default)]
enum Scope {
    /// The Kitling picks of one category.
    #[default]
    Picks,
    /// A marketplace's plugins, `limit` of them as cards; Escape returns to the search `back` (the
    /// words that opened it), else to the picks.
    Marketplace {
        marketplace: Arc<Marketplace>,
        /// The flags of the result that opened it (a lookalike owner), shown in its header
        /// and on its plugins.
        flags: Vec<CatalogFlag>,
        limit: usize,
        back: Option<String>,
    },
    /// The results for `query`, `limit` of them shown.
    Search { query: String, limit: usize },
    /// A bundle's skills, `limit` of them.
    Bundle {
        bundle: Arc<Bundle>,
        /// The flags of the row that opened it, carried to Install all's sheet.
        flags: Vec<CatalogFlag>,
        limit: usize,
    },
}

/// Where Discover is, for the app's history: the page shown and any detail open on it. A search
/// holds its words, so going back returns to them.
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
    /// The page's lists, with nothing open.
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
                (left, right) => left == right,
            }
    }
}

/// Where keyboard focus goes on the next render (once), so it never stays on a control that is
/// no longer drawn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DiscoverFocus {
    /// A marketplace was just opened: its first plugin card, else the page.
    Marketplace,
    /// The page went back to the picks or a search: the first card or result, else ⟳ or the
    /// search field.
    Picks,
    /// Show more revealed cards or results: the first of them, by position among those shown.
    Item(usize),
    /// Show more revealed picks above Popular: the first of them, by position among the picks.
    Pick(usize),
    /// The search field (Escape left the search).
    Search,
}

/// The pick or plugin whose detail is shown in place of the cards.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Selected<'a> {
    Pick(&'a CatalogEntry),
    Plugin(&'a Arc<Marketplace>, &'a CatalogPlugin),
}

/// The fetch of Install on a repository result, named by its cancel flag: only its answer ends
/// Install's busy state, and the page sets the flag once it lets go of it.
#[derive(Clone, Debug)]
pub(crate) struct ResultFetch(Arc<AtomicBool>);

impl ResultFetch {
    /// The flag the fetch watches.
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

/// The key Install on the pick `id` is busy under while it installs.
pub(crate) fn pick_install_key(id: &str) -> String {
    format!("pick:{id}")
}

/// The key Install on the plugin `name` is busy under while it installs.
pub(crate) fn plugin_install_key(name: &str) -> String {
    format!("plugin:{name}")
}

/// Install on a repository result: its repository being fetched, or why it could not be.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResultInstall {
    /// The result `key` is being fetched and installed by `fetch` (a repository, or a pick's or
    /// plugin's [`pick_install_key`] or [`plugin_install_key`]); its Install shows busy.
    Fetching { key: String, fetch: ResultFetch },
    /// The fetch for the result `key` failed: `message` (at most eight words) and its one
    /// recovery, inline on the result's detail.
    Failed {
        key: String,
        message: String,
        recovery: Option<Recovery>,
    },
}

/// A skill's instructions on its detail.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum InstructionsState {
    Loading,
    Loaded(Arc<Instructions>),
    /// They could not be read; Retry reads them again.
    Failed,
}

/// How many skills' instructions are kept. A long session's browsing starts again past this.
const MAX_INSTRUCTIONS_KEPT: usize = 64;

/// The Discover page's state entity.
#[derive(Default)]
pub(crate) struct DiscoverPicks {
    /// `None` until the catalog is first read (skeleton cards meanwhile).
    catalog: Option<Arc<Catalog>>,
    refresh: PicksRefresh,
    /// What has been read of the skills opened this session, by result key.
    instructions: HashMap<String, InstructionsState>,
    category: CatalogCategory,
    /// How many picks of the category Show more revealed beyond the first [`MAX_CARDS`].
    extra_picks: usize,
    scope: Scope,
    /// The key of the card (a pick's or plugin's name) or result whose detail is shown.
    selected: Option<String>,
    focus: Option<DiscoverFocus>,
    started: bool,
    /// The directory's entries: Popular, and searched with the rest.
    directory: Vec<Arc<DirectoryEntry>>,
    sort: PopularSort,
    /// How many rows Show more revealed beyond the first [`POPULAR_ROWS`].
    extra_popular: usize,
    /// The harnesses this user has: fit and Copy command speak only of them.
    harnesses: Vec<HarnessId>,
    /// The plugin whose install commands were just copied.
    copied: Option<String>,
    /// Marketplaces read this session, newest first, searched with the picks.
    seen_marketplaces: Vec<Arc<Marketplace>>,
    /// The catalogs of the Library's own marketplace sources, read from the git cache.
    followed_marketplaces: Vec<Arc<Marketplace>>,
    /// Whether the followed catalogs were read (or are being read) for this Library.
    followed_read: bool,
    /// Install on a repository result, while it fetches or after it failed.
    install: Option<ResultInstall>,
    /// Whether the scoped marketplace is followed, and its new plugins: read by the Library
    /// controller each time a marketplace is shown.
    follow: FollowState,
    /// Which kind of results a search shows.
    filter: ResultFilter,
    /// Counts the changes to what the page's results are computed from: the scope (a search's
    /// words, a bundle), the sort, the catalog, the directory, and the marketplaces.
    results_revision: u64,
    /// A Discover link opened before the directory was read, waiting for it.
    pending_link: Option<PendingLink>,
}

/// A Discover link waiting for the directory, with the window's sources when it was opened: the
/// owners they name are known, so a lookalike of one is flagged.
struct PendingLink {
    link: DiscoverLink,
    sources: Vec<UpstreamSourceStatus>,
}

/// A Discover link named nothing the directory lists: the page stays as it was.
pub(crate) struct DiscoverLinkMissed;

impl EventEmitter<DiscoverLinkMissed> for DiscoverPicks {}

/// The follow state of the marketplace a page shows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum FollowState {
    /// Not read for the marketplace shown.
    #[default]
    Unknown,
    /// Being read for the marketplace with this key.
    Reading(String),
    /// Read for the marketplace with this key.
    Known(MarketplaceFollow),
}

/// Whether a marketplace is followed, and which of its plugins are new to the user.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MarketplaceFollow {
    pub(crate) key: String,
    pub(crate) following: bool,
    /// Plugin names, kept while the page shows the marketplace though recorded as seen.
    pub(crate) new_plugins: std::collections::BTreeSet<String>,
    /// A Follow or Unfollow in flight, which disables the button.
    pub(crate) saving: bool,
}

impl DiscoverPicks {
    /// The scoped marketplace when its follow state has not been read yet, marking it as being
    /// read; `None` when there is nothing to read.
    pub(crate) fn begin_follow_read(&mut self) -> Option<Arc<Marketplace>> {
        let marketplace = self.marketplace()?;
        let key = engine::marketplace_follow::marketplace_key(&marketplace.source);
        match &self.follow {
            FollowState::Reading(read) if *read == key => None,
            FollowState::Known(known) if known.key == key => None,
            _ => {
                let marketplace = Arc::clone(marketplace);
                self.follow = FollowState::Reading(key);
                Some(marketplace)
            }
        }
    }

    /// Records the follow state read for a marketplace. [`Self::follow`] answers only while that
    /// marketplace is the one shown.
    /// The marketplace's new plugins move to the front of its list, so they show on the first
    /// page whatever the catalog's order.
    pub(crate) fn set_follow(&mut self, follow: MarketplaceFollow, cx: &mut Context<Self>) {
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
    }

    /// Forgets the follow state, so the next notification reads it again (after a failure).
    pub(crate) fn forget_follow(&mut self, cx: &mut Context<Self>) {
        self.follow = FollowState::Unknown;
        cx.notify();
    }

    /// The scoped marketplace's follow state, once read.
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

    /// Marks a Follow or Unfollow in flight, or finished with `following`.
    pub(crate) fn follow_saving(&mut self, following: Option<bool>, cx: &mut Context<Self>) {
        if let FollowState::Known(known) = &mut self.follow {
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

    /// Whether `plugin` of the scoped marketplace is new to the user.
    pub(crate) fn is_new_plugin(&self, plugin: &str) -> bool {
        self.follow()
            .is_some_and(|follow| follow.new_plugins.contains(plugin))
    }

    /// Marks the first load as started; `false` when it already was.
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

    /// Whether the catalog was read at least once.
    pub(crate) const fn loaded(&self) -> bool {
        self.catalog.is_some()
    }

    pub(crate) const fn refresh_state(&self) -> PicksRefresh {
        self.refresh
    }

    pub(crate) const fn category(&self) -> CatalogCategory {
        self.category
    }

    /// Where focus goes now, once.
    pub(crate) const fn take_focus(&mut self) -> Option<DiscoverFocus> {
        self.focus.take()
    }

    /// Changes whenever the results would: the view recomputes them only then.
    pub(crate) const fn results_revision(&self) -> u64 {
        self.results_revision
    }

    const fn results_changed(&mut self) {
        self.results_revision = self.results_revision.wrapping_add(1);
    }

    /// Shows the catalog read offline (saved or bundled). The directory arrives first, so a
    /// Discover link waiting for it opens now.
    pub(crate) fn receive_catalog(&mut self, catalog: Arc<Catalog>, cx: &mut Context<Self>) {
        self.catalog = Some(catalog);
        self.results_changed();
        self.open_pending_link(cx);
        cx.notify();
    }

    /// Starts a refresh; `false` while one runs. Its spinner waits for
    /// [`Self::show_refresh_spinner`].
    pub(crate) fn begin_refresh(&mut self, cx: &mut Context<Self>) -> bool {
        if matches!(self.refresh, PicksRefresh::Refreshing(_)) {
            return false;
        }
        self.refresh = PicksRefresh::Refreshing(Pending::default());
        cx.notify();
        true
    }

    /// The refresh still runs after 300 ms: show its spinner.
    pub(crate) fn show_refresh_spinner(&mut self, cx: &mut Context<Self>) {
        if let PicksRefresh::Refreshing(pending) = &mut self.refresh
            && !pending.spinner
        {
            pending.spinner = true;
            cx.notify();
        }
    }

    /// Accepts a refresh: the newer catalog, or why there is none (the picks shown stay).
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

    /// The picks of the chosen category shown as cards, in catalog order: [`MAX_CARDS`] until
    /// Show more.
    pub(crate) fn picks(&self) -> Vec<&CatalogEntry> {
        self.catalog
            .as_deref()
            .map(|catalog| {
                catalog
                    .in_category(self.category)
                    .take(MAX_CARDS + self.extra_picks)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// How many picks of the chosen category Show more would still reveal.
    pub(crate) fn more_picks(&self) -> usize {
        self.catalog.as_deref().map_or(0, |catalog| {
            catalog
                .in_category(self.category)
                .count()
                .saturating_sub(MAX_CARDS + self.extra_picks)
        })
    }

    /// Whether the catalog was read and lists no pick at all, so categories have nothing to
    /// filter.
    pub(crate) fn catalog_empty(&self) -> bool {
        self.catalog
            .as_deref()
            .is_some_and(|catalog| catalog.entries.is_empty())
    }

    /// Whether the page shows Popular now: under the picks, whenever the directory lists anything.
    pub(crate) const fn popular(&self) -> bool {
        matches!(self.scope, Scope::Picks) && !self.directory.is_empty()
    }

    /// Whether the page lists results: a search, Popular, or a bundle.
    pub(crate) const fn listing(&self) -> bool {
        self.searching() || self.popular() || self.bundle().is_some()
    }

    /// The bundle the page is scoped to.
    pub(crate) const fn bundle(&self) -> Option<&Arc<Bundle>> {
        match &self.scope {
            Scope::Bundle { bundle, .. } => Some(bundle),
            _ => None,
        }
    }

    /// The flags of the row that opened the bundle.
    pub(crate) fn bundle_flags(&self) -> &[CatalogFlag] {
        match &self.scope {
            Scope::Bundle { flags, .. } => flags,
            _ => &[],
        }
    }

    /// Opens a bundle's skills from its Popular row; focus moves to them.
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

    /// The instructions of the result `key`, if they have been asked for.
    pub(crate) fn instructions(&self, key: &str) -> Option<&InstructionsState> {
        self.instructions.get(key)
    }

    /// Marks the result `key`'s instructions as loading. `false` if they are loading or read, so
    /// each is fetched once; a failed read can be tried again.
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

    /// The result `key`'s instructions were read, or could not be.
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

    /// Back from a bundle, to Popular. Nothing happens outside one.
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

    /// Orders Popular, from its first rows again.
    pub(crate) fn select_sort(&mut self, sort: PopularSort, cx: &mut Context<Self>) {
        if self.sort != sort {
            self.sort = sort;
            self.results_changed();
            self.extra_popular = 0;
            cx.notify();
        }
    }

    /// The pick or plugin whose detail is shown.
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

    /// Scopes the page to `marketplace` (Add from Git found one, or a search result opened it),
    /// with the `flags` of the result that opened it: its plugins replace the picks or results,
    /// and focus moves to them. It is kept for search for the rest of the session.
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

    /// The window switched Library: nothing read for the old one stays (its marketplaces, its
    /// open marketplace or result, an install from it).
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

    /// The marketplace the page is scoped to.
    pub(crate) const fn marketplace(&self) -> Option<&Arc<Marketplace>> {
        match &self.scope {
            Scope::Marketplace { marketplace, .. } => Some(marketplace),
            Scope::Picks | Scope::Search { .. } | Scope::Bundle { .. } => None,
        }
    }

    /// The flags the scoped marketplace's header shows, each once: what its catalog's name
    /// claims, and the flags of the result that opened it.
    pub(crate) fn marketplace_flags(&self) -> Vec<CatalogFlag> {
        match &self.scope {
            Scope::Marketplace {
                marketplace, flags, ..
            } => merged_flags(&marketplace.catalog.flags, flags),
            Scope::Picks | Scope::Search { .. } | Scope::Bundle { .. } => Vec::new(),
        }
    }

    /// The flags a plugin of the scoped marketplace shows, each once:
    /// its own, and those of the result that opened the marketplace.
    pub(crate) fn plugin_flags(&self, plugin: &CatalogPlugin) -> Vec<CatalogFlag> {
        match &self.scope {
            Scope::Marketplace { flags, .. } => merged_flags(&plugin.flags, flags),
            Scope::Picks | Scope::Search { .. } | Scope::Bundle { .. } => plugin.flags.clone(),
        }
    }

    /// The plugins shown as cards, in catalog order: [`MAX_CARDS`] until Show more.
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

    /// How many of the marketplace's plugins Show more would still reveal.
    pub(crate) fn more_plugins(&self) -> usize {
        self.marketplace().map_or(0, |marketplace| {
            marketplace.catalog.plugins.len() - self.plugins().len()
        })
    }

    /// Shows up to [`MAX_CARDS`] more plugins or results (`shown` of them show now); focus
    /// moves to the first one revealed.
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

    /// Shows up to [`MAX_CARDS`] more picks (`shown` of them show now), above Popular or alone;
    /// focus moves to the first one revealed.
    pub(crate) fn show_more_picks(&mut self, shown: usize, cx: &mut Context<Self>) {
        if self.more_picks() > 0 {
            self.extra_picks = shown;
            self.focus = Some(DiscoverFocus::Pick(shown));
            cx.notify();
        }
    }

    /// How many plugins or results show now.
    pub(crate) const fn limit(&self) -> usize {
        match &self.scope {
            Scope::Marketplace { limit, .. }
            | Scope::Search { limit, .. }
            | Scope::Bundle { limit, .. } => *limit,
            Scope::Picks if self.popular() => POPULAR_ROWS + self.extra_popular,
            Scope::Picks => MAX_CARDS + self.extra_picks,
        }
    }

    /// The keys of the cards shown now: plugins when scoped to a marketplace, picks on the
    /// picks, none while searching.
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

    /// The key of the card or result whose detail is shown.
    pub(crate) fn selected_key(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Whether a pick's, plugin's, or search result's detail is shown.
    pub(crate) fn detail_shown(&self) -> bool {
        if self.listing() {
            self.selected.is_some()
        } else {
            self.selected().is_some()
        }
    }

    /// Shows one card's or result's detail in place of the cards or results.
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

    /// Returns to the cards or results.
    pub(crate) fn close_detail(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        cx.notify();
    }

    // -----------------------------------------------------------------------------------------
    // Search (design spec S7b)
    // -----------------------------------------------------------------------------------------

    /// Where the page is now, for the app's history.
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

    /// Returns to a place in history.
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

    /// Back to the page's list, from however deep (Discover chosen again in the sidebar).
    pub(crate) fn return_to_list(&mut self, cx: &mut Context<Self>) {
        self.restore_location(&DiscoverLocation::lists(), cx);
    }

    /// The search's words; empty outside a search.
    pub(crate) fn query(&self) -> &str {
        match &self.scope {
            Scope::Search { query, .. } => query,
            Scope::Picks | Scope::Marketplace { .. } | Scope::Bundle { .. } => "",
        }
    }

    /// Which kind of results a search shows.
    pub(crate) const fn filter(&self) -> ResultFilter {
        self.filter
    }

    /// Shows only `filter`'s kind of results, from the first of them.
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

    /// Whether the page shows search results rather than cards.
    pub(crate) const fn searching(&self) -> bool {
        matches!(self.scope, Scope::Search { .. })
    }

    /// The search field changed: typed words start (or replace) a search, which forgets its open
    /// result and how many results showed; no words go back to the picks. Words typed in a
    /// marketplace or a bundle leave it for the search; the field emptied there (as it is when
    /// one opens) leaves it be. Emptying the field shows every kind of result again.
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

    /// The marketplaces a search looks through: those read this session, then the Library's
    /// own, each once.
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

    /// Starts reading the Library's own marketplace catalogs; `false` when they were read.
    pub(crate) const fn begin_followed_read(&mut self) -> bool {
        if self.followed_read {
            return false;
        }
        self.followed_read = true;
        true
    }

    /// The Library's own marketplace catalogs, read from the git cache.
    pub(crate) fn receive_followed(
        &mut self,
        marketplaces: Vec<Arc<Marketplace>>,
        cx: &mut Context<Self>,
    ) {
        self.followed_marketplaces = marketplaces;
        self.results_changed();
        cx.notify();
    }

    /// The harnesses this user has.
    pub(crate) fn harnesses(&self) -> &[HarnessId] {
        &self.harnesses
    }

    /// Takes the harnesses this user has now.
    pub(crate) fn set_harnesses(&mut self, harnesses: Vec<HarnessId>, cx: &mut Context<Self>) {
        if self.harnesses != harnesses {
            self.harnesses = harnesses;
            cx.notify();
        }
    }

    /// Whether `plugin`'s install commands were just copied.
    pub(crate) fn copied(&self, plugin: &str) -> bool {
        self.copied.as_deref() == Some(plugin)
    }

    /// `plugin`'s install commands were copied: its button says so.
    pub(crate) fn mark_copied(&mut self, plugin: &str, cx: &mut Context<Self>) {
        self.copied = Some(plugin.to_owned());
        cx.notify();
    }

    /// The directory's entries.
    pub(crate) fn directory(&self) -> &[Arc<DirectoryEntry>] {
        &self.directory
    }

    /// Takes the directory's entries.
    pub(crate) fn receive_directory(
        &mut self,
        directory: Vec<Arc<DirectoryEntry>>,
        cx: &mut Context<Self>,
    ) {
        self.directory = directory;
        self.results_changed();
        cx.notify();
    }

    /// The picks catalog, if read.
    pub(crate) fn catalog(&self) -> Option<&Catalog> {
        self.catalog.as_deref()
    }

    /// The picks catalog, shared, for a search ranked off the main thread.
    pub(crate) fn shared_catalog(&self) -> Option<Arc<Catalog>> {
        self.catalog.clone()
    }

    // -----------------------------------------------------------------------------------------
    // Install on a repository result
    // -----------------------------------------------------------------------------------------

    /// Install on a repository result, while it fetches or after it failed.
    pub(crate) const fn install(&self) -> Option<&ResultInstall> {
        self.install.as_ref()
    }

    /// Starts fetching the result `key`'s repository: the fetch, or `None` while another fetch
    /// runs.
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

    /// Whether `fetch` is the fetch Install waits on.
    pub(crate) fn is_installing(&self, fetch: &ResultFetch) -> bool {
        matches!(&self.install, Some(ResultInstall::Fetching { fetch: current, .. }) if current == fetch)
    }

    /// `fetch` ended: the preview or the marketplace opened.
    pub(crate) fn install_ended(&mut self, fetch: &ResultFetch, cx: &mut Context<Self>) {
        if self.is_installing(fetch) {
            self.install = None;
            cx.notify();
        }
    }

    /// `fetch` failed: why, inline on its result's detail, with one recovery.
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

    /// The page let go of Install: a fetch in flight is stopped, and its answer is dropped.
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

    /// One catalog entry for desktop tests, the one shared fixture.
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

    /// A directory of `entries` (kind, owner, repository, name, installs), as a release carries.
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

    /// Loads `directory` and an empty catalog, as the first visit to Discover does.
    fn load(
        picks: &mut DiscoverPicks,
        directory: Vec<Arc<DirectoryEntry>>,
        cx: &mut Context<DiscoverPicks>,
    ) {
        picks.receive_directory(directory, cx);
        picks.receive_catalog(catalog(&[]), cx);
    }

    /// A link opened before Discover was ever shown waits for the directory, then opens the
    /// skill's page among its repository's skills, exactly as a click on Popular would.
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

    /// Once the directory is read, a link opens at once: a repository of its own opens its page
    /// from Popular, and one of several skills opens their list, flagged as a click on its row
    /// would be when its owner imitates a maker's.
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

    /// A link the directory doesn't list says so and leaves the page as it was.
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

    /// Past a page of picks, Show more reveals the rest and moves focus to the first of them;
    /// another category starts from one page again.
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

    /// A marketplace with `count` plugins, all from folders of its repository.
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

    /// A marketplace's follow state is read once per marketplace shown, answers only while that
    /// marketplace is shown, and marks its new plugins; a Follow in flight is marked saving.
    #[gpui::test]
    fn a_marketplace_follow_state_is_read_once_and_marks_new_plugins(cx: &mut TestAppContext) {
        let picks = cx.new(|_| DiscoverPicks::default());
        picks.update(cx, |picks, cx| {
            assert!(picks.begin_follow_read().is_none(), "no marketplace shown");
            picks.show_marketplace(marketplace(3), Vec::new(), cx);
            let shown = picks.begin_follow_read();
            assert!(shown.is_some());
            assert!(picks.begin_follow_read().is_none(), "already being read");
            assert!(picks.follow().is_none(), "not known yet");

            picks.set_follow(
                MarketplaceFollow {
                    key: "github.com/acme/plugins".into(),
                    following: true,
                    new_plugins: std::collections::BTreeSet::from(["tool-2".to_owned()]),
                    saving: false,
                },
                cx,
            );
            assert!(picks.follow().is_some_and(|follow| follow.following));
            assert!(picks.is_new_plugin("tool-2"));
            assert!(!picks.is_new_plugin("tool-1"));
            assert_eq!(
                picks.plugins()[0].name.as_str(),
                "tool-2",
                "new plugins come first"
            );
            assert!(picks.begin_follow_read().is_none(), "read once");

            picks.follow_saving(None, cx);
            assert!(picks.follow().is_some_and(|follow| follow.saving));
            picks.follow_saving(Some(false), cx);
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

    /// Opening a marketplace asks for focus on its plugins, shows `MAX_CARDS` cards with Show
    /// more for the rest, and leaving it resets its detail state and asks for focus on the
    /// picks.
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

    /// A marketplace opened from a search goes back to that search; switching Library forgets
    /// the old Library's marketplaces, its open result, and an install from it.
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
