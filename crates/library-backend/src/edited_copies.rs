//! Edits made in a harness to copies Kitling delivered or adopted.
//!
//! An edited delivered copy is taken in only once it held the same bytes for the quiet period
//! (`crate::edit_flow`), so a burst of saves makes one version. A tracked copy that held exactly
//! the head ([`NativeSourceRef::observed_digest`]) is a fast-forward adopted at once.

use super::{
    SqliteLibraryBackend, SqliteLibraryBackendError,
    copy_files::{CopyFiles, read_copy_files, same_path},
    edit_review::{EditHold, ReviewContext, is_noise},
    source_reconciliation::ObservedSourceCopy,
};
use domain::{
    identifiers::{InstallationId, TargetId},
    installation::{HarnessTarget, InstallationReceipt, InstallationStatus},
    library::LibrarySnapshot,
    resource::{NativeSourceRef, Resource, Scope, SourceStatus},
};
use engine::{
    ids::LibraryId,
    operation::OperationContext,
    ports::{BundleFileRef, DeliveryRules as _},
    read_models::SettlingEdits,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Default)]
pub(super) struct EditPass {
    /// Whether anything was edited, so the Library may have changed: a step that failed can have
    /// got part way.
    pub(super) reviewed: bool,
    pub(super) adopted: bool,
    pub(super) synced: bool,
    pub(super) settling: Vec<InstallationId>,
    /// Delivered copies that were synced over with head during this observation: their reviewed
    /// pre-sync `Modified` status must not be persisted over the refreshed `InSync` receipt.
    pub(super) synced_receipts: Vec<InstallationId>,
    /// Tracked sources that were synced over with head during this observation: their pre-sync
    /// observed digests must not overwrite the refreshed baseline.
    pub(super) synced_sources: Vec<String>,
    pub(super) settling_edits: Option<SettlingEdits>,
}

impl EditPass {
    /// Records nothing of `resource_id`'s edits, delivered or tracked, so the next pass finds
    /// them again.
    fn leave_for_the_next(
        &mut self,
        resource_id: &str,
        newly_edited: &[InstallationReceipt],
        observed: &[ObservedSourceCopy],
    ) {
        self.settling.extend(
            newly_edited
                .iter()
                .filter(|receipt| receipt.resource_id == resource_id)
                .map(|receipt| receipt.id.clone()),
        );
        self.synced_sources.extend(
            observed
                .iter()
                .filter(|copy| copy.resource_id == resource_id)
                .map(|copy| copy.source_id.clone()),
        );
    }
}

/// What keeps an edited copy of a Resource from being taken in or written over.
struct EditLimits {
    upstream: Option<engine::plugin_provision::UpstreamPlugin>,
    withheld: Vec<String>,
    excluded: Vec<String>,
    is_off: bool,
}

#[derive(Clone, Copy, Debug)]
enum EditedCopy<'a> {
    Delivered(&'a InstallationReceipt),
    Tracked(&'a NativeSourceRef),
}

impl EditedCopy<'_> {
    fn path(&self) -> &str {
        match self {
            Self::Delivered(receipt) => &receipt.artifact_root,
            Self::Tracked(source) => &source.real_path,
        }
    }

    fn target<'t>(&self, targets: &'t [HarnessTarget]) -> Option<&'t HarnessTarget> {
        targets.iter().find(|target| match self {
            Self::Delivered(receipt) => target.id == receipt.target_id,
            Self::Tracked(source) => {
                target.harness == source.harness
                    && target.scope == source.scope
                    && target.project_id == source.project_id
            }
        })
    }
}

/// An edit taken in, or tried to be.
struct Adoption<'a> {
    from: Option<TargetId>,
    /// The other copies it is brought to.
    copies: &'a [&'a InstallationReceipt],
    /// The links to the copy it was made in.
    links: &'a [&'a InstallationReceipt],
    /// Whether that copy is one the person already had. The delivery that follows records it,
    /// then its links; until then a link is behind, not changed.
    is_found: bool,
    /// The found copy the edit was made in, when it held the head in Kitling's own form.
    rewritten: Option<&'a NativeSourceRef>,
}

struct FastForward<'a> {
    source: EditedCopy<'a>,
    files: CopyFiles,
    tracked: Vec<(&'a NativeSourceRef, String)>,
}

