//! Native adoption and source delivery.

use super::*;

#[test]
fn adoption_preserves_nested_executable_files_across_reopen_and_export()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut input = adopted_input("Nested Skill", "# Nested\n", "nested-source");
    let script = b"#!/bin/sh\nprintf nested\n";
    input.files.push(AdoptedResourceFile {
        relative_path: "scripts/nested/run.sh".into(),
        content: script.to_vec(),
        executable: true,
        media_type: "text/x-shellscript".into(),
    });
    let resource = ResourceAuthoring::default().adopt_native_resource(root.path(), input)?;
    recover_authoring(root.path())?;
    let reopened = LibraryStore::open(root.path())?;
    let resource_id = domain::identifiers::ResourceId::try_new(resource.id.clone())?;
    let head = reopened
        .resource_head(&resource_id)?
        .ok_or("missing head")?;
    reopened.materialize_revision(&resource.id, head.revision_id.as_str())?;
    let export_parent = tempdir()?;
    let package = export_parent.path().join("export");
    export_portable_package(root.path(), &package)?;
    let path = package
        .join(RESOURCES_DIR)
        .join(&resource.id)
        .join("canonical/scripts/nested/run.sh");
    assert_eq!(fs::read(&path)?, script);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o111, 0o111);
    }
    Ok(())
}

