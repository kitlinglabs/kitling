//! Agent changes: content applies at once as a new revision named for the agent, and the
//! permissions a change adds wait on the Resource for the user's Allow.
//!
//! A change whose permissions cannot be read is committed as it is: unreadable permissions are
//! never delivered without the user's approval anyway.

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::{
    content_proposal::{ProposedChange, ProposedPermissions},
    identifiers::{ResourceId, RevisionId},
    inputs::UpdateResourceInput,
    lineage::Precondition,
    resource::{Resource, ResourceKind},
    revision::RevisionOrigin,
    trust::ApprovalKind,
};
use engine::{mutations::MutationOutcome, operation::Actor, read_models::RevisionFileContent};
use harnesses::{
    capabilities::{
        Capabilities, YamlShape, added_permissions, read_capabilities, strip_capabilities,
        with_added_permissions, with_capabilities_of,
    },
    trust_flags::capability_keys,
};
use storage::{LibraryError, authoring::ResourceAuthoring};

fn agent_name(actor: &Actor) -> Option<&str> {
    actor.as_str().strip_prefix("agent:")
}

pub(super) fn revision_origin(actor: &Actor) -> RevisionOrigin {
    origin_of(actor.as_str())
}

fn origin_of(actor: &str) -> RevisionOrigin {
    actor
        .strip_prefix("agent:")
        .map_or(RevisionOrigin::EditedInKitling, |agent| {
            RevisionOrigin::ChangedByAgent {
                agent: agent.to_owned(),
            }
        })
}

/// `after` becomes the text to commit, and the returned request keeps what was asked for. `None`
/// when nothing is added or the permissions cannot be compared. Fails (refusing the change) when
/// the added permissions cannot be taken out of `after`.
fn hold_back(
    kind: ResourceKind,
    before: Option<&str>,
    after: &mut String,
) -> Result<Option<ProposedPermissions>, SqliteLibraryBackendError> {
    let keys = capability_keys(kind);
    let read = |text: &str| read_capabilities(text, YamlShape::Frontmatter, &keys);
    let Some(added) = added_permissions(&before.map_or(Capabilities::None, read), &read(after))
    else {
        return Ok(None);
    };
    if added.is_empty() {
        return Ok(None);
    }
    let held = with_capabilities_of(
        after,
        before.unwrap_or_default(),
        YamlShape::Frontmatter,
        &keys,
    )
    .or_else(|_| strip_capabilities(after, YamlShape::Frontmatter, &keys))
    .map_err(|_| {
        SqliteLibraryBackendError::invalid(
            "the permissions this change adds could not be held back for approval",
        )
    })?;
    Ok(Some(ProposedPermissions {
        requested: std::mem::replace(after, held),
        added,
    }))
}

pub(super) fn hold_back_agent_create(
    actor: &Actor,
    kind: ResourceKind,
    content: &mut String,
) -> Result<Option<ProposedPermissions>, SqliteLibraryBackendError> {
    if agent_name(actor).is_none() {
        return Ok(None);
    }
    hold_back(kind, None, content)
}

impl SqliteLibraryBackend {
    /// A current entrypoint that cannot be read fails the update rather than letting the added
    /// permissions through.
    pub(super) fn hold_back_agent_update(
        &self,
        actor: &Actor,
        input: &mut UpdateResourceInput,
    ) -> Result<Option<ProposedPermissions>, SqliteLibraryBackendError> {
        if agent_name(actor).is_none() {
            return Ok(None);
        }
        let Some((current, _)) =
            self.with_projection_index_store(|store| store.resource_with_files(input.id.as_str()))?
        else {
            return Ok(None);
        };
        hold_back(
            current.kind,
            Some(&current.entrypoint_content),
            &mut input.content,
        )
    }

