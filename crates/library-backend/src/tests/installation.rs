//! Install mutations, linked groups, and install recovery.

use super::*;

#[test]
fn install_mutation_revalidates_a_dynamically_observed_target() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".cursor"))?;
    let environment = installed_home_environment(home.path());
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input("Dynamic target", "# Dynamic target\n"),
    )?;
    let mut observed = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut observed, &environment);
    let target = user_target(&observed.targets, HarnessId::Cursor)?;
    let files = load_resource_files(library.path(), &resource)?;
    let plan = plan_install(&resource, &files, &target, None)?;
    let coordinator = test_coordinator(SqliteLibraryBackend::new(library.path(), environment));

    let result = coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(plan),
    })?;

    assert!(matches!(
        result,
        CommandResult::Mutation {
            outcome: MutationOutcome::Installed { .. },
            ..
        }
    ));
    let persisted = LibraryStore::open(library.path())?.authoritative_snapshot()?;
    assert_eq!(persisted.installation_receipts.len(), 1);
    assert!(Path::new(&persisted.installation_receipts[0].artifact_root).exists());
    Ok(())
}

#[test]
fn disabled_harness_rejects_native_delivery_before_writing() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".cursor"))?;
    let environment = installed_home_environment(home.path());
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input("Disabled delivery", "# Disabled delivery\n"),
    )?;
    let mut observed = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut observed, &environment);
    let target = user_target(&observed.targets, HarnessId::Cursor)?;
    let files = load_resource_files(library.path(), &resource)?;
    let plan = plan_install(&resource, &files, &target, None)?;
    let artifact_paths = plan
        .changes
        .iter()
        .map(|change| change.path.clone())
        .collect::<Vec<_>>();
    let coordinator = test_coordinator(SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment,
        HarnessConfiguration::new(true, [HarnessId::Codex]),
    ));

    let Err(error) = coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(plan),
    }) else {
        return Err("disabled Harness delivery should fail".into());
    };

    assert!(error.to_string().contains("disabled for this Harness"));
    assert!(artifact_paths.iter().all(|path| !Path::new(path).exists()));
    assert_eq!(
        load_test_snapshot(library.path())?.installation_receipts,
        [] as [domain::installation::InstallationReceipt; 0]
    );
    Ok(())
}

/// A Library with one Skill, Cursor and Codex present at user scope, and the Cursor plan a
/// command-line or MCP caller would review before applying it.
struct ReviewedPlanFixture {
    library: tempfile::TempDir,
    _home: tempfile::TempDir,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
    plan: domain::installation::InstallPlan,
}

impl ReviewedPlanFixture {
    /// `user_file` is written at the Skill's Cursor path before planning, as a file the user
    /// made there themselves.
    fn new(enabled: &[HarnessId], user_file: Option<&str>) -> Result<Self, Box<dyn Error>> {
        let library = tempdir()?;
        let home = tempdir()?;
        fs::create_dir_all(home.path().join(".cursor"))?;
        fs::create_dir_all(home.path().join(".codex"))?;
        let environment = installed_home_environment(home.path());
        let resource = ResourceAuthoring::default()
            .create_resource(library.path(), skill_input("Reviewed", "# Reviewed\n"))?;
        let mut observed = load_test_snapshot(library.path())?;
        apply_harness_inventory(&mut observed, &environment);
        let target = user_target(&observed.targets, HarnessId::Cursor)?;
        if let Some(content) = user_file {
            let files = load_resource_files(library.path(), &resource)?;
            let fresh = plan_install(&resource, &files, &target, None)?;
            let path = fresh
                .changes
                .iter()
                .map(|change| Path::new(&change.path))
                .find(|path| path.ends_with("SKILL.md"))
                .ok_or("no SKILL.md in the plan")?;
            fs::create_dir_all(path.parent().ok_or("no parent")?)?;
            fs::write(path, content)?;
        }
        let coordinator = test_coordinator(SqliteLibraryBackend::with_harness_configuration(
            library.path(),
            environment,
            HarnessConfiguration::new(true, enabled.iter().copied()),
        ));
        let result = coordinator.execute(LibraryCommand::PrepareInstallPlan {
            generation: coordinator.current_generation()?,
            resource_id: resource.id.clone(),
            target_id: target.id.to_string(),
            expected_target_root: target
                .install_root(resource.kind)
                .to_string_lossy()
                .into_owned(),
            precondition: current_precondition(&coordinator, &resource.id)?,
            targets: None,
        })?;
        let CommandResult::TargetInstallPlan { plan, .. } = result else {
            return Err(format!("not a plan: {result:?}").into());
        };
        Ok(Self {
            library,
            _home: home,
            coordinator,
            plan: plan.into_plan(),
        })
    }

    fn apply(&self, plan: domain::installation::InstallPlan) -> TestCoordinatorResult {
        self.coordinator
            .mutate(LibraryMutation::InstallReviewedPlan {
                plan: Box::new(plan),
            })
    }

    fn receipts(&self) -> Result<usize, Box<dyn Error>> {
        Ok(load_test_snapshot(self.library.path())?
            .installation_receipts
            .len())
    }
}

/// The control for the refusals below: a reviewed plan that matches what Kitling plans now is
/// delivered.
#[test]
fn a_reviewed_plan_kitling_would_still_make_is_delivered() -> Result<(), Box<dyn Error>> {
    let fixture = ReviewedPlanFixture::new(&[HarnessId::Cursor], None)?;

    let result = fixture.apply(fixture.plan.clone());

    assert!(
        matches!(
            result,
            Ok(CommandResult::Mutation {
                outcome: MutationOutcome::Installed { .. },
                ..
            })
        ),
        "{result:?}"
    );
    assert_eq!(fixture.receipts()?, 1);
    Ok(())
}

