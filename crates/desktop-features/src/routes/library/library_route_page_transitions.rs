//! The Library route's Resource page request as one value: what was asked, and whether it is in
//! flight, settled, or failed. A page or failure applies only to the request it answers, which
//! the page's own filters and window identify (the query store delivers by collection key, so a
//! later delivery of the same collection is the same data, never another request's).

use super::{ResourcePageAcceptance, ResourcePageFailure};
use desktop_app::library_queries::{LibraryQueryKey, LibraryQueryStore, ResourceCollectionKey};
use desktop_app::paged_collection::PrefixRevalidation;
use engine::{queries::ResourcePageRequest, read_models::ResourcePage};
use std::sync::Arc;

/// The current Resource page request.
#[derive(Default)]
pub(crate) enum PageRequest {
    /// Nothing asked since the last reset.
    #[default]
    None,
    /// The request is in flight.
    Pending(PageAsk),
    /// The request ended: answered, or finished without a page (search open, detached).
    Settled(PageAsk),
    /// The request failed; Try again asks for its collection from the start.
    Failed(PageAsk),
}

/// A request and the background revalidation of the shown prefix it belongs to.
pub(crate) struct PageAsk {
    request: ResourcePageRequest,
    revalidation: Option<PrefixRevalidation>,
}

impl PageRequest {
    pub(super) const fn start(
        request: ResourcePageRequest,
        revalidation: Option<PrefixRevalidation>,
    ) -> Self {
        Self::Pending(PageAsk {
            request,
            revalidation,
        })
    }

    const fn ask(&self) -> Option<&PageAsk> {
        match self {
            Self::None => None,
            Self::Pending(ask) | Self::Settled(ask) | Self::Failed(ask) => Some(ask),
        }
    }

    pub(super) fn request(&self) -> Option<&ResourcePageRequest> {
        self.ask().map(|ask| &ask.request)
    }

    pub(super) fn revalidation(&self) -> Option<&PrefixRevalidation> {
        self.ask().and_then(|ask| ask.revalidation.as_ref())
    }

    pub(crate) const fn is_pending(&self) -> bool {
        matches!(self, Self::Pending(_))
    }

    pub(crate) const fn failure(&self) -> Option<ResourcePageFailure> {
        match self {
            Self::Failed(ask) => Some(ResourcePageFailure {
                offset: ask.request.offset,
            }),
            _ => None,
        }
    }

    /// Moves the pending `request` on to `next`; any other request is left alone.
    fn end(&mut self, request: &ResourcePageRequest, next: fn(PageAsk) -> Self) -> bool {
        if !matches!(self, Self::Pending(ask) if ask.request == *request) {
            return false;
        }
        let Self::Pending(ask) = std::mem::take(self) else {
            return false;
        };
        *self = next(ask);
        true
    }

    /// Asks for `next`, a continuation of this ended request, carrying on its revalidation.
    pub(super) fn continue_with(&mut self, next: ResourcePageRequest) {
        let revalidation = match std::mem::take(self) {
            Self::Settled(ask) | Self::Failed(ask) => ask.revalidation,
            Self::None | Self::Pending(_) => None,
        };
        *self = Self::start(next, revalidation);
    }

    /// Ends the pending `request` without a page.
    pub(super) fn finish(&mut self, request: &ResourcePageRequest) -> bool {
        self.end(request, Self::Settled)
    }

    pub(super) fn fail(&mut self, request: &ResourcePageRequest) -> bool {
        self.end(request, Self::Failed)
    }

    /// Fails the pending request when `key` is the collection it reads.
    pub(super) fn fail_key(&mut self, key: &LibraryQueryKey) -> bool {
        let Some(request) = self
            .request()
            .filter(|request| LibraryQueryStore::resource_key(request) == *key)
            .cloned()
        else {
            return false;
        };
        self.fail(&request)
    }

    /// Whether `page` answers the pending request.
    pub(super) fn answered_by(&self, page: &ResourcePage) -> bool {
        matches!(self, Self::Pending(ask) if answers_request(page, &ask.request))
    }

    /// A page of the collection that does not yet cover the revalidated prefix: the request
    /// settles and the next one continues the revalidation.
    pub(super) fn revalidating(&mut self, page: &ResourcePage) -> bool {
        let Self::Pending(ask) = self else {
            return false;
        };
        let Some(refresh) = ask.revalidation.as_mut() else {
            return false;
        };
        if refresh.accept(page.entries.len(), page.total_count) {
            return false;
        }
        let Self::Pending(ask) = std::mem::take(self) else {
            return false;
        };
        *self = Self::Settled(ask);
        true
    }

    /// Takes `page` for the pending request it answers; whether it ended a revalidation.
    pub(super) fn accept(
        &mut self,
        current_page: &mut Option<Arc<ResourcePage>>,
        page: impl Into<Arc<ResourcePage>>,
    ) -> ResourcePageAcceptance {
        let page = page.into();
        if !self.answered_by(&page) {
            return ResourcePageAcceptance::Ignored;
        }
        let Self::Pending(mut ask) = std::mem::take(self) else {
            return ResourcePageAcceptance::Ignored;
        };
        let acceptance = if ask.revalidation.take().is_some() || ask.request.offset == 0 {
            ResourcePageAcceptance::Initial
        } else {
            ResourcePageAcceptance::Continuation
        };
        *current_page = Some(page);
        *self = Self::Settled(ask);
        acceptance
    }

    /// The next request: the revalidation's next window, or the page's continuation.
    pub(super) fn next(
        &self,
        page: Option<&ResourcePage>,
        limit: usize,
    ) -> Option<ResourcePageRequest> {
        let current = self.request()?;
        if self.is_pending() {
            return None;
        }
        if let Some(refresh) = self.revalidation() {
            return Some(
                ResourceCollectionKey::from_request(current)
                    .page_request(refresh.loaded_count(), limit),
            );
        }
        next_resource_page_request(page?, current, false, limit)
    }
}

pub(super) fn next_resource_page_request(
    page: &ResourcePage,
    current_request: &ResourcePageRequest,
    pending: bool,
    limit: usize,
) -> Option<ResourcePageRequest> {
    if pending || !page.matches_request(current_request) || page.entries.len() >= page.total_count {
        return None;
    }
    Some(ResourceCollectionKey::from_page(page).page_request(page.entries.len(), limit))
}

/// Whether `page` is the authoritative prefix `request` waits for: offset zero and long enough
/// to cover the requested window.
fn answers_request(page: &ResourcePage, request: &ResourcePageRequest) -> bool {
    page.matches_request(request)
        && page.offset == 0
        && page.entries.len()
            >= request
                .offset
                .saturating_add(request.limit)
                .min(page.total_count)
}
