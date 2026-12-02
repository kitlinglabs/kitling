//! Typed resource, project, and Library file mutations and resource queries.

use super::*;
use engine::read_models::ProjectFolder;

#[test]
#[allow(clippy::too_many_lines)]
fn typed_resource_mutations_publish_an_updated_indexed_read_model() -> Result<(), Box<dyn Error>> {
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
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(
            root.path().to_path_buf(),
            HarnessEnvironment::for_home(root.path().join("home")),
        ),
        CoordinatorConfig::default(),
    );
    let generation = coordinator.current_generation()?;
    let result = coordinator.execute(LibraryCommand::Mutate {
        generation,
        mutation: LibraryMutation::CreateResource {
            input: skill_input("Engine-created resource", "# Engine"),
            project_id: None,
            idempotency_key: None,
        },
    })?;
    let CommandResult::Mutation {
        read_model,
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = result
    else {
        return Err("typed create did not complete".into());
    };
    assert_eq!(read_model.resource_count, 1);
    assert_ne!(resource_id.as_str(), "");

    let page = coordinator.execute(LibraryCommand::ReadResourcePage {
        generation,
        request: ResourcePageRequest::new(0, 10, "engine-created", None),
    })?;
    let CommandResult::Page { page, .. } = page else {
        return Err("typed create was not indexed".into());
    };
    assert_eq!(page.total_count, 1);
    assert_eq!(page.entries[0].name, "Engine-created resource");
    let revisions = coordinator.execute(LibraryCommand::ReadResourceRevisions {
        generation,
        resource_id: resource_id.clone(),
        limit: 10,
        include_unpublished: false,
    })?;
    let CommandResult::Revisions {
        resource_id: revision_resource_id,
        revisions,
        ..
    } = revisions
    else {
        return Err("typed revision query did not complete".into());
    };
    assert_eq!(revision_resource_id, resource_id);
    assert_eq!(revisions.len(), 1);
    assert!(revisions[0].content_available);

    let initial_resource = load_test_snapshot(root.path())?
        .resources
        .into_iter()
        .find(|resource| resource.id == resource_id.as_str())
        .ok_or("created resource was not found")?;
    let initial_head = LibraryStore::open(root.path())?
        .resource_head(&resource_id)?
        .ok_or("created resource did not have a head")?
        .revision_id;
    let updated = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                invocation_policy: initial_resource.invocation_policy,
                id: initial_resource.id.clone(),
                name: initial_resource.name.clone(),
                description: "Updated through the coordinator".into(),
                content: "# Updated engine\n".into(),
                tags: initial_resource.tags.clone(),
            },
            precondition: domain::lineage::Precondition::Head(initial_head.clone()),
        },
    })?;
    let CommandResult::Mutation {
        outcome:
            MutationOutcome::ResourceCommitted {
                resource_id: committed_resource_id,
                head_revision_id: committed_head,
                bundle_digest,
                updated_at,
                ..
            },
        ..
    } = updated
    else {
        return Err("typed resource update did not complete".into());
    };
    let updated_resource = load_test_snapshot(root.path())?
        .resources
        .into_iter()
        .find(|resource| resource.id == committed_resource_id.as_str())
        .ok_or("updated resource was not found")?;
    let persisted_head = LibraryStore::open(root.path())?
        .resource_head(&committed_resource_id)?
        .ok_or("updated resource did not have a head")?
        .revision_id;
    assert_eq!(committed_resource_id, resource_id);
    assert_eq!(&*committed_head, &persisted_head);
    assert_ne!(&*committed_head, &initial_head);
    assert_eq!(bundle_digest.as_ref(), &updated_resource.bundle_digest);
    assert_eq!(updated_at.as_ref(), &updated_resource.updated_at);

    let stale = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                invocation_policy: updated_resource.invocation_policy,
                id: updated_resource.id.clone(),
                name: updated_resource.name.clone(),
                description: "Stale update must not commit".into(),
                content: updated_resource.entrypoint_content.clone(),
                tags: updated_resource.tags.clone(),
            },
            precondition: domain::lineage::Precondition::Head(initial_head),
        },
    });
    assert!(
        matches!(
            stale,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Authoring(AuthoringError::Conflict(_)),
                ..
            })
        ),
        "a stale head must be rejected with a typed conflict"
    );
    let store = LibraryStore::open(root.path())?;
    let operations = store.operations(None)?;
    assert_eq!(operations.len(), 3);
    assert!(operations.iter().any(|operation| {
        operation.kind == "create-resource" && operation.state == OperationLedgerState::Complete
    }));
    assert!(operations.iter().any(|operation| {
        operation.kind == "update-resource" && operation.state == OperationLedgerState::Complete
    }));
    assert!(operations.iter().any(|operation| {
        operation.kind == "update-resource" && operation.state == OperationLedgerState::Failed
    }));
    Ok(())
}

