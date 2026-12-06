//! One Library collection query browsed page by page, shared by the Prompt and Context
//! browsers.
//!
//! This is the only place in presentation that pages a collection through the Library query
//! store, so a change to how pages are cached touches this file alone. A read the Library answers
//! busy is asked again quietly ([`BUSY_BACKOFF`]); only one still busy after that, or one that
//! failed, becomes the collection's error.

use crate::busy_backoff::{BusyRetry, is_busy};
use crate::debounce::Debounced;
use desktop_app::library_queries::{CollectionPage, LibraryQueryKey};
use desktop_app::paged_collection::{
    CollectionPageContents, PageAcceptance, PagedCollection, PagedCollectionRequest,
};
use desktop_app::query_state::QueryLoadState;
use desktop_app::supervisor::LibraryRequestHandle;
use engine::content::ContentPageRequest;
use engine::contexts::ContextCollectionPage;
use engine::prompts::PromptPage;
use gpui::{Context, SharedString};
use std::time::Duration;

const PROMPT_UNAVAILABLE: &str = "Prompt access is unavailable while the Library is reconnecting.";
const PROMPT_QUEUE_FULL: &str = "The Prompt request queue stayed full past every quiet retry.";
const CONTEXT_UNAVAILABLE: &str =
    "Context access is unavailable while the Library is reconnecting.";
const CONTEXT_QUEUE_FULL: &str = "The Context request queue stayed full past every quiet retry.";

pub(crate) const LOAD_FAILED_DESCRIPTION: &str = "Nothing in your Library changed.";
pub(crate) const REFRESH_FAILED: &str = "Couldn’t refresh";
pub(crate) const TRY_AGAIN: &str = "Try again";

pub(crate) trait QueriedPage: CollectionPage + CollectionPageContents {
    const UNAVAILABLE: &'static str;
    const QUEUE_FULL: &'static str;

    fn request(page: &PagedCollectionRequest) -> Self::Request;
    fn submit(handle: &LibraryRequestHandle, request: &Self::Request) -> bool;
}

impl QueriedPage for PromptPage {
    const UNAVAILABLE: &'static str = PROMPT_UNAVAILABLE;
    const QUEUE_FULL: &'static str = PROMPT_QUEUE_FULL;

    fn request(page: &PagedCollectionRequest) -> ContentPageRequest {
        ContentPageRequest::new(page.offset, page.limit, page.query.clone())
    }

    fn submit(handle: &LibraryRequestHandle, request: &ContentPageRequest) -> bool {
        handle.request_prompt_page(request)
    }
}

impl QueriedPage for ContextCollectionPage {
    const UNAVAILABLE: &'static str = CONTEXT_UNAVAILABLE;
    const QUEUE_FULL: &'static str = CONTEXT_QUEUE_FULL;

    fn request(page: &PagedCollectionRequest) -> ContentPageRequest {
        ContentPageRequest::new(page.offset, page.limit, page.query.clone())
    }

    fn submit(handle: &LibraryRequestHandle, request: &ContentPageRequest) -> bool {
        handle.request_context_collections(request)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PageUpdate {
    acceptance: Option<PageAcceptance>,
    notify: bool,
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

    pub(crate) const fn acceptance(self) -> Option<PageAcceptance> {
        self.acceptance
    }

    pub(crate) const fn changed(self) -> bool {
        matches!(
            self.acceptance,
            Some(PageAcceptance::Replaced | PageAcceptance::Updated)
        )
    }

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
    key: Option<LibraryQueryKey>,
    debounce: Debounced,
    loading: bool,
    error: Option<SharedString>,
    request_handle: Option<LibraryRequestHandle>,
    last_request: Option<PagedCollectionRequest>,
    busy_retry: BusyRetry,
}

impl<P: QueriedPage> PagedQueryCollection<P> {
    pub(crate) fn new(page_size: usize, request_handle: Option<LibraryRequestHandle>) -> Self {
        Self {
            collection: PagedCollection::new(page_size),
            key: None,
            debounce: Debounced::default(),
            loading: false,
            error: None,
            request_handle,
            last_request: None,
            busy_retry: BusyRetry::default(),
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

    #[cfg(test)]
    pub(crate) const fn pages_mut(&mut self) -> &mut PagedCollection<P> {
        &mut self.collection
    }

    #[cfg(test)]
    pub(crate) const fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
    }

    pub(crate) fn set_request_handle(&mut self, request_handle: Option<LibraryRequestHandle>) {
        self.key = None;
        self.debounce.cancel();
        self.begin_read();
        self.loading = false;
        self.request_handle = request_handle;
    }

    pub(crate) fn clear(&mut self) {
        self.collection.clear();
        self.key = None;
        self.debounce.cancel();
        self.begin_read();
        self.last_request = None;
        self.loading = false;
        self.error = None;
    }

    pub(crate) fn debounce_refresh<V: 'static>(
        &mut self,
        cx: &Context<V>,
        refresh: impl FnOnce(&mut V, &mut Context<V>) + 'static,
    ) {
        self.debounce.schedule_input(cx, refresh);
    }

    pub(crate) fn refresh(&mut self, query: String) -> PageUpdate {
        self.debounce.cancel();
        self.begin_read();
        let request = self.collection.first_page(query);
        self.request_page(&request)
    }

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

    pub(crate) fn retry(&mut self) -> PageUpdate {
        self.begin_read();
        self.ask_again()
    }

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
            self.busy_retry.schedule_after(pause, cx, move |view, cx| {
                let update = collection(view).ask_again();
                apply(view, update, cx);
            });
        }
    }

    fn begin_read(&mut self) {
        self.busy_retry.reset();
    }

    fn ask_again(&mut self) -> PageUpdate {
        let request = self.last_request.clone().unwrap_or_else(|| {
            self.collection
                .first_page(self.collection.query().to_owned())
        });
        self.request_page(&request)
    }

    fn busy(&mut self, message: SharedString) -> PageUpdate {
        let Some(pause) = self.busy_retry.next_pause() else {
            tracing::warn!(error = %message, "a collection read stayed busy past every retry");
            self.loading = false;
            self.error = Some(message);
            return PageUpdate::render();
        };
        self.loading = true;
        self.error = None;
        PageUpdate {
            retry_after: Some(pause),
            ..PageUpdate::render()
        }
    }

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
        let request = P::request(page_request);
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
        self.busy_retry.reset();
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
