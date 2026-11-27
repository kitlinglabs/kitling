//! Recording installation receipts and removals under the library write lock.

use super::Clock as _;
use super::bundle_transaction::commit_metadata;
use super::write_session::{hydrate_for_write, load_for_write};
use super::{AuthoringError, InstallationPrecondition, LibraryWriteSession, SystemDependencies};
use crate::library_store::RevisionOrigins;
use domain::{
    errors::{ConflictError, NotFoundError},
    installation::{ChangeKind, InstallationReceipt},
    library::{HistoryEntry, LibrarySnapshot},
};
use uuid::Uuid;

pub(super) fn record_installation_locked(
    session: &mut LibraryWriteSession,
    mut installation: InstallationReceipt,
    precondition: &InstallationPrecondition,
) -> Result<LibrarySnapshot, AuthoringError> {
    let mut snapshot = load_for_write(session, false)?;
    let resource_index = snapshot
        .resources
        .iter()
        .position(|resource| resource.id == installation.resource_id)
        .ok_or_else(|| {
            NotFoundError::new(
                "Installed resource was not found",
                "Resource",
                installation.resource_id.clone(),
            )
        })?;
    // Only the installed Resource is re-verified; unrelated bundles are left to publication.
    hydrate_for_write(session.data_root(), &mut snapshot.resources[resource_index])?;
    let resource = &snapshot.resources[resource_index];
    let target = snapshot
        .targets
        .iter()
        .find(|target| target.id == installation.target_id)
        .ok_or_else(|| {
            NotFoundError::new(
                "Installation target was not found",
                "Target",
                installation.target_id.clone(),
            )
        })?;
    if target.root_path != precondition.expected_target_root {
        return Err(ConflictError::new(
            "Installation target root changed while the plan was applying",
            target.root_path.clone(),
        )
        .into());
    }
    if resource.bundle_digest != precondition.expected_bundle_digest {
        installation.status = domain::installation::InstallationStatus::Outdated;
    }
    let target_identity = (target.harness, target.scope, target.label.as_str());
    let receipt_identity = (
        installation.harness,
        installation.scope,
        installation.target_label.as_str(),
    );
    if target_identity != receipt_identity {
        return Err(ConflictError::new(
            "Installation receipt no longer matches its target",
            installation.artifact_root.clone(),
        )
        .into());
    }
    let updated = snapshot.installation_receipts.iter().any(|current| {
        current.resource_id == installation.resource_id
            && current.target_id == installation.target_id
    });
    snapshot.installation_receipts.retain(|current| {
        current.resource_id != installation.resource_id
            || current.target_id != installation.target_id
    });
    snapshot.installation_receipts.push(installation.clone());
    snapshot.history.insert(
        0,
        HistoryEntry {
            id: Uuid::new_v4().to_string(),
            resource_id: resource.id.to_string(),
            target_id: target.id.to_string(),
            action: if updated {
                ChangeKind::Update
            } else {
                ChangeKind::Create
            },
            path: installation.artifact_root,
            timestamp: SystemDependencies.now(),
            summary: format!(
                "{} {} in {}",
                if updated { "Updated" } else { "Installed" },
                resource.name,
                target.label
            ),
        },
    );
    snapshot
        .history
        .truncate(crate::library_store::MAX_HISTORY_ROWS);
    commit_metadata(session, &snapshot, &RevisionOrigins::default())?;
    Ok(snapshot)
}

pub(super) fn record_installation_removal_locked(
    session: &mut LibraryWriteSession,
    expected: &InstallationReceipt,
) -> Result<LibrarySnapshot, AuthoringError> {
    let mut snapshot = load_for_write(session, false)?;
    let index = snapshot
        .installation_receipts
        .iter()
        .position(|installation| installation.id == expected.id)
        .ok_or_else(|| {
            NotFoundError::new(
                "Installation receipt was not found",
                "Installation",
                expected.id.clone(),
            )
        })?;
    if !snapshot.installation_receipts[index].receipt_matches(expected) {
        return Err(ConflictError::new(
            "Installation receipt changed while removal was in progress",
            expected.artifact_root.clone(),
        )
        .into());
    }
    let installation = snapshot.installation_receipts.remove(index);
    let resource = snapshot
        .resources
        .iter_mut()
        .find(|resource| resource.id == installation.resource_id);
    let resource_name = match resource {
        Some(resource) => {
            hydrate_for_write(session.data_root(), resource)?;
            resource.name.clone()
        }
        None => "resource".to_owned(),
    };
    snapshot.history.insert(
        0,
        HistoryEntry {
            id: Uuid::new_v4().to_string(),
            resource_id: installation.resource_id.to_string(),
            target_id: installation.target_id.to_string(),
            action: ChangeKind::Remove,
            path: installation.artifact_root,
            timestamp: SystemDependencies.now(),
            summary: format!("Removed {resource_name} from {}", installation.target_label),
        },
    );
    snapshot
        .history
        .truncate(crate::library_store::MAX_HISTORY_ROWS);
    commit_metadata(session, &snapshot, &RevisionOrigins::default())?;
    Ok(snapshot)
}
