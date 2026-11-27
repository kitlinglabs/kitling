//! Add on a new member: member folders a source's snapshot holds that it does not follow yet
//! become new Resources that follow it, at the source's own pin.

use super::{
    UpstreamBaselineOwner, UpstreamCapsuleWrite, UpstreamInstallMember, kept_approvals,
    upstream_baseline_capsule_id,
};
use crate::authoring::bundle_transaction::{
    CanonicalBundleWrite, UpstreamCommit, commit_authority_with_upstream,
};
use crate::authoring::validation::validate_generated;
use crate::authoring::write_session::load_for_write;
use crate::authoring::{
    AuthoringError, Clock, IdGenerator, LibraryWriteSession, ResourceAuthoring,
};
use crate::library_store::RevisionOrigins;
use crate::library_store::upstream_sources::{
    MemberFollow, UpstreamMemberRow, UpstreamPinChange, UpstreamRowsChange,
};
use domain::{
    errors::{ConflictError, NotFoundError, ValidationError},
    identifiers::{ResourceId, UpstreamSourceId},
    resource::Resource,
    revision::RevisionOrigin,
    upstream::UpstreamPin,
};
use std::path::Path;

/// A reviewed Add of new members to an existing source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamAddInput {
    pub source_id: UpstreamSourceId,
    /// The source's pin the members were read at; the add refuses a source that moved.
    pub pin: UpstreamPin,
    /// Each becomes a new Resource (`MemberResource::New`); no other choice is offered.
    pub members: Vec<UpstreamInstallMember>,
    pub approved_at_ms: i64,
}

impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    /// Adds new members to the source `input.source_id`, still at `input.pin`, as new
    /// Resources with their baselines and member rows in one authoring transaction. They join
    /// the Projects the source's members belong to. Returns the new Resources.
    ///
    /// # Errors
    ///
    /// Returns a conflict when the source moved or a folder is already a member, a not-found
    /// error when the source is gone, and a validation, lock, recovery, or persistence error
    /// otherwise.
    #[expect(
        clippy::too_many_lines,
        reason = "one authoring transaction, as an install's: check, build, commit"
    )]
    pub fn add_upstream_members(
        &self,
        data_root: &Path,
        input: UpstreamAddInput,
    ) -> Result<Vec<Resource>, AuthoringError> {
        if input.members.is_empty() {
            return Err(ValidationError::new("Nothing to add", "members").into());
        }
        let checked = input
            .members
            .into_iter()
            .map(|member| {
                if member.becomes != super::MemberResource::New {
                    return Err(ValidationError::new(
                        "An added member is a new Resource",
                        "members",
                    )
                    .into());
                }
                let UpstreamInstallMember {
                    upstream_path,
                    folder,
                    expected_digest,
                    allowed,
                    declined,
                    excluded_targets,
                    ..
                } = member;
                Ok((
                    folder.check(&expected_digest)?,
                    upstream_path,
                    (allowed, declined),
                    excluded_targets,
                ))
            })
            .collect::<Result<Vec<_>, AuthoringError>>()?;
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let stored = session
            .store()?
            .upstream_source(input.source_id.as_str())?
            .ok_or_else(|| {
                NotFoundError::new(
                    "Source was not found",
                    "UpstreamSource",
                    input.source_id.to_string(),
                )
            })?;
        let joined_already = checked.iter().any(|(_, upstream_path, _, _)| {
            stored
                .members
                .iter()
                .any(|row| &row.upstream_path == upstream_path)
        });
        if stored.pin != input.pin || joined_already {
            return Err(ConflictError::new(
                "Source changed. Nothing installed.",
                input.source_id.as_str(),
            )
            .into());
        }
        let mut snapshot = load_for_write(&mut session, true)?;
        // The new members belong where the source's members do: the Projects holding them.
        let projects = snapshot
            .projects
            .iter()
            .enumerate()
            .filter(|(_, project)| {
                stored.members.iter().any(|member| {
                    project
                        .resource_ids
                        .iter()
                        .any(|id| id == member.resource_id.as_str())
                })
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        let timestamp = validate_generated(&self.clock.now(), "clock")?;
        let mut rows = UpstreamRowsChange {
            source_id: input.source_id.clone(),
            pin: input.pin.clone(),
            change: UpstreamPinChange::Join {
                expected: input.pin.clone(),
            },
            members: Vec::with_capacity(checked.len()),
            approvals: Vec::new(),
            declines: Vec::new(),
            excluded_targets: Vec::new(),
            approved_at_ms: input.approved_at_ms,
        };
        let mut resources = Vec::with_capacity(checked.len());
        let mut baselines = Vec::with_capacity(checked.len());
        for (folder, upstream_path, (allowed, declined), excluded_targets) in checked {
            let resource = folder.new_resource(&snapshot, &self.ids.next_id(), &timestamp)?;
            let resource_id = ResourceId::try_new(resource.id.to_string())?;
            rows.approvals
                .extend(kept_approvals(&resource_id, &allowed, &folder.manifest));
            rows.declines
                .extend(kept_approvals(&resource_id, &declined, &folder.manifest));
            rows.excluded_targets.extend(
                excluded_targets
                    .into_iter()
                    .map(|target| (resource_id.clone(), target)),
            );
            for index in &projects {
                snapshot.projects[*index].assign_resource(resource.id.to_string());
            }
            snapshot.resources.insert(0, resource.clone());
            resources.push(resource);
            rows.members.push(UpstreamMemberRow {
                resource_id: resource_id.clone(),
                upstream_path,
                baseline_digest: folder.bundle_digest.clone(),
                follow: MemberFollow::default(),
            });
            baselines.push((resource_id, folder.bundle, folder.manifest));
        }
        let writes = baselines
            .iter()
            .map(|(resource_id, bundle, _)| CanonicalBundleWrite {
                resource_id: resource_id.as_str(),
                bundle,
            })
            .collect::<Vec<_>>();
        let capsules = baselines
            .iter()
            .zip(&rows.members)
            .map(
                |((resource_id, bundle, manifest), member)| UpstreamCapsuleWrite {
                    capsule_id: upstream_baseline_capsule_id(
                        input.source_id.as_str(),
                        resource_id.as_str(),
                        member.baseline_digest.as_str(),
                    ),
                    owner: UpstreamBaselineOwner {
                        source_id: input.source_id.to_string(),
                        resource_id: resource_id.to_string(),
                    },
                    bundle,
                    manifest,
                },
            )
            .collect::<Vec<_>>();
        commit_authority_with_upstream(
            &mut session,
            &snapshot,
            &writes,
            &RevisionOrigins::every(RevisionOrigin::ReceivedFromUpstream {
                source: stored.kind.short_name(),
                commit: input.pin.commit.to_string(),
            }),
            &self.ids,
            UpstreamCommit {
                capsules: &capsules,
                rows: vec![rows],
            },
        )?;
        Ok(resources)
    }
}
