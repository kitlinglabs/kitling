//! Revision origins, restore, publish state, and revision content (ADR 0002).

use super::*;
use domain::revision::RevisionOrigin;
use storage::test_support::{head_revision, revision_origins};

#[test]
fn every_revision_creation_path_records_its_origin() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home_dir = tempdir()?;
    // Canonical, as native real paths are, so the home rule applies to them.
    let home = home_dir.path().canonicalize()?;
    let native_skill = home.as_path().join(".cursor/skills/review");
    fs::create_dir_all(&native_skill)?;
    fs::write(
        native_skill.join("SKILL.md"),
        "---\nname: review\ndescription: Review code\n---\n\n# Original\n",
    )?;
    let environment = HarnessEnvironment::for_home(home.as_path());
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone()),
        CoordinatorConfig::default(),
    );

    // Adoption of a native resource.
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discover_native_resources(&environment, &[])?
                .candidates
                .into_boxed_slice(),
        },
    })?;
    let adopted = load_test_snapshot(library.path())?.resources[0].clone();
    let adopted_from = RevisionOrigin::AdoptedFromSource {
        path: "~/.cursor/skills/review".to_owned(),
    };
    assert_eq!(
        revision_origins(library.path(), &adopted.id)?,
        vec![Some(adopted_from.clone())]
    );

    // A save in the Kitling editor.
    let resolved = load_test_snapshot(library.path())?.resources[0].clone();
    let head = LibraryStore::open(library.path())?
        .resource_head(&storage::test_support::test_id::<ResourceId>(
            resolved.id.clone(),
        ))?
        .ok_or("adopted resource has no head")?
        .revision_id;
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                invocation_policy: resolved.invocation_policy,
                id: resolved.id.clone(),
                name: resolved.name.clone(),
                description: resolved.description.clone(),
                content: "---\nname: review\ndescription: Review code\n---\n\n# Canonical\n".into(),
                tags: resolved.tags.clone(),
            },
            precondition: domain::lineage::Precondition::Head(head),
        },
    })?;
    assert_eq!(
        revision_origins(library.path(), &adopted.id)?.first(),
        Some(&Some(RevisionOrigin::EditedInKitling))
    );

    // Older revisions keep the origin they were recorded with.
    let origins = revision_origins(library.path(), &adopted.id)?;
    assert_eq!(origins.last(), Some(&Some(adopted_from)));

    // A Resource created in the editor.
    let created = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::CreateResource {
            input: skill_input("Created in Kitling", "# Created"),
            project_id: None,
            idempotency_key: None,
        },
    })?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = created
    else {
        return Err("create did not complete".into());
    };
    assert_eq!(
        revision_origins(library.path(), resource_id.as_str())?,
        vec![Some(RevisionOrigin::EditedInKitling)]
    );
    Ok(())
}

struct RestoreFixture {
    library: tempfile::TempDir,
    _home: tempfile::TempDir,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
    resource_id: ResourceId,
    first: domain::revision::ResourceRevision,
    second: domain::revision::ResourceRevision,
}

fn canonical_entrypoint(root: &Path, resource_id: &ResourceId) -> Result<String, Box<dyn Error>> {
    Ok(load_test_snapshot(root)?
        .resources
        .into_iter()
        .find(|resource| resource.id == resource_id.as_str())
        .ok_or("resource was not found")?
        .entrypoint_content
        .clone())
}

/// A Resource with two saved versions: "# First" and then "# Second".
fn restore_fixture() -> Result<RestoreFixture, Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(
            library.path(),
            HarnessEnvironment::for_home(home.path().join("home")),
        ),
        CoordinatorConfig::default(),
    );
    let created = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::CreateResource {
            input: CreateResourceInput {
                description: "Restorable".into(),
                tags: vec!["history".into()],
                ..skill_input("Restorable", "# First")
            },
            project_id: None,
            idempotency_key: None,
        },
    })?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = created
    else {
        return Err("create did not complete".into());
    };
    let first = head_revision(library.path(), &resource_id)?;
    let resource = load_test_snapshot(library.path())?.resources[0].clone();
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                invocation_policy: resource.invocation_policy,
                id: resource.id.clone(),
                name: "Restorable renamed".into(),
                description: "Edited".into(),
                content: "# Second".into(),
                tags: vec!["edited".into()],
            },
            precondition: domain::lineage::Precondition::Head(first.revision_id().clone()),
        },
    })?;
    let second = head_revision(library.path(), &resource_id)?;
    Ok(RestoreFixture {
        library,
        _home: home,
        coordinator,
        resource_id,
        first,
        second,
    })
}

