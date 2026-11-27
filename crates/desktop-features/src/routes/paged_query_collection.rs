//! One Library collection query browsed page by page, shared by the Prompt and Context
//! browsers.
//!
//! This is the only place in presentation that pages a collection through the Library query
//! store, so a change to how pages are cached touches this file alone. A read the Library answers
//! busy is asked again quietly ([`BUSY_BACKOFF`]); only one still busy after that, or one that
//! failed, becomes the collection's error.

use crate::busy_backoff::{BUSY_BACKOFF, is_busy};
use crate::debounce::Debounced;
use desktop_app::library_queries::{CollectionPage, LibraryQueryKey};
use desktop_app::paged_collection::{
    CollectionPageContents, PageAcceptance, PagedCollection, PagedCollectionRequest,
};
use desktop_app::query_state::QueryLoadState;
use desktop_app::supervisor::LibraryRequestHandle;
use engine::content::ContentPageRequest;
use engine::contexts::{ContextCollectionPage, ContextDocumentPage, ContextDocumentPageRequest};
use engine::prompts::PromptPage;
use gpui::{Context, SharedString};
use std::time::Duration;

const PROMPT_UNAVAILABLE: &str = "Prompt access is unavailable while the Library is reconnecting.";
const PROMPT_QUEUE_FULL: &str = "The Prompt request queue stayed full past every quiet retry.";
const CONTEXT_UNAVAILABLE: &str =
    "Context access is unavailable while the Library is reconnecting.";
const CONTEXT_QUEUE_FULL: &str = "The Context request queue stayed full past every quiet retry.";

/// The line under a collection's first-load error: a failed read loses nothing.
pub(crate) const LOAD_FAILED_DESCRIPTION: &str = "Nothing in your Library changed.";
/// The status beside entries a re-read failed to refresh.
pub(crate) const REFRESH_FAILED: &str = "Couldn’t refresh";
/// The retry of a failed read.
pub(crate) const TRY_AGAIN: &str = "Try again";

/// A Library collection page browsed by query, and how to ask the Library for one window of it.
pub(crate) trait QueriedPage: CollectionPage + CollectionPageContents {
    /// What the collection is read within besides the query: nothing for top-level collections,
    /// the parent Context's id for its documents.
    type Scope: Clone + Default + PartialEq;

    /// The error recorded while no request handle is attached.
    const UNAVAILABLE: &'static str;
    /// The error recorded, and logged, when the request queue still refuses a read after every
    /// quiet retry. Views never show a collection's error text: they draw their own error state.
    const QUEUE_FULL: &'static str;

    fn request(scope: &Self::Scope, page: &PagedCollectionRequest) -> Self::Request;
    fn submit(handle: &LibraryRequestHandle, request: &Self::Request) -> bool;
}

impl QueriedPage for PromptPage {
    type Scope = ();

    const UNAVAILABLE: &'static str = PROMPT_UNAVAILABLE;
    const QUEUE_FULL: &'static str = PROMPT_QUEUE_FULL;

    fn request((): &(), page: &PagedCollectionRequest) -> ContentPageRequest {
        ContentPageRequest::new(page.offset, page.limit, page.query.clone())
    }

    fn submit(handle: &LibraryRequestHandle, request: &ContentPageRequest) -> bool {
        handle.request_prompt_page(request)
    }
}

impl QueriedPage for ContextCollectionPage {
    type Scope = ();

    const UNAVAILABLE: &'static str = CONTEXT_UNAVAILABLE;
    const QUEUE_FULL: &'static str = CONTEXT_QUEUE_FULL;

    fn request((): &(), page: &PagedCollectionRequest) -> ContentPageRequest {
        ContentPageRequest::new(page.offset, page.limit, page.query.clone())
    }

    fn submit(handle: &LibraryRequestHandle, request: &ContentPageRequest) -> bool {
        handle.request_context_collections(request)
    }
}

impl QueriedPage for ContextDocumentPage {
    type Scope = String;

    const UNAVAILABLE: &'static str = CONTEXT_UNAVAILABLE;
    const QUEUE_FULL: &'static str = CONTEXT_QUEUE_FULL;