/// A plan names its harness, but its Target has one too. A plan claiming an enabled harness
/// for a disabled harness's Target is refused before anything is written.
#[test]
fn a_reviewed_plan_naming_another_harness_cannot_deliver_to_a_disabled_one()
-> Result<(), Box<dyn Error>> {
    let fixture = ReviewedPlanFixture::new(&[HarnessId::Codex], None)?;
    let mut plan = fixture.plan.clone();
    plan.harness = HarnessId::Codex;
    let paths = plan
        .changes
        .iter()
        .map(|change| change.path.clone())
        .collect::<Vec<_>>();

    let result = fixture.apply(plan);

    assert!(
        matches!(
            &result,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Index(LibraryError::Conflict(message)),
                ..
            }) if message == "the plan differs from what Kitling would deliver now; plan the install again"
        ),
        "{result:?}"
    );
    assert!(paths.iter().all(|path| !Path::new(path).exists()));
    assert_eq!(fixture.receipts()?, 0);
    Ok(())
}

/// A Project's own instruction file belongs to its repository. A reviewed plan made outside
/// Kitling's planner, with the file's current fingerprint, still never replaces it.
#[test]
fn a_reviewed_plan_never_replaces_a_projects_instruction_file() -> Result<(), Box<dyn Error>> {
    const OURS: &str = "# The team's guidance\n";
    let library = tempdir()?;
    let home = tempdir()?;
    let project = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(project.path().join(".codex"))?;
    ResourceAuthoring::default()
        .create_resource(library.path(), skill_input("Library seed", "# Seed\n"))?;
    let environment = installed_home_environment(home.path());
    let coordinator = test_coordinator(SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment.clone(),
        HarnessConfiguration::new(true, [HarnessId::Codex]),
    ));
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = coordinator.mutate(LibraryMutation::AddProject {
        input: domain::inputs::AddProjectInput {
            name: "Team project".into(),
            path: project.path().to_string_lossy().into_owned(),
        },
    })?
    else {
        return Err("project was not created".into());
    };
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = coordinator.mutate(LibraryMutation::CreateResource {
        input: CreateResourceInput {
            kind: ResourceKind::Instruction,
            ..skill_input("Project instruction", "# Project guidance\n")
        },
        project_id: Some(project_id.clone()),
        idempotency_key: None,
    })?
    else {
        return Err("project Instruction was not created".into());
    };
    let instruction_file = project.path().join("AGENTS.md");
    fs::write(&instruction_file, OURS)?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let resource = snapshot
        .resources
        .iter()
        .find(|resource| resource.id == resource_id)
        .cloned()
        .ok_or("no Instruction")?;
    let target = snapshot
        .targets
        .iter()
        .find(|target| {
            target.harness == HarnessId::Codex
                && target.scope == Scope::Project
                && target.project_id.as_deref() == Some(project_id.as_str())
        })
        .cloned()
        .ok_or("no Codex project Target")?;
    let files = load_resource_files(library.path(), &resource)?;
    let plan = plan_install(&resource, &files, &target, None)?;

    let result = coordinator.mutate(LibraryMutation::InstallReviewedPlan {
        plan: Box::new(plan),
    });

    assert!(
        matches!(
            &result,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Target(
                    engine::target_application::TargetApplicationError::ProjectInstructionExists {
                        file_name,
                    }
                ),
                ..
            }) if file_name == "AGENTS.md"
        ),
        "{result:?}"
    );
    assert_eq!(fs::read_to_string(&instruction_file)?, OURS);
    assert_eq!(
        load_test_snapshot(library.path())?
            .installation_receipts
            .len(),
        0
    );
    Ok(())
}

/// A file the user made at the Target is never replaced by a reviewed plan: the user decides
/// in the app, as for automatic delivery.
#[test]
fn a_reviewed_plan_never_replaces_a_file_kitling_did_not_write() -> Result<(), Box<dyn Error>> {
    const MINE: &str = "---\nname: reviewed\ndescription: my own\n---\n# Mine\n";
    let fixture = ReviewedPlanFixture::new(&[HarnessId::Cursor], Some(MINE))?;
    let path = fixture
        .plan
        .changes
        .iter()
        .map(|change| change.path.clone())
        .find(|path| path.ends_with("SKILL.md"))
        .ok_or("no SKILL.md in the plan")?;

    let result = fixture.apply(fixture.plan.clone());

    assert!(
        matches!(
            &result,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Index(LibraryError::Conflict(message)),
                ..
            }) if message.contains("holds files not written by Kitling")
        ),
        "{result:?}"
    );
    assert_eq!(fs::read_to_string(path)?, MINE);
    assert_eq!(fixture.receipts()?, 0);
    Ok(())
}

fn delivered_skill_document(name: &str, content: &str) -> Result<String, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".cursor"))?;
    let environment = installed_home_environment(home.path());
    let resource =
        ResourceAuthoring::default().create_resource(library.path(), skill_input(name, content))?;
    let mut observed = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut observed, &environment);
    let target = user_target(&observed.targets, HarnessId::Cursor)?;
    let files = load_resource_files(library.path(), &resource)?;
    let plan = plan_install(&resource, &files, &target, None)?;
    let coordinator = test_coordinator(SqliteLibraryBackend::new(library.path(), environment));
    coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(plan),
    })?;
    let receipt = load_test_snapshot(library.path())?
        .installation_receipts
        .pop()
        .ok_or("nothing was delivered")?;
    Ok(fs::read_to_string(
        Path::new(&receipt.artifact_root).join("SKILL.md"),
    )?)
}

#[test]
fn an_empty_skill_is_delivered_with_its_title_once() -> Result<(), Box<dyn Error>> {
    let delivered = delivered_skill_document("Empty notes", "")?;

    assert_eq!(
        delivered,
        "---\nname: empty-notes\ndescription: \"\"\ndisable-model-invocation: true\n---\n\n# Empty notes\n"
    );
    Ok(())
}

