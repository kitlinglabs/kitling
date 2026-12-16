//! `SQLite` backend tests and the fixtures they share.

use super::deletion::source_location_is_allowed;
use super::*;
use domain::identifiers::ResourceId;
use domain::{
    discovery::DiscoveryStatus,
    harness::HarnessId,
    inputs::{CreateResourceInput, UpdateResourceInput},
    library::LibrarySnapshot,
    resource::{ResourceKind, Scope},
    three_way::FileDecision,
};
use domain::{installation::HarnessTarget, resource::NativeSourceRef};
use engine::usage::UsageRepository as _;
use engine::{
    commands::{CommandResult, LibraryCommand},
    config::CoordinatorConfig,
    coordinator::LibraryCoordinator,
    errors::CoordinatorError,
    insights::{activity::ActivityWindow, resource_ordering::ResourceSort},
    library_runtime::SourceRefreshRequest,
    mutations::{LibraryMutation, MutationOutcome},
    queries::ResourcePageRequest,
    read_models::{LibraryStatusReadModel, MissingTrackedSource, SourceRefreshResult},
    recovery::{RecoveryRecommendation, RecoveryTargetObservation},
    target_application::{TargetApplication, TargetPresence},
};
use engine::{
    insights::deletion::AvailabilityRemovalPlan,
    recovery::{RecoveryJournalPlan, RecoveryResolution},
    usage::{ActivityScanRequest, UsageRepositorySnapshot},
};
use storage::test_support::{skill_input, source_ref};
const SUPPORTED_HARNESSES: [domain::harness::HarnessId; 13] = domain::harness::HarnessId::BUILT_IN;
use harnesses::inventory::native_source_removal_roots;
use harnesses::{
    discovery::{discover_native_resources, discover_native_resources_for_harness},
    inventory::apply_harness_inventory,
    workflow::plan_install,
};
use serde_json::json;
use std::fs;
use storage::{
    authoring::ResourceAuthoring,
    library_store::{AwaitedDelivery, LibraryStore, OperationLedgerState},
    load_resource_files,
};
use tempfile::tempdir;

mod adoption;
mod agent_changes;
mod agent_surface;
mod deletion;
mod deletion_run;
mod differing_copies;
mod edited_copies;
mod file_approvals;
#[cfg(unix)]
mod file_declines;
mod folder_name_clash;
mod installation;
mod library_file;
mod mutations;
mod name_clashes;
mod new_members;
mod numbered_copies;
#[cfg(unix)]
mod own_delivery;
mod plugin_adoption;
mod plugin_move;
mod project_trust;
mod refresh_recovery;
mod replace_across_formats;
mod revision_history;
#[cfg(unix)]
mod shared_delivery;
#[cfg(unix)]
mod shared_project_folder;
mod source_observation;
mod source_presence;
#[cfg(unix)]
mod taken_instruction;
mod targets;
mod turn_off;
mod upstream;
mod usage_footprints;

type TestCoordinatorResult = Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>>;

/// The reason `engine::commands` refuses a mutation with when the actor that sent it may not.
const NOT_FOR_THIS_ACTOR: &str = "mutation is not executable for this input or actor";

/// Asserts the coordinator refused the command's actor with `reason`, before the backend ran.
#[track_caller]
fn assert_actor_refused<T: std::fmt::Debug>(
    result: &Result<T, CoordinatorError<SqliteLibraryBackendError>>,
    reason: &str,
) {
    assert!(
        matches!(result, Err(CoordinatorError::InvalidCommand { reason: refused, .. }) if refused == reason),
        "expected the actor refusal {reason:?}, got {result:?}"
    );
}

/// Asserts the backend refused the command with an error `refused` accepts.
#[track_caller]
fn assert_backend_refused<T: std::fmt::Debug>(
    result: &Result<T, CoordinatorError<SqliteLibraryBackendError>>,
    refused: impl Fn(&SqliteLibraryBackendError) -> bool,
) {
    assert!(
        matches!(result, Err(CoordinatorError::Backend { source, .. }) if refused(source)),
        "{result:?}"
    );
}

/// Asserts a backend call refused with an error `refused` accepts.
#[track_caller]
fn assert_refused<T: std::fmt::Debug>(
    result: &Result<T, SqliteLibraryBackendError>,
    refused: impl Fn(&SqliteLibraryBackendError) -> bool,
) {
    assert!(matches!(result, Err(error) if refused(error)), "{result:?}");
}

/// Whether `error` is a recovery refusing its operation's details for `reason`.
fn recovery_invalid(error: &SqliteLibraryBackendError, reason: &str) -> bool {
    matches!(
        error,
        SqliteLibraryBackendError::Index(LibraryError::Invalid(message))
            if message.strip_prefix("recovery operation details are invalid: ") == Some(reason)
    )
}

