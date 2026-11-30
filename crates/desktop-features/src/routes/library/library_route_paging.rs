//! Resource paging for the Library route: starting, finishing, and accepting page requests, and
//! the memo of the shown page with pending deletions hidden. The pure request transitions these
//! apply live in `library_route_page_transitions.rs`.

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::page_transitions::PageRequest;
use super::{LibraryRoute, ProjectedPageCache, ResourcePageAcceptance, ResourcePageFailure};
use crate::routes::library::library_presenters::{ResourceRowLabels, resource_row_labels};
use crate::routes::library::optimistic_projection::hide_pending_deletions;
use desktop_app::library_queries::{LibraryQueryKey, LibraryQueryStore};
use desktop_app::paged_collection::PrefixRevalidation;
use domain::harness::HarnessId;
use engine::{
    queries::{ResourceFilterOperator, ResourcePageRequest},
    read_models::ResourcePage,
};

impl LibraryRoute {
    pub(crate) fn start_initial_resource_page_request(
        &mut self,
        request: ResourcePageRequest,
    ) -> ResourcePageRequest {
        debug_assert_eq!(request.offset, 0);
        let revalidation = self
            .model
            .library_resource_page
            .as_ref()
            .filter(|page| page.matches_request(&request))
            .and_then(|page| PrefixRevalidation::new(page.entries.len(), request.limit));
        self.start_resource_page_request(request, revalidation)
    }

    pub(crate) fn start_next_resource_page_request(
        &mut self,
        limit: usize,
    ) -> Option<ResourcePageRequest> {
        let request = self
            .page_request
            .next(self.model.library_resource_page.as_deref(), limit)?;
        self.page_request.continue_with(request.clone());
        Some(request)
    }

    pub(crate) fn retry_resource_page_request(&mut self) -> Option<ResourcePageRequest> {
        self.page_request.failure()?;
        let mut request = self.page_request.request()?.clone();
        request.offset = 0;
        Some(self.start_initial_resource_page_request(request))
    }

    fn start_resource_page_request(
        &mut self,
        request: ResourcePageRequest,
        revalidation: Option<PrefixRevalidation>,
    ) -> ResourcePageRequest {
        self.page_request = PageRequest::start(request.clone(), revalidation);
        request
    }

    pub(crate) fn finish_resource_page_request(&mut self, request: &ResourcePageRequest) -> bool {
        self.page_request.finish(request)
    }

    pub(crate) fn fail_resource_page_request(&mut self, request: &ResourcePageRequest) -> bool {
        self.page_request.fail(request)
    }

    /// Fails the pending request when the failed query `key` is the collection it reads.
    pub(crate) fn fail_resource_page_query(&mut self, key: &LibraryQueryKey) -> bool {
        self.page_request.fail_key(key)
    }

    pub(crate) const fn resource_page_pending(&self) -> bool {
        self.page_request.is_pending()
    }

    /// Whether `request` is the one in flight.
    pub(crate) fn resource_page_request_pending(&self, request: &ResourcePageRequest) -> bool {
        self.page_request.is_pending() && self.page_request.request() == Some(request)
    }

    /// The request in flight when `key` is the collection it reads.
    pub(crate) fn pending_resource_page_for(
        &self,
        key: &LibraryQueryKey,
    ) -> Option<ResourcePageRequest> {
        self.page_request
            .request()
            .filter(|request| {
                self.page_request.is_pending() && LibraryQueryStore::resource_key(request) == *key
            })
            .cloned()
    }

    pub(crate) const fn resource_page_failure(&self) -> Option<ResourcePageFailure> {
        self.page_request.failure()
    }

    pub(crate) fn resource_page_matches_current_request(&self) -> bool {
        self.model
            .library_resource_page
            .as_ref()
            .zip(self.page_request.request())
            .is_some_and(|(page, request)| page.matches_request(request))
    }

    pub(crate) fn reset_resource_page_state(&mut self) {
        self.model.library_resource_page = None;
        self.page_request = PageRequest::None;
    }

    /// The accepted page with pending deletions hidden. It is memoized until the page or a
    /// pending deletion changes; with nothing to hide it is the accepted page itself.
    #[cfg(test)]
    pub(crate) fn projected_resource_page(&self) -> Option<Arc<ResourcePage>> {
        self.projected_resource_rows().map(|(page, _)| page)
    }

    /// The shown page with each row's display labels, memoized with the page. The labels are
    /// re-derived when the harness lens changes or the minute their relative recency reads from
    /// passes, reusing the shown page.
    pub(crate) fn projected_resource_rows(
        &self,
    ) -> Option<(Arc<ResourcePage>, Rc<[ResourceRowLabels]>)> {
        let base = self.model.library_resource_page.as_ref()?;
        let lens = self.row_harness_lens();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
            });
        let recency_minute = now_ms / 60_000;
        let mut cache = self.projected_page.borrow_mut();
        let projected = match cache.as_ref() {
            Some(cache) if Arc::ptr_eq(&cache.base, base) => {
                if cache.lens == lens && cache.recency_minute == recency_minute {
                    return Some((Arc::clone(&cache.projected), Rc::clone(&cache.rows)));
                }
                Arc::clone(&cache.projected)
            }
            _ => match hide_pending_deletions(Cow::Borrowed(base.as_ref()), |id| {
                self.resource_deletions.state(id).is_some()
            }) {
                Cow::Borrowed(_) => Arc::clone(base),
                Cow::Owned(page) => Arc::new(page),
            },
        };
        let rows = resource_row_labels(&projected, lens, now_ms);
        *cache = Some(ProjectedPageCache {
            base: Arc::clone(base),
            projected: Arc::clone(&projected),
            lens,
            recency_minute,
            rows: Rc::clone(&rows),
        });
        Some((projected, rows))
    }

    /// The harness whose per-harness status the rows describe: only an "is" harness filter.
    fn row_harness_lens(&self) -> Option<HarnessId> {
        self.model
            .harness_filter
            .filter(|_| self.model.harness_operator == ResourceFilterOperator::Is)
    }

    /// Drops the memo when the pending deletions change, and before in-place page edits so
    /// `Arc::make_mut` does not copy a page only the memo shares.
    pub(super) fn release_projected_page(&mut self) {
        self.projected_page.get_mut().take();
    }

    /// Accepts the query store's shared page without copying it; an accepted page is copied only
    /// when activity coverage must be marked unavailable on it.
    pub(crate) fn accept_library_page(
        &mut self,
        page: Arc<ResourcePage>,
    ) -> ResourcePageAcceptance {
        if !self.page_request.answered_by(&page) {
            return ResourcePageAcceptance::Ignored;
        }
        if self.page_request.revalidating(&page) {
            return ResourcePageAcceptance::Revalidating;
        }
        self.release_projected_page();
        let acceptance = self
            .page_request
            .accept(&mut self.model.library_resource_page, page);
        if self.model.activity_coverage_unavailable {
            self.mark_page_coverage_unavailable();
        }
        self.settle_committed_deletions();
        acceptance
    }

    /// A committed deletion settles once an accepted page no longer lists the Resource.
    fn settle_committed_deletions(&mut self) {
        self.resource_deletions
            .settle(self.model.library_resource_page.as_deref());
    }
}
