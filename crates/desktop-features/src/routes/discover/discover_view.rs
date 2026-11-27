//! The Discover page (design spec S7). Its toolbar carries the title and the search field; on a
//! page inside it (a skill, a collection, a marketplace) the crumbs back instead. The page opens
//! with the Kitling picks in category tabs, captioned as reviewed, then Popular, captioned as not:
//! every grid uses the same card (a tile, the name and who made it, two lines of description,
//! then its number and one action). A single skill's action is Install, in one click; a card that
//! stands for several (a collection, a marketplace) shows a chevron and opens its own page, where
//! Install all lives.
//!
//! States: skeleton cards until the catalog is first read; "Offline", or "Couldn't refresh
//! picks" with Try again, in a band under the toolbar with the picks kept; "Nothing here yet"
//! for an empty category. The page observes [`DiscoverPicks`] and reports choices as
//! [`DiscoverViewEvent`]s.
//!
//! Scoped to a marketplace (Add from Git found one, or its card was opened), the page shows its
//! plugins as a list, [`MAX_CARDS`] at a time: the repository heads the page, the catalog's own
//! name is one muted line with its flags, a plugin from a source Kitling does not fetch says
//! which harness it needs, and Install installs it the same way. Flag and Not imported reasons
//! are tooltips and also each control's accessible description, and each is a Tab stop, so the
//! keyboard and `VoiceOver` reach them. Focus follows the page: to the first plugin when a
//! marketplace opens, to the picks when it closes (a crumb, or Escape with no detail open).
//!
//! A skill's or plugin's page has two columns: its name, description, and instructions; and a
//! side panel with Install, where it goes, whether Kitling reviewed it, and its facts.
//!
//! Search (design spec S7b) is drawn by `discover_search_view`: the field in the toolbar searches
//! locally, and the results replace the lists.

use super::discover_layout::{DetailPage, RowParts, TileSize, Trust};
use super::discover_picks::{
    DiscoverFocus, DiscoverPicks, InstructionsState, MAX_CARDS, PicksRefresh, Selected,
};
use super::discover_presenters::{
    ADDED, CATEGORIES, CHECK_PLUGINS, COPIED, COPY_COMMAND, COULDNT_LOAD, COULDNT_REFRESH,
    CardNumber, DISCOVER, FOLLOW, IN_LIBRARY, IN_YOUR_LIBRARY, INSTALL, KITLING_PICKS,
    LOADING_PICKS, NAME_IN_LIBRARY, NEW, NOTHING_HERE, OPEN_IN_LIBRARY, PLUGINS, PluginFit,
    REFRESH_PICKS, REFRESHING_PICKS, REVIEWED_BY_KITLING, SEARCH_LABEL, SEARCH_PLACEHOLDER,
    UNFOLLOW, flag_pills_by_label, follow_caption, follow_label, install_commands, install_label,
    install_plugin_label, install_target, marketplace_address, marketplace_name, marketplace_title,
    on_github, pick_line, pick_name, pick_provenance, plugin_address, plugin_collection_line,
    plugin_fit, plugin_kind, plugin_line, plugin_name, plugin_page, plugins_count, results_crumb,
    show_more_label, source_link_label, unreadable_line, without_title,
};
use super::discover_search::{
    DiscoverResult, LocalCatalogs, ResultFilter, bundle_results, local_results, pick_in_library,
    popular_results,
};
use crate::actions::{
    CloseDiscoverDetail, SelectNextResource, SelectPreviousResource, SelectResourceLeft,
    SelectResourceRight,
};
use crate::debounce::Debounced;
use crate::features::collection_route::search_field;
use crate::routes::library::git_sheet_preview::PluginRef;
use crate::routes::library::install_sheet_presenters::{INSTALL_BUSY, RETRY};

/// Discover's band while offline: what still shows, and what waits for a connection.
pub(super) const OFFLINE_DETAIL: &str =
    "Offline. Showing the list Kitling last saw; installing waits for a connection.";
use crate::routes::library::sources_state::{SourcesState, follows_plugin};
use desktop_ui::primitives::button::{
    ButtonRole, GITHUB_ICON_PATH, REFRESH_ICON_PATH, button as app_button, icon_button,
};
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::primitives::selectable_surface::{SelectableSurface as _, SurfaceFill};
use desktop_ui::primitives::status::muted_line;
use desktop_ui::primitives::status::{Tone, badge, icon_badge};
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::tokens::{RESOURCE_GRID_COLUMNS_U16, WINDOW_TOOLBAR_HEIGHT};
use domain::catalog::{CatalogCategory, CatalogEntry};
use domain::identifiers::ResourceId;
use domain::trust::visible_text;
use domain::upstream::ProposedSource;
use engine::marketplace::{CatalogFlag, CatalogPlugin};
use engine::upstream::UpstreamSourceStatus;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable as _, Render, Role,
    SharedString, Subscription, Task, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::Button,
    h_flex,
    input::{InputEvent, InputState},
    scroll::ScrollableElement as _,
    skeleton::Skeleton,
    spinner::Spinner,
    tab::{Tab, TabBar},
    text::TextViewState,
    tooltip::Tooltip,
    v_flex,
};
use runtime::discovery::Bundle;
use runtime::sources::Marketplace;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// A source's address as shown, and the web page it links to, when it has one.
pub(super) struct SourceAddress {
    pub(super) text: String,
    pub(super) page: Option<String>,
}

/// Install on a repository result: the repository to fetch anonymously, the result it came from,
/// and the flags its row showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RepositoryInstall {
    /// The result's key, whose Install shows busy while the fetch runs.
    pub(crate) key: String,
    pub(crate) source: ProposedSource,
    pub(crate) flags: Vec<CatalogFlag>,
}

/// A Discover page choice the shell applies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DiscoverViewEvent {
    /// Read a listed skill's instructions for its detail (also Retry). The result's key names it.
    ReadInstructions(String, Arc<runtime::discovery::DirectoryEntry>),
    /// Install a pick in one click.
    Install(Box<CatalogEntry>),
    /// Refresh the picks (⟳, and Retry after a failure). Always fetches.
    Refresh,
    /// Install one plugin of the marketplace shown in one click.
    InstallPlugin(Box<PluginRef>),
    /// Fetch a repository result's repository anonymously and preview it (or browse it, for a
    /// marketplace); also its Retry.
    InstallRepository(Box<RepositoryInstall>),
    /// Show Discover scoped to a marketplace result, with the result's flags.
    OpenMarketplace(Arc<Marketplace>, Vec<CatalogFlag>),
    /// Follow or unfollow the marketplace shown.
    ToggleFollow,
    /// A failed install's recovery that edits the address: Add from Git, filled in, with the
    /// result's flags.
    AddFromGit(Box<RepositoryInstall>),
    /// Open in Library, on the page of something the Library has: shows it there.
    OpenInLibrary(ResourceId),
}

/// A list row's text: its title, the muted part beside it, the line under it, and what its button
/// says aloud.
pub(super) struct RowText {
    pub(super) name: String,
    /// Who made it, or what it is, under the name.
    pub(super) sub: Option<String>,
    pub(super) meta: Option<CardNumber>,
    pub(super) line: String,
    pub(super) label: String,
}

/// A card's least height: its tile row, two lines of description, and its footer. One with a
/// failed install grows to hold it.
const CARD_HEIGHT: f32 = 136.;
/// The line height of a card's description, so two lines fit the card.
const DESCRIPTION_LINE_HEIGHT: f32 = 16.;

/// A card's footer: the height of the button it may hold.
const CARD_FOOTER_HEIGHT: f32 = 28.;

/// The window width below which the grid drops to two columns, and to one.
const THREE_COLUMNS_FROM: f32 = 1040.;
/// The width of a detail's text, for reading.
pub(super) const DETAIL_WIDTH: f32 = 680.;
/// Follow's width, Follow or Unfollow, so the source link beside it never moves.
const FOLLOW_WIDTH: f32 = 96.;
const TWO_COLUMNS_FROM: f32 = 760.;

