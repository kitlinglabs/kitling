use crate::routes::library::library_presenters::ResourceRows;
use domain::{harness::HarnessId, resource::ResourceKind};
use engine::{
    queries::ResourceInstructionFilter,
    read_models::{GlobalInstructionEntry, LibraryStatusReadModel, ResourcePage},
};
use std::rc::Rc;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KindFilter {
    All,
    Skill,
    Agent,
    Command,
    Instruction,
}

impl KindFilter {
    pub const fn resource_kind(self) -> Option<ResourceKind> {
        match self {
            Self::All => None,
            Self::Skill => Some(ResourceKind::Skill),
            Self::Agent => Some(ResourceKind::Agent),
            Self::Command => Some(ResourceKind::Command),
            Self::Instruction => Some(ResourceKind::Instruction),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResourceListView {
    pub total_count: usize,
    pub on_count: usize,
    pub off_count: usize,
    pub page: Option<Arc<ResourcePage>>,
    pub rows: Rc<ResourceRows>,
    pub loading: bool,
}

impl ResourceListView {
    pub fn visible_count(&self) -> usize {
        self.page.as_ref().map_or(0, |page| page.entries.len())
    }

    pub fn selection_target(
        &self,
        selected: Option<&domain::identifiers::ResourceId>,
        choose_index: impl FnOnce(Option<usize>, usize) -> usize,
    ) -> Option<(usize, domain::identifiers::ResourceId)> {
        let entries = &self.page.as_ref()?.entries;
        if entries.is_empty() {
            return None;
        }
        let current = selected.and_then(|id| entries.iter().position(|entry| &entry.id == id));
        let index = choose_index(current, entries.len()).min(entries.len() - 1);
        Some((index, entries[index].id.clone()))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GlobalInstructionSummary {
    pub bundle_digest: String,
    pub id: domain::identifiers::ResourceId,
    pub filename: String,
    pub harnesses: Vec<HarnessId>,
    pub delivered_as: Vec<(HarnessId, String)>,
}

impl GlobalInstructionSummary {
    /// What `harness` calls the file.
    pub(crate) fn filename_for(&self, harness: HarnessId) -> &str {
        self.delivered_as
            .iter()
            .find(|(delivered, _)| *delivered == harness)
            .map_or(self.filename.as_str(), |(_, name)| name.as_str())
    }

    /// Every name the file has: "CLAUDE.md and AGENTS.md".
    pub(crate) fn title(&self) -> String {
        let mut names = Vec::new();
        for harness in &self.harnesses {
            let name = self.filename_for(*harness);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        if names.is_empty() {
            names.push(&self.filename);
        }
        crate::routes::usage::usage_presenters::join_names(&names)
    }
}

/// Keeps user/global instructions in their dedicated harness section instead of duplicating them
/// in resource queries, counts, filters, and search results.
pub const LIBRARY_RESOURCE_INSTRUCTION_FILTER: ResourceInstructionFilter =
    ResourceInstructionFilter::ExcludeGlobal;

pub fn global_instruction_summaries_from_read_model(
    read_model: Option<&LibraryStatusReadModel>,
    harness: Option<HarnessId>,
) -> Vec<GlobalInstructionSummary> {
    read_model.map_or_else(Vec::new, |read_model| {
        read_model
            .global_instructions
            .iter()
            .filter(|entry| harness.is_none_or(|harness| entry.harnesses.contains(&harness)))
            .filter_map(global_instruction_summary)
            .collect()
    })
}

fn global_instruction_summary(entry: &GlobalInstructionEntry) -> Option<GlobalInstructionSummary> {
    Some(GlobalInstructionSummary {
        bundle_digest: entry.bundle_digest.clone(),
        id: domain::identifiers::ResourceId::try_new(entry.id.clone()).ok()?,
        filename: entry.filename.clone(),
        harnesses: entry.harnesses.clone(),
        delivered_as: entry.delivered_as.clone(),
    })
}

pub fn project_resource_list_view(
    page: Option<(Arc<ResourcePage>, Rc<ResourceRows>)>,
    refreshing: bool,
    page_matches_request: bool,
) -> ResourceListView {
    let mut view = page
        .filter(|_| page_matches_request || refreshing)
        .map_or_else(ResourceListView::default, |(page, rows)| {
            derive_resource_page_list_view(&page, rows)
        });
    view.loading = refreshing && !page_matches_request;
    view
}

pub fn derive_resource_page_list_view(
    page: &Arc<ResourcePage>,
    rows: Rc<ResourceRows>,
) -> ResourceListView {
    ResourceListView {
        total_count: page.total_count,
        on_count: page.on_count,
        off_count: page.off_count,
        page: Some(Arc::clone(page)),
        rows,
        loading: false,
    }
}

pub const fn kind_index(kind: ResourceKind) -> usize {
    match kind {
        ResourceKind::Skill => 0,
        ResourceKind::Agent => 1,
        ResourceKind::Command => 2,
        ResourceKind::Instruction => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_app::resource_test_support::test_resource_page;
    use engine::queries::ResourcePageRequest;

    #[test]
    fn refresh_keeps_published_rows_and_startup_has_no_fallback() {
        let request = ResourcePageRequest::new(0, 32, "", None);
        let page = Arc::new(test_resource_page(&request, Vec::new()));
        let rows = || Some((Arc::clone(&page), Rc::default()));
        for matches in [true, false] {
            let refreshing = project_resource_list_view(rows(), true, matches);
            assert_eq!(refreshing.loading, !matches);
            assert!(Arc::ptr_eq(
                refreshing
                    .page
                    .as_ref()
                    .unwrap_or_else(|| panic!("retained page")),
                &page
            ));
        }
        assert!(
            project_resource_list_view(rows(), false, false)
                .page
                .is_none()
        );
        assert!(project_resource_list_view(None, true, false).loading);
        assert_eq!(
            project_resource_list_view(None, false, false).visible_count(),
            0
        );
    }
}
