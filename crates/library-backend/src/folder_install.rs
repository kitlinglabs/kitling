//! Folder installs for the `SQLite` backend.
//!
//! A folder install reads the folder with the discovery bundle reader twice: once for the
//! preview, and again at install, where the digest must match the one the user reviewed and
//! every permission must be answered.

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::{
    errors::{ConflictError, NotFoundError, ValidationError},
    library::Project,
    resource::Scope,
};
use engine::ports::BundleFileRef;
use engine::{
    install_preview::{
        InstallPreview, InstallRefusal, InstallReviewError, InstallSource, PROJECT_UNTRUSTED,
        PreviewFile, PreviewSkipped, PreviewTarget, REQUEST_SCOPE, ReviewedInstall, SkippedKind,
    },
    mutations::MutationOutcome,
};
use harnesses::{
    bundle_entries::SkipReason,
    file_approvals::approvable,
    folder_import::{FolderBundle, FolderImportError, read_folder},
    trust_flags::{FlagFile, FlagSubject, trust_flags},
};
use std::path::Path;
use storage::{
    LibraryError,
    authoring::{
        AdoptedResourceFile, AuthoringError, ResourceAuthoring, folder_import::ImportedFolder,
    },
    library_store::file_approvals::{FileDecisions, now_ms},
};

/// A folder that cannot be read for install: the source's own fault, typed for the sheet, or a
/// failure to read it at all.
pub(super) fn folder_refusal(
    error: FolderImportError,
) -> Result<InstallRefusal, SqliteLibraryBackendError> {
    match error {
        FolderImportError::Harness(error) => Err(SqliteLibraryBackendError::Harness(error)),
        FolderImportError::NotAFolder | FolderImportError::NoEntrypoint => {
            Ok(InstallRefusal::NothingToInstall)
        }
        refused => Ok(InstallRefusal::Refused(refused.to_string())),
    }
}

type Preview = Result<(InstallPreview, FolderBundle), InstallRefusal>;

/// What the folder reader found, as the authoring journal imports it.
pub(super) fn imported_folder(bundle: &FolderBundle) -> ImportedFolder {
    ImportedFolder {
        name: bundle.name.clone(),
        description: bundle.description.clone(),
        kind: bundle.kind,
        invocation_policy: bundle.invocation_policy,
        format: bundle.format,
        entrypoint_path: bundle.entrypoint_path.clone(),
        files: bundle
            .files
            .iter()
            .map(|file| AdoptedResourceFile {
                relative_path: file.manifest.relative_path.clone(),
                content: file.content.clone(),
                executable: file.manifest.executable,
                media_type: file.manifest.media_type.clone(),
            })
            .collect(),
        folder_name: bundle.folder_name.clone(),
    }
}

impl SqliteLibraryBackend {
    /// The Project an install lands in, checked: `None` is user scope. A Project must be
    /// registered and trusted on this machine (an untrusted one is refused with
    /// [`PROJECT_UNTRUSTED`]); an install answering the command-line request `request_id` takes
    /// that request's scope, and a request carries no Project, so naming one is refused with
    /// [`REQUEST_SCOPE`] (the app's selection never moves a request).
    pub(super) fn install_project(
        &self,
        project_id: Option<&str>,
        request_id: Option<&str>,
    ) -> Result<Option<Project>, SqliteLibraryBackendError> {
        let Some(project_id) = project_id else {
            return Ok(None);
        };
        if request_id.is_some() {
            return Err(SqliteLibraryBackendError::Authoring(
                ConflictError::new(
                    format!(
                        "{REQUEST_SCOPE}: a command-line request installs where it was filed, \
                         for every project"
                    ),
                    project_id.to_owned(),
                )
                .into(),
            ));
        }
        let (project, trusted) = self.with_index_store(|store| {
            Ok((
                store.project(project_id)?,
                store.trusted_project_ids()?.contains(project_id),
            ))
        })?;
        let project = project.ok_or_else(|| {
            SqliteLibraryBackendError::Authoring(
                NotFoundError::new(
                    "The selected Project is no longer registered",
                    "Project",
                    project_id.to_owned(),
                )
                .into(),
            )
        })?;
        if !trusted {
            return Err(SqliteLibraryBackendError::Authoring(
                ConflictError::new(
                    format!("{PROJECT_UNTRUSTED}: trust this project before installing into it"),
                    project_id.to_owned(),
                )
                .into(),
            ));
        }
        Ok(Some(project))
    }

