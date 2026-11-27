pub fn parse_tags(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

use std::sync::Arc;

use domain::{
    draft::ResourceDraft,
    identifiers::{ResourceId, ResourceName, RevisionId, TagSet},
    resource::InvocationPolicy,
};

pub mod authoring;
pub mod drafts;

use crate::save_admission::{SaveAdmission, SaveBlocked};

/// The canonical editable fields shared by manual and in-context Resource authoring.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceEditSnapshot {
    name: Arc<str>,
    description: Arc<str>,
    tags: Arc<[String]>,
    content: Arc<str>,
    invocation_policy: InvocationPolicy,
}

impl ResourceEditSnapshot {
    /// Creates an editable Resource snapshot without applying canonical validation.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        tags: Vec<String>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            name: Arc::from(name.into()),
            description: Arc::from(description.into()),
            tags: Arc::from(tags.into_boxed_slice()),
            content: Arc::from(content.into()),
            invocation_policy: InvocationPolicy::default(),
        }
    }

    #[must_use]
    pub const fn with_invocation_policy(mut self, invocation_policy: InvocationPolicy) -> Self {
        self.invocation_policy = invocation_policy;
        self
    }

    /// Returns the current name text.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the current description text.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Returns the current tags.
    #[must_use]
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Returns the current Markdown source.
    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }

    #[must_use]
    pub const fn invocation_policy(&self) -> InvocationPolicy {
        self.invocation_policy
    }

    /// Whether this snapshot equals the one [`Self::new`] builds from these input texts, with
    /// `tags` parsed as [`parse_tags`] does, compared without copying the texts. The texts may be
    /// any type comparable with `str`, such as an input's rope.
    #[must_use]
    pub fn matches_inputs<T: PartialEq<str> + ?Sized>(
        &self,
        name: &T,
        description: &T,
        tags: &str,
        content: &T,
    ) -> bool {
        name == &*self.name
            && description == &*self.description
            && content == &*self.content
            && self.invocation_policy == InvocationPolicy::default()
            && self
                .tags
                .iter()
                .map(String::as_str)
                .eq(tags.split(',').map(str::trim).filter(|tag| !tag.is_empty()))
    }

    #[must_use]
    pub fn from_draft(draft: &ResourceDraft, current_policy: InvocationPolicy) -> Self {
        Self::new(
            draft.name().to_owned(),
            draft.description().to_owned(),
            draft.tags().to_vec(),
            draft.content().to_owned(),
        )
        .with_invocation_policy(draft.invocation_policy().unwrap_or(current_policy))
    }

    /// Whether this snapshot can be submitted to the canonical save lane; an inexpensive check.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        ResourceName::for_authoring(&self.name).is_ok()
            && self.description.len() <= ResourceDraft::MAX_DESCRIPTION_BYTES
            && !self.description.contains('\0')
            && self.content.len() <= ResourceDraft::MAX_CONTENT_BYTES
            && !self.content.contains('\0')
            && TagSet::try_new(self.tags.to_vec()).is_ok()
    }
}

/// One editable field of a draft.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DraftField {
    Name,
    Description,
    Tags,
    Content,
}

/// The externally visible save state for the active Resource.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceEditStatus {
    Clean,
    Dirty,
    Invalid,
    Saving,
    Error,
    Conflict,
}

/// A canonical save request admitted by [`ResourceEditSession::begin_save`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SaveRequest {
    resource_id: ResourceId,
    expected_head_revision_id: RevisionId,
    snapshot: ResourceEditSnapshot,
    edit_generation: u64,
    attempt_generation: u64,
    session_id: uuid::Uuid,
}

impl SaveRequest {
    /// Returns the Resource identity this request belongs to.
    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    /// Returns the optimistic-concurrency head captured for this request.
    #[must_use]
    pub const fn expected_head_revision_id(&self) -> &RevisionId {
        &self.expected_head_revision_id
    }

    /// Returns the immutable snapshot submitted by this request.
    #[must_use]
    pub const fn snapshot(&self) -> &ResourceEditSnapshot {
        &self.snapshot
    }
}

