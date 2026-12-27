//! Creating, updating, importing, and validating resources.

use super::*;
use crate::library_store::AwaitedDelivery;
use domain::inputs::CreateResourceInput;

#[test]
fn harness_instructions_keep_scope_and_identity_after_edit_and_reload()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = ResourceAuthoring::default();
    let codex = service.create_harness_instruction(
        &crate::test_support::NoPermissionRules,
        root.path(),
        domain::harness::HarnessId::Codex,
        "Explain changes clearly.".into(),
    )?;
    let cursor = service.create_harness_instruction(
        &crate::test_support::NoPermissionRules,
        root.path(),
        domain::harness::HarnessId::Cursor,
        "Explain changes clearly.".into(),
    )?;
    assert_ne!(
        codex.id, cursor.id,
        "identical text must not share instruction identity"
    );
    let updated = service.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput::of(&codex, "Run relevant tests."),
    )?;
    assert_eq!(
        updated
            .instruction
            .as_ref()
            .and_then(|config| config.harness),
        Some(domain::harness::HarnessId::Codex)
    );
    let mut store = LibraryStore::open(root.path())?;
    let model = store.read_model(&AwaitedDelivery::Nothing, None)?;
    let codex_entry = model
        .global_instructions
        .iter()
        .find(|entry| entry.id == codex.id)
        .ok_or("missing Codex instructions")?;
    let cursor_entry = model
        .global_instructions
        .iter()
        .find(|entry| entry.id == cursor.id)
        .ok_or("missing Cursor instructions")?;
    assert_eq!(
        codex_entry.harnesses,
        vec![domain::harness::HarnessId::Codex]
    );
    assert_eq!(
        store
            .resource(&codex.id)?
            .ok_or("missing Codex resource")?
            .entrypoint_content,
        "Run relevant tests."
    );
    assert_eq!(
        cursor_entry.harnesses,
        vec![domain::harness::HarnessId::Cursor]
    );
    assert_eq!(
        store
            .resource(&cursor.id)?
            .ok_or("missing Cursor resource")?
            .entrypoint_content,
        "Explain changes clearly."
    );
    assert_eq!(
        updated.instruction.as_ref().map(|config| config.placement),
        Some(domain::resource::InstructionPlacement::User)
    );
    Ok(())
}

#[test]
fn first_authoring_write_accepts_an_empty_bootstrapped_library_database()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let store = LibraryStore::open(root.path())?;
    drop(store);
    let service = author(&["resource-1", "tx-1"]);
    let created = service.create_resource(root.path(), skill_input("Bootstrapped", "# New\n"))?;
    assert_eq!(created.id, "resource-1");
    Ok(())
}

#[test]
fn create_update_and_import_are_readable_from_authoritative_sqlite()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1", "tx-2", "resource-2", "tx-3"]);
    let created = service.create_resource(
        root.path(),
        CreateResourceInput {
            tags: vec![" local ".to_owned(), String::new()],
            ..skill_input(" Example Skill ", "# Original\n\nBody")
        },
    )?;
    assert_eq!(created.id, "resource-1");
    assert_eq!(created.slug, "example-skill");
    assert_eq!(
        created.description, "",
        "no description is made up from the name"
    );
    assert_eq!(created.tags, vec!["local"]);
    assert_eq!(created.created_at, "2026-08-08T12:34:56.789Z");
    assert_eq!(created.files.len(), 1);
    assert_eq!(created.files[0].relative_path, "SKILL.md");
    assert_eq!(created.files[0].digest, digest(b"# Original\n\nBody"));

    let loaded = load_authority_snapshot(root.path())?;
    assert_eq!(loaded.resources[0], created);
    let canonical = crate::load_resource_files(root.path(), &created)?;
    assert_eq!(canonical.files().len(), 1);
    assert_eq!(canonical.files()[0].content, b"# Original\n\nBody");
    assert!(!root.path().join(crate::STATE_FILE).exists());

    let updated = service.update_resource(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: created.id.clone(),
            name: "Renamed Skill".to_owned(),
            description: " Updated ".to_owned(),
            content: "# Updated\n".to_owned(),
            tags: vec!["edited".to_owned()],
        },
        &domain::lineage::Precondition::Head(head_revision_id(root.path(), &created.id)?),
    )?;
    assert_eq!(updated.created_at, created.created_at);
    assert_eq!(updated.entrypoint_content, "# Updated\n");
    assert_eq!(load_authority_snapshot(root.path())?.resources[0], updated);

    let import_path = root.path().join("agent.mdc");
    fs::write(&import_path, "# Imported Agent\n\nInstructions\n")?;
    let imported = service.import_resource(
        root.path(),
        ImportResourceInput {
            path: import_path.display().to_string(),
        },
    )?;
    assert_eq!(imported.kind, ResourceKind::Agent);
    assert_eq!(imported.origin, ResourceOrigin::ImportedFromFile);
    assert_eq!(imported.entrypoint_path, "AGENT.md");
    assert_eq!(load_authority_snapshot(root.path())?.resources[0], imported);
    Ok(())
}

