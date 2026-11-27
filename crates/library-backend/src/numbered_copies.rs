//! Copies an older Kitling made by mistake: byte-equal `impact-2`, `impact-3` folders beside a
//! Skill's own `impact` folder, adopted as extra sources of that one Skill and delivered into
//! since. A one-time review lists them; the person removes them or keeps them, and the decision
//! is recorded so the review never runs again (docs/native-release-test-plan.md, D4).

use std::path::Path;

use domain::resource::{NativeSourceRef, Resource, ResourceKind, SourceStatus};
use engine::{
    applications::OperationResult, ids::LibraryId, mutations::LibraryMutation,
    operation::OperationContext, read_models::NumberedCopy,
};

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};

/// Whether `folder` is `<slug>-<n>` for a positive number `n`.
fn is_numbered_folder(folder: &str, slug: &str) -> bool {
    folder
        .strip_prefix(slug)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|number| {
            !number.is_empty()
                && !number.starts_with('0')
                && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// The `name` a Skill's `SKILL.md` (`entrypoint`) frontmatter gives it.
fn frontmatter_name(entrypoint: &str) -> Option<String> {
    let (header, _) = domain::skill_frontmatter::split_skill_frontmatter(entrypoint)?;
    header.iter().find_map(|line| {
        let value = line.strip_prefix("name:")?.trim();
        Some(
            value
                .trim_matches(|quote| quote == '"' || quote == '\'')
                .to_owned(),
        )
    })
}

fn folder_name(source: &NativeSourceRef) -> Option<&str> {
    Path::new(&source.logical_path).file_name()?.to_str()
}

/// The sources of `resource` that are copies made by mistake: a live `<slug>-<n>` folder whose
/// bytes on disk are the Skill's current ones, under the Skill's own frontmatter name (from its
/// `entrypoint`), while a live folder named for the slug holds those same bytes. A folder several
/// harnesses read is listed once. A copy with other bytes (even a version the Library holds)
/// may be someone's edit, so it is never offered; nor is one whose own-named folder differs,
/// since adoption may have taken the numbered copy's bytes as the Skill's.
fn numbered_copy_sources<'a>(resource: &'a Resource, entrypoint: &str) -> Vec<&'a NativeSourceRef> {
    let slug = resource.slug.as_str();
    let live = |source: &&NativeSourceRef| source.status != SourceStatus::Missing;
    let current = |source: &&NativeSourceRef| {
        harnesses::marketplace_publish::folder_digest(Path::new(&source.logical_path))
            .ok()
            .flatten()
            .is_some_and(|digest| digest == resource.bundle_digest)
    };
    if resource.kind != ResourceKind::Skill
        || frontmatter_name(entrypoint).as_deref() != Some(slug)
        || !resource
            .sources
            .iter()
            .filter(live)
            .filter(|source| folder_name(source) == Some(slug))
            .any(|source| current(&source))
    {
        return Vec::new();
    }
    let mut folders = std::collections::BTreeSet::new();
    resource
        .sources
        .iter()
        .filter(live)
        .filter(|source| folder_name(source).is_some_and(|name| is_numbered_folder(name, slug)))
        .filter(|source| folders.insert(source.logical_path.as_str()))
        .filter(current)
        .collect()
}

impl SqliteLibraryBackend {
    /// Every `(Resource, copy)` made by mistake, whether or not the review was decided. Only a
    /// Skill with a numbered source folder has its `SKILL.md` read.
    fn numbered_copies(
        &self,
    ) -> Result<Vec<(Resource, NativeSourceRef)>, SqliteLibraryBackendError> {
        let snapshot = self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        let mut copies = Vec::new();
        for resource in snapshot.resources {
            let slug = resource.slug.as_str();
            if resource.kind != ResourceKind::Skill
                || !resource.sources.iter().any(|source| {
                    folder_name(source).is_some_and(|name| is_numbered_folder(name, slug))
                })
            {
                continue;
            }
            let entrypoint = self.with_index_store(|store| store.entrypoint_content(&resource))?;
            copies.extend(
                numbered_copy_sources(&resource, &entrypoint)
                    .into_iter()
                    .map(|source| (resource.clone(), source.clone())),
            );
        }
        Ok(copies)
    }

    /// The copies the one-time review lists; none once the person decided.
    pub(super) fn numbered_copy_review(
        &self,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<NumberedCopy>>, SqliteLibraryBackendError> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        if self.with_index_store(|store| store.numbered_copies_reviewed())? {
            return Ok(OperationResult::Completed(Vec::new()));
        }
        let mut copies = self
            .numbered_copies()?
            .into_iter()
            .map(|(resource, source)| NumberedCopy {
                resource_id: resource.id.clone(),
                name: resource.name.clone(),
                path: self
                    .harness_environment
                    .spelled_from_home(Path::new(&source.logical_path)),
            })
            .collect::<Vec<_>>();
        copies.sort_by(|left, right| (&left.name, &left.path).cmp(&(&right.name, &right.path)));
        Ok(OperationResult::Completed(copies))
    }

    /// Removes the listed copies when `remove`, each through a reviewed availability removal
    /// that leaves a copy changed since alone, then records the decision either way.
    pub(super) fn resolve_numbered_copy_review(
        &mut self,
        library: &LibraryId,
        remove: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<usize>, SqliteLibraryBackendError> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let mut removed = 0;
        if remove && !self.with_index_store(|store| store.numbered_copies_reviewed())? {
            for (resource, source) in self.numbered_copies()? {
                let Some(plan) = self.native_copy_removal(&resource.id, &source.id)? else {
                    continue;
                };
                let mutation = LibraryMutation::RemoveAvailability {
                    plan: Box::new(plan),
                };
                if matches!(
                    self.execute_mutation(library, &mutation, &operation.ledger_step())?,
                    OperationResult::Completed(_)
                ) {
                    removed += 1;
                }
            }
        }
        self.with_index_store(|store| store.record_numbered_copies_reviewed())?;
        Ok(OperationResult::Completed(removed))
    }
}

#[cfg(test)]
mod tests {
    use super::is_numbered_folder;

    #[test]
    fn only_a_positive_number_after_the_slug_is_a_numbered_folder() {
        assert!(is_numbered_folder("impact-2", "impact"));
        assert!(is_numbered_folder("impact-12", "impact"));
        assert!(!is_numbered_folder("impact", "impact"));
        assert!(!is_numbered_folder("impact-", "impact"));
        assert!(!is_numbered_folder("impact-02", "impact"));
        assert!(!is_numbered_folder("impact-two", "impact"));
        assert!(!is_numbered_folder("impactful-2", "impact"));
    }
}
