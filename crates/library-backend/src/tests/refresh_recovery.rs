//! Refresh read models and recovery attention across backends.

use super::*;

#[test]
fn refresh_maps_current_schema_to_a_compact_read_model() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    fs::create_dir_all(root.path().join("home/.cursor"))?;
    fs::write(
        root.path().join("state.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION,
            "resources": [],
            "projects": [],
            "targets": [],
            "installations": [],
            "history": [],
            "harnesses": []
        }))?,
    )?;
    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        root.path().to_path_buf(),
        installed_home_environment(root.path().join("home")),
    ));
    let generation = coordinator.request_refresh()?;
    let result = coordinator.execute(LibraryCommand::Refresh { generation })?;
    let CommandResult::Completed { read_model, .. } = result else {
        return Err("sqlite-library refresh did not complete".into());
    };
    assert_eq!(read_model.resource_count, 0);
    assert_eq!(read_model.attention_count, 0);
    assert_eq!(read_model.installed_target_count, 0);
    assert_eq!(read_model.harnesses.len(), HarnessId::BUILT_IN.len());
    assert!(read_model.harnesses.iter().all(|harness| {
        harness.harness == HarnessId::Cursor
            || matches!(
                harness.runtime_version,
                engine::read_models::HarnessVersionSummary::NotProbed
            )
    }));
    assert!(
        read_model
            .harnesses
            .iter()
            .find(|harness| harness.harness == HarnessId::Cursor)
            .is_some_and(|harness| harness.detected)
    );
    Ok(())
}

#[test]
fn refresh_uses_indexed_metadata_without_hydrating_canonical_bundles() -> Result<(), Box<dyn Error>>
{
    let root = tempdir()?;
    ResourceAuthoring::default().create_resource(
        root.path(),
        skill_input("Indexed refresh resource", "# Indexed"),
    )?;
    fs::remove_dir_all(root.path().join("resources"))?;

    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        root.path().to_path_buf(),
        installed_home_environment(root.path().join("home")),
    ));
    let generation = coordinator.request_refresh()?;
    let result = coordinator.execute(LibraryCommand::Refresh { generation })?;
    let CommandResult::Completed { read_model, .. } = result else {
        return Err("sqlite-library metadata refresh did not complete".into());
    };
    assert_eq!(read_model.resource_count, 1);
    assert_eq!(read_model.attention_count, 0);
    assert_eq!(read_model.installed_target_count, 0);
    assert!(root.path().join("workspace.db").exists());
    Ok(())
}

#[test]
fn an_injected_commit_phase_failure_is_reported_and_closed_by_the_next_refresh()
-> Result<(), Box<dyn Error>> {
    for (failure_point, expected_state) in [
        (FailurePoint::Applying, OperationLedgerState::Failed),
        (
            FailurePoint::TargetWritten,
            OperationLedgerState::RecoveryRequired,
        ),
        (
            FailurePoint::ReceiptRecorded,
            OperationLedgerState::RecoveryRequired,
        ),
    ] {
        let root = tempdir()?;
        fs::write(
            root.path().join("state.json"),
            serde_json::to_vec(&json!({
                "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION,
                "resources": [],
                "projects": [],
                "targets": [],
                "installations": [],
                "history": [],
                "harnesses": []
            }))?,
        )?;
        let backend = SqliteLibraryBackend::new(
            root.path().to_path_buf(),
            installed_home_environment(root.path().join("home")),
        );
        backend.inject_failure(failure_point);
        let coordinator = test_coordinator(backend);
        let result = coordinator.mutate(LibraryMutation::CreateResource {
            input: skill_input("Injected failure resource", "# Failure"),
            project_id: None,
            idempotency_key: None,
        });
        if expected_state == OperationLedgerState::RecoveryRequired {
            assert!(matches!(
                result,
                Err(CoordinatorError::Backend {
                    source: SqliteLibraryBackendError::RecoveryRequired { .. },
                    ..
                })
            ));
        } else {
            assert!(matches!(result, Err(CoordinatorError::Backend { .. })));
        }

        let store = LibraryStore::open(root.path())?;
        let operations = store.operations(None)?;
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0].state, expected_state);
        drop(store);
        let read_model = coordinator.read_model()?;
        assert_eq!(read_model.resource_count, 0);
        assert_eq!(read_model.active_operation_count, 0);

        if expected_state == OperationLedgerState::RecoveryRequired {
            let generation = coordinator.request_refresh()?;
            let CommandResult::Completed { read_model, .. } =
                coordinator.execute(LibraryCommand::Refresh { generation })?
            else {
                return Err("recovery refresh did not complete".into());
            };
            // Creating a Resource changes only the Library, so there is nothing to review.
            assert_eq!(read_model.attention_count, 0);
            assert!(read_model.recovery_operations.is_empty());
            assert_eq!(
                LibraryStore::open(root.path())?
                    .operation(operations[0].operation_id.as_str())?
                    .ok_or("the row stays in the ledger")?
                    .state,
                OperationLedgerState::Failed
            );
        }
    }
    Ok(())
}

