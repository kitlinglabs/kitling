//! Edits made in a harness to copies Kitling delivered or adopted.
//!
//! A copy Kitling delivered that someone edited (its files no longer match its receipt) settles
//! first: it is taken in only once it held the same bytes for the quiet period
//! (`crate::edit_flow`), so a burst of saves makes one version. Then `crate::edit_review`
//! decides: the edit becomes the Resource's new head ("Edited in <harness>"), merged with what
//! the copy can't hold and with what the head changed since, and automatic delivery takes it
//! to every other Target; or it asks, and the copy is listed as the user's own
//! (`taken_instruction`) with the question. A tracked copy Kitling adopted from that held
//! exactly the head when it changed ([`NativeSourceRef::observed_digest`]) is a fast-forward
//! adopted at once; any other edit to one waits as the user's own copy: one edited from an
//! older version or joined by name with other bytes, copies edited differently, and an edit
//! that adds or changes a script or raises a permission question.

use super::{
    SqliteLibraryBackend, SqliteLibraryBackendError,
    edit_review::{ReviewContext, is_noise},
    source_reconciliation::ObservedSourceCopy,
    taken_instruction::{CopyFiles, read_copy_files, same_path},
};
use domain::{
    identifiers::InstallationId,
    installation::{HarnessTarget, InstallationReceipt, InstallationStatus},
    library::LibrarySnapshot,
    resource::{NativeSourceRef, Resource, Scope, SourceStatus},
};
use engine::{
    ids::LibraryId,
    operation::OperationContext,
    ports::{BundleFileRef, DeliveryRules as _},
    read_models::{SettlingEdits, TakenCopyReason},
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// What one observation did with the edits it found.
#[derive(Debug, Default)]
pub(super) struct EditPass {
    /// Whether any edit became a Resource's new head.
    pub(super) adopted: bool,
    /// Whether any differing copy was backed up into Version history and synced over with head.
    pub(super) synced: bool,
    /// Delivered copies newly edited that are still settling: their receipts stay as they
    /// were, so the edit is found again once it has been quiet.
    pub(super) settling: Vec<InstallationId>,
    /// Delivered copies that were synced over with head during this observation: their reviewed
    /// pre-sync `Modified` status must not be persisted over the refreshed `InSync` receipt.
    pub(super) synced_receipts: Vec<InstallationId>,
    /// Tracked sources that were synced over with head during this observation: their pre-sync
    /// observed digests must not overwrite the refreshed baseline.
    pub(super) synced_sources: Vec<String>,
    /// When to look at the settling copies again.
    pub(super) settling_edits: Option<SettlingEdits>,
}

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
    /// Takes in the edits this observation found: the delivered copies it reviewed as newly
    /// edited, the ones already waiting for the user (reviewed again, since what they wait on
    /// may have changed: a Project trusted, agent writes turned on, a copy fixed), and the
    /// tracked sources whose copy held the head.
    ///
    /// A delivered copy settles first ([`crate::edit_flow::EditFlow::settle`]); while any copy
    /// of a Resource settles, nothing of it is taken in and the newly edited ones keep their
    /// receipts, so the next observation finds them again. Once quiet, the copies are reviewed
    /// (`crate::edit_review`): the edit becomes the new head, adopted from that copy and
    /// installed over every copy holding it so their receipts read in sync; the rest ask and are
    /// persisted `Modified`. A tracked edit is a fast-forward ([`fast_forward`]). A failure is
    /// logged and leaves the copies as reviewed.
    #[allow(clippy::too_many_lines)]
    pub(super) fn adopt_edited_copies(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> EditPass {
        let reviewed = self.source_inventory.reviewed_copies().to_vec();
        // A copy read back in sync or gone settles anew when it changes again.
        self.edit_flow.forget(
            reviewed
                .iter()
                .filter(|reviewed| reviewed.status != InstallationStatus::Modified)
                .map(|reviewed| &reviewed.receipt.id),
        );
        let newly_edited = reviewed
            .iter()
            .filter(|reviewed| {
                reviewed.status == InstallationStatus::Modified
                    && reviewed.receipt.status != InstallationStatus::Modified
            })
            .map(|reviewed| reviewed.receipt.clone())
            .collect::<Vec<_>>();
        let observed = self.source_inventory.observed_copies().to_vec();
        let mut pass = EditPass::default();
        let mut snapshot =
            match self.with_index_store(|store| store.authoritative_metadata_snapshot()) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    tracing::warn!(error = %error, "could not review edits made in a harness");
                    return pass;
                }
            };
        let active = self
            .harness_configuration
            .active_harnesses(&self.harness_environment);
        let waiting = snapshot
            .installation_receipts
            .iter()
            .filter(|receipt| {
                receipt.status == InstallationStatus::Modified
                    && active.contains(&receipt.harness)
                    && !reviewed
                        .iter()
                        .any(|reviewed| reviewed.receipt.id == receipt.id)
            })
            .cloned()
            .collect::<Vec<_>>();
        if newly_edited.is_empty()
            && waiting.is_empty()
            && !observed
                .iter()
                .any(|copy| copy.edited || copy.changed_from_recorded)
        {
            return pass;
        }
        self.apply_inventory(&mut snapshot);
        let trusted = self
            .with_index_store(|store| store.trusted_project_ids())
            .unwrap_or_default();
        let edited = newly_edited.iter().chain(&waiting).collect::<Vec<_>>();
        let mut resource_ids = Vec::new();
        for resource_id in edited
            .iter()
            .map(|receipt| receipt.resource_id.as_str())
            .chain(
                observed
                    .iter()
                    .filter(|copy| copy.edited || copy.changed_from_recorded)
                    .map(|copy| copy.resource_id.as_str()),
            )
        {
            if !resource_ids.contains(&resource_id) {
                resource_ids.push(resource_id);
            }
        }
        for resource_id in resource_ids {
            let Some(resource) = snapshot
                .resources
                .iter()
                .find(|resource| resource.id == resource_id)
            else {
                continue;
            };
            // A copy at a Target a harness plugin provides is the user's to keep: its edit is
            // never taken in and keeps its receipt modified.
            let plugins = self.plugins.snapshot();
            let upstream = self
                .with_index_store(|store| {
                    crate::backend::upstream_plugin(store, resource, &plugins)
                })
                .ok()
                .flatten();
            let plugin_targets = self.plugin_targets_of(
                &plugins,
                resource,
                upstream.as_ref(),
                &snapshot.targets,
                &snapshot.projects,
            );
            let receipts = edited
                .iter()
                .copied()
                .filter(|receipt| {
                    receipt.resource_id == resource_id
                        && !plugin_targets
                            .provided
                            .iter()
                            .any(|provided| provided.target_id == receipt.target_id)
                })
                .collect::<Vec<_>>();
            let quiet_in = receipts
                .iter()
                .map(|receipt| {
                    self.edit_flow
                        .settle(&receipt.id, &copy_digest(&receipt.artifact_root))
                })
                .max()
                .unwrap_or_default();
            if !quiet_in.is_zero() {
                pass.settling.extend(
                    newly_edited
                        .iter()
                        .filter(|receipt| receipt.resource_id == resource_id)
                        .map(|receipt| receipt.id.clone()),
                );
                // Keep tracked source observed digests untouched while delivered copies of the
                // same Resource settle, so the post-quiet pass still sees tracked edits.
                pass.synced_sources.extend(
                    observed
                        .iter()
                        .filter(|copy| copy.resource_id == resource_id)
                        .map(|copy| copy.source_id.clone()),
                );
                let settling = pass.settling_edits.get_or_insert(SettlingEdits {
                    due_in: quiet_in,
                    paths: Vec::new(),
                });
                settling.due_in = settling.due_in.min(quiet_in);
                settling.paths.extend(
                    receipts
                        .iter()
                        .map(|receipt| PathBuf::from(&receipt.artifact_root)),
                );
                continue;
            }
            let withheld = self
                .with_index_store(|store| store.withholding_projects(resource))
                .unwrap_or_default();
            let excluded = self
                .with_index_store(|store| store.delivery_exclusions(resource.id.as_str()))
                .unwrap_or_default();
            let is_off = self
                .with_index_store(|store| store.is_off(resource.id.as_str()))
                .unwrap_or(false);
            if observed.iter().any(|copy| {
                copy.resource_id == resource_id && (copy.edited || copy.changed_from_recorded)
            }) {
                // A Resource a Project withholds takes no version from a copy on its own and is
                // never backed up or overwritten: the Project's files are not trusted on this Mac.
                let newly = receipts
                    .iter()
                    .copied()
                    .filter(|receipt| receipt.status != InstallationStatus::Modified)
                    .collect::<Vec<_>>();
                if !withheld.is_empty() {
                    continue;
                }
                if self.edit_flow.agent_writes()
                    && observed
                        .iter()
                        .any(|copy| copy.resource_id == resource_id && copy.edited)
                    && let Some(edit) = fast_forward(resource, &newly, &observed, &snapshot)
                {
                    match self
                        .adopt_edit(library, resource, &newly, edit, &snapshot, operation)
                        .map(|()| newly)
                    {
                        Ok(taken) => {
                            tracing::info!(
                                resource_id = %resource.id,
                                slug = %resource.slug,
                                "took in an edit made in a harness as the Resource's new version"
                            );
                            self.edit_flow
                                .forget(taken.iter().map(|receipt| &receipt.id));
                            pass.adopted = true;
                        }
                        Err(error) => tracing::warn!(
                            resource_id = %resource.id,
                            error = %error,
                            "could not take in an edit made in a harness"
                        ),
                    }
                    continue;
                }
                if is_off {
                    continue;
                }
                // Non-fast-forward tracked edits (e.g., adding a script/permission or conflicting
                // with a delivered edit) are saved as saved copies and overwritten with the head.
                if !receipts.is_empty() {
                    let review = self.review_edits(
                        resource,
                        &receipts,
                        &ReviewContext {
                            targets: &snapshot.targets,
                            projects: &snapshot.projects,
                            trusted: &trusted,
                            withheld_by: None,
                            own_copy: true,
                            plugin_provided: &plugin_targets.provided,
                        },
                    );
                    self.sync_review_asks(
                        library,
                        resource,
                        &review.asks,
                        &snapshot,
                        &excluded,
                        operation,
                        &mut pass,
                    );
                }
                self.sync_edited_tracked_copies(
                    library,
                    resource,
                    &observed,
                    &snapshot,
                    &trusted,
                    &excluded,
                    &plugin_targets.provided,
                    operation,
                    &mut pass,
                );
                continue;
            }
            let mut review = self.review_edits(
                resource,
                &receipts,
                &ReviewContext {
                    targets: &snapshot.targets,
                    projects: &snapshot.projects,
                    trusted: &trusted,
                    withheld_by: withheld.first().map(String::as_str),
                    own_copy: holds_own_copy(resource, &observed),
                    plugin_provided: &plugin_targets.provided,
                },
            );
            if let Some((source, files)) = review.adopt.take() {
                let taken = receipts
                    .iter()
                    .copied()
                    .filter(|receipt| review.question(receipt).is_none())
                    .collect::<Vec<_>>();
                match self
                    .adopt_reviewed_edit(
                        library, resource, &source, files, &taken, &snapshot, operation,
                    )
                    .map(|()| taken)
                {
                    Ok(taken) => {
                        tracing::info!(
                            resource_id = %resource.id,
                            slug = %resource.slug,
                            "took in an edit made in a harness as the Resource's new version"
                        );
                        self.edit_flow
                            .forget(taken.iter().map(|receipt| &receipt.id));
                        pass.adopted = true;
                    }
                    Err(error) => tracing::warn!(
                        resource_id = %resource.id,
                        error = %error,
                        "could not take in an edit made in a harness"
                    ),
                }
            }
            if !is_off && !review.asks.is_empty() {
                self.sync_review_asks(
                    library,
                    resource,
                    &review.asks,
                    &snapshot,
                    &excluded,
                    operation,
                    &mut pass,
                );
            }
        }
        pass
    }

    /// Saves and overwrites every auto-syncable ask in `asks` (`EditedDifferently`,
    /// `ChangedOnBothSides`, `AgentWritesOff`, and `OwnEdits` for linked aliases / own copies).
    /// Leaves `UntrustedProject` (D6) and `Unreadable` (D7) untouched as `Modified`.
    #[allow(clippy::too_many_arguments)]
    fn sync_review_asks(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        asks: &[(InstallationReceipt, TakenCopyReason)],
        snapshot: &LibrarySnapshot,
        excluded: &[String],
        operation: &OperationContext,
        pass: &mut EditPass,
    ) {
        let mut grouped: Vec<(&InstallationReceipt, Vec<&InstallationReceipt>)> = Vec::new();
        for (receipt, reason) in asks {
            if !matches!(
                reason,
                TakenCopyReason::EditedDifferently { .. }
                    | TakenCopyReason::ChangedOnBothSides { .. }
                    | TakenCopyReason::AgentWritesOff
                    | TakenCopyReason::OwnEdits
            ) {
                continue;
            }
            if excluded.iter().any(|id| id == receipt.target_id.as_str()) {
                continue;
            }
            if let Some(group) = grouped.iter_mut().find(|(primary, _)| {
                same_path(
                    Path::new(&primary.artifact_root),
                    Path::new(&receipt.artifact_root),
                )
            }) {
                // Prefer the non-linked owner receipt as primary when a linked alias shares the
                // same physical path.
                if group.0.linked_alias.is_some() && receipt.linked_alias.is_none() {
                    let previous = group.0;
                    group.0 = receipt;
                    group.1.push(previous);
                } else {
                    group.1.push(receipt);
                }
            } else {
                grouped.push((receipt, vec![receipt]));
            }
        }
        for (primary, group) in grouped {
            let Some(target) = snapshot
                .targets
                .iter()
                .find(|target| target.id == primary.target_id && target.available)
            else {
                continue;
            };
            let targets = group
                .iter()
                .filter_map(|receipt| {
                    snapshot
                        .targets
                        .iter()
                        .find(|candidate| candidate.id == receipt.target_id && candidate.available)
                })
                .collect::<Vec<_>>();
            match self.sync_over_delivered_receipt(
                library,
                &resource.id,
                primary,
                target,
                &targets,
                operation,
            ) {
                Ok(true) => {
                    tracing::info!(
                        resource_id = %resource.id,
                        target_id = %target.id,
                        "saved harness edit to Version history and synced Kitling's version"
                    );
                    self.edit_flow
                        .forget(group.iter().map(|receipt| &receipt.id));
                    pass.synced_receipts
                        .extend(group.iter().map(|receipt| receipt.id.clone()));
                    pass.synced = true;
                }
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    resource_id = %resource.id,
                    target_id = %target.id,
                    error = %error,
                    "could not back up and sync an edited harness copy"
                ),
            }
        }
    }

    /// Saves and overwrites edited tracked copies that did not fast-forward (for example, adding a
    /// script or editing alongside a conflicting delivered copy). Never touches untrusted Project
    /// copies, committed Project files, symlinks, excluded Targets, or plugin-provided Targets.
    #[allow(clippy::too_many_arguments)]
    fn sync_edited_tracked_copies(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        observed: &[ObservedSourceCopy],
        snapshot: &LibrarySnapshot,
        trusted: &BTreeSet<String>,
        excluded: &[String],
        plugin_provided: &[engine::read_models::PluginProvidedTarget],
        operation: &OperationContext,
        pass: &mut EditPass,
    ) {
        let mut locations: Vec<Vec<NativeSourceRef>> = Vec::new();
        for source in resource.sources.iter().filter(|source| {
            source.status != SourceStatus::Missing
                && observed.iter().any(|copy| {
                    let changed = copy.edited || copy.changed_from_recorded;
                    changed && copy.source_id == source.id
                })
        }) {
            if let Some(group) = locations.iter_mut().find(|group| {
                same_path(Path::new(&group[0].real_path), Path::new(&source.real_path))
            }) {
                group.push(source.clone());
            } else {
                locations.push(vec![source.clone()]);
            }
        }
        for group in locations {
            // Never touch untrusted Project sources (D6), committed files, symlinks, or
            // harness-managed folders.
            if group.iter().any(|source| {
                (source.scope == Scope::Project
                    && source
                        .project_id
                        .as_deref()
                        .is_none_or(|id| !trusted.contains(id)))
                    || !source.accepts_write_of(resource.bundle_digest.as_str())
                    || self.harness_environment.is_harness_managed_source(source)
                    || std::fs::symlink_metadata(&source.logical_path)
                        .is_ok_and(|metadata| metadata.file_type().is_symlink())
            }) {
                continue;
            }
            let all_at_location = resource
                .sources
                .iter()
                .filter(|source| {
                    source.status != SourceStatus::Missing
                        && same_path(Path::new(&source.real_path), Path::new(&group[0].real_path))
                })
                .cloned()
                .collect::<Vec<_>>();
            let targets = snapshot
                .targets
                .iter()
                .filter(|target| {
                    target.available
                        && !excluded.iter().any(|id| id == target.id.as_str())
                        && !plugin_provided
                            .iter()
                            .any(|provided| provided.target_id == target.id.as_str())
                        && all_at_location.iter().any(|source| {
                            source.harness == target.harness
                                && source.scope == target.scope
                                && source.project_id == target.project_id
                        })
                })
                .collect::<Vec<&HarnessTarget>>();
            if targets.is_empty() {
                continue;
            }
            match self.sync_over_tracked_copy(
                library,
                &resource.id,
                &all_at_location,
                &targets,
                operation,
            ) {
                Ok(true) => {
                    tracing::info!(
                        resource_id = %resource.id,
                        "saved edited tracked copy to Version history and synced Kitling's version"
                    );
                    pass.synced_sources
                        .extend(all_at_location.iter().map(|source| source.id.clone()));
                    pass.synced = true;
                }
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    resource_id = %resource.id,
                    error = %error,
                    "could not back up and sync an edited tracked copy"
                ),
            }
        }
    }

    /// Makes `files`, the reviewed edit of `source`'s copy, the head of `resource` ("Edited in
    /// <harness>"), then installs it over each copy in `taken` so their receipts read in sync.
    #[allow(clippy::too_many_arguments)]
    fn adopt_reviewed_edit(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        source: &InstallationReceipt,
        files: CopyFiles,
        taken: &[&InstallationReceipt],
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
        self.adopt_delivered_copy(
            library,
            resource,
            source,
            target_of(source)?,
            files,
            operation,
        )?;
        for receipt in taken.iter().filter(|receipt| receipt.id != source.id) {
            self.install_current(library, &resource.id, target_of(receipt)?, true, operation)?;
        }
        Ok(())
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
            EditedCopy::Tracked(source) => self.use_copy_as_head(
                resource,
                edit.files,
                (source, storage::authoring::CopyOrigin::Adopted),
            )?,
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

/// Whether a tracked copy of `resource` is the user's own: the bytes last read there (this
/// observation's, else the recorded ones) are not its baseline.
pub(super) fn holds_own_copy(resource: &Resource, observed: &[ObservedSourceCopy]) -> bool {
    resource.sources.iter().any(|source| {
        source.status != SourceStatus::Missing
            && observed
                .iter()
                .find(|copy| copy.source_id == source.id)
                .map_or(source.observed_digest.as_deref(), |copy| {
                    Some(copy.digest.as_str())
                })
                .is_some_and(|digest| digest != source.adopted_digest)
    })
}

/// What the copy at `path` holds, apart from Finder's and Python's leftovers, as one digest; a
/// copy that can't be read says so, so fixing it starts its quiet period again.
fn copy_digest(path: &str) -> String {
    harnesses::folder_import::read_copy(Path::new(path)).map_or_else(
        |error| format!("unreadable: {error}"),
        |files| {
            harnesses::fingerprint::bundle_fingerprint(
                &files
                    .into_iter()
                    .filter(|file| !is_noise(&file.manifest.relative_path))
                    .map(|file| file.manifest)
                    .collect::<Vec<_>>(),
            )
        },
    )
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
