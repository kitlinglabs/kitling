//! Removing Kitling's own copy where another harness's plugin already gives the same Skill.
//!
//! Cursor loads Claude Code's plugins, so Kitling's own copy there made Cursor see the Skill
//! twice. Kitling's copy beside a harness's own plugin is removed by harness reconciliation
//! (`runtime`'s `kitling_copies_to_remove`), which sees every provided Target.

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::identifiers::ResourceId;
use domain::installation::InstallationStatus;
use domain::resource::Scope;
use engine::applications::OperationResult;
use engine::ids::LibraryId;
use engine::mutations::LibraryMutation;
use engine::operation::OperationContext;

impl SqliteLibraryBackend {
    /// Never fails the refresh that runs it: a failure is logged and the next refresh tries
    /// again, since each candidate is found afresh.
    pub(super) fn remove_copies_another_plugin_gives(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) {
        let plugins = self.plugins.snapshot();
        let borrowed = plugins
            .members()
            .iter()
            .filter(|member| member.from.is_some() && member.user)
            .collect::<Vec<_>>();
        if borrowed.is_empty() {
            return;
        }
        let snapshot = match self.with_index_store(|store| store.authoritative_metadata_snapshot())
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(%error, "could not look for copies another harness's plugin gives");
                return;
            }
        };
        let candidates = snapshot
            .installation_receipts
            .iter()
            .filter(|receipt| {
                receipt.status == InstallationStatus::InSync
                    && receipt.scope == Scope::User
                    && receipt.linked_alias.is_none()
            })
            .filter(|receipt| {
                snapshot
                    .resources
                    .iter()
                    .find(|resource| resource.id == receipt.resource_id)
                    .is_some_and(|resource| {
                        let exact_bytes = &resource.bundle_digest;
                        borrowed.iter().any(|member| {
                            member.harness == receipt.harness
                                && member.kind == resource.kind
                                && member.digest == *exact_bytes
                        })
                    })
            })
            .map(|receipt| (receipt.resource_id.clone(), receipt.id.to_string()))
            .collect::<Vec<_>>();
        drop(snapshot);
        for (resource_id, installation_id) in candidates {
            if operation.is_cancelled() {
                return;
            }
            if let Err(error) =
                self.remove_given_copy(library, operation, &resource_id, &installation_id)
            {
                tracing::warn!(
                    %error,
                    resource_id = %resource_id,
                    "could not remove a copy another harness's plugin gives; the next refresh tries again"
                );
            }
        }
    }

    fn remove_given_copy(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
        resource_id: &ResourceId,
        installation_id: &str,
    ) -> Result<(), super::SqliteLibraryBackendError> {
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata(resource_id)?;
        let Some(head) = self.with_index_store(|store| store.resource_head(resource_id))? else {
            return Ok(());
        };
        let plan = self.resource_deletion_plan(
            &resource,
            head.revision_id,
            &projects,
            &targets,
            &installations,
        );
        // The copy on disk is checked here: one the user changed since is not removable.
        let Some(removal) = plan
            .receipt_removal(installation_id)
            .filter(engine::insights::deletion::AvailabilityRemovalPlan::is_executable)
        else {
            return Ok(());
        };
        let mutation = LibraryMutation::RemoveAvailability {
            plan: Box::new(removal),
        };
        match self.execute_mutation(library, &mutation, &operation.ledger_step())? {
            OperationResult::Completed(_) | OperationResult::Cancelled => Ok(()),
        }
    }
}

impl SqliteLibraryBackend {
    /// Records that harness reconciliation removed Kitling's unedited copy `installation_id`
    /// beside a harness's own plugin, for the one-time cleanup notice.
    pub fn record_plugin_duplicate_removed(
        &self,
        installation_id: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| store.record_plugin_duplicate_removed(installation_id))
    }

    /// Records that harness reconciliation left Kitling's edited copy `installation_id` of
    /// `resource_id` beside a harness's own plugin, for the one-time cleanup notice.
    pub fn record_plugin_duplicate_kept(
        &self,
        installation_id: &str,
        resource_id: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            store.record_plugin_duplicate_kept(installation_id, resource_id)
        })
    }

    /// The cleanup so far, `None` once its notice was dismissed. A kept copy counts only while
    /// its edited receipt is still there (Keep mine and Move to Trash settle it).
    pub(super) fn plugin_duplicate_cleanup(
        &self,
    ) -> Result<Option<engine::read_models::PluginDuplicateCleanup>, SqliteLibraryBackendError>
    {
        self.with_index_store(|store| {
            let cleanup = store.plugin_duplicate_cleanup()?;
            if cleanup.dismissed {
                return Ok(None);
            }
            let mut kept = Vec::new();
            for (installation_id, resource_id) in &cleanup.kept {
                let edited = store
                    .installations_for_resource(resource_id)?
                    .iter()
                    .any(|receipt| {
                        receipt.id.as_str() == installation_id
                            && receipt.status == InstallationStatus::Modified
                    });
                let Ok(resource_id) = ResourceId::try_new(resource_id.as_str()) else {
                    continue;
                };
                if edited && !kept.contains(&resource_id) {
                    kept.push(resource_id);
                }
            }
            Ok(Some(engine::read_models::PluginDuplicateCleanup {
                removed: cleanup.removed.len(),
                kept,
            }))
        })
    }
}

impl SqliteLibraryBackend {
    /// Removes each of Kitling's placeholders (`harnesses::skill_placeholders`) whose plugin
    /// skill no harness loads any more: the plugin's copy left Claude Code's cache, so the
    /// placeholder hides nothing. Only after an observation that read that harness's plugins.
    pub(super) fn remove_stale_placeholders(&self) {
        let plugins = self.plugins.snapshot();
        let engine::plugin_provision::PluginInventory::Observed(observed) = plugins.as_ref() else {
            return;
        };
        for harness in &observed.read {
            let Some(folder) =
                harnesses::skill_placeholders::folder(&self.harness_environment, *harness)
            else {
                continue;
            };
            for name in harnesses::skill_placeholders::placeholders(&folder) {
                let loaded = observed.members.iter().any(|member| {
                    member.harness == *harness
                        && member
                            .switch
                            .as_ref()
                            .is_some_and(|switch| switch.name.eq_ignore_ascii_case(&name))
                });
                if loaded {
                    continue;
                }
                if let Err(error) = harnesses::skill_placeholders::remove(
                    &self.harness_environment,
                    *harness,
                    &name,
                ) {
                    tracing::warn!(%error, "could not remove a placeholder that hides nothing");
                }
            }
        }
    }
}