    /// Whether `resource_id` follows an upstream source that installing `source` leaves in
    /// place (a source of `source` found moved to another repository is replaced).
    fn follows_a_source(
        &self,
        resource_id: &str,
        source: Option<&domain::upstream::UpstreamSourceKind>,
    ) -> Result<bool, SqliteLibraryBackendError> {
        self.with_projection_index_store(|store| {
            if !store.upstream_member_ids()?.contains(resource_id) {
                return Ok(false);
            }
            let replaced = match source {
                Some(kind) => store.moved_upstream_sources_of_kind(kind)?,
                None => Vec::new(),
            };
            Ok(!replaced
                .iter()
                .any(|(_, members)| members.contains(resource_id)))
        })
    }

    /// The Targets an install into `project` (user scope when `None`) lists: available, of that
    /// scope, of an active harness, and `receives` what is installed.
    pub(super) fn preview_targets(
        &self,
        snapshot: &domain::library::LibrarySnapshot,
        project: Option<&Project>,
        receives: impl Fn(&domain::installation::HarnessTarget) -> bool,
    ) -> Vec<PreviewTarget> {
        snapshot
            .targets
            .iter()
            .filter(|target| {
                let in_scope = project.map_or(target.scope == Scope::User, |project| {
                    target.scope == Scope::Project
                        && target.project_id.as_deref() == Some(project.id.as_str())
                });
                target.available
                    && in_scope
                    && receives(target)
                    && self
                        .harness_configuration
                        .is_active(target.harness, &self.harness_environment)
            })
            .map(|target| PreviewTarget {
                target_id: target.id.to_string(),
                harness: target.harness,
                label: target.label.clone(),
                reads_folder_of: harnesses::linked_delivery::project_folder_owner(
                    target,
                    domain::resource::ResourceKind::Skill,
                )
                .ok()
                .flatten(),
            })
            .collect()
    }

    /// Reads `source` and builds its install preview into `project` (user scope when `None`),
    /// or the reason it holds nothing to install.
    pub(super) fn install_preview(
        &self,
        source: &InstallSource,
        project: Option<&Project>,
    ) -> Result<Preview, SqliteLibraryBackendError> {
        let InstallSource::Folder { path } = source;
        let bundle = match read_folder(Path::new(path)) {
            Ok(bundle) => bundle,
            Err(error) => return folder_refusal(error).map(Err),
        };
        let library = self.preview_library()?;
        let preview = self.bundle_preview(&library, path.clone(), None, &bundle, None, project)?;
        Ok(Ok((preview, bundle)))
    }

    /// The Library as an install preview reads it: every Resource, Project and Target, with the
    /// harness folders as they are now. Loaded once per preview and shared by all its members.
    pub(super) fn preview_library(
        &self,
    ) -> Result<domain::library::LibrarySnapshot, SqliteLibraryBackendError> {
        let mut library = self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        self.apply_inventory(&mut library);
        Ok(library)
    }