#[test]
fn imported_revision_origin_records_no_machine_path() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let downloads = tempdir()?;
    let import_path = downloads.path().join("review.md");
    fs::write(&import_path, "# Review\n\nInstructions\n")?;
    let imported = ResourceAuthoring::default().import_resource(
        root.path(),
        ImportResourceInput {
            path: import_path.display().to_string(),
        },
    )?;
    assert_eq!(
        crate::test_support::revision_origins(root.path(), &imported.id)?,
        vec![Some(domain::revision::RevisionOrigin::AdoptedFromSource {
            path: "review.md".to_owned()
        })]
    );
    Ok(())
}

#[test]
fn non_ascii_names_persist_resources_with_distinct_fallback_slugs()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1", "resource-2", "tx-2"]);
    let created = service.create_resource(root.path(), skill_input("你好", "content"))?;
    let emoji = service.create_resource(root.path(), skill_input("💤💤", "content"))?;
    assert_eq!(created.name, "你好");
    assert_ne!(emoji.slug, created.slug);
    let persisted = load_authority_snapshot(root.path())?.resources;
    assert_eq!(persisted.len(), 2);
    assert_ne!(persisted[0].slug, persisted[1].slug);
    Ok(())
}

#[test]
fn rejects_invalid_names_and_stale_updates_without_writing()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1", "tx-unused"]);
    assert!(matches!(
        service.create_resource(root.path(), skill_input(" x ", "content")),
        Err(AuthoringError::Validation(_))
    ));
    assert!(!root.path().join(crate::STATE_FILE).exists());

    let created = service.create_resource(root.path(), skill_input("Valid Skill", "original"))?;
    let before = load_authority_snapshot(root.path())?;
    let result = service.update_resource(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: created.id.clone(),
            name: "Valid Skill".to_owned(),
            description: String::new(),
            content: "replacement".to_owned(),
            tags: Vec::new(),
        },
        &domain::lineage::Precondition::Head(crate::test_support::test_id::<RevisionId>(
            "stale-revision",
        )),
    );
    assert!(matches!(result, Err(AuthoringError::Conflict(_))));
    assert_eq!(load_authority_snapshot(root.path())?, before);
    assert!(!root.path().join(crate::STATE_FILE).exists());
    Ok(())
}

#[test]
fn metadata_only_updates_reject_a_stale_revision_head() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1", "tx-2", "tx-3"]);
    let created = service.create_resource(root.path(), skill_input("Head Guard", "original"))?;
    let stale_head = head_revision_id(root.path(), &created.id)?;

    let first = service.update_resource(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: created.id.clone(),
            name: created.name.clone(),
            description: "first metadata update".to_owned(),
            content: created.entrypoint_content.clone(),
            tags: created.tags.clone(),
        },
        &domain::lineage::Precondition::Head(stale_head.clone()),
    )?;
    let second = service.update_resource(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: created.id.clone(),
            name: created.name.clone(),
            description: "stale metadata update".to_owned(),
            content: created.entrypoint_content.clone(),
            tags: created.tags.clone(),
        },
        &domain::lineage::Precondition::Head(stale_head.clone()),
    );

    assert!(matches!(second, Err(AuthoringError::Conflict(_))));
    assert_eq!(load_authority_snapshot(root.path())?.resources[0], first);
    assert_ne!(head_revision_id(root.path(), &created.id)?, stale_head);
    Ok(())
}

