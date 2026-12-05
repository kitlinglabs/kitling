//! Availability removal, resource deletion, and removal recovery.

use super::*;

#[test]
#[allow(clippy::too_many_lines)]
fn delete_resource_removes_clean_install_and_adopted_source_once() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let native_skill = home.path().join(".cursor/skills/delete-me");
    fs::create_dir_all(&native_skill)?;
    fs::write(
        native_skill.join("SKILL.md"),
        "---\nname: delete-me\ndescription: Delete me\n---\n\n# Delete me\n",
    )?;
    let environment = HarnessEnvironment::for_home(home.path());
    let discovery = discover_native_resources(&environment, &[])?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone()),
        CoordinatorConfig::default(),
    );
    let adopted = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discovery.candidates.into_boxed_slice(),
        },
    })?;
    assert!(matches!(
        adopted,
        CommandResult::Mutation {
            outcome: MutationOutcome::Adoption {
                adopted_count: 1,
                ..
            },
            ..
        }
    ));
    let resource = load_test_snapshot(library.path())?
        .resources
        .into_iter()
        .next()
        .ok_or("adopted resource missing")?;
    let mut with_targets = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut with_targets, &environment);
    let target = with_targets
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::Cursor && target.scope == Scope::User)
        .cloned()
        .ok_or("cursor deletion target missing")?;
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&with_targets, "delete-resource-targets")?;
    let files = load_resource_files(library.path(), &resource)?;
    let install_plan = plan_install(&resource, &files, &target, None)?;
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
    assert!(native_skill.exists());

    let current = load_test_snapshot(library.path())?;
    let plan_result = coordinator.execute(LibraryCommand::PrepareResourceDeletion {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        precondition: current_precondition(&coordinator, &resource.id)?,
    })?;
    let CommandResult::ResourceDeletionPlan { plan, .. } = plan_result else {
        return Err("clean deletion plan did not complete".into());
    };
    assert_eq!(
        plan.artifacts.len(),
        1,
        "receipt/source path must be deduplicated: {:?}",
        plan.artifacts
    );
    assert!(
        plan.is_executable(),
        "deletion plan blocked: {:?}",
        plan.artifacts
    );
    assert_eq!(
        plan.artifacts[0].state,
        engine::insights::deletion::DeletionArtifactState::Clean
    );
    assert_eq!(current.resources.len(), 1);

    let deleted = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    })?;
    assert!(matches!(
        deleted,
        CommandResult::Mutation {
            outcome: MutationOutcome::ResourceDeleted {
                native_artifact_count: 1,
                ..
            },
            ..
        }
    ));
    assert!(!native_skill.exists());
    assert!(!library.path().join("resources").join(&resource.id).exists());
    let final_snapshot = load_test_snapshot(library.path())?;
    assert_eq!(
        final_snapshot.resources,
        [] as [domain::resource::Resource; 0]
    );
    assert!(
        final_snapshot
            .resources
            .iter()
            .all(|resource| resource.sources.is_empty())
    );
    assert_eq!(
        final_snapshot.installation_receipts,
        [] as [domain::installation::InstallationReceipt; 0]
    );
    Ok(())
}

/// A harness copy that differs from the Library only by an invocation key (here Cursor's
/// `disable-model-invocation: true`) is the copy adoption already treats as Kitling's to update,
/// so deleting the Resource everywhere removes it too instead of waiting on it as a change.
#[test]
fn a_copy_that_differs_only_by_invocation_keys_is_deleted() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let shared = home.path().join(".agents/skills/zero-cost");
    let cursor = home.path().join(".cursor/skills/zero-cost");
    fs::create_dir_all(&shared)?;
    fs::create_dir_all(&cursor)?;
    fs::write(
        shared.join("SKILL.md"),
        "---\nname: zero-cost\ndescription: Zero-cost abstractions\n---\n\n# Zero cost\n",
    )?;
    fs::write(
        cursor.join("SKILL.md"),
        "---\nname: zero-cost\ndescription: Zero-cost abstractions\ndisable-model-invocation: true\n---\n\n# Zero cost\n",
    )?;
    let environment = HarnessEnvironment::for_home(home.path());
    let discovery = discover_native_resources(&environment, &[])?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discovery.candidates.into_boxed_slice(),
        },
    })?;
    let snapshot = load_test_snapshot(library.path())?;
    let [resource] = snapshot.resources.as_slice() else {
        return Err(format!("expected one Resource, got {:?}", snapshot.resources).into());
    };

    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            precondition: current_precondition(&coordinator, &resource.id)?,
        })?
    else {
        return Err("deletion plan did not complete".into());
    };
    assert!(
        plan.is_executable(),
        "deletion plan blocked: {:?}",
        plan.artifacts
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    })?;
    assert!(!shared.exists(), "the shared copy is removed");
    assert!(!cursor.exists(), "Cursor's copy is removed");
    assert_eq!(
        load_test_snapshot(library.path())?.resources,
        [] as [domain::resource::Resource; 0]
    );
    Ok(())
}

/// A copy that changed in a harness holds content the Library can't give back, so a plain
/// deletion plan waits on it. Once the person confirms deleting it anyway, the matching copies
/// are removed as usual and the changed copy goes to the Trash with its bytes intact, so a wrong
/// click can still be undone. An unconfirmed plan never touches it.
#[test]
fn a_confirmed_changed_copy_goes_to_the_trash() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let trash = tempdir()?;
    let shared = home.path().join(".agents/skills/sheets");
    let opencode = home.path().join(".config/opencode/skills/sheets");
    fs::create_dir_all(&shared)?;
    fs::create_dir_all(&opencode)?;
    let library_text = "---\nname: sheets\ndescription: Spreadsheets\n---\n\n# Sheets\n";
    let changed_text =
        "---\nname: sheets\ndescription: Spreadsheets\n---\n\n# Sheets\n\nAn older version.\n";
    fs::write(shared.join("SKILL.md"), library_text)?;
    fs::write(opencode.join("SKILL.md"), library_text)?;
    let environment = HarnessEnvironment::for_home(home.path());
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone())
            .with_trash_folder(trash.path()),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discover_native_resources(&environment, &[])?
                .candidates
                .into_boxed_slice(),
        },
    })?;
    // OpenCode's copy changes after adoption, as an older install or an edit would leave it.
    fs::write(opencode.join("SKILL.md"), changed_text)?;
    let snapshot = load_test_snapshot(library.path())?;
    let [resource] = snapshot.resources.as_slice() else {
        return Err(format!("expected one Resource, got {:?}", snapshot.resources).into());
    };

    let CommandResult::ResourceDeletionPlan { mut plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            precondition: current_precondition(&coordinator, &resource.id)?,
        })?
    else {
        return Err("deletion plan did not complete".into());
    };
    assert!(
        !plan.is_executable(),
        "a changed copy waits until the person confirms it: {:?}",
        plan.artifacts
    );
    plan.confirm_changed_copies();
    assert!(
        plan.is_executable(),
        "confirmed plan still blocked: {:?}",
        plan.artifacts
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    })?;

    assert!(!shared.exists(), "the matching copy is removed");
    assert!(!opencode.exists(), "the changed copy leaves its folder");
    let trashed = fs::read_dir(trash.path())?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    let [trashed] = trashed.as_slice() else {
        return Err(format!("expected only the changed copy in the Trash, got {trashed:?}").into());
    };
    assert_eq!(fs::read_to_string(trashed.join("SKILL.md"))?, changed_text);
    assert_eq!(
        load_test_snapshot(library.path())?.resources,
        [] as [domain::resource::Resource; 0]
    );
    Ok(())
}