#[test]
fn a_skill_that_opens_with_its_title_is_delivered_without_a_second() -> Result<(), Box<dyn Error>> {
    let delivered =
        delivered_skill_document("Release notes", "# Release notes\n\nList changes.\n")?;

    assert_eq!(
        delivered,
        "---\nname: release-notes\ndescription: \"\"\ndisable-model-invocation: true\n---\n\n# Release notes\n\nList changes.\n"
    );
    assert_eq!(delivered.matches("# Release notes").count(), 1);
    Ok(())
}

#[test]
fn linked_group_recovers_after_owner_write_before_alias() -> Result<(), Box<dyn Error>> {
    let kind = ResourceKind::Instruction;
    check_linked_group_recovery(kind, FailurePoint::TargetWritten, false)?;
    check_linked_group_recovery(kind, FailurePoint::AliasWritten, false)?;
    Ok(())
}

#[test]
fn linked_group_recovers_beside_a_copy_at_another_target() -> Result<(), Box<dyn Error>> {
    let kind = ResourceKind::Instruction;
    check_linked_group_recovery(kind, FailurePoint::TargetWritten, true)?;
    check_linked_group_recovery(kind, FailurePoint::AliasWritten, true)?;
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn check_linked_group_recovery(
    kind: ResourceKind,
    point: FailurePoint,
    elsewhere: bool,
) -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(home.path().join(".claude"))?;
    fs::create_dir_all(home.path().join(".cursor"))?;
    fs::create_dir_all(home.path().join(".agents/skills"))?;
    fs::create_dir_all(home.path().join(".claude/skills"))?;
    let (name, owner_path, alias_path) = if kind == ResourceKind::Skill {
        (
            "Coordinated skill",
            home.path().join(".agents/skills/coordinated-skill"),
            home.path().join(".claude/skills/coordinated-skill"),
        )
    } else {
        (
            "Coordinated instruction",
            home.path().join(".codex/AGENTS.md"),
            home.path().join(".claude/CLAUDE.md"),
        )
    };
    let environment = installed_home_environment(home.path());
    let configuration = HarnessConfiguration::new(
        true,
        [HarnessId::Codex, HarnessId::ClaudeCode, HarnessId::Cursor],
    );
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        CreateResourceInput {
            kind,
            ..skill_input(name, "# Both clients\n")
        },
    )?;
    let other_receipts = usize::from(elsewhere);
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let owner = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::Codex && target.scope == Scope::User)
        .ok_or("owner missing")?;
    let alias = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::User)
        .ok_or("alias missing")?;
    let backend = SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment.clone(),
        configuration.clone(),
    );
    let coordinator = test_coordinator(backend);
    let CommandResult::LinkedInstallGroupPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareLinkedInstallPlan {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            owner_target_id: owner.id.to_string(),
            alias_target_id: alias.id.to_string(),
            precondition: current_precondition(&coordinator, &resource.id)?,
        })?
    else {
        return Err("linked plan missing".into());
    };
    let backend = SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment.clone(),
        configuration.clone(),
    );
    backend.inject_failure(point);
    let interrupted = test_coordinator(backend);
    let Err(error) = interrupted.mutate(LibraryMutation::InstallLinkedGroup {
        plan: Box::new(plan),
    }) else {
        return Err("injected failure should interrupt publication".into());
    };
    assert!(error.to_string().contains("injected"), "{error}");
    // The user delivers the Resource elsewhere while the pair waits for review.
    if elsewhere {
        let cursor = snapshot
            .targets
            .iter()
            .find(|target| target.harness == HarnessId::Cursor && target.scope == Scope::User)
            .ok_or("Cursor target missing")?;
        let files = load_resource_files(library.path(), &resource)?;
        interrupted.mutate(LibraryMutation::Install {
            plan: Box::new(plan_install(&resource, &files, cursor, None)?),
        })?;
    }
    assert_eq!(
        fs::symlink_metadata(&owner_path)?.file_type().is_dir(),
        kind == ResourceKind::Skill
    );
    assert_eq!(
        fs::symlink_metadata(&alias_path).is_ok(),
        point == FailurePoint::AliasWritten
    );
    assert_eq!(
        load_test_snapshot(library.path())?
            .installation_receipts
            .len(),
        other_receipts
    );
    let record = LibraryStore::open(library.path())?
        .operations(Some(OperationLedgerState::RecoveryRequired))?
        .into_iter()
        .find(|record| record.kind == "install-linked-group")
        .ok_or("group recovery missing")?;
    let reopened = SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment,
        configuration,
    );
    assert_eq!(
        reopened.inspect_operation(&record)?.recommendation,
        RecoveryRecommendation::Complete
    );
    let repairing = test_coordinator(reopened);
    // A status read observes the pending recovery but never completes it or touches the ledger.
    let ledger_before = LibraryStore::open(library.path())?.operations(None)?;
    let CommandResult::Completed { read_model, .. } =
        repairing.execute(LibraryCommand::ReadStatus {
            generation: repairing.request_refresh()?,
        })?
    else {
        return Err("status read did not complete".into());
    };
    assert!(
        read_model
            .recovery_operations
            .iter()
            .any(|operation| operation.operation_id == record.operation_id)
    );
    assert_eq!(
        LibraryStore::open(library.path())?.operations(None)?,
        ledger_before
    );
    assert_eq!(
        fs::symlink_metadata(&alias_path).is_ok(),
        point == FailurePoint::AliasWritten
    );
    assert_eq!(
        load_test_snapshot(library.path())?
            .installation_receipts
            .len(),
        other_receipts
    );
    repairing.execute(LibraryCommand::Refresh {
        generation: repairing.request_refresh()?,
    })?;
    assert!(fs::symlink_metadata(&alias_path)?.file_type().is_symlink());
    let snapshot = load_test_snapshot(library.path())?;
    assert_eq!(snapshot.installation_receipts.len(), 2 + other_receipts);
    assert_eq!(
        fs::read(if kind == ResourceKind::Skill {
            owner_path.join("SKILL.md")
        } else {
            owner_path
        })?,
        fs::read(if kind == ResourceKind::Skill {
            alias_path.join("SKILL.md")
        } else {
            alias_path
        })?
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn project_instruction_delivers_regular_files_instead_of_links() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let project = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(home.path().join(".claude"))?;
    fs::create_dir_all(project.path().join(".codex"))?;
    fs::create_dir_all(project.path().join(".claude"))?;
    ResourceAuthoring::default()
        .create_resource(library.path(), skill_input("Library seed", "# Seed\n"))?;
    let environment = installed_home_environment(home.path());
    let configuration = HarnessConfiguration::new(true, [HarnessId::Codex, HarnessId::ClaudeCode]);
    let coordinator = test_coordinator(SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment.clone(),
        configuration,
    ));
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = coordinator.mutate(LibraryMutation::AddProject {
        input: domain::inputs::AddProjectInput {
            name: "Linked project".into(),
            path: project.path().to_string_lossy().into_owned(),
        },
    })?
    else {
        return Err("project was not created".into());
    };
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = coordinator.mutate(LibraryMutation::CreateResource {
        input: CreateResourceInput {
            kind: ResourceKind::Instruction,
            ..skill_input("Project instruction", "# Project guidance\n")
        },
        project_id: Some(project_id.clone()),
        idempotency_key: None,
    })?
    else {
        return Err("project Instruction was not created".into());
    };
    let snapshot = load_test_snapshot(library.path())?;
    let resource = snapshot
        .resources
        .iter()
        .find(|item| item.id == resource_id.as_str())
        .ok_or("resource missing")?;
    let mut snapshot = snapshot.clone();
    apply_harness_inventory(&mut snapshot, &environment);
    for harness in [HarnessId::Codex, HarnessId::ClaudeCode] {
        let target = snapshot
            .targets
            .iter()
            .find(|target| {
                target.harness == harness
                    && target.scope == Scope::Project
                    && target.project_id.as_deref() == Some(project_id.as_str())
            })
            .ok_or("project target missing")?;
        let CommandResult::TargetInstallPlan { plan, .. } =
            coordinator.execute(LibraryCommand::PrepareInstallPlan {
                generation: coordinator.current_generation()?,
                resource_id: resource_id.clone(),
                target_id: target.id.to_string(),
                expected_target_root: target
                    .install_root(ResourceKind::Instruction)
                    .to_string_lossy()
                    .into_owned(),
                precondition: current_precondition(&coordinator, &resource.id)?,
                targets: None,
            })?
        else {
            return Err("project install plan missing".into());
        };
        coordinator.mutate(LibraryMutation::Install {
            plan: Box::new(plan.plan),
        })?;
    }
    let owner = project.path().join("AGENTS.md");
    let alias = project.path().join("CLAUDE.md");
    assert!(fs::symlink_metadata(&owner)?.is_file());
    // Project links would be committed into shared repositories, so each harness gets a file.
    assert!(fs::symlink_metadata(&alias)?.is_file());
    assert_eq!(fs::read(&owner)?, fs::read(&alias)?);
    Ok(())
}

