//! Shared-source delivery across harnesses that link to one native source.
//!
//! Claude Code is not among them: its user Skills are Kitling's plugin copies, so a user's
//! Claude Code alias of a shared copy is their own.

use super::*;
use domain::{
    inputs::UpdateResourceInput,
    resource::{Resource, Scope},
};
use engine::{
    commands::{CommandResult, LibraryCommand},
    config::CoordinatorConfig,
    coordinator::LibraryCoordinator,
};
use std::error::Error;
use std::os::unix::fs::{MetadataExt as _, symlink};
use storage::authoring::ResourceAuthoring;

struct SharedFixture {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    environment: HarnessEnvironment,
}

impl SharedFixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let library = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        let physical = home.path().join(".agents/skills/shared-review");
        fs::create_dir_all(&physical)?;
        fs::write(
            physical.join("SKILL.md"),
            "---\nname: shared-review\ndescription: Shared review\n---\n\n# Original\n",
        )?;
        for root in [".codex", ".cursor", ".config/opencode"] {
            fs::create_dir_all(home.path().join(root).join("skills"))?;
            symlink(
                &physical,
                home.path().join(root).join("skills/shared-review"),
            )?;
        }
        let environment = HarnessEnvironment::for_home(home.path());
        let scan = harnesses::discovery::discover_native_resources(&environment, &[])?;
        let coordinator = LibraryCoordinator::new(
            LibraryId::from_u128(1),
            SqliteLibraryBackend::new(library.path(), environment.clone()),
            CoordinatorConfig::default(),
        );
        coordinator.execute(LibraryCommand::Mutate {
            generation: coordinator.current_generation()?,
            mutation: LibraryMutation::AdoptNativeResources {
                candidates: scan.candidates.into_boxed_slice(),
            },
        })?;
        Ok(Self {
            library,
            home,
            environment,
        })
    }

    fn resource(&self) -> Result<Resource, Box<dyn Error>> {
        LibraryStore::open(self.library.path())?
            .authoritative_snapshot()?
            .resources
            .into_iter()
            .next()
            .ok_or_else(|| "missing shared resource".into())
    }

    fn update(&self) -> Result<(), Box<dyn Error>> {
        let resource = self.resource()?;
        ResourceAuthoring::default().update_resource_at_current_head(
            self.library.path(),
            UpdateResourceInput {
                id: resource.id.clone(),
                name: resource.name.clone(),
                description: resource.description.clone(),
                content: "# Updated from Library\n".into(),
                tags: resource.tags.clone(),
                invocation_policy: resource.invocation_policy,
            },
        )?;
        Ok(())
    }

    fn target(&self, harness: HarnessId) -> Result<HarnessTarget, Box<dyn Error>> {
        let mut snapshot = LibraryStore::open(self.library.path())?.authoritative_snapshot()?;
        apply_harness_inventory(&mut snapshot, &self.environment);
        snapshot
            .targets
            .into_iter()
            .find(|target| target.harness == harness && target.scope == Scope::User)
            .ok_or_else(|| "missing target".into())
    }

    fn plan(
        &self,
        coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
        harness: HarnessId,
    ) -> Result<domain::installation::InstallPlan, Box<dyn Error>> {
        let resource = self.resource()?;
        let target = self.target(harness)?;
        let result = coordinator.execute(LibraryCommand::PrepareInstallPlan {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            target_id: target.id.to_string(),
            expected_target_root: target
                .install_root(resource.kind)
                .to_string_lossy()
                .into_owned(),
            precondition: current_precondition(coordinator, &resource.id)?,
            targets: None,
        })?;
        let CommandResult::TargetInstallPlan { plan, .. } = result else {
            return Err("expected install plan".into());
        };
        Ok(plan.into_plan())
    }

    fn coordinator(&self) -> LibraryCoordinator<SqliteLibraryBackend> {
        LibraryCoordinator::new(
            LibraryId::from_u128(1),
            SqliteLibraryBackend::new(self.library.path(), self.environment.clone()),
            CoordinatorConfig::default(),
        )
    }
}