/// A changed copy the person confirmed must still hold what they were shown: one that changed
/// again since the plan stops the whole deletion before anything is removed or trashed.
#[test]
fn a_confirmed_copy_that_changed_again_stops_the_deletion() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let trash = tempdir()?;
    let shared = home.path().join(".agents/skills/sheets");
    let opencode = home.path().join(".config/opencode/skills/sheets");
    fs::create_dir_all(&shared)?;
    fs::create_dir_all(&opencode)?;
    let library_text = "---\nname: sheets\ndescription: Spreadsheets\n---\n\n# Sheets\n";
    fs::write(shared.join("SKILL.md"), library_text)?;
    fs::write(opencode.join("SKILL.md"), library_text)?;
    let environment = HarnessEnvironment::for_home(home.path());
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone())
            .with_trash_folder(trash.path()),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discover_native_resources(&environment, &[])?
                .candidates
                .into_boxed_slice(),
        },
    })?;
    fs::write(
        opencode.join("SKILL.md"),
        format!("{library_text}\nAn edit.\n"),
    )?;
    let snapshot = load_test_snapshot(library.path())?;
    let [resource] = snapshot.resources.as_slice() else {
        return Err(format!("expected one Resource, got {:?}", snapshot.resources).into());
    };
    let CommandResult::ResourceDeletionPlan { mut plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            precondition: current_precondition(&coordinator, &resource.id)?,
        })?
    else {
        return Err("deletion plan did not complete".into());
    };
    plan.confirm_changed_copies();
    let edited_again = format!("{library_text}\nAn edit, and another.\n");
    fs::write(opencode.join("SKILL.md"), &edited_again)?;

    let rejected = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    });
    assert!(
        matches!(
            &rejected,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Index(LibraryError::Conflict(message)),
                ..
            }) if message == "native source changed after deletion was prepared"
        ),
        "{rejected:?}"
    );
    assert!(shared.join("SKILL.md").is_file(), "the matching copy stays");
    assert_eq!(fs::read_to_string(opencode.join("SKILL.md"))?, edited_again);
    assert_eq!(
        fs::read_dir(trash.path())?.count(),
        0,
        "nothing was trashed"
    );
    assert_eq!(load_test_snapshot(library.path())?.resources.len(), 1);
    Ok(())
}

/// The plan for the Cursor fixture's Resource once its delivered copy holds `edited` instead of
/// what Kitling wrote, confirmed for the Trash; and that copy's folder.
fn confirmed_edited_delivery(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource: &domain::resource::Resource,
    edited: &str,
) -> Result<(engine::insights::deletion::ResourceDeletionPlan, PathBuf), Box<dyn Error>> {
    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            precondition: current_precondition(coordinator, &resource.id)?,
        })?
    else {
        return Err("deletion plan did not complete".into());
    };
    let delivered = PathBuf::from(&plan.artifacts[0].display_path);
    fs::write(delivered.join("SKILL.md"), edited)?;
    let CommandResult::ResourceDeletionPlan { mut plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            precondition: current_precondition(coordinator, &resource.id)?,
        })?
    else {
        return Err("deletion plan did not complete".into());
    };
    assert!(!plan.is_executable(), "{:?}", plan.artifacts);
    plan.confirm_changed_copies();
    assert!(plan.is_executable(), "{:?}", plan.artifacts);
    Ok((plan, delivered))
}

/// A copy Kitling delivered and the person then edited is theirs too: confirmed, it goes to the
/// Trash with their edit (a fixture home's own `.Trash`, never the person's), and the Resource
/// and its receipt are deleted.
#[test]
fn a_confirmed_edited_delivery_goes_to_the_trash() -> Result<(), Box<dyn Error>> {
    let (library, home, resource, _, coordinator) = setup_installed_cursor_resource()?;
    let edited = "---\nname: edited\n---\n\nThe person's note.\n";
    let (plan, delivered) = confirmed_edited_delivery(&coordinator, &resource, edited)?;
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    })?;

    assert!(!delivered.exists(), "the edited copy leaves Cursor");
    let trashed = fs::read_dir(home.path().join(".Trash"))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    let [trashed] = trashed.as_slice() else {
        return Err(format!("expected only the edited copy in the Trash, got {trashed:?}").into());
    };
    assert_eq!(fs::read_to_string(trashed.join("SKILL.md"))?, edited);
    let after = load_test_snapshot(library.path())?;
    assert_eq!(after.resources, [] as [domain::resource::Resource; 0]);
    assert_eq!(
        after.installation_receipts,
        [] as [domain::installation::InstallationReceipt; 0]
    );
    Ok(())
}

/// An interrupted deletion that confirmed a changed copy: a copy still holding the confirmed
/// bytes was not touched, so the deletion can be marked failed; one already in the Trash counts
/// as removed, a removal in progress left for review.
#[test]
fn removal_recovery_counts_a_trashed_copy_as_removed() -> Result<(), Box<dyn Error>> {
    for (point, recommendation, observed) in [
        (
            FailurePoint::TargetWritten,
            RecoveryRecommendation::Failed,
            RecoveryTargetObservation::InSync,
        ),
        (
            FailurePoint::NativeArtifactRemoved,
            RecoveryRecommendation::Review,
            RecoveryTargetObservation::Missing,
        ),
    ] {
        let (library, home, resource, _, coordinator) = setup_installed_cursor_resource()?;
        let (plan, delivered) =
            confirmed_edited_delivery(&coordinator, &resource, "The person's note.\n")?;
        let backend =
            SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path()));
        backend.inject_failure(point);
        let failed = LibraryCoordinator::new(
            LibraryId::from_u128(1),
            backend,
            CoordinatorConfig::default(),
        );
        let result = failed.execute(LibraryCommand::Mutate {
            generation: failed.current_generation()?,
            mutation: LibraryMutation::DeleteResource {
                plan: Box::new(plan),
            },
        });
        assert!(
            matches!(result, Err(CoordinatorError::Backend { .. })),
            "{point:?}: {result:?}"
        );
        assert_eq!(
            delivered.exists(),
            point == FailurePoint::TargetWritten,
            "{point:?}"
        );
        let operation = LibraryStore::open(library.path())?
            .operations(Some(OperationLedgerState::RecoveryRequired))?
            .into_iter()
            .find(|record| recovery::is_removal(&record.kind))
            .ok_or("recovery missing")?;
        let inspection =
            SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path()))
                .inspect_operation(&operation)?;
        assert_eq!(
            (inspection.recommendation, inspection.target),
            (recommendation, observed),
            "{point:?}: {inspection:?}"
        );
    }
    Ok(())
}

