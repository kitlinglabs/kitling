//! What each view shows of the Library while changes to its Resources are in flight: pure
//! functions from the published read model and the pending changes ([`PendingResources`]) to
//! the view's rows, so a change shows in the frame after its click, whoever's window it came
//! from. Only the expected field is overlaid: a Resource another actor changed meanwhile still
//! shows that change. Each returns the published value itself when nothing applies.
//!
//! | View | Projection |
//! |---|---|
//! | Library list and Tag page | [`project_page`]: hide Deleted, mark Off |
//! | Usage | [`project_usage`]: hide Deleted, drop Kept and Off rows from the suggestions |
//! | Resource details | [`project_detail`]: Off; closed when Deleted (the list hides it) |
//! | Settings › Sources | [`project_sources`]: members less Deleted; a source left with none goes |
//! | Sidebar and Tag page counts | [`project_tags`]: counts less Deleted, members marked Off |

use super::library_projection::kind_index;
use desktop_app::pending_changes::{Commits, Expected, PendingResources};
use domain::identifiers::ResourceId;
use engine::insights::usage_overview::{HeldBack, UsageOverview, UsageVerdict};
use engine::queries::ResourceOffFilter;
use engine::read_models::{ResourceDetail, ResourcePage, TagSummary};
use engine::upstream::UpstreamSourceStatus;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

/// The Library list's (and a Tag page's) rows: a Resource being deleted is hidden, with the
/// counts it was in; one being turned off or on shows as it will be. Only rows the page lists
/// change, so a filtered page's counts for Resources it doesn't list stay as read.
pub(crate) fn project_page<'a>(
    page: Cow<'a, ResourcePage>,
    pending: &PendingResources,
) -> Cow<'a, ResourcePage> {
    let shown =
        |entry: &engine::read_models::ResourceListEntry| match pending.expected(&entry.id, None) {
            Some(Expected::Deleted) => true,
            Some(Expected::Off(off)) => entry.off != off,
            Some(Expected::Kept(_) | Expected::Written) | None => false,
        };
    if !page.entries.iter().any(shown) {
        return page;
    }
    let mut page = page;
    let projected = page.to_mut();
    let off_filter = projected.off_filter;
    let mut removed_kinds = [0_usize; 4];
    let mut removed_tags: HashMap<String, usize> = HashMap::new();
    let mut removed_untagged = 0_usize;
    let (mut on_added, mut on_removed) = (0_usize, 0_usize);
    let (mut off_added, mut off_removed) = (0_usize, 0_usize);
    let mut record_removed = |entry: &engine::read_models::ResourceListEntry| {
        removed_kinds[kind_index(entry.kind)] += 1;
        if entry.tags.is_empty() {
            removed_untagged += 1;
        } else {
            for tag in &entry.tags {
                *removed_tags.entry(tag.clone()).or_default() += 1;
            }
        }
    };
    projected.entries.retain_mut(|entry| {
        match pending.expected(&entry.id, None) {
            Some(Expected::Deleted) => {
                record_removed(entry);
                if entry.off {
                    off_removed += 1;
                } else {
                    on_removed += 1;
                }
                return false;
            }
            Some(Expected::Off(off)) if entry.off != off => {
                if off {
                    off_added += 1;
                    on_removed += 1;
                } else {
                    off_removed += 1;
                    on_added += 1;
                }
                match off_filter {
                    ResourceOffFilter::OnlyOn if off => {
                        record_removed(entry);
                        return false;
                    }
                    ResourceOffFilter::OnlyOff if !off => {
                        record_removed(entry);
                        return false;
                    }
                    _ => entry.off = off,
                }
            }
            Some(Expected::Off(_) | Expected::Kept(_) | Expected::Written) | None => {}
        }
        true
    });
    projected.total_count = projected
        .total_count
        .saturating_sub(removed_kinds.iter().sum());
    for (count, removed) in projected.kind_counts.iter_mut().zip(removed_kinds) {
        *count = count.saturating_sub(removed);
    }
    projected.on_count = projected
        .on_count
        .saturating_add(on_added)
        .saturating_sub(on_removed);
    projected.off_count = projected
        .off_count
        .saturating_add(off_added)
        .saturating_sub(off_removed);
    if !removed_tags.is_empty() {
        projected.tag_counts.retain_mut(|(tag, count)| {
            if let Some(&removed) = removed_tags.get(tag) {
                *count = count.saturating_sub(removed);
            }
            *count > 0
        });
    }
    projected.untagged_count = projected.untagged_count.saturating_sub(removed_untagged);
    page
}

