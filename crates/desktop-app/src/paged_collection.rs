use std::sync::Arc;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PagedCollectionRequest {
    pub offset: usize,
    pub limit: usize,
    pub query: String,
}

/// A plain collection page, for exercising [`PagedCollection`] without a Library read model.
#[cfg(any(test, feature = "test-support"))]
pub struct PagedCollectionPage<T> {
    pub offset: usize,
    pub query: String,
    pub total_count: usize,
    pub entries: Vec<T>,
}

/// A retained collection page a [`PagedCollection`] can browse without copying its entries.
pub trait CollectionPageContents {
    type Entry;

    fn page_offset(&self) -> usize;
    fn page_query(&self) -> &str;
    fn page_total_count(&self) -> usize;
    fn page_entries(&self) -> &[Self::Entry];
}

// The Library's collection pages, browsed by the Prompt and Context routes.
macro_rules! collection_page_contents {
    ($($page:ty => $entry:ty),* $(,)?) => {
        $(
            impl CollectionPageContents for $page {
                type Entry = $entry;

                fn page_offset(&self) -> usize {
                    self.offset
                }

                fn page_query(&self) -> &str {
                    &self.query
                }

                fn page_total_count(&self) -> usize {
                    self.total_count
                }

                fn page_entries(&self) -> &[$entry] {
                    &self.entries
                }
            }
        )*
    };
}

collection_page_contents! {
    engine::prompts::PromptPage => domain::prompt_context::PromptSummary,
    engine::contexts::ContextCollectionPage => domain::prompt_context::ContextCollectionSummary,
    engine::contexts::ContextDocumentPage => domain::prompt_context::ContextDocumentSummary,
}

#[cfg(any(test, feature = "test-support"))]
impl<T> CollectionPageContents for PagedCollectionPage<T> {
    type Entry = T;

    fn page_offset(&self) -> usize {
        self.offset
    }

    fn page_query(&self) -> &str {
        &self.query
    }

    fn page_total_count(&self) -> usize {
        self.total_count
    }