/// Whether `error` is the index refusing a canonical file whose size no longer matches.
fn canonical_size_mismatch(error: &SqliteLibraryBackendError) -> bool {
    matches!(
        error,
        SqliteLibraryBackendError::Index(LibraryError::SizeMismatch { path, .. })
            if path.ends_with("canonical/SKILL.md")
    )
}

/// Whether `error` is a harness refusing to write because the file at a path ending in `suffix`
/// changed after Kitling read it, reported directly or through target application.
fn target_changed(error: &SqliteLibraryBackendError, suffix: &str) -> bool {
    let changed = |error: &harnesses::error::HarnessError| matches!(error, harnesses::error::HarnessError::TargetChanged(path) if Path::new(path).ends_with(suffix));
    match error {
        SqliteLibraryBackendError::Harness(error) => changed(error),
        SqliteLibraryBackendError::Target(
            engine::target_application::TargetApplicationError::HarnessAdapter(source),
        ) => source.downcast_ref().is_some_and(changed),
        _ => false,
    }
}

/// Makes `path` unreadable and returns its permissions to restore. Root reads every folder, so
/// there the lock cannot bind and this fails, rather than letting the test pass untested.
#[cfg(unix)]
fn lock_unreadable(path: &Path) -> Result<fs::Permissions, Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt as _;
    let permissions = fs::metadata(path)?.permissions();
    fs::set_permissions(path, fs::Permissions::from_mode(0o000))?;
    if fs::read_dir(path).is_ok() {
        fs::set_permissions(path, permissions)?;
        return Err(format!(
            "{} is still readable after chmod 000 (running as root?), so this test cannot \
             check an unreadable folder; run it as an ordinary user",
            path.display()
        )
        .into());
    }
    Ok(permissions)
}

/// Whether `error` is the index refusing with `LibraryError::Conflict(message)`.
fn index_conflict(error: &SqliteLibraryBackendError, message: &str) -> bool {
    matches!(error, SqliteLibraryBackendError::Index(LibraryError::Conflict(found)) if found == message)
}

/// Whether `error` is authoring refusing with a `ConflictError` carrying `message`.
fn authoring_conflict(error: &SqliteLibraryBackendError, message: &str) -> bool {
    matches!(
        error,
        SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::Conflict(conflict))
            if conflict.message == message
    )
}

/// Whether `error` is authoring refusing `field` with `message`.
fn authoring_invalid(error: &SqliteLibraryBackendError, field: &str, message: &str) -> bool {
    matches!(
        error,
        SqliteLibraryBackendError::Authoring(storage::authoring::AuthoringError::Validation(invalid))
            if invalid.field == field && invalid.message == message
    )
}

/// The message upstream authoring refuses with when the source moved since its review.
const SOURCE_CHANGED: &str = "Source changed. Nothing installed.";

/// Whether `error` is the failure a test injected at `point` (`inject_failure`), as the index
/// or a recovery reports it.
fn injected(error: &SqliteLibraryBackendError, point: FailurePoint) -> bool {
    let injected = format!("injected failure after {point:?}");
    match error {
        SqliteLibraryBackendError::Index(LibraryError::Invalid(message)) => *message == injected,
        SqliteLibraryBackendError::RecoveryRequired { message, .. } => message.contains(&injected),
        _ => false,
    }
}

/// Commands at the coordinator's current generation, as most tests issue them.
trait TestCoordinator {
    fn mutate(&self, mutation: LibraryMutation) -> TestCoordinatorResult;
    fn mutate_as(
        &self,
        mutation: LibraryMutation,
        actor: engine::operation::Actor,
    ) -> TestCoordinatorResult;
    /// A full source scan's read model and result.
    fn observe_sources(
        &self,
    ) -> Result<(LibraryStatusReadModel, SourceRefreshResult), Box<dyn Error>>;
    /// The Resource's detail as the review surface reads it.
    fn review(
        &self,
        resource_id: &ResourceId,
    ) -> Result<engine::read_models::ResourceDetail, Box<dyn Error>>;
}

impl TestCoordinator for LibraryCoordinator<SqliteLibraryBackend> {
    fn mutate(&self, mutation: LibraryMutation) -> TestCoordinatorResult {
        self.mutate_as(mutation, engine::operation::Actor::app())
    }

