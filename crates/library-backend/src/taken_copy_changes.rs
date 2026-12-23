//! What the copy a harness keeps instead of Kitling's says differently, for the person to choose
//! between the two.

use std::path::Path;

use domain::identifiers::ResourceId;
use domain::upstream::UpstreamFile;
use engine::applications::{LibraryResourcePort as _, OperationResult};
use engine::ids::LibraryId;
use engine::operation::OperationContext;
use engine::revision_changes::{RevisionChanges, compare_revisions, upstream_revision_files};
use engine::target_application::TargetApplicationError;

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};

impl SqliteLibraryBackend {
    /// Compares the harness's copy with what Kitling would deliver there, so a harness's own file
    /// format is never a difference.
    pub(super) fn taken_copy_changes(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        target_id: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<RevisionChanges>, SqliteLibraryBackendError> {
        let OperationResult::Completed(detail) =
            self.read_resource(library, resource_id, true, operation)?
        else {
            return Ok(OperationResult::Cancelled);
        };
        let gone = || SqliteLibraryBackendError::conflict("the copy is no longer differing");
        let copy = detail
            .taken_copies
            .iter()
            .find(|copy| copy.target_ids.iter().any(|id| id == target_id))
            .ok_or_else(gone)?;
        let target = detail
            .targets
            .iter()
            .find(|target| target.id.as_str() == target_id)
            .ok_or_else(gone)?;
        let delivery = self
            .with_index_store(|store| {
                store.delivery_resource_with_files(&crate::RULES, resource_id.as_str())
            })?
            .ok_or_else(gone)?;
        let rendered = harnesses::catalog::render(&delivery.resource, &delivery.bundle, target)
            .map_err(|error| {
                SqliteLibraryBackendError::Target(TargetApplicationError::HarnessAdapter(Box::new(
                    error,
                )))
            })?;

        let path = Path::new(&copy.path);
        // One file has one name in the comparison, whatever each side calls it.
        let single = path
            .is_file()
            .then(|| path.file_name())
            .flatten()
            .map(|name| name.to_string_lossy().into_owned());
        let named = |relative: String| single.clone().unwrap_or(relative);
        let theirs = harnesses::folder_import::read_copy(path)
            .map_err(|error| {
                SqliteLibraryBackendError::conflict(format!("the copy can't be read: {error}"))
            })?
            .into_iter()
            .filter(|file| !crate::edit_review::is_noise(&file.manifest.relative_path))
            .map(|file| UpstreamFile {
                path: named(file.manifest.relative_path),
                content: file.content,
                executable: file.manifest.executable,
            })
            .collect();
        let ours = rendered
            .files
            .into_iter()
            .map(|file| UpstreamFile {
                path: named(file.relative_path),
                content: file.content,
                executable: file.executable,
            })
            .collect();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(compare_revisions(
            resource_id.clone(),
            None,
            Some(detail.head_revision_id.clone()),
            &upstream_revision_files(ours),
            &upstream_revision_files(theirs),
            None,
        )))
    }
}