    /// The install preview of one read bundle: files, Targets, flags, licence, and decisions.
    /// `source` is the upstream source the bundle is a member of: the members of its sources
    /// found moved to another repository follow nothing once it installs, so they may link.
    /// `project` is where it installs: that Project's Targets are listed (the ones its delivery
    /// reaches), or user scope's when it is `None`. `snapshot` is the Library as
    /// [`Self::preview_library`] read it.
    #[allow(clippy::too_many_lines)]
    pub(super) fn bundle_preview(
        &self,
        snapshot: &domain::library::LibrarySnapshot,
        address: String,
        commit: Option<String>,
        bundle: &FolderBundle,
        source: Option<&domain::upstream::UpstreamSourceKind>,
        project: Option<&Project>,
    ) -> Result<InstallPreview, SqliteLibraryBackendError> {
        let library_names = snapshot
            .resources
            .iter()
            .map(|resource| resource.name.clone())
            .collect::<Vec<_>>();
        let slug = domain::resource::slugify(&bundle.name);
        let taken_by = snapshot
            .resources
            .iter()
            .find(|resource| resource.kind == bundle.kind && resource.slug == slug);
        let name_taken = taken_by.is_some();
        let taken_id = taken_by
            .map(|resource| {
                domain::identifiers::ResourceId::try_new(resource.id.to_string())
                    .map_err(|error| SqliteLibraryBackendError::Authoring(error.into()))
            })
            .transpose()?;
        // Replace takes the incoming files whole (format and entrypoint too) and delivery
        // renders them for every harness, so any Resource of the member's kind may become it.
        // It asks nothing more: the Resource's harness copies leave as the install takes it
        // over, so each must be able to leave with nothing lost (`copy_in_the_way` names the
        // first that cannot), and a source it follows lets it go.
        let replaceable = taken_id
            .as_ref()
            .map(|resource_id| {
                self.copy_in_the_way(resource_id)
                    .map(|in_the_way| in_the_way.map_or_else(|| Ok(resource_id.clone()), Err))
            })
            .transpose()?;
        // The same content everywhere: the Library's files are these, and each harness copy holds
        // them as they are or as Kitling renders them there, so taking it over loses nothing.
        let same_files = match (taken_by, &taken_id) {
            (Some(resource), Some(resource_id)) if resource.bundle_digest == bundle.digest => {
                self.copies_hold_the_resource(resource_id)?
            }
            _ => false,
        };
        // Linking keeps the Resource's own files where they are, so it must sit where the
        // member's does (not a Kitling-made `AGENT.md` against a plugin's `reviewer.md`, since
        // every update would then miss it), be an agent or command in the member's format, and
        // be free to follow: a Resource with a harness copy, or one that already follows a
        // source, cannot follow another (one baseline is in charge).
        let linkable = match (&replaceable, taken_by) {
            (Some(Ok(resource_id)), Some(resource))
                if resource.sources.is_empty()
                    && resource.entrypoint_path == bundle.entrypoint_path
                    && (resource.kind == domain::resource::ResourceKind::Skill
                        || resource.format == bundle.format)
                    && !self.follows_a_source(resource_id.as_str(), source)? =>
            {
                Some(resource_id.clone())
            }
            _ => None,
        };
        let targets = self.preview_targets(snapshot, project, |target| {
            target.supports_kind(bundle.kind)
        });
        let flag_files = bundle
            .files
            .iter()
            .map(|file| FlagFile {
                path: &file.manifest.relative_path,
                content: &file.content,
                executable: file.manifest.executable,
            })
            .collect::<Vec<_>>();
        let flags = trust_flags(
            &FlagSubject {
                kind: bundle.kind,
                entrypoint_path: &bundle.entrypoint_path,
                name: &bundle.name,
                description: &bundle.description,
                library_names: &library_names,
            },
            &flag_files,
        );
        Ok(InstallPreview {
            address,
            commit,
            kind: bundle.kind,
            name: bundle.name.clone(),
            description: bundle.description.clone(),
            name_taken,
            linkable,
            replaceable,
            same_files,
            keep_both_slug: if name_taken {
                storage::authoring::folder_import::import_slug(snapshot, &bundle.name, bundle.kind)
            } else {
                None
            },
            bundle_digest: bundle.digest.clone(),
            files: bundle
                .files
                .iter()
                .map(|file| PreviewFile {
                    path: file.manifest.relative_path.clone(),
                    size: file.manifest.size,
                    executable: file.manifest.executable,
                    digest: file.manifest.digest.clone(),
                })
                .collect(),
            skipped: bundle
                .skipped
                .iter()
                .filter_map(|entry| {
                    let kind = match entry.reason {
                        SkipReason::Symlink => SkippedKind::Link,
                        SkipReason::Special => SkippedKind::SpecialFile,
                        SkipReason::VersionControl => SkippedKind::VersionControl,
                        SkipReason::Oversized => return None,
                    };
                    Some(PreviewSkipped {
                        path: entry.path.clone(),
                        kind,
                    })
                })
                .collect(),
            targets,
            project_name: project.map(|project| project.name.clone()),
            project_id: project.map(|project| project.id.clone()),
            flags,
            decisions: approvable(
                bundle.kind,
                &bundle.entrypoint_path,
                bundle.files.iter().map(|file| BundleFileRef {
                    path: &file.manifest.relative_path,
                    digest: &file.manifest.digest,
                    content: &file.content,
                }),
            ),
            licence: bundle.licence.clone(),
        })
    }

    /// Imports a folder into `project_id` (user scope when `None`; see
    /// [`Self::install_project`]) bound to what the user reviewed, then records the allowed
    /// approvals (consuming the trust request it answers) and deselected Targets, which must be
    /// Targets the preview of that scope showed. Nothing is written when the review no longer
    /// matches.
    ///
    /// The declined answers are remembered as declines, with the approvals, only when the user
    /// answered (`by_user`, the app): a command-line import leaves its files waiting.
    pub(super) fn import_folder(
        &self,
        path: &str,
        project_id: Option<&str>,
        reviewed: &ReviewedInstall,
        by_user: bool,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let invalid = |message: String, field: &str| {
            SqliteLibraryBackendError::Authoring(ValidationError::new(message, field).into())
        };
        let project = self.install_project(project_id, reviewed.request_id.as_deref())?;
        let (preview, bundle) = self
            .install_preview(
                &InstallSource::Folder {
                    path: path.to_owned(),
                },
                project.as_ref(),
            )?
            .map_err(|refusal| invalid(refusal.to_string(), "path"))?;
        if let Err(error) = reviewed.check(&preview) {
            let message = error.to_string();
            return Err(SqliteLibraryBackendError::Authoring(match error {
                InstallReviewError::SourceChanged => {
                    AuthoringError::from(ConflictError::new(message, path.to_owned()))
                }
                _ => ValidationError::new(message, "decisions").into(),
            }));
        }
        if let Some(unknown) = reviewed.excluded_target_ids.iter().find(|target| {
            !preview
                .targets
                .iter()
                .any(|known| &known.target_id == *target)
        }) {
            return Err(invalid(
                format!("{unknown} is not a Target here"),
                "targets",
            ));
        }
        if let Some(request_id) = &reviewed.request_id {
            // Refuse a request that is gone before importing anything; it is consumed with the
            // approvals below.
            self.with_index_store(|store| store.read_content_proposal(request_id).map(|_| ()))
                .map_err(|_| {
                    SqliteLibraryBackendError::Library(LibraryError::Conflict(
                        "the request is no longer waiting".into(),
                    ))
                })?;
        }
        let resource = ResourceAuthoring::default().import_folder(
            &self.data_root,
            imported_folder(&bundle),
            &bundle.digest,
            project.as_ref().map(|project| project.id.as_str()),
        )?;
        // Known gap: the import and the approvals below are two commits. If the second fails
        // (a database error; the approvals were already checked against this bundle's digests
        // above), the Resource stays imported with nothing approved and the request stays
        // waiting, so a retry imports a second copy. That fails closed (nothing is approved
        // twice or without review); undoing the import needs the full deletion plan, so it is
        // left to the user.
        self.record_install_answers(resource.id.as_str(), reviewed, by_user)?;
        Ok(MutationOutcome::Resource {
            resource_id: resource.id.clone(),
        })
    }

