//! The bridge between the global search palette's query and the Library's paged search: the
//! palette (`gpui_component::command`) owns the query field, selection, and keyboard; this
//! route debounces the query into Resource, Prompt, and Context page requests and keeps the
//! pages that answer it.

use std::{rc::Rc, sync::Arc};

use crate::busy_backoff::{BusyRetry, is_busy};
use crate::debounce::Debounced;
use crate::routes::library::library_projection::LIBRARY_RESOURCE_INSTRUCTION_FILTER;
use crate::routes::library::library_route::RESOURCE_PAGE_SIZE;
use crate::routes::resources::resource_presenters::{
    resource_description_summary, resource_kind_label,
};
use crate::routes::search::global_search_view::GlobalSearchView;
use desktop_app::library_queries::{CollectionPage, LibraryQueryKey, LibraryQueryStore};
use desktop_app::query_state::{QueryLoadState, QuerySnapshot};
use desktop_app::supervisor::LibraryRequestHandle;
use engine::{
    content::ContentPageRequest,
    contexts::ContextCollectionPage,
    insights::{activity::ActivityWindow, resource_ordering::ResourceSort},
    queries::ResourcePageRequest,
    read_models::ResourcePage,
};
use gpui::{App, Context, Entity, SharedString, Window, prelude::*, px};
use gpui_component::{
    WindowExt as _,
    command::{CommandItem, CommandState},
};

/// A source's row once its search failed, or stayed busy past every quiet retry.
pub(crate) const RESOURCE_SEARCH_FAILED: &str = "Couldn’t search resources";
pub(crate) const PROMPT_SEARCH_FAILED: &str = "Couldn’t search prompts";
pub(crate) const CONTEXT_SEARCH_FAILED: &str = "Couldn’t search contexts";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GlobalSearchTarget {
    LibraryResource(domain::identifiers::ResourceId),
    Prompt(domain::identifiers::PromptId),
    Context(domain::identifiers::ContextCollectionId),
}

/// One search result with its display strings, built once when a source page is accepted so
/// rendering a palette row only clones shared strings.
pub struct GlobalSearchEntry {
    pub target: GlobalSearchTarget,
    pub name: SharedString,
    /// The one-line description, or the kind label when the result has no description.
    pub detail: SharedString,
    pub kind: Option<domain::resource::ResourceKind>,
}

impl GlobalSearchEntry {
    fn new(
        target: GlobalSearchTarget,
        name: &str,
        description: &str,
        kind: Option<domain::resource::ResourceKind>,
    ) -> Self {
        let description = resource_description_summary(description);
        let detail = if description.is_empty() {
            // Resources name their kind; prompt and context results have none.
            SharedString::from(match (&target, kind) {
                (_, Some(kind)) => resource_kind_label(kind),
                (GlobalSearchTarget::Context(_), None) => "Context",
                (_, None) => "Prompt",
            })
        } else {
            SharedString::from(description)
        };
        Self {
            target,
            name: SharedString::from(name.to_owned()),
            detail,
            kind,
        }
    }
}

/// What the route reports: the Library answers a changed query and a close, and the shell opens
/// a confirmed result, which may switch routes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GlobalSearchRouteEvent {
    /// The query needs its pages: it settled after typing, the route opened, or a source retried.
    QueryChanged,
    /// The palette closed; the Library route's paging resumes.
    Closed,
    /// A confirmed result to open.
    OpenTarget(GlobalSearchTarget),
    /// Nothing in the Library matched: look for the query in Discover instead.
    SearchDiscover(String),
}

impl gpui::EventEmitter<GlobalSearchRouteEvent> for GlobalSearchRoute {}

/// Whether the palette is open, and whether its query still waits out the debounce.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Palette {
    #[default]
    Closed,
    /// A changed query waits out the debounce before it asks the sources.
    Debouncing,
    /// The query has been handed to the sources, or the palette just opened.
    Settled,
}

/// Enter pressed while the typed query had no results yet: the first result opens once the
/// query is answered, so typing and pressing Enter at once acts on what was typed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum PendingOpen {
    #[default]
    Nothing,
    FirstResult,
}

