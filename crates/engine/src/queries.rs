//! Typed application queries and bounded request objects.

use domain::discovery::DiscoveryScan;

use domain::{harness::HarnessId, resource::ResourceKind};

use crate::insights::{activity::ActivityWindow, resource_ordering::ResourceSort};
use crate::read_models::SourceRefreshResult;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ResourceFilterOperator {
    #[default]
    Is,
    IsNot,
}

impl ResourceFilterOperator {
    #[must_use]
    pub const fn matches(self, equal: bool) -> bool {
        match self {
            Self::Is => equal,
            Self::IsNot => !equal,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ResourcePageRequest {
    pub offset: usize,
    pub limit: usize,
    pub query: String,
    pub kind: Option<ResourceKind>,
    pub kind_operator: ResourceFilterOperator,
    pub harness: Option<HarnessId>,
    pub harness_operator: ResourceFilterOperator,
    pub scope: ResourceScope,
    pub activity_window: ActivityWindow,
    /// `SQLite` ordering applied before pagination.
    pub sort: ResourceSort,
    pub instruction_filter: ResourceInstructionFilter,
    pub off_filter: ResourceOffFilter,
    pub tag: Option<ResourceTagFilter>,
    pub source: Option<domain::identifiers::UpstreamSourceId>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ResourceTagFilter {
    Tag(String),
    Untagged,
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum ResourceScope {
    #[default]
    User,
    Project(String),
    /// Select only what belongs to one project alone: Resources connected to it that are not
    /// user-level, so a project page lists what the repository adds rather than the whole
    /// Library again.
    ProjectOnly(String),
}

impl ResourceScope {
    #[must_use]
    pub fn project(project_id: impl Into<String>) -> Self {
        Self::Project(project_id.into())
    }

    #[must_use]
    pub fn project_only(project_id: impl Into<String>) -> Self {
        Self::ProjectOnly(project_id.into())
    }

    #[must_use]
    pub fn project_id(&self) -> Option<&str> {
        match self {
            Self::User => None,
            Self::Project(project_id) | Self::ProjectOnly(project_id) => Some(project_id),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ResourceInstructionFilter {
    #[default]
    All,
    ExcludeGlobal,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ResourceOffFilter {
    #[default]
    All,
    OnlyOn,
    OnlyOff,
}

/// Selects one Resource of a kind by its id, slug, or display name.
///
/// Resolution prefers an exact id, then an exact slug, then a case-insensitive name. More than
/// one match at the winning tier is ambiguous and is reported as such, never guessed.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ResourceSelector {
    pub kind: ResourceKind,
    pub value: String,
}

pub const MAX_RESOLUTION_CANDIDATES: usize = 16;

pub const MAX_RESOURCE_DRAFT_PAGE_SIZE: usize = 128;

pub const MAX_RESOURCE_PAGE_SIZE: usize = 512;

impl SourceRefreshResult {
    #[must_use]
    pub fn into_discovery_scan(self) -> DiscoveryScan {
        DiscoveryScan {
            report: self.report,
            candidates: self
                .candidates
                .into_iter()
                .map(|candidate| candidate.candidate)
                .collect(),
        }
    }
}

impl ResourcePageRequest {
    #[must_use]
    pub fn new(
        offset: usize,
        limit: usize,
        query: impl Into<String>,
        kind: Option<domain::resource::ResourceKind>,
    ) -> Self {
        Self {
            offset,
            limit: limit.clamp(1, MAX_RESOURCE_PAGE_SIZE),
            query: query.into(),
            kind,
            kind_operator: crate::queries::ResourceFilterOperator::Is,
            harness: None,
            harness_operator: crate::queries::ResourceFilterOperator::Is,
            scope: ResourceScope::default(),
            activity_window: crate::insights::activity::ActivityWindow::Lifetime,
            sort: crate::insights::resource_ordering::ResourceSort::Name,
            instruction_filter: ResourceInstructionFilter::All,
            off_filter: ResourceOffFilter::All,
            tag: None,
            source: None,
        }
    }

    #[must_use]
    pub const fn for_harness(mut self, harness: domain::harness::HarnessId) -> Self {
        self.harness = Some(harness);
        self
    }

    #[must_use]
    pub const fn with_kind_operator(
        mut self,
        operator: crate::queries::ResourceFilterOperator,
    ) -> Self {
        self.kind_operator = operator;
        self
    }

    #[must_use]
    pub const fn with_harness_operator(
        mut self,
        operator: crate::queries::ResourceFilterOperator,
    ) -> Self {
        self.harness_operator = operator;
        self
    }

    #[must_use]
    pub fn for_project(mut self, project_id: impl Into<String>) -> Self {
        self.scope = ResourceScope::project(project_id);
        self
    }

    #[must_use]
    pub fn with_scope(mut self, scope: ResourceScope) -> Self {
        self.scope = scope;
        self
    }

    #[must_use]
    pub const fn with_activity_window(
        mut self,
        window: crate::insights::activity::ActivityWindow,
    ) -> Self {
        self.activity_window = window;
        self
    }

    /// Selects the ordering applied before pagination.
    #[must_use]
    pub const fn with_sort(
        mut self,
        sort: crate::insights::resource_ordering::ResourceSort,
    ) -> Self {
        self.sort = sort;
        self
    }

    #[must_use]
    pub const fn with_instruction_filter(mut self, filter: ResourceInstructionFilter) -> Self {
        self.instruction_filter = filter;
        self
    }

    #[must_use]
    pub const fn with_off_filter(mut self, off_filter: ResourceOffFilter) -> Self {
        self.off_filter = off_filter;
        self
    }

    #[must_use]
    pub fn with_tag(mut self, tag: Option<ResourceTagFilter>) -> Self {
        self.tag = tag;
        self
    }

    #[must_use]
    pub fn with_source(mut self, source: Option<domain::identifiers::UpstreamSourceId>) -> Self {
        self.source = source;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ids::{Generation, LibraryId},
        read_models::ResourcePage,
    };

    #[test]
    fn resource_page_identity_includes_the_project_lens() {
        let request = ResourcePageRequest::new(0, 10, "", None).for_project("project-a");
        let page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);

        assert!(page.matches_request(&request));
        assert!(
            page.matches_request(
                &ResourcePageRequest::new(10, 10, "", None).for_project("project-a")
            )
        );
        assert!(!page.matches_request(&ResourcePageRequest::new(0, 10, "", None)));
        assert!(
            !page.matches_request(
                &ResourcePageRequest::new(0, 10, "", None).for_project("project-b")
            )
        );
    }

    #[test]
    fn resource_page_identity_distinguishes_filter_operators() {
        let request =
            ResourcePageRequest::new(0, 1, "", Some(domain::resource::ResourceKind::Skill))
                .for_harness(domain::harness::HarnessId::Codex);
        let page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
        assert!(
            !page.matches_request(
                &request
                    .clone()
                    .with_kind_operator(crate::queries::ResourceFilterOperator::IsNot)
            )
        );
        assert!(
            !page.matches_request(
                &request
                    .clone()
                    .with_harness_operator(crate::queries::ResourceFilterOperator::IsNot)
            )
        );
        assert!(!page.matches_request(&request.clone().with_off_filter(ResourceOffFilter::OnlyOn)));
        assert!(
            !page.matches_request(&request.clone().with_off_filter(ResourceOffFilter::OnlyOff))
        );
        assert!(!page.matches_request(&request.with_tag(Some(ResourceTagFilter::Untagged))));
    }
}
