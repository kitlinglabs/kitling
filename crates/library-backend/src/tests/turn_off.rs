//! Turn off's removals in runs.

use super::*;
use engine::mutations::TurnedOffResource;

type DeliveredSkills = (tempfile::TempDir, tempfile::TempDir, Vec<ResourceId>, usize);

fn delivered_skills() -> Result<DeliveredSkills, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    for root in [".cursor", ".config/opencode", ".pi"] {
        fs::create_dir_all(home.path().join(root))?;
    }
    let environment = installed_home_environment(home.path());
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
    let coordinator = test_coordinator(SqliteLibraryBackend::new(library.path(), environment));
    for target in &targets {
        fs::create_dir_all(target.install_root(ResourceKind::Skill))?;
        for resource in &resources {
            let files = load_resource_files(library.path(), resource)?;
            coordinator.mutate(LibraryMutation::Install {
                plan: Box::new(plan_install(resource, &files, target, None)?),
            })?;
        }
    }
    let ids = resources
        .iter()
        .map(|resource| storage::test_support::test_id::<ResourceId>(resource.id.clone()))
        .collect();
    Ok((library, home, ids, targets.len() * resources.len()))
}

fn turn_off(
    library: &Path,
    home: &Path,
    resource_ids: &[ResourceId],
    point: Option<FailurePoint>,
) -> Result<Vec<TurnedOffResource>, Box<dyn Error>> {
    let backend = SqliteLibraryBackend::new(library, installed_home_environment(home));
    if let Some(point) = point {
        backend.inject_failure(point);
    }
    let coordinator = test_coordinator(backend);
    let CommandResult::Mutation {
        outcome: MutationOutcome::TurnedOff {
            turned_off,
            refused,
        },
        ..
    } = coordinator.mutate(LibraryMutation::TurnOff {
        resource_ids: resource_ids.to_vec(),
    })?
    else {
        return Err("the Turn off was answered with another outcome".into());
    };
    assert!(refused.is_empty(), "{refused:?}");
    Ok(turned_off)
}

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
        SqliteLibraryBackend::new(library.path(), installed_home_environment(home.path()));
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
        SqliteLibraryBackend::new(library.path(), installed_home_environment(home.path()));
    for removal in &stopped {
        assert_eq!(
            reopened.inspect_operation(removal)?.recommendation,
            RecoveryRecommendation::Complete,
            "each removal's own history entry proves it: {removal:?}"
        );
    }
    Ok(())
}

/// Whether nothing is at `path`, not even a dangling link.
fn is_gone(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn trash_adopted_off_copy(
    library: &Path,
    home: &Path,
    trash: &Path,
) -> Result<MutationOutcome, Box<dyn Error>> {
    let environment = installed_home_environment(home);
    let coordinator = test_coordinator(
        SqliteLibraryBackend::new(library, environment.clone()).with_trash_folder(trash),
    );
    coordinator.mutate(LibraryMutation::AdoptNativeResources {
        candidates: discover_native_resources(&environment, &[])?
            .candidates
            .into_boxed_slice(),
    })?;
    let id = storage::test_support::test_id::<ResourceId>(
        load_test_snapshot(library)?.resources[0].id.clone(),
    );
    coordinator.mutate(LibraryMutation::TurnOff {
        resource_ids: vec![id.clone()],
    })?;
    let CommandResult::Mutation { outcome, .. } =
        coordinator.mutate(LibraryMutation::TrashOffCopies {
            resource_ids: vec![id],
        })?
    else {
        return Err("trashing answered with another result".into());
    };
    Ok(outcome)
}

#[test]
fn trashing_an_off_copy_removes_a_link_and_never_the_files_behind_it() -> Result<(), Box<dyn Error>>
{
    let (library, home, trash) = (tempdir()?, tempdir()?, tempdir()?);
    let own = home.path().join("dev/dotfiles/sheets");
    let link = home.path().join(".claude/skills/sheets");
    fs::create_dir_all(&own)?;
    fs::create_dir_all(home.path().join(".claude/skills"))?;
    fs::write(own.join("SKILL.md"), skill_md("sheets", "Sheets", "Sheets"))?;
    std::os::unix::fs::symlink(&own, &link)?;

    let outcome = trash_adopted_off_copy(library.path(), home.path(), trash.path())?;
    assert!(
        matches!(&outcome, MutationOutcome::OffCopiesTrashed { trashed, refused }
            if trashed.len() == 1 && refused.is_empty()),
        "{outcome:?}"
    );
    assert!(own.join("SKILL.md").exists(), "the person's folder stays");
    assert!(is_gone(&link), "the link is gone");
    assert_eq!(fs::read_dir(trash.path())?.count(), 0);
    assert!(
        load_test_snapshot(library.path())?.resources[0]
            .sources
            .iter()
            .all(|source| source.status == domain::resource::SourceStatus::Missing)
    );
    Ok(())
}

#[test]
fn trashing_an_off_copy_moves_the_real_folder_and_removes_links_to_it() -> Result<(), Box<dyn Error>>
{
    let (library, home, trash) = (tempdir()?, tempdir()?, tempdir()?);
    let shared = home.path().join(".agents/skills/sheets");
    let link = home.path().join(".claude/skills/sheets");
    fs::create_dir_all(&shared)?;
    fs::create_dir_all(home.path().join(".claude/skills"))?;
    fs::write(
        shared.join("SKILL.md"),
        skill_md("sheets", "Sheets", "Sheets"),
    )?;
    std::os::unix::fs::symlink("../../.agents/skills/sheets", &link)?;

    let outcome = trash_adopted_off_copy(library.path(), home.path(), trash.path())?;
    assert!(
        matches!(&outcome, MutationOutcome::OffCopiesTrashed { trashed, refused }
            if trashed.len() == 1 && refused.is_empty()),
        "{outcome:?}"
    );
    assert!(!shared.exists());
    assert!(is_gone(&link), "no dangling link stays");
    assert!(trash.path().join("sheets/SKILL.md").exists());
    Ok(())
}
