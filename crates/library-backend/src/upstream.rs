//! Upstream sources for the `SQLite` backend: reads, reviewed installs and resolves, and
//! stopping updates.
//!
//! Every member folder of a snapshot is read through the same entry checks and frontmatter rules
//! as a folder on disk (`harnesses::folder_import::read_upstream`) and previewed with the
//! same install preview. Install and resolve re-read the snapshot, recompute its digest, rebuild
//! every preview, and refuse anything that differs from what the user reviewed.

use super::{
    SqliteLibraryBackend, SqliteLibraryBackendError,
    deletion::rendered_copy_digest,
    folder_install::{folder_refusal, imported_folder},
};
use domain::library::{LibrarySnapshot, Project};
use domain::resource::{ResourceKind, SourceStatus};
use domain::{
    errors::{ConflictError, ValidationError},
    identifiers::{BundleDigest, ResourceId, UpstreamSourceId},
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
        AuthoringError, ResourceAuthoring,
        upstream::{
            MemberResource, UpstreamInstallInput, UpstreamInstallMember, UpstreamResolveInput,
            UpstreamResolveMember, upstream_baseline_manifest,
        },
    },
    library_store::{file_approvals::now_ms, upstream_sources::StoredUpstreamSource},
};

/// One member folder of a snapshot, read for install: its preview and the files behind it.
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

/// The name a member is known by when its frontmatter names nothing: its folder, or for a
/// source path itself, the last segment of that path or of the repository.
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

/// The previews of `reads`, as a review is checked against them.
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

/// The outcome of an install or resolve that committed `resources`; `replaced`, the Resources
/// an install's Replace took over.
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

/// The files of the member at `path` of a snapshot of `kind`, relative to the member: a
/// plugin's member as its layout reads it (a plugin of one root skill without the plugin's own
/// components), any other member folder as it is.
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

impl SqliteLibraryBackend {
    /// The kind of the member Resource `resource_id`.
    fn stored_member_kind(
        &self,
        resource_id: &ResourceId,
    ) -> Result<ResourceKind, SqliteLibraryBackendError> {
        self.with_index_store(|store| store.resource_with_files(resource_id.as_str()))?
            .map(|(resource, _)| resource.kind)
            .ok_or_else(|| {
                SqliteLibraryBackendError::Index(LibraryError::NotFound(format!(
                    "resource {resource_id} was not found"
                )))
            })
    }

    /// The stored source `source_id`.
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

