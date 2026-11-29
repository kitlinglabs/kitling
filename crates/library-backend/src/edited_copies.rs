//! Edits made in a harness to copies Kitling delivered or adopted.
//!
//! A copy that held exactly the Library's head when it changed is an edit to that version: a
//! delivered copy whose receipt was in sync, or a tracked source whose bytes were the head when
//! Kitling last read them ([`NativeSourceRef::observed_digest`]). Observation adopts it as the
//! Resource's new head on its own (a fast-forward), and automatic delivery then takes it to
//! every other Target, so nothing waits for the user. Everything else is listed as the user's
//! own copy (`taken_instruction`), for them to choose Use the copy's version, Use Kitling's
//! version, or Keep theirs: a copy edited from an older version or joined by name with other
//! bytes, two copies edited differently, a delivery that was not the head verbatim, a linked
//! alias, and an edit that adds or changes a script or raises a permission question. A
//! delivered one stays `Modified`; a tracked one keeps the bytes it was last read with as its
//! own.

use super::{
    SqliteLibraryBackend, SqliteLibraryBackendError,
    source_reconciliation::ObservedSourceCopy,
    taken_instruction::{CopyFiles, read_copy_files, same_path},
};
use domain::{
    installation::{InstallationReceipt, InstallationStatus},
    library::LibrarySnapshot,
    resource::{NativeSourceRef, Resource, SourceStatus},
};
use engine::{
    ids::LibraryId,
    operation::OperationContext,
    ports::{BundleFileRef, DeliveryRules as _},
};
use std::path::Path;

/// A copy of a Resource one observation found edited.
#[derive(Clone, Copy, Debug)]
enum EditedCopy<'a> {
    /// A copy Kitling delivered, its receipt as observation reviewed it.
    Delivered(&'a InstallationReceipt),
    /// A copy Kitling adopted the Resource from, tracked as this source (the first of those
    /// at its location).
    Tracked(&'a NativeSourceRef),
}

impl EditedCopy<'_> {
    fn path(&self) -> &str {
        match self {
            Self::Delivered(receipt) => &receipt.artifact_root,
            Self::Tracked(source) => &source.real_path,
        }
    }
}

/// The edit to adopt as a Resource's new head ([`fast_forward`]).
struct FastForward<'a> {
    /// The copy the new head is adopted from.
    source: EditedCopy<'a>,
    /// Its files.
    files: CopyFiles,
    /// Each edited tracked location, as its first source, with the copy's bundle digest as
    /// discovery reads it: it becomes the baseline of every source at that location.
    tracked: Vec<(&'a NativeSourceRef, String)>,
}