/// The result reported by the canonical mutation lane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaveOutcome {
    Committed {
        head_revision_id: RevisionId,
        bundle_digest: String,
        updated_at: String,
    },
    Failed {
        message: String,
    },
    /// The Resource head moved underneath the save; the edit needs conflict review.
    Conflict {
        message: String,
    },
}

/// Admission result for a completion routed back to the active edit session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SaveCompletionAdmission {
    Stale,
    Committed { follow_up: Option<SaveRequest> },
    Failed,
}

/// A verified authoritative update received from a watcher or refresh.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthoritativeResourceUpdate {
    resource_id: ResourceId,
    head_revision_id: RevisionId,
    snapshot: ResourceEditSnapshot,
}

impl AuthoritativeResourceUpdate {
    /// Creates an authoritative update for one Resource.
    #[must_use]
    pub const fn new(
        resource_id: ResourceId,
        head_revision_id: RevisionId,
        snapshot: ResourceEditSnapshot,
    ) -> Self {
        Self {
            resource_id,
            head_revision_id,
            snapshot,
        }
    }
}

/// Admission result for an authoritative refresh.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthoritativeUpdateAdmission {
    Ignored,
    Applied,
    Conflict,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceEditRecoveryRequest {
    resource_id: ResourceId,
    expected_head: RevisionId,
    session_id: uuid::Uuid,
    edit_generation: u64,
}

impl ResourceEditRecoveryRequest {
    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    #[must_use]
    pub fn is_compatible(&self, draft: &ResourceDraft) -> bool {
        drafts::draft_is_compatible(draft, &self.resource_id, &self.expected_head)
    }
}

/// GPUI-free application state for one Resource's editable snapshot and save admission.
pub struct ResourceEditSession {
    resource_id: ResourceId,
    base_revision_id: RevisionId,
    edit_generation: u64,
    session_id: uuid::Uuid,
    save: SaveAdmission<ResourceEditSnapshot, SaveRequest>,
}

impl ResourceEditSession {
    /// Starts an edit session from a verified Resource head.
    #[must_use]
    pub fn new(
        resource_id: ResourceId,
        base_revision_id: RevisionId,
        snapshot: ResourceEditSnapshot,
    ) -> Self {
        Self {
            resource_id,
            base_revision_id,
            edit_generation: 0,
            session_id: uuid::Uuid::new_v4(),
            save: SaveAdmission::new(snapshot),
        }
    }

    /// Returns the active Resource identity.
    #[must_use]
    pub const fn resource_id(&self) -> &ResourceId {
        &self.resource_id
    }

    /// Returns the current edit snapshot, including fields that are not shown by the inspector.
    #[must_use]
    pub const fn current_snapshot(&self) -> &ResourceEditSnapshot {
        self.save.current()
    }

    /// Returns the generation of the active Resource selection.
    #[must_use]
    pub const fn session_id(&self) -> uuid::Uuid {
        self.session_id
    }

    /// Returns the generation of the latest local edit.
    #[must_use]
    pub const fn edit_generation(&self) -> u64 {
        self.edit_generation
    }

    /// Returns whether a delayed operation still belongs to this session and edit.
    #[must_use]
    pub fn accepts_generation(
        &self,
        resource_id: &ResourceId,
        session_id: uuid::Uuid,
        edit_generation: u64,
    ) -> bool {
        &self.resource_id == resource_id
            && self.session_id == session_id
            && self.edit_generation == edit_generation
    }

    #[must_use]
    pub fn recovery_request(&self) -> Option<ResourceEditRecoveryRequest> {
        (self.status() == ResourceEditStatus::Clean).then(|| ResourceEditRecoveryRequest {
            resource_id: self.resource_id.clone(),
            expected_head: self.base_revision_id.clone(),
            session_id: self.session_id,
            edit_generation: self.edit_generation,
        })
    }

    #[must_use]
    pub fn accepts_recovery(&self, request: &ResourceEditRecoveryRequest) -> bool {
        self.accepts_generation(
            &request.resource_id,
            request.session_id,
            request.edit_generation,
        ) && self.base_revision_id == request.expected_head
            && self.status() == ResourceEditStatus::Clean
    }