fn restore(
    fixture: &RestoreFixture,
    resource_id: &ResourceId,
    revision_id: &domain::identifiers::RevisionId,
    expected_head_revision_id: &domain::identifiers::RevisionId,
) -> Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>> {
    let generation = fixture
        .coordinator
        .current_generation()
        .map_err(|_| CoordinatorError::Poisoned)?;
    fixture.coordinator.execute(LibraryCommand::Mutate {
        generation,
        mutation: LibraryMutation::RestoreRevision {
            resource_id: resource_id.clone(),
            revision_id: revision_id.clone(),
            expected_head_revision_id: expected_head_revision_id.clone(),
        },
    })
}

fn restore_error(
    result: Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>>,
) -> Result<
    (
        domain::revision::RestoreRevisionError,
        engine::errors::RequestError,
    ),
    Box<dyn Error>,
> {
    let Err(error) = result else {
        return Err("restore unexpectedly succeeded".into());
    };
    let classified = engine::errors::RequestError::from_coordinator(&error);
    let mut cursor: Option<&(dyn Error + 'static)> = Some(&error);
    while let Some(current) = cursor {
        if let Some(restore) = current.downcast_ref::<domain::revision::RestoreRevisionError>() {
            return Ok((restore.clone(), classified));
        }
        cursor = current.source();
    }
    Err(format!("restore failed without a typed restore error: {error}").into())
}

#[test]
fn restore_appends_a_new_head_with_the_old_content_and_digest() -> Result<(), Box<dyn Error>> {
    let fixture = restore_fixture()?;
    let root = fixture.library.path();
    let result = restore(
        &fixture,
        &fixture.resource_id,
        fixture.first.revision_id(),
        fixture.second.revision_id(),
    )?;
    let CommandResult::Mutation {
        outcome:
            MutationOutcome::ResourceCommitted {
                resource_id,
                head_revision_id,
                bundle_digest,
                ..
            },
        ..
    } = result
    else {
        return Err("restore did not commit the Resource".into());
    };
    let restored = head_revision(root, &fixture.resource_id)?;
    assert_eq!(resource_id, fixture.resource_id);
    assert_eq!(*head_revision_id, *restored.revision_id());
    // A new revision, never the old one: the head only moves forward.
    assert_ne!(restored.revision_id(), fixture.first.revision_id());
    assert_ne!(restored.revision_id(), fixture.second.revision_id());
    assert_eq!(restored.bundle_digest, fixture.first.bundle_digest);
    assert_eq!(*bundle_digest, fixture.first.bundle_digest);
    assert_eq!(restored.files, fixture.first.files);
    assert_eq!(restored.name, fixture.first.name);
    assert_eq!(restored.description, fixture.first.description);
    assert_eq!(restored.tags, fixture.first.tags);
    assert_eq!(
        restored.parents.as_slice(),
        std::slice::from_ref(fixture.second.revision_id())
    );
    assert_eq!(
        restored.origin(),
        Some(&RevisionOrigin::Restored {
            from_revision_id: fixture.first.revision_id().clone(),
        })
    );
    assert_eq!(canonical_entrypoint(root, &fixture.resource_id)?, "# First");
    assert_eq!(
        LibraryStore::open(root)?
            .resource_revisions(fixture.resource_id.as_str(), 64)?
            .len(),
        3
    );
    Ok(())
}

#[test]
fn restoring_the_previous_head_undoes_a_restore() -> Result<(), Box<dyn Error>> {
    let fixture = restore_fixture()?;
    let root = fixture.library.path();
    restore(
        &fixture,
        &fixture.resource_id,
        fixture.first.revision_id(),
        fixture.second.revision_id(),
    )?;
    let restored = head_revision(root, &fixture.resource_id)?;
    restore(
        &fixture,
        &fixture.resource_id,
        fixture.second.revision_id(),
        restored.revision_id(),
    )?;
    let undone = head_revision(root, &fixture.resource_id)?;
    assert_eq!(undone.bundle_digest, fixture.second.bundle_digest);
    assert_eq!(undone.name, fixture.second.name);
    assert_eq!(
        undone.parents.as_slice(),
        std::slice::from_ref(restored.revision_id())
    );
    assert_eq!(
        canonical_entrypoint(root, &fixture.resource_id)?,
        "# Second"
    );
    assert_eq!(
        LibraryStore::open(root)?
            .resource_revisions(fixture.resource_id.as_str(), 64)?
            .len(),
        4
    );
    Ok(())
}

#[test]
fn restore_rejects_a_stale_expected_head() -> Result<(), Box<dyn Error>> {
    let fixture = restore_fixture()?;
    let (error, classified) = restore_error(restore(
        &fixture,
        &fixture.resource_id,
        fixture.first.revision_id(),
        fixture.first.revision_id(),
    ))?;
    assert_eq!(
        error,
        domain::revision::RestoreRevisionError::StaleHead {
            resource_id: fixture.resource_id.clone(),
            expected: fixture.first.revision_id().clone(),
            actual: fixture.second.revision_id().clone(),
        }
    );
    assert!(matches!(
        classified,
        engine::errors::RequestError::Stale { .. }
    ));
    assert_eq!(
        head_revision(fixture.library.path(), &fixture.resource_id)?,
        fixture.second
    );
    Ok(())
}

#[test]
fn restore_rejects_a_revision_of_another_resource() -> Result<(), Box<dyn Error>> {
    let fixture = restore_fixture()?;
    let other = fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::CreateResource {
            input: skill_input("Other", "# Other"),
            project_id: None,
            idempotency_key: None,
        },
    })?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource {
            resource_id: other_id,
        },
        ..
    } = other
    else {
        return Err("create did not complete".into());
    };
    let other_head = head_revision(fixture.library.path(), &other_id)?;
    let (error, classified) = restore_error(restore(
        &fixture,
        &fixture.resource_id,
        other_head.revision_id(),
        fixture.second.revision_id(),
    ))?;
    assert_eq!(
        error,
        domain::revision::RestoreRevisionError::WrongResource {
            resource_id: fixture.resource_id.clone(),
            revision_id: other_head.revision_id().clone(),
        }
    );
    assert!(matches!(
        classified,
        engine::errors::RequestError::Invalid { .. }
    ));
    assert_eq!(
        head_revision(fixture.library.path(), &fixture.resource_id)?,
        fixture.second
    );
    Ok(())
}