impl SqliteLibraryBackend {
    /// Adopts, as their Resource's new head, the copies this observation found edited (the
    /// delivered copies it reviewed, and the tracked sources whose copy held the head) that are
    /// fast-forwards of the head ([`fast_forward`]); every copy holding the same edit is then
    /// Kitling's again: the new head is installed over each delivered one so its receipt reads
    /// in sync, and every source at each tracked location takes the new head as its baseline.
    /// Returns whether any was adopted. A Resource a Project withholds adopts none. A failure is
    /// logged and leaves the copies as reviewed: delivered ones are persisted `Modified`, tracked
    /// ones as the user's own.
    pub(super) fn adopt_edited_copies(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> bool {
        let edited = self
            .source_inventory
            .reviewed_copies()
            .iter()
            .filter(|reviewed| {
                reviewed.status == InstallationStatus::Modified
                    && reviewed.receipt.status != InstallationStatus::Modified
            })
            .map(|reviewed| reviewed.receipt.clone())
            .collect::<Vec<_>>();
        let observed = self.source_inventory.observed_copies();
        if !edited
            .iter()
            .any(|receipt| receipt.status == InstallationStatus::InSync)
            && !observed.iter().any(|copy| copy.edited)
        {
            return false;
        }
        let observed = observed.to_vec();
        let mut snapshot =
            match self.with_index_store(|store| store.authoritative_metadata_snapshot()) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    tracing::warn!(error = %error, "could not review edits made in a harness");
                    return false;
                }
            };
        self.apply_inventory(&mut snapshot);
        let mut resource_ids = Vec::new();
        for resource_id in edited
            .iter()
            .map(|receipt| receipt.resource_id.as_str())
            .chain(
                observed
                    .iter()
                    .filter(|copy| copy.edited)
                    .map(|copy| copy.resource_id.as_str()),
            )
        {
            if !resource_ids.contains(&resource_id) {
                resource_ids.push(resource_id);
            }
        }
        let mut adopted = false;
        for resource_id in resource_ids {
            let Some(resource) = snapshot
                .resources
                .iter()
                .find(|resource| resource.id == resource_id)
            else {
                continue;
            };
            // A Resource a Project withholds takes no version from a copy on its own: the
            // Project's files are not trusted on this machine.
            if !self
                .with_index_store(|store| store.withholding_projects(resource))
                .is_ok_and(|projects| projects.is_empty())
            {
                continue;
            }
            let receipts = edited
                .iter()
                .filter(|receipt| receipt.resource_id == resource_id)
                .collect::<Vec<_>>();
            let Some(edit) = fast_forward(resource, &receipts, &observed, &snapshot) else {
                continue;
            };
            match self.adopt_edit(library, resource, &receipts, edit, &snapshot, operation) {
                Ok(()) => {
                    tracing::info!(
                        resource_id = %resource.id,
                        slug = %resource.slug,
                        "adopted an edit made in a harness as the Resource's new version"
                    );
                    adopted = true;
                }
                Err(error) => tracing::warn!(
                    resource_id = %resource.id,
                    error = %error,
                    "could not adopt an edit made in a harness"
                ),
            }
        }
        adopted
    }

    /// Makes `edit`'s copy the head of `resource` (as Use the copy's version does), then makes
    /// every other copy holding the same edit Kitling's again: the new head is installed over
    /// each delivered one in `receipts`, and every source at each edited tracked location takes
    /// the copy there as its baseline.
    fn adopt_edit(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        receipts: &[&InstallationReceipt],
        edit: FastForward<'_>,
        snapshot: &LibrarySnapshot,
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        let target_of = |receipt: &InstallationReceipt| {
            snapshot
                .targets
                .iter()
                .find(|target| target.id == receipt.target_id)
                .ok_or_else(|| {
                    SqliteLibraryBackendError::Index(storage::LibraryError::Conflict(
                        "the AI harness is no longer available".to_owned(),
                    ))
                })
        };
        match edit.source {
            EditedCopy::Delivered(source) => {
                self.adopt_delivered_copy(
                    library,
                    resource,
                    source,
                    target_of(source)?,
                    edit.files,
                    operation,
                )?;
            }
            EditedCopy::Tracked(source) => self.use_copy_as_head(resource, edit.files, source)?,
        }
        if !edit.tracked.is_empty() {
            let head = self.current_resource(&resource.id)?.bundle_digest.clone();
            for (location, copy_digest) in &edit.tracked {
                let source_ids = resource
                    .sources
                    .iter()
                    .filter(|source| {
                        source.status != SourceStatus::Missing
                            && same_path(
                                Path::new(&source.real_path),
                                Path::new(&location.real_path),
                            )
                    })
                    .map(|source| source.id.clone())
                    .collect::<Vec<_>>();
                storage::authoring::LibraryWriteSession::acquire(&self.data_root)?
                    .record_source_take_over(
                        resource.id.as_str(),
                        head.as_str(),
                        &source_ids,
                        copy_digest,
                    )?;
            }
        }
        let source_receipt = match edit.source {
            EditedCopy::Delivered(source) => Some(source.id.clone()),
            EditedCopy::Tracked(_) => None,
        };
        for receipt in receipts
            .iter()
            .filter(|receipt| Some(&receipt.id) != source_receipt.as_ref())
        {
            self.install_current(library, &resource.id, target_of(receipt)?, true, operation)?;
        }
        Ok(())
    }
}