#[test]
fn adoption_copies_native_bytes_and_merges_exact_sources_idempotently()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["adopted-resource"]);
    let files = vec![
        AdoptedResourceFile {
            relative_path: "SKILL.md".into(),
            content: b"---\nname: Review\ndescription: Review code\n---\n\n# Review\n".to_vec(),
            executable: false,
            media_type: "text/markdown".into(),
        },
        AdoptedResourceFile {
            relative_path: "native-settings.json".into(),
            content: vec![0, 159, 146, 150],
            executable: false,
            media_type: "application/json".into(),
        },
    ];
    let source = |id: &str, path: &str| source_ref(id, HarnessId::Cursor, path);
    let adopted = service.adopt_native_resource(
        root.path(),
        AdoptedResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            instruction: None,
            name: "Review".into(),
            description: "Review code".into(),
            kind: ResourceKind::Skill,
            format: RepresentationFormat::AgentSkill,
            entrypoint_path: "SKILL.md".into(),
            files: files.clone(),
            sources: vec![source("cursor-review", "/native/review")],
            linked_resource_id: None,
            delivered_command_harness: None,
            declared: domain::discovery::DeclaredMetadata::default(),
        },
    )?;
    assert_eq!(adopted.origin, ResourceOrigin::AdoptedFromHarness);
    assert!(adopted.tags.is_empty());
    assert_eq!(adopted.sources[0].status, SourceStatus::InSync);
    assert_eq!(adopted.sources[0].adopted_digest, adopted.bundle_digest);
    assert_eq!(
        crate::load_resource_files(root.path(), &adopted)?.files()[0].content,
        files[0].content
    );
    assert_eq!(
        crate::load_resource_files(root.path(), &adopted)?.files()[1].content,
        files[1].content
    );

    let merged = service.adopt_native_resource(
        root.path(),
        AdoptedResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            instruction: None,
            name: "Review".into(),
            description: "Review code".into(),
            kind: ResourceKind::Skill,
            format: RepresentationFormat::AgentSkill,
            entrypoint_path: "SKILL.md".into(),
            files,
            sources: vec![source("claude-review", "/native/review-copy")],
            linked_resource_id: None,
            delivered_command_harness: None,
            declared: domain::discovery::DeclaredMetadata::default(),
        },
    )?;
    assert_eq!(merged.id, adopted.id);
    assert_eq!(merged.sources.len(), 2);
    assert_eq!(load_authority_snapshot(root.path())?.resources[0], merged);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn source_delivery_updates_source_baseline_without_changing_canonical_resource()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["adopted-resource", "resource-revision"]);
    let original = adopted_input("Review", "# Original\n", "cursor-review");
    let adopted = service.adopt_native_resource(root.path(), original)?;
    let updated = service.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: adopted.invocation_policy,
            id: adopted.id.clone(),
            name: adopted.name.clone(),
            description: adopted.description.clone(),
            content: "# Delivered\n".into(),
            tags: adopted.tags.clone(),
        },
    )?;
    let canonical = crate::load_resource_files(root.path(), &updated)?;
    let delivery_files = canonical
        .files()
        .iter()
        .map(|file| AdoptedResourceFile {
            relative_path: file.relative_path.clone(),
            content: file.content.clone(),
            executable: file.executable,
            media_type: file.media_type.clone(),
        })
        .collect::<Vec<_>>();
    let legacy_artifact_root = updated.sources[0].real_path.clone();
    let mut with_legacy_receipt = load_authority_snapshot(root.path())?;
    with_legacy_receipt
        .targets
        .push(domain::installation::HarnessTarget {
            id: crate::test_support::test_id("legacy-target"),
            harness: domain::harness::HarnessId::Cursor,
            scope: domain::resource::Scope::User,
            label: "Legacy Cursor".into(),
            root_path: legacy_artifact_root.clone(),
            install_roots: domain::installation::ResourceInstallRoots::default(),
            project_id: None,
            available: true,
        });
    with_legacy_receipt
        .installation_receipts
        .push(InstallationReceipt {
            id: crate::test_support::test_id("legacy-receipt"),
            resource_id: updated.id.clone(),
            target_id: crate::test_support::test_id("legacy-target"),
            harness: domain::harness::HarnessId::Cursor,
            scope: domain::resource::Scope::User,
            target_label: "Legacy Cursor".into(),
            absolute_path: format!("{legacy_artifact_root}/SKILL.md"),
            artifact_root: legacy_artifact_root,
            digest: "legacy-digest".into(),
            files: Vec::new(),
            installed_at: "2026-08-08T12:34:56.789Z".into(),
            status: domain::installation::InstallationStatus::InSync,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        });
    commit_metadata(
        &mut LibraryWriteSession::acquire(root.path())?,
        &with_legacy_receipt,
        &RevisionOrigins::default(),
    )?;
    let mut session = LibraryWriteSession::acquire(root.path())?;
    session.record_source_delivery(
        &updated.id,
        &updated.bundle_digest,
        &[updated.sources[0].id.clone()],
        &delivery_files,
    )?;
    drop(session);

    let delivered_snapshot = load_authority_snapshot(root.path())?;
    let delivered = delivered_snapshot.resources[0].clone();
    assert_eq!(delivered.name, updated.name);
    assert_eq!(delivered.description, updated.description);
    assert_eq!(delivered.entrypoint_path, updated.entrypoint_path);
    assert_eq!(delivered.entrypoint_content, updated.entrypoint_content);
    assert_eq!(delivered.bundle_digest, updated.bundle_digest);
    assert_eq!(delivered.files, updated.files);
    assert_eq!(delivered.updated_at, updated.updated_at);
    assert_eq!(delivered.sources[0].adopted_digest, delivered.bundle_digest);
    assert_eq!(
        delivered.sources[0].delivered_bundle_digest.as_deref(),
        Some(updated.bundle_digest.as_str())
    );
    assert_eq!(delivered.sources[0].status, SourceStatus::InSync);
    assert!(delivered_snapshot.installation_receipts.is_empty());

    let head_after_delivery = head_revision_id(root.path(), &delivered.id)?;
    let mut session = LibraryWriteSession::acquire(root.path())?;
    session.record_source_delivery(
        &delivered.id,
        &delivered.bundle_digest,
        &[delivered.sources[0].id.clone()],
        &delivery_files,
    )?;
    drop(session);
    assert_eq!(
        head_revision_id(root.path(), &delivered.id)?,
        head_after_delivery
    );
    Ok(())
}