#[test]
fn opening_another_backend_never_recovers_an_admitted_live_operation() -> Result<(), Box<dyn Error>>
{
    let root = tempdir()?;
    let environment = installed_home_environment(root.path().join("home"));
    let live = SqliteLibraryBackend::new(root.path(), environment.clone());
    let admission = live.admit_operation(
        "live-mutation",
        "update-resource",
        1,
        "{}",
        &engine::operation::Actor::app(),
    )?;

    let other = SqliteLibraryBackend::new(root.path(), environment.clone());
    other.with_index_store(|store| store.read_model(&AwaitedDelivery::Nothing, None))?;
    let state = |backend: &SqliteLibraryBackend| {
        backend
            .with_index_store(|store| store.operation("live-mutation"))
            .map(|record| record.map(|record| record.state))
    };
    assert_eq!(state(&other)?, Some(OperationLedgerState::Applying));

    drop(admission);
    let after_exit = SqliteLibraryBackend::new(root.path(), environment);
    assert_eq!(
        state(&after_exit)?,
        Some(OperationLedgerState::RecoveryRequired)
    );
    Ok(())
}

#[test]
fn refresh_does_not_recover_a_live_operation_in_another_backend_clone() -> Result<(), Box<dyn Error>>
{
    let root = tempdir()?;
    let backend = SqliteLibraryBackend::new(
        root.path(),
        installed_home_environment(root.path().join("home")),
    );
    backend.with_index_store(|store| {
        store.begin_operation("live-adoption", "adopt-native-resources", 1, "{}")?;
        store.update_operation("live-adoption", OperationLedgerState::Applying, None)
    })?;
    let coordinator = test_coordinator(backend.fork_execution_lane());
    for _ in 0..2 {
        let result = coordinator.execute(LibraryCommand::Refresh {
            generation: coordinator.request_refresh()?,
        })?;
        let CommandResult::Completed { read_model, .. } = result else {
            return Err("refresh did not complete".into());
        };
        assert_eq!(
            read_model.recovery_operations,
            [] as [engine::recovery::RecoveryOperationSummary; 0]
        );
    }
    backend.with_index_store(|store| {
        store.update_operation("live-adoption", OperationLedgerState::TargetWritten, None)?;
        store.update_operation("live-adoption", OperationLedgerState::ReceiptRecorded, None)?;
        store.update_operation("live-adoption", OperationLedgerState::Complete, None)
    })?;
    Ok(())
}