#[test]
fn single_resource_commit_leaves_unrelated_revision_history_untouched()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1", "resource-2", "tx-2", "tx-3"]);
    let first = service.create_resource(root.path(), skill_input("First Skill", "first"))?;
    let second = service.create_resource(root.path(), skill_input("Second Skill", "second"))?;
    let updated = service.update_resource(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: first.id.clone(),
            name: first.name.clone(),
            description: "updated only one resource".to_owned(),
            content: first.entrypoint_content.clone(),
            tags: first.tags.clone(),
        },
        &domain::lineage::Precondition::Head(head_revision_id(root.path(), &first.id)?),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    let first_id = ResourceId::try_new(first.id.clone())?;
    let second_id = ResourceId::try_new(second.id.clone())?;
    assert_eq!(store.resource_revisions(first_id.as_str(), 10)?.len(), 2);
    assert_eq!(store.resource_revisions(second_id.as_str(), 10)?.len(), 1);
    assert_eq!(
        load_authority_snapshot(root.path())?
            .resources
            .into_iter()
            .find(|resource| resource.id == updated.id),
        Some(updated)
    );
    Ok(())
}

#[test]
fn tags_are_kept_out_of_version_history() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1", "tx-2", "tx-3", "tx-4", "tx-5"]);
    let created = service.create_resource(root.path(), skill_input("Tagged Skill", "first"))?;
    let id = ResourceId::try_new(created.id.clone())?;
    let first_head = head_revision_id(root.path(), &created.id)?;
    let edit = |content: &str, tags: &[&str]| UpdateResourceInput {
        tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        ..UpdateResourceInput::of(&created, content.to_owned())
    };
    let versions = || -> Result<usize, Box<dyn std::error::Error>> {
        Ok(LibraryStore::open(root.path())?
            .resource_revisions(id.as_str(), 10)?
            .len())
    };

    let tagged = service.update_resource_at_current_head(
        root.path(),
        edit(&created.entrypoint_content, &["imported"]),
    )?;
    assert_eq!(tagged.tags, ["imported"]);
    assert_eq!(head_revision_id(root.path(), &created.id)?, first_head);
    assert_eq!(versions()?, 1);
    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].tags,
        ["imported"]
    );

    service.update_resource_at_current_head(root.path(), edit("second", &["imported"]))?;
    service.update_resource_at_current_head(root.path(), edit("second", &["review"]))?;
    assert_eq!(versions()?, 2);
    let head = head_revision_id(root.path(), &created.id)?;
    let restored = service.restore_revision(root.path(), &id, &first_head, &head)?;
    assert_eq!(restored.entrypoint_content, created.entrypoint_content);
    assert_eq!(restored.tags, ["review"]);
    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].tags,
        ["review"]
    );
    assert_eq!(versions()?, 3);
    Ok(())
}

#[test]
fn metadata_commit_publishes_authority_only() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    author(&["resource-1", "tx-1"])
        .create_resource(root.path(), skill_input("Replacement Guard", "original"))?;
    let mut snapshot = load_authority_snapshot(root.path())?;
    let resource = &mut snapshot.resources[0];
    resource.update_metadata(
        resource.name.clone(),
        resource.slug.to_string(),
        "local typed update".into(),
        resource.tags.clone(),
    )?;

    commit_metadata(
        &mut LibraryWriteSession::acquire(root.path())?,
        &snapshot,
        &RevisionOrigins::default(),
    )?;
    assert_eq!(
        load_authority_snapshot(root.path())?.resources[0].description,
        "local typed update"
    );
    assert!(!root.path().join(crate::STATE_FILE).exists());
    Ok(())
}

