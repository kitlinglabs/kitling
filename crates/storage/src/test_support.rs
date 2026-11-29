//! Fixtures shared by the storage tests.

use crate::LibraryError;
use crate::library_store::LibraryStore;
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use domain::resource::{
    InvocationPolicy, NativeSourceRef, RepresentationFormat, Resource, ResourceKind, Scope,
    SourceStatus,
};
use domain::revision::{ResourceRevision, RevisionOrigin};
use std::path::Path;

/// Parses a test literal into a validated identifier, panicking on an invalid fixture.
///
/// # Panics
///
/// Panics when `value` is not a valid identifier.
pub fn test_id<T>(value: impl Into<String>) -> T
where
    T: TryFrom<String, Error = domain::errors::ValidationError>,
{
    T::try_from(value.into()).unwrap_or_else(|error| panic!("invalid test identifier: {error}"))
}

/// A default-shaped Skill creation input for tests: empty description, no tags.
#[must_use]
pub fn skill_input(name: &str, content: &str) -> domain::inputs::CreateResourceInput {
    domain::inputs::CreateResourceInput {
        name: name.to_owned(),
        description: String::new(),
        kind: ResourceKind::Skill,
        content: content.to_owned(),
        tags: Vec::new(),
        invocation_policy: InvocationPolicy::default(),
    }
}

/// Reads a Resource's current head from a test Library and pins it with the Resource's bundle.
///
/// # Errors
///
/// Returns a storage error when the test Library cannot be read.
pub fn test_store_precondition(
    data_root: &Path,
    resource: &Resource,
) -> Result<domain::lineage::Precondition, LibraryError> {
    let head = LibraryStore::open(data_root)?
        .resource_head(&resource.id)?
        .ok_or_else(|| LibraryError::Invalid("test Resource has no head".into()))?;
    Ok(domain::lineage::Precondition::HeadAndBundle {
        head: head.revision_id,
        bundle_digest: resource.bundle_digest.clone(),
    })
}

/// Reads the revision id at a test Resource's head.
pub(crate) fn head_revision_id(root: &Path, resource_id: &str) -> Result<RevisionId, LibraryError> {
    LibraryStore::open(root)?
        .resource_head(
            &ResourceId::try_new(resource_id.to_owned())
                .map_err(|error| LibraryError::Validation(Box::new(error)))?,
        )?
        .map(|head| head.revision_id)
        .ok_or_else(|| LibraryError::Invalid("test Resource has no revision head".into()))
}

/// Reads the revision at a test Resource's head.
///
/// # Errors
///
/// Returns a storage error when the test Library cannot be read.
pub fn head_revision(root: &Path, resource_id: &str) -> Result<ResourceRevision, LibraryError> {
    LibraryStore::open(root)?.resource_revision(&head_revision_id(root, resource_id)?)
}

/// Reads the origins of a test Resource's revisions, newest first.
///
/// # Errors
///
/// Returns a storage error when the test Library cannot be read.
pub fn revision_origins(
    root: &Path,
    resource_id: &str,
) -> Result<Vec<Option<RevisionOrigin>>, LibraryError> {
    Ok(LibraryStore::open(root)?
        .resource_revisions(resource_id, 64)?
        .iter()
        .map(|revision| revision.origin().cloned())
        .collect())
}

/// A user-scope Agent Skill source whose logical and real paths are both `path`.
#[must_use]
pub fn source_ref(id: &str, harness: HarnessId, path: &str) -> NativeSourceRef {
    NativeSourceRef {
        id: id.to_owned(),
        harness,
        scope: Scope::User,
        project_id: None,
        logical_path: path.to_owned(),
        real_path: path.to_owned(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: String::new(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    }
}

/// Delivery rules under which nothing asks for permissions, so storage's own tests need no
/// Harness specs; tests of the approval rules themselves live with the Library backend.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPermissionRules;

impl engine::ports::DeliveryRules for NoPermissionRules {
    fn needs_approvals(&self, _: &Resource) -> bool {
        false
    }

    fn approvable(
        &self,
        _: ResourceKind,
        _: &str,
        _: &mut dyn Iterator<Item = engine::ports::BundleFileRef<'_>>,
    ) -> Vec<engine::install_preview::InstallDecision> {
        Vec::new()
    }

    fn approvable_files(
        &self,
        _: &Resource,
        _: &engine::canonical_bundle::CanonicalBundle,
    ) -> Vec<engine::install_preview::InstallDecision> {
        Vec::new()
    }

    fn delivery_bundle(
        &self,
        resource: &Resource,
        bundle: &engine::canonical_bundle::CanonicalBundle,
        _: &domain::trust::ApprovedFiles,
    ) -> Result<engine::target_application::DeliveryBundle, String> {
        Ok(engine::target_application::DeliveryBundle {
            resource: resource.clone(),
            bundle: bundle.clone(),
            without_permissions: false,
        })
    }

    fn capability_fields(&self, _: ResourceKind, _: &str) -> Vec<&'static str> {
        Vec::new()
    }

    fn display_name(&self, harness: HarnessId) -> &'static str {
        harness.wire_value()
    }
}

/// Every authority table, with the key its rows are listed in, for [`authority_fingerprint`].
const AUTHORITY_FINGERPRINT_TABLES: [(&str, &str); 6] = [
    ("projects", "id"),
    ("project_resources", "project_id, resource_id"),
    ("targets", "id"),
    ("installations", "id"),
    ("native_sources", "resource_id, id"),
    ("installation_history", "seq"),
];

/// A dump of every authority table in key order, for tests that assert a write left the
/// authority untouched: two fingerprints are equal exactly when every authority row is.
///
/// # Errors
///
/// Returns a `SQLite` error when a table cannot be read.
pub fn authority_fingerprint(connection: &rusqlite::Connection) -> rusqlite::Result<String> {
    use std::fmt::Write as _;

    let mut fingerprint = String::new();
    for (table, key) in AUTHORITY_FINGERPRINT_TABLES {
        let mut statement = connection.prepare(&format!("SELECT * FROM {table} ORDER BY {key}"))?;
        let columns = statement.column_count();
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            fingerprint.push_str(table);
            for column in 0..columns {
                // Writing to a `String` cannot fail.
                let _ = write!(fingerprint, "|{:?}", row.get_ref(column)?);
            }
            fingerprint.push('\n');
        }
    }
    Ok(fingerprint)
}

thread_local! {
    /// The Resources whose canonical files this thread verified, in order.
    static VERIFIED_BUNDLES: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Notes that this thread verified `resource_id`'s canonical files.
pub(crate) fn note_verified_bundle(resource_id: &str) {
    VERIFIED_BUNDLES.with_borrow_mut(|verified| verified.push(resource_id.to_owned()));
}

/// The Resources whose canonical files this thread verified since the last call, in order.
#[must_use]
pub fn take_verified_bundles() -> Vec<String> {
    VERIFIED_BUNDLES.with_borrow_mut(std::mem::take)
}