#[test]
fn refresh_projects_recovery_attention_and_repeated_startup_is_stable() -> Result<(), Box<dyn Error>>
{
    let root = tempdir()?;
    fs::write(
        root.path().join("state.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION,
            "resources": [],
            "projects": [],
            "targets": [],
            "installations": [],
            "history": [],
            "harnesses": []
        }))?,
    )?;
    let store = LibraryStore::open(root.path())?;
    store.begin_operation("interrupted", "install", 1, "{}")?;
    store.update_operation("interrupted", OperationLedgerState::Applying, None)?;
    drop(store);

    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        root.path().to_path_buf(),
        installed_home_environment(root.path().join("home")),
    ));

    let refresh = |coordinator: &LibraryCoordinator<SqliteLibraryBackend>, generation| {
        coordinator.execute(LibraryCommand::Refresh { generation })
    };
    let generation = coordinator.request_refresh()?;
    let CommandResult::Completed { read_model, .. } = refresh(&coordinator, generation)? else {
        return Err("recovery refresh did not complete".into());
    };
    assert_eq!(read_model.attention_count, 1);

    let generation = coordinator.request_refresh()?;
    let CommandResult::Completed { read_model, .. } = refresh(&coordinator, generation)? else {
        return Err("repeated recovery refresh did not complete".into());
    };
    assert_eq!(read_model.attention_count, 1);

    let store = LibraryStore::open(root.path())?;
    store.resolve_recovery(
        "interrupted",
        OperationLedgerState::Failed,
        Some("target inspection requires user review"),
    )?;
    drop(store);

    let generation = coordinator.request_refresh()?;
    let CommandResult::Completed { read_model, .. } = refresh(&coordinator, generation)? else {
        return Err("resolved recovery refresh did not complete".into());
    };
    assert_eq!(read_model.attention_count, 0);
    Ok(())
}

/// Writes one interrupted ledger row awaiting review, as a writer or the v20 migration left it.
fn interrupted_row(
    root: &Path,
    operation_id: &str,
    kind: &str,
    details: &str,
) -> Result<(), Box<dyn Error>> {
    drop(LibraryStore::open(root)?);
    rusqlite::Connection::open(LibraryStore::database_path(root))?.execute(
        "INSERT INTO operations
             (operation_id, kind, generation, state, details_json, error, created_at_ms,
              updated_at_ms)
         VALUES (?1, ?2, 1, 'recovery-required', ?3, 'interrupted',
                 1793491200000, 1793491200000)",
        rusqlite::params![operation_id, kind, details],
    )?;
    Ok(())
}