#[test]
fn a_one_resource_change_reads_no_other_resource() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let project = tempdir()?;
    let service = author(&["resource-1", "tx-1", "resource-2", "tx-2", "project-1"]);
    let tagged = service.create_resource(root.path(), skill_input("Tagged", "# Tagged\n"))?;
    service.create_resource(root.path(), skill_input("Other", "# Other\n"))?;
    let _ = crate::test_support::take_verified_bundles();

    service.change_tags(
        root.path(),
        &engine::mutations::TagChange::Add {
            tag: "review".into(),
            resource_ids: vec![tagged.id.clone()],
        },
    )?;
    assert_eq!(
        crate::test_support::take_verified_bundles(),
        [tagged.id.to_string()]
    );

    service.add_project(
        root.path(),
        AddProjectInput {
            name: "Project".into(),
            path: project.path().display().to_string(),
        },
    )?;
    assert_eq!(
        crate::test_support::take_verified_bundles(),
        [] as [String; 0]
    );

    let snapshot = load_authority_snapshot(root.path())?;
    let tags = |name: &str| {
        snapshot
            .resources
            .iter()
            .find(|resource| resource.name == name)
            .map(|resource| resource.tags.clone())
    };
    assert_eq!(tags("Tagged"), Some(vec!["review".to_owned()]));
    assert_eq!(tags("Other"), Some(Vec::new()));
    assert_eq!(snapshot.projects.len(), 1);
    Ok(())
}

#[test]
fn a_missing_file_comes_back_from_the_current_version_before_another_change()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-emptied", "tx-1"]);
    let emptied = service.create_resource(root.path(), skill_input("Emptied", "# Emptied\n"))?;
    let snapshot = load_authority_snapshot(root.path())?;
    let entrypoint = canonical_entrypoint(root.path(), &emptied);
    let commit = || {
        commit_metadata(
            &mut LibraryWriteSession::acquire(root.path())?,
            &snapshot,
            &RevisionOrigins::default(),
        )
    };

    fs::remove_file(&entrypoint)?;
    commit()?;
    assert_eq!(
        fs::read_to_string(&entrypoint)?,
        emptied.entrypoint_content,
        "the pinned bytes are back"
    );

    // A file that is there but differs is the person's to decide about.
    fs::write(&entrypoint, "# Changed outside Kitling\n")?;
    let refused = commit();
    assert!(
        matches!(
            &refused,
            Err(AuthoringError::Library(LibraryError::SizeMismatch { .. }))
        ),
        "{refused:?}"
    );
    assert_eq!(
        fs::read_to_string(&entrypoint)?,
        "# Changed outside Kitling\n"
    );
    Ok(())
}

#[test]
fn going_back_to_a_version_replaces_a_damaged_bundle() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "tx-1", "tx-2", "tx-3"]);
    let created = service.create_resource(root.path(), skill_input("Damaged", "first"))?;
    let id = ResourceId::try_new(created.id.clone())?;
    let first = head_revision_id(root.path(), &created.id)?;
    service.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput::of(&created, "second"),
    )?;
    let head = head_revision_id(root.path(), &created.id)?;
    let entrypoint = canonical_entrypoint(root.path(), &created);
    fs::write(&entrypoint, "damaged by another program")?;

    let restored = service.restore_revision(root.path(), &id, &first, &head)?;

    assert_eq!(restored.entrypoint_content, created.entrypoint_content);
    assert_eq!(fs::read_to_string(&entrypoint)?, created.entrypoint_content);
    Ok(())
}

fn canonical_entrypoint(root: &Path, resource: &Resource) -> PathBuf {
    root.join(RESOURCES_DIR)
        .join(&resource.id)
        .join(CANONICAL_DIR)
        .join(&resource.entrypoint_path)
}

fn tamper_preserving_stat(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    let metadata = fs::metadata(path)?;
    let modified = metadata.modified()?;
    let len = usize::try_from(metadata.len())?;
    let mut file = fs::OpenOptions::new().write(true).open(path)?;
    file.write_all(&vec![b'x'; len])?;
    file.set_times(fs::FileTimes::new().set_modified(modified))?;
    file.sync_all()?;
    Ok(())
}

