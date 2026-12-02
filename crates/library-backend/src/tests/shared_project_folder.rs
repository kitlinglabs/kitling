//! A Project whose `.claude/skills` is a committed link to `../.agents/skills`: Claude Code and
//! Codex share one physical folder, which is Codex's. Kitling delivers once, into Codex's
//! folder, and records Claude Code as reading that copy.

use super::*;
use engine::ports::HarnessTargetGateway as _;

/// Every file under a folder, with its bytes.
type FolderBytes = Vec<(std::path::PathBuf, Vec<u8>)>;

/// The Project fixture: Codex's own `.agents/skills`, and Claude Code's `.claude/skills` linked
/// to it, both harnesses active.
struct SharedFolder {
    library: tempfile::TempDir,
    _home: tempfile::TempDir,
    project: tempfile::TempDir,
    environment: HarnessEnvironment,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
    resource_id: ResourceId,
    codex: HarnessTarget,
    claude: HarnessTarget,
}

fn shared_folder(name: &str) -> Result<SharedFolder, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let project = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(home.path().join(".claude"))?;
    fs::create_dir_all(project.path().join(".agents/skills"))?;
    fs::create_dir_all(project.path().join(".claude"))?;
    std::os::unix::fs::symlink("../.agents/skills", project.path().join(".claude/skills"))?;
    ResourceAuthoring::default()
        .create_resource(library.path(), skill_input("Library seed", "# Seed\n"))?;
    let environment = HarnessEnvironment::for_home(home.path());
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::with_harness_configuration(
            library.path(),
            environment.clone(),
            HarnessConfiguration::new(true, [HarnessId::Codex, HarnessId::ClaudeCode]),
        ),
        CoordinatorConfig::default(),
    );
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AddProject {
            input: domain::inputs::AddProjectInput {
                name: "Shared".into(),
                path: project.path().to_string_lossy().into_owned(),
            },
        },
    })?
    else {
        return Err("project was not created".into());
    };
    let input = skill_input(name, "# Shared folder\n");
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::CreateResource {
            input,
            project_id: Some(project_id.clone()),
            idempotency_key: None,
        },
    })?
    else {
        return Err("project Skill was not created".into());
    };
    // Neither harness has a plugin here: delivery need not wait for the first check.
    coordinator.execute(LibraryCommand::ObservePlugins {
        generation: coordinator.current_generation()?,
    })?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let target = |harness| {
        snapshot
            .targets
            .iter()
            .find(|target| {
                target.harness == harness
                    && target.scope == Scope::Project
                    && target.project_id.as_deref() == Some(project_id.as_str())
            })
            .cloned()
            .ok_or("project target missing")
    };
    Ok(SharedFolder {
        codex: target(HarnessId::Codex)?,
        claude: target(HarnessId::ClaudeCode)?,
        library,
        _home: home,
        project,
        environment,
        coordinator,
        resource_id,
    })
}

impl SharedFolder {
    fn plan(
        &self,
        target: &HarnessTarget,
    ) -> Result<engine::target_application::TargetInstallPlan, Box<dyn Error>> {
        let CommandResult::TargetInstallPlan { plan, .. } =
            self.coordinator
                .execute(LibraryCommand::PrepareInstallPlan {
                    generation: self.coordinator.current_generation()?,
                    resource_id: self.resource_id.clone(),
                    target_id: target.id.to_string(),
                    expected_target_root: target
                        .install_root(ResourceKind::Skill)
                        .to_string_lossy()
                        .into_owned(),
                    precondition: current_precondition(&self.coordinator, &self.resource_id)?,
                    targets: None,
                })?
        else {
            return Err("install plan missing".into());
        };
        Ok(plan)
    }

    fn install(&self, target: &HarnessTarget) -> Result<(), Box<dyn Error>> {
        let plan = self.plan(target)?;
        self.coordinator.execute(LibraryCommand::Mutate {
            generation: self.coordinator.current_generation()?,
            mutation: LibraryMutation::Install {
                plan: Box::new(plan.plan),
            },
        })?;
        Ok(())
    }

    fn receipts(&self) -> Result<Vec<domain::installation::InstallationReceipt>, Box<dyn Error>> {
        Ok(load_test_snapshot(self.library.path())?
            .installation_receipts
            .into_iter()
            .filter(|receipt| receipt.resource_id == self.resource_id.as_str())
            .collect())
    }

    fn receipt(
        &self,
        target: &HarnessTarget,
    ) -> Result<domain::installation::InstallationReceipt, Box<dyn Error>> {
        self.receipts()?
            .into_iter()
            .find(|receipt| receipt.target_id == target.id)
            .ok_or_else(|| "receipt missing".into())
    }