#[test]
fn project_mutation_publishes_bounded_catalogue_entry_and_refresh_tracks_availability()
-> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let project = tempdir()?;
    let project_path = project.path().display().to_string();
    ResourceAuthoring::default().create_resource(
        root.path(),
        skill_input("Project catalogue fixture", "# Project catalogue fixture"),
    )?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(
            root.path().to_path_buf(),
            HarnessEnvironment::for_home(root.path().join("home")),
        ),
        CoordinatorConfig::default(),
    );
    let result = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AddProject {
            input: domain::inputs::AddProjectInput {
                name: "Project".into(),
                path: project_path.clone(),
            },
        },
    })?;
    let CommandResult::Mutation {
        read_model,
        outcome:
            MutationOutcome::Project {
                project_id,
                project: summary,
            },
        ..
    } = result
    else {
        return Err("project mutation did not publish its catalogue entry".into());
    };
    assert_eq!(project_id, summary.id);
    assert_eq!(summary.name, "Project");
    assert_eq!(
        summary.path,
        fs::canonicalize(&project_path)?.display().to_string()
    );
    assert_eq!(summary.folder, ProjectFolder::Present);
    assert_eq!(read_model.projects, vec![*summary]);

    let refreshed_folder = || -> Result<ProjectFolder, Box<dyn Error>> {
        let refresh = coordinator.execute(LibraryCommand::Refresh {
            generation: coordinator.request_refresh()?,
        })?;
        let CommandResult::Completed { read_model, .. } = refresh else {
            return Err("project availability refresh did not complete".into());
        };
        assert_eq!(read_model.projects.len(), 1);
        assert_eq!(read_model.projects[0].id, project_id);
        Ok(read_model.projects[0].folder)
    };

    // A folder Kitling may not list (as macOS privacy settings leave `~/Documents`) is there,
    // not missing. Root reads every folder, so it cannot see this state.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let permissions = fs::metadata(project.path())?.permissions();
        fs::set_permissions(project.path(), fs::Permissions::from_mode(0o000))?;
        let listable = fs::read_dir(project.path()).is_ok();
        let folder = refreshed_folder();
        fs::set_permissions(project.path(), permissions)?;
        if !listable {
            assert_eq!(folder?, ProjectFolder::Unreadable);
        }
        assert_eq!(refreshed_folder()?, ProjectFolder::Present);
    }

    drop(project);
    assert_eq!(refreshed_folder()?, ProjectFolder::Missing);
    Ok(())
}

#[test]
fn library_file_commands_cross_the_typed_engine_boundary() -> Result<(), Box<dyn Error>> {
    let parent = tempdir()?;
    let source = parent.path().join("source-library");
    let imported = parent.path().join("imported-library");
    fs::create_dir(&source)?;
    fs::create_dir(&imported)?;
    let file = parent.path().join("moved.kitling-library");
    let coordinator = |root: &Path| {
        LibraryCoordinator::new(
            LibraryId::from_u128(1),
            SqliteLibraryBackend::new(
                root.to_path_buf(),
                HarnessEnvironment::for_home(parent.path().join("home")),
            ),
            CoordinatorConfig::default(),
        )
    };
    let exporting = coordinator(&source);
    let generation = exporting.current_generation()?;
    exporting.execute(LibraryCommand::Mutate {
        generation,
        mutation: LibraryMutation::CreateResource {
            input: skill_input("Portable engine resource", "# Portable engine"),
            project_id: None,
            idempotency_key: None,
        },
    })?;

    let exported = exporting.execute(LibraryCommand::Mutate {
        generation: exporting.current_generation()?,
        mutation: LibraryMutation::ExportPortablePackage {
            destination: file.clone(),
        },
    })?;
    assert!(matches!(
        exported,
        CommandResult::Mutation {
            outcome: MutationOutcome::PackageExported { .. },
            ..
        }
    ));
    assert!(file.is_file());

    let importing = coordinator(&imported);
    let imported_result = importing.execute(LibraryCommand::Mutate {
        generation: importing.current_generation()?,
        mutation: LibraryMutation::ImportPortablePackage { file },
    })?;
    assert!(
        matches!(
            imported_result,
            CommandResult::Mutation {
                outcome: MutationOutcome::PackageImported {
                    resources: 1,
                    sources: 0
                },
                ..
            }
        ),
        "{imported_result:?}"
    );
    let snapshot = load_test_snapshot(&imported)?;
    assert_eq!(snapshot.resources.len(), 1);
    assert_eq!(snapshot.projects, [] as [domain::library::Project; 0]);
    assert_eq!(
        snapshot.installation_receipts,
        [] as [domain::installation::InstallationReceipt; 0]
    );
    Ok(())
}

