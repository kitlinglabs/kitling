//! ADR 0001: the file system decides where a tracked Source is present, and unconflicted
//! external edits become canonical revisions.

use super::*;
use domain::discovery::DiscoveryCandidate;
use domain::revision::RevisionOrigin;
use engine::mutations::MutationFailure;
use engine::read_models::SourceRefreshResult;
use storage::test_support::revision_origins;

fn observe(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
) -> Result<SourceRefreshResult, Box<dyn Error>> {
    let (_, result) = coordinator.observe_sources()?;
    Ok(result)
}

fn adopt_outcome(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    candidates: Vec<DiscoveryCandidate>,
) -> Result<(Vec<MutationFailure>, u64), Box<dyn Error>> {
    let CommandResult::Mutation {
        outcome:
            MutationOutcome::Adoption {
                failures,
                remaining_review_count,
                ..
            },
        ..
    } = coordinator.mutate(LibraryMutation::AdoptNativeResources {
        candidates: candidates.into_boxed_slice(),
    })?
    else {
        return Err("native adoption did not complete".into());
    };
    Ok((failures, remaining_review_count))
}

fn adopt(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    candidates: Vec<DiscoveryCandidate>,
) -> Result<(), Box<dyn Error>> {
    let (failures, _) = adopt_outcome(coordinator, candidates)?;
    assert!(failures.is_empty(), "{failures:?}");
    Ok(())
}

fn source_status(library: &Path, harness: HarnessId) -> Result<SourceStatus, Box<dyn Error>> {
    Ok(load_test_snapshot(library)?.resources[0]
        .sources
        .iter()
        .find(|source| source.harness == harness)
        .ok_or("tracked source missing")?
        .status)
}

fn coordinator_for(library: &Path, home: &Path) -> LibraryCoordinator<SqliteLibraryBackend> {
    test_coordinator(SqliteLibraryBackend::new(
        library,
        installed_home_environment(home),
    ))
}

#[cfg(unix)]
#[test]
fn dangling_symlinked_user_source_is_reported_missing() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::symlink;

    let library = tempdir()?;
    let home = tempdir()?;
    let external = tempdir()?;
    let target = external.path().join("linked");
    fs::create_dir_all(&target)?;
    fs::write(
        target.join("SKILL.md"),
        "---\nname: linked\ndescription: Linked\n---\n\n# Linked\n",
    )?;
    let skills = home.path().join(".cursor/skills");
    fs::create_dir_all(&skills)?;
    symlink(&target, skills.join("linked"))?;
    let coordinator = coordinator_for(library.path(), home.path());
    let initial = discover_native_resources(&installed_home_environment(home.path()), &[])?;
    adopt(&coordinator, initial.candidates)?;

    // A live link is present.
    let live = observe(&coordinator)?;
    assert!(
        live.missing_sources.is_empty(),
        "{:?}",
        live.missing_sources
    );
    assert_eq!(
        source_status(library.path(), HarnessId::Cursor)?,
        SourceStatus::InSync
    );

    fs::remove_dir_all(&target)?;
    let dangling = observe(&coordinator)?;
    assert!(
        dangling
            .missing_sources
            .iter()
            .any(|missing| missing.source.harness == HarnessId::Cursor),
        "a source whose link target was deleted must be missing: {:?}",
        dangling.missing_sources
    );
    assert_eq!(
        source_status(library.path(), HarnessId::Cursor)?,
        SourceStatus::Missing
    );
    Ok(())
}