#[test]
fn shared_symlink_availability_removal_keeps_the_library_resource() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let shared_skill = home.path().join(".agents/skills/shared-skill");
    let claude_skills = home.path().join(".claude/skills");
    fs::create_dir_all(&shared_skill)?;
    fs::create_dir_all(&claude_skills)?;
    fs::write(
        shared_skill.join("SKILL.md"),
        "---\nname: shared-skill\ndescription: Shared skill\n---\n\n# Shared skill\n",
    )?;
    std::os::unix::fs::symlink(&shared_skill, claude_skills.join("shared-skill"))?;
    let environment = HarnessEnvironment::for_home(home.path());
    let discovery = discover_native_resources(&environment, &[])?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone()),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discovery.candidates.into_boxed_slice(),
        },
    })?;
    let mut snapshot = load_test_snapshot(library.path())?;
    assert_eq!(snapshot.resources.len(), 1);
    apply_harness_inventory(&mut snapshot, &environment);
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "shared-availability-targets")?;
    let resource = snapshot.resources[0].clone();
    let claude_source = resource
        .sources
        .iter()
        .find(|source| source.harness == HarnessId::ClaudeCode)
        .ok_or("Claude Code source was not coalesced into the shared Resource")?;

    let plan_result = coordinator.execute(LibraryCommand::PrepareResourceDeletion {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        precondition: current_precondition(&coordinator, &resource.id)?,
    })?;
    let CommandResult::ResourceDeletionPlan { plan, .. } = plan_result else {
        return Err("shared availability plan did not complete".into());
    };
    assert_eq!(plan.artifacts.len(), 1, "shared path was not deduplicated");
    let artifact = &plan.artifacts[0];
    assert!(artifact.source_ids.contains(&claude_source.id));
    assert!(artifact.harnesses.contains(&HarnessId::ClaudeCode));
    assert!(!artifact.harnesses.contains(&HarnessId::Codex));
    assert!(
        plan.is_executable(),
        "shared plan was blocked: {artifact:?}"
    );
    let removal = plan
        .availability_removal(&artifact.artifact_id)
        .ok_or("shared availability was not selectable")?;

    let removed = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::RemoveAvailability {
            plan: Box::new(removal),
        },
    })?;
    assert!(matches!(
        removed,
        CommandResult::Mutation {
            outcome: MutationOutcome::AvailabilityRemoved { .. },
            ..
        }
    ));
    assert!(!shared_skill.exists());
    let final_snapshot = load_test_snapshot(library.path())?;
    assert_eq!(final_snapshot.resources.len(), 1);
    assert!(
        final_snapshot.resources[0]
            .sources
            .iter()
            .filter(|source| artifact.source_ids.contains(&source.id))
            .all(|source| source.status == SourceStatus::Missing)
    );
    assert_eq!(
        final_snapshot.installation_receipts,
        [] as [domain::installation::InstallationReceipt; 0]
    );
    assert!(
        library
            .path()
            .join("resources")
            .join(&resource.id)
            .join("canonical")
            .exists()
    );
    Ok(())
}

#[cfg(unix)]
#[test]
#[allow(clippy::too_many_lines)]
fn delete_resource_removes_shared_source_and_tracked_symlink_aliases() -> Result<(), Box<dyn Error>>
{
    use std::os::unix::fs::symlink;

    let library = tempdir()?;
    let home = tempdir()?;
    let shared_skill = home.path().join(".agents/skills/delete-shared");
    let claude_alias = home.path().join(".claude/skills/delete-shared");
    fs::create_dir_all(&shared_skill)?;
    fs::write(
        shared_skill.join("SKILL.md"),
        "---\nname: delete-shared\ndescription: Shared deletion fixture\n---\n\n# Delete shared\n",
    )?;
    fs::create_dir_all(home.path().join(".claude/skills"))?;
    symlink("../../.agents/skills/delete-shared", &claude_alias)?;
    fs::create_dir_all(home.path().join(".codex"))?;

    let environment = HarnessEnvironment::for_home(home.path());
    let discovery = discover_native_resources(&environment, &[])?;
    let shared_real = shared_skill.canonicalize()?.to_string_lossy().into_owned();
    let candidate = discovery
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "delete-shared")
        .ok_or("shared discovery candidate missing")?;
    assert_eq!(
        candidate.item.locations.len(),
        4,
        "unexpected shared discovery locations: {:?}",
        candidate.item.locations
    );
    assert!(candidate.item.locations.iter().any(|location| {
        location.harness == HarnessId::ClaudeCode
            && location.logical_path == claude_alias.to_string_lossy()
            && location.real_path == shared_real
    }));
    assert_eq!(
        candidate
            .item
            .locations
            .iter()
            .filter(|location| location.logical_path == claude_alias.to_string_lossy())
            .count(),
        2,
        "both Claude and Cursor aliases should be retained"
    );

    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discovery.candidates.into_boxed_slice(),
        },
    })?;
    let resource = load_test_snapshot(library.path())?
        .resources
        .into_iter()
        .find(|resource| resource.name == "delete-shared")
        .ok_or("adopted shared resource missing")?;
    assert_eq!(resource.sources.len(), 4);

    let plan_result = coordinator.execute(LibraryCommand::PrepareResourceDeletion {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        precondition: current_precondition(&coordinator, &resource.id)?,
    })?;
    let CommandResult::ResourceDeletionPlan { plan, .. } = plan_result else {
        return Err("shared alias deletion plan did not complete".into());
    };
    assert_eq!(plan.artifacts.len(), 1);
    assert_eq!(plan.artifacts[0].source_ids.len(), 4);
    assert_eq!(plan.artifacts[0].source_paths.len(), 4);
    assert!(
        plan.is_executable(),
        "shared alias plan was blocked: {plan:?}"
    );

    let retargeted = home.path().join("elsewhere/delete-shared");
    fs::create_dir_all(&retargeted)?;
    fs::remove_file(&claude_alias)?;
    symlink(&retargeted, &claude_alias)?;
    let rejected = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan.clone()),
        },
    });
    assert!(
        matches!(
            &rejected,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Index(LibraryError::Conflict(message)),
                ..
            }) if message == "native source changed after deletion was prepared"
        ),
        "{rejected:?}"
    );
    assert!(shared_skill.is_dir());
    assert!(
        fs::symlink_metadata(&claude_alias)?
            .file_type()
            .is_symlink()
    );

    fs::remove_file(&claude_alias)?;
    fs::write(&claude_alias, "user replacement")?;
    let replaced = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan.clone()),
        },
    });
    assert!(
        matches!(
            &replaced,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Index(LibraryError::Conflict(message)),
                ..
            }) if message == "native source changed after deletion was prepared"
        ),
        "{replaced:?}"
    );
    assert!(shared_skill.is_dir());
    assert_eq!(fs::read_to_string(&claude_alias)?, "user replacement");

    fs::remove_file(&claude_alias)?;
    symlink("../../.agents/skills/delete-shared", &claude_alias)?;

    let deleted = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    })?;
    assert!(matches!(
        deleted,
        CommandResult::Mutation {
            outcome: MutationOutcome::ResourceDeleted {
                native_artifact_count: 1,
                ..
            },
            ..
        }
    ));
    assert!(fs::symlink_metadata(&claude_alias).is_err());
    assert!(fs::symlink_metadata(&shared_skill).is_err());
    assert_eq!(
        load_test_snapshot(library.path())?.resources,
        [] as [domain::resource::Resource; 0]
    );
    Ok(())
}