#[test]
fn resource_page_filters_and_bounds_lightweight_entries() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    ResourceAuthoring::default().create_resource(
        root.path(),
        CreateResourceInput {
            tags: vec!["review".into()],
            ..skill_input("Alpha Skill", "# Alpha")
        },
    )?;
    ResourceAuthoring::default().create_resource(
        root.path(),
        CreateResourceInput {
            kind: ResourceKind::Agent,
            ..skill_input("Beta Agent", "# Beta")
        },
    )?;

    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(
            root.path().to_path_buf(),
            HarnessEnvironment::for_home(root.path().join("home")),
        ),
        CoordinatorConfig::default(),
    );
    let result = coordinator.execute(LibraryCommand::ReadResourcePage {
        generation: coordinator.current_generation()?,
        request: ResourcePageRequest::new(0, 1, "review", Some(ResourceKind::Skill)),
    })?;
    let CommandResult::Page { page, .. } = result else {
        return Err("resource page did not complete".into());
    };
    assert_eq!(page.total_count, 1);
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].name, "Alpha Skill");
    assert_eq!(page.kind_counts, [1, 0, 0, 0]);
    assert_eq!(page.entries[0].file_count, 1);
    Ok(())
}

#[test]
fn detail_read_hydrates_only_the_requested_resource() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let first = ResourceAuthoring::default()
        .create_resource(root.path(), skill_input("First detail resource", "# First"))?;
    let second = ResourceAuthoring::default().create_resource(
        root.path(),
        CreateResourceInput {
            kind: ResourceKind::Agent,
            ..skill_input("Second detail resource", "# Second")
        },
    )?;
    fs::remove_dir_all(root.path().join("resources").join(&second.id))?;

    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(
            root.path().to_path_buf(),
            HarnessEnvironment::for_home(root.path().join("home")),
        ),
        CoordinatorConfig::default(),
    );
    let result = coordinator.execute(LibraryCommand::ReadResource {
        generation: coordinator.current_generation()?,
        resource_id: storage::test_support::test_id::<ResourceId>(first.id.clone()),
    })?;
    let CommandResult::Resource { detail, .. } = result else {
        return Err("detail read did not complete".into());
    };
    assert_eq!(detail.resource.id, first.id);
    assert_eq!(detail.resource.entrypoint_content, "# First");
    assert_eq!(detail.targets.len(), SUPPORTED_HARNESSES.len());
    assert_eq!(
        detail.installation_receipts,
        [] as [domain::installation::InstallationReceipt; 0]
    );
    Ok(())
}