#[test]
fn shared_delivery_updates_once_and_advances_every_source_baseline() -> Result<(), Box<dyn Error>> {
    let fixture = SharedFixture::new()?;
    fixture.update()?;
    let coordinator = fixture.coordinator();
    let before = fixture.resource()?;
    let plan = fixture.plan(&coordinator, HarnessId::Cursor)?;
    assert!(plan.shared_source.is_some());
    assert_ne!(plan.changes, [] as [domain::installation::FileChange; 0]);
    let outcome = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::Install {
            plan: Box::new(plan),
        },
    })?;
    assert!(matches!(
        outcome,
        CommandResult::Mutation {
            outcome: MutationOutcome::SharedSourceUpdated { .. },
            ..
        }
    ));
    let physical = fixture
        .home
        .path()
        .join(".agents/skills/shared-review/SKILL.md");
    let inode = fs::metadata(&physical)?.ino();
    assert!(fs::read_to_string(&physical)?.contains("Updated from Library"));
    for harness in [HarnessId::Cursor, HarnessId::OpenCode] {
        assert_eq!(
            fixture.plan(&coordinator, harness)?.changes,
            [] as [domain::installation::FileChange; 0]
        );
        assert_eq!(fs::metadata(&physical)?.ino(), inode);
    }
    let after = fixture.resource()?;
    assert_eq!(before.bundle_digest, after.bundle_digest);
    for source in &after.sources {
        assert_eq!(source.status, SourceStatus::InSync);
        assert_eq!(
            source.delivered_bundle_digest.as_deref(),
            Some(after.bundle_digest.as_str())
        );
    }
    for root in [".cursor", ".config/opencode"] {
        assert!(
            fixture
                .home
                .path()
                .join(root)
                .join("skills/shared-review")
                .is_symlink()
        );
    }
    assert_eq!(
        LibraryStore::open(fixture.library.path())?
            .authoritative_snapshot()?
            .installation_receipts,
        [] as [domain::installation::InstallationReceipt; 0]
    );
    let result = coordinator.execute(LibraryCommand::ObserveSources {
        generation: coordinator.current_generation()?,
        request: SourceRefreshRequest::full_scan(),
    })?;
    let CommandResult::SourceRefresh { result, .. } = result else {
        return Err("missing source refresh".into());
    };
    assert!(result.candidates.iter().all(|candidate| !matches!(
        candidate.candidate.item.status,
        DiscoveryStatus::Conflict | DiscoveryStatus::Blocked
    )));
    assert!(
        result.candidates.iter().all(|candidate| !matches!(
            candidate.candidate.item.status,
            DiscoveryStatus::New | DiscoveryStatus::Updated
        )),
        "our own shared delivery must not schedule another automatic adoption"
    );
    Ok(())
}

#[test]
fn shared_invocation_policy_delivery_converges_without_readoption() -> Result<(), Box<dyn Error>> {
    let fixture = SharedFixture::new()?;
    let resource = fixture.resource()?;
    ResourceAuthoring::default().update_resource_at_current_head(
        fixture.library.path(),
        UpdateResourceInput {
            id: resource.id.clone(),
            name: resource.name.clone(),
            description: resource.description.clone(),
            content: resource.entrypoint_content.clone(),
            tags: resource.tags.clone(),
            invocation_policy: domain::resource::InvocationPolicy {
                allow_model_invocation: false,
                user: domain::resource::InvocationSetting::Inherit,
            },
        },
    )?;
    let coordinator = fixture.coordinator();
    let plan = fixture.plan(&coordinator, HarnessId::Cursor)?;
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::Install {
            plan: Box::new(plan),
        },
    })?;
    for harness in [HarnessId::Codex, HarnessId::Cursor, HarnessId::OpenCode] {
        assert_eq!(
            fixture.plan(&coordinator, harness)?.changes,
            [] as [domain::installation::FileChange; 0]
        );
    }
    let after = fixture.resource()?;
    assert!(
        after
            .sources
            .iter()
            .all(|source| source.status == SourceStatus::InSync)
    );
    let physical = fixture.home.path().join(".agents/skills/shared-review");
    assert!(
        fs::read_to_string(physical.join("SKILL.md"))?.contains("disable-model-invocation: true")
    );
    assert!(
        fs::read_to_string(physical.join("agents/openai.yaml"))?
            .contains("allow_implicit_invocation: false")
    );
    let result = coordinator.execute(LibraryCommand::ObserveSources {
        generation: coordinator.current_generation()?,
        request: SourceRefreshRequest::full_scan(),
    })?;
    let CommandResult::SourceRefresh { result, .. } = result else {
        return Err("missing source refresh".into());
    };
    assert!(
        result.candidates.iter().all(|candidate| !matches!(
            candidate.candidate.item.status,
            DiscoveryStatus::New
                | DiscoveryStatus::Updated
                | DiscoveryStatus::Conflict
                | DiscoveryStatus::Blocked
        )),
        "shared policy delivery must not trigger adoption or source conflicts"
    );
    Ok(())
}

