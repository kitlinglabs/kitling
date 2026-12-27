//! Target contexts and source removal roots.

use super::*;

#[test]
fn registered_project_source_removal_root_is_accepted() -> Result<(), Box<dyn Error>> {
    let fixture = tempdir()?;
    let project_root = fixture.path().join("project");
    let artifact_root = project_root.join(".agents/skills/review");
    let projects = vec![domain::library::Project {
        id: "project-1".into(),
        name: "Project".into(),
        path: project_root.to_string_lossy().into_owned(),
        resource_ids: Vec::new(),
    }];
    let source = NativeSourceRef {
        scope: Scope::Project,
        project_id: Some("project-1".into()),
        adopted_digest: "digest".into(),
        ..source_ref(
            "codex-project-review",
            HarnessId::Codex,
            &artifact_root.to_string_lossy(),
        )
    };
    let roots = native_source_removal_roots(
        &installed_home_environment(fixture.path().join("home")),
        &projects,
        &source,
    );

    assert!(source_location_is_allowed(&source, &artifact_root, &roots));
    Ok(())
}

#[test]
fn project_source_removal_root_fails_closed_when_ownership_or_location_mismatches()
-> Result<(), Box<dyn Error>> {
    let fixture = tempdir()?;
    let project_root = fixture.path().join("project");
    let artifact_root = project_root.join(".agents/skills/review");
    let projects = vec![domain::library::Project {
        id: "project-1".into(),
        name: "Project".into(),
        path: project_root.to_string_lossy().into_owned(),
        resource_ids: Vec::new(),
    }];
    let mut source = NativeSourceRef {
        scope: Scope::Project,
        project_id: Some("missing-project".into()),
        adopted_digest: "digest".into(),
        ..source_ref(
            "codex-project-review",
            HarnessId::Codex,
            &artifact_root.to_string_lossy(),
        )
    };
    let environment = installed_home_environment(fixture.path().join("home"));
    let roots = native_source_removal_roots(&environment, &projects, &source);
    assert_eq!(roots, [] as [std::path::PathBuf; 0]);
    assert!(!source_location_is_allowed(&source, &artifact_root, &roots));

    let outside_root = fixture.path().join("outside/review");
    source.project_id = Some("project-1".into());
    source.logical_path = outside_root.to_string_lossy().into_owned();
    source.real_path = outside_root.to_string_lossy().into_owned();
    let roots = native_source_removal_roots(&environment, &projects, &source);
    assert!(!source_location_is_allowed(&source, &outside_root, &roots));
    Ok(())
}

#[test]
fn target_context_rejects_an_unavailable_target() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let environment = installed_home_environment(home.path());
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input("Unavailable target resource", "# Unavailable\n"),
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    snapshot.targets.push(domain::installation::HarnessTarget {
        id: storage::test_support::test_id("unavailable-target"),
        harness: HarnessId::Codex,
        scope: Scope::User,
        label: "Unavailable Codex".into(),
        root_path: home.path().join(".codex").to_string_lossy().into_owned(),
        install_roots: domain::installation::ResourceInstallRoots {
            skill: Some(home.path().join(".agents").to_string_lossy().into_owned()),
            ..domain::installation::ResourceInstallRoots::default()
        },
        project_id: None,
        available: false,
    });
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "unavailable-target-test")?;

    let mut backend = SqliteLibraryBackend::new(library.path(), environment);
    let result = engine::ports::LibraryRepository::load_target_context(
        &mut backend,
        &storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        "unavailable-target",
    );
    assert!(result.is_err_and(|error| error.to_string().contains("unavailable")));
    Ok(())
}
