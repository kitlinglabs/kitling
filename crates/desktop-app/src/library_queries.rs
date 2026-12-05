//! Typed keys, the per-Library query store, and contiguous paging over its collection pages.

use crate::query_state::{QueryAttemptToken, QueryCache, QueryLoadState, QuerySnapshot};
use domain::{
    identifiers::ResourceId,
    prompt_context::{ContextCollection, ContextCollectionSummary, ContextDocument, Prompt},
};
use engine::{
    content::ContentPageRequest,
    contexts::{
        ContextCollectionPage, ContextDocumentPage, ContextDocumentPageRequest, RenderedContext,
    },
    errors::RequestError,
    prompts::PromptPage,
    queries::ResourcePageRequest,
    read_models::{LibraryStatusReadModel, ResourceDetail, ResourcePage},
    upstream::{LibrarySkill, UpstreamSourceStatus},
};
use runtime::errors::SupervisorError;
use std::sync::Arc;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ResourceCollectionKey {
    pub(crate) query: String,
    pub(crate) kind: Option<domain::resource::ResourceKind>,
    pub(crate) kind_operator: engine::queries::ResourceFilterOperator,
    pub(crate) harness: Option<domain::harness::HarnessId>,
    pub(crate) harness_operator: engine::queries::ResourceFilterOperator,
    pub(crate) scope: engine::queries::ResourceScope,
    pub(crate) activity_window: engine::insights::activity::ActivityWindow,
    pub(crate) sort: engine::insights::resource_ordering::ResourceSort,
    pub(crate) instruction_filter: engine::queries::ResourceInstructionFilter,
    pub(crate) only_off: bool,
    pub(crate) tag: Option<engine::queries::ResourceTagFilter>,
    pub(crate) source: Option<domain::identifiers::UpstreamSourceId>,
}

impl ResourceCollectionKey {
    #[must_use]
    pub fn from_request(request: &ResourcePageRequest) -> Self {
        Self {
            query: request.query.clone(),
            kind: request.kind,
            kind_operator: request.kind_operator,
            harness: request.harness,
            harness_operator: request.harness_operator,
            scope: request.scope.clone(),
            activity_window: request.activity_window,
            sort: request.sort,
            instruction_filter: request.instruction_filter,
            only_off: request.only_off,
            tag: request.tag.clone(),
            source: request.source.clone(),
        }
    }

    #[must_use]
    pub fn from_page(page: &ResourcePage) -> Self {
        Self {
            query: page.query.clone(),
            kind: page.kind,
            kind_operator: page.kind_operator,
            harness: page.harness,
            harness_operator: page.harness_operator,
            scope: page.scope.clone(),
            activity_window: page.activity_window,
            sort: page.sort,
            instruction_filter: page.instruction_filter,
            only_off: page.only_off,
            tag: page.tag.clone(),
            source: page.source.clone(),
        }
    }

