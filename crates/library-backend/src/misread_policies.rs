//! Who may run a Resource, where an earlier Kitling misread what its files say
//! (`disable-model-invocation: true # deploys` was stored as "the model may run it"). A pass
//! that runs once per Library reads those files again.

use domain::{
    harness::HarnessId,
    identifiers::RevisionId,
    resource::{InvocationPolicy, InvocationSetting, Resource, ResourceKind, ResourceOrigin},
    revision::RevisionOrigin,
};
use engine::read_models::RevisionFileContent;
use harnesses::discovery::candidate_metadata::stated_invocation_policy;
use storage::{LibraryError, authoring::ResourceAuthoring, library_store::LibraryStore};

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};

struct Correction {
    head: RevisionId,
    policy: InvocationPolicy,
    origin: RevisionOrigin,
}

/// The harnesses `resource`'s first version may have been read for.
fn read_for(resource: &Resource) -> Vec<HarnessId> {
    match resource.origin {
        ResourceOrigin::AdoptedFromHarness => resource
            .sources
            .iter()
            .map(|source| source.harness)
            .collect(),
        // An imported folder is read as Claude Code reads it.
        ResourceOrigin::ImportedFromFile => vec![HarnessId::ClaudeCode],
        ResourceOrigin::Created => Vec::new(),
    }
}

/// What `revision`'s files say, when every harness in `harnesses` reads them the same way.
fn stated(
    store: &LibraryStore,
    resource: &Resource,
    revision: &domain::revision::ResourceRevision,
    harnesses: &[HarnessId],
) -> Result<Option<InvocationPolicy>, LibraryError> {
    let files = store.revision_files(&revision.resource_id, revision.revision_id())?;
    let files = files
        .files
        .iter()
        .map(|file| {
            let content = match &file.content {
                RevisionFileContent::Text(text) => text.as_bytes(),
                RevisionFileContent::Binary(bytes) => bytes.as_slice(),
            };
            (file.relative_path.as_str(), content)
        })
        .collect::<Vec<_>>();
    let mut readings = harnesses.iter().map(|&harness| {
        stated_invocation_policy(
            resource.kind,
            resource.format,
            harness,
            &revision.entrypoint_path,
            files.iter().copied(),
        )
    });
    let first = readings.next().flatten();
    Ok(first.filter(|_| readings.all(|reading| reading == first)))
}

/// The policy `resource` should have had, when the one it has is Kitling's misreading.
///
/// Only a limit that was lost is put back. A Resource the model may not run already is left
/// alone: importing a single file stores that without reading the file's own settings.
///
/// Its first version came from files, so that version's policy is what Kitling read in them,
/// never a choice. A choice made since is a version with another policy, even one that was
/// changed back, and leaves the Resource alone. So do files that say something else today.
fn correction(
    store: &mut LibraryStore,
    resource: &Resource,
) -> Result<Option<Correction>, LibraryError> {
    let harnesses = read_for(resource);
    let current = resource.invocation_policy;
    if harnesses.is_empty()
        || !current.allow_model_invocation
        || !matches!(resource.kind, ResourceKind::Skill | ResourceKind::Command)
    {
        return Ok(None);
    }
    let revisions = store.resource_revisions(&resource.id, usize::MAX)?;
    let (Some(head), Some(first)) = (revisions.first(), revisions.last()) else {
        return Ok(None);
    };
    let Some(origin @ RevisionOrigin::AdoptedFromSource { .. }) = first.origin().cloned() else {
        return Ok(None);
    };
    if !first.parents.as_slice().is_empty()
        || !head.content_available
        || !first.content_available
        || revisions
            .iter()
            .any(|revision| revision.invocation_policy != current)
    {
        return Ok(None);
    }
    let Some(said) = stated(store, resource, head, &harnesses)? else {
        return Ok(None);
    };
    let policy = InvocationPolicy {
        allow_model_invocation: said.allow_model_invocation,
        user: if said.user == InvocationSetting::Deny {
            InvocationSetting::Deny
        } else {
            current.user
        },
    };
    if policy == current
        || (head.bundle_digest != first.bundle_digest
            && stated(store, resource, first, &harnesses)? != Some(said))
    {
        return Ok(None);
    }
    Ok(Some(Correction {
        head: head.revision_id().clone(),
        policy,
        origin,
    }))
}

impl SqliteLibraryBackend {
    /// A Resource that can't be read is skipped, and leaves the pass to run again.
    pub(super) fn correct_misread_policies(&self) -> Result<(), SqliteLibraryBackendError> {
        if self.with_index_store(|store| store.misread_policies_corrected())? {
            return Ok(());
        }
        let snapshot = self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        let mut complete = true;
        for resource in &snapshot.resources {
            if let Err(error) = self.correct_misread_policy(resource) {
                complete = false;
                tracing::warn!(
                    resource_id = %resource.id,
                    %error,
                    "could not read a Resource's run settings again"
                );
            }
        }
        if complete {
            self.with_index_store(|store| store.record_misread_policies_corrected())?;
        }
        Ok(())
    }

    fn correct_misread_policy(&self, resource: &Resource) -> Result<(), SqliteLibraryBackendError> {
        let Some(correction) = self.with_index_store(|store| correction(store, resource))? else {
            return Ok(());
        };
        ResourceAuthoring::default().correct_invocation_policy(
            &self.data_root,
            &resource.id,
            correction.policy,
            &correction.head,
            correction.origin,
        )?;
        Ok(())
    }
}
