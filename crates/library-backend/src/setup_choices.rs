//! The versions the person chose in Setup, carried out once the items they are about are in the
//! Library. The answers are recorded before any harness is on; one is forgotten only when it is
//! done, so it survives a restart, and doing it twice changes nothing.

use std::collections::BTreeSet;
use std::path::Path;

use super::copy_files::read_copy_files;
use super::{SqliteLibraryBackend, SqliteLibraryBackendError, artifact_path};
use domain::installation::HarnessTarget;
use domain::library::LibrarySnapshot;
use domain::resource::{NativeSourceRef, Resource, ResourceKind, Scope, SourceStatus};
use engine::applications::OperationResult;
use engine::ids::LibraryId;
use engine::operation::OperationContext;
use engine::read_models::{ResourceDetail, TakenCopyReason};
use engine::setup::{KeptVersion, SetupChoice, SetupChosen, UnsettledChoice};
use storage::LibraryError;
use storage::authoring::{AdoptedResourceInput, CopyOrigin};

impl SqliteLibraryBackend {
    /// Records `choices` in place of earlier ones. A version kept as an item of its own leaves
    /// the item it was known as, so the next scan adds it under its new name.
    pub(super) fn record_choices(
        &self,
        choices: &[SetupChoice],
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            // First, so a kept version is never without its protection.
            store.record_kept_versions(&kept_versions(store.kept_versions()?, choices))?;
            store.record_refused_setup_choices(&[])?;
            store.record_setup_choices(choices)
        })?;
        let kept = kept_paths(choices);
        if kept.is_empty() {
            return Ok(());
        }
        self.with_authoritative_index_store(|store| {
            let mut snapshot = store.authoritative_metadata_snapshot()?;
            let mut changed = Vec::new();
            for resource in &mut snapshot.resources {
                if !choices
                    .iter()
                    .any(|choice| choice.kind == resource.kind && choice.slug == resource.slug)
                {
                    continue;
                }
                let leaving = resource
                    .sources
                    .iter()
                    .filter(|source| {
                        source.scope == Scope::User
                            && kept.contains(&artifact_path(&source.logical_path))
                    })
                    .map(|source| source.id.clone())
                    .collect::<Vec<_>>();
                if !leaving.is_empty() {
                    changed.push(resource.id.clone());
                }
                for source in leaving {
                    resource
                        .remove_source(&source)
                        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
                }
            }
            if !changed.is_empty() {
                store.publish_authoritative_resources(
                    &snapshot,
                    &changed,
                    &format!("setup-choices-{}", operation.operation_id().get()),
                )?;
            }
            Ok(())
        })
    }

    /// Gives a version the person keeps as an item of its own its new name.
    pub(super) fn name_kept_versions(
        &self,
        inputs: &mut [AdoptedResourceInput],
    ) -> Result<(), SqliteLibraryBackendError> {
        let choices = self.with_index_store(|store| store.setup_choices())?;
        for input in inputs {
            let kept = choices
                .iter()
                .filter(|choice| {
                    choice.kind == input.kind
                        && choice.slug == domain::resource::slugify(&input.name)
                })
                .filter_map(|choice| match &choice.chosen {
                    SetupChosen::KeepAll { others } => Some(others),
                    SetupChosen::Use { .. } => None,
                })
                .flatten()
                .find(|version| {
                    input
                        .sources
                        .iter()
                        .any(|source| version.paths.contains(&artifact_path(&source.logical_path)))
                });
            if let Some(version) = kept {
                input.name = version.slug.to_string();
                input.linked_resource_id = None;
                input.delivered_command_harness = None;
            }
        }
        Ok(())
    }

    /// Returns whether there was an answer to carry out, so the Library may have changed: one
    /// that failed can have got part way. Never fails the pass that runs it: an answer that can't
    /// be carried out yet, or that failed, is tried again by the next one.
    pub(super) fn settle_setup_choices(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> bool {
        // Carrying one out writes to harness folders.
        if self.preview {
            return false;
        }
        let choices = match self.with_index_store(|store| store.setup_choices()) {
            Ok(choices) if choices.is_empty() => return false,
            Ok(choices) => choices,
            Err(error) => {
                tracing::warn!(%error, "could not read the choices made in Setup");
                return false;
            }
        };
        let mut waiting = Vec::new();
        let mut refused = Vec::new();
        for choice in &choices {
            match self.settle_choice(library, choice, operation) {
                Ok(Settled::Done) => {}
                Ok(Settled::Waits) => waiting.push(choice.clone()),
                Ok(Settled::Refused) => {
                    tracing::warn!(
                        kind = choice.kind.wire_value(),
                        slug = %choice.slug,
                        "a choice made in Setup is about a folder another item has"
                    );
                    refused.push(choice.clone());
                }
                Err(error) => {
                    tracing::warn!(%error, slug = %choice.slug, "could not carry out a choice made in Setup");
                    waiting.push(choice.clone());
                }
            }
        }
        if waiting.len() < choices.len()
            && let Err(error) = self.with_index_store(|store| {
                if !refused.is_empty() {
                    let mut known = store.refused_setup_choices()?;
                    refused.retain(|choice| !known.contains(choice));
                    known.append(&mut refused);
                    store.record_refused_setup_choices(&known)?;
                }
                store.record_setup_choices(&waiting)
            })
        {
            tracing::warn!(%error, "could not record that the choices made in Setup are done");
        }
        true
    }

    pub(super) fn unsettled_choices(
        &self,
    ) -> Result<Vec<UnsettledChoice>, SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            let unsettled = |refused: bool| {
                move |choice: SetupChoice| UnsettledChoice {
                    kind: choice.kind,
                    slug: choice.slug,
                    refused,
                }
            };
            Ok(store
                .refused_setup_choices()?
                .into_iter()
                .map(unsettled(true))
                .chain(store.setup_choices()?.into_iter().map(unsettled(false)))
                .collect())
        })
    }

    fn settle_choice(
        &mut self,
        library: &LibraryId,
        choice: &SetupChoice,
        operation: &OperationContext,
    ) -> Result<Settled, SqliteLibraryBackendError> {
        let snapshot = self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        let Some(resource) = snapshot
            .resources
            .iter()
            .find(|resource| resource.kind == choice.kind && resource.slug == choice.slug)
        else {
            return Ok(Settled::Waits);
        };
        match &choice.chosen {
            SetupChosen::Use { path, replaces } => {
                let version = (path.as_deref(), replaces.as_slice());
                self.use_version(library, &snapshot, resource, version, operation)
            }
            SetupChosen::KeepAll { others } => {
                self.keep_versions(library, &snapshot, resource, others, operation)
            }
        }
    }

    fn use_version(
        &mut self,
        library: &LibraryId,
        snapshot: &LibrarySnapshot,
        resource: &Resource,
        (path, replaces): (Option<&str>, &[String]),
        operation: &OperationContext,
    ) -> Result<Settled, SqliteLibraryBackendError> {
        if let Some(path) = path.filter(|path| Path::new(path).exists()) {
            let Some(source) = tracked_source(resource, path) else {
                return Ok(if other_owner(snapshot, resource, path).is_some() {
                    Settled::Refused
                } else {
                    Settled::Waits
                });
            };
            let files = read_copy_files(Path::new(path), resource)?;
            self.use_copy_as_head(resource, files, (source, CopyOrigin::Adopted))?;
        }
        let Some(detail) = self.reviewed(library, resource, operation)? else {
            return Ok(Settled::Waits);
        };
        let mut held = BTreeSet::new();
        // Another item's folder stays; the rest is carried out all the same.
        let mut settled = Settled::Done;
        for path in replaces.iter().filter(|path| Path::new(path).exists()) {
            if other_owner(snapshot, resource, path).is_some() {
                settled = Settled::Refused;
                continue;
            }
            let targets = self.targets_at(&detail, path);
            if targets.is_empty() {
                // Its harness is not on yet.
                return Ok(Settled::Waits);
            }
            held.extend(
                detail
                    .taken_copies
                    .iter()
                    .filter(|copy| matches!(copy.reason, TakenCopyReason::NameTaken { .. }))
                    .flat_map(|copy| &copy.target_ids)
                    .filter(|id| targets.contains(id))
                    .cloned(),
            );
        }
        if held.is_empty() {
            return Ok(settled);
        }
        let targets = held.into_iter().collect::<Vec<_>>();
        Ok(
            match self.sync_copies(library, &resource.id, &targets, operation)? {
                OperationResult::Completed(_) => settled,
                OperationResult::Cancelled => Settled::Waits,
            },
        )
    }

    /// The first version is not delivered over the others: it is taken off the harnesses that
    /// have theirs under its name.
    fn keep_versions(
        &self,
        library: &LibraryId,
        snapshot: &LibrarySnapshot,
        resource: &Resource,
        others: &[KeptVersion],
        operation: &OperationContext,
    ) -> Result<Settled, SqliteLibraryBackendError> {
        let paths = others
            .iter()
            .flat_map(|version| &version.paths)
            .filter(|path| Path::new(path).exists())
            .collect::<Vec<_>>();
        for path in &paths {
            match other_owner(snapshot, resource, path) {
                // The version, an item of its own now.
                Some(other) if other.kind == resource.kind => {}
                Some(_) => return Ok(Settled::Refused),
                None => return Ok(Settled::Waits),
            }
        }
        let Some(detail) = self.reviewed(library, resource, operation)? else {
            return Ok(Settled::Waits);
        };
        let mut taken = BTreeSet::new();
        for path in paths {
            let targets = self.targets_at(&detail, path);
            if targets.is_empty() {
                return Ok(Settled::Waits);
            }
            taken.extend(targets);
        }
        let taken = taken.into_iter().collect::<Vec<_>>();
        self.with_index_store(|store| {
            store.exclude_delivery_targets(resource.id.as_str(), &taken)
        })?;
        Ok(Settled::Done)
    }

    fn reviewed(
        &self,
        library: &LibraryId,
        resource: &Resource,
        operation: &OperationContext,
    ) -> Result<Option<ResourceDetail>, SqliteLibraryBackendError> {
        Ok(
            match self.read_reviewed_detail(library, &resource.id, operation)? {
                OperationResult::Completed(detail) => Some(detail),
                OperationResult::Cancelled => None,
            },
        )
    }

    /// The user Targets of harnesses that are on and take the item at `path`.
    fn targets_at(&self, detail: &ResourceDetail, path: &str) -> Vec<String> {
        let takes = |target: &&HarnessTarget| {
            target.scope == Scope::User
                && self
                    .harness_configuration
                    .is_active(target.harness, &self.harness_environment)
                && (harnesses::catalog::delivery_path(&detail.resource, target)
                    .is_some_and(|delivery| artifact_path(&delivery.to_string_lossy()) == path)
                    || detail.taken_copies.iter().any(|copy| {
                        artifact_path(&copy.path) == path
                            && copy.target_ids.iter().any(|id| id == target.id.as_str())
                    }))
        };
        detail
            .targets
            .iter()
            .filter(takes)
            .map(|target| target.id.to_string())
            .collect()
    }
}

