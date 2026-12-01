//! Hides Resources whose deletion is pending from the accepted page, so a confirmed delete does
//! not flash back before the authoritative page arrives. Creates and edits are not projected:
//! their completion invalidates the page, which then re-reads itself.

use super::library_projection::kind_index;
use domain::identifiers::ResourceId;
use engine::read_models::{ResourceListEntry, ResourcePage};
use std::borrow::Cow;

/// Removes only known Resource identities from a retained page.  Unknown filtered membership is
/// intentionally left to authoritative revalidation rather than guessing at counts.
pub(crate) fn hide_pending_deletions(
    page: Cow<'_, ResourcePage>,
    is_pending_deletion: impl Fn(&ResourceId) -> bool,
) -> Cow<'_, ResourcePage> {
    let is_pending = |entry: &ResourceListEntry| is_pending_deletion(&entry.id);
    if !page.entries.iter().any(is_pending) {
        return page;
    }
    let mut page = page;
    let projected = page.to_mut();
    let mut removed_kinds = [0_usize; 4];
    projected.entries.retain(|entry| {
        let remove = is_pending(entry);
        if remove {
            removed_kinds[kind_index(entry.kind)] += 1;
        }
        !remove
    });
    projected.total_count = projected
        .total_count
        .saturating_sub(removed_kinds.iter().sum());
    for (count, removed) in projected.kind_counts.iter_mut().zip(removed_kinds) {
        *count = count.saturating_sub(removed);
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::{
        ids::{Generation, LibraryId},
        queries::ResourcePageRequest,
    };

    #[test]
    fn deleting_one_of_many_never_projects_a_false_empty_page() {
        let request = ResourcePageRequest::new(0, 10, "", None);
        let mut page =
            ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
        page.total_count = 2;
        page.kind_counts = [2, 0, 0, 0];
        page.entries = (0..2)
            .map(|index| engine::read_models::ResourceListEntry {
                id: desktop_app::test_id(format!("resource-{index}")),
                slug: desktop_app::test_id(format!("resource-{index}")),
                name: format!("Resource {index}"),
                description: String::new(),
                kind: domain::resource::ResourceKind::Skill,
                file_count: 1,
                source_count: 0,
                tags: Vec::new(),
                available_harnesses: Vec::new(),
                plugin_harnesses: Vec::new(),
                harness_source_status: None,
                harness_installation_status: None,
                insights: engine::insights::activity::ResourceInsightSummary::empty(
                    engine::insights::activity::ActivityWindow::default(),
                ),
                head: None,
                off: false,
                origin_summary: None,
                edited_in: None,
                waiting_edit: None,
            })
            .collect();
        let projected = hide_pending_deletions(Cow::Borrowed(&page), |id| {
            *id == desktop_app::test_id::<domain::identifiers::ResourceId>("resource-0")
        });
        assert_eq!(projected.entries.len(), 1);
        assert_eq!(projected.entries[0].id, "resource-1");
        assert_eq!(projected.total_count, 1);
    }

    #[test]
    fn unknown_membership_does_not_change_authoritative_counts() {
        let request = ResourcePageRequest::new(0, 10, "", None);
        let page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
        assert!(matches!(
            hide_pending_deletions(Cow::Borrowed(&page), |_| false),
            Cow::Borrowed(_)
        ));
    }
}
