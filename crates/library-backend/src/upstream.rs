//! Upstream sources for the `SQLite` backend.
//!
//! Member folders get the same entry checks and frontmatter rules as a folder on disk. Install
//! and resolve rebuild every preview and refuse anything that differs from what the user
//! reviewed.

use super::{
    SqliteLibraryBackend, SqliteLibraryBackendError,
    deletion::rendered_copy_digest,
    folder_install::{folder_refusal, imported_folder},
};
use domain::library::{LibrarySnapshot, Project};
use domain::resource::{ResourceKind, SourceStatus};
use domain::{
    errors::{ConflictError, ValidationError},
    identifiers::{BundleDigest, ResourceId, ResourceSlug, UpstreamSourceId},
    lineage::Precondition,
    three_way::{ThreeWayFiles, plan_three_way},
    trust::remote_text,
    upstream::{
        PluginDefinition, UpstreamFile, UpstreamPath, UpstreamSnapshot, UpstreamSourceKind,
        is_locally_modified,
    },
};
use engine::{
    insights::deletion::DeletionArtifactState,
    install_preview::{InstallPreview, InstallRefusal, InstallReviewError, NotReplaceable},
    mutations::MutationOutcome,
    source_review::{ReviewSides, member_decisions},
    upstream::{
        MemberChoice, ReviewedUpstream, UpstreamAnswer, UpstreamInstallPreview,
        UpstreamMemberPreview, UpstreamMemberResolution, UpstreamMemberStatus,
        UpstreamMemberUpdate, UpstreamQuery, UpstreamSourceStatus, UpstreamUpdatePlan, YourMember,
    },
};
use harnesses::folder_import::{FolderBundle, read_upstream};
use harnesses::marketplace::plugin::plugin_contents;
use harnesses::trust_flags::{FlagFile, FlagSubject, review_side};
use storage::{
    LibraryError,
    authoring::{
        AuthoringError, LibraryWriteSession, ResourceAuthoring,
        upstream::{
            MemberResource, UpstreamInstallInput, UpstreamInstallMember, UpstreamResolveInput,
            UpstreamResolveMember, upstream_baseline_manifest,
        },
    },
    library_store::{file_approvals::now_ms, upstream_sources::StoredUpstreamSource},
};

struct MemberRead {
    upstream_path: Option<UpstreamPath>,
    preview: Result<(InstallPreview, FolderBundle), InstallRefusal>,
}

fn invalid(message: impl Into<String>, field: &str) -> SqliteLibraryBackendError {
    SqliteLibraryBackendError::Authoring(ValidationError::new(message, field).into())
}

fn review_error(error: &InstallReviewError, source: &str) -> SqliteLibraryBackendError {
    let message = error.to_string();
    SqliteLibraryBackendError::Authoring(match error {
        InstallReviewError::SourceChanged => {
            AuthoringError::from(ConflictError::new(message, source.to_owned()))
        }
        _ => ValidationError::new(message, "decisions").into(),
    })
}

fn member_folder_name(kind: &UpstreamSourceKind, path: Option<&UpstreamPath>) -> String {
    let leaf = |value: &str| {
        value
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .trim_end_matches(".git")
            .to_owned()
    };
    path.map_or_else(
        || match kind {
            UpstreamSourceKind::Git {
                path: Some(path), ..
            }
            | UpstreamSourceKind::Marketplace {
                location:
                    domain::upstream::ProposedSource {
                        path: Some(path), ..
                    },
                ..
            } => leaf(path.as_str()),
            UpstreamSourceKind::Git { url, .. } => leaf(&url.identity()),
            UpstreamSourceKind::Marketplace { plugin, .. } => leaf(plugin.as_str()),
            UpstreamSourceKind::KitlingCatalog { entry } => leaf(entry.as_str()),
        },
        |path| leaf(path.as_str()),
    )
}

fn previews<'a>(reads: impl Iterator<Item = &'a MemberRead>) -> Vec<UpstreamMemberPreview> {
    reads
        .map(|read| UpstreamMemberPreview {
            upstream_path: read.upstream_path.clone(),
            preview: read
                .preview
                .as_ref()
                .map(|(preview, _)| preview.clone())
                .map_err(Clone::clone),
        })
        .collect()
}