#[test]
fn removal_recovery_distinguishes_checkpoints_and_rejects_unproven_completion()
-> Result<(), Box<dyn Error>> {
    for availability in [false, true] {
        for point in [
            FailurePoint::TargetWritten,
            FailurePoint::NativeArtifactRemoved,
            FailurePoint::ReceiptRecorded,
        ] {
            check_removal_recovery(availability, point)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn check_removal_recovery(availability: bool, point: FailurePoint) -> Result<(), Box<dyn Error>> {
    let (library, home, resource, _, coordinator) = setup_installed_cursor_resource()?;
    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            precondition: current_precondition(&coordinator, &resource.id)?,
        })?
    else {
        return Err("plan missing".into());
    };
    let artifact_path = PathBuf::from(&plan.artifacts[0].display_path);
    let mutation = if availability {
        LibraryMutation::RemoveAvailability {
            plan: Box::new(AvailabilityRemovalPlan {
                resource_id: plan.resource_id,
                precondition: plan.precondition,
                artifact: plan.artifacts[0].clone(),
                created_at_ms: plan.created_at_ms,
            }),
        }
    } else {
        LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        }
    };
    let backend =
        SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path()));
    backend.inject_failure(point);
    let failed = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend,
        CoordinatorConfig::default(),
    );
    assert!(
        failed
            .execute(LibraryCommand::Mutate {
                generation: failed.current_generation()?,
                mutation
            })
            .is_err()
    );
    let operation = LibraryStore::open(library.path())?
        .operations(Some(OperationLedgerState::RecoveryRequired))?
        .into_iter()
        .find(|record| recovery::is_removal(&record.kind))
        .ok_or("recovery missing")?;
    let reopened =
        SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path()));
    let inspection = reopened.inspect_operation(&operation)?;
    let untouched = matches!(point, FailurePoint::TargetWritten);
    // The metadata publication committed before the failure: the removal is done.
    let committed = matches!(point, FailurePoint::ReceiptRecorded);
    assert_eq!(
        inspection.recommendation,
        if untouched {
            RecoveryRecommendation::Failed
        } else if committed {
            RecoveryRecommendation::Complete
        } else {
            RecoveryRecommendation::Review
        },
        "{availability}, {point:?}: {inspection:?}"
    );
    assert_ne!(inspection.target, RecoveryTargetObservation::NotApplicable);
    if committed {
        // A durable removal is never recorded as failed.
        assert!(
            reopened
                .resolve_recovery(
                    &operation.operation_id,
                    RecoveryResolution::Failed,
                    "reviewed"
                )
                .is_err(),
            "{availability}"
        );
        reopened.resolve_recovery(
            &operation.operation_id,
            RecoveryResolution::Complete,
            "verified removal",
        )?;
        assert_eq!(
            LibraryStore::open(library.path())?
                .operation(&operation.operation_id)?
                .ok_or("operation missing")?
                .state,
            OperationLedgerState::Complete
        );
        return Ok(());
    }
    assert!(
        reopened
            .resolve_recovery(
                &operation.operation_id,
                RecoveryResolution::Complete,
                "reviewed"
            )
            .is_err()
    );
    if untouched {
        fs::write(artifact_path.join("SKILL.md"), "independent native changes")?;
        assert_eq!(
            reopened.inspect_operation(&operation)?.recommendation,
            RecoveryRecommendation::Review
        );
        assert!(
            reopened
                .resolve_recovery(
                    &operation.operation_id,
                    RecoveryResolution::Complete,
                    "stale review"
                )
                .is_err()
        );
    }
    let mut legacy = operation.clone();
    legacy.details_json =
        serde_json::to_string(&json!({"mutation": legacy.kind, "resourceId": resource.id}))?;
    assert_eq!(
        reopened.inspect_operation(&legacy)?.recommendation,
        RecoveryRecommendation::Review
    );
    assert!(!operation.details_json.contains("displayPath"));
    assert!(!operation.details_json.contains("sourcePaths"));
    let original: serde_json::Value = serde_json::from_str(&operation.details_json)?;
    for (field, value) in [
        ("version", json!(99)),
        ("artifacts", json!([])),
        (
            "artifacts",
            json!([original["artifacts"][0], original["artifacts"][0]]),
        ),
    ] {
        let mut incomplete = operation.clone();
        let mut details = original.clone();
        details[field] = value;
        incomplete.details_json = serde_json::to_string(&details)?;
        assert_eq!(
            reopened.inspect_operation(&incomplete)?.recommendation,
            RecoveryRecommendation::Review
        );
    }
    let mut mismatched = operation.clone();
    mismatched.kind = "install".into();
    assert!(reopened.inspect_operation(&mismatched).is_err());
    // An inspection that cannot run (here a busy Library) never lets Failed through; the
    // refusal is retryable once the Library is free.
    let busy = storage::authoring::LibraryWriteSession::acquire(library.path())?;
    assert!(
        reopened
            .resolve_recovery(
                &operation.operation_id,
                RecoveryResolution::Failed,
                "reviewed while busy",
            )
            .is_err(),
        "{availability}, {point:?}"
    );
    drop(busy);
    assert_eq!(
        LibraryStore::open(library.path())?
            .operation(&operation.operation_id)?
            .ok_or("operation missing")?
            .state,
        OperationLedgerState::RecoveryRequired
    );
    reopened.resolve_recovery(
        &operation.operation_id,
        RecoveryResolution::Failed,
        "native state manually reviewed",
    )?;
    assert_eq!(
        LibraryStore::open(library.path())?
            .operation(&operation.operation_id)?
            .ok_or("operation missing")?
            .state,
        OperationLedgerState::Failed
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn delete_resource_records_recovery_after_a_later_native_root_fails() -> Result<(), Box<dyn Error>>
{
    let (library, home, resource, target, coordinator) = setup_installed_cursor_resource()?;
    let second_root = home.path().join(".cursor-second/skills");
    fs::create_dir_all(&second_root)?;
    let mut second_target = target;
    second_target.id = storage::test_support::test_id("cursor-user-second");
    second_target.label = "Cursor second root".into();
    second_target.root_path = home
        .path()
        .join(".cursor-second")
        .to_string_lossy()
        .into_owned();
    second_target.install_roots.skill = Some(second_root.to_string_lossy().into_owned());
    let mut with_second_target = load_test_snapshot(library.path())?;
    with_second_target.targets.push(second_target.clone());
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&with_second_target, "delete-resource-second-target")?;
    let files = load_resource_files(library.path(), &resource)?;
    let second_install_plan = plan_install(&resource, &files, &second_target, None)?;
    let installed = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::Install {
            plan: Box::new(second_install_plan),
        },
    })?;
    assert!(matches!(
        installed,
        CommandResult::Mutation {
            outcome: MutationOutcome::Installed { .. },
            ..
        }
    ));
    let before = load_test_snapshot(library.path())?;
    let roots = before
        .installation_receipts
        .iter()
        .map(|installation| installation.artifact_root.clone())
        .collect::<Vec<_>>();
    assert_eq!(roots.len(), 2);
    let plan_result = coordinator.execute(LibraryCommand::PrepareResourceDeletion {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        precondition: current_precondition(&coordinator, &resource.id)?,
    })?;
    let CommandResult::ResourceDeletionPlan { plan, .. } = plan_result else {
        return Err("multi-root deletion plan did not complete".into());
    };
    assert_eq!(plan.artifacts.len(), 2);

    let failing_backend =
        SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path()));
    failing_backend.inject_failure(FailurePoint::NativeArtifactRemoved);
    let failing_coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        failing_backend,
        CoordinatorConfig::default(),
    );
    let failed = failing_coordinator.execute(LibraryCommand::Mutate {
        generation: failing_coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    });
    assert!(matches!(failed, Err(CoordinatorError::Backend { .. })));
    assert!(
        load_test_snapshot(library.path())?
            .resources
            .iter()
            .any(|item| { item.id == resource.id })
    );
    let after_roots = roots
        .iter()
        .map(|root| Path::new(root).exists())
        .collect::<Vec<_>>();
    assert!(after_roots.iter().any(|exists| !exists));
    assert!(after_roots.iter().any(|exists| *exists));
    let operation = LibraryStore::open(library.path())?
        .operations(Some(OperationLedgerState::RecoveryRequired))?
        .into_iter()
        .find(|operation| operation.kind == "delete-resource")
        .ok_or("partial native deletion was not marked for recovery")?;
    assert!(operation.details_json.contains("artifactId"));
    let reopened =
        SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path()));
    let inspection = reopened.inspect_operation(&operation)?;
    assert_eq!(inspection.recommendation, RecoveryRecommendation::Review);
    assert_eq!(
        inspection.target,
        RecoveryTargetObservation::Modified,
        "{inspection:?}"
    );
    assert!(inspection.explanation.contains("1 of 2"));
    assert!(
        reopened
            .resolve_recovery(
                &operation.operation_id,
                RecoveryResolution::Complete,
                "reviewed"
            )
            .is_err()
    );
    reopened.resolve_recovery(
        &operation.operation_id,
        RecoveryResolution::Failed,
        "partial removal reviewed; remaining artifacts retained",
    )?;
    let resolved = LibraryStore::open(library.path())?
        .operation(&operation.operation_id)?
        .ok_or("resolved operation missing")?;
    let again = reopened.inspect_operation(&resolved)?;
    assert_eq!(again.ledger_state, "failed");
    assert_eq!(again.target, inspection.target);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn delete_resource_blocks_stale_or_modified_plans_and_tolerates_missing_artifact()
