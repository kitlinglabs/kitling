//! Importing a skill folder as a new Resource.
//!
//! The Library backend reads the files with the Harness folder reader; this builds the bundle the way adoption does
//! ([`super::adoption::adopted_bundle`]) and commits it through the canonical authoring journal,
//! but with no native source: the folder is copied, not tracked.

use super::adoption::{adopted_bundle, free_slug};
use super::bundle_transaction::commit;
use super::resources::apply_resource_transition;
use super::validation::{
    validate_description, validate_generated, validate_name, validate_resource_id,
};
use super::write_session::{hydrate_for_write, load_for_write};
use super::{
    AdoptedResourceFile, AuthoringError, BundleContent, Clock, IdGenerator, LibraryWriteSession,
    ResourceAuthoring,
};
use crate::library_store::RevisionOrigins;
use domain::{
    errors::{NotFoundError, ValidationError},
    identifiers::BundleDigest,
    library::LibrarySnapshot,
    resource::{
        InvocationPolicy, RepresentationFormat, Resource, ResourceFields, ResourceFile,
        ResourceKind, ResourceOrigin, ResourceTransition, slugify,
    },
    revision::RevisionOrigin,
};
use std::path::Path;

/// The slug a new Resource named `name` of `kind` takes in `snapshot`.
///
/// It is the name's own slug, or the first free `-2`, `-3`, … ([`free_slug`]). A folder import
/// uses exactly this, so the Install sheet's "Adds it as …" can't disagree with what it installs.
#[must_use]
pub fn import_slug(snapshot: &LibrarySnapshot, name: &str, kind: ResourceKind) -> Option<String> {
    free_slug(snapshot, slugify(name), kind)
        .ok()
        .map(|slug| slug.to_string())
}

/// A read skill folder to import.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImportedFolder {
    pub name: String,
    pub description: String,
    pub kind: ResourceKind,
    pub invocation_policy: InvocationPolicy,
    pub format: RepresentationFormat,
    pub entrypoint_path: String,
    pub files: Vec<AdoptedResourceFile>,
    /// The folder's name, recorded as the revision's origin.
    pub folder_name: String,
}

/// A folder checked against its review: the bundle it commits and the fields of the Resource it
/// becomes. Folder import and upstream install share it.
pub(super) struct CheckedFolder {
    pub(super) bundle: Vec<BundleContent>,
    pub(super) manifest: Vec<ResourceFile>,
    pub(super) bundle_digest: BundleDigest,
    pub(super) folder_name: String,
    name: String,
    description: String,
    kind: ResourceKind,
    invocation_policy: InvocationPolicy,
    format: RepresentationFormat,
    entrypoint_path: String,
    entrypoint_content: String,
}

impl ImportedFolder {
    /// Validates the folder and builds its bundle. `expected_digest` is the bundle digest the
    /// user reviewed; files that no longer match it are refused.
    ///
    /// # Errors
    ///
    /// Returns a validation error for an invalid bundle and a conflict when the files no longer
    /// match the review.
    pub(super) fn check(
        self,
        expected_digest: &BundleDigest,
    ) -> Result<CheckedFolder, AuthoringError> {
        let name = validate_name(&self.name)?;
        let description = validate_description(&self.description)?;
        let (bundle, manifest, entrypoint_content) =
            adopted_bundle(self.files, &self.entrypoint_path)?;
        let bundle_digest = BundleDigest::of_manifest(&manifest);
        if &bundle_digest != expected_digest {
            return Err(domain::errors::ConflictError::new(
                "Source changed. Nothing installed.",
                self.folder_name,
            )
            .into());
        }
        Ok(CheckedFolder {
            bundle,
            manifest,
            bundle_digest,
            folder_name: self.folder_name,
            name,
            description,
            kind: self.kind,
            invocation_policy: self.invocation_policy,
            format: self.format,
            entrypoint_path: self.entrypoint_path,
            entrypoint_content,
        })
    }
}

impl CheckedFolder {
    pub(super) const fn kind(&self) -> ResourceKind {
        self.kind
    }

    /// The transition that makes `resource` this folder: the folder's files, format, and
    /// entrypoint become its bundle, recorded as its newest revision, while its identity, name,
    /// and earlier revisions stay. Any Resource of this kind qualifies, whatever its format or
    /// entrypoint: delivery renders the new bundle for every harness.
    ///
    /// # Errors
    ///
    /// Returns a validation error for a Resource of another kind, or when the bundle is
    /// invalid.
    pub(super) fn replacing(
        &self,
        resource: &Resource,
        timestamp: String,
    ) -> Result<ResourceTransition, AuthoringError> {
        if resource.kind != self.kind {
            return Err(ValidationError::new(
                "a member replaces only a Resource of its kind",
                "replace",
            )
            .into());
        }
        Ok(resource.replace_bundle(
            self.format,
            self.entrypoint_path.clone(),
            self.entrypoint_content.clone(),
            self.bundle_digest.clone(),
            self.manifest.clone(),
            timestamp,
        )?)
    }