    fn mutate_as(
        &self,
        mutation: LibraryMutation,
        actor: engine::operation::Actor,
    ) -> TestCoordinatorResult {
        let generation = self
            .current_generation()
            .map_err(|_| CoordinatorError::Poisoned)?;
        self.execute_as(
            LibraryCommand::Mutate {
                generation,
                mutation,
            },
            actor,
        )
    }

    fn observe_sources(
        &self,
    ) -> Result<(LibraryStatusReadModel, SourceRefreshResult), Box<dyn Error>> {
        let CommandResult::SourceRefresh { read_model, result } =
            self.execute(LibraryCommand::ObserveSources {
                generation: self.current_generation()?,
                request: SourceRefreshRequest::full_scan(),
            })?
        else {
            return Err("source observation did not complete".into());
        };
        Ok((read_model, result))
    }

    fn review(
        &self,
        resource_id: &ResourceId,
    ) -> Result<engine::read_models::ResourceDetail, Box<dyn Error>> {
        let CommandResult::Resource { detail, .. } =
            self.execute(LibraryCommand::ReadResourceReview {
                generation: self.current_generation()?,
                resource_id: resource_id.clone(),
            })?
        else {
            return Err("Resource detail read did not complete".into());
        };
        Ok(*detail)
    }
}

fn test_coordinator(backend: SqliteLibraryBackend) -> LibraryCoordinator<SqliteLibraryBackend> {
    LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend,
        CoordinatorConfig::default(),
    )
}

/// Installs a stub executable under `home/.local/bin` so strict install detection treats the
/// corresponding built-in harness as installed in hermetic tests.
fn install_harness_stub(home: &Path, command: &str) {
    let bin = home.join(".local/bin").join(command);
    if let Some(parent) = bin.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&bin, "#!/bin/sh\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&bin, fs::Permissions::from_mode(0o755));
    }
}

/// A `SKILL.md` with `name` and `description` in its front matter and `title` as its heading.
fn skill_md(name: &str, description: &str, title: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n\n# {title}\n")
}

/// Writes `content` as the `SKILL.md` of the skill folder `folder` under `skills`, making the
/// folders on the way.
fn write_skill(skills: &Path, folder: &str, content: &str) -> Result<(), Box<dyn Error>> {
    let skill = skills.join(folder);
    fs::create_dir_all(&skill)?;
    fs::write(skill.join("SKILL.md"), content)?;
    Ok(())
}

/// Builds a hermetic [`HarnessEnvironment`] for `home` after installing stub executables for every
/// built-in harness whose primary config folder already exists under `home`.
fn installed_home_environment(home: impl AsRef<Path>) -> HarnessEnvironment {
    let home = home.as_ref();
    for (configuration, commands) in
        harnesses::inventory::detect_commands(&HarnessEnvironment::for_home(home))
    {
        if configuration.is_dir() {
            for command in commands {
                install_harness_stub(home, command);
            }
        }
    }
    HarnessEnvironment::for_home(home)
}

/// The user-scope target of `harness`.
fn user_target(
    targets: &[HarnessTarget],
    harness: HarnessId,
) -> Result<HarnessTarget, Box<dyn Error>> {
    targets
        .iter()
        .find(|target| target.harness == harness && target.scope == Scope::User)
        .cloned()
        .ok_or_else(|| format!("no {harness:?} user target").into())
}

fn library_file_texts(file: &Path) -> Result<Vec<(String, String)>, Box<dyn Error>> {
    let entries = harnesses::upstream_archive::read_library_archive(fs::File::open(file)?)?;
    Ok(entries
        .into_iter()
        .filter_map(|entry| Some((entry.path, String::from_utf8(entry.content).ok()?)))
        .collect())
}

fn load_test_snapshot(root: &Path) -> Result<domain::library::LibrarySnapshot, LibraryError> {
    LibraryStore::open(root)?.authoritative_snapshot()
}

type InstalledCursorFixture = (
    tempfile::TempDir,
    tempfile::TempDir,
    domain::resource::Resource,
    domain::installation::HarnessTarget,
    LibraryCoordinator<SqliteLibraryBackend>,
);

fn setup_installed_cursor_resource() -> Result<InstalledCursorFixture, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".cursor"))?;
    let environment = installed_home_environment(home.path());
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input(
            "Deletion precondition resource",
            "# Deletion preconditions\n",
        ),
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let target = user_target(&snapshot.targets, HarnessId::Cursor)?;
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "delete-resource-preconditions")?;
    let files = load_resource_files(library.path(), &resource)?;
    let install_plan = plan_install(&resource, &files, &target, None)?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    let installed = coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(install_plan),
    })?;
    assert!(matches!(
        installed,
        CommandResult::Mutation {
            outcome: MutationOutcome::Installed { .. },
            ..
        }
    ));
    Ok((library, home, resource, target, coordinator))
}