#[test]
fn adoption_batch_uses_one_evolving_snapshot_and_one_publication()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "resource-2", "tx-1"]);
    let outcomes = service.adopt_native_resources(
        root.path(),
        vec![
            adopted_input("Review", "# Review\n", "cursor-review"),
            adopted_input("x", "# Invalid\n", "cursor-invalid"),
            adopted_input("Review", "# Review\n", "claude-review"),
            adopted_input("Explain", "# Explain\n", "cursor-explain"),
        ],
    )?;

    assert_eq!(outcomes.len(), 4);
    assert!(outcomes[0].is_ok());
    assert!(matches!(outcomes[1], Err(AuthoringError::Validation(_))));
    assert!(outcomes[2].is_ok());
    assert!(outcomes[3].is_ok());
    let snapshot = load_authority_snapshot(root.path())?;
    assert_eq!(snapshot.resources.len(), 2);
    let review = snapshot
        .resources
        .iter()
        .find(|resource| resource.name == "Review")
        .ok_or("review resource missing")?;
    assert_eq!(review.sources.len(), 2);
    assert_eq!(
        LibraryStore::open(root.path())?.authoritative_operation_id()?,
        Some("tx-1".into())
    );
    assert!(!root.path().join(JOURNAL_FILE).exists());
    Ok(())
}

#[test]
fn adoption_links_same_name_variants_without_replacing_canonical()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = ResourceAuthoring::default();
    let inputs = vec![
        adopted_input("Shared", "# First variant\n", "first"),
        adopted_input("Shared", "# Second variant\n", "second"),
    ];
    let outcomes = service.adopt_native_resources(root.path(), inputs.clone())?;
    assert!(outcomes.iter().all(Result::is_ok));
    let snapshot = load_authority_snapshot(root.path())?;
    assert_eq!(snapshot.resources.len(), 1);
    let resource = &snapshot.resources[0];
    assert_eq!(resource.sources.len(), 2);
    assert_eq!(resource.entrypoint_content, "# First variant\n");
    // The second copy joined by name with other bytes: it stays the user's, in sync, with the
    // Library version it joined as its baseline, so no guard reads its difference as Kitling's.
    for source in &resource.sources {
        assert_eq!(source.status, SourceStatus::InSync);
        assert_eq!(source.adopted_digest, resource.bundle_digest.as_str());
    }
    let original = resource.clone();
    let repeated = service.adopt_native_resources(root.path(), inputs)?;
    assert!(repeated.iter().all(Result::is_ok));
    assert_eq!(load_authority_snapshot(root.path())?.resources[0], original);

    service.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            id: original.id.clone(),
            name: original.name.clone(),
            description: original.description.clone(),
            invocation_policy: original.invocation_policy,
            content: "# Canonical edited\n".into(),
            tags: original.tags.clone(),
        },
    )?;
    let mut third = adopted_input("Shared", "# Later native variant\n", "third");
    third.linked_resource_id = Some(original.id.to_string());
    let linked = service.adopt_native_resource(root.path(), third)?;
    assert_eq!(linked.sources.len(), 3);
    assert_eq!(linked.entrypoint_content, "# Canonical edited\n");
    assert_eq!(
        linked
            .sources
            .iter()
            .filter(|source| original.sources.contains(source))
            .count(),
        2
    );
    assert_eq!(load_authority_snapshot(root.path())?.resources.len(), 1);
    Ok(())
}

#[test]
fn adoption_batch_keeps_a_changed_source_baseline_and_canonical()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = author(&["resource-1", "resource-2", "tx-1"]);
    service.adopt_native_resource(
        root.path(),
        adopted_input("Existing", "# Existing\n", "cursor-conflict"),
    )?;

    let outcomes = service.adopt_native_resources(
        root.path(),
        vec![
            adopted_input("Healthy", "# Healthy\n", "cursor-healthy"),
            adopted_input("Conflicting", "# Different bytes\n", "cursor-conflict"),
        ],
    )?;

    assert!(outcomes[0].is_ok());
    let Ok(changed) = &outcomes[1] else {
        return Err("changed source should be adopted automatically".into());
    };
    assert_eq!(
        changed.sources[0].adopted_digest,
        changed.bundle_digest.as_str()
    );
    let snapshot = load_authority_snapshot(root.path())?;
    assert_eq!(snapshot.resources.len(), 2);
    assert!(
        snapshot
            .resources
            .iter()
            .any(|resource| resource.name == "Healthy")
    );
    assert!(snapshot.resources.iter().any(
        |resource| resource.name == "Existing" && resource.entrypoint_content == "# Existing\n"
    ));
    Ok(())
}