#[test]
fn shared_delivery_recovers_committed_bytes_before_baseline_publication()
-> Result<(), Box<dyn Error>> {
    let fixture = SharedFixture::new()?;
    fixture.update()?;
    let backend = SqliteLibraryBackend::new(fixture.library.path(), fixture.environment.clone());
    backend.inject_failure(FailurePoint::TargetWritten);
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend,
        CoordinatorConfig::default(),
    );
    let plan = fixture.plan(&coordinator, HarnessId::Cursor)?;
    assert!(
        coordinator
            .execute(LibraryCommand::Mutate {
                generation: coordinator.current_generation()?,
                mutation: LibraryMutation::Install {
                    plan: Box::new(plan)
                }
            })
            .is_err()
    );
    let operation = LibraryStore::open(fixture.library.path())?
        .operations(Some(
            storage::library_store::OperationLedgerState::RecoveryRequired,
        ))?
        .into_iter()
        .find(|operation| operation.kind == "install")
        .ok_or("missing recovery")?;
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::ResolveRecovery {
            operation_id: operation.operation_id,
            resolution: RecoveryResolution::Complete,
            reason: "Recover shared source baselines after committed write".into(),
        },
    })?;
    assert_eq!(
        fixture.plan(&coordinator, HarnessId::Cursor)?.changes,
        [] as [domain::installation::FileChange; 0]
    );
    let recovered = fixture.resource()?;
    for source in &recovered.sources {
        assert_eq!(
            source.delivered_bundle_digest.as_deref(),
            Some(recovered.bundle_digest.as_str())
        );
    }
    Ok(())
}

/// An edit made to a shared copy in the harness is the user's: shared delivery never writes the
/// Library version over it, because the baseline that guards it no longer matches.
#[test]
fn shared_delivery_never_overwrites_a_native_edit() -> Result<(), Box<dyn Error>> {
    let fixture = SharedFixture::new()?;
    fixture.update()?;
    let physical = fixture
        .home
        .path()
        .join(".agents/skills/shared-review/SKILL.md");
    let native_edit =
        "---\nname: shared-review\ndescription: Shared review\n---\n\n# Native edit\n";
    fs::write(&physical, native_edit)?;
    let coordinator = fixture.coordinator();

    // Delivery of the Library version is planned as reconciliation would: the baseline that
    // guards the edit refuses it, so nothing can be installed over the edit.
    let refused = fixture.plan(&coordinator, HarnessId::Cursor);
    let error = refused
        .err()
        .ok_or("delivery over the native edit was planned")?;
    assert!(
        error.to_string().contains("source changed"),
        "delivery was refused for another reason: {error}"
    );
    assert_eq!(
        fs::read_to_string(&physical)?,
        native_edit,
        "the native edit was overwritten"
    );
    Ok(())
}

fn prepare_plan(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource: &Resource,
    target: &HarnessTarget,
) -> Result<domain::installation::InstallPlan, Box<dyn Error>> {
    let result = coordinator.execute(LibraryCommand::PrepareInstallPlan {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        target_id: target.id.to_string(),
        expected_target_root: target
            .install_root(resource.kind)
            .to_string_lossy()
            .into_owned(),
        precondition: current_precondition(coordinator, &resource.id)?,
        targets: None,
    })?;
    let CommandResult::TargetInstallPlan { plan, .. } = result else {
        return Err("expected install plan".into());
    };
    Ok(plan.into_plan())
}

