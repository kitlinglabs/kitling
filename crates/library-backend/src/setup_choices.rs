//! The versions the person chose in Setup, carried out once the items they are about are in the
//! Library. The answers are recorded before any harness is on; one is forgotten only when it is
//! done, so it survives a restart, and doing it twice changes nothing.

use std::collections::BTreeSet;
use std::path::Path;

use super::taken_instruction::read_copy_files;
use super::{SqliteLibraryBackend, SqliteLibraryBackendError, artifact_path};
use domain::installation::HarnessTarget;
use domain::resource::{NativeSourceRef, Resource, Scope, SourceStatus};
use engine::applications::OperationResult;
use engine::ids::LibraryId;
use engine::operation::OperationContext;
use engine::read_models::{ResourceDetail, TakenCopyReason};
use engine::setup::{KeptVersion, SetupChoice, SetupChosen};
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
        self.with_index_store(|store| store.record_setup_choices(choices))?;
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
        let choices = match self.with_index_store(|store| store.setup_choices()) {
            Ok(choices) if choices.is_empty() => return false,
            Ok(choices) => choices,
            Err(error) => {
                tracing::warn!(%error, "could not read the choices made in Setup");
                return false;
            }
        };
        let mut waiting = Vec::new();
        for choice in &choices {
            match self.settle_choice(library, choice, operation) {
                Ok(true) => {}
                Ok(false) => waiting.push(choice.clone()),
                Err(error) => {
                    tracing::warn!(%error, slug = %choice.slug, "could not carry out a choice made in Setup");
                    waiting.push(choice.clone());
                }
            }
        }
        if waiting.len() < choices.len()
            && let Err(error) = self.with_index_store(|store| store.record_setup_choices(&waiting))
        {
            tracing::warn!(%error, "could not record that the choices made in Setup are done");
        }
        true
    }

    /// Returns whether nothing is left to do for `choice`.
    fn settle_choice(
        &mut self,
        library: &LibraryId,
        choice: &SetupChoice,
        operation: &OperationContext,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let resource = self.with_index_store(|store| {
            Ok(store
                .authoritative_metadata_snapshot()?
                .resources
                .into_iter()
                .find(|resource| resource.kind == choice.kind && resource.slug == choice.slug))
        })?;
        let Some(resource) = resource else {
            return Ok(false);
        };
        match &choice.chosen {
            SetupChosen::Use { path, replaces } => {
                self.use_version(library, &resource, path.as_deref(), replaces, operation)
            }
            SetupChosen::KeepAll { others } => {
                self.keep_versions(library, &resource, others, operation)
            }
        }
    }

    fn use_version(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        path: Option<&str>,
        replaces: &[String],
        operation: &OperationContext,
    ) -> Result<bool, SqliteLibraryBackendError> {
        if let Some(path) = path.filter(|path| Path::new(path).exists()) {
            let Some(source) = source_at(resource, path) else {
                return Ok(false);
            };
            let files = read_copy_files(Path::new(path), resource)?;
            self.use_copy_as_head(resource, files, (source, CopyOrigin::Adopted))?;
        }
        let Some(detail) = self.reviewed(library, resource, operation)? else {
            return Ok(false);
        };
        let mut held = BTreeSet::new();
        for path in replaces.iter().filter(|path| Path::new(path).exists()) {
            let targets = self.targets_at(&detail, path);
            if targets.is_empty() {
                // Its harness is not on yet.
                return Ok(false);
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
            return Ok(true);
        }
        let targets = held.into_iter().collect::<Vec<_>>();
        Ok(matches!(
            self.sync_copies(library, &resource.id, &targets, operation)?,
            OperationResult::Completed(_)
        ))
    }

    /// The first version is not delivered over the others: it is taken off the harnesses that
    /// have theirs under its name.
    fn keep_versions(
        &self,
        library: &LibraryId,
        resource: &Resource,
        others: &[KeptVersion],
        operation: &OperationContext,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let paths = others
            .iter()
            .flat_map(|version| &version.paths)
            .filter(|path| Path::new(path).exists())
            .collect::<Vec<_>>();
        let adopted = self.with_index_store(|store| {
            let resources = store.authoritative_metadata_snapshot()?.resources;
            Ok(paths.iter().all(|path| {
                resources
                    .iter()
                    .any(|other| other.id != resource.id && source_at(other, path).is_some())
            }))
        })?;
        if !adopted {
            return Ok(false);
        }
        let Some(detail) = self.reviewed(library, resource, operation)? else {
            return Ok(false);
        };
        let mut taken = BTreeSet::new();
        for path in paths {
            let targets = self.targets_at(&detail, path);
            if targets.is_empty() {
                return Ok(false);
            }
            taken.extend(targets);
        }
        let taken = taken.into_iter().collect::<Vec<_>>();
        self.with_index_store(|store| {
            store.exclude_delivery_targets(resource.id.as_str(), &taken)
        })?;
        Ok(true)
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

fn source_at<'a>(resource: &'a Resource, path: &str) -> Option<&'a NativeSourceRef> {
    resource.sources.iter().find(|source| {
        source.scope == Scope::User
            && source.status != SourceStatus::Missing
            && artifact_path(&source.logical_path) == path
    })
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
