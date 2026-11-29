//! Creating, updating, importing, and assigning canonical resources.

use super::bundle_transaction::{commit, commit_metadata, commit_with_meta, read_bundle};
use super::fs_support::{io_error, read_limited_authoring};
use super::validation::{validate_content, validate_generated};
use super::write_session::{current_resource_head, hydrate_for_write, load_for_write};
use super::{
    AuthoringError, Clock, IdGenerator, LibraryWriteSession, MAX_NAME_BYTES, ResourceAuthoring,
    plans, project_paths_equivalent,
};
use crate::library_store::RevisionOrigins;
use crate::library_store::agent_lookup::{CreateIdempotencyRecord, create_idempotency_meta};
use domain::{
    errors::{ConflictError, NotFoundError, ValidationError},
    inputs::{AddProjectInput, CreateResourceInput, ImportResourceInput, UpdateResourceInput},
    installation::InstallationStatus,
    library::{LibrarySnapshot, Project},
    lineage::Precondition,
    resource::{InvocationPolicy, Resource, ResourceKind, ResourceOrigin, ResourceTransition},
    revision::RevisionOrigin,
};
use std::fs;
use std::path::{Path, PathBuf};

impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    #[must_use]
    pub const fn new(ids: I, clock: C) -> Self {
        Self {
            ids,
            clock,
            copy_equivalence: None,
            command_copy_equivalence: None,
        }
    }

    /// Adoption treats a new copy that `equivalence` finds equal to the Library's files as
    /// Kitling's to update (its own digest becomes its baseline) instead of the user's own.
    #[must_use]
    pub const fn with_copy_equivalence(mut self, equivalence: super::CopyEquivalence) -> Self {
        self.copy_equivalence = Some(equivalence);
        self
    }

    /// Adoption takes a Skill in Kitling's own plugin folder that `equivalence` finds is a
    /// same-named Command as delivery writes it there as a copy of that Command, Kitling's to
    /// update, instead of a new Skill. A new copy of a Command that `equivalence` finds is the
    /// Command as delivery writes it for the copy's Harness (another Harness's format, which may
    /// hold less than the Library version) is Kitling's to update too, not the user's own.
    #[must_use]
    pub const fn with_command_copy_equivalence(
        mut self,
        equivalence: super::CommandCopyEquivalence,
    ) -> Self {
        self.command_copy_equivalence = Some(equivalence);
        self
    }

    /// Creates a portable canonical resource and persists library state atomically.
    ///
    /// # Errors
    ///
    /// Returns a typed validation, conflict, lock, recovery, or persistence error.
    pub fn create_resource(
        &self,
        data_root: &Path,
        input: CreateResourceInput,
    ) -> Result<Resource, AuthoringError> {
        self.create(
            data_root,
            input,
            ResourceOrigin::Created,
            RevisionOrigin::EditedInKitling,
            None,
            None,
        )
    }

    /// Creates a portable canonical Resource, in a Project when `project_id` names one, whose
    /// first revision records `revision_origin` (who wrote it).
    ///
    /// # Errors
    ///
    /// Returns a typed validation, not-found, conflict, lock, recovery, or persistence error.
    pub fn create_resource_as(
        &self,
        data_root: &Path,
        input: CreateResourceInput,
        project_id: Option<&str>,
        revision_origin: RevisionOrigin,
    ) -> Result<Resource, AuthoringError> {
        self.create(
            data_root,
            input,
            ResourceOrigin::Created,
            revision_origin,
            project_id,
            None,
        )
    }

    /// [`Self::create_resource_as`] under the idempotency key `key`: a key already recorded
    /// replays its create, and a new key is recorded in the create's own publication
    /// transaction, so a committed create always has its key and a retry never creates twice.
    /// `request_digest` identifies the request, for the caller to compare on a replay.
    ///
    /// # Errors
    ///
    /// Returns a typed validation, not-found, conflict, lock, recovery, or persistence error.
    pub fn create_resource_idempotent(
        &self,
        data_root: &Path,
        input: CreateResourceInput,
        project_id: Option<&str>,
        revision_origin: RevisionOrigin,
        key: &str,
        request_digest: &str,
    ) -> Result<IdempotentCreate, AuthoringError> {
        self.create_keyed(
            data_root,
            input,
            ResourceOrigin::Created,
            revision_origin,
            project_id,
            None,
            Some((key, request_digest)),
        )
    }

    /// Creates across-project instructions for one Harness through the canonical transaction.
    ///
    /// # Errors
    /// Returns validation, conflict, recovery, or persistence errors without replacing native files.
    pub fn create_harness_instruction(
        &self,
        rules: &dyn engine::ports::DeliveryRules,
        data_root: &Path,
        harness: domain::harness::HarnessId,
        content: String,
    ) -> Result<Resource, AuthoringError> {
        validate_content(&content)?;
        self.create(
            data_root,
            CreateResourceInput {
                name: format!("{} instructions", rules.display_name(harness)),
                description: String::new(),
                kind: ResourceKind::Instruction,
                content,
                tags: Vec::new(),
                invocation_policy: InvocationPolicy::default(),
            },
            ResourceOrigin::Created,
            RevisionOrigin::EditedInKitling,
            None,
            Some(domain::resource::InstructionConfig {
                placement: domain::resource::InstructionPlacement::User,
                relative_path: None,
                harness: Some(harness),
            }),
        )
    }

    /// Updates a resource only when its immutable head still matches `precondition`.
    ///
    /// The precondition is required: a blind overwrite of a Resource is not representable.
    ///
    /// # Errors
    ///
    /// Returns [`AuthoringError::Conflict`] when the precondition is stale, or another typed
    /// authoring failure when validation or persistence cannot complete safely.
    pub fn update_resource(
        &self,
        data_root: &Path,
        input: UpdateResourceInput,
        precondition: &Precondition,
    ) -> Result<Resource, AuthoringError> {
        self.update_resource_replacing(
            data_root,
            input,
            precondition,
            None,
            RevisionOrigin::EditedInKitling,
        )
    }

    /// [`Self::update_resource`], recording `revision_origin` (who wrote it) on the new revision.
    ///
    /// # Errors
    ///
    /// As [`Self::update_resource`].
    pub fn update_resource_as(
        &self,
        data_root: &Path,
        input: UpdateResourceInput,
        precondition: &Precondition,
        revision_origin: RevisionOrigin,
    ) -> Result<Resource, AuthoringError> {
        self.update_resource_replacing(data_root, input, precondition, None, revision_origin)
    }

    /// [`Self::update_resource`], where the new name may be the name of `replacing`, a
    /// Resource the same operation deletes next (Use theirs on a name clash). Until then the
    /// two share the name.
    ///
    /// # Errors
    ///
    /// As [`Self::update_resource`].
    pub(crate) fn update_resource_replacing(
        &self,
        data_root: &Path,
        input: UpdateResourceInput,
        precondition: &Precondition,
        replacing: Option<&domain::identifiers::ResourceId>,
        revision_origin: RevisionOrigin,
    ) -> Result<Resource, AuthoringError> {
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let mut snapshot = load_for_write(&mut session, false)?;
        let current_index = snapshot
            .resources
            .iter()
            .position(|resource| resource.id == input.id)
            .ok_or_else(|| {
                NotFoundError::new("Resource was not found", "Resource", input.id.clone())
            })?;
        hydrate_for_write(data_root, &mut snapshot.resources[current_index])?;
        let current = snapshot.resources[current_index].clone();
        let mut plan = plans::plan_update(
            &snapshot,
            current_index,
            &current,
            input,
            read_bundle(data_root, &current)?,
            &self.clock,
            replacing,
        )?;
        // The person's own save may reach the Resource's committed files; an agent's may not.
        if revision_origin == RevisionOrigin::EditedInKitling {
            approve_committed_sources(&mut plan.snapshot, &mut plan.resource);
        }
        let actual_head = current_resource_head(&mut session, &current.id)?;
        precondition.check(&current.id, actual_head.as_ref(), &current)?;
        commit(
            &mut session,
            &plan.snapshot,
            &plan.resource_id,
            &plan.bundle,
            &RevisionOrigins::every(revision_origin),
            &self.ids,
        )?;
        Ok(plan.resource)
    }

    /// Replaces a skill's `evals/` folder with `files` (paths relative to the skill, each inside
    /// `evals/`), as one new revision on top of `expected_head` recorded with `origin` (the
    /// user's own edit, or the agent that saved it). The skill's other files stay byte for
    /// byte: tests are part of the skill, so saving them makes a new version.
    ///
    /// # Errors
    ///
    /// Returns a validation error for a path outside `evals/`, a conflict when the head moved,
    /// or a persistence error.
    pub fn save_eval_suite(
        &self,
        data_root: &Path,
        resource_id: &domain::identifiers::ResourceId,
        files: &[(String, Vec<u8>)],
        expected_head: &domain::identifiers::RevisionId,
        origin: domain::revision::RevisionOrigin,
    ) -> Result<Resource, AuthoringError> {
        if let Some((path, _)) = files
            .iter()
            .find(|(path, _)| !domain::eval_suite::is_eval_path(path) || path.contains(".."))
        {
            return Err(ValidationError::new(
                format!("{path} isn't inside the evals/ folder"),
                "files",
            )
            .into());
        }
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
        let actual_head = current_resource_head(&mut session, &current.id)?;
        Precondition::Head(expected_head.clone()).check(
            &current.id,
            actual_head.as_ref(),
            &current,
        )?;
        let mut bundle: Vec<super::BundleContent> = read_bundle(data_root, &current)?
            .into_iter()
            .filter(|file| !domain::eval_suite::is_eval_path(&file.relative_path))
            .collect();
        bundle.extend(files.iter().map(|(path, content)| {
            super::BundleContent {
                relative_path: path.clone(),
                content: content.clone(),
                executable: false,
                media_type: match std::path::Path::new(path)
                    .extension()
                    .and_then(std::ffi::OsStr::to_str)
                    .map(str::to_ascii_lowercase)
                    .as_deref()
                {
                    Some("md") => "text/markdown",
                    Some("json") => "application/json",
                    _ => "text/plain",
                }
                .to_owned(),
            }
        }));
        bundle.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
        let manifest = super::bundle_transaction::manifest_for(&bundle)?;
        let transition = current.replace_bundle(
            current.format,
            current.entrypoint_path.clone(),
            current.entrypoint_content.clone(),
            domain::identifiers::BundleDigest::of_manifest(&manifest),
            manifest,
            validate_generated(&self.clock.now(), "clock")?,
        )?;
        apply_resource_transition(&mut snapshot, index, transition)?;
        commit(
            &mut session,
            &snapshot,
            resource_id.as_str(),
            &bundle,
            &RevisionOrigins::every(origin),
            &self.ids,
        )?;
        snapshot
            .resources
            .into_iter()
            .find(|resource| resource.id == resource_id.as_str())
            .ok_or_else(|| {
                NotFoundError::new(
                    "Resource was not found",
                    "Resource",
                    resource_id.to_string(),
                )
                .into()
            })
    }

    /// Imports a bounded UTF-8 Markdown file as a portable resource.
    ///
    /// # Errors
    ///
    /// Returns a typed validation or persistence error when the source cannot be read safely,
    /// or any error returned by the create workflow.
    pub fn import_resource(
        &self,
        data_root: &Path,
        input: ImportResourceInput,
    ) -> Result<Resource, AuthoringError> {
        let ImportResourceInput { path: input_path } = input;
        let content = read_import(&input_path)?;
        let path = Path::new(&input_path);
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(strip_markdown_extension)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Imported resource".to_owned());
        let heading = content.lines().find_map(|line| {
            line.strip_prefix('#')
                .and_then(|rest| rest.strip_prefix(char::is_whitespace))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned)
        });
        // The revision records the file it came from by name; the machine path stays local.
        let origin_path = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let kind = if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, "AGENTS.md" | "CLAUDE.md" | "AGENTS.override.md"))
        {
            ResourceKind::Instruction
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("mdc"))
        {
            ResourceKind::Agent
        } else {
            ResourceKind::Skill
        };
        self.create(
            data_root,
            CreateResourceInput {
                name: heading.unwrap_or(filename),
                description: "Imported from disk".to_owned(),
                kind,
                content,
                tags: vec!["imported".to_owned()],
                invocation_policy: InvocationPolicy::default(),
            },
            ResourceOrigin::ImportedFromFile,
            RevisionOrigin::AdoptedFromSource { path: origin_path },
            None,
            None,
        )
    }

    /// Adds an existing directory as a project root and persists it atomically.
    ///
    /// Adding the same canonical folder again, including through a filesystem alias, is
    /// idempotent and returns the unchanged snapshot.
    ///
    /// # Errors
    ///
    /// Returns a typed validation, lock, recovery, or persistence error when the path is invalid
    /// or the library cannot be updated safely.
    pub fn add_project(
        &self,
        data_root: &Path,
        input: AddProjectInput,
    ) -> Result<LibrarySnapshot, AuthoringError> {
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let mut snapshot = load_for_write(&mut session, false)?;
        let AddProjectInput {
            name: input_name,
            path: input_path,
        } = input;
        let path = PathBuf::from(input_path.trim());
        if path.as_os_str().is_empty() {
            return Err(ValidationError::new("Choose a project folder", "path").into());
        }
        if !path.is_absolute() {
            return Err(ValidationError::new("Project path must be absolute", "path").into());
        }
        let metadata = fs::metadata(&path)
            .map_err(|source| io_error("inspect project folder", &path, source))?;
        if !metadata.is_dir() {
            return Err(ValidationError::new("Project path must be a folder", "path").into());
        }
        let path = fs::canonicalize(&path)
            .map_err(|source| io_error("canonicalize project folder", &path, source))?;
        let path_string = path
            .to_str()
            .ok_or_else(|| ValidationError::new("Project path must be valid UTF-8", "path"))?;
        if snapshot
            .projects
            .iter()
            .any(|project| project_paths_equivalent(Path::new(&project.path), &path))
        {
            return Ok(snapshot);
        }

        let name = input_name.trim();
        let name = if name.is_empty() {
            Path::new(path_string)
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or(path_string)
                .to_owned()
        } else {
            name.to_owned()
        };
        if name.len() > MAX_NAME_BYTES {
            return Err(ValidationError::new("Project name exceeds the size limit", "name").into());
        }
        let id = validate_generated(&self.ids.next_id(), "id")?;
        if snapshot.projects.iter().any(|project| project.id == id) {
            return Err(ConflictError::new("Generated project id already exists", id).into());
        }
        snapshot.projects.push(Project {
            id,
            name,
            path: path_string.to_owned(),
            resource_ids: Vec::new(),
        });
        commit_metadata(&mut session, &snapshot, &RevisionOrigins::default())?;
        Ok(snapshot)
    }

    pub(super) fn create(
        &self,
        data_root: &Path,
        input: CreateResourceInput,
        origin: ResourceOrigin,
        revision_origin: RevisionOrigin,
        project_id: Option<&str>,
        instruction: Option<domain::resource::InstructionConfig>,
    ) -> Result<Resource, AuthoringError> {
        match self.create_keyed(
            data_root,
            input,
            origin,
            revision_origin,
            project_id,
            instruction,
            None,
        )? {
            IdempotentCreate::Created(resource) => Ok(*resource),
            IdempotentCreate::Replayed(_) => Err(AuthoringError::RecoveryRequired(
                "a create without an idempotency key was replayed".into(),
            )),
        }
    }

    /// Creates a Resource; under `idempotency` (key, request digest), replays a key already
    /// recorded and records a new one with the create.
    #[expect(
        clippy::too_many_arguments,
        reason = "the create inputs plus its optional idempotency key"
    )]
    fn create_keyed(
        &self,
        data_root: &Path,
        input: CreateResourceInput,
        origin: ResourceOrigin,
        revision_origin: RevisionOrigin,
        project_id: Option<&str>,
        instruction: Option<domain::resource::InstructionConfig>,
        idempotency: Option<(&str, &str)>,
    ) -> Result<IdempotentCreate, AuthoringError> {
        let mut session = LibraryWriteSession::acquire(data_root)?;
        // Checked under the write session, so two retries of one key never both create.
        if let Some((key, _)) = idempotency
            && let Some(existing) = session
                .store()?
                .create_idempotency_record(key)
                .map_err(AuthoringError::Library)?
        {
            return Ok(IdempotentCreate::Replayed(existing));
        }
        let mut snapshot = load_for_write(&mut session, true)?;
        if let Some(project_id) = project_id
            && !snapshot
                .projects
                .iter()
                .any(|project| project.id == project_id)
        {
            return Err(NotFoundError::new(
                "The selected Project is no longer registered",
                "Project",
                project_id.to_owned(),
            )
            .into());
        }
        let mut plan = plans::plan_create(&self.ids, &self.clock, &snapshot, input, origin)?;
        if let Some(instruction) = instruction {
            plan.resource.update_instruction(instruction)?;
        }
        if let Some(project_id) = project_id {
            let project = snapshot
                .projects
                .iter_mut()
                .find(|project| project.id == project_id)
                .ok_or_else(|| {
                    NotFoundError::new(
                        "The selected Project is no longer registered",
                        "Project",
                        project_id.to_owned(),
                    )
                })?;
            project.assign_resource(plan.resource.id.to_string());
        }
        snapshot.resources.insert(0, plan.resource.clone());
        let meta = idempotency
            .map(|(key, request_digest)| {
                create_idempotency_meta(
                    key,
                    &CreateIdempotencyRecord {
                        resource_id: plan.resource.id.to_string(),
                        request_digest: request_digest.to_owned(),
                    },
                )
            })
            .into_iter()
            .collect();
        commit_with_meta(
            &mut session,
            &snapshot,
            &plan.resource.id,
            &plan.bundle,
            &RevisionOrigins::every(revision_origin),
            &self.ids,
            meta,
        )?;
        Ok(IdempotentCreate::Created(Box::new(plan.resource)))
    }
}