/// The key context that binds Escape to [`CloseDiscoverDetail`] while a detail, a marketplace,
/// or a search shows.
pub(crate) const DISCOVER_DETAIL_CONTEXT: &str = "DiscoverDetail";

/// The key context of the search results, where the arrow keys move between rows.
pub(crate) const DISCOVER_RESULTS_CONTEXT: &str = "DiscoverResults";

/// The picks' results revision and the sources' generation that results were built at.
type ResultsAt = (u64, u64);

/// Results built for one state of the picks and the sources.
struct BuiltResults {
    at: ResultsAt,
    /// Whether they rank a search: they stay on screen while a newer query ranks.
    search: bool,
    results: Rc<Vec<DiscoverResult>>,
}

/// The Discover page view.
pub(crate) struct DiscoverView {
    pub(super) picks: Entity<DiscoverPicks>,
    /// The Library's sources, for "Added".
    pub(super) sources: Entity<SourcesState>,
    scroll: gpui::ScrollHandle,
    /// Lets the toolbar row, which takes the window titlebar's place, drag the window.
    pub(super) window_drag: WindowDrag,
    /// The page itself: holds focus without drawing a ring, so Escape still reaches the page when
    /// nothing else on it should have focus.
    pub(super) page_focus: FocusHandle,
    /// ⟳, focused on the way back to the picks when no pick card shows.
    refresh_focus: FocusHandle,
    /// A detail's Install, so focus leaves it for Back when it turns into "Added".
    pub(super) install_focus: FocusHandle,
    /// Whether this render drew an Install that tracks `install_focus`.
    pub(super) install_drawn: Cell<bool>,
    /// The grid's columns this render, from the window's width.
    columns: Cell<u16>,
    /// Each card's or result row's open button, by its key, so closing a detail returns focus
    /// to the item that opened it.
    pub(super) item_focus: HashMap<String, FocusHandle>,
    /// The card or result whose detail is open.
    opened_from: Option<String>,
    /// A detail closed by itself while it had focus: focus goes back to the list on the next
    /// render.
    rescue_focus: bool,
    /// The search field.
    pub(super) search: Entity<InputState>,
    /// The open skill's instructions, as Markdown.
    pub(super) instructions_text: Entity<TextViewState>,
    /// What `instructions_text` holds, so it is parsed once.
    instructions_shown: Option<Arc<runtime::discovery::Instructions>>,
    /// The results last built: rebuilt when what they are computed from changes (the picks'
    /// revision, or the sources).
    results: Option<BuiltResults>,
    /// The search being ranked in the background, and the state it ranks. Replacing it drops
    /// the older ranking.
    ranking: Option<(ResultsAt, Task<()>)>,
    /// Holds the typed query until typing pauses.
    query_debounce: Debounced,
    /// Whether the field holds words the debounce has not yet given the picks.
    query_pending: bool,
    /// The query this view last gave the picks, so a query changed elsewhere is told apart.
    applied_query: String,
    _observe: [Subscription; 3],
}

impl EventEmitter<DiscoverViewEvent> for DiscoverView {}

/// A pill or label whose reason is a tooltip: a Tab stop whose accessible description carries
/// the reason, so the keyboard and `VoiceOver` reach it too.
pub(super) fn with_reason(
    id: SharedString,
    label: impl Into<SharedString>,
    reason: String,
    content: AnyElement,
) -> AnyElement {
    let label = label.into();
    let tip: SharedString = reason.into();
    div()
        .id(id)
        .test_support()
        .focusable()
        .tab_stop(true)
        .role(Role::Label)
        .aria_label(label)
        .aria_description(tip.clone())
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(content)
        .into_any_element()
}

/// One flag pill per label, reasons included (the tooltip and accessible description, shown
/// nowhere else): Discover's cards, results, and details.
/// What Install all on `bundle` asks for: its whole repository, under the bundle's own key.
pub(super) fn bundle_install(bundle: &Bundle, flags: &[CatalogFlag]) -> RepositoryInstall {
    RepositoryInstall {
        key: format!("bundle-{}", bundle.identity().to_ascii_lowercase()),
        source: bundle.source.clone(),
        flags: flags.to_vec(),
    }
}

pub(crate) fn flag_pills(id: &str, flags: &[CatalogFlag]) -> Vec<AnyElement> {
    flag_pills_by_label(flags)
        .into_iter()
        .enumerate()
        .map(|(index, (pill, reason))| {
            let id = format!("{id}-flag-{index}");
            with_reason(
                SharedString::from(format!("{id}-pill")),
                pill,
                reason,
                badge(SharedString::from(id), pill, Tone::Warning).into_any_element(),
            )
        })
        .collect()
}

/// A muted status line announced as it changes: an offline or failed refresh or search, a
/// count, a pause.
pub(super) fn status_line(id: &'static str, label: String, text: String, cx: &App) -> AnyElement {
    muted_line(id, text, cx)
        .role(Role::Status)
        .aria_label(label)
        .into_any_element()
}

/// The spinner of work that ran past 300 ms, with its accessible label.
pub(super) fn spinner(label: &'static str) -> AnyElement {
    Spinner::new()
        .small()
        .accessibility_label(label)
        .into_any_element()
}

impl DiscoverView {
    /// The search field, which Find (⌘F) focuses.
    pub(crate) fn search_input(&self) -> Entity<InputState> {
        self.search.clone()
    }