#[test]
fn automatic_readoption_keeps_the_source_baseline_and_canonical()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = ResourceAuthoring::default();
    let original = service.adopt_native_resource(
        root.path(),
        adopted_input("Current", "# Original\n", "current-source"),
    )?;
    let mut changed = adopted_input("Current", "# Changed\n", "current-source");
    changed.linked_resource_id = Some(original.id.to_string());
    changed.name = "Renamed in the native source".into();
    let updated = service.adopt_native_resource(root.path(), changed.clone())?;
    assert_eq!(updated.bundle_digest, original.bundle_digest);
    assert_eq!(updated.entrypoint_content, original.entrypoint_content);
    assert_eq!(
        updated.sources, original.sources,
        "the edit stays the user's"
    );
    let repeated = service.adopt_native_resource(root.path(), changed)?;
    assert_eq!(repeated, updated);
    let mut unrelated = adopted_input("Unrelated", "# Unrelated\n", "unrelated-source");
    unrelated.linked_resource_id = Some(original.id.to_string());
    assert!(
        service
            .adopt_native_resource(root.path(), unrelated)
            .is_err()
    );
    Ok(())
}

#[test]
fn automatic_adoption_keeps_the_first_baseline_of_a_batch() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let service = ResourceAuthoring::default();
    let outcomes = service.adopt_native_resources(
        root.path(),
        vec![
            adopted_input("Shared", "# First\n", "shared-source"),
            adopted_input("Shared", "# Second\n", "shared-source"),
        ],
    )?;
    assert!(outcomes.iter().all(Result::is_ok));
    let snapshot = load_authority_snapshot(root.path())?;
    assert_eq!(snapshot.resources.len(), 1);
    let resource = &snapshot.resources[0];
    assert_eq!(resource.entrypoint_content, "# First\n");
    assert_eq!(
        resource.sources[0].adopted_digest,
        resource.bundle_digest.as_str()
    );
    Ok(())
}

/// Publication itself refuses to label a revision whose bytes equal its parent's as adopted from
/// a Harness, whichever writer asks for that origin.
#[test]
fn a_revision_with_its_parents_bytes_is_never_recorded_as_adopted()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let adopted = ResourceAuthoring::default().adopt_native_resource(
        root.path(),
        adopted_input("Kept", "# Kept\n", "kept-source"),
    )?;
    let mut snapshot = load_authority_snapshot(root.path())?;
    // A content change that keeps the bytes; a touch alone appends no revision.
    let mut fields = snapshot.resources[0].clone().into_fields();
    fields.origin = domain::resource::ResourceOrigin::Created;
    snapshot.resources[0] = Resource::try_from_fields(fields)?;
    let mut origins = RevisionOrigins::default();
    origins.insert_adopted(adopted.id.to_string(), &adopted.sources[0]);
    commit_metadata(
        &mut LibraryWriteSession::acquire(root.path())?,
        &snapshot,
        &origins,
    )?;

    let origins = crate::test_support::revision_origins(root.path(), &adopted.id)?;
    assert_eq!(origins.len(), 2, "the content change appends a revision");
    assert_eq!(origins.first(), Some(&None));
    Ok(())
}

/// The precondition an agent's etag names: the authored state it read, not the exact head.
fn agent_etag(resource: &Resource) -> domain::lineage::Precondition {
    domain::lineage::Precondition::Authored(domain::lineage::AuthoredDigest::of(resource))
}