#[test]
fn restore_rejects_a_resource_with_an_unsaved_draft() -> Result<(), Box<dyn Error>> {
    let fixture = restore_fixture()?;
    let resource = load_test_snapshot(fixture.library.path())?.resources[0].clone();
    let draft = domain::draft::ResourceDraft::try_new(
        storage::test_support::test_id("draft:unsaved"),
        fixture.resource_id.clone(),
        Some(fixture.second.revision_id().clone()),
        resource.bundle_digest.clone(),
        resource.kind,
        resource.name.clone(),
        resource.description.clone(),
        resource.tags.clone(),
        "# Unsaved".into(),
        domain::identifiers::DraftGeneration::try_new(1)?,
        "2026-09-28T00:00:00.000Z".into(),
    )?;
    fixture
        .coordinator
        .execute(LibraryCommand::PersistResourceDraft {
            generation: fixture.coordinator.current_generation()?,
            draft: Box::new(draft),
        })?;
    let (error, _) = restore_error(restore(
        &fixture,
        &fixture.resource_id,
        fixture.first.revision_id(),
        fixture.second.revision_id(),
    ))?;
    assert_eq!(
        error,
        domain::revision::RestoreRevisionError::DraftPending {
            resource_id: fixture.resource_id.clone(),
        }
    );
    assert_eq!(
        head_revision(fixture.library.path(), &fixture.resource_id)?,
        fixture.second
    );
    Ok(())
}

