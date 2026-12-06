//! Local recovery drafts shared by both Resource editors (the inline inspector and the editor
//! sheet).
//!
//! This covers the persistence state they show, how a write or cleanup settles it, and the rule that
//! decides whether a recovered draft still matches the Resource it was written for.

use domain::{
    draft::{ResourceDraft, ResourceDraftWriteOutcome},
    identifiers::{BundleDigest, DraftGeneration, DraftId, ResourceId, RevisionId},
    resource::ResourceKind,
};
use std::time::{SystemTime, UNIX_EPOCH};

use super::ResourceEditSnapshot;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum DraftPersistence {
    #[default]
    Clean,
    Dirty,
    Saving,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DraftOperation {
    Save,
    Clear,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DraftFailure {
    LibraryBusy(DraftOperation),
    NewerDraftSaved,
    Message(String),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DraftTracker {
    persistence: DraftPersistence,
    failure: Option<DraftFailure>,
}

impl DraftTracker {
    #[must_use]
    pub const fn persistence(&self) -> DraftPersistence {
        self.persistence
    }

    #[must_use]
    pub const fn failure(&self) -> Option<&DraftFailure> {
        self.failure.as_ref()
    }

    pub fn set(&mut self, persistence: DraftPersistence) {
        debug_assert_ne!(persistence, DraftPersistence::Error, "use `fail`");
        self.persistence = persistence;
        self.failure = None;
    }

    pub fn fail(&mut self, failure: DraftFailure) {
        self.persistence = DraftPersistence::Error;
        self.failure = Some(failure);
    }

    pub fn complete_write(
        &mut self,
        result: Result<ResourceDraftWriteOutcome, String>,
        generation: u64,
    ) {
        match result {
            Ok(
                ResourceDraftWriteOutcome::Persisted { generation: stored }
                | ResourceDraftWriteOutcome::AlreadyCurrent { generation: stored },
            ) if stored.value() == generation => self.set(DraftPersistence::Clean),
            Ok(_) => self.fail(DraftFailure::NewerDraftSaved),
            Err(message) => self.fail(DraftFailure::Message(message)),
        }
    }

    pub fn complete_cleanup(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => self.set(DraftPersistence::Clean),
            Err(message) => self.fail(DraftFailure::Message(message)),
        }
    }
}

/// A recovered draft is compatible only when it was written for `resource_id` at the head the
/// editor opened; anything else is an older draft the person reviews before saving.
#[must_use]
pub fn draft_is_compatible(
    draft: &ResourceDraft,
    resource_id: &ResourceId,
    expected_head: &RevisionId,
) -> bool {
    draft.resource_id() == resource_id && draft.base_revision_id() == Some(expected_head)
}

pub fn new_app_draft_id() -> Result<DraftId, domain::errors::ValidationError> {
    DraftId::try_new(format!(
        "{}{}",
        crate::supervisor::proposals::APP_DRAFT_ID_PREFIX,
        uuid::Uuid::new_v4().simple()
    ))
}

pub fn build_resource_draft(
    draft_id: DraftId,
    resource_id: ResourceId,
    base_revision_id: RevisionId,
    base_bundle_digest: String,
    kind: ResourceKind,
    snapshot: &ResourceEditSnapshot,
    draft_generation: u64,
) -> Result<ResourceDraft, domain::errors::ValidationError> {
    ResourceDraft::try_new(
        draft_id,
        resource_id,
        Some(base_revision_id),
        BundleDigest::try_new(base_bundle_digest)?,
        kind,
        snapshot.name().to_owned(),
        snapshot.description().to_owned(),
        snapshot.tags().to_vec(),
        snapshot.content().to_owned(),
        DraftGeneration::try_new(draft_generation)?,
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_millis())
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::identifiers::DraftGeneration;

    fn generation(value: u64) -> DraftGeneration {
        DraftGeneration::try_new(value)
            .unwrap_or_else(|error| panic!("generation should be valid: {error}"))
    }

    #[test]
    fn only_the_written_generation_settles_a_draft_write() {
        let mut drafts = DraftTracker::default();
        drafts.set(DraftPersistence::Saving);
        drafts.complete_write(
            Ok(ResourceDraftWriteOutcome::Persisted {
                generation: generation(3),
            }),
            3,
        );
        assert_eq!(drafts, DraftTracker::default());

        drafts.complete_write(
            Ok(ResourceDraftWriteOutcome::IgnoredStale {
                attempted_generation: generation(3),
                persisted_generation: generation(4),
            }),
            3,
        );
        assert_eq!(drafts.persistence(), DraftPersistence::Error);
        assert_eq!(drafts.failure(), Some(&DraftFailure::NewerDraftSaved));

        drafts.set(DraftPersistence::Dirty);
        assert_eq!(drafts.failure(), None, "a new state forgets the failure");
    }
}