/// Creates a Resource, reads its etag, and links the copy Kitling just delivered to Claude Code
/// back to it, as the app's watcher does after every agent write.
fn create_and_adopt_delivered_copy(
    root: &Path,
    service: &ResourceAuthoring,
) -> Result<(Resource, domain::lineage::Precondition), Box<dyn std::error::Error>> {
    let mut input = crate::test_support::skill_input("Review", "# Review\n");
    input.description = "Review code".into();
    let created = service.create_resource(root, input)?;
    let read_etag = agent_etag(&created);
    let head_before = head_revision_id(root, &created.id)?;

    let delivered_files = crate::load_resource_files(root, &created)?
        .files()
        .iter()
        .map(|file| AdoptedResourceFile {
            relative_path: file.relative_path.clone(),
            content: file.content.clone(),
            executable: file.executable,
            media_type: file.media_type.clone(),
        })
        .collect::<Vec<_>>();
    let outcomes = service.adopt_native_resources(
        root,
        vec![AdoptedResourceInput {
            invocation_policy: created.invocation_policy,
            instruction: None,
            name: created.name.clone(),
            description: created.description.clone(),
            kind: created.kind,
            format: RepresentationFormat::AgentSkill,
            entrypoint_path: created.entrypoint_path.clone(),
            files: delivered_files,
            sources: vec![source_ref(
                "claude-review",
                HarnessId::ClaudeCode,
                "/native/claude/skills/review",
            )],
            linked_resource_id: Some(created.id.to_string()),
            delivered_command_harness: None,
            declared: domain::discovery::DeclaredMetadata::default(),
        }],
    )?;
    let [Ok(linked)] = outcomes.as_slice() else {
        return Err(format!("adoption should link the delivered copy: {outcomes:?}").into());
    };
    assert_eq!(linked.id, created.id);
    assert_eq!(linked.bundle_digest, created.bundle_digest);
    assert_eq!(
        head_revision_id(root, &created.id)?,
        head_before,
        "linking the delivered copy is bookkeeping, not a new version"
    );
    Ok((created, read_etag))
}

/// Phase 1.1: an etag read before the watcher links Kitling's own delivered copy still names
/// what the agent authored, so the next update with it succeeds.
#[test]
fn an_etag_survives_adopting_the_delivered_copy() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = ResourceAuthoring::default();
    let (created, read_etag) = create_and_adopt_delivered_copy(root.path(), &service)?;

    let updated = service.update_resource(
        root.path(),
        UpdateResourceInput {
            id: created.id.clone(),
            name: created.name.clone(),
            description: created.description.clone(),
            content: "# Review, updated\n".into(),
            tags: created.tags.clone(),
            invocation_policy: created.invocation_policy,
        },
        &read_etag,
    );

    let updated =
        updated.map_err(|error| format!("update with the read etag failed: {error:?}"))?;
    assert_eq!(updated.entrypoint_content, "# Review, updated\n");
    Ok(())
}

/// Delivering a new Resource to a Harness and linking the copy back are machine-local
/// bookkeeping: the Resource keeps the one version it was created with.
#[test]
fn delivery_and_linking_append_no_version() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = ResourceAuthoring::default();
    let (created, _) = create_and_adopt_delivered_copy(root.path(), &service)?;
    let delivery_files = crate::load_resource_files(root.path(), &created)?
        .files()
        .iter()
        .map(|file| AdoptedResourceFile {
            relative_path: file.relative_path.clone(),
            content: file.content.clone(),
            executable: file.executable,
            media_type: file.media_type.clone(),
        })
        .collect::<Vec<_>>();
    let mut session = LibraryWriteSession::acquire(root.path())?;
    session.record_source_delivery(
        &created.id,
        &created.bundle_digest,
        &["claude-review".to_owned()],
        &delivery_files,
    )?;
    drop(session);

    let linked = load_authority_snapshot(root.path())?.resources[0].clone();
    assert_eq!(linked.sources.len(), 1, "the copy stays linked");
    assert_eq!(
        linked.sources[0].delivered_bundle_digest.as_deref(),
        Some(created.bundle_digest.as_str()),
        "the delivery is recorded on the source"
    );
    assert_eq!(
        LibraryStore::open(root.path())?
            .resource_revisions(&created.id, 10)?
            .len(),
        1
    );
    Ok(())
}

/// Phase 1.1 guard: a real authored change between read and update still refuses the update.
#[test]
fn an_etag_is_stale_after_an_authored_change() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = ResourceAuthoring::default();
    let mut input = crate::test_support::skill_input("Review", "# Review\n");
    input.description = "Review code".into();
    let created = service.create_resource(root.path(), input)?;
    let read_etag = agent_etag(&created);
    let edit = |description: &str, content: &str| UpdateResourceInput {
        id: created.id.clone(),
        name: created.name.clone(),
        description: description.into(),
        content: content.into(),
        tags: created.tags.clone(),
        invocation_policy: created.invocation_policy,
    };
    service.update_resource(
        root.path(),
        edit("Review code carefully", "# Review\n"),
        &read_etag,
    )?;

    let result = service.update_resource(
        root.path(),
        edit("Review code", "# Review, updated\n"),
        &read_etag,
    );

    assert!(
        matches!(result, Err(AuthoringError::Conflict(_))),
        "{result:?}"
    );
    Ok(())
}