fn observe_all(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
) -> Result<engine::read_models::SourceRefreshResult, Box<dyn Error>> {
    let CommandResult::SourceRefresh { result, .. } =
        coordinator.execute(LibraryCommand::ObserveSources {
            generation: coordinator.current_generation()?,
            request: SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("missing source refresh".into());
    };
    Ok(result)
}

fn install_each(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource: &Resource,
    targets: &[HarnessTarget],
) -> Result<(), Box<dyn Error>> {
    for target in targets {
        let plan = prepare_plan(coordinator, resource, target)?;
        assert!(!plan.changes.is_empty(), "{}", target.id);
        coordinator.execute(LibraryCommand::Mutate {
            generation: coordinator.current_generation()?,
            mutation: LibraryMutation::Install {
                plan: Box::new(plan),
            },
        })?;
    }
    Ok(())
}

/// Each observed candidate's status and where each Harness found it.
fn candidate_locations(
    result: &engine::read_models::SourceRefreshResult,
) -> Vec<(DiscoveryStatus, Vec<(HarnessId, PathBuf)>)> {
    result
        .candidates
        .iter()
        .map(|candidate| &candidate.candidate.item)
        .map(|item| {
            let locations = item.locations.iter();
            let locations = locations.map(|at| (at.harness, PathBuf::from(&at.real_path)));
            (item.status, locations.collect())
        })
        .collect()
}

/// With Codex and `DeepSeek` both set up, a Skill denying model invocation is delivered to
/// Codex's user Target (`~/.agents/skills`, which `DeepSeek` also reads) and `DeepSeek`'s own.
/// Observing the folders finds nothing to add: `DeepSeek`'s view of Codex's copy is Kitling's own
/// delivery, so it is neither a new Resource nor a source. Both receipts read `InSync`, planning
/// again changes nothing, and a second observation finds nothing either.
#[test]
fn codex_folder_delivery_converges_beside_deepseek() -> Result<(), Box<dyn Error>> {
    use engine::ports::HarnessTargetGateway as _;

    let library = tempfile::tempdir()?;
    let home = tempfile::tempdir()?;
    for root in [".codex", ".dsh", ".agents"] {
        fs::create_dir_all(home.path().join(root))?;
    }
    let environment = HarnessEnvironment::for_home(home.path());
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input("Careful review", "# Careful review\n"),
    )?;
    assert!(!resource.invocation_policy.allow_model_invocation);
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone()),
        CoordinatorConfig::default(),
    );
    // Neither harness has a plugin here: delivery need not wait for the first check.
    coordinator.execute(LibraryCommand::ObservePlugins {
        generation: coordinator.current_generation()?,
    })?;
    let mut snapshot = LibraryStore::open(library.path())?.authoritative_snapshot()?;
    apply_harness_inventory(&mut snapshot, &environment);
    let target = |id: &str| {
        snapshot
            .targets
            .iter()
            .find(|target| target.id == id)
            .cloned()
    };
    assert_eq!(
        target("deepseek:user:shared-agents").map(|target| target.available),
        Some(false)
    );
    let targets = [target("codex:user:user"), target("deepseek:user:user")]
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or("missing target")?;
    install_each(&coordinator, &resource, &targets)?;
    let shared = home.path().join(".agents/skills/careful-review");
    assert!(
        fs::read_to_string(shared.join("SKILL.md"))?.contains("disable-model-invocation: true")
    );
    assert!(
        fs::read_to_string(shared.join("agents/openai.yaml"))?
            .contains("allow_implicit_invocation: false")
    );

    // `DeepSeek` reads Codex's copy, which is Kitling's own delivery: discovery hides it.
    let result = observe_all(&coordinator)?;
    assert_eq!(candidate_locations(&result), Vec::new());
    let after = LibraryStore::open(library.path())?.authoritative_snapshot()?;
    let adopted = after
        .resources
        .iter()
        .find(|adopted| adopted.id == resource.id);
    assert_eq!(
        adopted.map(|adopted| (&adopted.bundle_digest, adopted.invocation_policy)),
        Some((&resource.bundle_digest, resource.invocation_policy))
    );
    assert_eq!(after.installation_receipts.len(), 2);
    let gateway = harnesses::capability::NativeHarnessTargetGateway::new(environment);
    for target in &targets {
        let receipt = after
            .installation_receipts
            .iter()
            .find(|receipt| receipt.target_id == target.id);
        assert_eq!(
            gateway.inspect(&resource, target, receipt)?,
            domain::installation::InstallationStatus::InSync,
            "{}",
            target.id
        );
        let again = prepare_plan(&coordinator, &resource, target)?;
        assert_eq!(again.changes, Vec::new(), "{}", target.id);
    }
    let result = observe_all(&coordinator)?;
    assert!(
        result
            .candidates
            .iter()
            .all(|candidate| candidate.candidate.item.status == DiscoveryStatus::Adopted),
        "{:#?}",
        result.candidates
    );
    Ok(())
}
