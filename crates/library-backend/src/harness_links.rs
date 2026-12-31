//! Links a person put in a harness's folder where a Target takes a Resource. Kitling never
//! writes through a link: one to a copy Kitling keeps in sync for another Target, delivered or
//! found there, already gives the harness the Resource; a broken one or one to a folder
//! elsewhere is named with its path, and the person may remove it (Remove link, Replace link
//! with Kitling's copy).

use std::path::{Path, PathBuf};

use domain::identifiers::ResourceId;
use domain::installation::{HarnessTarget, InstallationReceipt};
use domain::resource::{Resource, SourceStatus};
use engine::mutations::MutationOutcome;
use engine::read_models::TakenCopyReason;

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};

/// What a link at a Target's path for a Resource leads to.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum TargetLink {
    /// A copy Kitling keeps for another Target of the Resource, or found in a harness's folder
    /// and keeps up to date there: the harness has it.
    KitlingsCopy,
    /// Not a copy Kitling keeps: the line names why, the link is the copy's path.
    Elsewhere {
        link: PathBuf,
        reason: TakenCopyReason,
    },
}

impl TargetLink {
    /// The residual line this link shows: none for Kitling's copy, else its path and reason.
    pub(super) fn taken_copy(self) -> Option<(String, TakenCopyReason)> {
        match self {
            Self::KitlingsCopy => None,
            Self::Elsewhere { link, reason } => Some((link.display().to_string(), reason)),
        }
    }
}

/// The link where `target` takes the Skill `resource` (its folder, by its delivered name), if
/// one is there.
fn link_at(target: &HarnessTarget, resource: &Resource) -> Option<PathBuf> {
    if resource.kind != domain::resource::ResourceKind::Skill {
        return None;
    }
    let relative = harnesses::spec::spec(target.harness).skill_path(
        target.scope,
        &harnesses::delivered_name::delivered_name(resource, target),
    );
    if relative.is_empty() {
        return None;
    }
    let path = target.install_root(resource.kind).join(relative);
    std::fs::symlink_metadata(&path)
        .is_ok_and(|metadata| metadata.file_type().is_symlink())
        .then_some(path)
}

/// Where the link at `link` points, made absolute against its folder.
fn destination(link: &Path) -> Option<PathBuf> {
    let destination = std::fs::read_link(link).ok()?;
    Some(if destination.is_absolute() {
        destination
    } else {
        link.parent()?.join(destination)
    })
}

impl SqliteLibraryBackend {
    /// The active Targets that take the Resource through a link to a copy Kitling keeps in
    /// sync: that harness gets Kitling's version, so it counts as delivered.
    pub(super) fn linked_target_ids(
        &self,
        detail: &engine::read_models::ResourceDetail,
        active_harnesses: &[domain::harness::HarnessId],
    ) -> Vec<String> {
        detail
            .targets
            .iter()
            .filter(|target| active_harnesses.contains(&target.harness))
            .filter(|target| {
                matches!(
                    self.target_link(target, &detail.resource, &detail.installation_receipts),
                    Some(TargetLink::KitlingsCopy)
                )
            })
            .map(|target| target.id.to_string())
            .collect()
    }
    pub(super) fn target_link(
        &self,
        target: &HarnessTarget,
        resource: &Resource,
        receipts: &[InstallationReceipt],
    ) -> Option<TargetLink> {
        let link = link_at(target, resource)?;
        let points_to = destination(&link)?;
        let spelled = |path: &Path| self.harness_environment.spelled_from_home(path);
        let Ok(real) = std::fs::canonicalize(&link) else {
            return Some(TargetLink::Elsewhere {
                reason: TakenCopyReason::BrokenLink {
                    link: spelled(&link),
                    points_to: spelled(&points_to),
                },
                link,
            });
        };
        let delivered = receipts.iter().any(|receipt| {
            receipt.resource_id == resource.id
                && receipt.target_id != target.id
                && receipt.linked_alias.is_none()
                && std::fs::canonicalize(&receipt.artifact_root).is_ok_and(|copy| copy == real)
        });
        // Only where the found copy itself is: one known through a link alone is in a folder
        // Kitling doesn't write to, so an edit would never reach it.
        let found = || {
            resource.sources.iter().any(|source| {
                source.scope == target.scope
                    && source.project_id == target.project_id
                    && source.status == SourceStatus::InSync
                    && std::fs::symlink_metadata(&source.logical_path)
                        .is_ok_and(|metadata| !metadata.file_type().is_symlink())
                    && std::fs::canonicalize(&source.logical_path).is_ok_and(|copy| copy == real)
            })
        };
        if delivered || found() {
            return Some(TargetLink::KitlingsCopy);
        }
        Some(TargetLink::Elsewhere {
            reason: TakenCopyReason::LinkOutside {
                points_to: spelled(&points_to),
            },
            link,
        })
    }

    /// Removes the link where `target_id` takes the Resource, only while it still points at
    /// `points_to` (spelled from home, as the line showed it). The folder it points at is never
    /// touched.
    pub(super) fn remove_link(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
        points_to: &str,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let (resource, ..) = self.load_resource_deletion_metadata(resource_id)?;
        let targets = self.plan_snapshot(resource_id.as_str(), None)?.targets;
        let target = targets
            .iter()
            .find(|target| target.id.as_str() == target_id)
            .ok_or_else(|| SqliteLibraryBackendError::conflict("the Target is gone"))?;
        let link = link_at(target, &resource)
            .ok_or_else(|| SqliteLibraryBackendError::conflict("the link is gone"))?;
        let current = destination(&link)
            .map(|destination| self.harness_environment.spelled_from_home(&destination));
        if current.as_deref() != Some(points_to) {
            return Err(SqliteLibraryBackendError::conflict(
                "the link points somewhere else now",
            ));
        }
        std::fs::remove_file(&link).map_err(|error| {
            SqliteLibraryBackendError::conflict(format!("the link was not removed: {error}"))
        })?;
        Ok(MutationOutcome::Resource {
            resource_id: resource_id.clone(),
        })
    }
}

/// A plain reason for a failure to update a copy, never an error chain: the person reads it on
/// the Not synced line. The full error goes to the log.
pub(super) fn plain_update_reason(error: &SqliteLibraryBackendError) -> String {
    use engine::target_application::TargetApplicationError;
    use harnesses::error::HarnessError;
    tracing::debug!(%error, "Kitling couldn't update a copy");
    let harness = match error {
        SqliteLibraryBackendError::Target(TargetApplicationError::HarnessAdapter(source)) => {
            source.downcast_ref::<HarnessError>()
        }
        _ => None,
    };
    match harness {
        Some(HarnessError::SymbolicLink(_) | HarnessError::TooManyLinks(_)) => {
            "A link is in the way, and Kitling doesn't write through links.".to_owned()
        }
        Some(HarnessError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::PermissionDenied =>
        {
            "Kitling isn't allowed to write there.".to_owned()
        }
        Some(
            HarnessError::TargetChanged(_)
            | HarnessError::SourceChanged(_)
            | HarnessError::RenderedResourceChanged,
        ) => "The copy changed while Kitling was writing it. Kitling tries again.".to_owned(),
        Some(
            HarnessError::NonDirectoryAncestor(_)
            | HarnessError::TargetShape(_)
            | HarnessError::SpecialFile(_),
        ) => "Something else is in the way there.".to_owned(),
        _ => "Kitling couldn't write there.".to_owned(),
    }
}