    #[must_use]
    pub fn page_request(&self, offset: usize, limit: usize) -> ResourcePageRequest {
        let request = ResourcePageRequest::new(offset, limit, self.query.clone(), self.kind)
            .with_scope(self.scope.clone())
            .with_kind_operator(self.kind_operator)
            .with_harness_operator(self.harness_operator)
            .with_activity_window(self.activity_window)
            .with_sort(self.sort)
            .with_instruction_filter(self.instruction_filter)
            .with_only_off(self.only_off)
            .with_tag(self.tag.clone())
            .with_source(self.source.clone());
        if let Some(harness) = self.harness {
            request.for_harness(harness)
        } else {
            request
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum QueryFamily {
    Status,
    ResourceCollection,
    ResourceDetail,
    PromptCollection,
    PromptDetail,
    ContextCollection,
    ContextCollectionDetail,
    ContextDocumentCollection,
    ContextDocument,
    ContextRendered,
    Sources,
    HarnessPlugins,
    LibrarySkills,
}

impl QueryFamily {
    /// What the Library's sources decide: the sources themselves, what the harnesses' plugins
    /// came to, and the Library's Skills Discover matches (a source brings or takes them).
    pub(crate) const SOURCES: [Self; 3] =
        [Self::Sources, Self::HarnessPlugins, Self::LibrarySkills];
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum LibraryQueryKey {
    Status,
    ResourceCollection(ResourceCollectionKey),
    ResourceDetail(ResourceId),
    PromptCollection {
        query: String,
    },
    PromptDetail(String),
    ContextCollection {
        query: String,
    },
    ContextCollectionDetail(String),
    ContextDocumentCollection {
        collection_id: String,
        query: String,
    },
    ContextDocument(String),
    /// A Context, by id or slug, rendered for loading with its files' current status.
    ContextRendered(String),
    /// Every source with its members and last update check, oldest first. Each read builds every
    /// member's three-way plan, so it is read again only when the sources change.
    Sources,
    /// What Kitling did with the plugins the harnesses load, and what each plugin it brought in
    /// left out.
    HarnessPlugins,
    /// Every Skill of the Library by name, for Discover's "In your Library".
    LibrarySkills,
}

impl LibraryQueryKey {
    pub(crate) const fn family(&self) -> QueryFamily {
        match self {
            Self::Status => QueryFamily::Status,
            Self::ResourceCollection(_) => QueryFamily::ResourceCollection,
            Self::ResourceDetail(_) => QueryFamily::ResourceDetail,
            Self::PromptCollection { .. } => QueryFamily::PromptCollection,
            Self::PromptDetail(_) => QueryFamily::PromptDetail,
            Self::ContextCollection { .. } => QueryFamily::ContextCollection,
            Self::ContextCollectionDetail(_) => QueryFamily::ContextCollectionDetail,
            Self::ContextDocumentCollection { .. } => QueryFamily::ContextDocumentCollection,
            Self::ContextDocument(_) => QueryFamily::ContextDocument,
            Self::ContextRendered(_) => QueryFamily::ContextRendered,
            Self::Sources => QueryFamily::Sources,
            Self::HarnessPlugins => QueryFamily::HarnessPlugins,
            Self::LibrarySkills => QueryFamily::LibrarySkills,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CachedQueryValue {
    // Shared so each cache snapshot clones a pointer, not the payload.
    Status(Arc<LibraryStatusReadModel>),
    ResourcePage(Arc<ResourcePage>),
    ResourceDetail(Arc<ResourceDetail>),
    PromptPage(Arc<PromptPage>),
    Prompt(Arc<Prompt>),
    ContextCollections(Arc<ContextCollectionPage>),
    ContextCollection(Arc<ContextCollection>),
    ContextDocuments(Arc<ContextDocumentPage>),
    ContextDocument(Arc<ContextDocument>),
    ContextRendered(Arc<RenderedContext>),
    Sources(Arc<Vec<UpstreamSourceStatus>>),
    HarnessPlugins(Arc<HarnessPluginsRead>),
    LibrarySkills(Arc<Vec<LibrarySkill>>),
}

impl CachedQueryValue {
    fn key(&self) -> LibraryQueryKey {
        match self {
            Self::Status(_) => LibraryQueryKey::Status,
            Self::ResourcePage(page) => LibraryQueryStore::resource_key_for_page(page),
            Self::ResourceDetail(detail) => {
                LibraryQueryKey::ResourceDetail(detail.resource.id.clone())
            }
            Self::PromptPage(page) => LibraryQueryKey::PromptCollection {
                query: page.query.clone(),
            },
            Self::Prompt(prompt) => LibraryQueryKey::PromptDetail(prompt.id.as_str().to_owned()),
            Self::ContextCollections(page) => LibraryQueryKey::ContextCollection {
                query: page.query.clone(),
            },
            Self::ContextCollection(collection) => {
                LibraryQueryKey::ContextCollectionDetail(collection.id.to_string())
            }
            Self::ContextDocuments(page) => LibraryQueryKey::ContextDocumentCollection {
                collection_id: page.collection_id.clone(),
                query: page.query.clone(),
            },
            Self::ContextDocument(document) => {
                LibraryQueryKey::ContextDocument(document.id.to_string())
            }
            Self::ContextRendered(rendered) => {
                LibraryQueryKey::ContextRendered(rendered.id.clone())
            }
            Self::Sources(_) => LibraryQueryKey::Sources,
            Self::HarnessPlugins(_) => LibraryQueryKey::HarnessPlugins,
            Self::LibrarySkills(_) => LibraryQueryKey::LibrarySkills,
        }
    }
}

/// A payload retained in one [`CachedQueryValue`] variant, so snapshots can be read by type.
pub trait CachedQuery: Sized {
    /// The retained payload, when `value` holds this type.
    fn cached(value: &CachedQueryValue) -> Option<&Arc<Self>>;
    /// Moves the payload out of `value`, or returns `value` unchanged for another type.
    ///
    /// # Errors
    ///
    /// Returns `value` unchanged when it holds another type.
    fn take_cached(value: CachedQueryValue) -> Result<Arc<Self>, CachedQueryValue>;
    fn into_cached(value: Arc<Self>) -> CachedQueryValue;
}

macro_rules! cached_query {
    ($($variant:ident => $payload:ty),* $(,)?) => {
        $(
            impl CachedQuery for $payload {
                fn cached(value: &CachedQueryValue) -> Option<&Arc<Self>> {
                    match value {
                        CachedQueryValue::$variant(payload) => Some(payload),
                        _ => None,
                    }
                }

                fn take_cached(value: CachedQueryValue) -> Result<Arc<Self>, CachedQueryValue> {
                    match value {
                        CachedQueryValue::$variant(payload) => Ok(payload),
                        other => Err(other),
                    }
                }

                fn into_cached(value: Arc<Self>) -> CachedQueryValue {
                    CachedQueryValue::$variant(value)
                }
            }
        )*
    };
}

cached_query! {
    Status => LibraryStatusReadModel,
    ResourcePage => ResourcePage,
    ResourceDetail => ResourceDetail,
    PromptPage => PromptPage,
    Prompt => Prompt,
    ContextCollections => ContextCollectionPage,
    ContextCollection => ContextCollection,
    ContextDocuments => ContextDocumentPage,
    ContextDocument => ContextDocument,
    ContextRendered => RenderedContext,
    Sources => Vec<UpstreamSourceStatus>,
    HarnessPlugins => HarnessPluginsRead,
    LibrarySkills => Vec<LibrarySkill>,
}

/// What Kitling did with the plugins the harnesses load at user scope, from the last
/// observation, and what each plugin it brought in left out, from the harnesses' installed
/// copies.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HarnessPluginsRead {
    pub report: engine::plugin_provision::HarnessPluginsReport,
    pub sources: Vec<runtime::sources::harness_plugins::HarnessPluginSource>,
}

pub(crate) struct QueryReadAdmission {
    registration: uuid::Uuid,
    key: LibraryQueryKey,
    attempt: QueryAttemptToken,
}

impl QueryReadAdmission {
    pub(crate) const fn key(&self) -> &LibraryQueryKey {
        &self.key
    }
}

/// The single shared query owner attached to one registered Library.
///
/// Memory is bounded by key rather than by time: each family keeps only the key most recently
/// requested, so a new search, filter, or selected detail drops the previous one once it has
/// settled. Switching Library drops the registration and this store with it.
pub struct LibraryQueryStore {
    cache: QueryCache<LibraryQueryKey, CachedQueryValue>,
    registration: uuid::Uuid,
}

impl Default for LibraryQueryStore {
    fn default() -> Self {
        Self {
            cache: QueryCache::default(),
            registration: uuid::Uuid::new_v4(),
        }
    }
}

impl LibraryQueryStore {
    /// Starts a read of `key`, then drops the settled entries of its family it replaces. `Err`
    /// holds the read of `key` already in flight.
    fn begin(&mut self, key: &LibraryQueryKey) -> Result<QueryAttemptToken, QueryAttemptToken> {
        let attempt = self.cache.begin_attempt(key.clone())?;
        let family = key.family();
        self.cache
            .drop_settled(|other| other.family() == family && other != key);
        Ok(attempt)
    }

    /// The in-flight attempt for `key`, or a new one.
    fn attempt(&mut self, key: &LibraryQueryKey) -> QueryAttemptToken {
        self.begin(key).unwrap_or_else(|in_flight| in_flight)
    }

    pub(crate) fn admit_read(&mut self, key: LibraryQueryKey) -> QueryReadAdmission {
        QueryReadAdmission {
            registration: self.registration,
            attempt: self.attempt(&key),
            key,
        }
    }

    pub(crate) fn accepts_read(&self, admission: &QueryReadAdmission) -> bool {
        self.registration == admission.registration
            && self
                .cache
                .accepts_attempt(&admission.key, admission.attempt)
    }

    pub(crate) fn retire_read(&mut self, admission: &QueryReadAdmission) -> bool {
        self.accepts_read(admission) && self.cache.invalidate(&admission.key)
    }

    #[must_use]
    pub fn resource_key(request: &ResourcePageRequest) -> LibraryQueryKey {
        LibraryQueryKey::ResourceCollection(ResourceCollectionKey::from_request(request))
    }

    pub(crate) fn resource_key_for_page(page: &ResourcePage) -> LibraryQueryKey {
        LibraryQueryKey::ResourceCollection(ResourceCollectionKey::from_page(page))
    }

    #[must_use]
    pub fn prompt_key(request: &ContentPageRequest) -> LibraryQueryKey {
        LibraryQueryKey::PromptCollection {
            query: request.query.clone(),
        }
    }

    #[must_use]
    pub fn context_key(request: &ContentPageRequest) -> LibraryQueryKey {
        LibraryQueryKey::ContextCollection {
            query: request.query.clone(),
        }
    }

    pub(crate) fn context_documents_key(request: &ContextDocumentPageRequest) -> LibraryQueryKey {
        LibraryQueryKey::ContextDocumentCollection {
            collection_id: request.collection_id.clone(),
            query: request.query.clone(),
        }
    }

    pub(crate) fn publish_status(&mut self, value: Arc<LibraryStatusReadModel>) {
        let key = LibraryQueryKey::Status;
        let attempt = self.attempt(&key);
        self.cache
            .publish(&key, attempt, CachedQueryValue::Status(value));
    }

    /// Publishes `value` under its key as the newest read, settling any read of it in flight:
    /// for an answer that already holds what such a read would (the sources a check read at its
    /// end).
    pub(crate) fn publish_read(&mut self, value: CachedQueryValue) -> LibraryQueryKey {
        let key = value.key();
        let attempt = self.attempt(&key);
        self.cache.publish(&key, attempt, value);
        key
    }

    /// Whether a window asking for `key` starts a read: nothing current is held and none runs.
    /// A failed read is tried again only when asked, never when its failure is delivered.
    pub(crate) fn wants_read(&self, key: &LibraryQueryKey) -> bool {
        matches!(
            self.cache.snapshot(key).state,
            QueryLoadState::NeverLoaded
                | QueryLoadState::Stale
                | QueryLoadState::Failed
                | QueryLoadState::RefreshFailed
        )
    }

    /// Whether the sources held name one of `resource_ids` as a member. Sources not read yet
    /// name none.
    pub(crate) fn sources_name_a_member(&self, resource_ids: &[ResourceId]) -> bool {
        !resource_ids.is_empty()
            && self
                .snapshot::<Vec<UpstreamSourceStatus>>(&LibraryQueryKey::Sources)
                .data
                .is_some_and(|sources| {
                    sources.iter().any(|source| {
                        source
                            .members
                            .iter()
                            .any(|member| resource_ids.contains(&member.resource_id))
                    })
                })
    }

    /// Records that the Library's status could not be read, keeping any earlier status, so a
    /// window that attaches afterwards learns of it as one already attached did.
    pub(crate) fn fail_status(&mut self, error: SupervisorError) {
        let key = LibraryQueryKey::Status;
        let attempt = self.attempt(&key);
        self.cache.fail(&key, attempt, error);
    }

    pub(crate) fn complete_read(
        &mut self,
        admission: &QueryReadAdmission,
        result: Result<CachedQueryValue, SupervisorError>,
    ) -> bool {
        if !self.accepts_read(admission) {
            return false;
        }
        let key = &admission.key;
        let result = result.and_then(|value| {
            if value.key() != *key {
                return Err(SupervisorError::MismatchedQuery);
            }
            let cache = &mut self.cache;
            let value = match value {
                CachedQueryValue::ResourcePage(page) => continue_page(cache, key, page),
                CachedQueryValue::PromptPage(page) => continue_page(cache, key, page),
                CachedQueryValue::ContextCollections(page) => continue_page(cache, key, page),
                CachedQueryValue::ContextDocuments(page) => continue_page(cache, key, page),
                value => Some(value),
            };
            value.ok_or_else(|| {
                RequestError::Stale {
                    reason: "the collection changed while its pages loaded".to_owned(),
                }
                .into()
            })
        });
        match result {
            Ok(value) => self.cache.publish(key, admission.attempt, value),
            Err(error) => self.cache.fail(key, admission.attempt, error),
        }
    }

    /// Whether the retained page for `request` is current and serves the requested window. The
    /// page is shared, not copied.
    pub(crate) fn page_ready<P: CollectionPage>(&self, request: &P::Request) -> bool {
        let snapshot = self.snapshot::<P>(&P::key(request));
        snapshot.state == QueryLoadState::Ready
            && snapshot
                .data
                .is_some_and(|page| page_serves_request(page.as_ref(), request))
    }

    /// The retained page cut to `request`'s window. A page that already is that window is shared;
    /// only a wider retained prefix is copied, and only the requested entries.
    pub(crate) fn page_snapshot_for_request<P: CollectionPage>(
        &self,
        request: &P::Request,
    ) -> QuerySnapshot<Arc<P>> {
        self.snapshot::<P>(&P::key(request))
            .map(|page| page_for_request(page, request))
    }

    /// The retained `T` for `key`, with its load state. The payload is shared, never copied.
    pub(crate) fn snapshot<T: CachedQuery>(&self, key: &LibraryQueryKey) -> QuerySnapshot<Arc<T>> {
        self.cache
            .snapshot(key)
            .map(|value| T::cached(&value).cloned())
    }

    pub(crate) fn invalidate_family(&mut self, family: QueryFamily) -> usize {
        let keys = self.keys_for_family(family);
        keys.iter().filter(|key| self.cache.invalidate(key)).count()
    }

    pub(crate) fn invalidate(&mut self, key: &LibraryQueryKey) -> bool {
        self.cache.invalidate(key)
    }

    pub(crate) fn needs_revalidation(&self, key: &LibraryQueryKey) -> bool {
        self.cache.needs_revalidation(key)
    }

    pub(crate) fn keys_for_family(&self, family: QueryFamily) -> Vec<LibraryQueryKey> {
        self.cache
            .keys()
            .filter(|key| key.family() == family)
            .cloned()
            .collect()
    }

    /// Where `key`'s read stands, without sharing its value.
    pub(crate) fn load_state(&self, key: &LibraryQueryKey) -> QueryLoadState {
        self.cache.snapshot(key).state
    }

    /// The generation of the status the store holds; 0 before the first.
    pub(crate) fn status_generation(&self) -> u64 {
        self.snapshot::<LibraryStatusReadModel>(&LibraryQueryKey::Status)
            .data
            .map_or(0, |status| status.generation.get())
    }

    pub(crate) fn begin_key(&mut self, key: &LibraryQueryKey) -> bool {
        self.begin(key).is_ok()
    }

    /// Whether `key` already holds rows: a Resource, Prompt, Context, or note list with at
    /// least one entry, or any other query that has answered. A verify fault can wait for them
    /// (`crate::verify_faults::ReadFault::after_rows`).
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub(crate) fn holds_rows(&self, key: &LibraryQueryKey) -> bool {
        fn page_rows<P: CollectionPage>(store: &LibraryQueryStore, key: &LibraryQueryKey) -> bool {
            store
                .snapshot::<P>(key)
                .data
                .is_some_and(|page| !page.entries().is_empty())
        }
        match key {
            LibraryQueryKey::ResourceCollection(_) => page_rows::<ResourcePage>(self, key),
            LibraryQueryKey::PromptCollection { .. } => page_rows::<PromptPage>(self, key),
            LibraryQueryKey::ContextCollection { .. } => {
                page_rows::<ContextCollectionPage>(self, key)
            }
            LibraryQueryKey::ContextDocumentCollection { .. } => {
                page_rows::<ContextDocumentPage>(self, key)
            }
            _ => self.cache.snapshot(key).data.is_some(),
        }
    }

    pub(crate) fn fail_key(&mut self, key: &LibraryQueryKey, error: SupervisorError) -> bool {
        let attempt = self.attempt(key);
        self.cache.fail(key, attempt, error)
    }
}

/// A collection page whose contiguous continuations extend one retained first page.
pub trait CollectionPage: CachedQuery + Clone {
    type Entry: Clone;
    type Request;

    fn window(&mut self) -> (&mut usize, &mut usize, &mut Vec<Self::Entry>);
    fn offset(&self) -> usize;
    fn limit(&self) -> usize;
    fn entries(&self) -> &[Self::Entry];
    fn total_count(&self) -> usize;
    fn request_window(request: &Self::Request) -> (usize, usize);
    /// The query key a read of `request` is retained under.
    fn key(request: &Self::Request) -> LibraryQueryKey;
    /// This page's collection header carrying `entries` as the window at `offset` and `limit`.
    #[must_use]
    fn with_window(&self, offset: usize, limit: usize, entries: Vec<Self::Entry>) -> Self;
    /// Whether `next` belongs to the same collection as this retained first page.
    fn continued_by(&self, next: &Self) -> bool;
    /// Whether `request` reads this page's collection.
    fn serves(&self, _request: &Self::Request) -> bool {
        true
    }
    /// Adopts the collection-wide totals `next` reports.
    fn absorb(&mut self, next: &Self);
}

macro_rules! collection_page_window {
    ($entry:ty, $request:ty, $key:path) => {
        type Entry = $entry;
        type Request = $request;

        fn window(&mut self) -> (&mut usize, &mut usize, &mut Vec<$entry>) {
            (&mut self.offset, &mut self.limit, &mut self.entries)
        }

        fn offset(&self) -> usize {
            self.offset
        }

        fn limit(&self) -> usize {
            self.limit
        }

        fn entries(&self) -> &[$entry] {
            &self.entries
        }

        fn total_count(&self) -> usize {
            self.total_count
        }

        fn request_window(request: &$request) -> (usize, usize) {
            (request.offset, request.limit)
        }

        fn key(request: &$request) -> LibraryQueryKey {
            $key(request)
        }
    };
}

impl CollectionPage for ResourcePage {
    collection_page_window!(
        engine::read_models::ResourceListEntry,
        ResourcePageRequest,
        LibraryQueryStore::resource_key
    );

    fn with_window(&self, offset: usize, limit: usize, entries: Vec<Self::Entry>) -> Self {
        Self {
            library_id: self.library_id.clone(),
            generation: self.generation,
            query: self.query.clone(),
            kind: self.kind,
            kind_operator: self.kind_operator,
            harness: self.harness,
            harness_operator: self.harness_operator,
            scope: self.scope.clone(),
            activity_window: self.activity_window,
            sort: self.sort,
            instruction_filter: self.instruction_filter,
            only_off: self.only_off,
            tag: self.tag.clone(),
            source: self.source.clone(),
            offset,
            limit,
            total_count: self.total_count,
            kind_counts: self.kind_counts,
            harness_counts: self.harness_counts.clone(),
            entries,
        }
    }

    fn continued_by(&self, next: &Self) -> bool {
        self.generation == next.generation
            && ResourceCollectionKey::from_page(self) == ResourceCollectionKey::from_page(next)
    }

    fn absorb(&mut self, next: &Self) {
        self.generation = next.generation;
        self.total_count = next.total_count;
        self.kind_counts = next.kind_counts;
        self.harness_counts.clone_from(&next.harness_counts);
    }
}

impl CollectionPage for PromptPage {
    collection_page_window!(
        domain::prompt_context::PromptSummary,
        ContentPageRequest,
        LibraryQueryStore::prompt_key
    );

    fn with_window(&self, offset: usize, limit: usize, entries: Vec<Self::Entry>) -> Self {
        Self {
            offset,
            limit,
            query: self.query.clone(),
            total_count: self.total_count,
            entries,
        }
    }

    fn continued_by(&self, next: &Self) -> bool {
        self.query == next.query && self.limit != 0
    }

    fn absorb(&mut self, next: &Self) {
        self.total_count = next.total_count;
    }
}

impl CollectionPage for ContextCollectionPage {
    collection_page_window!(
        ContextCollectionSummary,
        ContentPageRequest,
        LibraryQueryStore::context_key
    );

    fn with_window(&self, offset: usize, limit: usize, entries: Vec<Self::Entry>) -> Self {
        Self {
            offset,
            limit,
            query: self.query.clone(),
            total_count: self.total_count,
            entries,
        }
    }

    fn continued_by(&self, next: &Self) -> bool {
        self.query == next.query && self.limit != 0
    }

    fn absorb(&mut self, next: &Self) {
        self.total_count = next.total_count;
    }
}

impl CollectionPage for ContextDocumentPage {
    collection_page_window!(
        domain::prompt_context::ContextDocumentSummary,
        ContextDocumentPageRequest,
        LibraryQueryStore::context_documents_key
    );

    fn with_window(&self, offset: usize, limit: usize, entries: Vec<Self::Entry>) -> Self {
        Self {
            collection_id: self.collection_id.clone(),
            offset,
            limit,
            query: self.query.clone(),
            total_count: self.total_count,
            entries,
        }
    }

    fn continued_by(&self, next: &Self) -> bool {
        self.collection_id == next.collection_id && self.query == next.query && self.limit != 0
    }

    fn serves(&self, request: &ContextDocumentPageRequest) -> bool {
        self.collection_id == request.collection_id && self.query == request.query
    }

    fn absorb(&mut self, next: &Self) {
        self.total_count = next.total_count;
    }
}

/// Resolves a read of `incoming` against the page retained under `key`. A first page replaces
/// the retained value; a continuation moves the retained prefix out of the cache and appends to
/// it in place. The prefix is copied only while a snapshot of it is still held. `None` means the
/// collection changed underneath its pages; the retained prefix is then put back untouched.
fn continue_page<P: CollectionPage>(
    cache: &mut QueryCache<LibraryQueryKey, CachedQueryValue>,
    key: &LibraryQueryKey,
    incoming: Arc<P>,
) -> Option<CachedQueryValue> {
    if incoming.offset() == 0 {
        return Some(P::into_cached(incoming));
    }
    let retained = cache.value_mut(key)?;
    let existing = match P::take_cached(retained.take()?) {
        Ok(existing) => existing,
        Err(other) => {
            *retained = Some(other);
            return None;
        }
    };
    if !extends(existing.as_ref(), incoming.as_ref()) {
        *retained = Some(P::into_cached(existing));
        return None;
    }
    match merge_page(
        Arc::unwrap_or_clone(existing),
        Arc::unwrap_or_clone(incoming),
    ) {
        Ok(merged) => Some(P::into_cached(Arc::new(merged))),
        Err(existing) => {
            *retained = Some(P::into_cached(Arc::new(existing)));
            None
        }
    }
}

/// Whether `incoming` is the contiguous continuation of the retained first page `existing`.
fn extends<P: CollectionPage>(existing: &P, incoming: &P) -> bool {
    existing.continued_by(incoming)
        && existing.offset() == 0
        && incoming.offset() == existing.entries().len()
}

/// Appends the contiguous continuation `incoming` to the retained first page `existing` in
/// place. A continuation that does not extend `existing` returns it unchanged as the error.
fn merge_page<P: CollectionPage>(mut existing: P, mut incoming: P) -> Result<P, P> {
    if !extends(&existing, &incoming) {
        return Err(existing);
    }
    existing.absorb(&incoming);
    let (_, _, next_entries) = incoming.window();
    let (_, limit, entries) = existing.window();
    entries.append(next_entries);
    *limit = entries.len();
    Ok(existing)
}

/// Whether [`page_for_request`] can serve `request` from the retained `page`.
fn page_serves_request<P: CollectionPage>(page: &P, request: &P::Request) -> bool {
    let (request_offset, request_limit) = P::request_window(request);
    let loaded = page.entries().len();
    page.serves(request)
        && ((page.offset() == request_offset && page.limit() == request_limit)
            || (page.offset() == 0
                && request_offset <= loaded
                && loaded
                    >= page
                        .total_count()
                        .min(request_offset.saturating_add(request_limit))))
}

/// Shares the retained page when it is exactly `request`'s window; a narrower window of a longer
/// retained prefix is copied out of it, and only the requested entries.
fn page_for_request<P: CollectionPage>(page: Arc<P>, request: &P::Request) -> Option<Arc<P>> {
    if !page_serves_request(page.as_ref(), request) {
        return None;
    }
    let (request_offset, request_limit) = P::request_window(request);
    if page.offset() == request_offset && page.limit() == request_limit {
        return Some(page);
    }
    let entries = page.entries();
    let end = request_offset
        .saturating_add(request_limit)
        .min(entries.len());
    let window = entries.get(request_offset..end).map(<[P::Entry]>::to_vec)?;
    Some(Arc::new(page.with_window(
        request_offset,
        request_limit,
        window,
    )))
}

#[cfg(test)]
#[path = "library_queries_tests.rs"]
mod tests;