#[test]
fn the_status_names_the_first_resources_that_need_a_fix() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let skills = home.path().join(".cursor/skills");
    for name in ["xlsx", "pdf", "docs", "keep"] {
        fs::create_dir_all(skills.join(name))?;
        fs::write(
            skills.join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name}\n---\n\n# {name}\n"),
        )?;
    }
    let coordinator = coordinator_for(library.path(), home.path());
    let environment = installed_home_environment(home.path());
    let initial = discover_native_resources(&environment, &[])?;
    adopt(&coordinator, initial.candidates)?;
    // A delivered copy changed in a harness for three of them, two of docs's.
    let mut store = LibraryStore::open(library.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    apply_harness_inventory(&mut snapshot, &environment);
    let targets = snapshot
        .targets
        .iter()
        .filter(|target| target.scope == Scope::User)
        .take(2)
        .cloned()
        .collect::<Vec<_>>();
    for resource in snapshot.resources.clone() {
        let changed = match resource.name.as_str() {
            "docs" => 2,
            "keep" => 0,
            _ => 1,
        };
        for target in &targets[..changed] {
            snapshot
                .installation_receipts
                .push(domain::installation::InstallationReceipt {
                    id: domain::identifiers::InstallationId::try_new(format!(
                        "{}-{}",
                        resource.slug, target.harness
                    ))?,
                    resource_id: resource.id.clone(),
                    target_id: target.id.clone(),
                    harness: target.harness,
                    scope: target.scope,
                    target_label: target.label.clone(),
                    absolute_path: format!("{}/{}", target.root_path, resource.slug),
                    artifact_root: format!("{}/{}", target.root_path, resource.slug),
                    digest: resource.bundle_digest.to_string(),
                    files: Vec::new(),
                    installed_at: "2026-11-27T00:00:00Z".into(),
                    status: domain::installation::InstallationStatus::Modified,
                    shared_skill_harnesses: Vec::new(),
                    linked_alias: None,
                });
        }
    }
    store.publish_authoritative_snapshot(&snapshot, "test-changed-copies")?;

    let status = store.read_model(&AwaitedDelivery::Nothing, None)?;
    assert_eq!(status.attention_names, ["docs", "pdf"]);
    assert_eq!(status.attention_resource_count, 3);
    Ok(())
}

fn exclusions_of(library: &Path, name: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let snapshot = load_test_snapshot(library)?;
    let resource = snapshot
        .resources
        .iter()
        .find(|resource| resource.name == name)
        .ok_or_else(|| format!("{name} is not in the Library"))?;
    Ok(LibraryStore::open(library)?.delivery_exclusions(resource.id.as_str())?)
}

fn user_target_ids(home: &Path, harness: HarnessId) -> Vec<String> {
    harnesses::inventory::discover_targets(&[], &installed_home_environment(home))
        .into_iter()
        .filter(|target| target.harness == harness && target.scope == Scope::User)
        .map(|target| target.id.to_string())
        .collect()
}

fn write_skill(skills: &Path, folder: &str, name: &str) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(skills.join(folder))?;
    fs::write(
        skills.join(folder).join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {name}\n---\n\n# {name}\n"),
    )?;
    Ok(())
}

#[test]
fn a_copy_gone_beside_another_live_copy_is_forgotten() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let skills = home.path().join(".codex/skills");
    write_skill(&skills, "impact", "impact")?;
    write_skill(&skills, "impact-2", "impact")?;
    // Cursor reads Codex's folder too; set up, it observes the copies it reads.
    fs::create_dir_all(home.path().join(".cursor"))?;
    let coordinator = coordinator_for(library.path(), home.path());
    let initial = discover_native_resources(&installed_home_environment(home.path()), &[])?;
    adopt(&coordinator, initial.candidates)?;
    let before = load_test_snapshot(library.path())?;
    assert_eq!(before.resources.len(), 1, "both copies are one Skill");
    let tracks = |sources: &[NativeSourceRef], folder: &str| {
        sources
            .iter()
            .any(|source| source.logical_path.ends_with(folder))
    };
    assert!(tracks(&before.resources[0].sources, "/impact-2"));

    fs::remove_dir_all(skills.join("impact-2"))?;
    observe(&coordinator)?;

    let sources = load_test_snapshot(library.path())?.resources[0]
        .sources
        .clone();
    assert!(!tracks(&sources, "/impact-2"), "{sources:?}");
    assert!(tracks(&sources, "/impact"), "{sources:?}");
    assert!(
        sources
            .iter()
            .all(|source| source.status == SourceStatus::InSync),
        "{sources:?}"
    );
    assert_eq!(
        exclusions_of(library.path(), "impact")?,
        [] as [std::string::String; 0]
    );
    let status = coordinator.read_model()?;
    assert_eq!(status.attention_count, 0);
    assert_eq!(status.attention_resource_count, 0);
    Ok(())
}

