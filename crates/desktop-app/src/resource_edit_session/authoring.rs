//! Manual Resource authoring: the editor's create/update intent, its save lane, and the
//! completion and recovery identities that keep stale work from reaching a newer session.

use domain::lineage::Precondition;
use domain::{
    identifiers::DraftGeneration, identifiers::DraftId, identifiers::ResourceId,
    identifiers::ResourceName, identifiers::ResourceSlug, identifiers::RevisionId,
    inputs::CreateResourceInput, inputs::UpdateResourceInput, resource::InvocationPolicy,
    resource::ResourceKind,
};
use engine::mutations::LibraryMutation;

use std::sync::Arc;

use super::{DraftField, ResourceEditSnapshot};
use crate::save_admission::{SaveAdmission, SaveBlocked};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResourceAuthoringIntent {
    Create,
    Update {
        resource_id: ResourceId,
        expected_head_revision_id: RevisionId,
        base_bundle_digest: String,
        invocation_policy: InvocationPolicy,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthoringSaveRequestError {
    Inactive,
    InvalidName,
    NameWithoutAsciiLetterOrDigit,
    MissingDescription,
    Saving,
    Conflict,
}

impl From<SaveBlocked> for AuthoringSaveRequestError {
    fn from(blocked: SaveBlocked) -> Self {
        match blocked {
            SaveBlocked::Conflict => Self::Conflict,
            SaveBlocked::Saving => Self::Saving,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthoringSaveRequest {
    mutation: LibraryMutation,
    snapshot: ResourceEditSnapshot,
    kind: ResourceKind,
    draft_id: Option<DraftId>,
    session_generation: u64,
    draft_generation: u64,
    attempt_generation: u64,
}

struct AuthoringSaveContext {
    kind: ResourceKind,
    create_invocation_policy: InvocationPolicy,
    project_id: Option<String>,
    draft_id: Option<DraftId>,
    session_generation: u64,
    draft_generation: u64,
}

impl AuthoringSaveRequest {
    #[must_use]
    pub const fn mutation(&self) -> &LibraryMutation {
        &self.mutation
    }

    #[must_use]
    pub const fn draft_id(&self) -> Option<&DraftId> {
        self.draft_id.as_ref()
    }
}

/// The model picks a Skill it may invoke by its description, so that one needs one.
fn lacks_description(
    kind: ResourceKind,
    snapshot: &ResourceEditSnapshot,
    policy: InvocationPolicy,
) -> bool {
    kind == ResourceKind::Skill
        && policy.allow_model_invocation
        && snapshot.description().trim().is_empty()
}

impl ResourceAuthoringIntent {
    fn save_request(
        &self,
        snapshot: &ResourceEditSnapshot,
        context: AuthoringSaveContext,
    ) -> Result<AuthoringSaveRequest, AuthoringSaveRequestError> {
        if ResourceName::for_authoring(snapshot.name()).is_err() {
            return Err(AuthoringSaveRequestError::InvalidName);
        }
        let invocation_policy = match self {
            Self::Create => {
                if !ResourceSlug::follows_name(snapshot.name()) {
                    return Err(AuthoringSaveRequestError::NameWithoutAsciiLetterOrDigit);
                }
                context.create_invocation_policy
            }
            Self::Update {
                invocation_policy, ..
            } => *invocation_policy,
        };
        if lacks_description(context.kind, snapshot, invocation_policy) {
            return Err(AuthoringSaveRequestError::MissingDescription);
        }
        let mutation = match self {
            Self::Create => LibraryMutation::CreateResource {
                input: CreateResourceInput {
                    name: snapshot.name().to_owned(),
                    description: snapshot.description().to_owned(),
                    kind: context.kind,
                    content: snapshot.content().to_owned(),
                    tags: snapshot.tags().to_vec(),
                    invocation_policy: context.create_invocation_policy,
                },
                project_id: context.project_id,
                idempotency_key: None,
            },
            Self::Update {
                resource_id,
                expected_head_revision_id,
                invocation_policy,
                ..
            } => LibraryMutation::UpdateResource {
                input: UpdateResourceInput {
                    id: resource_id.clone(),
                    name: snapshot.name().to_owned(),
                    description: snapshot.description().to_owned(),
                    content: snapshot.content().to_owned(),
                    tags: snapshot.tags().to_vec(),
                    invocation_policy: *invocation_policy,
                },
                precondition: Precondition::Head(expected_head_revision_id.clone()),
            },
        };
        Ok(AuthoringSaveRequest {
            mutation,
            snapshot: snapshot.clone(),
            kind: context.kind,
            draft_id: context.draft_id,
            session_generation: context.session_generation,
            draft_generation: context.draft_generation,
            attempt_generation: 0,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthoringCommittedHead {
    pub resource_id: ResourceId,
    pub head_revision_id: RevisionId,
    pub bundle_digest: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AuthoringSaveOutcome {
    Committed {
        resource_id: ResourceId,
        head: Option<AuthoringCommittedHead>,
    },
    Failed {
        message: String,
    },
    Conflict {
        message: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthoringSaveCompletion {
    Stale,
    Committed { has_newer_edits: bool },
    Failed,
    Conflict,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AuthoringEditIdentity {
    pub session_generation: u64,
    pub draft_generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthoringUpdateIdentity {
    pub resource_id: String,
    pub expected_head_revision_id: RevisionId,
    pub base_bundle_digest: String,
    pub draft_id: Option<DraftId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthoringRecoveryRequest {
    pub resource_id: ResourceId,
    pub(crate) expected_head_revision_id: RevisionId,
    pub session_generation: u64,
    pub draft_generation: u64,
}

impl AuthoringRecoveryRequest {
    #[must_use]
    pub fn is_compatible(&self, draft: &domain::draft::ResourceDraft) -> bool {
        super::drafts::draft_is_compatible(
            draft,
            &self.resource_id,
            &self.expected_head_revision_id,
        )
    }
}

#[derive(Clone, Debug)]
struct ActiveAuthoringSession {
    intent: ResourceAuthoringIntent,
    save: SaveAdmission<(ResourceKind, ResourceEditSnapshot), AuthoringSaveRequest>,
    draft_generation: u64,
    draft_id: Option<DraftId>,
}

impl ActiveAuthoringSession {
    fn matches_latest_edit(&self, request: &AuthoringSaveRequest) -> bool {
        let (kind, snapshot) = self.save.current();
        *kind == request.kind
            && *snapshot == request.snapshot
            && self.draft_generation == request.draft_generation
    }

    fn advance_draft_generation(&mut self) -> Result<(), &'static str> {
        let draft_generation = DraftGeneration::try_new(self.draft_generation)
            .and_then(DraftGeneration::checked_next)
            .map_err(|_| {
                "Draft saving reached its generation limit. Save the Resource or restart Kitling."
            })?;
        self.draft_generation = draft_generation.value();
        self.save.clear_error();
        Ok(())
    }
}

#[derive(Default)]
pub struct ResourceAuthoringSession {
    session_generation: u64,
    active: Option<ActiveAuthoringSession>,
}

impl ResourceAuthoringSession {
    pub fn begin(
        &mut self,
        intent: ResourceAuthoringIntent,
        kind: ResourceKind,
        snapshot: ResourceEditSnapshot,
    ) -> Result<u64, &'static str> {
        let Some(session_generation) = self.session_generation.checked_add(1) else {
            return Err("The editor reached its session limit. Restart Kitling and try again.");
        };
        self.session_generation = session_generation;
        self.active = Some(ActiveAuthoringSession {
            intent,
            save: SaveAdmission::new((kind, snapshot)),
            draft_generation: 0,
            draft_id: None,
        });
        Ok(session_generation)
    }

    pub fn clear(&mut self) {
        self.session_generation = self.session_generation.saturating_add(1);
        self.active = None;
    }

    #[must_use]
    pub fn intent(&self) -> Option<&ResourceAuthoringIntent> {
        self.active.as_ref().map(|active| &active.intent)
    }

    #[must_use]
    pub fn kind(&self) -> Option<ResourceKind> {
        self.active.as_ref().map(|active| active.save.current().0)
    }

    #[must_use]
    pub const fn session_generation(&self) -> u64 {
        self.session_generation
    }

    #[must_use]
    pub fn draft_generation(&self) -> u64 {
        self.active
            .as_ref()
            .map_or(0, |active| active.draft_generation)
    }

    #[must_use]
    pub fn draft_id(&self) -> Option<&DraftId> {
        self.active
            .as_ref()
            .and_then(|active| active.draft_id.as_ref())
    }

    #[must_use]
    pub const fn is_saving(&self) -> bool {
        match self.active.as_ref() {
            Some(active) => active.save.is_saving(),
            None => false,
        }
    }

    #[must_use]
    pub fn is_conflicted(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.save.is_conflicted())
    }

    pub fn set_draft_id(&mut self, draft_id: DraftId) {
        if let Some(active) = self.active.as_mut() {
            active.draft_id = Some(draft_id);
        }
    }

    pub fn edit(
        &mut self,
        kind: ResourceKind,
        snapshot: ResourceEditSnapshot,
    ) -> Result<AuthoringEditIdentity, &'static str> {
        let Some(active) = self.active.as_mut() else {
            return Err("The Resource editor is not active.");
        };
        let (current_kind, current_snapshot) = active.save.current();
        if *current_kind != kind || *current_snapshot != snapshot {
            active.advance_draft_generation()?;
            *active.save.current_mut() = (kind, snapshot);
        }
        Ok(AuthoringEditIdentity {
            session_generation: self.session_generation,
            draft_generation: active.draft_generation,
        })
    }

    /// Allocates only when the value changed, leaving the other fields shared.
    pub fn edit_field(
        &mut self,
        field: DraftField,
        value: &str,
    ) -> Result<AuthoringEditIdentity, &'static str> {
        let Some(active) = self.active.as_mut() else {
            return Err("The Resource editor is not active.");
        };
        let (_, snapshot) = active.save.current();
        let tags = (field == DraftField::Tags).then(|| super::parse_tags(value));
        let changed = match field {
            DraftField::Name => *snapshot.name != *value,
            DraftField::Description => *snapshot.description != *value,
            DraftField::Content => *snapshot.content != *value,
            DraftField::Tags => tags.as_deref() != Some(&*snapshot.tags),
        };
        if changed {
            active.advance_draft_generation()?;
            let (_, snapshot) = active.save.current_mut();
            match field {
                DraftField::Name => snapshot.name = Arc::from(value),
                DraftField::Description => snapshot.description = Arc::from(value),
                DraftField::Content => snapshot.content = Arc::from(value),
                DraftField::Tags => snapshot.tags = Arc::from(tags.unwrap_or_default()),
            }
        }
        Ok(AuthoringEditIdentity {
            session_generation: self.session_generation,
            draft_generation: active.draft_generation,
        })
    }

    #[must_use]
    pub fn current(&self) -> Option<(ResourceKind, &ResourceEditSnapshot)> {
        self.active.as_ref().map(|active| {
            let (kind, snapshot) = active.save.current();
            (*kind, snapshot)
        })
    }

    pub fn restore_draft(
        &mut self,
        kind: ResourceKind,
        snapshot: ResourceEditSnapshot,
        draft_id: DraftId,
        draft_generation: u64,
    ) {
        if let Some(active) = self.active.as_mut() {
            active.save.restore((kind, snapshot));
            active.draft_id = Some(draft_id);
            active.draft_generation = draft_generation;
        }
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.save.is_dirty())
    }

    /// The kind doesn't count: only a new Resource's can change, and choosing one types nothing.
    #[must_use]
    pub fn would_be_dirty_inputs<T: PartialEq<str> + ?Sized>(
        &self,
        name: &T,
        description: &T,
        tags: &str,
        content: &T,
    ) -> bool {
        self.active.as_ref().is_some_and(|active| {
            let (_, base_snapshot) = active.save.base();
            !base_snapshot.matches_inputs(name, description, tags, content)
        })
    }

    #[must_use]
    pub fn accepts_generation(&self, session_generation: u64, draft_generation: u64) -> bool {
        self.active.as_ref().is_some_and(|active| {
            self.session_generation == session_generation
                && active.draft_generation == draft_generation
        })
    }

    #[must_use]
    pub fn update_identity(&self) -> Option<AuthoringUpdateIdentity> {
        let active = self.active.as_ref()?;
        let ResourceAuthoringIntent::Update {
            resource_id,
            expected_head_revision_id,
            base_bundle_digest,
            ..
        } = &active.intent
        else {
            return None;
        };
        Some(AuthoringUpdateIdentity {
            resource_id: resource_id.to_string(),
            expected_head_revision_id: expected_head_revision_id.clone(),
            base_bundle_digest: base_bundle_digest.clone(),
            draft_id: active.draft_id.clone(),
        })
    }

    #[must_use]
    pub fn recovery_request(&self, resource_id: &ResourceId) -> Option<AuthoringRecoveryRequest> {
        let identity = self.update_identity()?;
        if identity.resource_id != resource_id.as_str() || self.is_saving() {
            return None;
        }
        Some(AuthoringRecoveryRequest {
            resource_id: resource_id.clone(),
            expected_head_revision_id: identity.expected_head_revision_id,
            session_generation: self.session_generation,
            draft_generation: self.draft_generation(),
        })
    }

    #[must_use]
    pub fn accepts_recovery(&self, request: &AuthoringRecoveryRequest) -> bool {
        !self.is_saving()
            && self.accepts_generation(request.session_generation, request.draft_generation)
            && self.update_identity().is_some_and(|identity| {
                identity.resource_id == request.resource_id.as_str()
                    && identity.expected_head_revision_id == request.expected_head_revision_id
            })
    }

    /// Whether a save would be refused for its description, whatever else is wrong with it.
    #[must_use]
    pub fn lacks_description(&self, create_invocation_policy: InvocationPolicy) -> bool {
        let (Some(active), Some((kind, snapshot))) = (&self.active, self.current()) else {
            return false;
        };
        let policy = match &active.intent {
            ResourceAuthoringIntent::Create => create_invocation_policy,
            ResourceAuthoringIntent::Update {
                invocation_policy, ..
            } => *invocation_policy,
        };
        lacks_description(kind, snapshot, policy)
    }

    pub fn begin_save(
        &mut self,
        create_invocation_policy: InvocationPolicy,
        project_id: Option<String>,
    ) -> Result<AuthoringSaveRequest, AuthoringSaveRequestError> {
        let session_generation = self.session_generation;
        let Some(ActiveAuthoringSession {
            intent,
            save,
            draft_generation,
            draft_id,
        }) = self.active.as_mut()
        else {
            return Err(AuthoringSaveRequestError::Inactive);
        };
        save.begin(|(kind, snapshot), attempt_generation| {
            intent
                .save_request(
                    snapshot,
                    AuthoringSaveContext {
                        kind: *kind,
                        create_invocation_policy,
                        project_id,
                        draft_id: draft_id.clone(),
                        session_generation,
                        draft_generation: *draft_generation,
                    },
                )
                .map(|mut request| {
                    request.attempt_generation = attempt_generation;
                    request
                })
        })
    }

    /// Another writer saved `resource_id` since this edit began: a save is refused from here on,
    /// as one that found out itself is. A save in flight answers for itself.
    pub fn replaced_elsewhere(&mut self, resource_id: &ResourceId) {
        if let Some(active) = self.active.as_mut()
            && matches!(&active.intent, ResourceAuthoringIntent::Update { resource_id: id, .. } if id == resource_id)
            && !active.save.is_saving()
        {
            active.save.abandon_for_conflict();
        }
    }

    /// Ends a conflict with `detail`, the Resource as it is now, by keeping the edit: the next
    /// save replaces that version. `false` when this editor has no conflict on that Resource.
    pub fn keep_edit_over(&mut self, detail: &engine::read_models::ResourceDetail) -> bool {
        let Some(active) = self
            .active
            .as_mut()
            .filter(|active| active.save.is_conflicted())
        else {
            return false;
        };
        let ResourceAuthoringIntent::Update {
            resource_id,
            expected_head_revision_id,
            base_bundle_digest,
            ..
        } = &mut active.intent
        else {
            return false;
        };
        let resource = &detail.resource;
        if *resource_id != resource.id {
            return false;
        }
        *expected_head_revision_id = detail.head_revision_id.clone();
        *base_bundle_digest = resource.bundle_digest.to_string();
        let snapshot = ResourceEditSnapshot::new(
            resource.name.clone(),
            resource.description.clone(),
            resource.tags.clone(),
            domain::skill_frontmatter::editable_entrypoint(resource),
        )
        .with_invocation_policy(active.save.base().1.invocation_policy());
        active.save.rebase((resource.kind, snapshot));
        true
    }

    #[must_use]
    pub fn accepts_save_completion(&self, request: &AuthoringSaveRequest) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.save.accepts_completion(request))
    }

    #[must_use]
    pub fn save_matches_latest_edit(&self, request: &AuthoringSaveRequest) -> bool {
        self.active.as_ref().is_some_and(|active| {
            active.save.accepts_completion(request) && active.matches_latest_edit(request)
        })
    }

    pub fn complete_save(
        &mut self,
        request: AuthoringSaveRequest,
        outcome: AuthoringSaveOutcome,
    ) -> AuthoringSaveCompletion {
        let Some(active) = self.active.as_mut() else {
            return AuthoringSaveCompletion::Stale;
        };
        if !active.save.finish(&request) {
            return AuthoringSaveCompletion::Stale;
        }
        match outcome {
            AuthoringSaveOutcome::Committed { resource_id, head } => {
                if let ResourceAuthoringIntent::Update {
                    resource_id: active_resource_id,
                    expected_head_revision_id,
                    base_bundle_digest,
                    ..
                } = &mut active.intent
                {
                    let Some(head) = head else {
                        active.save.fail();
                        return AuthoringSaveCompletion::Failed;
                    };
                    if active_resource_id != resource_id.as_str() || head.resource_id != resource_id
                    {
                        active.save.fail();
                        return AuthoringSaveCompletion::Failed;
                    }
                    *expected_head_revision_id = head.head_revision_id;
                    *base_bundle_digest = head.bundle_digest;
                }
                let has_newer_edits = !active.matches_latest_edit(&request);
                active.save.commit((request.kind, request.snapshot));
                AuthoringSaveCompletion::Committed { has_newer_edits }
            }
            AuthoringSaveOutcome::Failed { .. } => {
                active.save.fail();
                AuthoringSaveCompletion::Failed
            }
            AuthoringSaveOutcome::Conflict { .. } => {
                active.save.fail_with_conflict();
                AuthoringSaveCompletion::Conflict
            }
        }
    }
}

#[cfg(test)]
#[path = "authoring_tests.rs"]
mod tests;