#[test]
fn linked_instruction_recovery_reconstructs_missing_receipt() -> Result<(), Box<dyn Error>> {
    check_linked_instruction_recovery(false)?;
    check_linked_instruction_recovery(true)
}

#[allow(clippy::too_many_lines)]
fn check_linked_instruction_recovery(
    remove_alias_before_repair: bool,
) -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(home.path().join(".claude"))?;
    let environment = installed_home_environment(home.path());
    let configuration = HarnessConfiguration::new(true, [HarnessId::Codex, HarnessId::ClaudeCode]);
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        CreateResourceInput {
            kind: ResourceKind::Instruction,
            ..skill_input("Recover linked Instruction", "# Shared content\n")
        },
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let codex = user_target(&snapshot.targets, HarnessId::Codex)?;
    let claude = user_target(&snapshot.targets, HarnessId::ClaudeCode)?;
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "linked-recovery-test")?;
    let files = load_resource_files(library.path(), &resource)?;
    let codex_plan = plan_install(&resource, &files, &codex, None)?;
    let coordinator = test_coordinator(SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment.clone(),
        configuration.clone(),
    ));
    coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(codex_plan),
    })?;
    let CommandResult::TargetInstallPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareInstallPlan {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            target_id: claude.id.to_string(),
            expected_target_root: claude
                .install_root(ResourceKind::Instruction)
                .to_string_lossy()
                .into_owned(),
            precondition: current_precondition(&coordinator, &resource.id)?,
            targets: None,
        })?
    else {
        return Err("Claude plan missing".into());
    };
    assert!(plan.plan.linked_alias.is_some());
    let backend = SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment.clone(),
        configuration.clone(),
    );
    backend.inject_failure(FailurePoint::TargetWritten);
    let interrupted = test_coordinator(backend);
    assert_backend_refused(
        &interrupted.execute(LibraryCommand::Mutate {
            generation: interrupted.current_generation()?,
            mutation: LibraryMutation::Install {
                plan: Box::new(plan.plan),
            },
        }),
        |error| injected(error, FailurePoint::TargetWritten),
    );
    assert!(
        fs::symlink_metadata(home.path().join(".claude/CLAUDE.md"))?
            .file_type()
            .is_symlink()
    );
    if remove_alias_before_repair {
        fs::remove_file(home.path().join(".claude/CLAUDE.md"))?;
    }
    let operation = LibraryStore::open(library.path())?
        .operations(Some(OperationLedgerState::RecoveryRequired))?
        .into_iter()
        .find(|record| record.kind == "install")
        .ok_or("linked install recovery missing")?;
    let reopened = SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment,
        configuration,
    );
    let inspection = reopened.inspect_operation(&operation)?;
    assert_eq!(inspection.recommendation, RecoveryRecommendation::Complete);
    let repairing = test_coordinator(reopened);
    if remove_alias_before_repair {
        repairing.execute(LibraryCommand::Refresh {
            generation: repairing.request_refresh()?,
        })?;
        assert!(
            fs::symlink_metadata(home.path().join(".claude/CLAUDE.md"))?
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            LibraryStore::open(library.path())?
                .operations(Some(OperationLedgerState::RecoveryRequired))?,
            [] as [storage::library_store::OperationRecord; 0]
        );
    } else {
        repairing.mutate(LibraryMutation::ResolveRecovery {
            operation_id: operation.operation_id,
            resolution: RecoveryResolution::Complete,
            reason: "verified the linked native path".into(),
        })?;
    }
    let snapshot = load_test_snapshot(library.path())?;
    assert_eq!(snapshot.installation_receipts.len(), 2);
    assert_eq!(
        snapshot
            .installation_receipts
            .iter()
            .filter(|receipt| receipt.linked_alias.is_some())
            .count(),
        1
    );
    let update = repairing.mutate(LibraryMutation::UpdateResource {
        input: UpdateResourceInput::of(&resource, "# Updated shared content\n"),
        precondition: current_precondition(&repairing, &resource.id)?,
    })?;
    assert!(matches!(
        update,
        CommandResult::Mutation {
            outcome: MutationOutcome::ResourceCommitted { .. },
            ..
        }
    ));
    let updated = load_test_snapshot(library.path())?
        .resources
        .into_iter()
        .find(|candidate| candidate.id == resource.id)
        .ok_or("updated Instruction missing")?;
    for target in [&codex, &claude] {
        let CommandResult::TargetInstallPlan { plan, .. } =
            repairing.execute(LibraryCommand::PrepareInstallPlan {
                generation: repairing.current_generation()?,
                resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
                target_id: target.id.to_string(),
                expected_target_root: target
                    .install_root(ResourceKind::Instruction)
                    .to_string_lossy()
                    .into_owned(),
                precondition: current_precondition(&coordinator, &updated.id)?,
                targets: None,
            })?
        else {
            return Err("updated install plan missing".into());
        };
        repairing.mutate(LibraryMutation::Install {
            plan: Box::new(plan.plan),
        })?;
    }
    assert_eq!(
        fs::read(home.path().join(".codex/AGENTS.md"))?,
        fs::read(home.path().join(".claude/CLAUDE.md"))?
    );
    assert!(
        fs::symlink_metadata(home.path().join(".claude/CLAUDE.md"))?
            .file_type()
            .is_symlink()
    );
    let snapshot = load_test_snapshot(library.path())?;
    let alias = snapshot
        .installation_receipts
        .iter()
        .find(|receipt| receipt.linked_alias.is_some())
        .ok_or("updated alias receipt missing")?;
    let owner = snapshot
        .installation_receipts
        .iter()
        .find(|receipt| receipt.linked_alias.is_none())
        .ok_or("updated owner receipt missing")?;
    assert_eq!(
        alias
            .linked_alias
            .as_ref()
            .ok_or("alias metadata missing")?
            .owner_digest,
        owner.files[0].digest
    );
    let owner_path = home.path().join(".codex/AGENTS.md");
    let alias_path = home.path().join(".claude/CLAUDE.md");
    let owner_content = fs::read(&owner_path)?;
    fs::write(&owner_path, "user-edited owner")?;
    let changed_owner = repairing.execute(LibraryCommand::PrepareInstallPlan {
        generation: repairing.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        target_id: claude.id.to_string(),
        expected_target_root: claude
            .install_root(ResourceKind::Instruction)
            .to_string_lossy()
            .into_owned(),
        precondition: current_precondition(&coordinator, &updated.id)?,
        targets: None,
    });
    assert_backend_refused(&changed_owner, |error| {
        target_changed(error, ".codex/AGENTS.md")
    });
    assert_eq!(fs::read(&owner_path)?, b"user-edited owner");
    fs::write(&owner_path, owner_content)?;
    let other = home.path().join("other.md");
    fs::write(&other, "user file")?;
    fs::remove_file(&alias_path)?;
    std::os::unix::fs::symlink(&other, &alias_path)?;
    let retargeted = repairing.execute(LibraryCommand::PrepareInstallPlan {
        generation: repairing.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        target_id: claude.id.to_string(),
        expected_target_root: claude
            .install_root(ResourceKind::Instruction)
            .to_string_lossy()
            .into_owned(),
        precondition: current_precondition(&coordinator, &updated.id)?,
        targets: None,
    });
    assert_backend_refused(&retargeted, |error| {
        target_changed(error, ".claude/CLAUDE.md")
    });
    assert_eq!(fs::read_to_string(&other)?, "user file");
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn install_and_remove_mutations_keep_receipts_inside_the_engine_lane() -> Result<(), Box<dyn Error>>
{
    let library = tempdir()?;
    let home = tempdir()?;
    let cursor_root = home.path().join(".cursor");
    fs::create_dir_all(&cursor_root)?;
    let environment = installed_home_environment(home.path());
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input("Engine install resource", "# Engine install\n"),
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let target = user_target(&snapshot.targets, HarnessId::Cursor)?;
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "engine-install-test")?;
    let files = load_resource_files(library.path(), &resource)?;
    let plan = plan_install(&resource, &files, &target, None)?;
    let interrupted_backend = SqliteLibraryBackend::new(library.path(), environment.clone());
    interrupted_backend.inject_failure(FailurePoint::TargetWritten);
    let interrupted_coordinator = test_coordinator(interrupted_backend);
    let interrupted = interrupted_coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(plan),
    });
    assert!(matches!(interrupted, Err(CoordinatorError::Backend { .. })));
    let interrupted_operation = LibraryStore::open(library.path())?
        .operations(Some(OperationLedgerState::RecoveryRequired))?
        .into_iter()
        .find(|operation| operation.kind == "install")
        .ok_or("interrupted install was not recorded")?;
    let repaired = interrupted_coordinator.mutate(LibraryMutation::ResolveRecovery {
        operation_id: interrupted_operation.operation_id,
        resolution: RecoveryResolution::Complete,
        reason: "verified target bytes and repaired the missing receipt".into(),
    })?;
    assert!(matches!(
        repaired,
        CommandResult::Mutation {
            outcome: MutationOutcome::RecoveryResolved {
                resolution: RecoveryResolution::Complete,
                ..
            },
            ..
        }
    ));
    let repaired_snapshot = LibraryStore::open(library.path())?.authoritative_snapshot()?;
    assert_eq!(repaired_snapshot.installation_receipts.len(), 1);
    let repaired_installation = repaired_snapshot
        .installation_receipts
        .into_iter()
        .next()
        .ok_or("repaired receipt was not persisted")?;
    let plan = plan_install(&resource, &files, &target, Some(&repaired_installation))?;

    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        library.path(),
        environment.clone(),
    ));
    let generation = coordinator.current_generation()?;
    let result = coordinator.execute(LibraryCommand::Mutate {
        generation,
        mutation: LibraryMutation::Install {
            plan: Box::new(plan),
        },
    })?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Installed {
            installation_id, ..
        },
        ..
    } = result
    else {
        return Err("install mutation did not complete".into());
    };
    let installed_snapshot = LibraryStore::open(library.path())?.authoritative_snapshot()?;
    let installation = installed_snapshot
        .installation_receipts
        .iter()
        .find(|installation| installation.id == installation_id)
        .cloned()
        .ok_or("installation receipt was not recorded")?;
    assert!(Path::new(&installation.artifact_root).exists());

    let retry_plan = plan_install(&resource, &files, &target, Some(&installation))?;
    let fingerprints = journal_fingerprints(&retry_plan);
    let failing_backend = SqliteLibraryBackend::new(library.path(), environment.clone());
    failing_backend.inject_failure(FailurePoint::TargetWritten);
    let failing_coordinator = test_coordinator(failing_backend);
    let failed = failing_coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(retry_plan),
    });
    assert!(matches!(failed, Err(CoordinatorError::Backend { .. })));
    let mut store = LibraryStore::open(library.path())?;
    let target_failure = store
        .operations(None)?
        .into_iter()
        .find(|operation| operation.state == OperationLedgerState::RecoveryRequired)
        .ok_or("target-write failure was not marked for recovery")?;
    assert_eq!(
        store
            .read_model(&AwaitedDelivery::Nothing, None)?
            .attention_count,
        1
    );
    drop(store);

    let artifact = Path::new(&installation.artifact_root);
    let parent = artifact
        .parent()
        .ok_or("installation artifact parent missing")?;
    let transaction_id = "00000000-0000-4000-8000-000000000201";
    let artifact_name = artifact
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("installation artifact name missing")?;
    let stage = parent.join(format!(".{artifact_name}.kitling-{transaction_id}.stage"));
    let backup = parent.join(format!(".{artifact_name}.kitling-{transaction_id}.backup"));
    let journal = parent.join(format!(
        ".{artifact_name}.kitling-{transaction_id}.journal.json"
    ));
    fs::create_dir(&backup)?;
    for file in &installation.files {
        let destination = backup.join(&file.relative_path);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&file.absolute_path, destination)?;
    }
    fs::write(
        &journal,
        serde_json::to_vec(&json!({
            "artifactName": artifact_name,
            "stageName": stage.file_name().and_then(|name| name.to_str()).ok_or("stage name missing")?,
            "backupName": backup.file_name().and_then(|name| name.to_str()).ok_or("backup name missing")?,
            "hadCurrent": true,
            "directory": true,
            "phase": "committed",
            "fingerprints": fingerprints
        }))?,
    )?;
    let inspection_coordinator = test_coordinator(SqliteLibraryBackend::new(
        library.path(),
        environment.clone(),
    ));
    let refresh_generation = inspection_coordinator.request_refresh()?;
    let CommandResult::Completed { read_model, .. } =
        inspection_coordinator.execute(LibraryCommand::Refresh {
            generation: refresh_generation,
        })?
    else {
        return Err("recovery read-model refresh did not complete".into());
    };
    assert!(
        read_model
            .recovery_operations
            .iter()
            .any(|summary| summary.operation_id == target_failure.operation_id),
        "recovery operation was not published in the compact read model"
    );
    let inspection = inspection_coordinator.execute(LibraryCommand::InspectRecovery {
        generation: inspection_coordinator.current_generation()?,
        operation_id: target_failure.operation_id.clone(),
    })?;
    let CommandResult::RecoveryInspection { inspection, .. } = inspection else {
        return Err("recovery inspection did not complete".into());
    };
    assert_eq!(inspection.target, RecoveryTargetObservation::InSync);
    assert_eq!(inspection.journal, RecoveryJournalPlan::FinalizeCommitted);
    assert_eq!(inspection.recommendation, RecoveryRecommendation::Review);
    let rejected = inspection_coordinator.mutate(LibraryMutation::ResolveRecovery {
        operation_id: target_failure.operation_id.clone(),
        resolution: RecoveryResolution::Complete,
        reason: "attempted completion before explicit journal finalization".into(),
    });
    assert!(matches!(rejected, Err(CoordinatorError::Backend { .. })));
    let store = LibraryStore::open(library.path())?;
    assert_eq!(
        store
            .operation(&target_failure.operation_id)?
            .ok_or("target failure disappeared")?
            .state,
        OperationLedgerState::RecoveryRequired
    );
    drop(store);
    let finalized = inspection_coordinator.mutate(LibraryMutation::ResolveRecovery {
        operation_id: target_failure.operation_id,
        resolution: RecoveryResolution::FinalizeCommitted,
        reason: "verified and finalized the committed target journal".into(),
    })?;
    assert!(matches!(
        finalized,
        CommandResult::Mutation {
            outcome: MutationOutcome::RecoveryResolved {
                resolution: RecoveryResolution::FinalizeCommitted,
                ..
            },
            ..
        }
    ));
    assert!(!backup.exists());
    assert!(!journal.exists());

    let receipt_plan = plan_install(&resource, &files, &target, Some(&installation))?;
    let receipt_backend = SqliteLibraryBackend::new(library.path(), environment.clone());
    receipt_backend.inject_failure(FailurePoint::ReceiptRecorded);
    let receipt_coordinator = test_coordinator(receipt_backend);
    let failed = receipt_coordinator.mutate(LibraryMutation::Install {
        plan: Box::new(receipt_plan),
    });
    assert!(matches!(failed, Err(CoordinatorError::Backend { .. })));
    let mut store = LibraryStore::open(library.path())?;
    let receipt_failure = store
        .operations(None)?
        .into_iter()
        .find(|operation| operation.state == OperationLedgerState::RecoveryRequired)
        .ok_or("receipt failure was not marked for recovery")?;
    assert_eq!(
        store
            .read_model(&AwaitedDelivery::Nothing, None)?
            .attention_count,
        1
    );
    // The install finished (target, receipt, no journal): no resolution may record it failed.
    let reviewing = SqliteLibraryBackend::new(library.path(), environment.clone());
    assert_eq!(
        reviewing
            .inspect_operation(&receipt_failure)?
            .recommendation,
        RecoveryRecommendation::Complete
    );
    for resolution in [
        RecoveryResolution::CleanupStaged,
        RecoveryResolution::RestorePrevious,
        RecoveryResolution::Failed,
        RecoveryResolution::Cancelled,
    ] {
        let refused =
            reviewing.resolve_recovery(&receipt_failure.operation_id, resolution, "reviewed");
        assert_refused(&refused, |error| {
            recovery_invalid(
                error,
                "the operation's change is durable; resolve it as complete",
            )
        });
        assert_eq!(
            store
                .operation(&receipt_failure.operation_id)?
                .ok_or("operation missing")?
                .state,
            OperationLedgerState::RecoveryRequired,
            "{resolution:?}"
        );
    }
    store.resolve_recovery(
        &receipt_failure.operation_id,
        OperationLedgerState::Complete,
        Some("verified the newly recorded receipt and target bytes"),
    )?;
    drop(store);

    let current_installation = LibraryStore::open(library.path())?
        .authoritative_snapshot()?
        .installation_receipts
        .into_iter()
        .next()
        .ok_or("resolved receipt was not persisted")?;
    let plan_result = coordinator.execute(LibraryCommand::PrepareResourceDeletion {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        precondition: current_precondition(&coordinator, &resource.id)?,
    })?;
    let CommandResult::ResourceDeletionPlan { plan, .. } = plan_result else {
        return Err("availability removal plan did not complete".into());
    };
    let availability = plan
        .artifacts
        .iter()
        .find(|artifact| {
            artifact
                .installation_ids
                .iter()
                .any(|id| *id == current_installation.id)
        })
        .and_then(|artifact| plan.availability_removal(&artifact.artifact_id))
        .ok_or("installed availability was not planned")?;
    let result = coordinator.execute(LibraryCommand::Mutate {
        generation,
        mutation: LibraryMutation::RemoveAvailability {
            plan: Box::new(availability),
        },
    })?;
    assert!(matches!(
        result,
        CommandResult::Mutation {
            outcome: MutationOutcome::AvailabilityRemoved { .. },
            ..
        }
    ));
    let after_removal = LibraryStore::open(library.path())?.authoritative_snapshot()?;
    assert_eq!(
        after_removal.installation_receipts,
        [] as [domain::installation::InstallationReceipt; 0]
    );
    assert_eq!(after_removal.resources.len(), 1);
    assert_eq!(after_removal.resources[0].id, resource.id);
    assert!(!Path::new(&current_installation.artifact_root).exists());
    let store = LibraryStore::open(library.path())?;
    let operations = store.operations(None)?;
    assert_eq!(operations.len(), 8);
    assert_eq!(
        operations
            .iter()
            .filter(|operation| operation.state == OperationLedgerState::Failed)
            .count(),
        1
    );
    assert!(
        operations
            .iter()
            .filter(|operation| operation.state != OperationLedgerState::Failed)
            .all(|operation| operation.state == OperationLedgerState::Complete)
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn linked_group_finalizes_a_committed_owner_journal() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(home.path().join(".claude"))?;
    let environment = installed_home_environment(home.path());
    let configuration = HarnessConfiguration::new(true, [HarnessId::Codex, HarnessId::ClaudeCode]);
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        CreateResourceInput {
            kind: ResourceKind::Instruction,
            ..skill_input("Coordinated instruction", "# Both clients\n")
        },
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let owner = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::Codex && target.scope == Scope::User)
        .ok_or("owner missing")?;
    let alias = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::User)
        .ok_or("alias missing")?;
    let backend = SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment.clone(),
        configuration.clone(),
    );
    let coordinator = test_coordinator(backend);
    let CommandResult::LinkedInstallGroupPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareLinkedInstallPlan {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            owner_target_id: owner.id.to_string(),
            alias_target_id: alias.id.to_string(),
            precondition: current_precondition(&coordinator, &resource.id)?,
        })?
    else {
        return Err("linked plan missing".into());
    };
    let backend = SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment.clone(),
        configuration.clone(),
    );
    backend.inject_failure(FailurePoint::TargetWritten);
    let fingerprints = journal_fingerprints(&plan.owner_plan);
    let interrupted = test_coordinator(backend);
    assert_backend_refused(
        &interrupted.execute(LibraryCommand::Mutate {
            generation: interrupted.current_generation()?,
            mutation: LibraryMutation::InstallLinkedGroup {
                plan: Box::new(plan),
            },
        }),
        |error| injected(error, FailurePoint::TargetWritten),
    );
    // The owner's swap committed; a crash left its journal behind.
    let codex = home.path().join(".codex");
    assert!(codex.join("AGENTS.md").is_file());
    let id = "6a1f7a9e-0c1d-4b8e-9f00-000000000001";
    let journal = codex.join(format!(".AGENTS.md.kitling-{id}.journal.json"));
    fs::write(
        &journal,
        serde_json::to_vec(&json!({
            "artifactName": "AGENTS.md",
            "stageName": format!(".AGENTS.md.kitling-{id}.stage"),
            "backupName": format!(".AGENTS.md.kitling-{id}.backup"),
            "hadCurrent": false,
            "directory": false,
            "phase": "committed",
            "fingerprints": fingerprints,
        }))?,
    )?;
    let record = LibraryStore::open(library.path())?
        .operations(Some(OperationLedgerState::RecoveryRequired))?
        .into_iter()
        .find(|record| record.kind == "install-linked-group")
        .ok_or("group recovery missing")?;
    let reopened = SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment,
        configuration,
    );
    let inspection = reopened.inspect_operation(&record)?;
    assert_eq!(
        inspection.journal,
        engine::recovery::RecoveryJournalPlan::FinalizeCommitted,
        "{inspection:?}"
    );

    reopened.resolve_recovery(
        &record.operation_id,
        RecoveryResolution::FinalizeCommitted,
        "owner swap committed",
    )?;

    assert!(!journal.exists());
    assert_eq!(
        load_test_snapshot(library.path())?
            .installation_receipts
            .len(),
        2
    );
    assert_eq!(
        LibraryStore::open(library.path())?
            .operation(&record.operation_id)?
            .ok_or("operation missing")?
            .state,
        OperationLedgerState::Complete
    );
    Ok(())
}

