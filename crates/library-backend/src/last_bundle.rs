//! The last Resource bundle a plan read and verified: a delivery pass plans each of a
//! Resource's Targets in turn, and every plan needs the same bundle.

use domain::identifiers::{ResourceId, RevisionId};
use domain::resource::Resource;
use engine::canonical_bundle::CanonicalBundle;
use std::sync::{Arc, Mutex};
use storage::LibraryError;
use storage::library_store::LibraryStore;

struct LastBundle {
    head_revision_id: RevisionId,
    /// The Resource's indexed row as it was read, which a later read must match.
    metadata: Resource,
    resource: Resource,
    bundle: CanonicalBundle,
}

#[derive(Clone, Default)]
pub(crate) struct LastBundleCache(Arc<Mutex<Option<LastBundle>>>);

impl std::fmt::Debug for LastBundleCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("LastBundleCache")
    }
}

impl LastBundleCache {
    /// The Resource with its verified bundle and head. The bundle and head are read and
    /// verified again unless the last load was of the same head and the same indexed row: a
    /// revision id names its content, so the bytes verified then are the ones it names now.
    pub(crate) fn load(
        &self,
        store: &LibraryStore,
        resource_id: &ResourceId,
    ) -> Result<(Resource, CanonicalBundle, RevisionId), LibraryError> {
        let not_found =
            || LibraryError::Invalid(format!("resource {} was not found", resource_id.as_str()));
        let metadata = store
            .resource_metadata(resource_id.as_str())?
            .ok_or_else(not_found)?;
        let head = store.resource_head_id(resource_id.as_str())?;
        if let Ok(last) = self.0.lock()
            && let Some(last) = last.as_ref()
            && head.as_deref() == Some(last.head_revision_id.as_str())
            && last.metadata == metadata
        {
            return Ok((
                last.resource.clone(),
                last.bundle.clone(),
                last.head_revision_id.clone(),
            ));
        }
        self.load_verified(store, resource_id, metadata)
    }

    /// Reads and verifies the Resource's bundle and head now, whatever was cached, and keeps
    /// them for the plans that follow. A detail read opens through this, so every open checks
    /// the canonical files again and surfaces damage.
    pub(crate) fn load_verified(
        &self,
        store: &LibraryStore,
        resource_id: &ResourceId,
        metadata: Resource,
    ) -> Result<(Resource, CanonicalBundle, RevisionId), LibraryError> {
        let not_found =
            || LibraryError::Invalid(format!("resource {} was not found", resource_id.as_str()));
        let (resource, bundle) = store
            .resource_with_files(resource_id.as_str())?
            .ok_or_else(not_found)?;
        let head_revision_id = store
            .resource_head(resource_id)?
            .ok_or_else(|| {
                LibraryError::Invalid(format!(
                    "resource {} has no selected revision head",
                    resource_id.as_str()
                ))
            })?
            .revision_id;
        if let Ok(mut last) = self.0.lock() {
            *last = Some(LastBundle {
                head_revision_id: head_revision_id.clone(),
                metadata,
                resource: resource.clone(),
                bundle: bundle.clone(),
            });
        }
        Ok((resource, bundle, head_revision_id))
    }
}