/// A change to the Library's tags is one ledger operation; each Resource it changes gets one
/// new version, and one it leaves as it was gets none. Removing a tag deletes no Resource.
#[test]
#[allow(clippy::too_many_lines)]
fn a_tag_change_is_one_operation_with_a_version_for_each_resource_it_changes()
-> Result<(), Box<dyn Error>> {
    use engine::mutations::TagChange;
    let root = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let first = authoring.create_resource(root.path(), skill_input("First", "# First"))?;
    let second = authoring.create_resource(
        root.path(),
        CreateResourceInput {
            tags: vec!["code-review".into()],
            ..skill_input("Second", "# Second")
        },
    )?;
    let third = authoring.create_resource(root.path(), skill_input("Third", "# Third"))?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(
            root.path().to_path_buf(),
            HarnessEnvironment::for_home(root.path().join("home")),
        ),
        CoordinatorConfig::default(),
    );
    let change = |change: TagChange| -> Result<_, Box<dyn Error>> {
        let result = coordinator.execute(LibraryCommand::Mutate {
            generation: coordinator.current_generation()?,
            mutation: LibraryMutation::ChangeTags { change },
        })?;
        let CommandResult::Mutation {
            read_model,
            outcome: MutationOutcome::Retagged { resource_ids },
            ..
        } = result
        else {
            return Err("the tag change did not complete".into());
        };
        let tags = read_model
            .tags
            .iter()
            .map(|tag| (tag.name.clone(), tag.resource_count))
            .collect::<Vec<_>>();
        Ok((resource_ids.to_vec(), tags, read_model.untagged_count))
    };
    let versions = |resource: &domain::resource::Resource| -> Result<usize, Box<dyn Error>> {
        Ok(LibraryStore::open(root.path())?
            .resource_revisions(resource.id.as_str(), 64)?
            .len())
    };
    let tags_of = |resource: &domain::resource::Resource| -> Result<Vec<String>, Box<dyn Error>> {
        Ok(load_test_snapshot(root.path())?
            .resources
            .into_iter()
            .find(|candidate| candidate.id == resource.id)
            .ok_or("the Resource is gone")?
            .tags
            .clone())
    };
    let operations_before = LibraryStore::open(root.path())?.operations(None)?.len();

    // As typed: "Code Review" is the tag the second already carries.
    let (changed, tags, untagged) = change(TagChange::Add {
        tag: "Code Review".into(),
        resource_ids: vec![first.id.clone(), second.id.clone()],
    })?;
    assert_eq!(changed, std::slice::from_ref(&first.id));
    assert_eq!(tags, [("code-review".to_owned(), 2)]);
    assert_eq!(untagged, 1);
    assert_eq!(
        (versions(&first)?, versions(&second)?, versions(&third)?),
        (2, 1, 1)
    );

    let (changed, tags, _) = change(TagChange::Rename {
        tag: "code-review".into(),
        to: "Review".into(),
    })?;
    assert_eq!(
        changed.iter().collect::<std::collections::BTreeSet<_>>(),
        [&first.id, &second.id].into_iter().collect()
    );
    assert_eq!(tags, [("review".to_owned(), 2)]);
    assert_eq!(tags_of(&second)?, ["review"]);

    let (changed, tags, untagged) = change(TagChange::Remove {
        tag: "review".into(),
        resource_ids: vec![first.id.clone(), third.id.clone()],
    })?;
    assert_eq!(changed, std::slice::from_ref(&first.id));
    assert_eq!(tags, [("review".to_owned(), 1)]);
    assert_eq!(untagged, 2);

    let (changed, tags, untagged) = change(TagChange::Delete {
        tag: "review".into(),
    })?;
    assert_eq!(changed, std::slice::from_ref(&second.id));
    assert!(
        tags.is_empty(),
        "no Resource carries the tag, so it is gone"
    );
    assert_eq!(untagged, 3);
    assert_eq!(
        (versions(&first)?, versions(&second)?, versions(&third)?),
        (4, 3, 1)
    );
    assert!(tags_of(&first)?.is_empty() && tags_of(&second)?.is_empty());

    let operations = LibraryStore::open(root.path())?.operations(None)?;
    assert_eq!(operations.len() - operations_before, 4);
    assert!(
        operations
            .iter()
            .filter(|operation| operation.kind == "tag-resources")
            .all(|operation| operation.state == OperationLedgerState::Complete)
    );
    assert_eq!(
        operations
            .iter()
            .filter(|operation| operation.kind == "tag-resources")
            .count(),
        4
    );

    let refused = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::ChangeTags {
            change: TagChange::Add {
                tag: " - ".into(),
                resource_ids: vec![first.id.clone()],
            },
        },
    });
    assert!(
        matches!(
            refused,
            Err(CoordinatorError::Backend {
                source: SqliteLibraryBackendError::Authoring(AuthoringError::Validation(_)),
                ..
            })
        ),
        "{refused:?}"
    );
    Ok(())
}