    /// A version is restored as it was, so nothing it adds could be held back.
    pub(super) fn refuse_agent_restore_adding_permissions(
        &self,
        actor: &Actor,
        resource_id: &ResourceId,
        revision_id: &RevisionId,
    ) -> Result<(), SqliteLibraryBackendError> {
        if agent_name(actor).is_none() {
            return Ok(());
        }
        let Some((current, _)) = self
            .with_projection_index_store(|store| store.resource_with_files(resource_id.as_str()))?
        else {
            return Ok(());
        };
        let files =
            self.with_index_store(|store| store.revision_files(resource_id, revision_id))?;
        let mut restored = match files
            .files
            .into_iter()
            .find(|file| file.relative_path == current.entrypoint_path)
            .map(|file| file.content)
        {
            Some(RevisionFileContent::Text(text)) => text,
            Some(RevisionFileContent::Binary(_)) | None => {
                return Err(SqliteLibraryBackendError::invalid(
                    "the permissions this version has could not be compared with the current \
                     ones, so only the person using Kitling can restore it",
                ));
            }
        };
        let Some(held) = hold_back(
            current.kind,
            Some(&current.entrypoint_content),
            &mut restored,
        )?
        else {
            return Ok(());
        };
        Err(SqliteLibraryBackendError::invalid(format!(
            "Restoring this version would let it run {} without asking; only the person using \
             Kitling can restore it",
            held.added.join(", ")
        )))
    }

    /// A request that cannot be stored is logged: its permissions stay held back, which only
    /// withholds them.
    pub(super) fn request_permissions(
        &self,
        resource: &Resource,
        actor: &Actor,
        held: Option<ProposedPermissions>,
    ) {
        let Some(held) = held else {
            return;
        };
        if let Err(error) = self.with_index_store(|store| {
            store.request_permissions(resource.id.as_str(), &resource.name, actor.as_str(), held)
        }) {
            tracing::warn!(%error, "the permissions an agent asked for could not be stored");
        }
    }

    /// For a Resource that just went back to an earlier version. One that cannot be dropped is
    /// logged; Allow only ever adds what was asked onto the content as it is then.
    pub(super) fn drop_permission_requests(&self, resource: &Resource) {
        if let Err(error) =
            self.with_index_store(|store| store.drop_permission_requests(resource.id.as_str()))
        {
            tracing::warn!(%error, "the permissions an agent asked for could not be dropped");
        }
    }

    pub(super) fn allow_requested_permissions(
        &self,
        request_id: &str,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let request = self.with_index_store(|store| store.read_content_proposal(request_id))?;
        let (ProposedChange::Permissions(permissions), Some(resource_id)) =
            (&request.change, request.target_id.as_deref())
        else {
            return Err(LibraryError::Invalid(format!(
                "{request_id} is not a request for permissions"
            ))
            .into());
        };
        let (resource, head) = self.with_index_store(|store| {
            let resource = store
                .resource_with_files(resource_id)?
                .ok_or_else(|| {
                    LibraryError::NotFound(format!("resource {resource_id} was not found"))
                })?
                .0;
            let head = store.resource_head(&resource.id)?.ok_or_else(|| {
                LibraryError::Invalid(format!("resource {resource_id} has no current version"))
            })?;
            Ok((resource, head.revision_id))
        })?;
        let content = with_added_permissions(
            &resource.entrypoint_content,
            &permissions.requested,
            &permissions.added,
            YamlShape::Frontmatter,
            &capability_keys(resource.kind),
        )
        .map_err(|_| {
            LibraryError::Invalid(
                "Kitling couldn't add these permissions to the skill as it is now".into(),
            )
        })?;
        let updated = ResourceAuthoring::default().update_resource_as(
            &self.data_root,
            UpdateResourceInput::of(&resource, content),
            &Precondition::HeadAndBundle {
                head,
                bundle_digest: resource.bundle_digest.clone(),
            },
            origin_of(&request.actor),
        )?;
        self.with_index_store(|store| store.delete_content_proposal(request_id))?;
        self.committed_resource_outcome(&updated)
    }
}

pub(super) fn allowed_by_request(
    resource: &Resource,
    approval: &domain::trust::FileApproval,
) -> bool {
    approval.kind == ApprovalKind::Permissions && approval.path == resource.entrypoint_path
}
