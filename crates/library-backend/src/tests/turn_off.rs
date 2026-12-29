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

/// Two Skills, each a copy in Codex's folder and a link to it in Claude Code's.
fn linked_skills() -> Result<(tempfile::TempDir, tempfile::TempDir, Vec<ResourceId>), Box<dyn Error>>
{
    let library = tempdir()?;
    let home = tempdir()?;
    for root in [".codex", ".agents/skills", ".claude/skills"] {
        fs::create_dir_all(home.path().join(root))?;
    }
    let environment = installed_home_environment(home.path());
    let resources = ["First linked", "Second linked"]
        .into_iter()
        .map(|name| {
            ResourceAuthoring::default()
                .create_resource(library.path(), skill_input(name, &format!("# {name}\n")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let owner = user_target(&snapshot.targets, HarnessId::Codex)?;
    let alias = user_target(&snapshot.targets, HarnessId::ClaudeCode)?;
    let coordinator = test_coordinator(SqliteLibraryBackend::new(library.path(), environment));
    let mut ids = Vec::new();
    for resource in &resources {
        let resource_id = storage::test_support::test_id::<ResourceId>(resource.id.clone());
        let CommandResult::LinkedInstallGroupPlan { plan, .. } =
            coordinator.execute(LibraryCommand::PrepareLinkedInstallPlan {
                generation: coordinator.current_generation()?,
                resource_id: resource_id.clone(),
                owner_target_id: owner.id.to_string(),
                alias_target_id: alias.id.to_string(),
                precondition: current_precondition(&coordinator, &resource.id)?,
            })?
        else {
            return Err("linked plan missing".into());
        };
        coordinator.mutate(LibraryMutation::InstallLinkedGroup {
            plan: Box::new(plan),
        })?;
        ids.push(resource_id);
    }
    assert_eq!(receipts_and_copies(library.path(), &ids)?, (4, 4));
    Ok((library, home, ids))
}

#[test]
fn a_turn_off_takes_each_link_and_its_copy_in_one_run() -> Result<(), Box<dyn Error>> {
    // (where the run stops) => (what was counted, receipts kept, removals as recovery finds them)
    for (point, removed, receipts, state, recommendation) in [
        (None, 2, 0, OperationLedgerState::Complete, None),
        (
            Some(FailurePoint::NativeArtifactRemoved),
            0,
            4,
            OperationLedgerState::RecoveryRequired,
            Some(RecoveryRecommendation::Review),
        ),
        (
            Some(FailurePoint::RunPublished),
            0,
            0,
            OperationLedgerState::RecoveryRequired,
            Some(RecoveryRecommendation::Complete),
        ),
    ] {
        let (library, home, resource_ids) = linked_skills()?;
        let turned_off = turn_off(library.path(), home.path(), &resource_ids, point)?;

        assert_eq!(
            turned_off
                .iter()
                .map(|resource| resource.removed)
                .collect::<Vec<_>>(),
            [removed; 2],
            "{point:?}"
        );
        assert_eq!(
            receipts_and_copies(library.path(), &resource_ids)?,
            (receipts, 0),
            "{point:?}"
        );
        for folder in [".agents/skills", ".claude/skills"] {
            let left = fs::read_dir(home.path().join(folder))?.count();
            assert_eq!(left, 0, "{point:?}: {folder}, a dangling link too");
        }
        let removals = removals_in(library.path(), state)?;
        assert_eq!(removals.len(), 4, "{point:?}: each its own removal");
        let reopened =
            SqliteLibraryBackend::new(library.path(), installed_home_environment(home.path()));
        for removal in &removals {
            if let Some(recommendation) = recommendation {
                assert_eq!(
                    reopened.inspect_operation(removal)?.recommendation,
                    recommendation,
                    "{point:?}: {removal:?}"
                );
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_link_that_stays_keeps_the_copy_it_points_at() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt as _;
    let (library, home, resource_ids) = linked_skills()?;
    let links = home.path().join(".claude/skills");
    fs::set_permissions(&links, fs::Permissions::from_mode(0o555))?;

    let turned_off = turn_off(library.path(), home.path(), &resource_ids, None);
    fs::set_permissions(&links, fs::Permissions::from_mode(0o755))?;

    assert_eq!(
        turned_off?
            .iter()
            .map(|resource| (resource.removed, resource.left.len()))
            .collect::<Vec<_>>(),
        [(0, 2); 2]
    );
    assert_eq!(receipts_and_copies(library.path(), &resource_ids)?, (4, 4));
    Ok(())
}

/// Another program changed the Library file of `resource_id`, so its bundle can't be read.
fn damage(library: &Path, resource_id: &ResourceId) -> Result<(), Box<dyn Error>> {
    fs::write(
        library
            .join("resources")
            .join(resource_id.as_str())
            .join("canonical/SKILL.md"),
        "changed by another program",
    )?;
    Ok(())
}

#[test]
fn a_damaged_resource_keeps_its_copies_and_no_one_else_s() -> Result<(), Box<dyn Error>> {
    for damaged in 0..2 {
        let (library, home, resource_ids, copies) = delivered_skills()?;
        damage(library.path(), &resource_ids[damaged])?;

        let turned_off = turn_off(library.path(), home.path(), &resource_ids, None)?;

        let left = |index: usize| receipts_and_copies(library.path(), &resource_ids[index..=index]);
        assert_eq!(left(1 - damaged)?, (0, 0), "damaged: {damaged}");
        assert_eq!(
            left(damaged)?,
            (copies / 2, copies / 2),
            "damaged: {damaged}"
        );
        assert_eq!(
            (turned_off[damaged].removed, turned_off[damaged].left.len()),
            (0, copies / 2),
            "the answer says what stayed"
        );
    }
    Ok(())
}

#[test]
fn trashing_off_copies_records_what_moved_beside_a_damaged_resource() -> Result<(), Box<dyn Error>>
{
    let (library, home, trash) = (tempdir()?, tempdir()?, tempdir()?);
    let copy = |name: &str| home.path().join(".claude/skills").join(name);
    for name in ["first", "second"] {
        fs::create_dir_all(copy(name))?;
        fs::write(copy(name).join("SKILL.md"), skill_md(name, name, name))?;
    }
    let environment = installed_home_environment(home.path());
    let coordinator = test_coordinator(
        SqliteLibraryBackend::new(library.path(), environment.clone())
            .with_trash_folder(trash.path()),
    );
    coordinator.mutate(LibraryMutation::AdoptNativeResources {
        candidates: discover_native_resources(&environment, &[])?
            .candidates
            .into_boxed_slice(),
    })?;
    let resources = load_test_snapshot(library.path())?.resources;
    let id = |name: &str| {
        resources
            .iter()
            .find(|resource| resource.name == name)
            .map(|resource| resource.id.clone())
            .ok_or("no such Resource")
    };
    let resource_ids = vec![id("first")?, id("second")?];
    coordinator.mutate(LibraryMutation::TurnOff {
        resource_ids: resource_ids.clone(),
    })?;
    damage(library.path(), &resource_ids[1])?;

    let CommandResult::Mutation { outcome, .. } =
        coordinator.mutate(LibraryMutation::TrashOffCopies {
            resource_ids: resource_ids.clone(),
        })?
    else {
        return Err("trashing answered with another result".into());
    };

    let MutationOutcome::OffCopiesTrashed { trashed, refused } = outcome else {
        return Err("trashing answered with another outcome".into());
    };
    assert_eq!(trashed, resource_ids[..1]);
    assert_eq!(
        refused
            .iter()
            .map(|refused| &refused.resource_id)
            .collect::<Vec<_>>(),
        [&resource_ids[1]]
    );
    assert!(is_gone(&copy("first")) && copy("second").exists());
    let mut statuses = LibraryStore::open(library.path())?
        .resource_metadata(resource_ids[0].as_str())?
        .ok_or("the first Resource is gone")?
        .sources
        .iter()
        .map(|source| source.status)
        .collect::<Vec<_>>();
    statuses.dedup();
    assert_eq!(statuses, [domain::resource::SourceStatus::Missing]);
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