    fn page_entries(&self) -> &[T] {
        &self.entries
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageAcceptance {
    Replaced,
    Updated,
    Revalidating,
    Rejected,
}

pub struct PrefixRevalidation {
    target_count: usize,
    loaded_count: usize,
}

impl PrefixRevalidation {
    #[must_use]
    pub const fn new(current_count: usize, page_size: usize) -> Option<Self> {
        if current_count > page_size {
            Some(Self {
                target_count: current_count,
                loaded_count: 0,
            })
        } else {
            None
        }
    }

    #[must_use]
    pub const fn loaded_count(&self) -> usize {
        self.loaded_count
    }

    pub fn accept(&mut self, loaded_count: usize, total_count: usize) -> bool {
        self.loaded_count = loaded_count;
        loaded_count >= self.target_count.min(total_count)
    }
}

/// A browsed collection that shares the retained page it last accepted instead of copying it.
pub struct PagedCollection<P> {
    page_size: usize,
    query: String,
    total_count: usize,
    page: Option<Arc<P>>,
    revalidation: Option<PrefixRevalidation>,
}

impl<P: CollectionPageContents> PagedCollection<P> {
    /// # Panics
    ///
    /// Panics when `page_size` is zero.
    #[must_use]
    pub fn new(page_size: usize) -> Self {
        assert!(
            page_size > 0,
            "paged collections require a non-zero page size"
        );
        Self {
            page_size,
            query: String::new(),
            total_count: 0,
            page: None,
            revalidation: None,
        }
    }

    pub fn first_page(&self, query: impl Into<String>) -> PagedCollectionRequest {
        PagedCollectionRequest {
            offset: 0,
            limit: self.page_size,
            query: query.into(),
        }
    }

    #[must_use]
    pub fn next_page(&self) -> Option<PagedCollectionRequest> {
        if let Some(refresh) = &self.revalidation {
            return Some(PagedCollectionRequest {
                offset: refresh.loaded_count(),
                limit: self.page_size,
                query: self.query.clone(),
            });
        }
        self.has_more().then(|| PagedCollectionRequest {
            offset: self.entries().len(),
            limit: self.page_size,
            query: self.query.clone(),
        })
    }

    pub fn begin_request(&mut self, request: &PagedCollectionRequest) {
        if request.offset == 0 {
            if request.query != self.query {
                self.query.clone_from(&request.query);
                self.total_count = 0;
                self.page = None;
            }
            self.revalidation = PrefixRevalidation::new(self.entries().len(), request.limit);
        }
    }

    pub fn accept(&mut self, page: impl Into<Arc<P>>) -> PageAcceptance {
        let page = page.into();
        if page.page_offset() != 0 {
            return PageAcceptance::Rejected;
        }
        let same_query = self.query == page.page_query();
        if same_query
            && let Some(refresh) = &mut self.revalidation
            && !refresh.accept(page.page_entries().len(), page.page_total_count())
        {
            return PageAcceptance::Revalidating;
        }
        self.revalidation = None;
        let acceptance = if same_query && !self.is_empty() {
            PageAcceptance::Updated
        } else {
            PageAcceptance::Replaced
        };
        if !same_query {
            page.page_query().clone_into(&mut self.query);
        }
        self.total_count = page.page_total_count().max(page.page_entries().len());
        self.page = Some(page);
        acceptance
    }

    pub fn clear(&mut self) {
        self.revalidation = None;
        self.query.clear();
        self.total_count = 0;
        self.page = None;
    }

    pub fn entries(&self) -> &[P::Entry] {
        self.page
            .as_deref()
            .map(P::page_entries)
            .unwrap_or_default()
    }

    #[must_use]
    pub const fn total_count(&self) -> usize {
        self.total_count
    }

    /// The query of the first page last requested or accepted.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries().is_empty()
    }

    #[must_use]
    pub fn has_more(&self) -> bool {
        self.entries().len() < self.total_count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_page_replaces_entries_and_tracks_the_authoritative_total() {
        let mut collection = PagedCollection::<PagedCollectionPage<i32>>::new(2);

        assert_eq!(
            collection.accept(PagedCollectionPage {
                offset: 0,
                query: "design".into(),
                total_count: 3,
                entries: vec![1, 2],
            }),
            PageAcceptance::Replaced
        );
        assert_eq!(collection.entries(), &[1, 2]);
        assert_eq!(collection.total_count(), 3);
        assert_eq!(
            collection.next_page(),
            Some(PagedCollectionRequest {
                offset: 2,
                limit: 2,
                query: "design".into(),
            })
        );
    }

    #[test]
    fn refresh_retains_visible_prefix_until_its_depth_is_revalidated() {
        let mut collection = PagedCollection::<PagedCollectionPage<i32>>::new(2);
        collection.accept(PagedCollectionPage {
            offset: 0,
            query: "design".into(),
            total_count: 8,
            entries: vec![1, 2, 3, 4],
        });
        collection.begin_request(&collection.first_page("design"));
        assert_eq!(
            collection.accept(PagedCollectionPage {
                offset: 0,
                query: "design".into(),
                total_count: 8,
                entries: vec![2, 3]
            }),
            PageAcceptance::Revalidating
        );
        assert_eq!(collection.entries(), &[1, 2, 3, 4]);
        assert_eq!(
            collection.next_page().map(|request| request.offset),
            Some(2)
        );
        assert_eq!(
            collection.accept(PagedCollectionPage {
                offset: 0,
                query: "design".into(),
                total_count: 8,
                entries: vec![2, 3, 4, 5]
            }),
            PageAcceptance::Updated
        );
        assert_eq!(collection.entries(), &[2, 3, 4, 5]);
        collection.begin_request(&collection.first_page("design"));
        assert_eq!(
            collection.accept(PagedCollectionPage {
                offset: 0,
                query: "design".into(),
                total_count: 1,
                entries: vec![5]
            }),
            PageAcceptance::Updated
        );
        assert_eq!(collection.entries(), &[5]);
        assert!(!collection.has_more());
    }

    #[test]
    fn authoritative_prefix_updates_keep_continuation_and_distinguish_query_replacement() {
        let mut collection = PagedCollection::<PagedCollectionPage<i32>>::new(2);
        collection.accept(PagedCollectionPage {
            offset: 0,
            query: "design".into(),
            total_count: 5,
            entries: vec![1, 2],
        });
        assert_eq!(
            collection.accept(PagedCollectionPage {
                offset: 0,
                query: "design".into(),
                total_count: 5,
                entries: vec![1, 2, 3, 4],
            }),
            PageAcceptance::Updated
        );
        assert_eq!(collection.entries(), &[1, 2, 3, 4]);
        assert_eq!(
            collection.next_page().map(|request| request.offset),
            Some(4)
        );
        assert_eq!(
            collection.accept(PagedCollectionPage {
                offset: 0,
                query: "design".into(),
                total_count: 1,
                entries: vec![4],
            }),
            PageAcceptance::Updated
        );
        assert_eq!(collection.entries(), &[4]);
        assert!(!collection.has_more());
        assert_eq!(
            collection.accept(PagedCollectionPage {
                offset: 0,
                query: "other".into(),
                total_count: 1,
                entries: vec![9],
            }),
            PageAcceptance::Replaced
        );
    }

    #[test]
    fn a_new_query_always_starts_at_offset_zero() {
        let mut collection = PagedCollection::<PagedCollectionPage<usize>>::new(64);
        collection.accept(PagedCollectionPage {
            offset: 0,
            query: "old query".into(),
            total_count: 1,
            entries: vec![1],
        });
        let request = collection.first_page("new query");

        assert_eq!(
            request,
            PagedCollectionRequest {
                offset: 0,
                limit: 64,
                query: "new query".into(),
            }
        );
        collection.begin_request(&request);
        assert!(collection.is_empty());
        assert_eq!(collection.total_count(), 0);
    }
}