/// What an idempotent create did.
#[derive(Debug)]
pub enum IdempotentCreate {
    /// The Resource was created and its key recorded with it.
    Created(Box<Resource>),
    /// The key was already recorded: the create it names, for the caller to replay.
    Replayed(CreateIdempotencyRecord),
}

fn read_import(path: &str) -> Result<String, AuthoringError> {
    if path.is_empty() || path.len() > 4_096 || path.contains('\0') {
        return Err(ValidationError::new("Import path is invalid", "path").into());
    }
    let path = Path::new(path);
    let metadata = fs::metadata(path).map_err(|source| io_error("inspect import", path, source))?;
    if !metadata.is_file() {
        return Err(ValidationError::new("Import path must be a regular file", "path").into());
    }
    let bytes = read_limited_authoring(path, crate::MAX_FILE_BYTES)?;
    String::from_utf8(bytes)
        .map_err(|_| ValidationError::new("Imported Markdown must be UTF-8", "path").into())
}

fn strip_markdown_extension(value: &str) -> String {
    match Path::new(value)
        .extension()
        .and_then(|extension| extension.to_str())
    {
        Some(extension) if extension.eq_ignore_ascii_case("mdc") => {
            value[..value.len() - 4].to_owned()
        }
        Some(extension) if extension.eq_ignore_ascii_case("md") => {
            value[..value.len() - 3].to_owned()
        }
        _ => value.to_owned(),
    }
}