/// The edit among the copies of `resource` this observation found edited (the delivered ones
/// in `receipts`, and the tracked ones `observed` names whose copy held the head) to adopt as
/// its new head, or `None` when the edit waits for the user. An edit is adopted only when all
/// hold:
///
/// - no other copy of the Resource waits for the user: no receipt is `Modified`, and no other
///   tracked copy holds other bytes than its baseline;
/// - none of the edited delivered copies is a linked alias;
/// - the adopted copy held the head verbatim: a delivered one's receipt was in sync with the
///   same files, paths, digests, and executable bits, or a tracked one was read as the head;
/// - every edited copy reads cleanly and holds the same files (two copies edited differently
///   adopt none);
/// - no file the edit adds or changes is a script or raises a permission question
///   (`crate::RULES`): adoption never grants trust.
fn fast_forward<'a>(
    resource: &'a Resource,
    receipts: &[&'a InstallationReceipt],
    observed: &[ObservedSourceCopy],
    snapshot: &LibrarySnapshot,
) -> Option<FastForward<'a>> {
    // A tracked copy is the user's own while the bytes last read there are not its baseline.
    let own_copy = |source: &NativeSourceRef| {
        observed
            .iter()
            .find(|copy| copy.source_id == source.id)
            .map_or(source.observed_digest.as_deref(), |copy| {
                Some(copy.digest.as_str())
            })
            .is_some_and(|digest| digest != source.adopted_digest)
    };
    // One source per edited tracked location: several Harnesses may read one folder.
    let mut locations = Vec::<&NativeSourceRef>::new();
    for source in resource.sources.iter().filter(|source| {
        source.status != SourceStatus::Missing
            && source.observed_digest.as_deref() == Some(resource.bundle_digest.as_str())
            && observed
                .iter()
                .any(|copy| copy.source_id == source.id && copy.edited)
    }) {
        if !locations
            .iter()
            .any(|location| same_path(Path::new(&location.real_path), Path::new(&source.real_path)))
        {
            locations.push(source);
        }
    }
    let waiting = snapshot.installation_receipts.iter().any(|receipt| {
        receipt.resource_id == resource.id && receipt.status == InstallationStatus::Modified
    }) || resource.sources.iter().any(|source| {
        source.status != SourceStatus::Missing
            && !locations.iter().any(|location| {
                same_path(Path::new(&location.real_path), Path::new(&source.real_path))
            })
            && own_copy(source)
    });
    if waiting
        || receipts
            .iter()
            .any(|receipt| receipt.linked_alias.is_some())
    {
        return None;
    }
    // Only the receipt as observation reviewed it: one written since is the next one's.
    let current = |receipt: &InstallationReceipt| {
        snapshot
            .installation_receipts
            .iter()
            .any(|stored| stored.receipt_matches(receipt) && stored.status == receipt.status)
    };
    if !receipts.iter().all(|receipt| current(receipt)) {
        return None;
    }
    let source = receipts
        .iter()
        .find(|receipt| {
            receipt.status == InstallationStatus::InSync && delivered_verbatim(resource, receipt)
        })
        .copied()
        .map(EditedCopy::Delivered)
        .or_else(|| locations.first().copied().map(EditedCopy::Tracked))?;
    let files = read_copy_files(Path::new(source.path()), resource).ok()?;
    for receipt in receipts.iter().filter(|receipt| match source {
        EditedCopy::Delivered(source) => receipt.id != source.id,
        EditedCopy::Tracked(_) => true,
    }) {
        let other = read_copy_files(Path::new(&receipt.artifact_root), resource).ok()?;
        if other.kept_digest != files.kept_digest {
            return None;
        }
    }
    let mut tracked = Vec::with_capacity(locations.len());
    for location in locations {
        let other = read_copy_files(Path::new(&location.real_path), resource).ok()?;
        if other.kept_digest != files.kept_digest {
            return None;
        }
        tracked.push((location, other.copy_digest));
    }
    if raises_question(resource, &files) {
        return None;
    }
    Some(FastForward {
        source,
        files,
        tracked,
    })
}

/// Whether a file `files` adds to or changes from `resource`'s head is a script (executable,
/// named like one, or starting with `#!`) or raises a permission question (`crate::RULES`),
/// which only the user may answer.
fn raises_question(resource: &Resource, files: &CopyFiles) -> bool {
    let edited = files
        .files
        .iter()
        .filter(|file| {
            !resource.files.iter().any(|head| {
                head.relative_path == file.manifest.relative_path
                    && head.same_content(&file.manifest)
            })
        })
        .collect::<Vec<_>>();
    edited.iter().any(|file| {
        domain::trust::script_by_name(&file.manifest.relative_path, file.manifest.executable)
            || domain::trust::starts_with_shebang(&file.content)
    }) || !crate::RULES
        .approvable(
            resource.kind,
            &resource.entrypoint_path,
            &mut edited.iter().map(|file| BundleFileRef {
                path: &file.manifest.relative_path,
                digest: &file.manifest.digest,
                content: &file.content,
            }),
        )
        .is_empty()
}

/// Whether `receipt` delivered `resource`'s head as it is: exactly its files, each with the
/// same path, digest, and executable bit.
fn delivered_verbatim(resource: &Resource, receipt: &InstallationReceipt) -> bool {
    receipt.files.len() == resource.files.len()
        && receipt.files.iter().all(|delivered| {
            resource.files.iter().any(|head| {
                head.relative_path == delivered.relative_path
                    && head.digest == delivered.digest
                    && head.executable == delivered.executable
            })
        })
}