    fn deletion_plan(
        &self,
    ) -> Result<engine::insights::deletion::ResourceDeletionPlan, Box<dyn Error>> {
        let CommandResult::ResourceDeletionPlan { plan, .. } =
            self.coordinator
                .execute(LibraryCommand::PrepareResourceDeletion {
                    generation: self.coordinator.current_generation()?,
                    resource_id: self.resource_id.clone(),
                    precondition: current_precondition(&self.coordinator, &self.resource_id)?,
                })?
        else {
            return Err("deletion plan missing".into());
        };
        Ok(plan)
    }

    fn shared(&self) -> std::path::PathBuf {
        self.project.path().join(".agents/skills")
    }

    /// Every file under the shared folder with its bytes.
    fn shared_bytes(&self) -> Result<FolderBytes, Box<dyn Error>> {
        let mut files = Vec::new();
        let mut pending = vec![self.shared()];
        while let Some(folder) = pending.pop() {
            for entry in fs::read_dir(&folder)? {
                let path = entry?.path();
                if fs::symlink_metadata(&path)?.is_dir() {
                    pending.push(path);
                } else {
                    files.push((path.clone(), fs::read(&path)?));
                }
            }
        }
        files.sort();
        Ok(files)
    }
}

/// One delivery lands in the shared folder, owned by Codex, and both Targets read as
/// delivered: Claude Code's receipt says it reads Codex's copy, and nothing is written for it.
#[test]
fn a_shared_project_folder_gets_one_copy_that_both_targets_read() -> Result<(), Box<dyn Error>> {
    let fixture = shared_folder("Shared folder")?;
    fixture.install(&fixture.codex)?;
    let before = fixture.shared_bytes()?;
    let alias_plan = fixture.plan(&fixture.claude)?;
    let link = alias_plan
        .plan
        .linked_alias
        .as_ref()
        .ok_or("Claude Code is planned as reading Codex's copy")?;
    assert!(link.through_folder);
    assert_eq!(alias_plan.plan.changes.len(), 1);
    fixture.install(&fixture.claude)?;

    assert_eq!(fixture.shared_bytes()?, before, "nothing was written twice");
    assert_eq!(fs::read_dir(fixture.shared())?.count(), 1, "one copy");
    assert!(
        fs::symlink_metadata(fixture.project.path().join(".claude/skills"))?
            .file_type()
            .is_symlink(),
        "the Project's own link is left alone"
    );
    let owner = fixture.receipt(&fixture.codex)?;
    let alias = fixture.receipt(&fixture.claude)?;
    assert!(owner.linked_alias.is_none(), "the folder belongs to Codex");
    assert_eq!(
        alias
            .linked_alias
            .as_ref()
            .map(|link| link.owner_receipt_id.clone()),
        Some(owner.id.clone())
    );
    for target in [&fixture.codex, &fixture.claude] {
        assert!(
            fixture.plan(target)?.plan.changes.is_empty(),
            "{} reads as delivered",
            target.label
        );
    }
    let gateway =
        harnesses::capability::NativeHarnessTargetGateway::new(fixture.environment.clone());
    let resource = load_test_snapshot(fixture.library.path())?
        .resources
        .into_iter()
        .find(|resource| resource.id == fixture.resource_id.as_str())
        .ok_or("resource missing")?;
    for (target, receipt) in [(&fixture.codex, &owner), (&fixture.claude, &alias)] {
        assert_eq!(
            gateway.inspect(&resource, target, Some(receipt))?,
            domain::installation::InstallationStatus::InSync
        );
    }
    Ok(())
}

/// Removing Claude Code's Target drops only its receipt: Codex's copy stays byte for byte.
/// Removing Codex's copy on its own while Claude Code reads it is refused, as Phase 8 refuses
/// removing the copy a linked alias points at.
#[test]
fn removing_the_reader_keeps_the_owner_copy_and_the_owner_copy_is_kept_while_read()
-> Result<(), Box<dyn Error>> {
    let fixture = shared_folder("Shared folder")?;
    fixture.install(&fixture.codex)?;
    fixture.install(&fixture.claude)?;
    let before = fixture.shared_bytes()?;
    let owner = fixture.receipt(&fixture.codex)?;
    let alias = fixture.receipt(&fixture.claude)?;

    let plan = fixture.deletion_plan()?;
    assert!(
        plan.receipt_removal(owner.id.as_str()).is_none(),
        "the owner's copy is not removable on its own while it is read"
    );
    let removal = plan
        .receipt_removal(alias.id.as_str())
        .filter(engine::insights::deletion::AvailabilityRemovalPlan::is_executable)
        .ok_or("the reader's Target is removable")?;
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::RemoveAvailability {
            plan: Box::new(removal),
        },
    })?;

    assert_eq!(
        fixture.shared_bytes()?,
        before,
        "the owner's files are untouched"
    );
    let receipts = fixture.receipts()?;
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].id, owner.id);
    // With nothing reading it, the owner's copy is removable on its own again.
    assert!(
        fixture
            .deletion_plan()?
            .receipt_removal(owner.id.as_str())
            .is_some_and(|removal| removal.is_executable())
    );
    Ok(())
}