/// What became of a choice.
enum Settled {
    /// Nothing is left to do for it.
    Done,
    /// Something it needs is not there yet.
    Waits,
    /// Another item has a folder it is about, so it can't be carried out.
    Refused,
}

/// The source of `resource` in the person's folder or file at `path` ([`artifact_path`]).
///
/// Adoption's tracking says whose a folder is: a version of an item is a source of it, and a
/// folder that reads the same but is another item's is not.
#[must_use]
pub fn tracked_source<'a>(resource: &'a Resource, path: &str) -> Option<&'a NativeSourceRef> {
    resource.sources.iter().find(|source| {
        source.scope == Scope::User
            && source.status != SourceStatus::Missing
            && artifact_path(&source.logical_path) == path
    })
}

/// The item other than `resource` that has the folder or file at `path`: adopted from there, or
/// delivered there. `None` while `resource` itself is tracked there.
fn other_owner<'a>(
    snapshot: &'a LibrarySnapshot,
    resource: &Resource,
    path: &str,
) -> Option<&'a Resource> {
    if tracked_source(resource, path).is_some() {
        return None;
    }
    snapshot.resources.iter().find(|other| {
        other.id != resource.id
            && (tracked_source(other, path).is_some()
                || snapshot.installation_receipts.iter().any(|receipt| {
                    receipt.resource_id == other.id
                        && receipt.scope == Scope::User
                        && artifact_path(&receipt.artifact_root) == path
                }))
    })
}