-> Result<(), Box<dyn Error>> {
    let (library, _home, resource, _target, coordinator) = setup_installed_cursor_resource()?;
    let plan_result = coordinator.execute(LibraryCommand::PrepareResourceDeletion {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        precondition: current_precondition(&coordinator, &resource.id)?,
    })?;
    let CommandResult::ResourceDeletionPlan { plan, .. } = plan_result else {
        return Err("deletion precondition plan did not complete".into());
    };

    let mut stale = plan.clone();
    stale.created_at_ms = chrono::Utc::now().timestamp_millis()
        - i64::try_from(engine::insights::deletion::DEFAULT_DELETION_PLAN_MAX_AGE_MS)
            .unwrap_or(i64::MAX)
        - 1;
    let stale_result = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(stale),
        },
    });
    assert!(matches!(
        stale_result,
        Err(CoordinatorError::Backend { .. })
    ));
    assert_eq!(load_test_snapshot(library.path())?.resources.len(), 1);

    let installed = load_test_snapshot(library.path())?
        .installation_receipts
        .into_iter()
        .next()
        .ok_or("installation receipt missing")?;
    let native_file = Path::new(
        &installed
            .files
            .first()
            .ok_or("installation file missing")?
            .absolute_path,
    )
    .to_path_buf();
    fs::write(&native_file, "modified outside Kitling")?;
    let modified_result = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan.clone()),
        },
    });
    assert!(matches!(
        modified_result,
        Err(CoordinatorError::Backend { .. })
    ));
    assert!(native_file.exists());
    assert_eq!(load_test_snapshot(library.path())?.resources.len(), 1);

    fs::remove_dir_all(&installed.artifact_root)?;
    let missing_result = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    })?;
    assert!(matches!(
        missing_result,
        CommandResult::Mutation {
            outcome: MutationOutcome::ResourceDeleted {
                native_artifact_count: 0,
                ..
            },
            ..
        }
    ));
    assert_eq!(
        load_test_snapshot(library.path())?.resources,
        [] as [domain::resource::Resource; 0]
    );
    Ok(())
}

