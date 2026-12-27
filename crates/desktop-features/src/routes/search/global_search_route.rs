//! The bridge between the global search palette's query and the Library's paged search: the
//! palette (`gpui_component::command`) owns the query field, selection, and keyboard; this
//! route debounces the query into Resource, Prompt, and Context page requests and keeps the
//! pages that answer it.

use crate::features::resource_components::kind_label;
use std::{rc::Rc, sync::Arc};

use crate::busy_backoff::BusyRetry;
use crate::debounce::Debounced;
use crate::routes::library::library_projection::LIBRARY_RESOURCE_INSTRUCTION_FILTER;
use crate::routes::library::library_route::RESOURCE_PAGE_SIZE;
use crate::routes::query_observation::{Observed, observe};
use crate::routes::resources::resource_presenters::resource_description_summary;
use crate::routes::search::global_search_view::GlobalSearchView;
use crate::shell::navigation::{SettingsPage, route_label};
use desktop_app::library_queries::{CollectionPage, LibraryQueryKey, LibraryQueryStore};
use desktop_app::navigation::Route;
use desktop_app::query_state::QuerySnapshot;
use desktop_app::supervisor::LibraryRequestHandle;
use desktop_ui::primitives::dialog::modal_dialog;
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

pub(crate) const RESOURCE_SEARCH_FAILED: &str = "Couldn’t search resources";
pub(crate) const PROMPT_SEARCH_FAILED: &str = "Couldn’t search prompts";
pub(crate) const CONTEXT_SEARCH_FAILED: &str = "Couldn’t search contexts";