/// A harness's only copy of a Resource deleted outside Kitling means the person no longer
/// wants it there: Kitling stops sending it to that harness (Send undoes that) rather than
/// putting it back, and nothing needs their attention.
#[test]
fn deleting_a_harness_only_copy_stops_sending_it_there() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let skills = home.path().join(".cursor/skills");
    write_skill(&skills, "gone", "gone")?;
    write_skill(&skills, "kept", "kept")?;
    let coordinator = coordinator_for(library.path(), home.path());
    let initial = discover_native_resources(&installed_home_environment(home.path()), &[])?;
    adopt(&coordinator, initial.candidates)?;

    fs::remove_dir_all(skills.join("gone"))?;
    observe(&coordinator)?;

    let cursor = user_target_ids(home.path(), HarnessId::Cursor);
    assert_ne!(cursor, [] as [std::string::String; 0]);
    assert_eq!(exclusions_of(library.path(), "gone")?, cursor);
    assert_eq!(
        exclusions_of(library.path(), "kept")?,
        [] as [std::string::String; 0]
    );
    let status = coordinator.read_model()?;
    assert_eq!(status.attention_count, 0);
    assert_eq!(status.attention_resource_count, 0);
    Ok(())
}

#[test]
fn a_harness_losing_most_copies_at_once_keeps_getting_them() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let skills = home.path().join(".cursor/skills");
    let names = ["one", "two", "three", "four", "five", "six"];
    for name in names {
        write_skill(&skills, name, name)?;
    }
    let coordinator = coordinator_for(library.path(), home.path());
    let initial = discover_native_resources(&installed_home_environment(home.path()), &[])?;
    adopt(&coordinator, initial.candidates)?;

    for name in &names[..5] {
        fs::remove_dir_all(skills.join(name))?;
    }
    observe(&coordinator)?;

    for name in names {
        assert!(exclusions_of(library.path(), name)?.is_empty(), "{name}");
    }
    let status = coordinator.read_model()?;
    assert_eq!(status.attention_count, 0);
    assert_eq!(status.attention_resource_count, 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn linked_claude_alias_whose_codex_owner_was_deleted_becomes_missing() -> Result<(), Box<dyn Error>>
{
    use std::os::unix::fs::symlink;

    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    let owner = home.path().join(".agents/skills/linked-skill");
    fs::create_dir_all(&owner)?;
    fs::write(
        owner.join("SKILL.md"),
        "---\nname: linked-skill\ndescription: Linked delivery\n---\n\n# Linked\n",
    )?;
    let claude_skills = home.path().join(".claude/skills");
    fs::create_dir_all(&claude_skills)?;
    let alias = claude_skills.join("linked-skill");
    // The same relative link text linked delivery writes for a Claude Code alias of a Codex
    // owner (`linked_delivery::link_paths`).
    symlink("../../.agents/skills/linked-skill", &alias)?;
    let coordinator = coordinator_for(library.path(), home.path());
    let initial = discover_native_resources(&installed_home_environment(home.path()), &[])?;
    adopt(&coordinator, initial.candidates)?;
    let live = observe(&coordinator)?;
    assert!(
        live.missing_sources.is_empty(),
        "{:?}",
        live.missing_sources
    );
    assert_eq!(
        source_status(library.path(), HarnessId::ClaudeCode)?,
        SourceStatus::InSync
    );

    fs::remove_dir_all(&owner)?;
    let dangling = observe(&coordinator)?;
    for harness in [HarnessId::Codex, HarnessId::ClaudeCode] {
        assert!(
            dangling
                .missing_sources
                .iter()
                .any(|missing| missing.source.harness == harness),
            "{harness:?} source must be missing: {:?}",
            dangling.missing_sources
        );
        assert_eq!(
            source_status(library.path(), harness)?,
            SourceStatus::Missing
        );
    }
    // The tracked broken link is represented by its Missing source, not by a stale candidate
    // retained from the previous observation or a scan-level diagnostic.
    assert!(
        dangling
            .candidates
            .iter()
            .all(|candidate| candidate.candidate.item.slug != "linked-skill"),
        "{:?}",
        dangling.candidates
    );
    assert!(
        dangling.report.diagnostics.is_empty(),
        "{:?}",
        dangling.report.diagnostics
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn untracked_broken_link_remains_a_diagnostic_without_freezing_the_harness()
-> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::symlink;

    let library = tempdir()?;
    let home = tempdir()?;
    let skills = home.path().join(".claude/skills");
    let tracked = skills.join("tracked");
    fs::create_dir_all(&tracked)?;
    fs::write(
        tracked.join("SKILL.md"),
        "---\nname: tracked\ndescription: Tracked\n---\n\n# Tracked\n",
    )?;
    let coordinator = coordinator_for(library.path(), home.path());
    let initial = discover_native_resources(&installed_home_environment(home.path()), &[])?;
    adopt(&coordinator, initial.candidates)?;
    observe(&coordinator)?;

    let broken = skills.join("untracked");
    symlink("../../.agents/skills/untracked", &broken)?;
    fs::write(
        tracked.join("SKILL.md"),
        "---\nname: tracked\ndescription: Tracked\n---\n\n# Edited\n",
    )?;
    let result = observe(&coordinator)?;
    assert_eq!(
        result.missing_sources,
        [] as [engine::read_models::MissingTrackedSource; 0]
    );
    assert!(
        result.report.diagnostics.iter().any(|diagnostic| {
            diagnostic.kind == domain::discovery::DiscoveryDiagnosticKind::BrokenSymlink
                && diagnostic.path.as_deref() == Some(broken.as_path())
        }),
        "{:?}",
        result.report.diagnostics
    );
    // A known broken link is a complete observation: the edited sibling is observed, not
    // replaced by the previous scan's copy.
    let candidate = result
        .candidates
        .iter()
        .find(|candidate| candidate.candidate.item.slug == "tracked")
        .ok_or("tracked candidate missing")?;
    assert_eq!(candidate.candidate.item.status, DiscoveryStatus::Adopted);
    assert!(
        candidate
            .candidate
            .files
            .iter()
            .any(|file| String::from_utf8_lossy(&file.content).contains("# Edited"))
    );
    Ok(())
}

#[test]
fn missing_source_that_reappears_recovers_its_status() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home_dir = tempdir()?;
    // Canonical, as native real paths are, so the home rule applies to them.
    let home = home_dir.path().canonicalize()?;
    let skill = home.as_path().join(".cursor/skills/returning");
    let original = "---\nname: returning\ndescription: Returning\n---\n\n# Original\n";
    fs::create_dir_all(&skill)?;
    fs::write(skill.join("SKILL.md"), original)?;
    let coordinator = coordinator_for(library.path(), home.as_path());
    let initial = discover_native_resources(&installed_home_environment(home.as_path()), &[])?;
    adopt(&coordinator, initial.candidates)?;

    fs::remove_dir_all(&skill)?;
    observe(&coordinator)?;
    assert_eq!(
        source_status(library.path(), HarnessId::Cursor)?,
        SourceStatus::Missing
    );

    // Same content back (a branch switch or remount): in sync again.
    fs::create_dir_all(&skill)?;
    fs::write(skill.join("SKILL.md"), original)?;
    let restored = observe(&coordinator)?;
    assert_eq!(
        restored.missing_sources,
        [] as [engine::read_models::MissingTrackedSource; 0]
    );
    assert_eq!(
        source_status(library.path(), HarnessId::Cursor)?,
        SourceStatus::InSync
    );

    fs::remove_dir_all(&skill)?;
    observe(&coordinator)?;
    assert_eq!(
        source_status(library.path(), HarnessId::Cursor)?,
        SourceStatus::Missing
    );

    // Different content back: in sync too, since Kitling does not track edits in a harness.
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: returning\ndescription: Returning\n---\n\n# Different\n",
    )?;
    let changed = observe(&coordinator)?;
    assert_eq!(
        changed.missing_sources,
        [] as [engine::read_models::MissingTrackedSource; 0]
    );
    assert_eq!(
        source_status(library.path(), HarnessId::Cursor)?,
        SourceStatus::InSync
    );
    // Missing and recovered statuses are metadata: they append no revision, so history still
    // holds only the adoption.
    let resource = load_test_snapshot(library.path())?.resources[0].clone();
    assert_eq!(
        revision_origins(library.path(), &resource.id)?,
        vec![Some(RevisionOrigin::AdoptedFromSource {
            path: "~/.cursor/skills/returning".to_owned()
        })]
    );
    Ok(())
}