    /// Reads the member `path` of `snapshot` for install, with its preview against `library`
    /// ([`Self::preview_library`]): a skill folder, or a plugin's agent or command file.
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
            Some(kind),
            project,
        )?;
        Ok(MemberRead {
            upstream_path: path.cloned(),
            preview: Ok((preview, bundle)),
        })
    }

    /// The members a snapshot of `kind` holds, with their kinds: every skill folder of a git
    /// source or pick; a plugin's skills, agents, and commands (`harnesses::marketplace`).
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

    /// The kind of the stored member at `path` in `snapshot`: as the snapshot lists it, else
    /// the kind of the Library Resource it is (`stored`), so a member the snapshot no longer
    /// lists is still read as what it is.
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

    /// The members among `folders` of a source of `kind` that this Library published itself
    /// ("Yours"), each with the Resource that published it.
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

    /// Reads every member of a snapshot for install, leaving out the Library's own published
    /// skills, which are returned instead.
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
        // One Library read serves every member.
        let library = self.preview_library()?;
        let reads = folders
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
        Ok((reads, yours))
    }

    /// What installing `snapshot` as a new source of `kind` would do, into the trusted Project
    /// `project_id` or user scope.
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

    /// Answers one upstream read.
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
            UpstreamQuery::ProjectTargets {
                project_id,
                resource_ids,
            } => UpstreamAnswer::ProjectTargets(self.project_targets(project_id, resource_ids)?),
        })
    }

    /// A source with each member's name and whether its Library copy differs from the baseline
    /// (from the three-way plan with no incoming change; a baseline that cannot be read shows
    /// as unknown).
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
        Ok(UpstreamSourceStatus {
            identity: stored.kind.identity(),
            source: stored.source(),
            members,
            last_check,
        })
    }

    /// The three-way plan of every member against `snapshot` read as `kind`: the stored kind,
    /// or one it may relocate to, as the resolve reads it.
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

    /// The plan of every member of `stored` against `snapshot` read as `kind` (another folder
    /// for Change source folder), with what each side holds that a reviewer must look at.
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
                    SqliteLibraryBackendError::Index(LibraryError::Conflict(format!(
                        "resource {} has no head",
                        member.resource_id
                    )))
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

    /// The members of `snapshot` (its `kinds`) that `stored` does not follow yet and this
    /// machine has never answered, such as a skill added upstream since the install, with their
    /// previews. A known folder (installed, skipped, added, deleted, or no longer followed) and
    /// the Library's own published skills are left out. Never installed by a resolve.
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

    /// What the Library copy of `resource` and the `incoming` files hold that a reviewer must
    /// look at, both judged as the Library Resource.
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

    /// Before an install whose members Replace Resources with harness copies: those copies
    /// leave their folders, since a Resource that follows a source has one baseline in charge
    /// (the source's), and a copy left behind would be found and adopted again as another
    /// Resource. A copy holding files the Library has no revision of (the person edited it in
    /// their harness folder) is first recorded as the Resource's newest revision, so nothing of
    /// it is lost; each copy, then one the Library can give back, is removed through a reviewed
    /// availability removal, as Move into Kitling removes one. Delivery brings the replaced
    /// Resource back to every harness once it installs.
    ///
    /// Nothing runs unless the review would install as it is and every copy of every replaced
    /// Resource can leave ([`Self::copies_can_leave`]), so a copy that would refuse the install
    /// refuses it before any other copy has left. Each removal is its own commit, so should one
    /// still fail, the copies already removed are put back; the returned copies are put back
    /// by the caller if the install itself then does not go through
    /// ([`put_back_retired_copies`]), so no Resource is left without both its copies and the
    /// new files.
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
        for resource_id in &with_copies {
            loop {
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
                                    .map(|result| (result, RetiredCopy { receipts, ..copy }))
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
                match removed {
                    Ok((engine::applications::OperationResult::Cancelled, _)) => {
                        // The install sees the same cancellation and does not run; the caller
                        // puts back what left.
                        return Ok(retired);
                    }
                    Ok((_, copy)) => retired.push(copy),
                    Err(error) => {
                        self.put_back_retired_copies(&retired);
                        return Err(error);
                    }
                }
            }
        }
        Ok(retired)
    }

    /// The first harness copy of `resource_id` that cannot leave its folder for a Replace with
    /// nothing lost, as the reason the Resource cannot be replaced; `None` when every copy can.
    /// A copy can leave when it holds content the Library can give back (its files, or what
    /// Kitling renders from them for that harness), is already gone, or is a skill folder that
    /// reads, which is first recorded as a revision. An agent's or command's copy edited in its
    /// harness is a single file in that harness's own format, so it is never recorded; the
    /// Resource then cannot be replaced (the review offers Keep yours only, saying where it was
    /// edited) until the copy is back in step.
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

    /// Whether every harness copy of `resource_id` holds the Resource as it is now: its own
    /// files, or what Kitling renders from them for that copy's harness (an older version does
    /// not count). A copy that is already gone holds nothing to lose.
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

    /// Whether `reviewed` installs `snapshot` of `kind` as it is: the checks the install itself
    /// makes, read without writing anything.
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

    /// Records each harness copy of `resource_id` that holds files the Library has no revision
    /// of as the Resource's newest revision, adopted from that copy. Only a skill's copy, a
    /// folder read like any skill folder, is recorded ([`Self::copies_can_leave`] refuses any
    /// other edited copy first).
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

    /// Installs a reviewed snapshot as a new source.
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

    /// Adds new members of a source at its own pin, as the user reviewed them: each becomes a
    /// new Resource that follows the source.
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
            let review = &as_install
                .member(read.upstream_path.as_ref())
                .ok_or_else(|| invalid("a member was not reviewed", "members"))?
                .review;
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
                becomes: MemberResource::New,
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

    /// Resolves a reviewed update of a whole source.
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
        for member in &stored.members {
            let stored_kind = self.stored_member_kind(&member.resource_id)?;
            reads.push((
                member.resource_id.clone(),
                self.read_member(
                    &library,
                    &kind,
                    snapshot,
                    member.upstream_path.as_ref(),
                    Self::member_kind(&kinds, member.upstream_path.as_ref(), stored_kind),
                    None,
                )?,
            ));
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
                approved_at_ms: now_ms(),
                repoint,
            },
        )?;
        committed(source_id.clone(), &resources, Vec::new())
    }

    /// Removes an upstream source; its Resources stay, without updates.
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

    /// The trusted Project `project_id`'s Targets that would receive any of `resource_ids`, as
    /// an install into it lists them.
    fn project_targets(
        &self,
        project_id: &str,
        resource_ids: &[ResourceId],
    ) -> Result<Vec<engine::install_preview::PreviewTarget>, SqliteLibraryBackendError> {
        let project = self.install_project(Some(project_id), None)?;
        let mut snapshot =
            self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        self.apply_inventory(&mut snapshot);
        let kinds = snapshot
            .resources
            .iter()
            .filter(|resource| {
                resource_ids
                    .iter()
                    .any(|resource_id| resource_id.as_str() == resource.id.as_str())
            })
            .map(|resource| resource.kind)
            .collect::<Vec<_>>();
        Ok(self.preview_targets(&snapshot, project.as_ref(), |target| {
            kinds.iter().any(|kind| target.supports_kind(*kind))
        }))
    }

    /// Pauses or resumes one Resource's updates from its source.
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

    /// Takes the update one Resource did not take: its source's files at the pin.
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

    /// Stops one Resource following its source.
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