    pub(crate) fn new(
        picks: Entity<DiscoverPicks>,
        sources: Entity<SourcesState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe_sources = cx.observe(&sources, |_: &mut Self, _, cx| cx.notify());
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(SEARCH_PLACEHOLDER));
        let observe_search = cx.subscribe_in(
            &search,
            window,
            |this: &mut Self, search: &Entity<InputState>, event, window, cx| match event {
                InputEvent::Change => {
                    // The picks take the words once typing pauses, so a burst of keys is ranked
                    // for its first and last words only.
                    this.query_pending = true;
                    let search = search.clone();
                    this.query_debounce.schedule_input(cx, move |this, cx| {
                        this.query_pending = false;
                        let query = search.read(cx).value().to_string();
                        this.picks
                            .update(cx, |picks, cx| picks.set_query(&query, cx));
                        this.applied_query = this.picks.read(cx).query().to_owned();
                    });
                }
                // The results follow the words as they are typed; Enter moves to the first.
                InputEvent::PressEnter { .. } => this.focus_result(0, window, cx),
                _ => {}
            },
        );
        let observe = cx.observe_in(&picks, window, |this: &mut Self, picks, window, cx| {
            this.show_instructions(cx);
            // A detail opened from history asks too, not only one opened from a card.
            this.read_selected_instructions(cx);
            // The query changed elsewhere (Escape, history, a search opened from elsewhere): it
            // replaces words still waiting for the debounce.
            if picks.read(cx).query() != this.applied_query {
                this.applied_query = picks.read(cx).query().to_owned();
                this.query_debounce.cancel();
                this.query_pending = false;
            }
            // While typed words wait for the debounce, the field is ahead of the picks and keeps
            // them.
            let pending = this.query_pending;
            // The page no longer shows a search (history returned to the lists, or a marketplace
            // or bundle opened): the field no longer holds one.
            if !pending && !picks.read(cx).searching() && !this.search.read(cx).value().is_empty() {
                this.search
                    .update(cx, |field, cx| field.set_value("", window, cx));
            }
            // A search opened from elsewhere shows its words in the field.
            let query = picks.read(cx).query().to_owned();
            let typed = this
                .search
                .read(cx)
                .value()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if !pending && picks.read(cx).searching() && typed != query {
                this.search
                    .update(cx, |field, cx| field.set_value(query, window, cx));
            }
            // The open detail closed by itself (a new query, a refresh that removed its pick):
            // if focus was in it, it goes back to the list on the next render.
            if this.opened_from.is_some() && !picks.read(cx).detail_shown() {
                this.rescue_focus |= this.focus_in_detail(window);
                if !this.rescue_focus {
                    this.opened_from = None;
                }
            }
            cx.notify();
        });
        let applied_query = picks.read(cx).query().to_owned();
        Self {
            picks,
            sources,
            scroll: gpui::ScrollHandle::new(),
            window_drag: WindowDrag::default(),
            page_focus: cx.focus_handle(),
            refresh_focus: cx.focus_handle(),
            install_focus: cx.focus_handle(),
            install_drawn: Cell::new(false),
            columns: Cell::new(RESOURCE_GRID_COLUMNS_U16),
            item_focus: HashMap::new(),
            opened_from: None,
            rescue_focus: false,
            search,
            instructions_text: cx.new(|cx| TextViewState::markdown("", cx)),
            instructions_shown: None,
            results: None,
            ranking: None,
            query_debounce: Debounced::default(),
            query_pending: false,
            applied_query,
            _observe: [observe, observe_sources, observe_search],
        }
    }

    /// Puts the open skill's instructions in the text view, when they have arrived.
    fn show_instructions(&mut self, cx: &mut Context<Self>) {
        let picks = self.picks.read(cx);
        let Some(InstructionsState::Loaded(read)) =
            picks.selected_key().and_then(|key| picks.instructions(key))
        else {
            return;
        };
        if self
            .instructions_shown
            .as_ref()
            .is_some_and(|shown| Arc::ptr_eq(shown, read))
        {
            return;
        }
        let read = Arc::clone(read);
        self.instructions_text.update(cx, |state, cx| {
            state.set_text(without_title(&read.text), cx);
        });
        self.instructions_shown = Some(read);
    }

    /// Whether keyboard focus is on a detail's own control.
    fn focus_in_detail(&self, window: &Window) -> bool {
        self.page_focus.is_focused(window) || self.install_focus.is_focused(window)
    }

    /// Asks for the open detail's instructions when nothing has asked yet.
    fn read_selected_instructions(&mut self, cx: &mut Context<Self>) {
        let picks = self.picks.read(cx);
        let unread = picks
            .selected_key()
            .filter(|key| picks.instructions(key).is_none())
            .map(str::to_owned);
        if let Some(key) = unread {
            self.read_instructions(&key, cx);
        }
    }

    /// The results the page shows: a search's (matching picks first, then the rest), a bundle's,
    /// or Popular's. A search is ranked in the background ([`Self::rank`]); until it lands the
    /// last search's results stay, or none fresh from the lists.
    pub(super) fn results(&mut self, cx: &Context<Self>) -> Rc<Vec<DiscoverResult>> {
        // The results follow the sources' list, not their checks and actions in flight.
        let at = (
            self.picks.read(cx).results_revision(),
            self.sources.read(cx).statuses_revision(),
        );
        if let Some(built) = &self.results
            && built.at == at
        {
            return Rc::clone(&built.results);
        }
        if self.picks.read(cx).searching() {
            if self
                .ranking
                .as_ref()
                .is_none_or(|(ranking, _)| *ranking != at)
            {
                self.rank(at, cx);
            }
            return self
                .results
                .as_ref()
                .filter(|built| built.search)
                .map_or_else(|| Rc::new(Vec::new()), |built| Rc::clone(&built.results));
        }
        self.ranking = None;
        let picks = self.picks.read(cx);
        let marketplaces = picks.marketplaces();
        let catalogs = LocalCatalogs {
            picks: picks.catalog(),
            sources: self.sources.read(cx).statuses(),
            marketplaces: &marketplaces,
            directory: picks.directory(),
        };
        let results = picks.bundle().map_or_else(
            || {
                if picks.popular() {
                    popular_results(catalogs, picks.sort())
                } else {
                    Vec::new()
                }
            },
            |bundle| bundle_results(bundle, catalogs),
        );
        let results = Rc::new(results);
        self.results = Some(BuiltResults {
            at,
            search: false,
            results: Rc::clone(&results),
        });
        results
    }

    /// Ranks the query against every catalog off the main thread, the slowest step of a search,
    /// so drawing never waits on it. The results apply when they land, unless a newer query or
    /// a sources change started another ranking first.
    fn rank(&mut self, at: ResultsAt, cx: &Context<Self>) {
        let picks = self.picks.read(cx);
        let query = picks.query().to_owned();
        let catalog = picks.shared_catalog();
        let marketplaces = picks.marketplaces();
        let directory = picks.directory().to_vec();
        let filter = picks.filter();
        let sources = self.sources.read(cx).statuses().to_vec();
        let ranked = cx.background_spawn(async move {
            let mut results = local_results(
                &query,
                LocalCatalogs {
                    picks: catalog.as_deref(),
                    sources: &sources,
                    marketplaces: &marketplaces,
                    directory: &directory,
                },
            );
            results.retain(|result| filter.keeps(result));
            results
        });
        let apply = cx.spawn(async move |this, cx| {
            let results = ranked.await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .ranking
                    .as_ref()
                    .is_some_and(|(ranking, _)| *ranking == at)
                {
                    this.ranking = None;
                    this.results = Some(BuiltResults {
                        at,
                        search: true,
                        results: Rc::new(results),
                    });
                    // A detail opened before its search ranked (from history) asks for its
                    // instructions now that its result is here.
                    this.read_selected_instructions(cx);
                    cx.notify();
                }
            });
        });
        self.ranking = Some((at, apply));
    }

    /// Whether a search is still being ranked, so an empty list does not yet mean no matches.
    pub(super) const fn ranking(&self) -> bool {
        self.ranking.is_some()
    }

    /// Opens a card's or result's detail. From the keyboard, focus moves to its action; from the
    /// pointer it rests on the page, since a ring there would mark nothing the person chose.
    pub(super) fn open_detail(&mut self, key: String, window: &mut Window, cx: &mut Context<Self>) {
        self.picks
            .update(cx, |picks, cx| picks.open_detail(key.clone(), cx));
        self.opened_from = Some(key);
        if window.last_input_was_keyboard() {
            self.install_focus.focus(window, cx);
        } else {
            self.page_focus.focus(window, cx);
        }
    }

    /// Closes the detail (Escape) and, from the keyboard, returns focus to the item that opened it.
    fn close_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picks.update(cx, DiscoverPicks::close_detail);
        self.rescue_focus = false;
        if !window.last_input_was_keyboard() {
            self.opened_from = None;
            self.page_focus.focus(window, cx);
        } else if let Some(focus) = self
            .opened_from
            .take()
            .and_then(|key| self.item_focus.get(&key))
        {
            focus.focus(window, cx);
        }
    }

    /// Escape: closes the detail; with none open, leaves a marketplace, else leaves the search
    /// for the picks with the field emptied.
    pub(super) fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picks = self.picks.read(cx);
        if picks.detail_shown() {
            self.close_detail(window, cx);
        } else if picks.marketplace().is_some() {
            self.picks.update(cx, DiscoverPicks::leave_marketplace);
        } else if picks.bundle().is_some() {
            self.picks.update(cx, DiscoverPicks::leave_bundle);
        } else if picks.searching() {
            self.search
                .update(cx, |field, cx| field.set_value("", window, cx));
            self.picks.update(cx, DiscoverPicks::clear_query);
        }
    }

    /// Moves focus to the `index`th result row shown, if there is one.
    pub(super) fn focus_result(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let results = self.results(cx);
        if let Some(handle) = results
            .get(index)
            .and_then(|result| self.item_focus.get(&result.key))
        {
            handle.focus(window, cx);
        }
    }

    /// The arrow keys in the results: focus moves `step` cards (a row of the grid is as many
    /// cards as it has columns), and stays put at the edges.
    fn step_result(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let results = self.results(cx);
        let shown = results.len().min(self.picks.read(cx).limit());
        let current = results[..shown].iter().position(|result| {
            self.item_focus
                .get(&result.key)
                .is_some_and(|handle| handle.is_focused(window))
        });
        let next = current.map_or(0, |index| {
            index
                .checked_add_signed(step)
                .filter(|next| *next < shown)
                .unwrap_or(index)
        });
        self.focus_result(next, window, cx);
    }

    /// How many cards ↑ and ↓ move: a row of the grid, or one row of a collection's list.
    fn row_step(&self, cx: &App) -> isize {
        if self.picks.read(cx).bundle().is_some() {
            1
        } else {
            isize::from(i16::try_from(self.columns.get()).unwrap_or(1))
        }
    }

    /// Moves focus where the page asked, once: the items shown now have their handles. Called
    /// while drawing, so the move waits for the frame to finish (see [`Self::focus_after_draw`]).
    fn apply_focus(
        &self,
        target: Option<DiscoverFocus>,
        shown: &[String],
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = target else {
            return;
        };
        let listing = self.picks.read(cx).listing();
        let item = |index: usize| {
            shown
                .get(index)
                .and_then(|key| self.item_focus.get(key))
                .cloned()
        };
        let field = || self.search.read(cx).focus_handle(cx);
        let pick = |index: usize| {
            self.picks
                .read(cx)
                .picks()
                .get(index)
                .and_then(|entry| self.item_focus.get(entry.id.as_str()))
                .cloned()
        };
        let handle = match target {
            DiscoverFocus::Marketplace => item(0).unwrap_or_else(|| self.page_focus.clone()),
            DiscoverFocus::Pick(index) => {
                let Some(handle) = pick(index) else {
                    return;
                };
                handle
            }
            DiscoverFocus::Picks if listing => pick(0).or_else(|| item(0)).unwrap_or_else(field),
            DiscoverFocus::Picks => item(0).unwrap_or_else(|| self.refresh_focus.clone()),
            DiscoverFocus::Item(index) => {
                let Some(handle) = item(index) else {
                    return;
                };
                handle
            }
            DiscoverFocus::Search => field(),
        };
        Self::focus_after_draw(handle, window, cx);
    }

    /// Focuses `handle` once the frame being drawn is done. GPUI reports focus to assistive
    /// technology while it paints, so focus moved by a render mid-frame would be reported twice.
    fn focus_after_draw(handle: FocusHandle, window: &Window, cx: &mut Context<Self>) {
        window.defer(cx, move |window, cx| handle.focus(window, cx));
    }

    pub(super) fn heading(text: impl Into<SharedString>) -> AnyElement {
        let text = text.into();
        div()
            .id("discover-title")
            .test_support()
            .role(Role::Heading)
            .aria_label(text.clone())
            .text_xl()
            .font_semibold()
            .child(text)
            .into_any_element()
    }

    pub(super) fn added(id: &str) -> AnyElement {
        icon_badge(
            SharedString::from(format!("{id}-added")),
            ADDED,
            Tone::Success,
            IconName::Check,
        )
        .into_any_element()
    }

    /// What shows in Install's place once the Library has it: on its page, Open in Library (the
    /// first of its Resources, from the source `holds` finds), which keeps Install's focus; on a
    /// card, or with no Resource to show, "Added".
    pub(super) fn in_library(
        &self,
        id: &str,
        role: ButtonRole,
        holds: impl Fn(&UpstreamSourceStatus) -> bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let resource = matches!(role, ButtonRole::Primary)
            .then(|| {
                self.sources
                    .read(cx)
                    .statuses()
                    .iter()
                    .filter(|status| holds(status))
                    .find_map(|status| status.members.first())
                    .map(|member| member.resource_id.clone())
            })
            .flatten();
        let Some(resource) = resource else {
            return Self::added(id);
        };
        self.open_in_library(id, resource, cx)
    }

    /// Open in Library on the page of something the Library has: shows `resource` there, and
    /// keeps Install's focus.
    fn open_in_library(&self, id: &str, resource: ResourceId, cx: &Context<Self>) -> AnyElement {
        self.install_drawn.set(true);
        app_button(
            SharedString::from(format!("{id}-open-library")),
            ButtonRole::Neutral,
        )
        .label(OPEN_IN_LIBRARY)
        .track_focus(&self.install_focus)
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.emit(DiscoverViewEvent::OpenInLibrary(resource.clone()));
        }))
        .into_any_element()
    }

    /// A card's "In your Library", in Install's place, for a skill whose name a Skill of the
    /// Library has though no source of the Library holds it ([`Self::named_in_library`]).
    pub(super) fn in_your_library(id: &str) -> AnyElement {
        badge(
            SharedString::from(format!("{id}-in-library")),
            IN_YOUR_LIBRARY,
            Tone::Neutral,
        )
        .into_any_element()
    }

    /// The page of a skill whose name the Library's Skill `resource` has, though no source of
    /// the Library holds it (adopted from an AI tool's folder, or written here): Open in Library
    /// first, keeping Install's focus, then `install`, a neutral Install whose install asks
    /// Keep yours or Replace before anything is added, so it never duplicates the skill.
    pub(super) fn named_in_library(
        &self,
        id: &str,
        resource: ResourceId,
        install: AnyElement,
        cx: &Context<Self>,
    ) -> AnyElement {
        h_flex()
            .gap(px(8.))
            .items_center()
            .flex_wrap()
            .child(self.open_in_library(id, resource, cx))
            .child(install)
            .into_any_element()
    }

    /// What a page says under its Install: that the Library has it (`added`), that the Library
    /// has a skill of its name (`named`: Install asks before anything replaces it), or where an
    /// install goes.
    pub(super) fn install_caption(&self, added: bool, named: bool, cx: &App) -> String {
        if added {
            IN_LIBRARY.to_owned()
        } else if named {
            NAME_IN_LIBRARY.to_owned()
        } else {
            install_target(self.picks.read(cx).harnesses())
        }
    }

    /// Whether Install under `key` is installing, so its button shows busy.
    fn installing(&self, key: &str, cx: &App) -> bool {
        matches!(
            self.picks.read(cx).install(),
            Some(super::discover_picks::ResultInstall::Fetching { key: busy, .. }) if busy == key
        )
    }

    /// Install, or "Added" once the Library has the pick. Primary only on a detail, where it
    /// is the page's one action; cards stay neutral. A pick whose name a Skill of the Library has
    /// shows "In your Library" on its card, and Open in Library before Install on its page.
    pub(super) fn pick_control(
        &self,
        entry: &CatalogEntry,
        id: &str,
        role: ButtonRole,
        cx: &Context<Self>,
    ) -> AnyElement {
        if self.sources.read(cx).has_pick(&entry.id) {
            let pick = entry.id.clone();
            return self.in_library(
                id,
                role,
                |status| {
                    matches!(
                        &status.source.kind,
                        domain::upstream::UpstreamSourceKind::KitlingCatalog { entry } if *entry == pick
                    )
                },
                cx,
            );
        }
        let primary = matches!(role, ButtonRole::Primary);
        let named = pick_in_library(self.sources.read(cx), entry).cloned();
        if named.is_some() && !primary {
            return Self::in_your_library(id);
        }
        let install = entry.clone();
        let busy = self.installing(
            &super::discover_picks::pick_install_key(entry.id.as_str()),
            cx,
        );
        let button = app_button(
            SharedString::from(format!("{id}-install")),
            if named.is_some() {
                ButtonRole::Neutral
            } else {
                role
            },
        )
        .label(if busy { INSTALL_BUSY } else { INSTALL })
        .loading(busy)
        .accessibility_label(install_label(entry))
        .when(primary && named.is_none(), |button| {
            self.install_drawn.set(true);
            button.track_focus(&self.install_focus)
        })
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.emit(DiscoverViewEvent::Install(Box::new(install.clone())));
        }))
        .into_any_element();
        match named {
            Some(resource) => self.named_in_library(id, resource, button, cx),
            None => button,
        }
    }

    /// Copy command, for a plugin only an active harness's own installer can take: Kitling
    /// never runs the command. Nothing for a harness this user does not have, since that would
    /// not be a way forward.
    fn copy_command(
        &self,
        marketplace: &Marketplace,
        plugin: &CatalogPlugin,
        id: &str,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let PluginFit::Needs { harness, .. } = plugin_fit(marketplace, plugin) else {
            return None;
        };
        let picks = self.picks.read(cx);
        if !picks.harnesses().contains(&harness) {
            return None;
        }
        let commands = install_commands(marketplace, plugin)?;
        let name = plugin.name.to_string();
        let copied = picks.copied(&name);
        let state = self.picks.clone();
        Some(
            app_button(
                SharedString::from(format!("{id}-copy")),
                ButtonRole::Neutral,
            )
            .label(if copied { COPIED } else { COPY_COMMAND })
            .when(copied, |button| button.icon(IconName::Check))
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(commands.clone()));
                state.update(cx, |picks, cx| picks.mark_copied(&name, cx));
            })
            .into_any_element(),
        )
    }

    /// A plugin's fit line, when something is missing: a Tab stop whose reason is its tooltip
    /// and accessible description.
    pub(super) fn fit_line(
        marketplace: &Marketplace,
        plugin: &CatalogPlugin,
        id: &str,
        cx: &App,
    ) -> Option<AnyElement> {
        plugin_fit(marketplace, plugin)
            .line()
            .map(|(line, reason)| {
                with_reason(
                    SharedString::from(format!("{id}-fit")),
                    line.clone(),
                    reason,
                    muted_line(SharedString::from(format!("{id}-fit-text")), line, cx)
                        .into_any_element(),
                )
            })
    }

    /// Why a plugin's fit line says what it does, written out on its page.
    pub(super) fn fit_reason(
        marketplace: &Marketplace,
        plugin: &CatalogPlugin,
        id: &str,
        cx: &App,
    ) -> Option<AnyElement> {
        plugin_fit(marketplace, plugin).line().map(|(_, reason)| {
            muted_line(SharedString::from(format!("{id}-fit-reason")), reason, cx)
                .into_any_element()
        })
    }

    /// Install, "Added" (the Library has this plugin, through any catalog), or, when Kitling
    /// cannot fetch it, Copy command or nothing. Install shows busy while it installs.
    pub(super) fn plugin_control(
        &self,
        marketplace: &Arc<Marketplace>,
        plugin: &CatalogPlugin,
        flags: Vec<CatalogFlag>,
        id: &str,
        role: ButtonRole,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(kind) = plugin_kind(marketplace, plugin) else {
            return self
                .copy_command(marketplace, plugin, id, cx)
                .unwrap_or_else(|| div().into_any_element());
        };
        if self.sources.read(cx).has_plugin(&kind) {
            return self.in_library(
                id,
                role,
                |status| follows_plugin(std::slice::from_ref(status), &kind),
                cx,
            );
        }
        let install = PluginRef {
            marketplace: Arc::clone(marketplace),
            plugin: plugin.name.clone(),
            flags,
        };
        let busy = self.installing(
            &super::discover_picks::plugin_install_key(plugin.name.as_str()),
            cx,
        );
        app_button(SharedString::from(format!("{id}-install")), role)
            .label(if busy { INSTALL_BUSY } else { INSTALL })
            .loading(busy)
            .accessibility_label(install_plugin_label(plugin))
            .when(matches!(role, ButtonRole::Primary), |button| {
                self.install_drawn.set(true);
                button.track_focus(&self.install_focus)
            })
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(DiscoverViewEvent::InstallPlugin(Box::new(install.clone())));
            }))
            .into_any_element()
    }

    /// A card's first row: its tile, then its name over who made it or what it is.
    fn card_header(name: String, sub: Option<String>, cx: &App) -> AnyElement {
        h_flex()
            .min_w_0()
            .gap(px(10.))
            .items_center()
            .child(Self::tile(&name, TileSize::Card, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .text_sm()
                            .font_semibold()
                            .truncate()
                            .child(name),
                    )
                    .children(sub.map(|sub| {
                        div()
                            .min_w_0()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(sub)
                    })),
            )
            .into_any_element()
    }

    /// One card of any grid: its tile, name, and who made it or what it is; two lines of
    /// description (or a failed install in their place) and a plugin's fit line; then one footer
    /// for every card: on the left its pills and its number, on the right its one action (Install,
    /// its state, or the chevron of a card that opens a page of several). The card itself opens
    /// it: a Tab stop that Enter activates.
    pub(super) fn list_row(
        &self,
        id: &str,
        key: &str,
        text: RowText,
        parts: RowParts,
        open: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        let RowParts {
            fit,
            leading,
            action,
            below,
        } = parts;
        let focus = self.item_focus.get(key).cloned();
        let muted = cx.theme().muted_foreground;
        div()
            .id(SharedString::from(format!("{id}-open")))
            .test_support()
            // It opens the item's page, so assistive technology announces it as a link, not a
            // plain group; its Install stays a button of its own.
            .role(Role::Link)
            .aria_label(text.label)
            .when_some(focus, |this, focus| this.track_focus(&focus.tab_stop(true)))
            .flex()
            .flex_col()
            .gap_2()
            .min_w_0()
            .min_h(px(CARD_HEIGHT))
            .px_4()
            .py_3()
            .selectable_surface(SurfaceFill::Flush, false, false, cx)
            .on_click(cx.listener(move |this, _, window, cx| open(this, window, cx)))
            .child(Self::card_header(text.name, text.sub, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .gap_1()
                    .text_xs()
                    .text_color(muted)
                    .map(|this| match below {
                        Some(below) => this.child(below),
                        None => this
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .line_height(px(DESCRIPTION_LINE_HEIGHT))
                                    .line_clamp(2)
                                    .text_ellipsis()
                                    .child(text.line),
                            )
                            .children(fit),
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    // A button's height with or without one, so neighbours' numbers line up.
                    .min_h(px(CARD_FOOTER_HEIGHT))
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .children(
                                leading
                                    .into_iter()
                                    .map(|pill| div().flex_shrink_0().child(pill)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .children(text.meta.map(|meta| Self::stat(&meta, cx))),
                            ),
                    )
                    .children(action.map(|action| {
                        // A control does only its own thing: its press never reaches the card.
                        div()
                            .flex_shrink_0()
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .child(action)
                    })),
            )
            .into_any_element()
    }

    /// Cards in the Library's grid, as many columns as the window has room for.
    pub(super) fn card_grid(
        &self,
        id: &'static str,
        cards: impl IntoIterator<Item = AnyElement>,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(id)
            .grid()
            .grid_cols(self.columns.get())
            .gap_3()
            .w_full()
            .children(cards)
    }

    /// Opens a source's web page in the browser: the GitHub mark on GitHub, else an outward arrow.
    /// A Tab stop whose tooltip and accessible name give the real address, in full.
    pub(super) fn source_link(
        id: impl Into<gpui::ElementId>,
        address: &str,
        page: String,
        cx: &App,
    ) -> AnyElement {
        let icon = if on_github(&page) {
            Icon::empty().path(GITHUB_ICON_PATH)
        } else {
            Icon::new(IconName::ExternalLink)
        };
        icon_button(id, source_link_label(address), icon, cx)
            .on_click(move |_, _, cx| cx.open_url(&page))
            .into_any_element()
    }

    /// Where a pick's source link goes.
    pub(super) fn pick_address(entry: &CatalogEntry) -> SourceAddress {
        SourceAddress {
            text: visible_text(&entry.source.identity()),
            page: Some(entry.source.web_page()),
        }
    }

    fn pick_row(&self, entry: &CatalogEntry, cx: &Context<Self>) -> AnyElement {
        let id = format!("discover-pick-{}", entry.id);
        let name = pick_name(entry);
        let line = pick_line(entry);
        let key = entry.id.to_string();
        let provenance = pick_provenance(entry);
        self.list_row(
            &id,
            entry.id.as_str(),
            RowText {
                label: format!("{name}, {line}, {provenance}"),
                name,
                sub: Some(visible_text(entry.source.owner())),
                meta: Some(CardNumber::plain(provenance)),
                line,
            },
            RowParts {
                action: Some(self.pick_control(entry, &id, ButtonRole::Neutral, cx)),
                ..RowParts::default()
            },
            move |this, window, cx| this.open_detail(key.clone(), window, cx),
            cx,
        )
    }

    /// A pick's page: reviewed, with its licence and review date.
    fn pick_detail(&self, entry: &CatalogEntry, cx: &Context<Self>) -> Vec<AnyElement> {
        let added = self.sources.read(cx).has_pick(&entry.id);
        let named = pick_in_library(self.sources.read(cx), entry).is_some();
        Self::detail(
            DetailPage {
                name: pick_name(entry),
                by: Some(visible_text(entry.source.owner())),
                line: pick_line(entry),
                address: Some(Self::pick_address(entry)),
                control: self.pick_control(entry, "discover-detail", ButtonRole::Primary, cx),
                caption: Some(self.install_caption(added, named, cx)),
                trust: Trust::Reviewed,
                facts: vec![
                    ("Licence", visible_text(&entry.licence)),
                    ("Reviewed", visible_text(&entry.reviewed)),
                ],
                status: Vec::new(),
                body: None,
            },
            cx,
        )
    }

    /// One plugin of the marketplace shown, as a row of its list.
    fn plugin_row(
        &self,
        marketplace: &Arc<Marketplace>,
        plugin: &CatalogPlugin,
        first: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let id = format!("discover-plugin-{}", plugin.name);
        let name = plugin_name(plugin);
        let line = plugin_line(plugin);
        let key = plugin.name.to_string();
        let mut leading = Vec::new();
        if self.picks.read(cx).is_new_plugin(plugin.name.as_str()) {
            leading.push(badge(format!("{id}-new"), NEW, Tone::Neutral).into_any_element());
        }
        leading.extend(flag_pills(&id, &plugin.flags));
        let action = self.plugin_control(
            marketplace,
            plugin,
            self.picks.read(cx).plugin_flags(plugin),
            &id,
            ButtonRole::Neutral,
            cx,
        );
        self.list_item(
            &id,
            plugin.name.as_str(),
            RowText {
                label: format!("{name}, {line}"),
                name,
                sub: None,
                meta: None,
                line,
            },
            first,
            RowParts {
                fit: Self::fit_line(marketplace, plugin, &id, cx),
                leading,
                action: Some(action),
                below: None,
            },
            move |this, window, cx| this.open_detail(key.clone(), window, cx),
            cx,
        )
    }

    /// A plugin's page, with a link to its repository, or its marketplace's.
    fn plugin_detail(
        &self,
        marketplace: &Arc<Marketplace>,
        plugin: &CatalogPlugin,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let added = plugin_kind(marketplace, plugin)
            .is_some_and(|kind| self.sources.read(cx).has_plugin(&kind));
        Self::detail(
            DetailPage {
                name: plugin_name(plugin),
                by: Some(marketplace_title(marketplace)),
                line: plugin_line(plugin),
                address: Some(SourceAddress {
                    text: plugin_address(marketplace, plugin)
                        .unwrap_or_else(|| marketplace_address(marketplace)),
                    page: Some(plugin_page(marketplace, plugin)),
                }),
                control: h_flex()
                    .gap(px(8.))
                    .items_center()
                    .flex_wrap()
                    .children(flag_pills("discover-detail", &plugin.flags))
                    .child(self.plugin_control(
                        marketplace,
                        plugin,
                        self.picks.read(cx).plugin_flags(plugin),
                        "discover-detail",
                        ButtonRole::Primary,
                        cx,
                    ))
                    .into_any_element(),
                caption: Some(self.install_caption(added, false, cx)),
                trust: Trust::Unreviewed(CHECK_PLUGINS),
                facts: Vec::new(),
                status: Self::fit_line(marketplace, plugin, "discover-detail", cx)
                    .into_iter()
                    .chain(Self::fit_reason(marketplace, plugin, "discover-detail", cx))
                    .collect(),
                body: None,
            },
            cx,
        )
    }

    fn category_tabs(&self, cx: &Context<Self>) -> AnyElement {
        let selected = self.picks.read(cx).category();
        let picks = self.picks.clone();
        v_flex()
            .id("discover-category-row")
            .test_support()
            .gap(px(8.))
            .child(
                TabBar::new("discover-categories")
                    .segmented()
                    .small()
                    .accessibility_label(CATEGORIES)
                    .when_some(
                        CatalogCategory::SHOWN
                            .iter()
                            .position(|category| *category == selected),
                        TabBar::selected_index,
                    )
                    .children(
                        CatalogCategory::SHOWN.map(|category| Tab::new().label(category.label())),
                    )
                    .on_click(move |index, _, cx| {
                        if let Some(category) = CatalogCategory::SHOWN.get(*index).copied() {
                            picks.update(cx, |picks, cx| picks.select_category(category, cx));
                        }
                    }),
            )
            .into_any_element()
    }

    /// "Refreshing picks…" beside ⟳, after 300 ms.
    fn refreshing(&self, cx: &Context<Self>) -> Option<AnyElement> {
        matches!(
            self.picks.read(cx).refresh_state(),
            PicksRefresh::Refreshing(super::discover_picks::Pending { spinner: true })
        )
        .then(|| {
            RefreshStatus::updating("discover-refreshing", REFRESHING_PICKS).into_any_element()
        })
    }

    /// The band under the toolbar a refresh leaves: "Offline", or the error with Try again. The
    /// picks it kept stay where they were.
    fn refresh_banner(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let content = match self.picks.read(cx).refresh_state() {
            PicksRefresh::Idle | PicksRefresh::Refreshing(_) => return None,
            PicksRefresh::Offline => status_line(
                "discover-offline",
                OFFLINE_DETAIL.to_owned(),
                OFFLINE_DETAIL.to_owned(),
                cx,
            ),
            PicksRefresh::Failed => {
                // Before any catalog was read there is nothing kept to refresh: the picks
                // couldn't load at all.
                let message = if self.picks.read(cx).loaded() {
                    COULDNT_REFRESH
                } else {
                    COULDNT_LOAD
                };
                RefreshStatus::failed(
                    "discover-refresh-failed",
                    message,
                    Button::new("discover-retry")
                        .label(RETRY)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DiscoverViewEvent::Refresh))),
                )
                .into_any_element()
            }
        };
        Some(Self::banner(content, cx))
    }

    /// ⟳: fetch newer picks now, whatever the automatic checks setting. A Tab stop, disabled
    /// while a refresh runs.
    fn refresh_control(&self, cx: &Context<Self>) -> AnyElement {
        let picks = self.picks.read(cx);
        icon_button(
            "discover-refresh",
            REFRESH_PICKS,
            Icon::empty().path(REFRESH_ICON_PATH),
            cx,
        )
        .track_focus(&self.refresh_focus)
        .disabled(!picks.loaded() || matches!(picks.refresh_state(), PicksRefresh::Refreshing(_)))
        .on_click(cx.listener(|_, _, _, cx| cx.emit(DiscoverViewEvent::Refresh)))
        .into_any_element()
    }

    /// Skeleton cards shaped like the real ones: a tile and name, two lines, and a footer.
    fn skeleton_rows(&self, cx: &Context<Self>) -> AnyElement {
        self.card_grid(
            "discover-loading",
            (0..MAX_CARDS).map(|_| {
                v_flex()
                    .h(px(CARD_HEIGHT))
                    .px_4()
                    .py_3()
                    .gap_3()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .items_center()
                            .child(Skeleton::new().size_8().rounded_lg())
                            .child(Skeleton::new().h(px(14.)).w(px(140.))),
                    )
                    .child(Skeleton::new().h(px(10.)).w_full())
                    .child(Skeleton::new().h(px(10.)).w(px(180.)))
                    .into_any_element()
            }),
        )
        .test_support()
        .role(Role::Status)
        .aria_label(LOADING_PICKS)
        .into_any_element()
    }

    fn empty(cx: &App) -> AnyElement {
        status_line(
            "discover-empty",
            NOTHING_HERE.to_owned(),
            NOTHING_HERE.to_owned(),
            cx,
        )
    }

    /// The pick cards; skeleton cards while the first read runs, and nothing once it failed
    /// (the refresh line says so, with Retry).
    fn pick_rows(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let picks = self.picks.read(cx);
        if !picks.loaded() {
            return (picks.refresh_state() != PicksRefresh::Failed).then(|| self.skeleton_rows(cx));
        }
        let entries = picks.picks();
        if entries.is_empty() {
            return Some(Self::empty(cx));
        }
        let shown = entries.len();
        let more = picks.more_picks();
        let state = self.picks.clone();
        let rows = v_flex()
            .gap(px(16.))
            .child(self.card_grid(
                "discover-cards",
                entries.into_iter().map(|entry| self.pick_row(entry, cx)),
            ))
            .when(more > 0, |this| {
                this.child(
                    h_flex().child(
                        app_button("discover-picks-more", ButtonRole::Neutral)
                            .label(show_more_label(more))
                            .on_click(move |_, _, cx| {
                                state.update(cx, |picks, cx| picks.show_more_picks(shown, cx));
                            }),
                    ),
                )
            })
            .into_any_element();
        Some(rows)
    }

    /// Show N more under the cards or results, when more remain: the next [`MAX_CARDS`], focus
    /// on the first of them.
    pub(super) fn show_more(
        &self,
        id: &'static str,
        shown: usize,
        more: usize,
    ) -> Option<AnyElement> {
        self.show_more_page(id, shown, more, show_more_label(more))
    }

    /// Show more, labelled `label`.
    pub(super) fn show_more_page(
        &self,
        id: &'static str,
        shown: usize,
        more: usize,
        label: String,
    ) -> Option<AnyElement> {
        (more > 0).then(|| {
            let state = self.picks.clone();
            h_flex()
                .child(app_button(id, ButtonRole::Neutral).label(label).on_click(
                    move |_, _, cx| {
                        state.update(cx, |picks, cx| picks.show_more(shown, cx));
                    },
                ))
                .into_any_element()
        })
    }

    /// The marketplace's heading: its tile and repository (the marketplace's identity), what it
    /// is and how many plugins it lists, and the name its catalog gives itself with any flags;
    /// its source link and Follow at the far side; then the trust note, and how many plugins
    /// couldn't be read.
    fn marketplace_header(&self, marketplace: &Marketplace, cx: &Context<Self>) -> Vec<AnyElement> {
        let title = marketplace_title(marketplace);
        let follow = self.picks.read(cx).follow().map(|follow| follow.following);
        let mut header = vec![
            h_flex()
                .id("discover-marketplace-header")
                .flex_wrap()
                .gap(px(14.))
                .items_start()
                .child(Self::tile(&title, TileSize::Page, cx))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(px(160.))
                        .gap(px(4.))
                        .child(Self::heading(title))
                        .child(muted_line(
                            "discover-marketplace-collection",
                            plugin_collection_line(marketplace.catalog.plugins.len()),
                            cx,
                        ))
                        .child(
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .child(muted_line(
                                    "discover-marketplace-name",
                                    marketplace_name(marketplace),
                                    cx,
                                ))
                                .children(flag_pills(
                                    "discover-marketplace",
                                    &self.picks.read(cx).marketplace_flags(),
                                )),
                        ),
                )
                .child(
                    v_flex()
                        .gap_2()
                        .items_end()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(Self::source_link(
                                    "discover-marketplace-address",
                                    &marketplace_address(marketplace),
                                    marketplace.source.url.web_page(),
                                    cx,
                                ))
                                .children(self.follow_button(marketplace, cx)),
                        )
                        .children(follow.map(|following| {
                            muted_line("discover-follow-caption", follow_caption(following), cx)
                        })),
                )
                .into_any_element(),
            Self::trust_note(&Trust::Unreviewed(CHECK_PLUGINS), cx),
        ];
        if let Some(line) = unreadable_line(marketplace.catalog.unreadable) {
            header.push(muted_line("discover-unreadable", line, cx).into_any_element());
        }
        header
    }

    /// Follow or Unfollow, once whether the marketplace is followed is known; disabled while a
    /// change is saving. As wide either way, so nothing beside it moves.
    fn follow_button(&self, marketplace: &Marketplace, cx: &Context<Self>) -> Option<AnyElement> {
        let follow = self.picks.read(cx).follow()?;
        let label = if follow.following { UNFOLLOW } else { FOLLOW };
        Some(
            app_button("discover-marketplace-follow", ButtonRole::Neutral)
                .label(label)
                .min_w(px(FOLLOW_WIDTH))
                .accessibility_label(follow_label(
                    follow.following,
                    &marketplace.source.url.identity(),
                ))
                .disabled(follow.saving)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(DiscoverViewEvent::ToggleFollow)))
                .into_any_element(),
        )
    }

    /// The marketplace's plugins in a list, at most [`MAX_CARDS`] until Show more, or one line
    /// when it lists none.
    fn plugin_cards(&self, marketplace: &Arc<Marketplace>, cx: &Context<Self>) -> AnyElement {
        let picks = self.picks.read(cx);
        let plugins = picks.plugins();
        if plugins.is_empty() {
            return Self::empty(cx);
        }
        v_flex()
            .gap(px(12.))
            .child(Self::section_heading_text(
                "discover-plugins-heading",
                plugins_count(marketplace.catalog.plugins.len()),
            ))
            .child(
                Self::row_list(
                    "discover-plugins",
                    plugins.iter().enumerate().map(|(index, plugin)| {
                        self.plugin_row(marketplace, plugin, index == 0, cx)
                    }),
                    cx,
                )
                .role(Role::Group)
                .aria_label(PLUGINS),
            )
            .children(self.show_more("discover-plugins-more", plugins.len(), picks.more_plugins()))
            .into_any_element()
    }

    /// The page's toolbar, as the Library's: one band with a hairline under it, continuing the
    /// title bar: Discover's title, or on a page inside it the crumbs back, and the search field,
    /// which searches from any page.
    fn toolbar(&self, crumbs: Option<Vec<String>>, cx: &Context<Self>) -> AnyElement {
        self.window_drag
            .apply(h_flex().id("discover-toolbar"))
            .flex_none()
            .h(px(WINDOW_TOOLBAR_HEIGHT))
            .gap_2()
            .px_4()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border)
            .map(|this| match crumbs {
                Some(trail) => this.child(Self::crumbs(trail, cx)),
                None => this.child(Self::page_title()),
            })
            .child(
                h_flex().flex_1().min_w_0().justify_end().child(
                    search_field("discover-search", &self.search, SEARCH_LABEL, cx)
                        .flex_1()
                        .min_w(px(160.))
                        .max_w(px(320.))
                        .test_support(),
                ),
            )
            .into_any_element()
    }

    /// The Kitling picks: their heading and caption with the categories and ⟳ at the far side,
    /// then their cards. Absent above Popular when the catalog lists none, or could not be read
    /// at all (the banner says so, with Try again).
    fn picks_section(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        let picks = self.picks.read(cx);
        let empty = picks.catalog_empty();
        if empty && !picks.directory().is_empty() {
            return Vec::new();
        }
        if !picks.loaded() && picks.refresh_state() == PicksRefresh::Failed {
            return Vec::new();
        }
        let mut controls: Vec<AnyElement> = self.refreshing(cx).into_iter().collect();
        if !empty {
            controls.push(self.category_tabs(cx));
        }
        controls.push(self.refresh_control(cx));
        let mut section = vec![Self::section_header(
            "discover-picks-header",
            KITLING_PICKS,
            ("discover-picks-caption", REVIEWED_BY_KITLING),
            controls,
            cx,
        )];
        section.extend(self.pick_rows(cx));
        vec![v_flex().gap_3().children(section).into_any_element()]
    }

    /// What the page opens with, before Popular: the picks.
    pub(super) fn landing(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        self.picks_section(cx)
    }

    /// The crumbs of the page shown, when it is inside Discover: Discover, a search or the
    /// collection it was opened from, and the page itself.
    fn trail(&self, detail: Option<String>, cx: &Context<Self>) -> Option<Vec<String>> {
        let picks = self.picks.read(cx);
        let mut trail = vec![DISCOVER.to_owned()];
        if let Some(marketplace) = picks.marketplace() {
            trail.push(marketplace_title(marketplace));
        } else if let Some(bundle) = picks.bundle() {
            trail.push(visible_text(&bundle.identity()));
        } else if picks.searching() && detail.is_some() {
            trail.push(results_crumb(picks.query()));
        }
        trail.extend(detail);
        (trail.len() > 1).then_some(trail)
    }
}