#[test]
fn adopted_revisions_record_no_machine_paths() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let skill = home.path().join(".cursor/skills/portable");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: portable\ndescription: Portable\n---\n\n# Original\n",
    )?;
    let coordinator = coordinator_for(library.path(), home.path());
    let initial = discover_native_resources(&installed_home_environment(home.path()), &[])?;
    adopt(&coordinator, initial.candidates)?;

    let resource = load_test_snapshot(library.path())?.resources[0].clone();
    let revisions = storage::library_store::LibraryStore::open(library.path())?
        .resource_revisions(&resource.id, 64)?;
    assert_eq!(revisions.len(), 1, "the adoption");
    for revision in &revisions {
        for source in &revision.provenance.sources {
            assert!(
                !Path::new(&source.logical_path).is_absolute(),
                "provenance carries a machine path: {}",
                source.logical_path
            );
        }
        let Some(RevisionOrigin::AdoptedFromSource { path }) = revision.origin() else {
            return Err("an adopted revision should record where it came from".into());
        };
        assert!(
            !Path::new(path).is_absolute(),
            "origin carries a machine path: {path}"
        );
    }
    Ok(())
}

fn source_statuses(snapshot: &LibrarySnapshot) -> Vec<(Scope, SourceStatus)> {
    let mut statuses = snapshot
        .resources
        .iter()
        .flat_map(|resource| resource.sources.iter())
        .map(|source| (source.scope, source.status))
        .collect::<Vec<_>>();
    statuses.sort_by_key(|(scope, _)| *scope == Scope::Project);
    statuses
}