    pub fn restore_recovery(
        &mut self,
        request: &ResourceEditRecoveryRequest,
        draft: &ResourceDraft,
    ) -> Option<ResourceEditSnapshot> {
        if !self.accepts_recovery(request) || draft.resource_id() != self.resource_id {
            return None;
        }
        let snapshot =
            ResourceEditSnapshot::from_draft(draft, self.current_snapshot().invocation_policy());
        self.edit(snapshot.clone());
        self.edit_generation = self.edit_generation.max(draft.generation().value());
        // Recovery is only accepted while Clean, so nothing is in flight or conflicted yet.
        if !request.is_compatible(draft) {
            self.save.abandon_for_conflict();
        }
        Some(snapshot)
    }

    /// Whether a save is in flight.
    #[must_use]
    pub const fn is_saving(&self) -> bool {
        self.save.is_saving()
    }

    /// The edit empties instructions that had text: saving it would leave a Resource that says
    /// nothing, so it waits for text, and a commit on leaving keeps it as a recovery draft.
    #[must_use]
    pub fn empties_content(&self) -> bool {
        self.current_snapshot().content().trim().is_empty()
            && !self.base_snapshot().content().trim().is_empty()
    }

    /// Computes the user-facing state from the reducer's admission fields. The save lane comes
    /// first: a newer edit that is not valid yet never hides a save in flight, which closing and
    /// quitting wait for.
    #[must_use]
    pub fn status(&self) -> ResourceEditStatus {
        if self.save.is_conflicted() {
            return ResourceEditStatus::Conflict;
        }
        if self.save.is_saving() {
            return ResourceEditStatus::Saving;
        }
        if self.save.has_failed() {
            return ResourceEditStatus::Error;
        }
        if !self.save.current().is_valid() {
            return ResourceEditStatus::Invalid;
        }
        if self.save.is_dirty() {
            ResourceEditStatus::Dirty
        } else {
            ResourceEditStatus::Clean
        }
    }

    /// Applies the newest local edit and coalesces it behind any in-flight save.
    pub fn edit(&mut self, snapshot: ResourceEditSnapshot) {
        if *self.save.current() != snapshot {
            *self.save.current_mut() = snapshot;
            self.record_current_edit();
        }
    }

    /// Records that the current snapshot changed in place. While a save is in flight the edit
    /// waits behind it as the current snapshot, saved by the completion's follow-up.
    fn record_current_edit(&mut self) {
        self.edit_generation = self.edit_generation.saturating_add(1);
        self.save.clear_error();
    }

    /// Replaces one text field in place when it changed, allocating only the new field value.
    fn edit_text_field(
        &mut self,
        field: fn(&mut ResourceEditSnapshot) -> &mut Arc<str>,
        value: &str,
    ) {
        let current = field(self.save.current_mut());
        if **current != *value {
            *current = Arc::from(value);
            self.record_current_edit();
        }
    }

    /// Edits the name straight from the input text, without an intermediate `String`.
    pub fn edit_name_str(&mut self, value: &str) {
        self.edit_text_field(|snapshot| &mut snapshot.name, value);
    }

    /// Edits the description straight from the input text, without an intermediate `String`.
    pub fn edit_description_str(&mut self, value: &str) {
        self.edit_text_field(|snapshot| &mut snapshot.description, value);
    }

    /// Edits the content straight from the input text, without an intermediate `String`.
    pub fn edit_content_str(&mut self, value: &str) {
        self.edit_text_field(|snapshot| &mut snapshot.content, value);
    }

    /// Returns the last committed (or opened) snapshot: the current version's fields.
    #[must_use]
    pub const fn base_snapshot(&self) -> &ResourceEditSnapshot {
        self.save.base()
    }

    /// Gives up the name edit: the name returns to the current version's. Returns that name.
    pub fn revert_name(&mut self) -> Arc<str> {
        let name = self.save.base().name.clone();
        self.edit_name_str(&name);
        name
    }

    /// Gives up the description edit: it returns to the current version's. Returns it.
    pub fn revert_description(&mut self) -> Arc<str> {
        let description = self.save.base().description.clone();
        self.edit_description_str(&description);
        description
    }