impl DiscoverView {
    /// What the page shows below its toolbar: a detail, a marketplace, a search's results, a
    /// bundle, or the lists.
    fn page_content(
        &self,
        selected: Option<Selected<'_>>,
        selected_result: Option<DiscoverResult>,
        results: &[DiscoverResult],
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let picks = self.picks.read(cx);
        let marketplace = picks.marketplace().cloned();
        let bundle = picks.bundle().cloned();
        let searching = picks.searching();
        let listing = picks.listing();
        match (selected, &marketplace) {
            (Some(Selected::Pick(entry)), _) => self.pick_detail(&entry.clone(), cx),
            (Some(Selected::Plugin(marketplace, plugin)), _) => {
                self.plugin_detail(&Arc::clone(marketplace), &plugin.clone(), cx)
            }
            (None, Some(marketplace)) => {
                let mut content = self.marketplace_header(marketplace, cx);
                content.push(self.plugin_cards(marketplace, cx));
                content
            }
            (None, None) => match selected_result {
                Some(result) => self.result_detail(&result, cx),
                None if searching => self.results_content(results, cx),
                None if bundle.is_some() => bundle
                    .as_ref()
                    .map(|bundle| self.bundle_content(bundle, results, cx))
                    .unwrap_or_default(),
                None if listing => self.popular_content(results, cx),
                None => self.landing(cx),
            },
        }
    }