/// Where one source's answer for the palette's query stands.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum SourceStatus {
    /// Nothing asked for the current query.
    #[default]
    Unasked,
    Loading,
    Ready,
    /// The source failed; a page it held stays shown.
    Failed(SharedString),
}

/// One source (Resources, Prompts, or Contexts): the query it was asked under, which is the identity an
/// answer must carry, the page it holds, and where it stands.
struct Source<P> {
    key: Option<LibraryQueryKey>,
    page: Option<Arc<P>>,
    status: SourceStatus,
    /// The quiet retries of a busy answer for the query; a new query starts them again.
    busy: BusyRetry,
}

impl<P> Default for Source<P> {
    fn default() -> Self {
        Self {
            key: None,
            page: None,
            status: SourceStatus::Unasked,
            busy: BusyRetry::default(),
        }
    }
}

impl<P> Source<P> {
    /// Asks under `key`, showing what the store already holds for it.
    fn ask(&mut self, key: LibraryQueryKey, held: Option<QuerySnapshot<Arc<P>>>) {
        self.key = Some(key);
        self.status = SourceStatus::Loading;
        self.page = None;
        if let Some(held) = held {
            if held.error.is_none() && !GlobalSearchRoute::is_loading(held.state) {
                self.status = SourceStatus::Ready;
            }
            self.page = held.data;
        }
    }

    /// Whether an answer under `key` is this source's.
    fn answered_by(&self, key: &LibraryQueryKey) -> bool {
        self.key.as_ref() == Some(key)
    }

    /// Takes what the store holds for this source's key. A busy answer stays loading while it
    /// is asked again quietly ([`Self::busy`]); another error, which is logged, fails the source
    /// with `failure`.
    fn observe(
        &mut self,
        snapshot: QuerySnapshot<Arc<P>>,
        failure: &'static str,
        cx: &Context<GlobalSearchRoute>,
    ) {
        self.page = snapshot.data;
        self.status = match snapshot.error {
            Some(error) if is_busy(&error) => return self.busy(failure, cx),
            Some(error) => {
                tracing::warn!(%error, "a search source could not be read");
                SourceStatus::Failed(failure.into())
            }
            None if GlobalSearchRoute::is_loading(snapshot.state) => SourceStatus::Loading,
            None => SourceStatus::Ready,
        };
    }

    /// The Library was busy for this source's query, or its queue refused the ask: the source
    /// stays loading and the query is asked again after the next pause of the backoff. Past the
    /// last, the source failed with `failure`.
    fn busy(&mut self, failure: &'static str, cx: &Context<GlobalSearchRoute>) {
        if self.busy.schedule(cx, |_, cx| {
            cx.emit(GlobalSearchRouteEvent::QueryChanged);
        }) {
            self.status = SourceStatus::Loading;
        } else {
            tracing::warn!(failure, "a search source stayed busy past every retry");
            self.status = SourceStatus::Failed(failure.into());
        }
    }

    #[cfg(test)]
    fn fail(&mut self, message: SharedString) {
        self.status = SourceStatus::Failed(message);
    }

    fn is_loading(&self) -> bool {
        self.status == SourceStatus::Loading
    }