#[test]
fn a_refresh_closes_interrupted_library_changes_and_leaves_harness_changes_for_review()
-> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let resource = ResourceAuthoring::default()
        .create_resource(root.path(), skill_input("Release notes", "# Notes\n"))?;
    let link = json!({ "mutation": "remove-link", "resourceId": resource.id }).to_string();
    for (operation_id, kind, details) in [
        ("tag", "tag-resources", r#"{"mutation":"rename-tag"}"#),
        ("prompt", "update-prompt", r#"{"mutation":"update-prompt"}"#),
        ("off", "turn-off", r#"{"mutation":"turn-off"}"#),
        ("unreadable", "create-resource", "not JSON"),
        ("trash", "turn-off", r#"{"mutation":"trash-off-copies"}"#),
        (
            "project",
            "remove-project",
            r#"{"mutation":"remove-project"}"#,
        ),
        ("link", "include-target", link.as_str()),
        ("newer", "made-by-a-newer-kitling", "{}"),
    ] {
        interrupted_row(root.path(), operation_id, kind, details)?;
    }
    let coordinator = test_coordinator(recovery_backend(root.path()));

    let CommandResult::Completed { read_model, .. } =
        coordinator.execute(LibraryCommand::Refresh {
            generation: coordinator.request_refresh()?,
        })?
    else {
        return Err("refresh did not complete".into());
    };

    let mut waiting = read_model
        .recovery_operations
        .iter()
        .map(|operation| operation.operation_id.as_str())
        .collect::<Vec<_>>();
    waiting.sort_unstable();
    assert_eq!(waiting, ["link", "newer", "project", "trash"]);
    assert_eq!(read_model.attention_count, 4);

    let CommandResult::RecoveryInspection { inspection, .. } =
        coordinator.execute(LibraryCommand::InspectRecovery {
            generation: coordinator.current_generation()?,
            operation_id: "link".into(),
        })?
    else {
        return Err("inspection did not complete".into());
    };
    assert_eq!(inspection.resource_name.as_deref(), Some("Release notes"));
    assert_eq!(inspection.recommendation, RecoveryRecommendation::Review);
    for operation_id in waiting {
        coordinator.mutate(LibraryMutation::ResolveRecovery {
            operation_id: operation_id.to_owned(),
            resolution: RecoveryResolution::Failed,
            reason: "reviewed".into(),
        })?;
    }
    let CommandResult::Completed { read_model, .. } =
        coordinator.execute(LibraryCommand::Refresh {
            generation: coordinator.request_refresh()?,
        })?
    else {
        return Err("refresh did not complete".into());
    };
    assert_eq!(read_model.attention_count, 0);
    Ok(())
}

/// However many wait for the person, an older one with nothing to decide still closes.
#[test]
fn operations_waiting_for_review_do_not_hide_an_older_one_that_can_close()
-> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    for index in 0..40 {
        interrupted_row(
            root.path(),
            &format!("review-{index}"),
            "made-by-a-newer-kitling",
            "{}",
        )?;
    }
    interrupted_row(
        root.path(),
        "older",
        "tag-resources",
        r#"{"mutation":"rename-tag"}"#,
    )?;
    rusqlite::Connection::open(LibraryStore::database_path(root.path()))?.execute(
        "UPDATE operations SET created_at_ms = 1, updated_at_ms = 1 WHERE operation_id = 'older'",
        [],
    )?;
    let coordinator = test_coordinator(recovery_backend(root.path()));
    let CommandResult::Completed { read_model, .. } =
        coordinator.execute(LibraryCommand::Refresh {
            generation: coordinator.request_refresh()?,
        })?
    else {
        return Err("refresh did not complete".into());
    };
    assert_eq!(read_model.attention_count, 40);
    Ok(())
}

fn recovery_backend(root: &Path) -> SqliteLibraryBackend {
    SqliteLibraryBackend::new(root, installed_home_environment(root.join("home")))
}

#[test]
fn an_interrupted_harness_instruction_create_can_be_resolved() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    interrupted_row(
        root.path(),
        "instruction",
        "create-resource",
        r#"{"mutation":"create-harness-instruction","harness":"codex"}"#,
    )?;
    let backend = recovery_backend(root.path());
    let record = LibraryStore::open(root.path())?
        .operation("instruction")?
        .ok_or("row missing")?;
    assert_eq!(
        backend.inspect_operation(&record)?.recommendation,
        RecoveryRecommendation::Review
    );
    backend.resolve_recovery("instruction", RecoveryResolution::Failed, "not created")?;
    Ok(())
}

#[test]
fn a_resource_missing_its_files_does_not_fail_the_resource_page() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let plugin = home
        .path()
        .join(".claude/plugins/cache/acme/acme-tools/1.0.0");
    fs::create_dir_all(plugin.join("skills/release-notes"))?;
    fs::write(
        plugin.join("skills/release-notes/SKILL.md"),
        skill_md("release-notes", "Notes", "Notes"),
    )?;
    fs::write(
        home.path().join(".claude/plugins/installed_plugins.json"),
        serde_json::to_vec(&json!({
            "version": 2,
            "plugins": {
                "acme-tools@acme": [{ "scope": "user", "installPath": plugin }]
            }
        }))?,
    )?;
    fs::write(
        home.path().join(".claude/settings.json"),
        r#"{"enabledPlugins": {"acme-tools@acme": true}}"#,
    )?;
    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        library.path().to_path_buf(),
        installed_home_environment(home.path()),
    ));
    for name in ["Intact skill", "Emptied skill"] {
        coordinator.mutate(LibraryMutation::CreateResource {
            input: skill_input(name, "# Body\n"),
            project_id: None,
            idempotency_key: None,
        })?;
    }
    let emptied = load_test_snapshot(library.path())?
        .resources
        .into_iter()
        .find(|resource| resource.name == "Emptied skill")
        .ok_or("emptied skill missing")?;
    fs::remove_file(
        library
            .path()
            .join("resources")
            .join(emptied.id.as_str())
            .join("canonical/SKILL.md"),
    )?;
    coordinator.execute(LibraryCommand::ObservePlugins {
        generation: coordinator.current_generation()?,
    })?;

    let page = coordinator.execute(LibraryCommand::ReadResourcePage {
        generation: coordinator.current_generation()?,
        request: ResourcePageRequest::new(0, 10, "", None),
    })?;

    let CommandResult::Page { page, .. } = page else {
        return Err("resource page did not complete".into());
    };
    assert_eq!(page.total_count, 2);
    Ok(())
}
