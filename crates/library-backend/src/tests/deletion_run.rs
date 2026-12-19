//! A Delete run of several Resources.

use super::*;
use engine::insights::deletion::ResourceDeletionPlan;
use engine::mutations::{DeletedResource, DeletionSkip, SkippedDeletion, StoppedDeletion};
use std::path::{Path, PathBuf};

type AdoptedSkills = (
    tempfile::TempDir,
    tempfile::TempDir,
    LibraryCoordinator<SqliteLibraryBackend>,
    Vec<(domain::resource::Resource, PathBuf)>,
);

type RunOutcome = (
    Vec<DeletedResource>,
    Vec<SkippedDeletion>,
    Option<StoppedDeletion>,
);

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
    let environment = installed_home_environment(home.path());
    let discovery = discover_native_resources(&environment, &[])?;
    let coordinator = test_coordinator(SqliteLibraryBackend::new(library.path(), environment));
    coordinator.mutate(LibraryMutation::AdoptNativeResources {
        candidates: discovery.candidates.into_boxed_slice(),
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

fn plans_of(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resources: &[(domain::resource::Resource, PathBuf)],
) -> Result<Vec<ResourceDeletionPlan>, Box<dyn Error>> {
    resources
        .iter()
        .map(|(resource, _)| {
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
        })
        .collect()
}

fn run_deletion(
    library: &Path,
    home: &Path,
    plans: Vec<ResourceDeletionPlan>,
    arm: impl FnOnce(&SqliteLibraryBackend),
) -> Result<CommandResult, Box<dyn Error>> {
    let backend = SqliteLibraryBackend::new(library, installed_home_environment(home));
    arm(&backend);
    let coordinator = test_coordinator(backend);
    Ok(coordinator.mutate(LibraryMutation::DeleteResources { plans })?)
}

fn completed_run(
    result: Result<CommandResult, Box<dyn Error>>,
) -> Result<RunOutcome, Box<dyn Error>> {
    match result? {
        CommandResult::Mutation {
            outcome:
                MutationOutcome::ResourcesDeleted {
                    deleted,
                    skipped,
                    stopped,
                },
            ..
        } => Ok((deleted, skipped, stopped)),
        other => Err(format!("the run did not complete: {other:?}").into()),
    }
}

fn crash_run(
    library: &Path,
    home: &Path,
    plans: Vec<ResourceDeletionPlan>,
    arm: impl FnOnce(&SqliteLibraryBackend),
) {
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_deletion(library, home, plans, arm)
    }));
    let crashed = crashed.map_err(|payload| payload.downcast::<String>().map(|message| *message));
    assert!(
        matches!(&crashed, Err(Ok(message)) if message.starts_with("simulated crash at ")),
        "the run did not crash: {crashed:?}"
    );
}

fn deletion_records(
    library: &Path,
) -> Result<Vec<storage::library_store::OperationRecord>, Box<dyn Error>> {
    Ok(LibraryStore::open(library)?
        .operations(None)?
        .into_iter()
        .filter(|record| record.kind == "delete-resource")
        .collect())
}

fn recovery_by_resource(
    library: &Path,
    home: &Path,
) -> Result<
    std::collections::BTreeMap<String, (OperationLedgerState, RecoveryRecommendation)>,
    Box<dyn Error>,
> {
    let reopened = SqliteLibraryBackend::new(library, installed_home_environment(home));
    deletion_records(library)?
        .into_iter()
        .map(|record| {
            let details: serde_json::Value = serde_json::from_str(&record.details_json)?;
            let resource_id = details["resourceId"]
                .as_str()
                .ok_or("a deletion record names no Resource")?
                .to_owned();
            let recommendation = reopened.inspect_operation(&record)?.recommendation;
            Ok((resource_id, (record.state, recommendation)))
        })
        .collect()
}

fn quarantines(folder: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let name = folder
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("a copy without a name")?;
    let prefix = format!(".{name}.kitling-");
    let parent = folder.parent().ok_or("a copy without a folder")?;
    Ok(fs::read_dir(parent)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect())
}

/// Changes the copy once the run's folders are flushed, before the second checks.
fn change_in_quarantine(backend: &SqliteLibraryBackend, folder: PathBuf) {
    backend.on_copy_sync(CopySyncHookPoint::RunFlushed, move || {
        let quarantined = quarantines(&folder)
            .ok()
            .and_then(|found| found.into_iter().next())
            .unwrap_or_else(|| panic!("{} was not quarantined", folder.display()));
        let skill = quarantined.join("SKILL.md");
        let content = fs::read_to_string(&skill).unwrap_or_else(|error| panic!("{error}"));
        fs::write(
            &skill,
            format!("{content}\nEdited while it was being deleted.\n"),
        )
        .unwrap_or_else(|error| panic!("{error}"));
    });
}