    const fn failure(&self) -> Option<&SharedString> {
        match &self.status {
            SourceStatus::Failed(message) => Some(message),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct GlobalSearchRoute {
    /// The palette's state; its query field is the search query. Built when the palette first
    /// opens, so a window that never searches never builds its input.
    command: Option<Entity<CommandState>>,
    palette: Palette,
    /// The query the current results answer. The palette also reports a query it was reset
    /// to, which is not a change when the route already answers it.
    applied_query: SharedString,
    resources: Source<ResourcePage>,
    prompts: Source<engine::prompts::PromptPage>,
    contexts: Source<ContextCollectionPage>,
    /// Resource results, then Prompt results, then Context results, rebuilt whenever a page
    /// changes.
    results: Rc<[GlobalSearchEntry]>,
    /// The palette rows for [`Self::results`], built with them: the palette reinstalls its
    /// items on every render, and the same items keep their measured rows.
    items: Rc<[CommandItem]>,
    pending_open: PendingOpen,
    query_debounce: Debounced,
}

impl GlobalSearchRoute {
    /// Takes a Prompt or Context page that answers the palette's query.
    pub(crate) fn receive_query_update(
        &mut self,
        key: &LibraryQueryKey,
        handle: &LibraryRequestHandle,
        cx: &mut Context<Self>,
    ) {
        let request = Self::content_request(self.query(cx));
        let answers_query = LibraryQueryStore::prompt_key(&request) == *key
            || LibraryQueryStore::context_key(&request) == *key;
        if !self.is_active() || !answers_query {
            return;
        }
        let ask_again = match key {
            LibraryQueryKey::PromptCollection { .. } => Self::accept_content_snapshot(
                &mut self.prompts,
                key,
                handle,
                &request,
                PROMPT_SEARCH_FAILED,
                cx,
            ),
            LibraryQueryKey::ContextCollection { .. } => Self::accept_content_snapshot(
                &mut self.contexts,
                key,
                handle,
                &request,
                CONTEXT_SEARCH_FAILED,
                cx,
            ),
            _ => None,
        };
        let Some(ask_again) = ask_again else {
            return;
        };
        self.rebuild_results();
        match (ask_again, key) {
            (true, LibraryQueryKey::PromptCollection { .. }) => self.request_prompts(handle, cx),
            (true, _) => self.request_contexts(handle, cx),
            (false, _) => {
                self.open_pending(cx);
                cx.notify();
            }
        }
    }

    /// Takes what the store holds for a content source asked under `key`; `Some(true)` when the
    /// source should be asked again.
    fn accept_content_snapshot<P: CollectionPage<Request = ContentPageRequest>>(
        source: &mut Source<P>,
        key: &LibraryQueryKey,
        handle: &LibraryRequestHandle,
        request: &ContentPageRequest,
        failure: &'static str,
        cx: &Context<Self>,
    ) -> Option<bool> {
        if !source.answered_by(key) {
            return None;
        }
        let snapshot = handle.page_snapshot_for_request::<P>(request)?;
        let should_request =
            Self::should_request_prompt_after_observation(snapshot.state, snapshot.error.is_some());
        source.observe(snapshot, failure, cx);
        Some(should_request)
    }

    fn content_request(query: String) -> ContentPageRequest {
        ContentPageRequest::new(0, RESOURCE_PAGE_SIZE, query)
    }

    pub(crate) fn receive_resource_query_update(
        &mut self,
        key: &LibraryQueryKey,
        handle: &LibraryRequestHandle,
        cx: &mut Context<Self>,
    ) {
        let request = self.page_request(cx);
        if !self.is_active()
            || !self.resources.answered_by(key)
            || LibraryQueryStore::resource_key(&request) != *key
        {
            return;
        }
        if let Some(snapshot) = handle.page_snapshot_for_request::<ResourcePage>(&request) {
            // Nothing retained and nothing in flight: a newer Resource query dropped this one
            // before the palette read it, so ask again.
            if snapshot.state == QueryLoadState::NeverLoaded {
                cx.emit(GlobalSearchRouteEvent::QueryChanged);
            }
            self.resources.observe(snapshot, RESOURCE_SEARCH_FAILED, cx);
            self.rebuild_results();
            self.open_pending(cx);
        }
        cx.notify();
    }

    /// Enter in the palette while the typed query has no results yet: remembers it, and
    /// returns whether it did (the palette then has nothing to confirm itself).
    pub(crate) fn confirm_before_results(&mut self, cx: &App) -> bool {
        if !self.searching(cx) || !self.results.is_empty() {
            return false;
        }
        self.pending_open = PendingOpen::FirstResult;
        true
    }

    /// Opens the first result for a pending Enter once every source has answered the query.
    fn open_pending(&mut self, cx: &mut Context<Self>) {
        if self.pending_open == PendingOpen::Nothing || self.searching(cx) {
            return;
        }
        self.pending_open = PendingOpen::Nothing;
        if let Some(entry) = self.results.first() {
            cx.emit(GlobalSearchRouteEvent::OpenTarget(entry.target.clone()));
        }
    }

    /// Answers the palette's report of a changed query: the previous query's results are
    /// discarded at once, and the new pages are requested once typing settles.
    pub(crate) fn query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.palette_query(cx);
        if !self.is_active() || query == self.applied_query {
            return;
        }
        self.applied_query = query;
        self.clear_results();
        self.palette = Palette::Debouncing;
        self.query_debounce.schedule_input(cx, |route, cx| {
            if route.palette == Palette::Debouncing {
                route.palette = Palette::Settled;
            }
            cx.emit(GlobalSearchRouteEvent::QueryChanged);
        });
        cx.notify();
    }

    pub fn query(&self, cx: &App) -> String {
        self.palette_query(cx).to_string()
    }

    /// The palette's query; empty until the palette is first built.
    fn palette_query(&self, cx: &App) -> SharedString {
        self.command
            .as_ref()
            .map(|command| command.read(cx).query(cx))
            .unwrap_or_default()
    }

    /// Whether the palette has been built, which waits for its first opening.
    #[cfg(test)]
    pub(crate) const fn palette_built(&self) -> bool {
        self.command.is_some()
    }

    /// The palette's state, built on first use.
    fn command(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<CommandState> {
        self.command
            .get_or_insert_with(|| cx.new(|cx| CommandState::new(window, cx)))
            .clone()
    }

    /// Whether a typed query is still being answered: waiting out the debounce or for either
    /// source's page. Suggestions for an empty query never present as a search.
    pub fn searching(&self, cx: &App) -> bool {
        self.is_active()
            && !self.query(cx).trim().is_empty()
            && (self.palette == Palette::Debouncing
                || self.resources.is_loading()
                || self.prompts.is_loading()
                || self.contexts.is_loading())
    }

    pub fn page_request(&self, cx: &App) -> ResourcePageRequest {
        let query = self.query(cx);
        ResourcePageRequest::new(0, RESOURCE_PAGE_SIZE, query.clone(), None)
            .with_activity_window(ActivityWindow::Days30)
            .with_sort(if query.trim().is_empty() {
                ResourceSort::LastObservedNewest
            } else {
                ResourceSort::Name
            })
            .with_instruction_filter(LIBRARY_RESOURCE_INSTRUCTION_FILTER)
    }

    pub fn is_active(&self) -> bool {
        self.palette != Palette::Closed
    }

    /// The Resource source's failure, shown in its row.
    pub(crate) const fn resource_failure(&self) -> Option<&SharedString> {
        self.resources.failure()
    }

    /// The Prompt source's failure, shown in its row.
    pub(crate) const fn prompt_failure(&self) -> Option<&SharedString> {
        self.prompts.failure()
    }

    /// The Context source's failure, shown in its row.
    pub(crate) const fn context_failure(&self) -> Option<&SharedString> {
        self.contexts.failure()
    }

    /// Opens, or reopens for another Library, on the palette's current query with no results
    /// yet; the caller requests the pages that answer it.
    pub fn open(&mut self, cx: &App) {
        self.palette = Palette::Settled;
        self.applied_query = self.palette_query(cx);
        self.clear_results();
    }

    pub fn close(&mut self) {
        self.palette = Palette::Closed;
        self.pending_open = PendingOpen::Nothing;
        self.query_debounce.cancel();
        self.clear_results();
    }

    /// Opens the palette in a dialog on an empty query, or focuses the open one's field.
    pub(crate) fn show(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_active() {
            self.focus_input(window, cx);
            return;
        }
        // Reset the palette's query before the route opens: the palette's report of the reset
        // then matches the empty query the route opens on.
        let command = self.command(window, cx);
        command.update(cx, |state, cx| state.set_query("", window, cx));
        self.open(cx);
        cx.notify();
        let route = cx.entity();
        window.open_dialog(cx, move |dialog, window, _| {
            dialog
                .close_button(false)
                // It has no title to name it; the palette's purpose does.
                .accessibility_label("Search Library")
                .width(px(600.))
                .max_w(window.bounds().size.width - px(32.))
                .margin_top(px(80.))
                // The palette runs edge to edge: its query field, dividers, and rows carry
                // their own insets.
                .p_0()
                .child(GlobalSearchView::new(route.clone(), command.clone()))
                .on_close({
                    let route = route.clone();
                    move |_, _, cx| route.update(cx, Self::dismiss)
                })
        });
        cx.emit(GlobalSearchRouteEvent::QueryChanged);
        cx.defer_in(window, Self::focus_input);
    }

    fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = &self.command {
            command.update(cx, |state, cx| state.focus(window, cx));
        }
    }

    /// Closes the open palette and gives the Library route its paging back.
    pub(crate) fn dismiss(&mut self, cx: &mut Context<Self>) {
        if !self.is_active() {
            return;
        }
        self.close();
        cx.notify();
        cx.emit(GlobalSearchRouteEvent::Closed);
    }

    /// Forgets every source's answer; an answer to an earlier ask no longer matches any.
    fn clear_results(&mut self) {
        self.resources = Source::default();
        self.prompts = Source::default();
        self.contexts = Source::default();
        self.rebuild_results();
    }

    pub fn prepare_resource_query(
        &mut self,
        handle: &LibraryRequestHandle,
        request: &ResourcePageRequest,
    ) {
        self.resources.ask(
            LibraryQueryStore::resource_key(request),
            handle.page_snapshot_for_request::<ResourcePage>(request),
        );
        self.rebuild_results();
    }

    #[cfg(test)]
    pub fn accept_page(&mut self, page: ResourcePage) {
        self.resources.status = SourceStatus::Ready;
        self.resources.page = Some(Arc::new(page));
        self.rebuild_results();
    }

    #[cfg(test)]
    pub fn set_prompt_page(&mut self, page: Option<engine::prompts::PromptPage>) {
        self.prompts.page = page.map(Arc::new);
        self.rebuild_results();
    }

    /// The Library's queue refused the Resource source's ask: busy, asked again quietly.
    pub(crate) fn resource_ask_refused(&mut self, cx: &mut Context<Self>) {
        self.resources.busy(RESOURCE_SEARCH_FAILED, cx);
        cx.notify();
    }

    /// A failed source's Try again: every source is asked again, with its quiet retries
    /// counted from zero.
    pub(crate) fn retry(&mut self, cx: &mut Context<Self>) {
        self.resources.busy.reset();
        self.prompts.busy.reset();
        self.contexts.busy.reset();
        cx.emit(GlobalSearchRouteEvent::QueryChanged);
    }

    #[cfg(test)]
    pub fn result_count(&self) -> Option<usize> {
        (self.resources.page.is_some()
            || self.prompts.page.is_some()
            || self.contexts.page.is_some())
        .then_some(self.results.len())
    }

    /// Every current result.
    #[cfg(test)]
    pub fn results(&self) -> Rc<[GlobalSearchEntry]> {
        Rc::clone(&self.results)
    }

    pub fn entry(&self, index: usize) -> Option<&GlobalSearchEntry> {
        self.results.get(index)
    }

    /// The palette rows for every current result, in order.
    pub(crate) fn items(&self) -> Rc<[CommandItem]> {
        Rc::clone(&self.items)
    }

    fn rebuild_results(&mut self) {
        // The pages come in name order; within each source the best name matches lead, so a
        // search for `rust` shows `rust-router` before a Resource that only mentions Rust.
        let query = self.applied_query.trim().to_lowercase();
        let resources = ranked(
            self.resources
                .page
                .iter()
                .flat_map(|page| &page.entries)
                .map(|entry| {
                    GlobalSearchEntry::new(
                        GlobalSearchTarget::LibraryResource(entry.id.clone()),
                        &entry.name,
                        &entry.description,
                        Some(entry.kind),
                    )
                }),
            &query,
        );
        let prompts = ranked(
            self.prompts
                .page
                .iter()
                .flat_map(|page| &page.entries)
                .map(|entry| {
                    GlobalSearchEntry::new(
                        GlobalSearchTarget::Prompt(entry.id.clone()),
                        &entry.name,
                        &entry.description,
                        None,
                    )
                }),
            &query,
        );
        let contexts = ranked(
            self.contexts
                .page
                .iter()
                .flat_map(|page| &page.entries)
                .map(|entry| {
                    GlobalSearchEntry::new(
                        GlobalSearchTarget::Context(entry.id.clone()),
                        &entry.title,
                        &entry.description,
                        None,
                    )
                }),
            &query,
        );
        self.results = resources
            .into_iter()
            .chain(prompts)
            .chain(contexts)
            .collect();
        self.items = self
            .results
            .iter()
            .map(GlobalSearchView::result_item)
            .collect();
    }

    pub fn request_prompts(&mut self, handle: &LibraryRequestHandle, cx: &mut Context<Self>) {
        let request = Self::content_request(self.query(cx));
        if !Self::ask_content(
            &mut self.prompts,
            handle,
            &request,
            LibraryRequestHandle::request_prompt_page,
        ) {
            self.prompts.busy(PROMPT_SEARCH_FAILED, cx);
        }
        self.rebuild_results();
        self.open_pending(cx);
        cx.notify();
    }

    pub fn request_contexts(&mut self, handle: &LibraryRequestHandle, cx: &mut Context<Self>) {
        let request = Self::content_request(self.query(cx));
        if !Self::ask_content(
            &mut self.contexts,
            handle,
            &request,
            LibraryRequestHandle::request_context_collections,
        ) {
            self.contexts.busy(CONTEXT_SEARCH_FAILED, cx);
        }
        self.rebuild_results();
        self.open_pending(cx);
        cx.notify();
    }

    /// Asks a content source for `request`, showing a clean cached page at once and keeping the
    /// page it held until the answer arrives. `false` when the Library's queue refused the ask.
    fn ask_content<P: CollectionPage<Request = ContentPageRequest>>(
        source: &mut Source<P>,
        handle: &LibraryRequestHandle,
        request: &ContentPageRequest,
        submit: fn(&LibraryRequestHandle, &ContentPageRequest) -> bool,
    ) -> bool {
        let previous_page = source.page.take();
        let cached_snapshot = handle.page_snapshot_for_request::<P>(request);
        let cache_is_clean = cached_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.state == QueryLoadState::Ready);
        let cached_page = cached_snapshot.and_then(|snapshot| snapshot.data);
        let can_reuse_clean_cache = cache_is_clean && cached_page.is_some();
        source.key = Some(P::key(request));
        source.page = cached_page.or(previous_page);
        if can_reuse_clean_cache {
            source.status = SourceStatus::Ready;
            return true;
        }
        // This is an explicit request (initial load or Retry). A terminal snapshot is therefore
        // admitted again here; receive_query_update settles terminal snapshots without asking.
        source.status = SourceStatus::Loading;
        submit(handle, request)
    }

    const fn is_loading(state: QueryLoadState) -> bool {
        matches!(
            state,
            QueryLoadState::NeverLoaded
                | QueryLoadState::Loading
                | QueryLoadState::Stale
                | QueryLoadState::Refreshing
        )
    }

    const fn should_request_prompt_after_observation(
        state: QueryLoadState,
        has_error: bool,
    ) -> bool {
        !has_error && matches!(state, QueryLoadState::NeverLoaded | QueryLoadState::Stale)
    }
}

/// One source's results, best name matches first and otherwise in page order. Each name is
/// ranked once, not on every comparison.
fn ranked(entries: impl Iterator<Item = GlobalSearchEntry>, query: &str) -> Vec<GlobalSearchEntry> {
    let mut entries = entries.collect::<Vec<_>>();
    entries.sort_by_cached_key(|entry| name_match_rank(&entry.name, query));
    entries
}

/// How well `name` answers a lowercase `query`, best first: the name itself, a name that starts
/// with it, a word of the name that starts with it, the name containing it, and last a match
/// found only in the description or tags. An empty query ranks everything alike.
fn name_match_rank(name: &str, query: &str) -> u8 {
    if query.is_empty() {
        return 0;
    }
    let name = name.to_lowercase();
    if name == query {
        0
    } else if name.starts_with(query) {
        1
    } else if name
        .split(|character: char| !character.is_alphanumeric())
        .any(|word| word.starts_with(query))
    {
        2
    } else if name.contains(query) {
        3
    } else {
        4
    }
}

#[cfg(test)]
#[path = "global_search_route_tests.rs"]
mod tests;
