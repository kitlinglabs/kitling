//! Turn off's removals in runs: each copy still its own journaled removal, the run's folders
//! flushed once and its receipts published once, and recovery reading each removal as a lone
//! one after a crash at any point of the run.

use super::*;
use engine::mutations::TurnedOffResource;

/// The Library, its home, the Skills delivered and how many copies were written.
type DeliveredSkills = (tempfile::TempDir, tempfile::TempDir, Vec<ResourceId>, usize);

/// Two Skills, each delivered to every user Target with its own Skills folder (two or more).
fn delivered_skills() -> Result<DeliveredSkills, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    for root in [".cursor", ".config/opencode", ".pi"] {
        fs::create_dir_all(home.path().join(root))?;
    }
    let environment = HarnessEnvironment::for_home(home.path());
    let resources = ["First off", "Second off"]
        .into_iter()
        .map(|name| {
            ResourceAuthoring::default()
                .create_resource(library.path(), skill_input(name, &format!("# {name}\n")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "turn-off-run-targets")?;
    let mut roots = std::collections::HashSet::new();
    let targets = snapshot
        .targets
        .iter()
        .filter(|target| target.available && target.scope == Scope::User)
        .filter(|target| roots.insert(target.install_root(ResourceKind::Skill)))
        .cloned()
        .collect::<Vec<_>>();
    assert!(targets.len() >= 2, "{targets:?}");
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    for target in &targets {
        fs::create_dir_all(target.install_root(ResourceKind::Skill))?;
        for resource in &resources {
            let files = load_resource_files(library.path(), resource)?;
            coordinator.execute(LibraryCommand::Mutate {
                generation: coordinator.current_generation()?,
                mutation: LibraryMutation::Install {
                    plan: Box::new(plan_install(resource, &files, target, None)?),
                },
            })?;
        }
    }
    let ids = resources
        .iter()
        .map(|resource| storage::test_support::test_id::<ResourceId>(resource.id.clone()))
        .collect();
    Ok((library, home, ids, targets.len() * resources.len()))
}

/// Turns `resource_ids` off with a backend failing at `point` (if any).
fn turn_off(
    library: &Path,
    home: &Path,
    resource_ids: &[ResourceId],
    point: Option<FailurePoint>,
) -> Result<Vec<TurnedOffResource>, Box<dyn Error>> {
    let backend = SqliteLibraryBackend::new(library, HarnessEnvironment::for_home(home));
    if let Some(point) = point {
        backend.inject_failure(point);
    }
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend,
        CoordinatorConfig::default(),
    );
    let CommandResult::Mutation {
        outcome: MutationOutcome::TurnedOff {
            turned_off,
            refused,
        },
        ..
    } = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::TurnOff {
            resource_ids: resource_ids.to_vec(),
        },
    })?
    else {
        return Err("the Turn off was answered with another outcome".into());
    };
    assert!(refused.is_empty(), "{refused:?}");
    Ok(turned_off)
}

/// The receipts of `resource_ids` still in the Library, and their copies still on disk.
fn receipts_and_copies(
    library: &Path,
    resource_ids: &[ResourceId],
) -> Result<(usize, usize), Box<dyn Error>> {
    let store = LibraryStore::open(library)?;
    let mut receipts = 0;
    let mut copies = 0;
    for resource_id in resource_ids {
        for receipt in store.installations_for_resource(resource_id.as_str())? {
            receipts += 1;
            copies += usize::from(Path::new(&receipt.artifact_root).exists());
        }
    }
    Ok((receipts, copies))
}

/// The `remove-availability` operations in `state`.
fn removals_in(
    library: &Path,
    state: OperationLedgerState,
) -> Result<Vec<storage::library_store::OperationRecord>, Box<dyn Error>> {
    Ok(LibraryStore::open(library)?
        .operations(Some(state))?
        .into_iter()
        .filter(|record| record.kind == "remove-availability")
        .collect())
}

#[test]
fn a_turn_off_removes_every_copy_each_as_its_own_removal() -> Result<(), Box<dyn Error>> {
    let (library, home, resource_ids, copies) = delivered_skills()?;
    let turned_off = turn_off(library.path(), home.path(), &resource_ids, None)?;

    assert_eq!(
        turned_off
            .iter()
            .map(|resource| (resource.removed, resource.left.len()))
            .collect::<Vec<_>>(),
        vec![(copies / 2, 0); 2],
        "every copy of both went, nothing left"
    );
    assert_eq!(receipts_and_copies(library.path(), &resource_ids)?, (0, 0));
    let complete = removals_in(library.path(), OperationLedgerState::Complete)?;
    assert_eq!(complete.len(), copies, "one completed removal per copy");
    let history = LibraryStore::open(library.path())?.history()?;
    for removal in &complete {
        let id = format!("availability-removal-{}", removal.operation_id);
        assert!(
            history.iter().any(|entry| entry.id == id),
            "{id} has its own history entry"
        );
    }
    Ok(())
}

/// A run that stops after its copies left but before its publication leaves every removal of
/// the run for recovery, each read as a lone removal stopped at the same point: the copy gone
/// and its receipt still there, so recovery asks for review. A run that stops after its
/// publication leaves each removal provably done. Off stands either way.
#[test]
fn a_turn_off_run_stopped_part_way_leaves_each_removal_recoverable() -> Result<(), Box<dyn Error>> {
    let (library, home, resource_ids, copies) = delivered_skills()?;
    let turned_off = turn_off(
        library.path(),
        home.path(),
        &resource_ids,
        Some(FailurePoint::NativeArtifactRemoved),
    )?;
    assert!(turned_off.iter().all(|resource| resource.removed == 0));
    assert_eq!(
        receipts_and_copies(library.path(), &resource_ids)?,
        (copies, 0),
        "every copy left its folder before the run stopped; every receipt stays"
    );
    let stopped = removals_in(library.path(), OperationLedgerState::RecoveryRequired)?;
    assert_eq!(stopped.len(), copies);
    let reopened =
        SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path()));
    for removal in &stopped {
        assert_eq!(
            reopened.inspect_operation(removal)?.recommendation,
            RecoveryRecommendation::Review,
            "{removal:?}"
        );
    }

    let (library, home, resource_ids, copies) = delivered_skills()?;
    let turned_off = turn_off(
        library.path(),
        home.path(),
        &resource_ids,
        Some(FailurePoint::RunPublished),
    )?;
    assert!(turned_off.iter().all(|resource| resource.removed == 0));
    assert_eq!(
        receipts_and_copies(library.path(), &resource_ids)?,
        (0, 0),
        "the run's publication took every receipt"
    );
    let stopped = removals_in(library.path(), OperationLedgerState::RecoveryRequired)?;
    assert_eq!(stopped.len(), copies);
    let reopened =
        SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path()));
    for removal in &stopped {
        assert_eq!(
            reopened.inspect_operation(removal)?.recommendation,
            RecoveryRecommendation::Complete,
            "each removal's own history entry proves it: {removal:?}"
        );
    }
    Ok(())
}
