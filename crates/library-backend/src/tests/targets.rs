//! Target contexts, previews, and source removal roots.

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
        status: SourceStatus::InSync,
        ..source_ref(
            "codex-project-review",
            HarnessId::Codex,
            &artifact_root.to_string_lossy(),
        )
    };
    let roots = native_source_removal_roots(
        &HarnessEnvironment::for_home(fixture.path().join("home")),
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
        status: SourceStatus::InSync,
        ..source_ref(
            "codex-project-review",
            HarnessId::Codex,
            &artifact_root.to_string_lossy(),
        )
    };
    let environment = HarnessEnvironment::for_home(fixture.path().join("home"));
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
    let environment = HarnessEnvironment::for_home(home.path());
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

#[test]
fn target_preview_loads_files_when_source_matches_the_exact_artifact_location()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let environment = HarnessEnvironment::for_home(home.path());
    let cursor_root = home.path().join(".cursor");
    fs::create_dir_all(&cursor_root)?;
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input("Exact Cursor preview", "# Exact preview\n"),
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    apply_harness_inventory(&mut snapshot, &environment);
    let target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::Cursor && target.scope == Scope::User)
        .cloned()
        .ok_or("cursor preview target was not discovered")?;
    let artifact_root = target
        .install_root(ResourceKind::Skill)
        .join("skills")
        .join(&resource.slug);
    fs::create_dir_all(&artifact_root)?;
    fs::write(artifact_root.join("SKILL.md"), "# Observed Cursor skill\n")?;
    snapshot.resources[0].add_source(domain::resource::NativeSourceRef {
        format: domain::resource::RepresentationFormat::CursorAgentMarkdown,
        adopted_digest: resource.bundle_digest.to_string(),
        status: domain::resource::SourceStatus::InSync,
        ..source_ref(
            "exact-cursor-source",
            HarnessId::Cursor,
            &artifact_root.to_string_lossy(),
        )
    })?;
    let resource = snapshot.resources[0].clone();
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "exact-target-preview-test")?;
    let backend = SqliteLibraryBackend::new(library.path(), environment.clone());
    let mut application =
        TargetApplication::new(backend, NativeHarnessTargetGateway::new(environment));
    let root = target
        .install_root(resource.kind)
        .to_string_lossy()
        .into_owned();
    let preview = application.preview(
        &storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        &target.id,
        &root,
        &storage::test_support::test_store_precondition(library.path(), &resource)?,
        0,
        12,
    )?;
    assert_eq!(preview.presence, TargetPresence::Present);
    assert!(preview.files.iter().any(|file| file.primary));
    Ok(())
}

#[test]
fn target_preview_loads_a_source_with_a_stale_logical_path_when_real_path_is_exact()
-> Result<(), Box<dyn Error>> {
    let fixture_root = tempdir()?;
    let wrong_path = fixture_root.path().join("wrong-resource");
    let (library, _home, resource, target, environment, backend) =
        setup_cursor_preview_fixture(wrong_path.as_path())?;
    let mut application =
        TargetApplication::new(backend, NativeHarnessTargetGateway::new(environment));
    let root = target
        .install_root(resource.kind)
        .to_string_lossy()
        .into_owned();
    let result = application.preview(
        &storage::test_support::test_id::<ResourceId>(resource.id.clone()),
        &target.id,
        &root,
        &storage::test_support::test_store_precondition(library.path(), &resource)?,
        0,
        12,
    );
    let preview = result?;
    assert_eq!(preview.presence, TargetPresence::Present);
    Ok(())
}