impl SqliteLibraryBackend {
    /// `known` is the Library the copies were compared with: all that a pass with nothing edited
    /// needs.
    #[allow(clippy::too_many_lines)]
    pub(super) fn adopt_edited_copies(
        &mut self,
        library: &LibraryId,
        known: &LibrarySnapshot,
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
        let active = self
            .harness_configuration
            .active_harnesses(&self.harness_environment);
        let waiting = known
            .installation_receipts
            .iter()
            .filter(|receipt| {
                receipt.status == InstallationStatus::Modified
                    && active.contains(&receipt.harness)
                    && !engine::folder_access::is_waiting(Path::new(&receipt.artifact_root))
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
        pass.reviewed = true;
        // Read again before anything is written over: the scan took a while.
        let mut snapshot =
            match self.with_index_store(|store| store.authoritative_metadata_snapshot()) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    tracing::warn!(error = %error, "could not review edits made in a harness");
                    return pass;
                }
            };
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
            let EditLimits {
                upstream,
                withheld,
                excluded,
                is_off,
            } = match self.edit_limits(resource, &plugins) {
                Ok(limits) => limits,
                Err(error) => {
                    tracing::warn!(
                        resource_id = %resource.id,
                        %error,
                        "left an edit made in a harness for the next check"
                    );
                    pass.leave_for_the_next(resource_id, &newly_edited, &observed);
                    continue;
                }
            };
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
            let rendered = self.sources_holding_a_rendering(
                resource,
                &snapshot.targets,
                &snapshot.installation_receipts,
            );
            let mut observed = observed.clone();
            for copy in &mut observed {
                let Some(source) = resource
                    .sources
                    .iter()
                    .find(|source| source.id == copy.source_id)
                else {
                    continue;
                };
                let target = EditedCopy::Tracked(source).target(&snapshot.targets);
                if copy.changed_from_recorded && rendered.contains(&copy.source_id) {
                    // What Kitling wrote there itself since is no edit.
                    let written =
                        target.and_then(|target| self.rendered_head_digest(resource, target));
                    copy.edited |= written.as_deref() != Some(copy.digest.as_str());
                }
                // A copy where the person took the Resource off, or a plugin gives it, is theirs
                // alone.
                copy.edited &= target.is_none_or(|target| {
                    !excluded.iter().any(|id| *id == target.id)
                        && !plugin_targets
                            .provided
                            .iter()
                            .any(|provided| provided.target_id == target.id)
                });
            }
            let quiet_in = receipts
                .iter()
                .map(|receipt| {
                    self.edit_flow
                        .settle(&receipt.id, &copy_digest(&receipt.artifact_root))
                })
                .max()
                .unwrap_or_default();
            if !quiet_in.is_zero() {
                pass.leave_for_the_next(resource_id, &newly_edited, &observed);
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
            if observed.iter().any(|copy| {
                copy.resource_id == resource_id && (copy.edited || copy.changed_from_recorded)
            }) {
                // A Resource a Project withholds takes no version from a copy on its own and is
                // never backed up or overwritten: the Project's files are not trusted on this Mac.
                // While an edit to a found copy waits for the person, so do the others: taking one in
                // or writing over it would settle what they are to decide.
                let is_waiting = resource.sources.iter().any(|source| {
                    observed
                        .iter()
                        .any(|copy| copy.source_id == source.id && copy.edited)
                        && self.is_fought_over(
                            resource,
                            EditedCopy::Tracked(source)
                                .target(&snapshot.targets)
                                .map(|target| &target.id),
                        )
                });
                if is_waiting {
                    pass.leave_for_the_next(resource_id, &newly_edited, &observed);
                    continue;
                }
                let is_edited_here = |path: &str| {
                    resource.sources.iter().any(|source| {
                        source.status != SourceStatus::Missing
                            && observed
                                .iter()
                                .any(|copy| copy.source_id == source.id && copy.edited)
                            && same_path(Path::new(&source.real_path), Path::new(path))
                    })
                };
                // A link to the edited copy holds the edit itself: it is recorded afterwards.
                let (links, copies): (Vec<_>, Vec<_>) =
                    receipts.iter().copied().partition(|receipt| {
                        receipt.linked_alias.is_some() && is_edited_here(&receipt.artifact_root)
                    });
                let newly = copies
                    .into_iter()
                    .filter(|receipt| receipt.status != InstallationStatus::Modified)
                    .collect::<Vec<_>>();
                if !withheld.is_empty() {
                    continue;
                }
                if self.edit_flow.agent_writes()
                    && observed
                        .iter()
                        .any(|copy| copy.resource_id == resource_id && copy.edited)
                    && let Some(edit) =
                        fast_forward(resource, &newly, &links, &observed, &rendered, &snapshot)
                    && let Some(edit) = self.in_library_form(resource, edit, &rendered, &snapshot)
                {
                    let from = edit
                        .source
                        .target(&snapshot.targets)
                        .map(|target| target.id.clone());
                    if self.is_fought_over(resource, from.as_ref()) {
                        continue;
                    }
                    let rewritten = match edit.source {
                        EditedCopy::Tracked(source) if rendered.contains(&source.id) => {
                            Some(source)
                        }
                        _ => None,
                    };
                    let adopted =
                        self.adopt_edit(library, resource, &newly, edit, &snapshot, operation);
                    let taken = Adoption {
                        from,
                        copies: &newly,
                        links: &links,
                        is_found: true,
                        rewritten,
                    };
                    self.settle_adoption(
                        library, resource, &adopted, &taken, &snapshot, operation, &mut pass,
                    );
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
                    self.sync_review_holds(
                        library,
                        resource,
                        &review.holds,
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
                    own_copy: holds_own_copy(resource, &observed, &rendered),
                    plugin_provided: &plugin_targets.provided,
                },
            );
            if let Some((source, files)) = review.adopt.take() {
                let links = std::mem::take(&mut review.links);
                let links = links.iter().collect::<Vec<_>>();
                let taken = receipts
                    .iter()
                    .copied()
                    .filter(|receipt| {
                        review.hold(receipt).is_none()
                            && !links.iter().any(|link| link.id == receipt.id)
                    })
                    .collect::<Vec<_>>();
                let from = Some(source.target_id.clone());
                if !self.is_fought_over(resource, from.as_ref()) {
                    let adopted = self.adopt_edit(
                        library,
                        resource,
                        &taken,
                        FastForward {
                            source: EditedCopy::Delivered(&source),
                            files,
                            tracked: Vec::new(),
                        },
                        &snapshot,
                        operation,
                    );
                    let taken = Adoption {
                        from,
                        copies: &taken,
                        links: &links,
                        is_found: false,
                        rewritten: None,
                    };
                    self.settle_adoption(
                        library, resource, &adopted, &taken, &snapshot, operation, &mut pass,
                    );
                }
            }
            if !is_off && !review.holds.is_empty() {
                self.sync_review_holds(
                    library,
                    resource,
                    &review.holds,
                    &snapshot,
                    &excluded,
                    operation,
                    &mut pass,
                );
            }
        }
        pass
    }

    /// Read together, and an error is never taken for "nothing holds it back".
    fn edit_limits(
        &self,
        resource: &Resource,
        plugins: &engine::plugin_provision::PluginInventory,
    ) -> Result<EditLimits, SqliteLibraryBackendError> {
        #[cfg(test)]
        self.maybe_inject_failure(crate::FailurePoint::EditLimitsRead)?;
        self.with_index_store(|store| {
            Ok(EditLimits {
                upstream: crate::backend::upstream_plugin(store, resource, plugins)?,
                withheld: store.withholding_projects(resource)?,
                excluded: store.delivery_exclusions(resource.id.as_str())?,
                is_off: store.is_off(resource.id.as_str())?,
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_review_holds(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        holds: &[(InstallationReceipt, EditHold)],
        snapshot: &LibrarySnapshot,
        excluded: &[String],
        operation: &OperationContext,
        pass: &mut EditPass,
    ) {
        let mut grouped: Vec<(&InstallationReceipt, Vec<&InstallationReceipt>)> = Vec::new();
        for (receipt, hold) in holds {
            if !matches!(hold, EditHold::AutoSync) {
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
            let Some(target) =
                crate::target_of(&snapshot.targets, primary).filter(|target| target.available)
            else {
                continue;
            };
            let targets = group
                .iter()
                .filter_map(|receipt| {
                    crate::target_of(&snapshot.targets, receipt).filter(|target| target.available)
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

    /// Saves and overwrites edited tracked copies that did not fast-forward. Never touches
    /// untrusted Project copies, committed Project files, symlinks, excluded Targets, or
    /// plugin-provided Targets.
    #[expect(
        clippy::too_many_arguments,
        reason = "one observation's state, passed through from the pass that found the edits"
    )]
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
            // Never touch untrusted Project sources, committed files, symlinks, or
            // harness-managed folders.
            if group.iter().any(|source| {
                (source.scope == Scope::Project
                    && source
                        .project_id
                        .as_deref()
                        .is_none_or(|id| !trusted.contains(id)))
                    || !source.accepts_modification_of(resource.bundle_digest.as_str())
                    || self.harness_environment.is_harness_managed_source(source)
                    || std::fs::symlink_metadata(&source.logical_path)
                        .is_ok_and(|metadata| metadata.file_type().is_symlink())
            }) {
                continue;
            }
            // A copy Kitling never delivered into is the person's own: it waits for their choice.
            if !crate::name_clash::holds_kitlings_copy(
                resource,
                &snapshot.installation_receipts,
                Path::new(&group[0].real_path),
            ) {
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

    /// The sources whose copy held the head when Kitling last wrote or read it, though not in the
    /// head's own bytes: the receipt there says so, or the bytes are what Kitling writes. Such a
    /// copy is up to date, and a change to it an edit to the head.
    pub(super) fn sources_holding_a_rendering(
        &self,
        resource: &Resource,
        targets: &[HarnessTarget],
        receipts: &[InstallationReceipt],
    ) -> Vec<String> {
        resource
            .sources
            .iter()
            .filter(|source| {
                source.status != SourceStatus::Missing
                    && source.observed_digest.as_deref() != Some(resource.bundle_digest.as_str())
                    && EditedCopy::Tracked(source)
                        .target(targets)
                        .is_some_and(|target| {
                            receipts.iter().any(|receipt| {
                                receipt.resource_id == resource.id
                                    && receipt.target_id == target.id
                                    && receipt.status == InstallationStatus::InSync
                                    && same_path(
                                        Path::new(&receipt.artifact_root),
                                        Path::new(&source.real_path),
                                    )
                            }) || (source.observed_digest.is_some()
                                && self.rendered_head_digest(resource, target)
                                    == source.observed_digest)
                        })
            })
            .map(|source| source.id.clone())
            .collect()
    }

    /// `edit` as a version of `resource`: one to a copy that held a rendering leaves out what
    /// Kitling adds there. `None` when the two can't be told apart.
    fn in_library_form<'a>(
        &self,
        resource: &Resource,
        mut edit: FastForward<'a>,
        rendered: &[String],
        snapshot: &LibrarySnapshot,
    ) -> Option<FastForward<'a>> {
        if let EditedCopy::Tracked(source) = edit.source
            && rendered.contains(&source.id)
        {
            let path = Path::new(&source.real_path);
            let target = edit.source.target(&snapshot.targets)?;
            edit.files =
                self.library_form_of_copy(resource, target, &edit.files.files, path.is_file())?;
            // Only what Kitling added was changed: no version of the Library says that.
            if edit.files.kept_digest == resource.bundle_digest.as_str() {
                return None;
            }
        }
        Some(edit)
    }

    /// Whether `from` keeps changing what another harness just made of `resource`: the edit then
    /// waits for the person.
    fn is_fought_over(&self, resource: &Resource, from: Option<&TargetId>) -> bool {
        from.is_some_and(|from| {
            self.sync_guard
                .is_answering(&resource.id, from, self.edit_flow.now())
        })
    }

    /// What follows an edit being taken in: delivery to the other harnesses, also when only the
    /// new version was saved and a step after it failed.
    #[allow(clippy::too_many_arguments)]
    fn settle_adoption(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        adopted: &Result<(), SqliteLibraryBackendError>,
        adoption: &Adoption<'_>,
        snapshot: &LibrarySnapshot,
        operation: &OperationContext,
        pass: &mut EditPass,
    ) {
        if let Err(error) = adopted {
            tracing::warn!(
                resource_id = %resource.id,
                %error,
                "could not take in an edit made in a harness"
            );
            let is_saved = self
                .current_resource(&resource.id)
                .is_ok_and(|current| current.bundle_digest != resource.bundle_digest);
            if !is_saved {
                return;
            }
        } else {
            tracing::info!(
                resource_id = %resource.id,
                slug = %resource.slug,
                "took in an edit made in a harness as the Resource's new version"
            );
            self.edit_flow.forget(
                adoption
                    .copies
                    .iter()
                    .chain(adoption.links)
                    .map(|receipt| &receipt.id),
            );
        }
        pass.adopted = true;
        self.adopted_edits.record(resource.id.clone());
        if let Some(from) = &adoption.from {
            self.sync_guard
                .record_adoption(&resource.id, from, self.edit_flow.now());
        }
        if let Some(source) = adoption.rewritten
            && adopted.is_ok()
            && let Err(error) =
                self.write_head_over_adopted(library, &resource.id, source, snapshot, operation)
        {
            tracing::warn!(
                resource_id = %resource.id,
                %error,
                "could not write the new version over the copy it was taken in from"
            );
        }
        if adoption.is_found {
            pass.synced_receipts
                .extend(adoption.links.iter().map(|link| link.id.clone()));
            return;
        }
        for link in adoption.links {
            match self.record_link_to_head(library, &resource.id, link, snapshot, operation) {
                Ok(()) => pass.synced_receipts.push(link.id.clone()),
                Err(error) => tracing::warn!(
                    resource_id = %resource.id,
                    target_id = %link.target_id,
                    %error,
                    "could not record a link to the copy an edit was taken in from"
                ),
            }
        }
    }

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
            crate::target_of(&snapshot.targets, receipt).ok_or_else(|| {
                SqliteLibraryBackendError::conflict("the AI harness is no longer available")
            })
        };
        let edited_path = match edit.source {
            EditedCopy::Delivered(source) => source.artifact_root.clone(),
            EditedCopy::Tracked(source) => {
                super::source_reconciliation::logical_artifact_path(&source.logical_path)
            }
        };
        let source_receipt = match edit.source {
            EditedCopy::Delivered(source) => Some(source.id.clone()),
            EditedCopy::Tracked(_) => None,
        };
        let others = receipts
            .iter()
            .filter(|receipt| Some(&receipt.id) != source_receipt.as_ref())
            .map(|receipt| {
                let target = target_of(receipt)?;
                let kept = &edit.files.kept_digest;
                let read = self.replaceable_fingerprint(resource, receipt, target, kept)?;
                Ok((target, read))
            })
            .collect::<Result<Vec<_>, SqliteLibraryBackendError>>()?;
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
        self.record_edited_copy(&edited_path)?;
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
        for (target, read) in others {
            self.install_over_read_copy(library, &resource.id, target, read.as_deref(), operation)?;
        }
        Ok(())
    }
}

pub(super) fn holds_own_copy(
    resource: &Resource,
    observed: &[ObservedSourceCopy],
    rendered: &[String],
) -> bool {
    resource.sources.iter().any(|source| {
        source.status != SourceStatus::Missing
            && observed
                .iter()
                .find(|copy| copy.source_id == source.id)
                .map_or(source.observed_digest.as_deref(), |copy| {
                    Some(copy.digest.as_str())
                })
                .is_some_and(|digest| {
                    digest != source.adopted_digest
                        && digest != resource.bundle_digest.as_str()
                        && !(rendered.contains(&source.id)
                            && source.observed_digest.as_deref() == Some(digest))
                })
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
/// - none of the edited delivered copies is a linked alias, apart from `links`, which lead to an
///   edited tracked copy;
/// - the adopted copy held the head verbatim: a delivered one's receipt was in sync with the
///   same files, paths, digests, and executable bits, or a tracked one was read as the head;
/// - every edited copy reads cleanly and holds the same files (two copies edited differently
///   adopt none);
/// - no file the edit adds or changes is a script or raises a permission question
///   (`crate::RULES`): adoption never grants trust.
fn fast_forward<'a>(
    resource: &'a Resource,
    receipts: &[&'a InstallationReceipt],
    links: &[&InstallationReceipt],
    observed: &[ObservedSourceCopy],
    rendered: &[String],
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
            // One that holds the head is up to date, whatever it was taken in with.
            .is_some_and(|digest| {
                digest != source.adopted_digest
                    && digest != resource.bundle_digest.as_str()
                    && !(rendered.contains(&source.id)
                        && source.observed_digest.as_deref() == Some(digest))
            })
    };
    // One source per edited tracked location: several Harnesses may read one folder.
    let mut locations = Vec::<&NativeSourceRef>::new();
    for source in resource.sources.iter().filter(|source| {
        source.status != SourceStatus::Missing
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
        receipt.resource_id == resource.id
            && receipt.status == InstallationStatus::Modified
            && !links.iter().any(|link| link.id == receipt.id)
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