#[test]
fn delete_resource_reports_a_plan_for_a_changed_resource_as_a_conflict()
-> Result<(), Box<dyn Error>> {
    let (library, _home, resource, _target, coordinator) = setup_installed_cursor_resource()?;
    let plan_result = coordinator.execute(LibraryCommand::PrepareResourceDeletion {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        precondition: current_precondition(&coordinator, &resource.id)?,
    })?;
    let CommandResult::ResourceDeletionPlan { plan, .. } = plan_result else {
        return Err("deletion precondition plan did not complete".into());
    };
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                invocation_policy: resource.invocation_policy,
                id: resource.id.clone(),
                name: resource.name.clone(),
                description: resource.description.clone(),
                content: "# Changed after the deletion plan\n".into(),
                tags: resource.tags.clone(),
            },
            precondition: current_precondition(&coordinator, &resource.id)?,
        },
    })?;

    let result = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    });

    assert!(
        matches!(
            &result,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::StaleResource(conflict),
                ..
            }) if conflict.message == "The Resource changed since it was reviewed; refresh and try again"
        ),
        "{result:?}"
    );
    assert_eq!(load_test_snapshot(library.path())?.resources.len(), 1);
    Ok(())
}

/// A Project source is removed only where delivery would reach it: once its harness folder
/// links out of the Project, deleting the Resource leaves the files it now leads to alone.
#[cfg(unix)]
#[test]
fn deleting_a_project_source_never_follows_a_link_out_of_the_project() -> Result<(), Box<dyn Error>>
{
    let library = tempdir()?;
    let home = tempdir()?;
    let root = tempdir()?;
    let project = root.path().join("project");
    let native_skill = project.join(".cursor/skills/delete-me");
    fs::create_dir_all(&native_skill)?;
    fs::write(
        native_skill.join("SKILL.md"),
        "---\nname: delete-me\ndescription: Delete me\n---\n\n# Delete me\n",
    )?;
    let project = project.canonicalize()?;
    ResourceAuthoring::default()
        .create_resource(library.path(), skill_input("Own skill", "# Own skill\n"))?;
    let environment = HarnessEnvironment::for_home(home.path());
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone()),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AddProject {
            input: domain::inputs::AddProjectInput {
                name: "project".into(),
                path: project.display().to_string(),
            },
        },
    })?;
    let projects = load_test_snapshot(library.path())?.projects;
    let discovery = discover_native_resources(&environment, &projects)?;
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discovery.candidates.into_boxed_slice(),
        },
    })?;
    let resource = load_test_snapshot(library.path())?
        .resources
        .into_iter()
        .find(|resource| resource.slug.as_str() == "delete-me")
        .ok_or("adopted resource missing")?;

    let outside = root.path().join("outside");
    fs::rename(project.join(".cursor"), &outside)?;
    std::os::unix::fs::symlink(&outside, project.join(".cursor"))?;
    let plan_result = coordinator.execute(LibraryCommand::PrepareResourceDeletion {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        precondition: current_precondition(&coordinator, &resource.id)?,
    })?;
    let CommandResult::ResourceDeletionPlan { plan, .. } = plan_result else {
        return Err("deletion plan did not complete".into());
    };
    let project_id = domain::identifiers::ProjectId::try_new(projects[0].id.clone())?;
    assert!(
        !plan.artifacts.is_empty()
            && plan.artifacts.iter().all(|artifact| {
                artifact.state == engine::insights::deletion::DeletionArtifactState::Blocked
                    && artifact.reason
                        == Some(engine::insights::deletion::DeletionBlock::EscapesProject)
                    && artifact.project_ids == [project_id.clone()]
            }),
        "{:?}",
        plan.artifacts
    );
    let _ = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    });
    assert!(outside.join("skills/delete-me/SKILL.md").is_file());
    Ok(())
}

/// An adopted shared `~/.agents/skills` folder that holds Codex's `agents/openai.yaml` beside
/// `SKILL.md` is Kitling's to delete: the yaml is what Kitling itself renders for Codex from
/// the skill's invocation policy, not the person's edit.
#[test]
fn delete_resource_removes_an_adopted_shared_skill_with_codex_openai_yaml()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(home.path().join(".pi"))?;
    let skill_md = "---\nname: domain-model\ndescription: \"Use for domain modeling.\"\nuser-invocable: false\ndisable-model-invocation: true\n---\n\n# Domain Modeling\n";
    let cursor_skill = home.path().join(".cursor/skills/domain-model");
    fs::create_dir_all(&cursor_skill)?;
    fs::write(cursor_skill.join("SKILL.md"), skill_md)?;
    let opencode_skill = home.path().join(".config/opencode/skills/domain-model");
    fs::create_dir_all(&opencode_skill)?;
    fs::write(
        opencode_skill.join("SKILL.md"),
        skill_md.replacen(
            "disable-model-invocation: true\n",
            "disable-model-invocation: true\nautoinvoke: false\n",
            1,
        ),
    )?;
    let native_skill = home.path().join(".agents/skills/domain-model");
    fs::create_dir_all(native_skill.join("agents"))?;
    fs::write(native_skill.join("SKILL.md"), skill_md)?;
    fs::write(
        native_skill.join("agents/openai.yaml"),
        "policy:\n  allow_implicit_invocation: false\n",
    )?;
    let environment = HarnessEnvironment::for_home(home.path());
    let discovery = discover_native_resources(&environment, &[])?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discovery.candidates.into_boxed_slice(),
        },
    })?;
    let resource = load_test_snapshot(library.path())?
        .resources
        .into_iter()
        .find(|resource| resource.name == "domain-model")
        .ok_or("adopted resource missing")?;

    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            precondition: current_precondition(&coordinator, &resource.id)?,
        })?
    else {
        return Err("deletion plan did not complete".into());
    };
    assert!(
        plan.artifacts
            .iter()
            .all(|artifact| artifact.state
                == engine::insights::deletion::DeletionArtifactState::Clean),
        "{:#?}",
        plan.artifacts
    );
    assert!(plan.is_executable());

    // The person's own setting in a harness-only file keeps that copy theirs.
    let edited = cursor_skill.join("agents/openai.yaml");
    fs::create_dir_all(cursor_skill.join("agents"))?;
    fs::write(
        &edited,
        "policy:\n  allow_implicit_invocation: false\ndependencies:\n  tools: []\n",
    )?;
    let CommandResult::ResourceDeletionPlan { plan: blocked, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            precondition: current_precondition(&coordinator, &resource.id)?,
        })?
    else {
        return Err("deletion plan did not complete".into());
    };
    assert!(!blocked.is_executable(), "{:#?}", blocked.artifacts);
    fs::remove_dir_all(cursor_skill.join("agents"))?;

    let deleted = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResource {
            plan: Box::new(plan),
        },
    })?;
    assert!(matches!(
        deleted,
        CommandResult::Mutation {
            outcome: MutationOutcome::ResourceDeleted {
                native_artifact_count: 3,
                ..
            },
            ..
        }
    ));
    assert!(!native_skill.exists());
    assert!(!cursor_skill.exists());
    assert!(!opencode_skill.exists());
    Ok(())
}