fn library_resources(library: &Path) -> Result<std::collections::BTreeSet<String>, Box<dyn Error>> {
    Ok(load_test_snapshot(library)?
        .resources
        .into_iter()
        .map(|resource| resource.id.to_string())
        .collect())
}

#[test]
fn a_deletion_run_deletes_each_resource_as_its_own_operation() -> Result<(), Box<dyn Error>> {
    let (library, home, coordinator, resources) = adopted_skills(3)?;
    let plans = plans_of(&coordinator, &resources)?;

    let (deleted, skipped, stopped) =
        completed_run(run_deletion(library.path(), home.path(), plans, |_| {}))?;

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
    assert_eq!((skipped, stopped), (Vec::new(), None));
    for (_, folder) in &resources {
        assert!(!folder.exists());
        assert_eq!(quarantines(folder)?, Vec::<PathBuf>::new());
    }
    assert!(library_resources(library.path())?.is_empty());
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

#[test]
fn a_deletion_run_skips_a_resource_that_changed_after_its_plan() -> Result<(), Box<dyn Error>> {
    let (library, home, coordinator, resources) = adopted_skills(3)?;
    let plans = plans_of(&coordinator, &resources)?;
    let (changed, _) = &resources[1];
    coordinator.mutate(LibraryMutation::UpdateResource {
        input: UpdateResourceInput::of(changed, "# Changed after its plan was read\n"),
        precondition: plans[1].precondition.clone(),
    })?;

    let (deleted, skipped, stopped) =
        completed_run(run_deletion(library.path(), home.path(), plans, |_| {}))?;

    assert_eq!(
        deleted
            .iter()
            .map(|deleted| deleted.resource_id.as_str())
            .collect::<Vec<_>>(),
        [resources[0].0.id.as_str(), resources[2].0.id.as_str()]
    );
    assert_eq!(
        skipped
            .iter()
            .map(|skipped| (skipped.resource_id.as_str(), skipped.reason))
            .collect::<Vec<_>>(),
        [(changed.id.as_str(), DeletionSkip::Changed)]
    );
    assert_eq!(stopped, None);
    assert!(!resources[0].1.exists() && !resources[2].1.exists());
    assert!(resources[1].1.exists());
    assert_eq!(
        library_resources(library.path())?,
        [changed.id.to_string()].into()
    );
    let states = recovery_by_resource(library.path(), home.path())?;
    assert_eq!(states[changed.id.as_str()].0, OperationLedgerState::Failed);
    assert_eq!(
        states
            .values()
            .filter(|(state, _)| *state == OperationLedgerState::Complete)
            .count(),
        2
    );
    Ok(())
}

#[test]
fn a_copy_changed_in_quarantine_is_put_back_whole_and_the_rest_deleted()
-> Result<(), Box<dyn Error>> {
    let (library, home, coordinator, resources) = adopted_skills(3)?;
    let plans = plans_of(&coordinator, &resources)?;
    let (changed, folder) = &resources[1];

    let (deleted, skipped, stopped) = completed_run(run_deletion(
        library.path(),
        home.path(),
        plans,
        |backend| change_in_quarantine(backend, folder.clone()),
    ))?;

    assert_eq!(
        deleted
            .iter()
            .map(|deleted| deleted.resource_id.as_str())
            .collect::<Vec<_>>(),
        [resources[0].0.id.as_str(), resources[2].0.id.as_str()]
    );
    assert_eq!(
        skipped,
        [SkippedDeletion {
            resource_id: changed.id.clone(),
            reason: DeletionSkip::Changed,
        }]
    );
    assert_eq!(stopped, None);
    assert!(
        fs::read_to_string(folder.join("SKILL.md"))?
            .ends_with("Edited while it was being deleted.\n"),
        "the changed copy is back under its own name as it was changed"
    );
    assert_eq!(quarantines(folder)?, Vec::<PathBuf>::new());
    assert!(!resources[0].1.exists() && !resources[2].1.exists());
    assert_eq!(
        library_resources(library.path())?,
        [changed.id.to_string()].into()
    );
    let states = recovery_by_resource(library.path(), home.path())?;
    assert_eq!(states[changed.id.as_str()].0, OperationLedgerState::Failed);
    Ok(())
}

#[test]
fn an_io_failure_stops_the_run_and_leaves_later_resources_untouched() -> Result<(), Box<dyn Error>>
{
    let (library, home, coordinator, resources) = adopted_skills(3)?;
    let plans = plans_of(&coordinator, &resources)?;

    let result = run_deletion(library.path(), home.path(), plans, |backend| {
        backend.inject_failure(FailurePoint::RunQuarantineIo(1));
    });

    assert!(
        matches!(&result, Err(error) if error.to_string().contains("injected I/O failure at RunQuarantineIo(1)")),
        "a run that deleted nothing fails: {result:?}"
    );
    for (_, folder) in &resources {
        assert!(folder.join("SKILL.md").exists(), "{}", folder.display());
        assert_eq!(quarantines(folder)?, Vec::<PathBuf>::new());
    }
    assert_eq!(library_resources(library.path())?.len(), 3);
    let states = recovery_by_resource(library.path(), home.path())?;
    assert_eq!(
        states
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        [resources[0].0.id.to_string(), resources[1].0.id.to_string()].into(),
        "the Resource after the failure has no operation"
    );
    assert!(
        states
            .values()
            .all(|(state, _)| *state == OperationLedgerState::Failed),
        "{states:?}"
    );
    Ok(())
}

#[test]
fn a_deletion_run_that_deletes_nothing_fails_as_one_deletion() -> Result<(), Box<dyn Error>> {
    let (library, home, coordinator, resources) = adopted_skills(2)?;
    let mut plans = plans_of(&coordinator, &resources)?;
    let older_than_any_plan_delete_may_use =
        i64::try_from(engine::insights::deletion::DEFAULT_DELETION_PLAN_MAX_AGE_MS)? + 1;
    for plan in &mut plans {
        plan.created_at_ms -= older_than_any_plan_delete_may_use;
    }

    let result = run_deletion(library.path(), home.path(), plans, |_| {});

    assert!(
        matches!(&result, Err(error) if error.downcast_ref::<CoordinatorError<SqliteLibraryBackendError>>().is_some_and(|error| matches!(
            error,
            CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Index(LibraryError::Validation(_)),
                ..
            }
        ))),
        "{result:?}"
    );
    assert!(resources.iter().all(|(_, folder)| folder.exists()));
    assert_eq!(library_resources(library.path())?.len(), 2);
    Ok(())
}