    /// Before drawing: closes a result's detail whose result left, gives every item shown a
    /// focus handle, and moves focus where the page asked (or back to the list from a detail
    /// that closed by itself). Returns the results.
    fn prepare_focus(
        &mut self,
        listing: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Rc<Vec<DiscoverResult>> {
        let mut results = self.results(cx);
        // A result whose detail is open left the results (the Library installed it): the
        // detail closes and focus goes back to the list. Results still being ranked are not
        // yet the ones the detail belongs to.
        if let Some(key) = self.picks.read(cx).selected_key().map(str::to_owned)
            && listing
            && self.ranking.is_none()
            && self.picks.read(cx).selected().is_none()
            && !results.iter().any(|result| result.key == key)
        {
            self.rescue_focus |= self.focus_in_detail(window);
            self.picks.update(cx, DiscoverPicks::close_detail);
            results = self.results(cx);
        }
        let mut target = self.picks.update(cx, |picks, _| picks.take_focus());
        let limit = self.picks.read(cx).limit();
        let shown: Vec<String> = if listing {
            // Popular's rows, then the picks above them, so Show more counts in its own list.
            let picks = self.picks.read(cx);
            results
                .iter()
                .take(limit)
                .map(|result| result.key.clone())
                .chain(picks.popular().then(|| picks.shown()).into_iter().flatten())
                .collect()
        } else {
            self.picks.read(cx).shown()
        };
        let opened_from = self.opened_from.clone();
        self.item_focus
            .retain(|key, _| shown.contains(key) || opened_from.as_ref() == Some(key));
        for key in &shown {
            self.item_focus
                .entry(key.clone())
                .or_insert_with(|| cx.focus_handle());
        }
        if self.rescue_focus {
            self.rescue_focus = false;
            let back = self
                .opened_from
                .take()
                .filter(|key| shown.contains(key))
                .and_then(|key| self.item_focus.get(&key).cloned());
            match back {
                Some(handle) => Self::focus_after_draw(handle, window, cx),
                None => target = target.or(Some(DiscoverFocus::Picks)),
            }
        }
        self.apply_focus(target, &shown, window, cx);
        results
    }
}

impl Render for DiscoverView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let searching = self.picks.read(cx).searching();
        let listing = self.picks.read(cx).listing();
        let results = self.prepare_focus(listing, window, cx);
        self.install_drawn.set(false);
        let picks = self.picks.read(cx);
        let width = window.viewport_size().width;
        self.columns.set(if width >= px(THREE_COLUMNS_FROM) {
            RESOURCE_GRID_COLUMNS_U16
        } else if width >= px(TWO_COLUMNS_FROM) {
            2
        } else {
            1
        });
        let selected = picks.selected();
        let selected_result = picks
            .selected_key()
            .filter(|_| listing)
            .and_then(|key| results.iter().find(|result| result.key == key))
            .cloned();
        let detail_open = selected.is_some() || selected_result.is_some();
        let detail_name = match (&selected, &selected_result) {
            (Some(Selected::Pick(entry)), _) => Some(pick_name(entry)),
            (Some(Selected::Plugin(_, plugin)), _) => Some(plugin_name(plugin)),
            (None, Some(result)) => Some(Self::result_name(result)),
            (None, None) => None,
        };
        let content = self.page_content(selected, selected_result, &results, cx);
        // The detail's Install turned into "Added" while it had focus: the page takes it.
        if detail_open && !self.install_drawn.get() && self.install_focus.is_focused(window) {
            Self::focus_after_draw(self.page_focus.clone(), window, cx);
        }
        let trail = self.trail(detail_name, cx);
        let inside = trail.is_some();
        // An empty search fills the page with its message.
        let centered = searching
            && !detail_open
            && results.is_empty()
            && !self.ranking()
            && self.picks.read(cx).filter() == ResultFilter::All;
        v_flex()
            .id("discover-page")
            .role(Role::Main)
            .aria_label(DISCOVER)
            .track_focus(&self.page_focus)
            .when(detail_open || inside || listing, |this| {
                this.key_context(DISCOVER_DETAIL_CONTEXT)
            })
            .on_action(cx.listener(|this, _: &CloseDiscoverDetail, window, cx| {
                this.escape(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectNextResource, window, cx| {
                let rows = this.row_step(cx);
                this.step_result(rows, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPreviousResource, window, cx| {
                let rows = this.row_step(cx);
                this.step_result(-rows, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectResourceRight, window, cx| {
                this.step_result(1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectResourceLeft, window, cx| {
                this.step_result(-1, window, cx);
            }))
            .size_full()
            .text_sm()
            .bg(cx.theme().background)
            .child(self.toolbar(trail, cx))
            .when(!inside, |this| this.children(self.refresh_banner(cx)))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        v_flex()
                            .id("discover-body")
                            // A scroll area: a page's last control cut by its bottom edge
                            // scrolls into view.
                            .test_support()
                            .role(Role::ScrollView)
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .p_6()
                            .gap_6()
                            .when(centered, Styled::justify_center)
                            .children(content),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }
}

#[cfg(test)]
#[path = "discover_view_tests.rs"]
pub(crate) mod tests;