/// Each way a harness copy can stop a deletion carries its own reason, and a copy outside every
/// Project names none.
#[cfg(unix)]
#[test]
fn a_copy_that_stops_a_deletion_says_why() -> Result<(), Box<dyn Error>> {
    type Layout = fn(&Path) -> Result<(PathBuf, PathBuf, Vec<PathBuf>), Box<dyn Error>>;
    use engine::insights::deletion::{DeletionArtifactState, DeletionBlock};
    let library = tempdir()?;
    let resource = ResourceAuthoring::default()
        .create_resource(library.path(), skill_input("Own skill", "# Own skill\n"))?;
    let cases: [(&str, Layout, DeletionArtifactState, DeletionBlock); 4] = [
        (
            "outside every allowed folder",
            |home| {
                let copy = home.join("skills/own-skill");
                fs::create_dir_all(&copy)?;
                fs::write(copy.join("SKILL.md"), "# Own skill\n")?;
                Ok((copy.clone(), copy, vec![home.join("elsewhere")]))
            },
            DeletionArtifactState::Blocked,
            DeletionBlock::OutsideAllowedRoots,
        ),
        (
            "reached through a link outside its folder",
            |home| {
                let copy = home.join("real/own-skill");
                fs::create_dir_all(&copy)?;
                fs::write(copy.join("SKILL.md"), "# Own skill\n")?;
                fs::create_dir_all(home.join("links"))?;
                let link = home.join("links/own-skill");
                std::os::unix::fs::symlink(&copy, &link)?;
                Ok((link, copy, vec![home.join("real")]))
            },
            DeletionArtifactState::Blocked,
            DeletionBlock::BadLink,
        ),
        (
            "holding a link",
            |home| {
                let copy = home.join("skills/own-skill");
                fs::create_dir_all(&copy)?;
                fs::write(copy.join("SKILL.md"), "# Own skill\n")?;
                std::os::unix::fs::symlink(copy.join("SKILL.md"), copy.join("extra.md"))?;
                Ok((copy.clone(), copy, vec![home.join("skills")]))
            },
            DeletionArtifactState::Blocked,
            DeletionBlock::CantInspect,
        ),
        (
            "changed in the harness",
            |home| {
                let copy = home.join("skills/own-skill");
                fs::create_dir_all(&copy)?;
                fs::write(copy.join("SKILL.md"), "# Theirs\n")?;
                Ok((copy.clone(), copy, vec![home.join("skills")]))
            },
            DeletionArtifactState::Modified,
            DeletionBlock::ChangedInHarness,
        ),
    ];
    for (case, layout, state, reason) in cases {
        let home = tempdir()?;
        let home = home.path().canonicalize()?;
        let (logical, real, allowed_roots) = layout(&home)?;
        let mut source = source_ref("source", HarnessId::Cursor, &logical.to_string_lossy());
        source.real_path = real.to_string_lossy().into_owned();
        let view = crate::deletion::source_deletion_view(
            &[],
            None,
            &resource,
            &source,
            &allowed_roots,
            &[],
            &HarnessEnvironment::for_home(&home),
        );
        assert_eq!((view.state, view.reason), (state, Some(reason)), "{case}");
    }
    Ok(())
}

/// A copy a harness changed is Modified with its reason; a user copy belongs to no Project.
#[test]
fn a_plan_names_a_changed_copy_and_no_project_for_a_user_copy() -> Result<(), Box<dyn Error>> {
    let (library, _home, resource, _target, coordinator) = setup_installed_cursor_resource()?;
    let installed = load_test_snapshot(library.path())?
        .installation_receipts
        .into_iter()
        .next()
        .ok_or("installation receipt missing")?;
    let native_file = installed
        .files
        .first()
        .ok_or("installation file missing")?
        .absolute_path
        .clone();
    fs::write(&native_file, "modified outside Kitling")?;
    let plan_result = coordinator.execute(LibraryCommand::PrepareResourceDeletion {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        precondition: current_precondition(&coordinator, &resource.id)?,
    })?;
    let CommandResult::ResourceDeletionPlan { plan, .. } = plan_result else {
        return Err("deletion plan did not complete".into());
    };
    let reviews = plan
        .artifacts
        .iter()
        .map(|artifact| {
            (
                artifact.state,
                artifact.reason,
                artifact.project_ids.clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        reviews,
        [(
            engine::insights::deletion::DeletionArtifactState::Modified,
            Some(engine::insights::deletion::DeletionBlock::ChangedInHarness),
            Vec::new()
        )]
    );
    Ok(())
}

/// A deletion plan asked for with a precondition taken before the Resource changed (a Usage row
/// read earlier) is stale, the kind the caller refreshes for, never a storage failure.
#[test]
fn a_deletion_plan_for_a_changed_resource_is_stale() -> Result<(), Box<dyn Error>> {
    let (_library, _home, resource, _target, coordinator) = setup_installed_cursor_resource()?;
    let seen = current_precondition(&coordinator, &resource.id)?;
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                invocation_policy: resource.invocation_policy,
                id: resource.id.clone(),
                name: resource.name.clone(),
                description: resource.description.clone(),
                content: "# Changed after Usage read it\n".into(),
                tags: resource.tags.clone(),
            },
            precondition: seen.clone(),
        },
    })?;

    let result = engine::errors::command_value(
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: storage::test_support::test_id::<ResourceId>(resource.id.clone()),
            precondition: seen,
        }),
        |result| match result {
            CommandResult::ResourceDeletionPlan { plan, .. } => Some(plan),
            _ => None,
        },
    );

    assert!(
        matches!(result, Err(engine::errors::RequestError::Stale { .. })),
        "{result:?}"
    );
    Ok(())
}