pub(crate) fn project_usage<'a>(
    overview: &'a UsageOverview,
    read_at: Option<Commits>,
    pending: &PendingResources,
) -> Cow<'a, UsageOverview> {
    let expected = |id: &ResourceId| pending.expected(id, read_at);
    let changes = |id: &ResourceId| {
        matches!(
            expected(id),
            Some(Expected::Deleted | Expected::Kept(true) | Expected::Off(true))
        )
    };
    if !overview
        .candidates
        .iter()
        .chain(&overview.listed)
        .chain(&overview.instructions)
        .any(|row| changes(&row.resource_id))
    {
        return Cow::Borrowed(overview);
    }
    let mut projected = overview.clone();
    let before = projected.candidates.len();
    projected
        .candidates
        .retain(|row| !changes(&row.resource_id));
    projected.candidate_count = projected
        .candidate_count
        .saturating_sub(before - projected.candidates.len());
    projected
        .instructions
        .retain(|row| expected(&row.resource_id) != Some(Expected::Deleted));
    // A Resource being turned off leaves the list, as one off loads nothing; one being kept
    // earns its place, unless it was used anyway.
    projected
        .listed
        .retain_mut(|row| match expected(&row.resource_id) {
            Some(Expected::Deleted | Expected::Off(true)) => false,
            Some(Expected::Kept(true)) => {
                if !matches!(row.verdict, UsageVerdict::Used { .. }) {
                    row.verdict = UsageVerdict::HeldBack(HeldBack::Kept);
                }
                true
            }
            Some(Expected::Kept(false) | Expected::Off(false) | Expected::Written) | None => true,
        });
    Cow::Owned(projected)
}

/// A Resource's details: being turned off or on, they say so (the Off line and its action). A
/// Resource being deleted closes its details, because the list no longer shows it.
pub(crate) fn project_detail(
    detail: &Arc<ResourceDetail>,
    pending: &PendingResources,
) -> Arc<ResourceDetail> {
    match pending.expected(&detail.resource.id, None) {
        Some(Expected::Off(off)) if detail.off != off => {
            let mut projected = ResourceDetail::clone(detail);
            projected.off = off;
            Arc::new(projected)
        }
        Some(Expected::Off(_) | Expected::Deleted | Expected::Kept(_) | Expected::Written)
        | None => Arc::clone(detail),
    }
}

pub(crate) fn project_sources<'a>(
    sources: &'a [UpstreamSourceStatus],
    pending: &PendingResources,
) -> Cow<'a, [UpstreamSourceStatus]> {
    let deleted = |id: &ResourceId| pending.deleted(id, None);
    if !sources.iter().any(|source| {
        source
            .members
            .iter()
            .any(|member| deleted(&member.resource_id))
    }) {
        return Cow::Borrowed(sources);
    }
    Cow::Owned(
        sources
            .iter()
            .filter_map(|source| {
                if !source
                    .members
                    .iter()
                    .any(|member| deleted(&member.resource_id))
                {
                    return Some(source.clone());
                }
                let mut source = source.clone();
                source
                    .members
                    .retain(|member| !deleted(&member.resource_id));
                (!source.members.is_empty()).then_some(source)
            })
            .collect(),
    )
}

pub(crate) fn project_tags<'a>(
    tags: &'a [TagSummary],
    page: Option<&ResourcePage>,
    pending: &PendingResources,
) -> Cow<'a, [TagSummary]> {
    let shown = pending.shown(None).collect::<HashMap<_, _>>();
    if shown.is_empty() {
        return Cow::Borrowed(tags);
    }
    let deleted_in = |tag: &TagSummary| {
        let mut deleted = tag
            .switchable
            .iter()
            .filter(|member| shown.get(&member.resource_id) == Some(&Expected::Deleted))
            .map(|member| &member.resource_id)
            .collect::<Vec<_>>();
        for entry in page.into_iter().flat_map(|page| &page.entries) {
            if shown.get(&entry.id) == Some(&Expected::Deleted)
                && entry.tags.contains(&tag.name)
                && !deleted.contains(&&entry.id)
            {
                deleted.push(&entry.id);
            }
        }
        deleted.len()
    };
    let switched = |tag: &TagSummary| {
        tag.switchable.iter().any(|member| {
            matches!(shown.get(&member.resource_id), Some(Expected::Off(off)) if *off != member.off)
        })
    };
    if !tags.iter().any(|tag| deleted_in(tag) > 0 || switched(tag)) {
        return Cow::Borrowed(tags);
    }
    Cow::Owned(
        tags.iter()
            .filter_map(|tag| {
                let deleted = deleted_in(tag);
                if deleted == 0 && !switched(tag) {
                    return Some(tag.clone());
                }
                let mut tag = tag.clone();
                tag.resource_count = tag.resource_count.saturating_sub(deleted);
                tag.switchable
                    .retain_mut(|member| match shown.get(&member.resource_id) {
                        Some(Expected::Deleted) => false,
                        Some(Expected::Off(off)) => {
                            member.off = *off;
                            true
                        }
                        Some(Expected::Kept(_) | Expected::Written) | None => true,
                    });
                (tag.resource_count > 0).then_some(tag)
            })
            .collect(),
    )
}

#[cfg(test)]
#[path = "pending_projection_tests.rs"]
mod tests;