/// The pages Quick open finds, in the sidebar's order.
const PAGES: [Route; 9] = [
    Route::Skills,
    Route::Agents,
    Route::Commands,
    Route::Instructions,
    Route::Prompts,
    Route::Contexts,
    Route::Discover,
    Route::Usage,
    Route::Evals,
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GlobalSearchTarget {
    LibraryResource(domain::identifiers::ResourceId),
    Prompt(domain::identifiers::PromptId),
    Context(domain::identifiers::ContextCollectionId),
    Page(Route),
    Settings(SettingsPage),
}

pub struct GlobalSearchEntry {
    pub target: GlobalSearchTarget,
    pub name: SharedString,
    pub detail: SharedString,
    pub kind: Option<domain::resource::ResourceKind>,
    pub off: bool,
}

impl GlobalSearchEntry {
    fn new(
        target: GlobalSearchTarget,
        name: &str,
        description: &str,
        kind: Option<domain::resource::ResourceKind>,
        off: bool,
    ) -> Self {
        let description = resource_description_summary(description);
        let detail = if description.is_empty() {
            // Resources name their kind; prompt and context results have none.
            SharedString::from(match (&target, kind) {
                (_, Some(kind)) => kind_label(kind),
                (GlobalSearchTarget::Context(_), None) => "Context",
                (GlobalSearchTarget::Page(_), None) => "Page",
                (GlobalSearchTarget::Settings(_), None) => "Settings",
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
            off,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GlobalSearchRouteEvent {
    QueryChanged,
    Closed,
    OpenTarget(GlobalSearchTarget),
    SearchDiscover(String),
}

impl gpui::EventEmitter<GlobalSearchRouteEvent> for GlobalSearchRoute {}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Palette {
    #[default]
    Closed,
    Debouncing,
    Settled,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum PendingOpen {
    #[default]
    Nothing,
    FirstResult,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum SourceStatus {
    #[default]
    Unasked,
    Loading,
    Ready,
    Failed(SharedString),
}

struct Source<P> {
    key: Option<LibraryQueryKey>,
    page: Option<Arc<P>>,
    status: SourceStatus,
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
    fn ask(&mut self, key: LibraryQueryKey, held: Option<QuerySnapshot<Arc<P>>>) {
        self.key = Some(key);
        self.status = SourceStatus::Loading;
        self.page = None;
        if let Some(held) = held {
            match held {
                QuerySnapshot::Ready(page) => {
                    self.status = SourceStatus::Ready;
                    self.page = Some(page);
                }
                other => {
                    self.page = other.into_data();
                }
            }
        }
    }

    fn answered_by(&self, key: &LibraryQueryKey) -> bool {
        self.key.as_ref() == Some(key)
    }

    /// Shows what `snapshot` holds, and says whether the source must be asked for again:
    /// nothing current is held and no read is pending.
    fn show(
        &mut self,
        snapshot: QuerySnapshot<Arc<P>>,
        failure: &'static str,
        cx: &Context<GlobalSearchRoute>,
    ) -> bool {
        let observed = observe(snapshot);
        let needs_read = observed.needs_read();
        match observed {
            Observed::Busy { retained, .. } => {
                self.page = retained;
                self.busy(failure, cx);
            }
            Observed::Failed { retained, error } => {
                self.page = retained;
                tracing::warn!(%error, "a search source could not be read");
                self.status = SourceStatus::Failed(failure.into());
            }
            Observed::Ready(page) => {
                self.page = Some(page);
                self.status = SourceStatus::Ready;
            }
            Observed::Waiting(retained) | Observed::NeedsRead(retained) => {
                self.page = retained;
                self.status = SourceStatus::Loading;
            }
        }
        needs_read
    }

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

    const fn settled(&self) -> bool {
        matches!(self.status, SourceStatus::Ready | SourceStatus::Failed(_))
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
    applied_query: SharedString,
    resources: Source<ResourcePage>,
    prompts: Source<engine::prompts::PromptPage>,
    contexts: Source<ContextCollectionPage>,
    results: Rc<[GlobalSearchEntry]>,
    items: Rc<[CommandItem]>,
    pending_open: PendingOpen,
    query_debounce: Debounced,
}

impl GlobalSearchRoute {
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
        Some(source.show(snapshot, failure, cx))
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
            // Nothing current and nothing pending: a newer Resource query dropped this one
            // before the palette read it, so ask again.
            if self.resources.show(snapshot, RESOURCE_SEARCH_FAILED, cx) {
                cx.emit(GlobalSearchRouteEvent::QueryChanged);
            }
            self.rebuild_results();
            self.open_pending(cx);
        }
        cx.notify();
    }

    pub(crate) fn confirm_before_results(&mut self, cx: &App) -> bool {
        if !self.searching(cx) || !self.results.is_empty() {
            return false;
        }
        self.pending_open = PendingOpen::FirstResult;
        true
    }

    fn open_pending(&mut self, cx: &mut Context<Self>) {
        if self.pending_open == PendingOpen::Nothing || self.searching(cx) {
            return;
        }
        self.pending_open = PendingOpen::Nothing;
        if let Some(entry) = self.results.first() {
            cx.emit(GlobalSearchRouteEvent::OpenTarget(entry.target.clone()));
        }
    }

    pub(crate) fn query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.palette_query(cx);
        if !self.is_active() || query == self.applied_query {
            return;
        }
        self.applied_query = query;
        // Return asked for the first result of the query it was pressed on.
        self.pending_open = PendingOpen::Nothing;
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

    fn palette_query(&self, cx: &App) -> SharedString {
        self.command
            .as_ref()
            .map_or_default(|command| command.read(cx).query(cx))
    }

    #[cfg(test)]
    pub(crate) const fn palette_built(&self) -> bool {
        self.command.is_some()
    }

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

    pub(crate) const fn resource_failure(&self) -> Option<&SharedString> {
        self.resources.failure()
    }

    pub(crate) const fn prompt_failure(&self) -> Option<&SharedString> {
        self.prompts.failure()
    }

    pub(crate) const fn context_failure(&self) -> Option<&SharedString> {
        self.contexts.failure()
    }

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
        window.open_dialog(cx, move |dialog, window, cx| {
            modal_dialog(dialog, cx)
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

    pub(crate) fn dismiss(&mut self, cx: &mut Context<Self>) {
        if !self.is_active() {
            return;
        }
        self.close();
        cx.notify();
        cx.emit(GlobalSearchRouteEvent::Closed);
    }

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

    pub(crate) fn resource_ask_refused(&mut self, cx: &mut Context<Self>) {
        self.resources.busy(RESOURCE_SEARCH_FAILED, cx);
        cx.notify();
    }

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

    /// The kind a listed Library Resource was found with, so opening it can go to its page.
    pub(crate) fn listed_kind(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> Option<domain::resource::ResourceKind> {
        self.results
            .iter()
            .find(|entry| {
                matches!(&entry.target, GlobalSearchTarget::LibraryResource(id) if id == resource_id)
            })
            .and_then(|entry| entry.kind)
    }

    #[cfg(test)]
    pub fn results(&self) -> Rc<[GlobalSearchEntry]> {
        Rc::clone(&self.results)
    }

    pub fn entry(&self, index: usize) -> Option<&GlobalSearchEntry> {
        self.results.get(index)
    }

    pub(crate) fn items(&self) -> Rc<[CommandItem]> {
        Rc::clone(&self.items)
    }

    /// The pages and settings `query` finds: the ones it names exactly, which lead the results,
    /// then the rest, which follow the Library's. None until every source has answered, so Enter
    /// typed right after a query never opens a page ahead of the Library's best match.
    fn pages(&self, query: &str) -> (Vec<GlobalSearchEntry>, Vec<GlobalSearchEntry>) {
        if query.is_empty()
            || !(self.resources.settled() && self.prompts.settled() && self.contexts.settled())
        {
            return (Vec::new(), Vec::new());
        }
        let mut found = PAGES
            .iter()
            .map(|route| (GlobalSearchTarget::Page(*route), route_label(*route), ""))
            .chain(SettingsPage::all().map(|page| {
                (
                    GlobalSearchTarget::Settings(page),
                    page.label(),
                    page.search_words(),
                )
            }))
            .filter_map(|(target, name, words)| {
                let rank = name_match_rank(name, query);
                let found =
                    rank < NO_NAME_MATCH || words.split(' ').any(|word| word.starts_with(query));
                found.then(|| (rank, GlobalSearchEntry::new(target, name, "", None, false)))
            })
            .collect::<Vec<_>>();
        found.sort_by_key(|(rank, _)| *rank);
        let named = found.partition_point(|(rank, _)| *rank == 0);
        let mentioned = found.split_off(named);
        let entries = |found: Vec<(u8, GlobalSearchEntry)>| {
            found.into_iter().map(|(_, entry)| entry).collect()
        };
        (entries(found), entries(mentioned))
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
                        entry.off,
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
                        false,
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
                        false,
                    )
                }),
            &query,
        );
        let (named, mentioned) = self.pages(&query);
        self.results = named
            .into_iter()
            .chain(resources)
            .chain(prompts)
            .chain(contexts)
            .chain(mentioned)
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

    fn ask_content<P: CollectionPage<Request = ContentPageRequest>>(
        source: &mut Source<P>,
        handle: &LibraryRequestHandle,
        request: &ContentPageRequest,
        submit: fn(&LibraryRequestHandle, &ContentPageRequest) -> bool,
    ) -> bool {
        let previous_page = source.page.take();
        let cached_snapshot = handle.page_snapshot_for_request::<P>(request);
        let can_reuse_clean_cache = cached_snapshot
            .as_ref()
            .is_some_and(QuerySnapshot::is_ready);
        let cached_page = cached_snapshot.and_then(QuerySnapshot::into_data);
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
}

/// One source's results, best name matches first and otherwise in page order. Each name is
/// ranked once, not on every comparison.
fn ranked(entries: impl Iterator<Item = GlobalSearchEntry>, query: &str) -> Vec<GlobalSearchEntry> {
    let mut entries = entries.collect::<Vec<_>>();
    entries.sort_by_cached_key(|entry| (entry.off, name_match_rank(&entry.name, query)));
    entries
}

const NO_NAME_MATCH: u8 = 4;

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
        NO_NAME_MATCH
    }
}

#[cfg(test)]
#[path = "global_search_route_tests.rs"]
mod tests;