    /// Records what the user answered for an install of `resource_id`: deselected Targets first,
    /// so no delivery reaches them before they are recorded, then the allowed approvals (and,
    /// answered by the user, the declines), consuming the request it answers.
    fn record_install_answers(
        &self,
        resource_id: &str,
        reviewed: &ReviewedInstall,
        by_user: bool,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            store.exclude_delivery_targets(resource_id, &reviewed.excluded_target_ids)?;
            let declined = if by_user {
                reviewed.declined.as_slice()
            } else {
                &[]
            };
            // A request is consumed even when nothing was allowed, so it can never be replayed.
            if reviewed.allowed.is_empty() && declined.is_empty() && reviewed.request_id.is_none() {
                return Ok(());
            }
            let (current, files) = store
                .resource_with_files(resource_id)?
                .ok_or_else(|| LibraryError::Conflict("the import changed".into()))?;
            store.decide_files(
                &crate::RULES,
                &current,
                &files,
                &FileDecisions {
                    allowed: &reviewed.allowed,
                    declined,
                },
                now_ms(),
                reviewed.request_id.as_deref(),
            )
        })?;
        Ok(())
    }

    /// Replace yours: the folder at `path` becomes the newest version of `resource_id`, bound to
    /// what the user reviewed (as [`Self::import_folder`]). It must still be the Resource the
    /// preview offered to replace; otherwise the source changed and nothing is written. Its
    /// earlier versions stay, so the outcome names the version it replaced, for Undo.
    pub(super) fn replace_with_folder(
        &self,
        path: &str,
        resource_id: &domain::identifiers::ResourceId,
        reviewed: &ReviewedInstall,
        by_user: bool,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let project = self.install_project(
            reviewed.project_id.as_deref(),
            reviewed.request_id.as_deref(),
        )?;
        let (preview, bundle) = self
            .install_preview(
                &InstallSource::Folder {
                    path: path.to_owned(),
                },
                project.as_ref(),
            )?
            .map_err(|refusal| {
                SqliteLibraryBackendError::Authoring(
                    ValidationError::new(refusal.to_string(), "path").into(),
                )
            })?;
        let changed = || {
            SqliteLibraryBackendError::Authoring(AuthoringError::from(ConflictError::new(
                InstallReviewError::SourceChanged.to_string(),
                path.to_owned(),
            )))
        };
        if preview.replaceable_id() != Some(resource_id) {
            return Err(changed());
        }
        if let Err(error) = reviewed.check(&preview) {
            return Err(match error {
                InstallReviewError::SourceChanged => changed(),
                _ => SqliteLibraryBackendError::Authoring(
                    ValidationError::new(error.to_string(), "decisions").into(),
                ),
            });
        }
        if let Some(unknown) = reviewed.excluded_target_ids.iter().find(|target| {
            !preview
                .targets
                .iter()
                .any(|known| &known.target_id == *target)
        }) {
            return Err(SqliteLibraryBackendError::Authoring(
                ValidationError::new(format!("{unknown} is not a Target here"), "targets").into(),
            ));
        }
        let resource = ResourceAuthoring::default().replace_with_folder(
            &self.data_root,
            resource_id,
            imported_folder(&bundle),
            &bundle.digest,
        )?;
        self.record_install_answers(resource_id.as_str(), reviewed, by_user)?;
        self.committed_resource_outcome(&resource)
    }
}