#[test]
fn restore_rejects_a_revision_without_local_content() -> Result<(), Box<dyn Error>> {
    let fixture = restore_fixture()?;
    let mut content = fixture.first.content().clone();
    content.content_available = false;
    content.created_at = "2026-09-28T00:00:00.000Z".into();
    content.parents =
        domain::lineage::RevisionParents::ordinary(fixture.second.revision_id().clone());
    let unavailable = domain::revision::ResourceRevision::seal(content)?;
    let connection = rusqlite::Connection::open(fixture.library.path().join("workspace.db"))?;
    connection.execute(
        "INSERT INTO resource_revisions
         (revision_id, resource_id, bundle_digest, payload_json, created_at_ms,
          publication_order, content_available)
         VALUES (?1, ?2, ?3, ?4, ?5, 99, 0)",
        rusqlite::params![
            unavailable.revision_id().as_str(),
            fixture.resource_id.as_str(),
            unavailable.bundle_digest.as_str(),
            serde_json::to_string(&unavailable)?,
            1_790_553_600_000_i64,
        ],
    )?;
    connection.execute(
        "INSERT INTO revision_parents (child_revision_id, parent_revision_id, ordinal)
         VALUES (?1, ?2, 0)",
        rusqlite::params![
            unavailable.revision_id().as_str(),
            fixture.second.revision_id().as_str(),
        ],
    )?;
    drop(connection);
    let (error, classified) = restore_error(restore(
        &fixture,
        &fixture.resource_id,
        unavailable.revision_id(),
        fixture.second.revision_id(),
    ))?;
    assert_eq!(
        error,
        domain::revision::RestoreRevisionError::ContentUnavailable {
            revision_id: unavailable.revision_id().clone(),
        }
    );
    assert!(matches!(
        classified,
        engine::errors::RequestError::Invalid { .. }
    ));
    Ok(())
}

#[test]
fn revision_files_return_each_revision_content_for_diffing() -> Result<(), Box<dyn Error>> {
    use engine::read_models::RevisionFileContent;
    let fixture = restore_fixture()?;
    let read =
        |revision_id: &domain::identifiers::RevisionId| -> Result<CommandResult, Box<dyn Error>> {
            Ok(fixture
                .coordinator
                .execute(LibraryCommand::ReadRevisionFiles {
                    generation: fixture.coordinator.current_generation()?,
                    resource_id: fixture.resource_id.clone(),
                    revision_id: revision_id.clone(),
                })?)
        };
    let CommandResult::RevisionFiles { files: first } = read(fixture.first.revision_id())? else {
        return Err("revision files read did not complete".into());
    };
    assert_eq!(first.resource_id, fixture.resource_id);
    assert_eq!(first.revision_id, *fixture.first.revision_id());
    assert_eq!(first.bundle_digest, fixture.first.bundle_digest);
    assert_eq!(first.files.len(), 1);
    assert_eq!(first.files[0].relative_path, "SKILL.md");
    assert_eq!(first.files[0].digest, fixture.first.files[0].digest);
    assert_eq!(
        first.files[0].content,
        RevisionFileContent::Text("# First".into())
    );
    let CommandResult::RevisionFiles { files: second } = read(fixture.second.revision_id())? else {
        return Err("revision files read did not complete".into());
    };
    assert_eq!(
        second.files[0].content,
        RevisionFileContent::Text("# Second".into())
    );

    let unknown = fixture
        .coordinator
        .execute(LibraryCommand::ReadRevisionFiles {
            generation: fixture.coordinator.current_generation()?,
            resource_id: fixture.resource_id.clone(),
            revision_id: storage::test_support::test_id("sha256:unknown"),
        });
    let Err(error) = unknown else {
        return Err("an unknown revision must not be read".into());
    };
    assert_eq!(
        engine::errors::FailureClass::from_coordinator(&error),
        engine::errors::FailureClass::NotFound
    );
    Ok(())
}