type CursorPreviewFixture = (
    tempfile::TempDir,
    tempfile::TempDir,
    domain::resource::Resource,
    domain::installation::HarnessTarget,
    HarnessEnvironment,
    SqliteLibraryBackend,
);

fn setup_cursor_preview_fixture(
    logical_source_path: &Path,
) -> Result<CursorPreviewFixture, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let cursor_root = home.path().join(".cursor");
    fs::create_dir_all(&cursor_root)?;
    let environment = installed_home_environment(home.path());
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input("Cursor preview resource", "# Cursor preview\n"),
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let target = user_target(&snapshot.targets, HarnessId::Cursor)?;
    let artifact_root = target
        .install_root(ResourceKind::Skill)
        .join("skills")
        .join(&resource.slug);
    fs::create_dir_all(&artifact_root)?;
    fs::write(artifact_root.join("SKILL.md"), "# Observed Cursor skill\n")?;
    snapshot.resources[0].add_source(domain::resource::NativeSourceRef {
        real_path: artifact_root.to_string_lossy().into_owned(),
        format: domain::resource::RepresentationFormat::CursorAgentMarkdown,
        adopted_digest: resource.bundle_digest.to_string(),
        ..source_ref(
            "cursor-preview-source",
            HarnessId::Cursor,
            &logical_source_path.to_string_lossy(),
        )
    })?;
    let resource = snapshot.resources[0].clone();
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "target-preview-fixture")?;
    let backend = SqliteLibraryBackend::new(library.path(), environment.clone());
    Ok((library, home, resource, target, environment, backend))
}

fn resolve_recovery_with_mutation(
    root: &std::path::Path,
    operation_id: &str,
) -> Result<(), Box<dyn Error>> {
    let resolver = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(
            root.to_path_buf(),
            installed_home_environment(root.join("home")),
        ),
        CoordinatorConfig::default(),
    );
    let CommandResult::Mutation {
        read_model,
        outcome:
            MutationOutcome::RecoveryResolved {
                operation_id: resolved_operation_id,
                resolution: RecoveryResolution::Failed,
            },
        ..
    } = resolver.mutate(LibraryMutation::ResolveRecovery {
        operation_id: operation_id.to_owned(),
        resolution: RecoveryResolution::Failed,
        reason: "verified the target was not safely committed".into(),
    })?
    else {
        return Err("recovery resolution mutation did not complete".into());
    };
    assert_eq!(read_model.attention_count, 0);
    assert_eq!(
        read_model.recovery_operations,
        [] as [engine::recovery::RecoveryOperationSummary; 0]
    );
    assert_eq!(resolved_operation_id, operation_id);
    Ok(())
}

fn current_precondition(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource_id: &ResourceId,
) -> Result<domain::lineage::Precondition, Box<dyn Error>> {
    let CommandResult::Resource { detail, .. } =
        coordinator.execute(LibraryCommand::ReadResource {
            generation: coordinator.current_generation()?,
            resource_id: resource_id.clone(),
        })?
    else {
        return Err("Resource detail read did not complete".into());
    };
    Ok(detail.precondition())
}

#[test]
fn refusals_do_not_claim_a_sqlite_failure() {
    let validation = SqliteLibraryBackendError::validation(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "name is empty",
    ));
    for (error, expected) in [
        (
            SqliteLibraryBackendError::conflict("the copy changed"),
            "invalid library: the copy changed",
        ),
        (
            SqliteLibraryBackendError::invalid("missing target"),
            "invalid library: missing target",
        ),
        (validation, "validation failed: name is empty"),
        (
            SqliteLibraryBackendError::Index(LibraryError::NotFound(
                "Prompt nope was not found".into(),
            )),
            "invalid library: Prompt nope was not found",
        ),
        (
            SqliteLibraryBackendError::Library(LibraryError::Conflict("stale head".into())),
            "invalid library: stale head",
        ),
    ] {
        assert_eq!(error.to_string(), expected);
    }

    let index_db = SqliteLibraryBackendError::Index(LibraryError::Read {
        path: PathBuf::from("/tmp/index.sqlite"),
        source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
    });
    assert!(
        index_db
            .to_string()
            .starts_with("SQLite index query failed: "),
        "{index_db}"
    );
    let refresh_db = SqliteLibraryBackendError::Library(LibraryError::Read {
        path: PathBuf::from("/tmp/index.sqlite"),
        source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
    });
    assert!(
        refresh_db
            .to_string()
            .starts_with("SQLite refresh failed: "),
        "{refresh_db}"
    );
}