/// A Library folder, its harness home, its coordinator, and each adopted Resource with its
/// native folder, by name.
type AdoptedSkills = (
    tempfile::TempDir,
    tempfile::TempDir,
    LibraryCoordinator<SqliteLibraryBackend>,
    Vec<(domain::resource::Resource, std::path::PathBuf)>,
);

/// A Library adopted from `count` skills in Cursor's folder.
fn adopted_skills(count: usize) -> Result<AdoptedSkills, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    for index in 0..count {
        let name = format!("run-skill-{index}");
        let folder = home.path().join(".cursor/skills").join(&name);
        fs::create_dir_all(&folder)?;
        fs::write(
            folder.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Deletion run\n---\n\n# {name}\n"),
        )?;
    }
    let environment = HarnessEnvironment::for_home(home.path());
    let discovery = discover_native_resources(&environment, &[])?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discovery.candidates.into_boxed_slice(),
        },
    })?;
    let mut resources = load_test_snapshot(library.path())?
        .resources
        .into_iter()
        .map(|resource| {
            let folder = home.path().join(".cursor/skills").join(&resource.name);
            (resource, folder)
        })
        .collect::<Vec<_>>();
    resources.sort_by(|(left, _), (right, _)| left.name.cmp(&right.name));
    assert_eq!(resources.len(), count);
    Ok((library, home, coordinator, resources))
}

fn deletion_plan(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource: &domain::resource::Resource,
) -> Result<engine::insights::deletion::ResourceDeletionPlan, Box<dyn Error>> {
    let resource_id = storage::test_support::test_id::<ResourceId>(resource.id.clone());
    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            precondition: current_precondition(coordinator, &resource_id)?,
            resource_id,
        })?
    else {
        return Err("deletion plan did not complete".into());
    };
    assert!(plan.is_executable(), "{:?}", plan.artifacts);
    Ok(plan)
}

/// The `delete-resource` operations the ledger holds, by state.
fn deletion_records(
    library: &std::path::Path,
) -> Result<Vec<storage::library_store::OperationRecord>, Box<dyn Error>> {
    Ok(LibraryStore::open(library)?
        .operations(None)?
        .into_iter()
        .filter(|record| record.kind == "delete-resource")
        .collect())
}

/// A deletion run deletes every Resource with its native copy, and each one is recorded as its
/// own completed deletion, as a lone Delete records it.
#[test]
fn a_deletion_run_deletes_each_resource_as_its_own_operation() -> Result<(), Box<dyn Error>> {
    let (library, _home, coordinator, resources) = adopted_skills(3)?;
    let plans = resources
        .iter()
        .map(|(resource, _)| deletion_plan(&coordinator, resource))
        .collect::<Result<Vec<_>, _>>()?;

    let result = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResources { plans },
    })?;

    let CommandResult::Mutation {
        outcome: MutationOutcome::ResourcesDeleted { deleted, stopped },
        ..
    } = result
    else {
        return Err(format!("the run did not complete: {result:?}").into());
    };
    assert_eq!(
        deleted
            .iter()
            .map(|deleted| (deleted.resource_id.as_str(), deleted.native_artifact_count))
            .collect::<Vec<_>>(),
        resources
            .iter()
            .map(|(resource, _)| (resource.id.as_str(), 1))
            .collect::<Vec<_>>()
    );
    assert_eq!(stopped, None);
    assert!(resources.iter().all(|(_, folder)| !folder.exists()));
    assert_eq!(load_test_snapshot(library.path())?.resources, []);
    let records = deletion_records(library.path())?;
    assert_eq!(records.len(), 3);
    assert!(
        records
            .iter()
            .all(|record| record.state == OperationLedgerState::Complete),
        "{records:?}"
    );
    Ok(())
}

/// A run stops at the first Resource that can't go (here it changed after its plan was read):
/// the ones before it are deleted, it and the ones after it stay, untouched.
#[test]
fn a_deletion_run_stops_at_the_first_resource_that_cannot_go() -> Result<(), Box<dyn Error>> {
    let (library, _home, coordinator, resources) = adopted_skills(3)?;
    let plans = resources
        .iter()
        .map(|(resource, _)| deletion_plan(&coordinator, resource))
        .collect::<Result<Vec<_>, _>>()?;
    let (changed, _) = &resources[1];
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                invocation_policy: changed.invocation_policy,
                id: changed.id.clone(),
                name: changed.name.clone(),
                description: changed.description.clone(),
                content: "# Changed after its plan was read\n".into(),
                tags: changed.tags.clone(),
            },
            precondition: plans[1].precondition.clone(),
        },
    })?;

    let result = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResources { plans },
    })?;

    let CommandResult::Mutation {
        outcome: MutationOutcome::ResourcesDeleted { deleted, stopped },
        ..
    } = result
    else {
        return Err(format!("the run did not complete: {result:?}").into());
    };
    assert_eq!(
        deleted
            .iter()
            .map(|deleted| deleted.resource_id.as_str())
            .collect::<Vec<_>>(),
        [resources[0].0.id.as_str()]
    );
    assert_eq!(
        stopped.map(|stopped| stopped.resource_id),
        Some(changed.id.clone())
    );
    assert!(!resources[0].1.exists());
    assert!(resources[1].1.exists() && resources[2].1.exists());
    let left = load_test_snapshot(library.path())?
        .resources
        .into_iter()
        .map(|resource| resource.id.clone())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(
        left,
        [resources[1].0.id.clone(), resources[2].0.id.clone()].into()
    );
    let mut states = deletion_records(library.path())?
        .into_iter()
        .map(|record| record.state)
        .collect::<Vec<_>>();
    states.sort_by_key(|state| state.wire_name());
    assert_eq!(
        states,
        [OperationLedgerState::Complete, OperationLedgerState::Failed]
    );
    Ok(())
}

/// A run whose first Resource can't go deletes nothing and answers as a lone Delete would.
#[test]
fn a_deletion_run_that_deletes_nothing_fails_as_one_deletion() -> Result<(), Box<dyn Error>> {
    let (library, _home, coordinator, resources) = adopted_skills(2)?;
    let mut plans = resources
        .iter()
        .map(|(resource, _)| deletion_plan(&coordinator, resource))
        .collect::<Result<Vec<_>, _>>()?;
    // Older than any plan Delete may use.
    plans[0].created_at_ms -=
        i64::try_from(engine::insights::deletion::DEFAULT_DELETION_PLAN_MAX_AGE_MS)? + 1;

    let result = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::DeleteResources { plans },
    });

    assert!(result.is_err(), "{result:?}");
    assert!(resources.iter().all(|(_, folder)| folder.exists()));
    assert_eq!(load_test_snapshot(library.path())?.resources.len(), 2);
    Ok(())
}