    fn request(
        collection_id: &String,
        page: &PagedCollectionRequest,
    ) -> ContextDocumentPageRequest {
        ContextDocumentPageRequest::new(
            collection_id.clone(),
            page.offset,
            page.limit,
            page.query.clone(),
        )
    }

    fn submit(handle: &LibraryRequestHandle, request: &ContextDocumentPageRequest) -> bool {
        handle.request_context_documents(request)
    }
}

/// What one paging call did, so the owner can re-derive what it projects from the entries and
/// decide whether to re-render.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PageUpdate {
    acceptance: Option<PageAcceptance>,
    notify: bool,
    /// The Library was busy: ask again after this pause ([`PagedQueryCollection::follow_busy_retry`]).
    retry_after: Option<Duration>,
}

impl PageUpdate {
    const fn render() -> Self {
        Self {
            acceptance: None,
            notify: true,
            retry_after: None,
        }
    }

    /// Folds a later step of the same call into this one. A call can accept several pages while
    /// it revalidates a deep prefix; the strongest acceptance decides what the owner re-derives.
    const fn then(self, later: Self) -> Self {
        const fn strength(acceptance: Option<PageAcceptance>) -> u8 {
            match acceptance {
                None => 0,
                Some(PageAcceptance::Rejected) => 1,
                Some(PageAcceptance::Revalidating) => 2,
                Some(PageAcceptance::Updated) => 3,
                Some(PageAcceptance::Replaced) => 4,
            }
        }
        Self {
            acceptance: if strength(later.acceptance) > strength(self.acceptance) {
                later.acceptance
            } else {
                self.acceptance
            },
            notify: self.notify || later.notify,
            retry_after: match later.retry_after {
                Some(pause) => Some(pause),
                None => self.retry_after,
            },
        }
    }

    /// The strongest acceptance of the pages that entered, if any did.
    pub(crate) const fn acceptance(self) -> Option<PageAcceptance> {
        self.acceptance
    }

    /// Whether the visible entries changed.
    pub(crate) const fn changed(self) -> bool {
        matches!(
            self.acceptance,
            Some(PageAcceptance::Replaced | PageAcceptance::Updated)
        )
    }

    /// Whether the owner should re-render.
    pub(crate) const fn needs_render(self) -> bool {
        self.notify
    }
}

/// One collection query a view browses: its pages, the query key they are read under, the
/// debounce on query edits, and the load state. Pages are shared with the Library query store,
/// never copied. The owner calls it, reacts to the returned [`PageUpdate`] (including
/// [`Self::follow_busy_retry`]), and notifies.
pub(crate) struct PagedQueryCollection<P: QueriedPage> {
    collection: PagedCollection<P>,
    scope: P::Scope,
    key: Option<LibraryQueryKey>,
    debounce: Debounced,
    loading: bool,
    error: Option<SharedString>,
    request_handle: Option<LibraryRequestHandle>,
    /// The page last asked for, which [`Self::retry`] and a busy retry ask for again.
    last_request: Option<PagedCollectionRequest>,
    /// How many busy answers the current read has had.
    busy_answers: u8,
    /// The quiet retry waiting out a busy answer's pause.
    busy_retry: Debounced,
}

impl<P: QueriedPage> PagedQueryCollection<P> {
    pub(crate) fn new(page_size: usize, request_handle: Option<LibraryRequestHandle>) -> Self {
        Self {
            collection: PagedCollection::new(page_size),
            scope: P::Scope::default(),
            key: None,
            debounce: Debounced::default(),
            loading: false,
            error: None,
            request_handle,
            last_request: None,
            busy_answers: 0,
            busy_retry: Debounced::default(),
        }
    }

    pub(crate) fn entries(&self) -> &[<P as CollectionPageContents>::Entry] {
        self.collection.entries()
    }

    pub(crate) const fn total_count(&self) -> usize {
        self.collection.total_count()
    }

    pub(crate) fn has_more(&self) -> bool {
        self.collection.has_more()
    }

    pub(crate) const fn is_loading(&self) -> bool {
        self.loading
    }

