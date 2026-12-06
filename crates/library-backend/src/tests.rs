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
    read_models::MissingTrackedSource,
    recovery::{RecoveryRecommendation, RecoveryTargetObservation},
    target_application::{TargetApplication, TargetPresence},
};
use engine::{
    insights::deletion::AvailabilityRemovalPlan,
    recovery::{RecoveryJournalPlan, RecoveryResolution},
    usage::{ActivityScanRequest, UsageRepositorySnapshot},
};
use storage::test_support::{skill_input, source_ref};
const SUPPORTED_HARNESSES: [domain::harness::HarnessId; 11] = domain::harness::HarnessId::BUILT_IN;
use harnesses::inventory::native_source_removal_roots;
use harnesses::{
    discovery::{discover_native_resources, discover_native_resources_for_harness},
    inventory::apply_harness_inventory,
    workflow::plan_install,
};
use serde_json::json;
use std::fs;
use storage::library_store::ActivityObserverCursor;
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

/// Every text file of a Library file, by its path inside the file.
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
    let environment = HarnessEnvironment::for_home(home.path());
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input(
            "Deletion precondition resource",
            "# Deletion preconditions\n",
        ),
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::Cursor && target.scope == Scope::User)
        .cloned()
        .ok_or("cursor target was not discovered")?;
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "delete-resource-preconditions")?;
    let files = load_resource_files(library.path(), &resource)?;
    let install_plan = plan_install(&resource, &files, &target, None)?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    let installed = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::Install {
            plan: Box::new(install_plan),
        },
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
    let environment = HarnessEnvironment::for_home(home.path());
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input("Cursor preview resource", "# Cursor preview\n"),
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::Cursor && target.scope == Scope::User)
        .cloned()
        .ok_or("cursor preview target was not discovered")?;
    let artifact_root = target
        .install_root(ResourceKind::Skill)
        .join("skills")
        .join(&resource.slug);
    fs::create_dir_all(&artifact_root)?;
    fs::write(artifact_root.join("SKILL.md"), "# Observed Cursor skill\n")?;
    snapshot.resources[0].add_source(domain::resource::NativeSourceRef {
        id: "cursor-preview-source".into(),
        harness: HarnessId::Cursor,
        scope: Scope::User,
        project_id: None,
        logical_path: logical_source_path.to_string_lossy().into_owned(),
        real_path: artifact_root.to_string_lossy().into_owned(),
        format: domain::resource::RepresentationFormat::CursorAgentMarkdown,
        adopted_digest: resource.bundle_digest.to_string(),
        delivered_bundle_digest: None,
        status: domain::resource::SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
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
            HarnessEnvironment::for_home(root.join("home")),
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
    } = resolver.execute(LibraryCommand::Mutate {
        generation: resolver.current_generation()?,
        mutation: LibraryMutation::ResolveRecovery {
            operation_id: operation_id.to_owned(),
            resolution: RecoveryResolution::Failed,
            reason: "verified the target was not safely committed".into(),
        },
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

/// Reads the Resource's current head and bundle through the coordinator, as the desktop does
/// from its detail read model before planning byte-sensitive work.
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
