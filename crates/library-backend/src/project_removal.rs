//! Removing a Project from the Library.
//!
//! Kitling's copies in the Project are removed through the verified removal, so a copy the
//! user changed since Kitling wrote it stays as theirs. The Project, its receipts and sources,
//! and the Resources that came only from its repository leave the Library; what this machine
//! recorded about it (trust, manifest recording, delivery choices) is forgotten. Nothing the
//! repository tracks is touched.

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::identifiers::ResourceId;
use domain::installation::HarnessTarget;
use domain::resource::Scope;
use engine::mutations::MutationOutcome;
use engine::ports::HarnessTargetGateway as _;
use storage::LibraryError;
use storage::authoring::LibraryWriteSession;

impl SqliteLibraryBackend {
    pub(super) fn remove_project(
        &self,
        project_id: &str,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let mut snapshot =
            self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        let Some(project_root) = snapshot
            .projects
            .iter()
            .find(|project| project.id == project_id)
            .map(|project| project.path.clone())
        else {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                "the Project was not found".to_owned(),
            )));
        };
        self.apply_inventory(&mut snapshot);
        let targets = snapshot
            .targets
            .iter()
            .filter(|target| target.project_id.as_deref() == Some(project_id))
            .cloned()
            .collect::<Vec<HarnessTarget>>();
        // A Project Target's id names its Project, which also finds the receipts of a harness
        // that is no longer active.
        let mut target_ids = targets
            .iter()
            .map(|target| target.id.to_string())
            .collect::<Vec<_>>();
        for receipt in &snapshot.installation_receipts {
            let target_id = receipt.target_id.as_str();
            if receipt.scope == Scope::Project
                && receipt.target_id.project_id() == Some(project_id)
                && !target_ids.iter().any(|known| known == target_id)
            {
                target_ids.push(target_id.to_owned());
            }
        }
        for receipt in &snapshot.installation_receipts {
            if !target_ids
                .iter()
                .any(|known| known == receipt.target_id.as_str())
            {
                continue;
            }
            // A harness no longer active has no Target in the inventory; its copy is removed
            // through one built from the receipt, confined to the Project root all the same.
            let target = targets
                .iter()
                .find(|target| target.id == receipt.target_id)
                .cloned()
                .unwrap_or_else(|| HarnessTarget {
                    id: receipt.target_id.clone(),
                    harness: receipt.harness,
                    scope: Scope::Project,
                    label: receipt.target_label.clone(),
                    root_path: project_root.clone(),
                    install_roots: domain::installation::ResourceInstallRoots::default(),
                    project_id: Some(project_id.to_owned()),
                    available: true,
                });
            match self.harness_target_gateway.remove(&target, receipt) {
                Ok(()) => {}
                // A copy the user changed stays where it is, as theirs.
                Err(error) if error.is_users_change() => tracing::info!(
                    %error,
                    "left a changed copy in the Project; it is the user's now"
                ),
                // Anything else leaves Kitling's copy in place: the Project and its receipts
                // stay, so the copy is still tracked and a later removal can finish.
                Err(error) => {
                    return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                        format!("a copy in the Project could not be removed: {error}"),
                    )));
                }
            }
        }
        let mut session = LibraryWriteSession::acquire(&self.data_root)?;
        // Trust, reviewed files and delivery choices go with the Project in the same commit.
        let removed = session.remove_project(project_id, &target_ids)?;
        Ok(MutationOutcome::ProjectRemoved {
            project_id: project_id.to_owned(),
            resource_ids: removed
                .into_iter()
                .filter_map(|id| ResourceId::try_new(id).ok())
                .collect(),
        })
    }
}