    /// The new Resource this folder becomes, under the first free slug of `snapshot` (a name
    /// already in use takes `name-2`).
    ///
    /// # Errors
    ///
    /// Returns a validation error when the Resource cannot be built.
    pub(super) fn new_resource(
        &self,
        snapshot: &LibrarySnapshot,
        resource_id: &str,
        timestamp: &str,
    ) -> Result<Resource, AuthoringError> {
        Ok(Resource::try_from_fields(ResourceFields {
            id: validate_resource_id(resource_id)?,
            name: self.name.clone(),
            slug: free_slug(snapshot, slugify(&self.name), self.kind)?,
            description: self.description.clone(),
            kind: self.kind,
            invocation_policy: self.invocation_policy,
            instruction: None,
            version: "1.0.0".to_owned(),
            author: "Imported".to_owned(),
            tags: vec!["imported".to_owned()],
            created_at: timestamp.to_owned(),
            updated_at: timestamp.to_owned(),
            origin: ResourceOrigin::ImportedFromFile,
            format: self.format,
            entrypoint_path: self.entrypoint_path.clone(),
            entrypoint_content: self.entrypoint_content.clone(),
            bundle_digest: self.bundle_digest.clone(),
            files: self.manifest.clone(),
            sources: Vec::new(),
        })?)
    }
}

impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    /// Imports one read folder as a new Resource. A name already in use takes the first free
    /// slug (`name-2`). `expected_digest` is the bundle digest the user reviewed; files that no
    /// longer match it are refused.
    ///
    /// # Errors
    ///
    /// Returns a validation error for an invalid bundle, a conflict when the files no longer
    /// match the review, and a lock, recovery, or persistence error otherwise.
    pub fn import_folder(
        &self,
        data_root: &Path,
        folder: ImportedFolder,
        expected_digest: &BundleDigest,
        project_id: Option<&str>,
    ) -> Result<Resource, AuthoringError> {
        let folder = folder.check(expected_digest)?;
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let mut snapshot = load_for_write(&mut session, true)?;
        let timestamp = validate_generated(&self.clock.now(), "clock")?;
        let resource = folder.new_resource(&snapshot, &self.ids.next_id(), &timestamp)?;
        // The Project must still be registered: an import into it never falls back to user
        // scope.
        if let Some(project_id) = project_id {
            snapshot
                .projects
                .iter_mut()
                .find(|project| project.id == project_id)
                .ok_or_else(|| {
                    NotFoundError::new(
                        "The selected Project is no longer registered",
                        "Project",
                        project_id.to_owned(),
                    )
                })?
                .assign_resource(resource.id.to_string());
        }
        snapshot.resources.insert(0, resource.clone());
        commit(
            &mut session,
            &snapshot,
            &resource.id,
            &folder.bundle,
            &RevisionOrigins::every(RevisionOrigin::AdoptedFromSource {
                path: folder.folder_name,
            }),
            &self.ids,
        )?;
        Ok(resource)
    }

    /// Replace yours: one read folder becomes the newest version of `resource_id`, the Library
    /// Resource whose name it has. Its files, format, and entrypoint are the folder's; its name,
    /// identity, sources, and earlier versions stay, so Undo can put the version before back.
    /// `expected_digest` is the bundle digest the user reviewed.
    ///
    /// # Errors
    ///
    /// Returns a validation error for an invalid bundle or a Resource of another kind, a not
    /// found error when the Resource is gone, a conflict when the files no longer match the
    /// review, and a lock, recovery, or persistence error otherwise.
    pub fn replace_with_folder(
        &self,
        data_root: &Path,
        resource_id: &domain::identifiers::ResourceId,
        folder: ImportedFolder,
        expected_digest: &BundleDigest,
    ) -> Result<Resource, AuthoringError> {
        let folder = folder.check(expected_digest)?;
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let mut snapshot = load_for_write(&mut session, false)?;
        let index = snapshot
            .resources
            .iter()
            .position(|resource| resource.id == resource_id.as_str())
            .ok_or_else(|| {
                NotFoundError::new(
                    "Resource was not found",
                    "Resource",
                    resource_id.to_string(),
                )
            })?;
        hydrate_for_write(data_root, &mut snapshot.resources[index])?;
        let current = snapshot.resources[index].clone();
        let timestamp = validate_generated(&self.clock.now(), "clock")?;
        let transition = folder.replacing(&current, timestamp)?;
        apply_resource_transition(&mut snapshot, index, transition)?;
        commit(
            &mut session,
            &snapshot,
            resource_id.as_str(),
            &folder.bundle,
            &RevisionOrigins::every(RevisionOrigin::AdoptedFromSource {
                path: folder.folder_name,
            }),
            &self.ids,
        )?;
        Ok(snapshot.resources.swap_remove(index))
    }
}