/// `known` with what `choices` keep added, and without what they answer anew.
fn kept_versions(
    mut known: Vec<(ResourceKind, KeptVersion)>,
    choices: &[SetupChoice],
) -> Vec<(ResourceKind, KeptVersion)> {
    let answered = choices
        .iter()
        .flat_map(|choice| match &choice.chosen {
            SetupChosen::Use { path, replaces } => path.iter().chain(replaces).collect::<Vec<_>>(),
            SetupChosen::KeepAll { others } => {
                others.iter().flat_map(|version| &version.paths).collect()
            }
        })
        .collect::<BTreeSet<_>>();
    known.retain(|(_, version)| !version.paths.iter().any(|path| answered.contains(path)));
    known.extend(choices.iter().flat_map(|choice| {
        let others = match &choice.chosen {
            SetupChosen::KeepAll { others } => others.as_slice(),
            SetupChosen::Use { .. } => &[],
        };
        others.iter().map(|version| (choice.kind, version.clone()))
    }));
    known
}

fn kept_paths(choices: &[SetupChoice]) -> BTreeSet<String> {
    choices
        .iter()
        .filter_map(|choice| match &choice.chosen {
            SetupChosen::KeepAll { others } => Some(others),
            SetupChosen::Use { .. } => None,
        })
        .flatten()
        .flat_map(|version| version.paths.iter().cloned())
        .collect()
}