    pub(crate) const fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub(crate) const fn request_handle(&self) -> Option<&LibraryRequestHandle> {
        self.request_handle.as_ref()
    }

    /// The pages themselves, for tests that seed a collection without a Library.
    #[cfg(test)]
    pub(crate) const fn pages_mut(&mut self) -> &mut PagedCollection<P> {
        &mut self.collection
    }

    /// Follows the Library session's request handle. A new handle has read nothing yet, so the
    /// key and any pending refresh go; the entries stay visible until the next page replaces
    /// them.
    pub(crate) fn set_request_handle(&mut self, request_handle: Option<LibraryRequestHandle>) {
        self.key = None;
        self.debounce.cancel();
        self.begin_read();
        self.loading = false;
        self.request_handle = request_handle;
    }

    /// Drops every page and the load state, keeping the request handle.
    pub(crate) fn clear(&mut self) {
        self.collection.clear();
        self.scope = P::Scope::default();
        self.key = None;
        self.debounce.cancel();
        self.begin_read();
        self.last_request = None;
        self.loading = false;
        self.error = None;
    }

    /// Browses within `scope` from now on. Entries from another scope are dropped rather than
    /// shown under the wrong parent.
    #[cfg(test)]
    pub(crate) fn set_scope(&mut self, scope: P::Scope) {
        if self.scope != scope {
            self.collection.clear();
            self.scope = scope;
        }
    }