    /// Gives every edit up: the fields return to the current version's. Returns that snapshot.
    pub fn discard_edits(&mut self) -> ResourceEditSnapshot {
        let base = self.save.base().clone();
        self.edit(base.clone());
        base
    }

    /// Whether this session admitted `request`. A save begun by an earlier session, even of the
    /// same Resource, is not this session's to complete.
    #[must_use]
    pub fn owns(&self, request: &SaveRequest) -> bool {
        self.resource_id == request.resource_id && self.session_id == request.session_id
    }

    pub fn edit_model_invocation(&mut self, enabled: bool) {
        let policy = &mut self.save.current_mut().invocation_policy;
        if policy.allow_model_invocation != enabled {
            policy.allow_model_invocation = enabled;
            self.record_current_edit();
        }
    }

    /// Admits one canonical save when the current snapshot is valid and no save is in flight.
    #[must_use]
    pub fn begin_save(&mut self) -> Option<SaveRequest> {
        if !self.save.current().is_valid() || !self.save.is_dirty() {
            return None;
        }
        let Self {
            resource_id,
            base_revision_id,
            edit_generation,
            session_id,
            save,
            ..
        } = self;
        let request = save
            .begin(|snapshot, attempt_generation| {
                Ok::<_, SaveBlocked>(SaveRequest {
                    resource_id: resource_id.clone(),
                    expected_head_revision_id: base_revision_id.clone(),
                    snapshot: snapshot.clone(),
                    edit_generation: *edit_generation,
                    attempt_generation,
                    session_id: *session_id,
                })
            })
            .ok()?;
        Some(request)
    }

    /// Admits a save completion only when it belongs to the active request.
    #[cfg(any(test, feature = "test-support"))]
    pub fn complete_save(
        &mut self,
        request: SaveRequest,
        outcome: SaveOutcome,
    ) -> SaveCompletionAdmission {
        self.complete_save_with_follow_up(request, outcome, true)
    }

    pub fn complete_save_with_follow_up(
        &mut self,
        request: SaveRequest,
        outcome: SaveOutcome,
        allow_follow_up: bool,
    ) -> SaveCompletionAdmission {
        if !self.save.finish(&request) {
            return SaveCompletionAdmission::Stale;
        }

        match outcome {
            SaveOutcome::Committed {
                head_revision_id,
                bundle_digest: _,
                updated_at: _,
            } => {
                self.base_revision_id = head_revision_id;
                self.save.commit(request.snapshot);
                if !allow_follow_up || !self.save.is_dirty() || !self.save.current().is_valid() {
                    SaveCompletionAdmission::Committed { follow_up: None }
                } else {
                    SaveCompletionAdmission::Committed {
                        follow_up: self.begin_save(),
                    }
                }
            }
            SaveOutcome::Failed { .. } => {
                self.save.fail();
                SaveCompletionAdmission::Failed
            }
            SaveOutcome::Conflict { .. } => {
                self.save.fail_with_conflict();
                SaveCompletionAdmission::Failed
            }
        }
    }

    /// Admits a verified external head without overwriting dirty local text.
    pub fn admit_authoritative_update(
        &mut self,
        update: AuthoritativeResourceUpdate,
    ) -> AuthoritativeUpdateAdmission {
        if update.resource_id != self.resource_id {
            return AuthoritativeUpdateAdmission::Ignored;
        }
        if update.head_revision_id == self.base_revision_id {
            return AuthoritativeUpdateAdmission::Ignored;
        }

        if self.save.is_saving()
            || self.save.is_dirty()
            || self.save.has_failed()
            || self.save.is_conflicted()
        {
            self.save.abandon_for_conflict();
            return AuthoritativeUpdateAdmission::Conflict;
        }

        self.base_revision_id = update.head_revision_id;
        self.save.reset_to(update.snapshot);
        self.session_id = uuid::Uuid::new_v4();
        self.edit_generation = 0;
        AuthoritativeUpdateAdmission::Applied
    }
}

#[cfg(test)]
#[path = "resource_edit_session_tests.rs"]
mod tests;