fn add_app_project(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    path: &Path,
) -> Result<String, Box<dyn Error>> {
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = coordinator.mutate(LibraryMutation::AddProject {
        input: domain::inputs::AddProjectInput {
            name: "App".into(),
            path: path.to_string_lossy().into_owned(),
        },
    })?
    else {
        return Err("project was not created".into());
    };
    Ok(project_id)
}

fn create_delivered_skill(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
) -> Result<ResourceId, Box<dyn Error>> {
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = coordinator.mutate(LibraryMutation::CreateResource {
        input: skill_input("Delivered", "# Delivered\n"),
        project_id: None,
        idempotency_key: None,
    })?
    else {
        return Err("skill was not created".into());
    };
    Ok(resource_id)
}

fn prepare_install(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource: &ResourceId,
    target: &HarnessTarget,
) -> Result<Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>>, Box<dyn Error>> {
    let generation = coordinator.current_generation()?;
    let precondition = current_precondition(coordinator, resource)?;
    Ok(coordinator.execute(LibraryCommand::PrepareInstallPlan {
        generation,
        resource_id: resource.clone(),
        target_id: target.id.to_string(),
        expected_target_root: target
            .install_root(ResourceKind::Skill)
            .to_string_lossy()
            .into_owned(),
        precondition,
        targets: None,
    }))
}

fn install_to(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource: &ResourceId,
    targets: &[HarnessTarget],
) -> Result<(), Box<dyn Error>> {
    for target in targets {
        let CommandResult::TargetInstallPlan { plan, .. } =
            prepare_install(coordinator, resource, target)??
        else {
            return Err("install plan missing".into());
        };
        coordinator.mutate(LibraryMutation::Install {
            plan: Box::new(plan.plan),
        })?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn an_unmounted_project_marks_only_its_sources_missing_and_removes_nothing()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home_dir = tempdir()?;
    let projects_dir = tempdir()?;
    let home = home_dir.path().canonicalize()?;
    let project = projects_dir.path().canonicalize()?.join("app");
    let unmounted = projects_dir.path().canonicalize()?.join("app-unmounted");
    let skill = |name: &str| format!("---\nname: {name}\ndescription: {name}\n---\n\n# {name}\n");
    for (root, name) in [(&home, "user-skill"), (&project, "project-skill")] {
        let folder = root.join(".cursor/skills").join(name);
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("SKILL.md"), skill(name))?;
    }
    ResourceAuthoring::default()
        .create_resource(library.path(), skill_input("Library seed", "# Seed\n"))?;
    let environment = installed_home_environment(&home);
    let coordinator = coordinator_for(library.path(), &home);
    let project_id = add_app_project(&coordinator, &project)?;
    let projects = load_test_snapshot(library.path())?.projects;
    adopt(
        &coordinator,
        discover_native_resources(&environment, &projects)?.candidates,
    )?;

    // A Library skill delivered to both the user's and the Project's Cursor Target.
    let delivered = create_delivered_skill(&coordinator)?;
    coordinator.execute(LibraryCommand::ObservePlugins {
        generation: coordinator.current_generation()?,
    })?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let cursor_targets = snapshot
        .targets
        .iter()
        .filter(|target| {
            target.harness == HarnessId::Cursor
                && (target.scope == Scope::User
                    || target.project_id.as_deref() == Some(project_id.as_str()))
        })
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(cursor_targets.len(), 2, "{cursor_targets:#?}");
    install_to(&coordinator, &delivered, &cursor_targets)?;
    let before = load_test_snapshot(library.path())?;
    assert_eq!(before.installation_receipts.len(), 2);
    assert_eq!(
        source_statuses(&before),
        vec![
            (Scope::User, SourceStatus::InSync),
            (Scope::Project, SourceStatus::InSync)
        ]
    );

    fs::rename(&project, &unmounted)?;
    let observed = observe(&coordinator)?;
    coordinator.execute(LibraryCommand::Refresh {
        generation: coordinator.request_refresh()?,
    })?;

    assert_eq!(
        observed
            .missing_sources
            .iter()
            .map(|missing| missing.source.scope)
            .collect::<Vec<_>>(),
        vec![Scope::Project]
    );
    let after = load_test_snapshot(library.path())?;
    assert_eq!(
        source_statuses(&after),
        vec![
            (Scope::User, SourceStatus::InSync),
            (Scope::Project, SourceStatus::Missing)
        ]
    );
    assert_eq!(after.resources.len(), before.resources.len());
    assert_eq!(
        after.installation_receipts, before.installation_receipts,
        "receipts are kept as they were"
    );
    // The Project's copy may come back (a remount, a branch switch): it stays tracked, and
    // neither waits on the person nor stops delivery.
    let status = coordinator.read_model()?;
    assert_eq!(status.attention_count, 0);
    assert_eq!(status.attention_resource_count, 0);
    assert_eq!(
        exclusions_of(library.path(), "project-skill")?,
        [] as [std::string::String; 0]
    );
    assert_unmounted_targets(
        &coordinator,
        &environment,
        &after,
        &delivered,
        &cursor_targets,
        &project,
    )?;
    assert!(!project.exists(), "nothing recreated the Project folder");
    for kept in [
        home.join(".cursor/skills/user-skill/SKILL.md"),
        home.join(".cursor/skills/delivered/SKILL.md"),
        unmounted.join(".cursor/skills/project-skill/SKILL.md"),
        unmounted.join(".cursor/skills/delivered/SKILL.md"),
    ] {
        assert!(kept.is_file(), "{} was removed", kept.display());
    }
    Ok(())
}