fn journal_fingerprints(plan: &domain::installation::InstallPlan) -> serde_json::Value {
    use harnesses::fingerprint::{TargetArtifactEntry, TargetEntryKind, target_fingerprint};
    let desired = if plan.changes.is_empty() {
        plan.expected_target_fingerprint.clone()
    } else {
        let entries = plan
            .changes
            .iter()
            .filter_map(|change| {
                change
                    .after_digest
                    .as_ref()
                    .map(|digest| TargetArtifactEntry {
                        path: change.path.clone(),
                        digest: digest.clone(),
                        executable: change.executable,
                        kind: TargetEntryKind::File,
                        size: change.size,
                    })
            })
            .collect::<Vec<_>>();
        target_fingerprint(&entries)
    };
    json!({ "previous": plan.expected_target_fingerprint, "desired": desired })
}

type PlannedFirst = (Result<CommandResult, String>, String, Vec<String>);

fn plan_first_of_two(
    harness: HarnessId,
    damage_second: bool,
) -> Result<PlannedFirst, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".claude"))?;
    fs::create_dir_all(home.path().join(".cursor"))?;
    let environment = installed_home_environment(home.path());
    let authoring = ResourceAuthoring::default();
    let planned =
        authoring.create_resource(library.path(), skill_input("Planned", "# Planned\n"))?;
    let other = authoring.create_resource(library.path(), skill_input("Other", "# Other\n"))?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == harness && target.scope == Scope::User)
        .cloned()
        .ok_or("no user Target")?;
    let coordinator = test_coordinator(SqliteLibraryBackend::new(library.path(), environment));
    coordinator.execute(LibraryCommand::ObservePlugins {
        generation: coordinator.current_generation()?,
    })?;
    let precondition = current_precondition(&coordinator, &planned.id)?;
    if damage_second {
        let file = storage::canonical_resource_root(library.path(), &other.id)?
            .join(&other.files[0].relative_path);
        fs::write(&file, "damaged after it was recorded")?;
    }
    let _ = storage::test_support::take_verified_bundles();
    let result = coordinator
        .execute(LibraryCommand::PrepareInstallPlan {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(planned.id.clone()),
            target_id: target.id.to_string(),
            expected_target_root: target
                .install_root(planned.kind)
                .to_string_lossy()
                .into_owned(),
            precondition,
            targets: None,
        })
        .map_err(|error| error.to_string());
    Ok((
        result,
        planned.id.to_string(),
        storage::test_support::take_verified_bundles(),
    ))
}

/// Planning one Resource reads only that Resource's canonical files, so another Resource's
/// damaged file never stops it.
#[test]
fn prepare_install_plan_reads_only_its_own_canonical_files() -> Result<(), Box<dyn Error>> {
    for harness in [HarnessId::ClaudeCode, HarnessId::Cursor] {
        let (result, _, _) = plan_first_of_two(harness, true)?;
        assert!(
            matches!(result, Ok(CommandResult::TargetInstallPlan { .. })),
            "{harness:?}: {result:?}"
        );
    }
    Ok(())
}

#[test]
fn one_install_plan_verifies_at_most_one_bundle() -> Result<(), Box<dyn Error>> {
    for harness in [HarnessId::ClaudeCode, HarnessId::Cursor] {
        let (result, planned, verified) = plan_first_of_two(harness, false)?;
        assert!(
            matches!(result, Ok(CommandResult::TargetInstallPlan { .. })),
            "{harness:?}: {result:?}"
        );
        // The detail read just before verified it, so the plan may reuse that bundle.
        assert!(
            verified.len() <= 1 && verified.iter().all(|id| *id == planned),
            "{harness:?}: {verified:?}"
        );
    }
    Ok(())
}
