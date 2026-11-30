//! Typed application queries and bounded request objects.

use domain::discovery::DiscoveryScan;

use domain::{harness::HarnessId, resource::ResourceKind};

use crate::insights::{activity::ActivityWindow, resource_ordering::ResourceSort};
use crate::read_models::SourceRefreshResult;

/// Comparison applied to a categorical Resource filter.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ResourceFilterOperator {
    /// Include matching resources.
    #[default]
    Is,
    /// Include resources that do not match.
    IsNot,
}

impl ResourceFilterOperator {
    /// Applies this comparison to a property match.
    #[must_use]
    pub const fn matches(self, equal: bool) -> bool {
        match self {
            Self::Is => equal,
            Self::IsNot => !equal,
        }
    }
}

/// A bounded request for resource summaries.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ResourcePageRequest {
    /// Zero-based offset into the filtered, canonical resource order.
    pub offset: usize,
    /// Maximum number of entries to return.
    pub limit: usize,
    /// Case-insensitive name, description, or tag query.
    pub query: String,
    /// Optional kind filter.
    pub kind: Option<ResourceKind>,
    /// Comparison for the kind filter; ignored when no kind is selected.
    pub kind_operator: ResourceFilterOperator,
    /// Optional Harness availability filter, compared using `harness_operator`.
    pub harness: Option<HarnessId>,
    /// Comparison for the Harness availability filter; ignored without a Harness.
    pub harness_operator: ResourceFilterOperator,
    /// Resource availability lens. The user lens retains the unscoped Library query, while a
    /// project lens selects resources connected to one registered project.
    pub scope: ResourceScope,
    /// Activity range used for the compact insight summaries.
    pub activity_window: ActivityWindow,
    /// `SQLite` ordering applied before pagination.
    pub sort: ResourceSort,
    /// Whether user/global instruction resources are included in the page.
    pub instruction_filter: ResourceInstructionFilter,
    /// Only resources needing attention: a source gone missing or an installation out of sync.
    pub needs_attention: bool,
    /// Only Resources that are off (Turn off).
    pub only_off: bool,
    /// Only Resources carrying one tag, or only those with none.
    pub tag: Option<ResourceTagFilter>,
}

/// The Tag filter: one tag's Resources, or the untagged ones.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ResourceTagFilter {
    /// Resources carrying this tag, exactly as stored.
    Tag(String),
    /// Resources with no tag.
    Untagged,
}

/// The project lens applied to one indexed Resource query.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum ResourceScope {
    /// Preserve the existing Library-wide query behavior.
    #[default]
    User,
    /// Select resources connected to one project-scoped source or installation target.
    Project(String),
    /// Select only what belongs to one project alone: Resources connected to it that are not
    /// user-level, so a project page lists what the repository adds rather than the whole
    /// Library again.
    ProjectOnly(String),
}

impl ResourceScope {
    /// Creates a project lens for one registered project identity.
    #[must_use]
    pub fn project(project_id: impl Into<String>) -> Self {
        Self::Project(project_id.into())
    }

    /// Creates a lens over what belongs to one registered project alone.
    #[must_use]
    pub fn project_only(project_id: impl Into<String>) -> Self {
        Self::ProjectOnly(project_id.into())
    }

    /// Returns the selected project identity, when this is a project lens.
    #[must_use]
    pub fn project_id(&self) -> Option<&str> {
        match self {
            Self::User => None,
            Self::Project(project_id) | Self::ProjectOnly(project_id) => Some(project_id),
        }
    }
}

/// Controls whether global instruction resources are promoted into their own Library section.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ResourceInstructionFilter {
    /// Include all resources matching the other request filters.
    #[default]
    All,
    /// Exclude user/global instructions from the paginated resource list.
    ExcludeGlobal,
}

/// Selects one Resource of a kind by its id, slug, or display name.
///
/// Resolution prefers an exact id, then an exact slug, then a case-insensitive name. More than
/// one match at the winning tier is ambiguous and is reported as such, never guessed.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ResourceSelector {
    /// Kind the selected Resource must have.
    pub kind: ResourceKind,
    /// Resource id, slug, or display name.
    pub value: String,
}

/// Maximum number of candidates reported for an ambiguous selector.
pub const MAX_RESOLUTION_CANDIDATES: usize = 16;

/// Maximum number of drafts returned by one draft listing.
pub const MAX_RESOURCE_DRAFT_PAGE_SIZE: usize = 128;

/// Hard upper bound for one resource-page response.
pub const MAX_RESOURCE_PAGE_SIZE: usize = 512;

impl SourceRefreshResult {
    /// The discovered artifacts, for the setup review model.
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
    /// Creates a bounded resource-page request.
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
            needs_attention: false,
            only_off: false,
            tag: None,
        }
    }

    /// Restricts this request to resources currently available in one native harness.
    #[must_use]
    pub const fn for_harness(mut self, harness: domain::harness::HarnessId) -> Self {
        self.harness = Some(harness);
        self
    }

    /// Selects the comparison for the kind filter.
    #[must_use]
    pub const fn with_kind_operator(
        mut self,
        operator: crate::queries::ResourceFilterOperator,
    ) -> Self {
        self.kind_operator = operator;
        self
    }

    /// Selects the comparison for Harness availability.
    #[must_use]
    pub const fn with_harness_operator(
        mut self,
        operator: crate::queries::ResourceFilterOperator,
    ) -> Self {
        self.harness_operator = operator;
        self
    }

    /// Restricts this request to resources connected to one project-scoped target or source.
    #[must_use]
    pub fn for_project(mut self, project_id: impl Into<String>) -> Self {
        self.scope = ResourceScope::project(project_id);
        self
    }

    /// Selects the user/global lens or one project lens for this request.
    #[must_use]
    pub fn with_scope(mut self, scope: ResourceScope) -> Self {
        self.scope = scope;
        self
    }

    /// Selects the activity range embedded in each list entry.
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

    /// Selects whether user/global instructions are promoted out of the resource page.
    #[must_use]
    pub const fn with_instruction_filter(mut self, filter: ResourceInstructionFilter) -> Self {
        self.instruction_filter = filter;
        self
    }

    /// Restricts this request to resources needing attention, or lifts that restriction.
    #[must_use]
    pub const fn with_needs_attention(mut self, needs_attention: bool) -> Self {
        self.needs_attention = needs_attention;
        self
    }

    /// Restricts this request to Resources that are off (Filters › Off), or lifts that
    /// restriction.
    #[must_use]
    pub const fn with_only_off(mut self, only_off: bool) -> Self {
        self.only_off = only_off;
        self
    }

    /// Restricts this request to one tag's Resources or the untagged ones (Filters › Tag, a
    /// tag's page), or lifts that restriction.
    #[must_use]
    pub fn with_tag(mut self, tag: Option<ResourceTagFilter>) -> Self {
        self.tag = tag;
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
        assert!(!page.matches_request(&request.clone().with_needs_attention(true)));
        assert!(!page.matches_request(&request.clone().with_only_off(true)));
        assert!(!page.matches_request(&request.with_tag(Some(ResourceTagFilter::Untagged))));
    }
}