fn committed(
    source_id: UpstreamSourceId,
    resources: &[domain::resource::Resource],
    replaced: Vec<engine::mutations::ReplacedRevision>,
) -> Result<MutationOutcome, SqliteLibraryBackendError> {
    Ok(MutationOutcome::UpstreamCommitted {
        source_id,
        resource_ids: resources
            .iter()
            .map(|resource| ResourceId::try_new(resource.id.to_string()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| SqliteLibraryBackendError::Authoring(error.into()))?
            .into_boxed_slice(),
        replaced: replaced.into_boxed_slice(),
    })
}

fn member_files(
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
    path: Option<&UpstreamPath>,
) -> Vec<UpstreamFile> {
    if matches!(kind, UpstreamSourceKind::Marketplace { .. }) {
        harnesses::marketplace::plugin::member_files(snapshot, path)
    } else {
        snapshot.member_files(path)
    }
}

/// Two members of one source with one name: the first has it, and each later one is asked about
/// as a taken name is, with the source's longer name when that is free. A plugin's items all
/// carry that name where they are delivered, so a second one always needs another.
fn name_repeated_members(
    kind: &UpstreamSourceKind,
    repository: Option<&domain::upstream::SourceUrl>,
    library: &LibrarySnapshot,
    reads: &mut [MemberRead],
) {
    let longer_of = |slug: &ResourceSlug| engine::plugin_name::longer_slug(kind, repository, slug);
    let is_plugin = matches!(kind, UpstreamSourceKind::Marketplace { .. });
    let mut taken = library
        .resources
        .iter()
        .map(|resource| (resource.kind, resource.slug.clone()))
        .collect::<std::collections::HashSet<_>>();
    for (preview, _) in reads
        .iter_mut()
        .filter_map(|read| read.preview.as_mut().ok())
    {
        let slug = domain::resource::slugify(&preview.name);
        if !preview.name_taken {
            if taken.insert((preview.kind, slug.clone())) {
                if is_plugin && let Some(longer) = longer_of(&slug) {
                    taken.insert((preview.kind, longer));
                }
                continue;
            }
            preview.name_taken = true;
            preview.keep_both_slug = longer_of(&slug).map(|longer| longer.to_string());
        }
        let is_free = preview
            .keep_both_slug
            .as_deref()
            .and_then(|longer| ResourceSlug::try_new(longer).ok())
            .is_some_and(|longer| taken.insert((preview.kind, longer)));
        if !is_free {
            preview.keep_both_slug = None;
        }
    }
}

impl SqliteLibraryBackend {
    fn stored_member_kind(
        &self,
        resource_id: &ResourceId,
    ) -> Result<ResourceKind, SqliteLibraryBackendError> {
        self.with_projection_index_store(|store| store.resource_metadata(resource_id.as_str()))?
            .map(|resource| resource.kind)
            .ok_or_else(|| {
                SqliteLibraryBackendError::Index(LibraryError::NotFound(format!(
                    "resource {resource_id} was not found"
                )))
            })
    }

    fn stored_source(
        &self,
        source_id: &UpstreamSourceId,
    ) -> Result<StoredUpstreamSource, SqliteLibraryBackendError> {
        self.with_projection_index_store(|store| store.upstream_source(source_id.as_str()))?
            .ok_or_else(|| {
                SqliteLibraryBackendError::Index(LibraryError::NotFound(format!(
                    "source {source_id} was not found"
                )))
            })
    }

    fn read_member(
        &self,
        library: &LibrarySnapshot,
        kind: &UpstreamSourceKind,
        snapshot: &UpstreamSnapshot,
        path: Option<&UpstreamPath>,
        member_kind: ResourceKind,
        project: Option<&Project>,
    ) -> Result<MemberRead, SqliteLibraryBackendError> {
        let files = member_files(kind, snapshot, path);
        let bundle = match read_upstream(member_kind, &member_folder_name(kind, path), &files) {
            Ok(bundle) => bundle,
            Err(error) => {
                return Ok(MemberRead {
                    upstream_path: path.cloned(),
                    preview: Err(folder_refusal(error)?),
                });
            }
        };
        let address = path.map_or_else(
            || kind.identity(),
            |path| format!("{}/{path}", kind.identity()),
        );
        let preview = self.bundle_preview(
            library,
            address,
            Some(snapshot.commit.to_string()),
            &bundle,
            Some((kind, snapshot.repository.as_ref())),
            project,
        )?;
        Ok(MemberRead {
            upstream_path: path.cloned(),
            preview: Ok((preview, bundle)),
        })
    }

    fn member_kinds(
        kind: &UpstreamSourceKind,
        snapshot: &UpstreamSnapshot,
    ) -> Result<Vec<(Option<UpstreamPath>, ResourceKind)>, SqliteLibraryBackendError> {
        if let UpstreamSourceKind::Marketplace { definition, .. } = kind {
            return Ok(plugin_contents(
                &snapshot.files,
                definition.as_ref().map(PluginDefinition::as_str),
            )
            .map_err(|error| invalid(remote_text(&error.to_string()), "members"))?
            .members);
        }
        Ok(snapshot
            .member_folders()
            .into_iter()
            .map(|path| (path, ResourceKind::Skill))
            .collect())
    }

    fn member_kind(
        kinds: &[(Option<UpstreamPath>, ResourceKind)],
        path: Option<&UpstreamPath>,
        stored: ResourceKind,
    ) -> ResourceKind {
        kinds
            .iter()
            .find(|(member, _)| member.as_ref() == path)
            .map_or(stored, |(_, kind)| *kind)
    }

    fn yours(
        &self,
        kind: &UpstreamSourceKind,
        folders: &[(Option<UpstreamPath>, ResourceKind)],
    ) -> Result<Vec<YourMember>, SqliteLibraryBackendError> {
        let publications = self.with_index_store(|store| store.publications())?;
        Ok(folders
            .iter()
            .filter_map(|(path, _)| {
                engine::publication::publishing_resource(&publications, kind, path.as_ref()).map(
                    |resource_id| YourMember {
                        upstream_path: path.clone(),
                        resource_id: resource_id.clone(),
                    },
                )
            })
            .collect())
    }

    fn read_members(
        &self,
        kind: &UpstreamSourceKind,
        snapshot: &UpstreamSnapshot,
        project: Option<&Project>,
    ) -> Result<(Vec<MemberRead>, Vec<YourMember>), SqliteLibraryBackendError> {
        snapshot
            .verify()
            .map_err(|error| SqliteLibraryBackendError::Authoring(error.into()))?;
        let mut folders = Self::member_kinds(kind, snapshot)?;
        let yours = self.yours(kind, &folders)?;
        folders.retain(|(path, _)| !yours.iter().any(|mine| &mine.upstream_path == path));
        // Refuse before reading any member; storage checks the same cap on the rows it writes.
        if folders.len() > domain::upstream::MAX_UPSTREAM_MEMBERS {
            return Err(invalid(
                format!(
                    "A source may hold at most {} Resources",
                    domain::upstream::MAX_UPSTREAM_MEMBERS
                ),
                "members",
            ));
        }
        let library = self.preview_library()?;
        let mut reads = folders
            .iter()
            .map(|(path, member_kind)| {
                self.read_member(
                    &library,
                    kind,
                    snapshot,
                    path.as_ref(),
                    *member_kind,
                    project,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        name_repeated_members(kind, snapshot.repository.as_ref(), &library, &mut reads);
        Ok((reads, yours))
    }

    pub(super) fn upstream_install_preview(
        &self,
        kind: &UpstreamSourceKind,
        snapshot: &UpstreamSnapshot,
        project_id: Option<&str>,
    ) -> Result<UpstreamInstallPreview, SqliteLibraryBackendError> {
        let project = self.install_project(project_id, None)?;
        let (members, yours) = self.read_members(kind, snapshot, project.as_ref())?;
        Ok(UpstreamInstallPreview {
            kind: kind.clone(),
            pin: snapshot.pin(),
            members: members
                .into_iter()
                .map(|member| UpstreamMemberPreview {
                    upstream_path: member.upstream_path,
                    preview: member.preview.map(|(preview, _)| preview),
                })
                .collect(),
            yours,
        })
    }

    pub(super) fn upstream_answer(
        &self,
        query: &UpstreamQuery,
    ) -> Result<UpstreamAnswer, SqliteLibraryBackendError> {
        Ok(match query {
            UpstreamQuery::Sources { limit, offset } => UpstreamAnswer::Sources(
                self.with_projection_index_store(|store| store.upstream_sources(*limit, *offset))?
                    .into_iter()
                    .map(|stored| self.upstream_status(&stored))
                    .collect::<Result<_, _>>()?,
            ),
            UpstreamQuery::Source { source_id } => {
                UpstreamAnswer::Source(self.upstream_status(&self.stored_source(source_id)?)?)
            }
            UpstreamQuery::PreviewInstall {
                kind,
                snapshot,
                project_id,
            } => UpstreamAnswer::PreviewInstall(self.upstream_install_preview(
                kind,
                snapshot,
                project_id.as_deref(),
            )?),
            UpstreamQuery::PlanUpdate {
                source_id,
                kind,
                snapshot,
            } => UpstreamAnswer::PlanUpdate(self.plan_upstream_update(source_id, kind, snapshot)?),
            UpstreamQuery::HarnessPlugins { automatic_checks } => {
                UpstreamAnswer::HarnessPlugins(self.harness_plugins_report(*automatic_checks)?)
            }
            UpstreamQuery::HarnessPluginCopies => {
                UpstreamAnswer::HarnessPluginCopies(self.harness_plugin_copies()?)
            }
            UpstreamQuery::FollowedMarketplaces => {
                UpstreamAnswer::FollowedMarketplaces(self.with_projection_index_store(
                    storage::library_store::LibraryStore::followed_marketplaces,
                )?)
            }
            UpstreamQuery::Publications => {
                UpstreamAnswer::Publications(self.with_projection_index_store(
                    storage::library_store::LibraryStore::publications,
                )?)
            }
            UpstreamQuery::KnownMembers { source_id } => UpstreamAnswer::KnownMembers(
                self.with_index_store(|store| store.known_members(source_id.as_str()))?,
            ),
            UpstreamQuery::LibrarySkills => {
                UpstreamAnswer::LibrarySkills(self.with_projection_index_store(
                    storage::library_store::LibraryStore::library_skills,
                )?)
            }
            UpstreamQuery::Projects => UpstreamAnswer::Projects(
                self.with_projection_index_store(storage::library_store::LibraryStore::projects)?,
            ),
        })
    }

    /// A baseline that cannot be read shows its member's difference as unknown.
    fn upstream_status(
        &self,
        stored: &StoredUpstreamSource,
    ) -> Result<UpstreamSourceStatus, SqliteLibraryBackendError> {
        let mut members = Vec::with_capacity(stored.members.len());
        for member in &stored.members {
            let resource = self.with_projection_index_store(|store| {
                store.resource_summary_for_upstream(member.resource_id.as_str())
            })?;
            let locally_modified = upstream_baseline_manifest(
                &self.data_root,
                stored.id.as_str(),
                member.resource_id.as_str(),
                member.baseline_digest.as_str(),
            )
            .ok()
            .zip(resource.as_ref())
            .map(|(baseline, resource)| {
                is_locally_modified(&plan_three_way(ThreeWayFiles {
                    baseline: &baseline,
                    canonical: &resource.files,
                    observed: &baseline,
                }))
            });
            members.push(UpstreamMemberStatus {
                resource_id: member.resource_id.clone(),
                name: resource
                    .as_ref()
                    .map_or_default(|resource| resource.name.clone()),
                description: resource
                    .as_ref()
                    .map_or_default(|resource| resource.description.clone()),
                kind: resource.map(|resource| resource.kind),
                upstream_path: member.upstream_path.clone(),
                locally_modified,
                updates: member
                    .follow
                    .state(&member.baseline_digest, locally_modified),
            });
        }
        let last_check =
            self.with_projection_index_store(|store| store.upstream_check(stored.id.as_str()))?;
        let same_named =
            self.with_projection_index_store(|store| store.same_named_skills(stored.id.as_str()))?;
        Ok(UpstreamSourceStatus {
            identity: stored.kind.identity(),
            source: stored.source(),
            members,
            same_named,
            last_check,
        })
    }

    pub(super) fn plan_upstream_update(
        &self,
        source_id: &UpstreamSourceId,
        kind: &UpstreamSourceKind,
        snapshot: &UpstreamSnapshot,
    ) -> Result<UpstreamUpdatePlan, SqliteLibraryBackendError> {
        let stored = self.stored_source(source_id)?;
        if kind != &stored.kind && !kind.is_relocation_of(&stored.kind) {
            return Err(review_error(
                &InstallReviewError::SourceChanged,
                source_id.as_str(),
            ));
        }
        self.plan_members(&stored, kind, snapshot)
    }

    fn plan_members(
        &self,
        stored: &StoredUpstreamSource,
        kind: &UpstreamSourceKind,
        snapshot: &UpstreamSnapshot,
    ) -> Result<UpstreamUpdatePlan, SqliteLibraryBackendError> {
        snapshot
            .verify()
            .map_err(|error| SqliteLibraryBackendError::Authoring(error.into()))?;
        let kinds = Self::member_kinds(kind, snapshot)?;
        let library = self.preview_library()?;
        let mut members = Vec::with_capacity(stored.members.len());
        for member in &stored.members {
            let (resource, _) = self
                .with_index_store(|store| store.resource_with_files(member.resource_id.as_str()))?
                .ok_or_else(|| {
                    SqliteLibraryBackendError::Index(LibraryError::NotFound(format!(
                        "resource {} was not found",
                        member.resource_id
                    )))
                })?;
            let head = self
                .with_projection_index_store(|store| store.resource_head(&member.resource_id))?
                .ok_or_else(|| {
                    SqliteLibraryBackendError::conflict(format!(
                        "resource {} has no head",
                        member.resource_id
                    ))
                })?;
            let baseline = upstream_baseline_manifest(
                &self.data_root,
                stored.id.as_str(),
                member.resource_id.as_str(),
                member.baseline_digest.as_str(),
            )?;
            let read = self.read_member(
                &library,
                kind,
                snapshot,
                member.upstream_path.as_ref(),
                Self::member_kind(&kinds, member.upstream_path.as_ref(), resource.kind),
                None,
            )?;
            let incoming = read.preview.as_ref().map_or_else(
                |_| Vec::new(),
                |(_, bundle)| {
                    bundle
                        .files
                        .iter()
                        .map(|file| file.manifest.clone())
                        .collect()
                },
            );
            let plan = plan_three_way(ThreeWayFiles {
                baseline: &baseline,
                canonical: &resource.files,
                observed: &incoming,
            });
            let sides = match &read.preview {
                Ok((preview, _)) => self.review_sides(
                    &resource,
                    &preview.description,
                    &member_files(kind, snapshot, member.upstream_path.as_ref()),
                )?,
                Err(_) => ReviewSides::default(),
            };
            let mut approved_permissions = self
                .with_index_store(|store| store.file_approvals(member.resource_id.as_str()))?
                .iter()
                .filter(|approval| approval.kind == domain::trust::ApprovalKind::Permissions)
                .map(|approval| approval.path.clone())
                .collect::<Vec<_>>();
            approved_permissions.dedup();
            let locally_modified = is_locally_modified(&plan);
            members.push(UpstreamMemberUpdate {
                resource_id: member.resource_id.clone(),
                upstream_path: member.upstream_path.clone(),
                precondition: Precondition::HeadAndBundle {
                    head: head.revision_id,
                    bundle_digest: BundleDigest::try_new(resource.bundle_digest.clone())
                        .map_err(|error| SqliteLibraryBackendError::Authoring(error.into()))?,
                },
                locally_modified,
                copy: member
                    .follow
                    .copy(locally_modified, &resource.bundle_digest),
                plan,
                incoming: read.preview.map(|(preview, _)| preview),
                sides,
                approved_permissions,
            });
        }
        Ok(UpstreamUpdatePlan {
            source_id: stored.id.clone(),
            pin: stored.pin.clone(),
            incoming: snapshot.pin(),
            members,
            new_members: self.new_members(stored, kind, snapshot, &kinds)?,
        })
    }

    /// The members of `snapshot` that `stored` does not follow and this machine never answered.
    /// The Library's own published skills are left out.
    fn new_members(
        &self,
        stored: &StoredUpstreamSource,
        kind: &UpstreamSourceKind,
        snapshot: &UpstreamSnapshot,
        kinds: &[(Option<UpstreamPath>, ResourceKind)],
    ) -> Result<Vec<UpstreamMemberPreview>, SqliteLibraryBackendError> {
        let known = self.with_index_store(|store| store.known_members(stored.id.as_str()))?;
        let yours = self.yours(kind, kinds)?;
        let new = kinds
            .iter()
            .take(domain::upstream::MAX_UPSTREAM_MEMBERS)
            .filter(|(path, _)| {
                !stored
                    .members
                    .iter()
                    .any(|member| member.upstream_path == *path)
                    && !known.contains(path)
                    && !yours.iter().any(|mine| &mine.upstream_path == path)
            })
            .collect::<Vec<_>>();
        if new.is_empty() {
            return Ok(Vec::new());
        }
        let library = self.preview_library()?;
        new.into_iter()
            .map(|(path, member_kind)| {
                let read =
                    self.read_member(&library, kind, snapshot, path.as_ref(), *member_kind, None)?;
                Ok(UpstreamMemberPreview {
                    upstream_path: read.upstream_path,
                    preview: read.preview.map(|(preview, _)| preview),
                })
            })
            .collect()
    }

    fn review_sides(
        &self,
        resource: &domain::resource::Resource,
        incoming_description: &str,
        incoming: &[UpstreamFile],
    ) -> Result<ReviewSides, SqliteLibraryBackendError> {
        let root = storage::canonical_resource_root(&self.data_root, &resource.id)
            .map_err(SqliteLibraryBackendError::Index)?;
        let canonical = resource
            .files
            .iter()
            .map(|file| {
                let path = storage::confined_file(&root, &file.relative_path)?;
                Ok((
                    file.relative_path.as_str(),
                    storage::read_limited(&path, storage::MAX_FILE_BYTES)?,
                    file.executable,
                ))
            })
            .collect::<Result<Vec<_>, LibraryError>>()
            .map_err(SqliteLibraryBackendError::Index)?;
        let subject = FlagSubject {
            kind: resource.kind,
            entrypoint_path: &resource.entrypoint_path,
            name: &resource.name,
            description: &resource.description,
            library_names: &[],
        };
        let current = canonical
            .iter()
            .map(|(path, content, executable)| FlagFile {
                path,
                content,
                executable: *executable,
            })
            .collect::<Vec<_>>();
        let incoming = incoming
            .iter()
            .map(|file| FlagFile {
                path: &file.path,
                content: &file.content,
                executable: file.executable,
            })
            .collect::<Vec<_>>();
        Ok(ReviewSides {
            entrypoint: resource.entrypoint_path.clone(),
            current: review_side(&subject, &resource.description, &current),
            incoming: review_side(&subject, incoming_description, &incoming),
        })
    }

    pub(super) fn retire_replaced_copies(
        &mut self,
        library: &engine::ids::LibraryId,
        mutation: &engine::mutations::LibraryMutation,
        operation: &engine::operation::OperationContext,
    ) -> Result<Vec<RetiredCopy>, SqliteLibraryBackendError> {
        let engine::mutations::LibraryMutation::InstallFromUpstream {
            kind,
            snapshot,
            reviewed,
        } = mutation
        else {
            return Ok(Vec::new());
        };
        let mut with_copies = Vec::new();
        for member in &reviewed.members {
            if let MemberChoice::Replace(resource_id) = &member.choice
                && let Some(resource) =
                    self.with_index_store(|store| store.resource(resource_id.as_str()))?
                && !resource.sources.is_empty()
            {
                with_copies.push(resource_id.clone());
            }
        }
        if with_copies.is_empty() || !self.would_install(kind, snapshot, reviewed)? {
            return Ok(Vec::new());
        }
        for resource_id in &with_copies {
            if let Some(reason) = self.copy_in_the_way(resource_id)? {
                let (change, harness) = match reason {
                    NotReplaceable::EditedIn(harness) | NotReplaceable::Linked(harness) => {
                        (engine::install_preview::CopyChange::Edited, harness)
                    }
                    NotReplaceable::OutOfReach(harness) => {
                        (engine::install_preview::CopyChange::Managed, harness)
                    }
                };
                return Err(copy_changed(resource_id, harness, change));
            }
        }
        // Recording edited copies only adds revisions holding what the copies hold, so a
        // failure here leaves nothing to undo.
        for resource_id in &with_copies {
            self.record_edited_copies(resource_id)?;
        }
        let mut retired = Vec::new();
        match self.retire_copies(library, &with_copies, operation, &mut retired) {
            Ok(()) => Ok(retired),
            Err(error) => {
                self.put_back_retired_copies(&retired);
                Err(error)
            }
        }
    }

    /// Takes every harness copy of `with_copies` out of its folder. `retired` names those that
    /// left, also when a later one can't.
    fn retire_copies(
        &mut self,
        library: &engine::ids::LibraryId,
        with_copies: &[ResourceId],
        operation: &engine::operation::OperationContext,
        retired: &mut Vec<RetiredCopy>,
    ) -> Result<(), SqliteLibraryBackendError> {
        let mut discovered =
            self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        self.apply_inventory(&mut discovered);
        let targets = discovered.targets;
        for resource_id in with_copies {
            loop {
                #[cfg(test)]
                if !retired.is_empty() {
                    self.maybe_inject_failure(crate::FailurePoint::CopyRetired)?;
                }
                let resource = self
                    .with_index_store(|store| store.resource(resource_id.as_str()))?
                    .ok_or_else(|| invalid("the replaced Resource was not found", "members"))?;
                let Some(source) = resource
                    .sources
                    .iter()
                    .find(|source| source.status != SourceStatus::Missing)
                else {
                    break;
                };
                let removed = match (
                    self.native_copy_removal(resource_id, &source.id),
                    RetiredCopy::read(resource.kind, std::path::Path::new(&source.real_path)),
                ) {
                    (Ok(Some(plan)), Ok(copy)) => {
                        match self.load_resource_deletion_metadata(resource_id) {
                            // Kitling's receipts for the copy leave with it, and come back
                            // with it.
                            Ok((_, _, _, installations)) => {
                                self.record_before_removal(source, &installations)?;
                                let until_delivered = self.held_copy(&resource, source, &targets);
                                let receipts = installations
                                    .into_iter()
                                    .filter(|receipt| {
                                        plan.artifact
                                            .installation_ids
                                            .iter()
                                            .any(|id| *id == receipt.id)
                                    })
                                    .collect();
                                let removal =
                                    engine::mutations::LibraryMutation::RemoveAvailability {
                                        plan: Box::new(plan),
                                    };
                                self.execute_mutation(library, &removal, &operation.ledger_step())
                                    .map(|result| {
                                        let copy = RetiredCopy {
                                            receipts,
                                            until_delivered,
                                            ..copy
                                        };
                                        (result, copy)
                                    })
                            }
                            Err(error) => Err(error),
                        }
                    }
                    (Ok(None), _) | (_, Err(_)) => Err(copy_changed(
                        resource_id,
                        source.harness,
                        engine::install_preview::CopyChange::Edited,
                    )),
                    (Err(error), _) => Err(error),
                };
                let (result, copy) = removed?;
                if matches!(result, engine::applications::OperationResult::Cancelled) {
                    // The install sees the same cancellation and does not run; the caller
                    // puts back what left.
                    return Ok(());
                }
                retired.push(copy);
            }
        }
        Ok(())
    }

    /// The first harness copy of `resource_id` that cannot leave its folder for a Replace with
    /// nothing lost. An agent's or command's copy edited in its harness is a single file in that
    /// harness's format, so it is never recorded as a revision and blocks the Replace.
    pub(super) fn copy_in_the_way(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<NotReplaceable>, SqliteLibraryBackendError> {
        let (resource, projects, _, _) = self.load_resource_deletion_metadata(resource_id)?;
        let recoverable = self.recoverable_digests(&resource);
        Ok(resource.sources.iter().find_map(|source| {
            // The person's own link stays theirs: replacing would remove it.
            if super::deletion::tracked_source_alias(source).is_some() {
                return Some(NotReplaceable::Linked(source.harness));
            }
            match self.source_copy_state(&resource, source, &projects, &recoverable) {
                DeletionArtifactState::Clean | DeletionArtifactState::Missing => None,
                DeletionArtifactState::Modified
                    if resource.kind == ResourceKind::Skill
                        && skill_folder(std::path::Path::new(&source.real_path)).is_some_and(
                            |folder| harnesses::folder_import::read_folder(folder).is_ok(),
                        ) =>
                {
                    None
                }
                DeletionArtifactState::Modified | DeletionArtifactState::ConfirmedChanged => {
                    Some(NotReplaceable::EditedIn(source.harness))
                }
                DeletionArtifactState::Blocked => Some(NotReplaceable::OutOfReach(source.harness)),
            }
        }))
    }

    pub(super) fn copies_hold_the_resource(
        &self,
        resource_id: &ResourceId,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let (resource, projects, _, _) = self.load_resource_deletion_metadata(resource_id)?;
        let bundle = self.rendering_bundle(&resource);
        Ok(resource.sources.iter().all(|source| {
            let rendered = bundle
                .as_ref()
                .and_then(|bundle| rendered_copy_digest(&resource, bundle, source));
            matches!(
                self.source_copy_state(&resource, source, &projects, rendered.as_slice()),
                DeletionArtifactState::Clean | DeletionArtifactState::Missing
            )
        }))
    }

    fn would_install(
        &self,
        kind: &UpstreamSourceKind,
        snapshot: &UpstreamSnapshot,
        reviewed: &ReviewedUpstream,
    ) -> Result<bool, SqliteLibraryBackendError> {
        if reviewed.check_source(kind, None).is_err()
            || reviewed.check_snapshot(snapshot).is_err()
            || self.with_projection_index_store(|store| store.has_upstream_source_of_kind(kind))?
        {
            return Ok(false);
        }
        let Ok(project) = self.install_project(
            reviewed.project_id.as_deref(),
            reviewed.request_id.as_deref(),
        ) else {
            return Ok(false);
        };
        let (members, _) = self.read_members(kind, snapshot, project.as_ref())?;
        Ok(!members.is_empty() && reviewed.check_members(&previews(members.iter())).is_ok())
    }

    fn record_edited_copies(
        &self,
        resource_id: &ResourceId,
    ) -> Result<(), SqliteLibraryBackendError> {
        let (mut resource, projects, _, _) = self.load_resource_deletion_metadata(resource_id)?;
        if resource.kind != ResourceKind::Skill {
            return Ok(());
        }
        // Recomputed only after a recorded copy adds a revision.
        let mut recoverable = self.recoverable_digests(&resource);
        for source in resource.sources.clone() {
            if self.source_copy_state(&resource, &source, &projects, &recoverable)
                != engine::insights::deletion::DeletionArtifactState::Modified
            {
                continue;
            }
            let Some(Ok(copy)) = skill_folder(std::path::Path::new(&source.real_path))
                .map(harnesses::folder_import::read_folder)
            else {
                return Err(copy_changed(
                    resource_id,
                    source.harness,
                    engine::install_preview::CopyChange::Edited,
                ));
            };
            resource = ResourceAuthoring::default().record_copy_revision(
                &self.data_root,
                resource_id.as_str(),
                resource.bundle_digest.as_str(),
                (&source, storage::authoring::CopyOrigin::Adopted),
                imported_folder(&copy).files,
            )?;
            recoverable = self.recoverable_digests(&resource);
        }
        Ok(())
    }

    pub(super) fn install_from_upstream(
        &self,
        kind: &UpstreamSourceKind,
        snapshot: &UpstreamSnapshot,
        reviewed: &ReviewedUpstream,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let identity = kind.identity();
        reviewed
            .check_source(kind, None)
            .and_then(|()| reviewed.check_snapshot(snapshot))
            .map_err(|error| review_error(&error, &identity))?;
        // A source already added says so before its members' names are judged (they are taken
        // by that source's own members). Checked again under the Library lock.
        if self.with_projection_index_store(|store| store.has_upstream_source_of_kind(kind))? {
            return Err(SqliteLibraryBackendError::Authoring(
                domain::upstream::SourceAlreadyAdded { identity }.into(),
            ));
        }
        // Into a trusted Project the request (if any) was filed for, or user scope; the preview
        // is read for that scope, so a deselected Target is one the user saw.
        let project = self.install_project(
            reviewed.project_id.as_deref(),
            reviewed.request_id.as_deref(),
        )?;
        let (members, _) = self.read_members(kind, snapshot, project.as_ref())?;
        if members.is_empty() {
            return Err(invalid(
                engine::install_preview::NOTHING_TO_INSTALL,
                "members",
            ));
        }
        reviewed
            .check_members(&previews(members.iter()))
            .map_err(|error| review_error(&error, &identity))?;
        let mut install_members = Vec::with_capacity(members.len());
        for member in members {
            let reviewed_member = reviewed
                .member(member.upstream_path.as_ref())
                .ok_or_else(|| invalid("a member was not reviewed", "members"))?;
            let review = &reviewed_member.review;
            if reviewed_member.choice == MemberChoice::Skip {
                continue;
            }
            let (preview, bundle) = member
                .preview
                .map_err(|refusal| invalid(refusal.to_string(), "members"))?;
            if let Some(unknown) = review.excluded_target_ids.iter().find(|target| {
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
            let folder = imported_folder(&bundle);
            install_members.push(UpstreamInstallMember {
                upstream_path: member.upstream_path,
                folder,
                expected_digest: preview.bundle_digest,
                allowed: review.allowed.clone(),
                declined: review.declined.clone(),
                excluded_targets: review.excluded_target_ids.clone(),
                becomes: match &reviewed_member.choice {
                    MemberChoice::Link(resource_id) => MemberResource::Link(resource_id.clone()),
                    MemberChoice::Replace(resource_id) => {
                        MemberResource::Replace(resource_id.clone())
                    }
                    MemberChoice::InstallAs(slug) => MemberResource::NewAs(slug.clone()),
                    MemberChoice::Install | MemberChoice::Skip => MemberResource::New,
                },
            });
        }
        let source_id = UpstreamSourceId::try_new(format!("source-{}", uuid::Uuid::new_v4()))
            .map_err(|error| SqliteLibraryBackendError::Authoring(error.into()))?;
        // Every member the user answered, installed or skipped, is known: neither is offered
        // as new by a later update.
        let answered = reviewed
            .members
            .iter()
            .map(|member| member.upstream_path.clone())
            .collect::<Vec<_>>();
        let (resources, replaced) = ResourceAuthoring::default().install_from_upstream(
            &self.data_root,
            UpstreamInstallInput {
                source_id: source_id.clone(),
                kind: kind.clone(),
                pin: snapshot.pin(),
                members: install_members,
                request_id: reviewed.request_id.clone(),
                approved_at_ms: now_ms(),
                project_id: reviewed.project_id.clone(),
            },
        )?;
        // Machine-local and best effort, like following the marketplace: the install stands.
        if let Err(error) =
            self.with_index_store(|store| store.record_known_members(source_id.as_str(), &answered))
        {
            tracing::warn!(%error, "could not record the members an install answered");
        }
        committed(source_id, &resources, replaced)
    }

    pub(super) fn add_upstream_members(
        &self,
        source_id: &UpstreamSourceId,
        snapshot: &UpstreamSnapshot,
        reviewed: &ReviewedUpstream,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        if reviewed.request_id.is_some() {
            return Err(invalid("adding members answers no proposal", "requestId"));
        }
        let stored = self.stored_source(source_id)?;
        reviewed
            .check_source(&stored.kind, Some(&stored.pin))
            .and_then(|()| reviewed.check_snapshot(snapshot))
            .map_err(|error| review_error(&error, source_id.as_str()))?;
        if snapshot.pin() != stored.pin {
            return Err(review_error(
                &InstallReviewError::SourceChanged,
                source_id.as_str(),
            ));
        }
        if stored.members.len() + reviewed.members.len() > domain::upstream::MAX_UPSTREAM_MEMBERS {
            return Err(invalid(
                format!(
                    "A source may hold at most {} Resources",
                    domain::upstream::MAX_UPSTREAM_MEMBERS
                ),
                "members",
            ));
        }
        let kinds = Self::member_kinds(&stored.kind, snapshot)?;
        let offered = self.new_members(&stored, &stored.kind, snapshot, &kinds)?;
        let library = self.preview_library()?;
        let mut reads = Vec::with_capacity(reviewed.members.len());
        for member in &reviewed.members {
            let Some((path, member_kind)) = kinds.iter().find(|(path, _)| {
                path == &member.upstream_path
                    && offered.iter().any(|offer| &offer.upstream_path == path)
            }) else {
                return Err(review_error(
                    &InstallReviewError::SourceChanged,
                    source_id.as_str(),
                ));
            };
            reads.push(self.read_member(
                &library,
                &stored.kind,
                snapshot,
                path.as_ref(),
                *member_kind,
                None,
            )?);
        }
        // Each added member is answered as an install answers it.
        let as_install = ReviewedUpstream {
            base_pin: None,
            ..reviewed.clone()
        };
        as_install
            .check_members(&previews(reads.iter()))
            .map_err(|error| review_error(&error, source_id.as_str()))?;
        let mut members = Vec::with_capacity(reads.len());
        for read in reads {
            let answered = as_install
                .member(read.upstream_path.as_ref())
                .ok_or_else(|| invalid("a member was not reviewed", "members"))?;
            let review = &answered.review;
            let (preview, bundle) = read
                .preview
                .map_err(|refusal| invalid(refusal.to_string(), "members"))?;
            members.push(UpstreamInstallMember {
                upstream_path: read.upstream_path,
                folder: imported_folder(&bundle),
                expected_digest: preview.bundle_digest,
                allowed: review.allowed.clone(),
                declined: review.declined.clone(),
                excluded_targets: review.excluded_target_ids.clone(),
                becomes: match &answered.choice {
                    MemberChoice::InstallAs(slug) => MemberResource::NewAs(slug.clone()),
                    _ => MemberResource::New,
                },
            });
        }
        let resources = ResourceAuthoring::default().add_upstream_members(
            &self.data_root,
            storage::authoring::upstream::added_members::UpstreamAddInput {
                source_id: source_id.clone(),
                pin: stored.pin,
                members,
                approved_at_ms: now_ms(),
            },
        )?;
        committed(source_id.clone(), &resources, Vec::new())
    }

    pub(super) fn resolve_upstream(
        &self,
        source_id: &UpstreamSourceId,
        snapshot: &UpstreamSnapshot,
        resolutions: &[UpstreamMemberResolution],
        reviewed: &ReviewedUpstream,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        if reviewed.request_id.is_some() {
            return Err(invalid("an update answers no proposal", "requestId"));
        }
        let stored = self.stored_source(source_id)?;
        // Change source folder reviews the same repository at another folder: the review names
        // the new kind, which may differ from the stored one only in its path.
        let repoint = (reviewed.kind != stored.kind).then(|| reviewed.kind.clone());
        if repoint
            .as_ref()
            .is_some_and(|kind| !kind.is_relocation_of(&stored.kind))
        {
            return Err(review_error(
                &InstallReviewError::SourceChanged,
                source_id.as_str(),
            ));
        }
        let kind = repoint.clone().unwrap_or_else(|| stored.kind.clone());
        reviewed
            .check_source(&kind, Some(&stored.pin))
            .and_then(|()| reviewed.check_snapshot(snapshot))
            .map_err(|error| review_error(&error, source_id.as_str()))?;
        let kinds = Self::member_kinds(&kind, snapshot)?;
        let library = self.preview_library()?;
        let mut reads = Vec::with_capacity(stored.members.len());
        let mut deleted = Vec::new();
        for member in &stored.members {
            let stored_kind = self.stored_member_kind(&member.resource_id)?;
            let read = self.read_member(
                &library,
                &kind,
                snapshot,
                member.upstream_path.as_ref(),
                Self::member_kind(&kinds, member.upstream_path.as_ref(), stored_kind),
                None,
            )?;
            if matches!(read.preview, Err(InstallRefusal::NothingToInstall)) {
                deleted.push(member.resource_id.clone());
            } else {
                reads.push((member.resource_id.clone(), read));
            }
        }
        reviewed
            .check_members(&previews(reads.iter().map(|(_, read)| read)))
            .map_err(|error| review_error(&error, source_id.as_str()))?;
        // The same rows the review showed: a flagged row is never taken with the rest of the
        // unit, whatever the caller sent.
        let plan = self.plan_members(&stored, &kind, snapshot)?;
        let mut members = Vec::with_capacity(reads.len());
        for (resource_id, read) in reads {
            let resolution = resolutions
                .iter()
                .find(|resolution| resolution.resource_id == resource_id)
                .ok_or_else(|| invalid("every member needs a resolution", "members"))?;
            let update = plan
                .members
                .iter()
                .find(|update| update.resource_id == resource_id)
                .ok_or_else(|| invalid("every member needs a plan", "members"))?;
            let decisions = member_decisions(update, &resolution.answers)
                .map_err(|error| invalid(remote_text(&error.to_string()), "decisions"))?;
            let (allowed, declined) =
                reviewed
                    .member(read.upstream_path.as_ref())
                    .map_or_default(|member| {
                        (
                            member.review.allowed.clone(),
                            member.review.declined.clone(),
                        )
                    });
            let (_, bundle) = read
                .preview
                .map_err(|refusal| invalid(refusal.to_string(), "members"))?;
            members.push(UpstreamResolveMember {
                resource_id,
                precondition: resolution.precondition.clone(),
                decisions,
                incoming: imported_folder(&bundle).files,
                allowed,
                declined,
            });
        }
        if resolutions.len() != members.len() {
            return Err(invalid("a resolution names no member", "members"));
        }
        let resources = ResourceAuthoring::default().resolve_upstream(
            &self.data_root,
            UpstreamResolveInput {
                source_id: source_id.clone(),
                base_pin: stored.pin,
                pin: snapshot.pin(),
                members,
                deleted,
                approved_at_ms: now_ms(),
                repoint,
            },
        )?;
        committed(source_id.clone(), &resources, Vec::new())
    }

    pub(super) fn remove_upstream_source(
        &self,
        source_id: &UpstreamSourceId,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let resource_ids =
            storage::authoring::upstream::remove_upstream_source(&self.data_root, source_id)?;
        Ok(MutationOutcome::UpstreamSourceRemoved {
            source_id: source_id.clone(),
            resource_ids: resource_ids.into_boxed_slice(),
        })
    }

    pub(super) fn set_upstream_updates(
        &self,
        resource_id: &ResourceId,
        updates: engine::upstream::FollowUpdates,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        storage::authoring::upstream::set_upstream_updates(&self.data_root, resource_id, updates)?;
        Ok(MutationOutcome::UpstreamUpdatesSet {
            resource_id: resource_id.clone(),
        })
    }

    pub(super) fn use_source_version(
        &self,
        resource_id: &ResourceId,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let (source_id, resource) = ResourceAuthoring::default().use_source_version(
            &crate::RULES,
            &self.data_root,
            resource_id,
        )?;
        committed(source_id, resource.as_slice(), Vec::new())
    }

    pub(super) fn stop_upstream_updates(
        &self,
        resource_id: &ResourceId,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        storage::authoring::upstream::stop_upstream_updates(&self.data_root, resource_id)?;
        Ok(MutationOutcome::UpstreamUpdatesStopped {
            resource_id: resource_id.clone(),
        })
    }
}

pub(super) fn skill_folder(path: &std::path::Path) -> Option<&std::path::Path> {
    if path.is_dir() {
        Some(path)
    } else {
        path.parent()
    }
}

/// Its detail is typed ([`engine::install_preview::COPY_CHANGED`]), so the app can name the
/// skill and harness.
fn copy_changed(
    resource_id: &ResourceId,
    harness: domain::harness::HarnessId,
    change: engine::install_preview::CopyChange,
) -> SqliteLibraryBackendError {
    SqliteLibraryBackendError::Authoring(
        ConflictError::new(
            engine::install_preview::copy_changed_detail(harness, resource_id, change),
            resource_id.as_str(),
        )
        .into(),
    )
}

/// A receipt for a copy, and where it is: discovered now, so the Library may not have it yet.
#[derive(Debug)]
struct HeldCopy {
    receipt: domain::installation::InstallationReceipt,
    target: domain::installation::HarnessTarget,
}

/// A harness copy a Replace took out of its folder, held so it can be put back as it was
/// should the install not go through.
#[derive(Debug)]
pub(super) struct RetiredCopy {
    root: std::path::PathBuf,
    files: Vec<(std::path::PathBuf, Vec<u8>, std::fs::Permissions)>,
    receipts: Vec<domain::installation::InstallationReceipt>,
    /// Says the person's own copy is Kitling's, once their Replace went through.
    until_delivered: Option<HeldCopy>,
}

impl RetiredCopy {
    pub(super) fn read(kind: ResourceKind, path: &std::path::Path) -> std::io::Result<Self> {
        let root = if kind == ResourceKind::Skill {
            skill_folder(path).unwrap_or(path)
        } else {
            path
        };
        let mut files = Vec::new();
        collect_copy_files(root, &mut files)?;
        Ok(Self {
            root: root.to_path_buf(),
            files,
            receipts: Vec::new(),
            until_delivered: None,
        })
    }

    /// Writes the files back with their bytes and permissions, never over or among anything put
    /// there since.
    fn put_back(&self) -> std::io::Result<()> {
        use std::io::Write as _;
        let free = match std::fs::symlink_metadata(&self.root) {
            Ok(metadata) => metadata.is_dir() && std::fs::read_dir(&self.root)?.next().is_none(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(error) => return Err(error),
        };
        if !free {
            return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
        }
        for (path, content, permissions) in &self.files {
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)?;
            }
            let mut file = std::fs::File::create_new(path)?;
            file.write_all(content)?;
            file.set_permissions(permissions.clone())?;
        }
        Ok(())
    }
}

fn collect_copy_files(
    path: &std::path::Path,
    files: &mut Vec<(std::path::PathBuf, Vec<u8>, std::fs::Permissions)>,
) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            collect_copy_files(&entry?.path(), files)?;
        }
    } else if metadata.is_file() {
        files.push((
            path.to_path_buf(),
            std::fs::read(path)?,
            metadata.permissions(),
        ));
    } else {
        return Err(std::io::Error::other("a harness copy holds a link"));
    }
    Ok(())
}

impl SqliteLibraryBackend {
    /// What makes `source`, the person's own copy of `resource`, a copy Kitling may move, as
    /// [`Self::hold_until_delivered`] needs it. `None` where nothing will be delivered in its
    /// place, or where the person's own link leads to it.
    fn held_copy(
        &self,
        resource: &domain::resource::Resource,
        source: &domain::resource::NativeSourceRef,
        targets: &[domain::installation::HarnessTarget],
    ) -> Option<HeldCopy> {
        let logical = super::source_reconciliation::logical_artifact_path(&source.logical_path);
        let found = std::path::Path::new(&logical);
        if std::fs::symlink_metadata(found)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
        let resolved = found.canonicalize().ok()?;
        // The copy as its Target spells it, whose own path may lead through a link.
        let (target, root) = targets
            .iter()
            .filter(|target| {
                target.harness == source.harness
                    && target.scope == source.scope
                    && target.project_id == source.project_id
            })
            .find_map(|target| {
                let folder = target.install_root(resource.kind);
                let within = resolved.strip_prefix(folder.canonicalize().ok()?).ok()?;
                Some((target, folder.join(within)))
            })?;
        if !self
            .harness_configuration
            .is_active(target.harness, &self.harness_environment)
        {
            return None;
        }
        let single_file = root.is_file();
        let files = harnesses::folder_import::read_copy(&root)
            .ok()?
            .into_iter()
            .filter(|file| {
                !harnesses::leftovers::is_leftover(std::path::Path::new(
                    &file.manifest.relative_path,
                ))
            })
            .map(|file| {
                let path = if single_file {
                    root.clone()
                } else {
                    root.join(&file.manifest.relative_path)
                };
                domain::installation::ReceiptFile {
                    relative_path: file.manifest.relative_path,
                    absolute_path: path.to_string_lossy().into_owned(),
                    digest: file.manifest.digest,
                    executable: file.manifest.executable,
                }
            })
            .collect::<Vec<_>>();
        let absolute_path = files
            .iter()
            .find(|file| file.relative_path.ends_with("SKILL.md"))
            .or_else(|| files.first())?
            .absolute_path
            .clone();
        let receipt = domain::installation::InstallationReceipt {
            id: domain::identifiers::InstallationId::try_new(uuid::Uuid::new_v4().to_string())
                .ok()?,
            resource_id: resource.id.clone(),
            target_id: target.id.clone(),
            harness: target.harness,
            scope: target.scope,
            target_label: target.label.clone(),
            absolute_path,
            artifact_root: root.to_string_lossy().into_owned(),
            digest: super::former_copies::receipt_digest(&files),
            files,
            installed_at: chrono::Utc::now().to_rfc3339(),
            status: domain::installation::InstallationStatus::InSync,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        };
        Some(HeldCopy {
            receipt,
            target: target.clone(),
        })
    }

    /// Puts each replaced copy back as Kitling's own. Its delivery writes what replaces it and
    /// checks that before the old copy leaves, so a harness is never without the item while the
    /// delivery waits its turn. A copy with nothing to replace it stays out.
    pub(super) fn hold_until_delivered(
        &self,
        library: &engine::ids::LibraryId,
        retired: Vec<RetiredCopy>,
        operation: &engine::operation::OperationContext,
    ) {
        let (own, theirs): (Vec<_>, Vec<_>) = retired
            .into_iter()
            .filter(|copy| {
                copy.receipts
                    .iter()
                    .all(|receipt| receipt.linked_alias.is_none())
            })
            .partition(|copy| !copy.receipts.is_empty());
        self.put_back_retired_copies(&own);
        for mut copy in theirs {
            let Some(held) = copy.until_delivered.take() else {
                continue;
            };
            copy.files.retain(|(path, _, _)| {
                path.strip_prefix(&copy.root)
                    .is_ok_and(|path| !harnesses::leftovers::is_leftover(path))
            });
            let result = self
                .will_deliver(library, &held, operation)
                .and_then(|will_deliver| {
                    if will_deliver {
                        self.hold_copy(&copy, held)
                    } else {
                        Ok(())
                    }
                });
            if let Err(error) = result {
                tracing::warn!(%error, "a replaced harness copy could not be held until its delivery");
            }
        }
    }

    /// Whether the next delivery writes the item where `held` is, by the rule a pass goes by.
    fn will_deliver(
        &self,
        library: &engine::ids::LibraryId,
        held: &HeldCopy,
        operation: &engine::operation::OperationContext,
    ) -> Result<bool, SqliteLibraryBackendError> {
        use engine::applications::OperationResult;
        let OperationResult::Completed(detail) =
            self.read_reviewed_detail(library, &held.receipt.resource_id, operation)?
        else {
            return Ok(false);
        };
        let Some(target) = detail
            .targets
            .iter()
            .find(|target| target.id == held.target.id)
        else {
            return Ok(false);
        };
        Ok(
            engine::target_application::automatic_target_is_eligible(&detail, target)
                && !engine::target_application::served_through_a_reader(
                    &detail,
                    target,
                    &self.active_harnesses(),
                    harnesses::inventory::skill_folder_readers,
                ),
        )
    }

    fn hold_copy(
        &self,
        copy: &RetiredCopy,
        HeldCopy { receipt, target }: HeldCopy,
    ) -> Result<(), SqliteLibraryBackendError> {
        let _session = LibraryWriteSession::acquire(&self.data_root)?;
        self.with_authoritative_index_store_locked(|store| {
            let snapshot = store.authoritative_metadata_snapshot()?;
            // Another of the item's copies is there already.
            if snapshot.installation_receipts.iter().any(|current| {
                current.resource_id == receipt.resource_id && current.target_id == receipt.target_id
            }) {
                return Ok(());
            }
            let Some(resource) = snapshot
                .resources
                .iter()
                .find(|resource| resource.id == receipt.resource_id)
            else {
                return Ok(());
            };
            copy.put_back().map_err(|source| LibraryError::Write {
                path: copy.root.clone(),
                source,
            })?;
            store
                .record_installation_authoritative(
                    receipt,
                    &target,
                    &storage::authoring::InstallationPrecondition {
                        expected_bundle_digest: resource.bundle_digest.to_string(),
                        expected_target_root: target.root_path.clone(),
                    },
                )
                .map(drop)
        })
    }

    /// Puts back each copy whose place is still free, with its receipts. The write session is held
    /// throughout, so no other writer's change is undone. What cannot be put back is logged.
    pub(super) fn put_back_retired_copies(&self, copies: &[RetiredCopy]) {
        if copies.is_empty() {
            return;
        }
        let session = LibraryWriteSession::acquire(&self.data_root);
        let mut receipts = Vec::new();
        for copy in copies {
            match copy.put_back() {
                Ok(()) => receipts.extend(&copy.receipts),
                Err(error) => {
                    tracing::warn!(%error, "a harness copy a Replace took out could not be put back");
                }
            }
        }
        if receipts.is_empty() {
            return;
        }
        let restored = session
            .map_err(SqliteLibraryBackendError::from)
            .and_then(|_session| {
                self.with_authoritative_index_store_locked(|store| {
                    let mut snapshot = store.authoritative_metadata_snapshot()?;
                    receipts.retain(|receipt| {
                        !snapshot
                            .installation_receipts
                            .iter()
                            .any(|current| current.id == receipt.id)
                    });
                    snapshot
                        .installation_receipts
                        .extend(receipts.into_iter().cloned());
                    store.publish_authoritative_receipts(&snapshot, "replace-put-back")
                })
            });
        if let Err(error) = restored {
            tracing::warn!(%error, "a receipt a Replace took out could not be put back");
        }
    }
}