/// A version's changes compare it with the version before it, line by line; the first version
/// compares with nothing, so its files are all new.
#[test]
fn revision_changes_compare_a_version_with_the_one_before_it() -> Result<(), Box<dyn Error>> {
    use engine::revision_changes::{ChangedLine, ContentChanges, FilePresence};
    let fixture = restore_fixture()?;
    let read = |revision_id: &domain::identifiers::RevisionId| -> Result<_, Box<dyn Error>> {
        match fixture
            .coordinator
            .execute(LibraryCommand::ReadRevisionChanges {
                generation: fixture.coordinator.current_generation()?,
                resource_id: fixture.resource_id.clone(),
                revision_id: revision_id.clone(),
            })? {
            CommandResult::RevisionChanges { changes } => Ok(*changes),
            _ => Err("revision changes read did not complete".into()),
        }
    };
    let second = read(fixture.second.revision_id())?;
    assert_eq!(second.base.as_ref(), Some(fixture.first.revision_id()));
    assert_eq!(second.files.len(), 1);
    assert_eq!(second.files[0].path, "SKILL.md");
    assert_eq!(second.files[0].presence, FilePresence::Kept);
    let ContentChanges::Text(text) = &second.files[0].content else {
        return Err("SKILL.md is text".into());
    };
    assert_eq!((text.added, text.removed), (1, 1));
    assert_eq!(
        text.lines,
        [
            ChangedLine::Removed("# First".into()),
            ChangedLine::Added("# Second".into())
        ]
    );

    let first = read(fixture.first.revision_id())?;
    assert_eq!(first.base, None);
    assert_eq!(first.files[0].presence, FilePresence::Added);
    Ok(())
}

#[test]
fn revision_files_reject_a_revision_of_another_resource() -> Result<(), Box<dyn Error>> {
    let fixture = restore_fixture()?;
    let other = fixture.coordinator.execute(LibraryCommand::Mutate {
        generation: fixture.coordinator.current_generation()?,
        mutation: LibraryMutation::CreateResource {
            input: skill_input("Other", "# Other"),
            project_id: None,
            idempotency_key: None,
        },
    })?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = other
    else {
        return Err("create did not complete".into());
    };
    let result = fixture
        .coordinator
        .execute(LibraryCommand::ReadRevisionFiles {
            generation: fixture.coordinator.current_generation()?,
            resource_id,
            revision_id: fixture.first.revision_id().clone(),
        });
    let Err(error) = result else {
        return Err("another Resource's revision must not be read".into());
    };
    assert_eq!(
        engine::errors::FailureClass::from_coordinator(&error),
        engine::errors::FailureClass::Invalid
    );
    Ok(())
}