pub(super) const fn entrypoint_for(kind: ResourceKind) -> &'static str {
    match kind {
        ResourceKind::Skill => "SKILL.md",
        ResourceKind::Agent => "AGENT.md",
        ResourceKind::Command => "COMMAND.md",
        ResourceKind::Instruction => "INSTRUCTIONS.md",
    }
}

#[cfg(any(test, feature = "test-support"))]
impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    /// Test convenience: updates against whatever head is current, which production code must
    /// never do (it always carries the head observed by the caller).
    ///
    /// # Errors
    ///
    /// Fails as [`Self::update_resource`] does, except on a stale head.
    pub fn update_resource_at_current_head(
        &self,
        data_root: &Path,
        input: UpdateResourceInput,
    ) -> Result<Resource, AuthoringError> {
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let head = current_resource_head(&mut session, &input.id)?.ok_or_else(|| {
            NotFoundError::new(
                "Resource head was not found",
                "Resource",
                input.id.to_string(),
            )
        })?;
        drop(session);
        self.update_resource(data_root, input, &Precondition::Head(head))
    }
}

/// Replaces the Resource at `resource_index` with the transition's next Resource, marking its
/// installations outdated when the transition's effect invalidates them. A copy the user edited
/// in its harness (`Modified`) stays so: it still waits for them, and automatic delivery never
/// writes over it.
pub(super) fn apply_resource_transition(
    snapshot: &mut LibrarySnapshot,
    resource_index: usize,
    transition: ResourceTransition,
) -> Result<String, AuthoringError> {
    let (resource, effect) = transition.into_parts();
    let resource_id = resource.id.clone();
    if let Some(effect) = effect {
        if effect.resource_id() != resource.id {
            return Err(ValidationError::new(
                "Resource effect identity does not match its transition",
                "resourceId",
            )
            .into());
        }
        if effect.invalidates_installations() {
            for installation in &mut snapshot.installation_receipts {
                if installation.resource_id == resource.id
                    && installation.status != InstallationStatus::Modified
                {
                    installation.status = InstallationStatus::Outdated;
                }
            }
        }
    }
    snapshot.resources[resource_index] = resource;
    Ok(resource_id.to_string())
}

/// Approves the saved version of `resource` for its committed sources, in the snapshot about to
/// be published and in the Resource returned to the caller.
pub(super) fn approve_committed_sources(snapshot: &mut LibrarySnapshot, resource: &mut Resource) {
    resource.approve_committed_sources();
    if let Some(published) = snapshot
        .resources
        .iter_mut()
        .find(|published| published.id == resource.id)
    {
        published.approve_committed_sources();
    }
}