/// The user's copy still reads as delivered. The Project's cannot be inspected at all (the
/// folder is gone, which is inconclusive, as a permission error is), and delivery into it is
/// refused rather than recreating the folder.
fn assert_unmounted_targets(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    environment: &HarnessEnvironment,
    after: &LibrarySnapshot,
    delivered: &ResourceId,
    targets: &[HarnessTarget],
    project: &Path,
) -> Result<(), Box<dyn Error>> {
    let gateway = harnesses::capability::NativeHarnessTargetGateway::new(environment.clone());
    let resource = after
        .resources
        .iter()
        .find(|resource| resource.id == *delivered)
        .ok_or("delivered skill missing")?;
    for target in targets {
        let receipt = after
            .installation_receipts
            .iter()
            .find(|receipt| receipt.target_id == target.id)
            .ok_or("receipt missing")?;
        let inspected =
            engine::ports::HarnessTargetGateway::inspect(&gateway, resource, target, Some(receipt));
        if target.scope == Scope::User {
            assert!(
                matches!(
                    inspected,
                    Ok(domain::installation::InstallationStatus::InSync)
                ),
                "{inspected:?}"
            );
            continue;
        }
        assert!(
            matches!(&inspected, Err(harnesses::error::HarnessError::Io { path, .. }) if path == project),
            "{inspected:?}"
        );
        let replan = prepare_install(coordinator, delivered, target)?;
        assert!(
            matches!(&replan, Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Target(
                    engine::target_application::TargetApplicationError::HarnessAdapter(error)
                ),
                ..
            }) if matches!(
                error.downcast_ref::<harnesses::error::HarnessError>(),
                Some(harnesses::error::HarnessError::TargetUnavailable(_))
            )),
            "{:?}",
            replan.map(|_| ())
        );
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn unreadable_harness_folder_leaves_its_sources_unchanged() -> Result<(), Box<dyn Error>> {
    use domain::discovery::DiscoveryDiagnosticKind;
    let library = tempdir()?;
    let home = tempdir()?;
    let skill = home.path().join(".cursor/skills/kept");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: kept\ndescription: Kept\n---\n\n# Kept\n",
    )?;
    let coordinator = coordinator_for(library.path(), home.path());
    let initial = discover_native_resources(&installed_home_environment(home.path()), &[])?;
    adopt(&coordinator, initial.candidates)?;

    let root = home.path().join(".cursor");
    let permissions = lock_unreadable(&root)?;
    let unreadable = observe(&coordinator);
    let status = source_status(library.path(), HarnessId::Cursor);
    fs::set_permissions(&root, permissions)?;
    let unreadable = unreadable?;

    assert!(
        unreadable.missing_sources.is_empty(),
        "{:?}",
        unreadable.missing_sources
    );
    assert_eq!(status?, SourceStatus::InSync);
    let unavailable = unreadable
        .report
        .diagnostics
        .iter()
        .find(|diagnostic| {
            matches!(
                diagnostic.kind,
                DiscoveryDiagnosticKind::DiscoveryUnavailable { .. }
            )
        })
        .ok_or_else(|| {
            format!(
                "the unreadable folder is not reported: {:?}",
                unreadable.report.diagnostics
            )
        })?;
    assert_eq!(unavailable.harness, Some(HarnessId::Cursor));
    assert_eq!(unavailable.path.as_deref(), Some(root.as_path()));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn inactive_harness_receipts_and_sources_stay_in_db_but_are_hidden_from_read_models()