    /// Runs `refresh` on the owner once query edits pause.
    pub(crate) fn debounce_refresh<V: 'static>(
        &mut self,
        cx: &Context<V>,
        refresh: impl FnOnce(&mut V, &mut Context<V>) + 'static,
    ) {
        self.debounce.schedule_input(cx, refresh);
    }

    /// Requests the first page for `query` now, superseding a pending debounced refresh.
    pub(crate) fn refresh(&mut self, query: String) -> PageUpdate {
        self.debounce.cancel();
        self.begin_read();
        let request = self.collection.first_page(query);
        self.request_page(&request)
    }

    /// Requests the page after the loaded entries, unless one is already loading.
    pub(crate) fn load_more(&mut self) -> PageUpdate {
        if self.loading {
            return PageUpdate::default();
        }
        let Some(request) = self.collection.next_page() else {
            return PageUpdate::default();
        };
        self.begin_read();
        self.request_page(&request)
    }

    /// Asks again for the page last asked for (the first page of the current query before any
    /// was), clearing the error: the person's Try again.
    pub(crate) fn retry(&mut self) -> PageUpdate {
        self.begin_read();
        self.ask_again()
    }

    /// Schedules the quiet retry `update` asks for after a busy answer, if it asks for one.
    /// After the pause, `collection` finds this collection on the owner, asks again, and
    /// `apply` takes that update as the owner takes any other, following its busy retry in
    /// turn. A newer read cancels the wait.
    pub(crate) fn follow_busy_retry<V: 'static>(
        &mut self,
        update: PageUpdate,
        cx: &Context<V>,
        collection: fn(&mut V) -> &mut Self,
        apply: fn(&mut V, PageUpdate, &mut Context<V>),
    ) where
        P: 'static,
    {
        if let Some(pause) = update.retry_after {
            self.busy_retry.schedule(pause, cx, move |view, cx| {
                let update = collection(view).ask_again();
                apply(view, update, cx);
            });
        }
    }

    /// Starts a new read: a quiet retry still waiting is dropped, and busy answers count again
    /// from zero.
    fn begin_read(&mut self) {
        self.busy_retry.cancel();
        self.busy_answers = 0;
    }

    /// Requests the page last asked for again.
    fn ask_again(&mut self) -> PageUpdate {
        let request = self.last_request.clone().unwrap_or_else(|| {
            self.collection
                .first_page(self.collection.query().to_owned())
        });
        self.request_page(&request)
    }

    /// A read the Library answered busy, or a request its queue refused: still loading, with a
    /// quiet retry after the next pause of [`BUSY_BACKOFF`]; past the last, `message` is the
    /// error.
    fn busy(&mut self, message: SharedString) -> PageUpdate {
        let Some(pause) = BUSY_BACKOFF.get(usize::from(self.busy_answers)) else {
            tracing::warn!(error = %message, "a collection read stayed busy past every retry");
            self.loading = false;
            self.error = Some(message);
            return PageUpdate::render();
        };
        self.busy_answers = self.busy_answers.saturating_add(1);
        self.loading = true;
        self.error = None;
        PageUpdate {
            retry_after: Some(*pause),
            ..PageUpdate::render()
        }
    }

    /// Applies a change the Library published for `key`; a key this collection does not read
    /// changes nothing.
    pub(crate) fn receive_update(&mut self, key: &LibraryQueryKey) -> PageUpdate {
        if self.key.as_ref() != Some(key) {
            return PageUpdate::default();
        }
        let Some(handle) = self.request_handle.clone() else {
            return PageUpdate::default();
        };
        let Some(snapshot) = handle.snapshot::<P>(key) else {
            return PageUpdate::default();
        };
        match snapshot.state {
            QueryLoadState::Ready | QueryLoadState::RefreshFailed | QueryLoadState::Failed => {
                self.accept_snapshot(&handle)
            }
            // Neither state has a read in flight: the key was dropped for a newer key of its
            // family, or a change retired the read this collection waits for and its answer
            // will never be published. Ask again even while loading.
            QueryLoadState::NeverLoaded | QueryLoadState::Stale => {
                self.begin_read();
                let request = self
                    .collection
                    .first_page(self.collection.query().to_owned());
                self.request_page(&request)
            }
            QueryLoadState::Loading | QueryLoadState::Refreshing => PageUpdate::default(),
        }
    }

    fn request_page(&mut self, page_request: &PagedCollectionRequest) -> PageUpdate {
        let Some(handle) = self.request_handle.clone() else {
            self.loading = false;
            self.error = Some(P::UNAVAILABLE.into());
            return PageUpdate::render();
        };
        let request = P::request(&self.scope, page_request);
        let key = P::key(&request);
        self.last_request = Some(page_request.clone());
        self.collection.begin_request(page_request);
        if handle.page_ready::<P>(&request) {
            self.key = Some(key);
            return self.accept_snapshot(&handle);
        }
        // Until the read lands, show what the store retained for this query rather than nothing.
        let retained_page = handle
            .snapshot::<P>(&key)
            .and_then(|snapshot| snapshot.data);
        self.key = Some(key);
        let mut update = PageUpdate::default();
        if let Some(page) = retained_page
            && self.collection.is_empty()
        {
            update.acceptance = Some(self.collection.accept(page));
        }
        self.collection.begin_request(page_request);
        self.loading = true;
        self.error = None;
        if !P::submit(&handle, &request) {
            return update.then(self.busy(P::QUEUE_FULL.into()));
        }
        update
    }

    fn accept_snapshot(&mut self, handle: &LibraryRequestHandle) -> PageUpdate {
        let Some(key) = self.key.as_ref() else {
            self.loading = false;
            self.error = Some(P::UNAVAILABLE.into());
            return PageUpdate::render();
        };
        let Some(snapshot) = handle.snapshot::<P>(key) else {
            return PageUpdate::default();
        };
        if let Some(error) = snapshot.error {
            let message = crate::presenters::supervisor_error_message(&error).into();
            if is_busy(&error) {
                return self.busy(message);
            }
            self.loading = false;
            self.error = Some(message);
            return PageUpdate::render();
        }
        if snapshot.state != QueryLoadState::Ready {
            return PageUpdate::default();
        }
        let Some(page) = snapshot.data else {
            return PageUpdate::default();
        };
        let acceptance = self.collection.accept(page);
        self.loading = false;
        self.error = None;
        self.busy_answers = 0;
        let update = PageUpdate {
            acceptance: Some(acceptance),
            notify: true,
            retry_after: None,
        };
        if acceptance == PageAcceptance::Revalidating
            && let Some(request) = self.collection.next_page()
        {
            update.then(self.request_page(&request))
        } else {
            update
        }
    }
}

#[cfg(test)]
#[path = "paged_query_collection_tests.rs"]
mod tests;