#[test]
fn writes_do_not_rehydrate_unrelated_resources() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let project = tempdir()?;
    let service = author(&[
        "resource-edited",
        "tx-1",
        "resource-unrelated",
        "tx-2",
        "project-1",
        "project-2",
        "tx-3",
    ]);
    let edited = service.create_resource(root.path(), skill_input("Edited", "# Edited\n"))?;
    let unrelated =
        service.create_resource(root.path(), skill_input("Unrelated", "# Unrelated\n"))?;
    service.add_project(
        root.path(),
        AddProjectInput {
            name: "First".into(),
            path: project.path().display().to_string(),
        },
    )?;
    tamper_preserving_stat(
        &root
            .path()
            .join(RESOURCES_DIR)
            .join(&unrelated.id)
            .join(CANONICAL_DIR)
            .join(&unrelated.entrypoint_path),
    )?;

    let second_project = tempdir()?;
    service.add_project(
        root.path(),
        AddProjectInput {
            name: "Second".into(),
            path: second_project.path().display().to_string(),
        },
    )?;
    let updated = service.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: edited.id.clone(),
            name: "Edited".into(),
            description: String::new(),
            content: "# Edited again\n".into(),
            tags: Vec::new(),
        },
    )?;
    assert_eq!(updated.entrypoint_content, "# Edited again\n");
    let hydrated = load_authority_snapshot(root.path());
    assert!(
        matches!(&hydrated, Err(LibraryError::DigestMismatch { path })
            if path.ends_with("resources/resource-unrelated/canonical/SKILL.md")),
        "{hydrated:?}"
    );
    Ok(())
}

#[test]
fn editing_the_description_rewrites_skill_frontmatter() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = ResourceAuthoring::default();
    let created = service.create_resource(
        root.path(),
        CreateResourceInput {
            description: "Checks diffs".to_owned(),
            ..skill_input(
                "Review",
                "---\nname: stale\nlicense: 'MIT'\ndescription: Stale\n---\n\n# Review\n",
            )
        },
    )?;
    assert_eq!(
        created.entrypoint_content,
        "---\nname: review\nlicense: 'MIT'\ndescription: Checks diffs\n---\n\n# Review\n"
    );

    let updated = service.update_resource(
        root.path(),
        UpdateResourceInput {
            invocation_policy: created.invocation_policy,
            id: created.id.clone(),
            name: "Review".to_owned(),
            description: "Checks diffs: carefully".to_owned(),
            content: "# Review\n\nRead every line.".to_owned(),
            tags: Vec::new(),
        },
        &domain::lineage::Precondition::Head(head_revision_id(root.path(), &created.id)?),
    )?;
    let expected = "---\nname: review\nlicense: 'MIT'\ndescription: \"Checks diffs: carefully\"\n---\n\n# Review\n\nRead every line.\n";
    assert_eq!(updated.entrypoint_content, expected);
    assert_ne!(updated.bundle_digest, created.bundle_digest);
    let canonical = crate::load_resource_files(root.path(), &updated)?;
    assert_eq!(canonical.files()[0].content, expected.as_bytes());
    Ok(())
}

#[test]
fn deleting_a_resource_leaves_every_other_resource_untouched()
-> Result<(), Box<dyn std::error::Error>> {
    let library = tempdir()?;
    let service = author(&["kept-1", "tx-1", "doomed-1", "tx-2", "tx-3"]);
    let kept = service.create_resource(library.path(), skill_input("Kept", "# Kept\n"))?;
    let doomed = service.create_resource(library.path(), skill_input("Doomed", "# Doomed\n"))?;
    let kept_file = library
        .path()
        .join("resources")
        .join(&kept.id)
        .join("canonical")
        .join(&kept.entrypoint_path);
    fs::write(&kept_file, "# Damaged\n")?;
    let kept_row = |store: &LibraryStore| store.resource_metadata(kept.id.as_str());
    let before = kept_row(&LibraryStore::open(library.path())?)?;

    let removed = LibraryWriteSession::acquire(library.path())?
        .remove_canonical_resource(&doomed.id, &doomed.bundle_digest)?;

    assert_eq!(
        removed
            .resources
            .iter()
            .map(|resource| resource.id.as_str())
            .collect::<Vec<_>>(),
        [kept.id.as_str()]
    );
    let store = LibraryStore::open(library.path())?;
    assert_eq!(
        kept_row(&store)?,
        before,
        "the kept Resource's row is as it was"
    );
    assert!(store.resource_metadata(doomed.id.as_str())?.is_none());
    assert!(
        !library.path().join("resources").join(&doomed.id).exists(),
        "the deleted Resource's files are gone"
    );
    assert_eq!(fs::read_to_string(&kept_file)?, "# Damaged\n");
    assert!(
        matches!(
            store.resource_with_files(kept.id.as_str()),
            Err(crate::LibraryError::SizeMismatch { .. })
        ),
        "reading the damaged Resource still finds the damage"
    );
    Ok(())
}