-> Result<(), Box<dyn Error>> {
    use domain::installation::{InstallationReceipt, InstallationStatus};
    use engine::commands::{CommandResult, LibraryCommand};
    use engine::queries::ResourcePageRequest;
    use harnesses::configuration::HarnessConfiguration;

    let library = tempdir()?;
    let home = tempdir()?;
    let claude_skill = home.path().join(".claude/skills/code-review");
    let opencode_skill = home.path().join(".config/opencode/skills/code-review");
    fs::create_dir_all(&claude_skill)?;
    fs::create_dir_all(&opencode_skill)?;
    let body = "---\nname: Code Review\ndescription: Review code\n---\n\n# Code Review\n";
    fs::write(claude_skill.join("SKILL.md"), body)?;
    fs::write(opencode_skill.join("SKILL.md"), body)?;

    let environment = installed_home_environment(home.path());
    let initial = discover_native_resources(&environment, &[])?;
    let configuration = HarnessConfiguration::new(true, [HarnessId::ClaudeCode]);
    let backend = SqliteLibraryBackend::with_harness_configuration(
        library.path(),
        environment.clone(),
        configuration.clone(),
    );
    let coordinator = test_coordinator(backend);
    adopt(&coordinator, initial.candidates)?;

    // Record an InSync Claude Code receipt and a stale Outdated OpenCode receipt.
    let mut store = LibraryStore::open(library.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    let resource = snapshot.resources[0].clone();
    let targets = harnesses::inventory::discover_targets(&[], &environment);
    let claude_target = targets
        .iter()
        .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::User)
        .ok_or("missing Claude Code user target")?;
    let opencode_target = targets
        .iter()
        .find(|target| target.harness == HarnessId::OpenCode && target.scope == Scope::User)
        .ok_or("missing OpenCode user target")?;
    snapshot.targets = vec![claude_target.clone(), opencode_target.clone()];
    snapshot.installation_receipts = vec![
        InstallationReceipt {
            id: domain::identifiers::InstallationId::try_new("install-claude")?,
            resource_id: resource.id.clone(),
            target_id: claude_target.id.clone(),
            harness: HarnessId::ClaudeCode,
            scope: Scope::User,
            target_label: claude_target.label.clone(),
            absolute_path: claude_skill.join("SKILL.md").to_string_lossy().into_owned(),
            artifact_root: claude_skill.to_string_lossy().into_owned(),
            digest: resource.bundle_digest.to_string(),
            files: Vec::new(),
            installed_at: "2026-12-11T00:00:00Z".into(),
            status: InstallationStatus::InSync,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        },
        InstallationReceipt {
            id: domain::identifiers::InstallationId::try_new("install-opencode")?,
            resource_id: resource.id.clone(),
            target_id: opencode_target.id.clone(),
            harness: HarnessId::OpenCode,
            scope: Scope::User,
            target_label: opencode_target.label.clone(),
            absolute_path: opencode_skill
                .join("SKILL.md")
                .to_string_lossy()
                .into_owned(),
            artifact_root: opencode_skill.to_string_lossy().into_owned(),
            digest: "sha256:stale".into(),
            files: Vec::new(),
            installed_at: "2026-12-03T00:00:00Z".into(),
            status: InstallationStatus::Outdated,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        },
    ];
    store.publish_authoritative_snapshot(&snapshot, "test-inactive-harness-scope")?;
    drop(store);

    let read_status = || -> Result<engine::read_models::LibraryStatusReadModel, Box<dyn Error>> {
        let CommandResult::Completed { read_model, .. } =
            coordinator.execute(LibraryCommand::ReadStatus {
                generation: coordinator.current_generation()?,
            })?
        else {
            return Err("expected status read".into());
        };
        Ok(read_model)
    };
    // With only Claude Code active, OpenCode is excluded from status, list page, and detail review.
    let status = read_status()?;
    assert_eq!(status.attention_count, 0);
    assert!(status.attention_names.is_empty());
    assert_eq!(status.installed_target_count, 1);

    let CommandResult::Page { page, .. } =
        coordinator.execute(LibraryCommand::ReadResourcePage {
            generation: coordinator.current_generation()?,
            request: ResourcePageRequest::new(0, 25, "", None),
        })?
    else {
        return Err("expected resource page".into());
    };
    assert_eq!(
        page.entries[0].available_harnesses,
        vec![HarnessId::ClaudeCode]
    );
    assert_eq!(page.harness_counts, vec![(HarnessId::ClaudeCode, 1)]);

    let CommandResult::Resource { detail, .. } =
        coordinator.execute(LibraryCommand::ReadResourceReview {
            generation: coordinator.current_generation()?,
            resource_id: resource.id.clone(),
        })?
    else {
        return Err("expected resource review detail".into());
    };
    assert_eq!(detail.installation_receipts.len(), 1);
    assert_eq!(
        detail.installation_receipts[0].harness,
        HarnessId::ClaudeCode
    );
    assert!(
        detail
            .resource
            .sources
            .iter()
            .all(|source| source.harness == HarnessId::ClaudeCode),
        "inactive sources must be omitted from detail review: {:?}",
        detail.resource.sources
    );

    // Durable DB rows remain intact for ownership, deletion, and clean re-enable.
    let stored = load_test_snapshot(library.path())?;
    assert_eq!(stored.installation_receipts.len(), 2);
    assert!(
        stored.resources[0]
            .sources
            .iter()
            .any(|source| source.harness == HarnessId::OpenCode)
    );

    // Re-enabling OpenCode restores it across status, list page, and detail review immediately.
    configuration.replace(true, [HarnessId::ClaudeCode, HarnessId::OpenCode]);
    let status = read_status()?;
    assert_eq!(status.attention_count, 1);
    assert_eq!(status.attention_names, ["Code Review"]);
    assert_eq!(status.installed_target_count, 2);

    let CommandResult::Page { page, .. } =
        coordinator.execute(LibraryCommand::ReadResourcePage {
            generation: coordinator.current_generation()?,
            request: ResourcePageRequest::new(0, 25, "", None),
        })?
    else {
        return Err("expected resource page".into());
    };
    assert_eq!(
        page.entries[0].available_harnesses,
        vec![HarnessId::ClaudeCode, HarnessId::OpenCode]
    );
    assert_eq!(
        page.harness_counts,
        vec![(HarnessId::ClaudeCode, 1), (HarnessId::OpenCode, 1)]
    );

    let CommandResult::Resource { detail, .. } =
        coordinator.execute(LibraryCommand::ReadResourceReview {
            generation: coordinator.current_generation()?,
            resource_id: resource.id.clone(),
        })?
    else {
        return Err("expected resource review detail".into());
    };
    assert_eq!(detail.installation_receipts.len(), 2);
    assert!(
        detail
            .resource
            .sources
            .iter()
            .any(|source| source.harness == HarnessId::OpenCode)
    );

    // Uninstalling OpenCode while it remains enabled in preferences hides it again without
    // deleting the durable DB rows.
    fs::remove_file(home.path().join(".local/bin/opencode"))?;
    let status = read_status()?;
    assert_eq!(status.attention_count, 0);
    assert_eq!(status.installed_target_count, 1);
    let CommandResult::Page { page, .. } =
        coordinator.execute(LibraryCommand::ReadResourcePage {
            generation: coordinator.current_generation()?,
            request: ResourcePageRequest::new(0, 25, "", None),
        })?
    else {
        return Err("expected resource page".into());
    };
    assert_eq!(
        page.entries[0].available_harnesses,
        vec![HarnessId::ClaudeCode]
    );
    assert_eq!(page.harness_counts, vec![(HarnessId::ClaudeCode, 1)]);
    Ok(())
}
