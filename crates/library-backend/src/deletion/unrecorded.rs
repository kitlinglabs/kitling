//! Copies of a Skill that nothing in the Library records, so Delete can take them along.
//!
//! Observation never records a copy that holds what Kitling delivered, nor a link that leads to
//! a delivered copy, and undoing Setup forgets the ones that were recorded. Left behind, the
//! copy would be found again as a new Skill, and the link would lead nowhere.

use super::sources::{alias_path, source_deletion_view};
use crate::{SqliteLibraryBackend, copy_files::read_raw_copy};
use domain::installation::InstallationReceipt;
use domain::resource::{
    NativeSourceRef, RepresentationFormat, Resource, ResourceKind, Scope, SourceOwnership,
    SourceStatus,
};
use engine::insights::deletion::{DeletionArtifactState, UNRECORDED_SOURCE};
use harnesses::inventory::native_source_removal_roots;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

/// The entry at `path` itself, never what a link leads to: one folder can be spelled in several
/// ways, through a linked parent or in another case.
fn entry_identity(path: &Path) -> Option<(u64, u64)> {
    fs::symlink_metadata(path)
        .ok()
        .map(|entry| (entry.dev(), entry.ino()))
}

impl SqliteLibraryBackend {
    /// `resource` with a source for each copy under its name, in a user folder of a harness that
    /// is on, that no receipt or source of any Resource names. A folder is taken only when it
    /// holds a version the Library can give back. A link is taken when it leads to a copy that
    /// is deleted, or out of every harness's folders to such a version: then the link alone goes.
    ///
    /// Anything Delete could not remove is left out, so what it finds never keeps the Resource
    /// from being deleted.
    pub(crate) fn with_unrecorded_copies(
        &self,
        mut resource: Resource,
        projects: &[domain::library::Project],
        installations: &[InstallationReceipt],
    ) -> Resource {
        // A Project's Skill says nothing about the person's own copy of it.
        let is_users = installations
            .iter()
            .map(|receipt| receipt.scope)
            .chain(resource.sources.iter().map(|source| source.scope))
            .any(|scope| scope == Scope::User);
        if resource.kind != ResourceKind::Skill || !is_users {
            return resource;
        }
        let recorded = installations
            .iter()
            .map(|receipt| receipt.artifact_root.as_str())
            .chain(
                resource
                    .sources
                    .iter()
                    .map(|source| source.logical_path.as_str()),
            )
            .map(PathBuf::from)
            .collect::<Vec<_>>();
        let mut names = recorded
            .iter()
            .filter_map(|path| Some(path.file_name()?.to_owned()))
            .collect::<BTreeSet<_>>();
        names.insert(resource.slug.as_str().into());
        let mut seen = recorded
            .iter()
            .filter_map(|path| entry_identity(path))
            .collect::<BTreeSet<_>>();
        let mut found = Vec::new();
        for harness in self.active_harnesses() {
            for folder in self.harness_environment.user_skill_folders(harness) {
                for name in &names {
                    let path = folder.join(name);
                    if !entry_identity(&path).is_some_and(|entry| seen.insert(entry)) {
                        continue;
                    }
                    // A link that leads nowhere says nothing about whose it was.
                    if let Ok(real) = fs::canonicalize(&path) {
                        found.push((path.is_symlink(), harness, path, real));
                    }
                }
            }
        }
        if found.is_empty() {
            return resource;
        }
        let others = match self.paths_of_other_resources(&resource) {
            Ok(others) => others,
            Err(error) => {
                tracing::warn!(resource_id = %resource.id, %error, "could not look for copies");
                return resource;
            }
        };
        let mut copies = recorded
            .iter()
            .filter_map(|path| fs::canonicalize(path).ok())
            .collect::<Vec<_>>();
        // Folders before the links that may lead to them.
        found.sort_by_key(|(is_link, ..)| *is_link);
        for (is_link, harness, path, real) in found {
            if others.contains(&alias_path(&path)) || others.contains(&real) {
                continue;
            }
            let source = NativeSourceRef {
                id: format!(
                    "{UNRECORDED_SOURCE}{}",
                    harnesses::fingerprint::sha256(path.to_string_lossy().as_bytes())
                ),
                harness,
                scope: Scope::User,
                project_id: None,
                logical_path: path.to_string_lossy().into_owned(),
                real_path: real.to_string_lossy().into_owned(),
                format: RepresentationFormat::AgentSkill,
                adopted_digest: resource.bundle_digest.to_string(),
                delivered_bundle_digest: None,
                status: SourceStatus::InSync,
                ownership: SourceOwnership::default(),
                approved_digest: None,
                observed_digest: None,
            };
            if self.harness_environment.is_harness_managed_source(&source) {
                continue;
            }
            let mut with_copy = resource.clone();
            if with_copy.add_source(source.clone()).is_err() {
                continue;
            }
            let leads_to_a_copy = is_link && copies.contains(&real);
            if self.can_go_along(&with_copy, &source, projects, (is_link, leads_to_a_copy)) {
                resource = with_copy;
                copies.push(real);
            }
        }
        resource
    }

    fn can_go_along(
        &self,
        resource: &Resource,
        source: &NativeSourceRef,
        projects: &[domain::library::Project],
        (is_link, leads_to_a_copy): (bool, bool),
    ) -> bool {
        let recoverable = self.recoverable_digests(resource);
        let view = source_deletion_view(
            &recoverable,
            None,
            resource,
            source,
            &native_source_removal_roots(&self.harness_environment, projects, source),
            projects,
            &self.harness_environment,
        );
        if leads_to_a_copy {
            // The copy answers for its own changes; the link only has to be one Delete removes.
            return view.state != DeletionArtifactState::Blocked;
        }
        // Through any other link to a harness folder, what it leads to would go too.
        view.state == DeletionArtifactState::Clean
            && (!is_link || view.link_only_target.is_some())
            && read_raw_copy(Path::new(&source.real_path))
                .is_ok_and(|copy| recoverable.contains(&copy.into_copy_files(resource).copy_digest))
    }

    fn paths_of_other_resources(
        &self,
        resource: &Resource,
    ) -> Result<BTreeSet<PathBuf>, crate::SqliteLibraryBackendError> {
        let snapshot = self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        let delivered = snapshot
            .installation_receipts
            .iter()
            .filter(|receipt| receipt.resource_id != resource.id)
            .map(|receipt| receipt.artifact_root.as_str());
        let tracked = snapshot
            .resources
            .iter()
            .filter(|other| other.id != resource.id)
            .flat_map(|other| &other.sources)
            .flat_map(|source| [source.logical_path.as_str(), source.real_path.as_str()]);
        Ok(delivered
            .chain(tracked)
            .map(|path| alias_path(Path::new(path)))
            .collect())
    }
}