/// Kitling's own delivered copy, seen through another harness's folder under a name the Library
/// does not use, is that Resource: no Resource is created, no slug taken, and no source tracked.
/// Before, a copy that could not join its Resource took a free slug (`review-2`) and was
/// delivered again, which a reading harness found again: the duplication loop.
#[test]
fn a_copy_holding_kitlings_delivered_bytes_never_becomes_a_resource()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let service = ResourceAuthoring::default();
    let created = service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;
    let mut snapshot = load_authority_snapshot(root.path())?;
    snapshot.targets.push(domain::installation::HarnessTarget {
        id: crate::test_support::test_id("codex-user"),
        harness: HarnessId::Codex,
        scope: domain::resource::Scope::User,
        label: "Codex user".to_owned(),
        root_path: root.path().join("agents").display().to_string(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    });
    commit_metadata(
        &mut LibraryWriteSession::acquire(root.path())?,
        &snapshot,
        &RevisionOrigins::default(),
    )?;
    // Codex's render differs from the Library files: frontmatter and its own settings file.
    let rendered = [
        (
            "SKILL.md",
            b"---\nname: review\ndescription: Review\n---\n\n# Review\n".to_vec(),
        ),
        (
            "agents/openai.yaml",
            b"policy:\n  allow_implicit_invocation: true\n".to_vec(),
        ),
    ];
    let artifact_root = root.path().join("agents/skills/review");
    record_installation(
        root.path(),
        InstallationReceipt {
            id: crate::test_support::test_id("install-codex"),
            resource_id: created.id.clone(),
            target_id: crate::test_support::test_id("codex-user"),
            harness: HarnessId::Codex,
            scope: domain::resource::Scope::User,
            target_label: "Codex user".to_owned(),
            absolute_path: artifact_root.display().to_string(),
            artifact_root: artifact_root.display().to_string(),
            digest: "receipt".to_owned(),
            files: rendered
                .iter()
                .map(|(path, content)| domain::installation::ReceiptFile {
                    relative_path: (*path).to_owned(),
                    absolute_path: artifact_root.join(path).display().to_string(),
                    digest: digest(content),
                    executable: false,
                })
                .collect(),
            installed_at: "2026-08-08T12:34:56.789Z".to_owned(),
            status: domain::installation::InstallationStatus::InSync,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        },
        &InstallationPrecondition {
            expected_bundle_digest: created.bundle_digest.to_string(),
            expected_target_root: root.path().join("agents").display().to_string(),
        },
    )?;
    let before = load_authority_snapshot(root.path())?;

    let adopted = service.adopt_native_resource(
        root.path(),
        AdoptedResourceInput {
            invocation_policy: created.invocation_policy,
            instruction: None,
            name: "Review Copy".into(),
            description: "Review".into(),
            kind: ResourceKind::Skill,
            format: RepresentationFormat::AgentSkill,
            entrypoint_path: "SKILL.md".into(),
            files: rendered
                .iter()
                .map(|(path, content)| AdoptedResourceFile {
                    relative_path: (*path).to_owned(),
                    content: content.clone(),
                    executable: false,
                    media_type: "text/plain".into(),
                })
                .collect(),
            sources: vec![source_ref(
                "cursor-review-copy",
                HarnessId::Cursor,
                "/native/cursor/skills/review-copy",
            )],
            linked_resource_id: None,
            delivered_command_harness: None,
            declared: domain::discovery::DeclaredMetadata::default(),
        },
    )?;

    assert_eq!(adopted.id, created.id);
    let after = load_authority_snapshot(root.path())?;
    assert_eq!(
        after.resources, before.resources,
        "nothing was created or changed"
    );
    Ok(())
}