/// Linking a same-name native copy to an existing Resource keeps the Library's bytes (variants
/// keep their own baseline) and only changes machine-local sources, so it appends no revision:
/// nothing in history may claim a change adopted from that Harness.
#[test]
fn linking_a_differing_native_copy_records_no_harness_change() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home_dir = tempdir()?;
    let home = home_dir.path().canonicalize()?;
    let environment = HarnessEnvironment::for_home(home.as_path());
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone()),
        CoordinatorConfig::default(),
    );
    let created = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::CreateResource {
            input: skill_input("Code Review", "# Library version\n"),
            project_id: None,
            idempotency_key: None,
        },
    })?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = created
    else {
        return Err("create did not complete".into());
    };
    let before = load_test_snapshot(library.path())?.resources[0].clone();

    let native_skill = home.join(".claude/skills/code-review");
    fs::create_dir_all(&native_skill)?;
    fs::write(
        native_skill.join("SKILL.md"),
        "---\nname: code-review\ndescription: Review a diff for correctness bugs.\n---\n\nRead the diff and list bugs, most severe first.\n",
    )?;
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: discover_native_resources(&environment, &[])?
                .candidates
                .into_boxed_slice(),
        },
    })?;

    let linked = load_test_snapshot(library.path())?;
    assert_eq!(
        linked.resources.len(),
        1,
        "the copy joins the same-name Resource: {:?}",
        linked
            .resources
            .iter()
            .map(|resource| (&resource.name, &resource.slug, resource.kind))
            .collect::<Vec<_>>()
    );
    let linked = &linked.resources[0];
    assert_eq!(linked.id, resource_id.as_str());
    assert_ne!(linked.sources, [] as [domain::resource::NativeSourceRef; 0]);
    // Linking never replaces canonical bytes.
    assert_eq!(linked.bundle_digest, before.bundle_digest);
    let origins = revision_origins(library.path(), resource_id.as_str())?;
    assert_eq!(
        origins,
        vec![Some(RevisionOrigin::EditedInKitling)],
        "linking appended a revision or labelled one as adopted from the Harness"
    );
    Ok(())
}

/// Full Version history reads (`include_unpublished: true`) include saved harness copies, while
/// published-only and `limit: 1` head reads exclude them.
#[test]
fn history_reads_include_saved_copies_while_published_reads_exclude_them()
-> Result<(), Box<dyn Error>> {
    use domain::harness::HarnessId;
    use domain::resource::{
        NativeSourceRef, RepresentationFormat, Scope, SourceOwnership, SourceStatus,
    };
    use storage::authoring::{AdoptedResourceFile, ResourceAuthoring, SavedCopyOutcome};

    let fixture = restore_fixture()?;
    let root = fixture.library.path();
    let source = NativeSourceRef {
        id: "source-cursor".into(),
        harness: HarnessId::Cursor,
        scope: Scope::User,
        project_id: None,
        logical_path: "~/.cursor/skills/restorable".into(),
        real_path: "/Users/ada/.cursor/skills/restorable".into(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: "bundle".into(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    };
    let SavedCopyOutcome::Saved(saved) = ResourceAuthoring::default().save_copy_revision(
        root,
        &fixture.resource_id,
        fixture.second.revision_id(),
        (&source, HarnessId::Cursor),
        vec![AdoptedResourceFile {
            relative_path: "SKILL.md".into(),
            content: b"# Cursor's copy\n".to_vec(),
            executable: false,
            media_type: "text/markdown".into(),
        }],
    )?
    else {
        return Err("expected a saved copy revision".into());
    };

    let read = |limit,
                include_unpublished|
     -> Result<Vec<domain::revision::ResourceRevision>, Box<dyn Error>> {
        match fixture
            .coordinator
            .execute(LibraryCommand::ReadResourceRevisions {
                generation: fixture.coordinator.current_generation()?,
                resource_id: fixture.resource_id.clone(),
                limit,
                include_unpublished,
            })? {
            CommandResult::Revisions { revisions, .. } => Ok(revisions),
            _ => Err("revision read did not complete".into()),
        }
    };

    // Published-only head read (`limit: 1`) and published list exclude saved copies.
    let head_only = read(1, false)?;
    assert_eq!(head_only.len(), 1);
    assert_eq!(head_only[0].revision_id(), fixture.second.revision_id());
    assert!(!head_only[0].is_saved_copy());

    let published = read(32, false)?;
    assert_eq!(
        published
            .iter()
            .map(domain::revision::ResourceRevision::revision_id)
            .collect::<Vec<_>>(),
        [fixture.second.revision_id(), fixture.first.revision_id()]
    );

    // Full history includes the saved copy marked `is_saved_copy()`.
    let full = read(32, true)?;
    assert_eq!(
        full.iter()
            .map(|revision| (revision.revision_id(), revision.is_saved_copy()))
            .collect::<Vec<_>>(),
        [
            (saved.revision_id(), true),
            (fixture.second.revision_id(), false),
            (fixture.first.revision_id(), false),
        ]
    );
    Ok(())
}