/// Deleting the Resource removes the one physical copy once, through both receipts.
#[test]
fn deleting_the_resource_removes_the_shared_copy_once() -> Result<(), Box<dyn Error>> {
    let fixture = shared_folder("Shared folder")?;
    fixture.install(&fixture.codex)?;
    fixture.install(&fixture.claude)?;
    let plan = fixture.deletion_plan()?;
    assert_eq!(plan.artifacts.len(), 1, "one copy: {:?}", plan.artifacts);
    assert_eq!(plan.artifacts[0].installation_ids.len(), 2);
    assert!(plan.is_executable(), "{:?}", plan.artifacts);
    let deleted = fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    })?;
    assert!(
        matches!(
            deleted,
            CommandResult::Mutation {
                outcome: MutationOutcome::ResourceDeleted {
                    native_artifact_count: 1,
                    ..
                },
                ..
            }
        ),
        "{deleted:?}"
    );
    assert_eq!(fs::read_dir(fixture.shared())?.count(), 0);
    assert_eq!(
        fixture.receipts()?,
        [] as [domain::installation::InstallationReceipt; 0]
    );
    assert!(
        fs::symlink_metadata(fixture.project.path().join(".claude/skills"))?
            .file_type()
            .is_symlink()
    );
    Ok(())
}

/// Native discovery reads the shared folder once, as Codex's: Claude Code's linked folder is
/// not a second copy to adopt.
#[test]
fn discovery_finds_one_copy_in_a_shared_project_folder() -> Result<(), Box<dyn Error>> {
    let fixture = shared_folder("Shared folder")?;
    fixture.install(&fixture.codex)?;
    fixture.install(&fixture.claude)?;
    let projects = load_test_snapshot(fixture.library.path())?.projects;
    let scan = discover_native_resources(&fixture.environment, &projects)?;
    let found = scan
        .candidates
        .iter()
        .filter(|candidate| candidate.item.slug == "shared-folder")
        .collect::<Vec<_>>();
    assert_eq!(found.len(), 1, "one copy");
    let readers = found[0]
        .item
        .locations
        .iter()
        .filter(|location| location.scope == Scope::Project)
        .map(|location| location.harness)
        .collect::<Vec<_>>();
    assert!(readers.contains(&HarnessId::Codex), "{readers:?}");
    assert!(
        !readers.contains(&HarnessId::ClaudeCode),
        "Claude Code's linked folder is not a second copy: {readers:?}"
    );
    Ok(())
}

/// When the two harnesses would need different renderings of the one copy (Codex's was
/// installed on its own, without Claude Code's controls), Claude Code's Target is refused with
/// a plain reason, and nothing is written.
#[test]
fn a_reader_that_needs_a_different_format_is_refused_with_its_reason() -> Result<(), Box<dyn Error>>
{
    let fixture = shared_folder("Shared folder")?;
    // Codex's copy as Codex alone renders it.
    let resource = load_test_snapshot(fixture.library.path())?
        .resources
        .into_iter()
        .find(|resource| resource.id == fixture.resource_id.as_str())
        .ok_or("resource missing")?;
    let files = load_resource_files(fixture.library.path(), &resource)?;
    let plan = plan_install(&resource, &files, &fixture.codex, None)?;
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::Install {
            plan: Box::new(plan),
        },
    })?;
    let before = fixture.shared_bytes()?;
    let Err(error) = fixture.plan(&fixture.claude) else {
        return Err("a reader needing another format is refused".into());
    };
    assert!(
        error
            .to_string()
            .contains("Claude Code reads Codex's folder, but needs a different format"),
        "{error}"
    );
    assert_eq!(fixture.shared_bytes()?, before);
    assert_eq!(fixture.receipts()?.len(), 1);
    Ok(())
}