fn review_all(
    resources: &[(domain::resource::Resource, PathBuf)],
) -> std::collections::BTreeMap<String, (OperationLedgerState, RecoveryRecommendation)> {
    resources
        .iter()
        .map(|(resource, _)| {
            (
                resource.id.to_string(),
                (
                    OperationLedgerState::TargetWritten,
                    RecoveryRecommendation::Review,
                ),
            )
        })
        .collect()
}

#[test]
fn a_deletion_run_crashing_with_every_copy_aside_is_left_for_review() -> Result<(), Box<dyn Error>>
{
    for point in [FailurePoint::RunQuarantined, FailurePoint::RunFlushed] {
        let (library, home, coordinator, resources) = adopted_skills(3)?;
        let plans = plans_of(&coordinator, &resources)?;
        crash_run(library.path(), home.path(), plans, |backend| {
            backend.inject_failure(point);
        });
        for (_, folder) in &resources {
            assert!(!folder.exists(), "{point:?}");
            assert_eq!(quarantines(folder)?.len(), 1, "{point:?}");
        }
        assert_eq!(library_resources(library.path())?.len(), 3, "{point:?}");
        assert_eq!(
            recovery_by_resource(library.path(), home.path())?,
            review_all(&resources),
            "{point:?}"
        );
    }
    Ok(())
}

#[test]
fn a_deletion_run_crashing_during_the_put_back_is_left_for_review() -> Result<(), Box<dyn Error>> {
    let (library, home, coordinator, resources) = adopted_skills(3)?;
    let plans = plans_of(&coordinator, &resources)?;
    let changed = resources[1].1.clone();
    crash_run(library.path(), home.path(), plans, |backend| {
        change_in_quarantine(backend, changed);
        backend.inject_failure(FailurePoint::RunRenamedBack);
    });
    assert!(resources[1].1.exists(), "the changed copy is back");
    assert!(!resources[0].1.exists() && !resources[2].1.exists());
    assert_eq!(library_resources(library.path())?.len(), 3);
    assert_eq!(
        recovery_by_resource(library.path(), home.path())?,
        review_all(&resources)
    );
    Ok(())
}

#[test]
fn a_deletion_run_crashing_before_its_publication_is_left_for_review() -> Result<(), Box<dyn Error>>
{
    let (library, home, coordinator, resources) = adopted_skills(3)?;
    let plans = plans_of(&coordinator, &resources)?;
    crash_run(library.path(), home.path(), plans, |backend| {
        backend.inject_failure(FailurePoint::RunDeleted);
    });
    for (_, folder) in &resources {
        assert!(!folder.exists());
        assert_eq!(quarantines(folder)?, Vec::<PathBuf>::new());
    }
    assert_eq!(library_resources(library.path())?.len(), 3);
    assert_eq!(
        recovery_by_resource(library.path(), home.path())?,
        review_all(&resources)
    );
    Ok(())
}