/// The folder of a skill's harness copy: the copy's path, or the folder of its `SKILL.md`.
pub(super) fn skill_folder(path: &std::path::Path) -> Option<&std::path::Path> {
    if path.is_dir() {
        Some(path)
    } else {
        path.parent()
    }
}

/// The refusal when a replaced Resource's harness copy (the one in `harness`) changed since the
/// review, or cannot leave its folder (`change` says which). Its detail is typed
/// ([`engine::install_preview::COPY_CHANGED`]), so the app can name the skill and harness.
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

/// A harness copy a Replace took out of its folder, held so it can be put back as it was
/// should the install not go through.
#[derive(Debug)]
pub(super) struct RetiredCopy {
    /// Every file of the copy at its own path, with its bytes and permissions.
    files: Vec<(std::path::PathBuf, Vec<u8>, std::fs::Permissions)>,
    /// Kitling's receipts for the copy, when Kitling also delivered it, which left with it.
    receipts: Vec<domain::installation::InstallationReceipt>,
}

impl RetiredCopy {
    /// Reads the copy at `path`: a skill's whole folder, or any other kind's one file. A link
    /// or anything else that is not a plain file is refused, since it could not be put back.
    fn read(kind: ResourceKind, path: &std::path::Path) -> std::io::Result<Self> {
        let root = if kind == ResourceKind::Skill {
            skill_folder(path).unwrap_or(path)
        } else {
            path
        };
        let mut files = Vec::new();
        collect_copy_files(root, &mut files)?;
        Ok(Self {
            files,
            receipts: Vec::new(),
        })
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
    /// Writes `copies` back where they were, each file with its bytes and permissions, and
    /// records again the receipts Kitling held for them, so the Replace that took them out
    /// leaves nothing missing when it does not go through. The next look at the harness
    /// folders finds the copies again. A copy or receipt that cannot be put back is logged.
    pub(super) fn put_back_retired_copies(&self, copies: &[RetiredCopy]) {
        for (path, content, permissions) in copies.iter().flat_map(|copy| &copy.files) {
            let written = path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(path, content))
                .and_then(|()| std::fs::set_permissions(path, permissions.clone()));
            if let Err(error) = written {
                tracing::warn!(%error, "a harness copy a Replace took out could not be put back");
            }
        }
        let receipts = copies
            .iter()
            .flat_map(|copy| &copy.receipts)
            .collect::<Vec<_>>();
        if receipts.is_empty() {
            return;
        }
        let restored = self.with_authoritative_index_store_locked(|store| {
            let mut snapshot = store.authoritative_metadata_snapshot()?;
            for receipt in &receipts {
                if !snapshot
                    .installation_receipts
                    .iter()
                    .any(|current| current.id == receipt.id)
                {
                    snapshot.installation_receipts.push((*receipt).clone());
                }
            }
            store.publish_authoritative_snapshot(&snapshot, "replace-put-back")
        });
        if let Err(error) = restored {
            tracing::warn!(%error, "a receipt a Replace took out could not be put back");
        }
    }
}
