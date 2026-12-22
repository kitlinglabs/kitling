//! Indexed resource pages, project scoping, and harness filters.

use super::*;

#[test]
#[allow(clippy::too_many_lines)]
fn indexed_project_scope_filters_sources_and_receipts_with_consistent_counts()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let project_source = authoring.create_resource(
        root.path(),
        skill_input("Project A source", "# Project A source"),
    )?;
    let project_receipt = authoring.create_resource(
        root.path(),
        CreateResourceInput {
            kind: ResourceKind::Agent,
            ..skill_input("Project A receipt", "# Project A receipt")
        },
    )?;
    let other_project = authoring.create_resource(
        root.path(),
        CreateResourceInput {
            kind: ResourceKind::Command,
            ..skill_input("Project B source", "# Project B source")
        },
    )?;
    let inherited_user =
        authoring.create_resource(root.path(), skill_input("User fallback", "# User fallback"))?;
    let project_member = authoring.create_resource(
        root.path(),
        skill_input("Project member", "# Project member"),
    )?;
    let user_local =
        authoring.create_resource(root.path(), skill_input("User local", "# User local"))?;

    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects = vec![
        Project {
            id: "project-a".into(),
            name: "Project A".into(),
            path: "/tmp/project-a".into(),
            resource_ids: vec![
                project_member.id.to_string(),
                project_receipt.id.to_string(),
            ],
        },
        Project {
            id: "project-b".into(),
            name: "Project B".into(),
            path: "/tmp/project-b".into(),
            resource_ids: Vec::new(),
        },
    ];
    for (resource, source_id, project_id) in [
        (&project_source, "source-project-a", "project-a"),
        (&other_project, "source-project-b", "project-b"),
    ] {
        let resource_state = snapshot
            .resources
            .iter_mut()
            .find(|candidate| candidate.id == resource.id)
            .ok_or("resource missing from authority")?;
        resource_state.add_source(NativeSourceRef {
            scope: Scope::Project,
            project_id: Some(project_id.into()),
            real_path: format!("/tmp/{source_id}"),
            format: if resource.kind == ResourceKind::Command {
                RepresentationFormat::CursorCommandMarkdown
            } else {
                RepresentationFormat::CursorAgentMarkdown
            },
            adopted_digest: resource.bundle_digest.to_string(),
            ..source_ref(
                source_id,
                domain::harness::HarnessId::Cursor,
                &format!("/.cursor/{source_id}"),
            )
        })?;
    }
    let inherited_user_state = snapshot
        .resources
        .iter_mut()
        .find(|candidate| candidate.id == inherited_user.id)
        .ok_or("inherited user resource missing from authority")?;
    inherited_user_state.add_source(NativeSourceRef {
        real_path: "/tmp/source-user".into(),
        format: RepresentationFormat::CursorAgentMarkdown,
        adopted_digest: inherited_user.bundle_digest.to_string(),
        ..source_ref(
            "source-user",
            domain::harness::HarnessId::Cursor,
            "/.cursor/source-user",
        )
    })?;
    inherited_user_state.add_source(NativeSourceRef {
        scope: Scope::Project,
        project_id: Some("project-b".into()),
        real_path: "/tmp/source-project-b-extra-harness".into(),
        format: RepresentationFormat::OpenCodeAgentMarkdown,
        adopted_digest: inherited_user.bundle_digest.to_string(),
        ..source_ref(
            "source-project-b-extra-harness",
            domain::harness::HarnessId::OpenCode,
            "/.opencode/source-project-b-extra-harness",
        )
    })?;
    snapshot.targets.push(HarnessTarget {
        id: crate::test_support::test_id("target-project-a"),
        harness: domain::harness::HarnessId::Cursor,
        scope: Scope::Project,
        label: "Project A".into(),
        root_path: "/tmp/project-a/.cursor".into(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: Some("project-a".into()),
        available: true,
    });
    snapshot.targets.push(HarnessTarget {
        id: crate::test_support::test_id("target-user"),
        harness: domain::harness::HarnessId::Cursor,
        scope: Scope::User,
        label: "User".into(),
        root_path: "/tmp/user/.cursor".into(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    });
    snapshot.installation_receipts.push(InstallationReceipt {
        id: crate::test_support::test_id("receipt-project-a"),
        resource_id: project_receipt.id.clone(),
        target_id: crate::test_support::test_id("target-project-a"),
        harness: domain::harness::HarnessId::Cursor,
        scope: Scope::Project,
        target_label: "Project A".into(),
        absolute_path: "/tmp/project-a/.cursor/agents/project-a.md".into(),
        artifact_root: "/tmp/project-a/.cursor/agents".into(),
        digest: project_receipt.bundle_digest.to_string(),
        files: Vec::new(),
        installed_at: "2026-08-31T00:00:00Z".into(),
        status: InstallationStatus::InSync,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    });
    snapshot.installation_receipts.push(InstallationReceipt {
        id: crate::test_support::test_id("receipt-user"),
        resource_id: inherited_user.id.clone(),
        target_id: crate::test_support::test_id("target-user"),
        harness: domain::harness::HarnessId::Cursor,
        scope: Scope::User,
        target_label: "User".into(),
        absolute_path: "/tmp/user/.cursor/agents/user.md".into(),
        artifact_root: "/tmp/user/.cursor/agents".into(),
        digest: inherited_user.bundle_digest.to_string(),
        files: Vec::new(),
        installed_at: "2026-08-31T00:00:00Z".into(),
        status: InstallationStatus::InSync,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    });
    store.publish_authoritative_snapshot(&snapshot, "project-scope-query")?;

    let user_page =
        store.indexed_resource_page(&ResourcePageRequest::new(0, 25, "", None), None)?;
    assert_eq!(user_page.total_count, 2);
    let mut user_level_names = user_page
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<Vec<_>>();
    user_level_names.sort_unstable();
    assert_eq!(user_level_names, ["User fallback", "User local"]);

    let selected_pages = (0..5)
        .map(|offset| {
            store.indexed_resource_page(
                &ResourcePageRequest::new(offset, 1, "", None).for_project("project-a"),
                None,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    assert!(selected_pages.iter().all(|page| {
        page.total_count == 5 && page.kind_counts == [4, 1, 0, 0] && page.entries.len() == 1
    }));
    let mut selected_names = selected_pages
        .iter()
        .map(|page| page.entries[0].name.as_str())
        .collect::<Vec<_>>();
    selected_names.sort_unstable();
    assert_eq!(
        selected_names,
        [
            "Project A receipt",
            "Project A source",
            "Project member",
            "User fallback",
            "User local",
        ]
    );
    let inherited_user_entry = selected_pages
        .iter()
        .map(|page| &page.entries[0])
        .find(|entry| entry.name == "User fallback")
        .ok_or("inherited user resource missing from selected pages")?;
    assert_eq!(
        inherited_user_entry.available_harnesses,
        vec![domain::harness::HarnessId::Cursor]
    );

    let other_project_page = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None).for_project("project-b"),
        None,
    )?;
    assert_eq!(other_project_page.total_count, 3);
    assert_eq!(other_project_page.kind_counts, [2, 0, 1, 0]);
    let mut other_project_names = other_project_page
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<Vec<_>>();
    other_project_names.sort_unstable();
    assert_eq!(
        other_project_names,
        ["Project B source", "User fallback", "User local"]
    );
    let other_project_user_fallback = other_project_page
        .entries
        .iter()
        .find(|entry| entry.name == "User fallback")
        .ok_or("inherited user resource missing from other project")?;
    assert_eq!(
        other_project_user_fallback.available_harnesses,
        vec![
            domain::harness::HarnessId::Cursor,
            domain::harness::HarnessId::OpenCode
        ]
    );
    let only_project_page = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None)
            .with_scope(engine::queries::ResourceScope::project_only("project-a")),
        None,
    )?;
    assert_eq!(only_project_page.total_count, 3);
    assert_eq!(only_project_page.kind_counts, [2, 1, 0, 0]);
    let mut only_project_names = only_project_page
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<Vec<_>>();
    only_project_names.sort_unstable();
    assert_eq!(
        only_project_names,
        ["Project A receipt", "Project A source", "Project member"]
    );
    let only_missing_project = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None).with_scope(
            engine::queries::ResourceScope::project_only("missing-project"),
        ),
        None,
    )?;
    assert_eq!(only_missing_project.total_count, 0);

    let ghost_project_page = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None).for_project("missing-project"),
        None,
    )?;
    assert_eq!(ghost_project_page.total_count, 0);
    assert_eq!(ghost_project_page.kind_counts, [0, 0, 0, 0]);
    assert!(ghost_project_page.entries.is_empty());
    assert_eq!(
        project_member.id,
        snapshot
            .resources
            .iter()
            .find(|resource| resource.name == "Project member")
            .ok_or("project member missing")?
            .id
    );
    assert_eq!(user_local.name, "User local");
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn harness_pages_include_only_resources_present_in_that_harness()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut source_resource = create_test_resource(
        root.path(),
        CreateResourceInput {
            tags: vec!["source".into()],
            ..skill_input("Source Skill", "# Source")
        },
    )?;
    let mut source_sources = source_resource.sources.clone();
    source_sources.push(NativeSourceRef {
        real_path: "/native/claude/source/SKILL.md".into(),
        adopted_digest: source_resource.bundle_digest.to_string(),
        ..source_ref(
            "source-claude",
            HarnessId::ClaudeCode,
            "~/.claude/skills/source/SKILL.md",
        )
    });
    source_resource.replace_sources(source_sources)?;
    let receipt_resource = create_test_resource(
        root.path(),
        CreateResourceInput {
            kind: ResourceKind::Agent,
            ..skill_input("Receipt Agent", "# Receipt")
        },
    )?;
    let mut missing_resource = create_test_resource(
        root.path(),
        CreateResourceInput {
            kind: ResourceKind::Command,
            ..skill_input("Missing Command", "# Missing")
        },
    )?;
    let mut missing_sources = missing_resource.sources.clone();
    missing_sources.push(NativeSourceRef {
        real_path: "/native/claude/missing.md".into(),
        format: domain::resource::RepresentationFormat::ClaudeCommandMarkdown,
        adopted_digest: missing_resource.bundle_digest.to_string(),
        status: domain::resource::SourceStatus::Missing,
        ..source_ref(
            "source-missing",
            HarnessId::ClaudeCode,
            "~/.claude/commands/missing.md",
        )
    });
    missing_resource.replace_sources(missing_sources)?;

    let claude_target = HarnessTarget {
        id: crate::test_support::test_id("claude-user"),
        harness: HarnessId::ClaudeCode,
        scope: domain::resource::Scope::User,
        label: "Claude Code personal".into(),
        root_path: "/native/claude".into(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    };
    let codex_target = HarnessTarget {
        id: crate::test_support::test_id("codex-user"),
        harness: HarnessId::Codex,
        scope: domain::resource::Scope::User,
        label: "Codex personal".into(),
        root_path: "/native/codex".into(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    };
    let installation =
        |id: &str, resource: &Resource, target: &HarnessTarget, status: InstallationStatus| {
            InstallationReceipt {
                id: crate::test_support::test_id(id),
                resource_id: resource.id.clone(),
                target_id: target.id.clone(),
                harness: target.harness,
                scope: target.scope,
                target_label: target.label.clone(),
                absolute_path: format!("{}/{}", target.root_path, resource.id),
                artifact_root: format!("{}/{}", target.root_path, resource.id),
                digest: resource.bundle_digest.to_string(),
                files: Vec::new(),
                installed_at: "2026-08-12T00:00:00Z".into(),
                status,
                shared_skill_harnesses: Vec::new(),
                linked_alias: None,
            }
        };
    let mut snapshot = empty_library_snapshot();
    snapshot.resources = vec![
        source_resource.clone(),
        receipt_resource.clone(),
        missing_resource.clone(),
    ];
    snapshot.targets = vec![claude_target.clone(), codex_target.clone()];
    snapshot.installation_receipts = vec![
        installation(
            "source-also-tracked",
            &source_resource,
            &claude_target,
            InstallationStatus::InSync,
        ),
        installation(
            "source-codex",
            &source_resource,
            &codex_target,
            InstallationStatus::InSync,
        ),
        installation(
            "receipt-codex",
            &receipt_resource,
            &codex_target,
            InstallationStatus::InSync,
        ),
        installation(
            "missing-not-installed",
            &missing_resource,
            &codex_target,
            InstallationStatus::NotInstalled,
        ),
    ];
    let mut store = LibraryStore::open(root.path())?;
    store.publish_authoritative_snapshot(&snapshot, "test-harness-pages")?;

    let library = resource_page(&mut store, "", None, 0, 25)?;
    assert_eq!(library.total_count, 3);
    assert_eq!(
        library.harness_counts,
        vec![(HarnessId::ClaudeCode, 1), (HarnessId::Codex, 2)],
        "harnesses with nothing are omitted; a missing source does not count"
    );
    let source_entry = library
        .entries
        .iter()
        .find(|entry| entry.id == source_resource.id)
        .ok_or("source entry missing from Library page")?;
    assert_eq!(
        source_entry.available_harnesses,
        vec![HarnessId::ClaudeCode, HarnessId::Codex],
        "badges are deduplicated and retain supported harness order"
    );
    let receipt_entry = library
        .entries
        .iter()
        .find(|entry| entry.id == receipt_resource.id)
        .ok_or("receipt entry missing from Library page")?;
    assert_eq!(receipt_entry.available_harnesses, vec![HarnessId::Codex]);
    let missing_entry = library
        .entries
        .iter()
        .find(|entry| entry.id == missing_resource.id)
        .ok_or("missing entry missing from Library page")?;
    for (entry, resource) in [
        (source_entry, &source_resource),
        (receipt_entry, &receipt_resource),
        (missing_entry, &missing_resource),
    ] {
        assert_eq!(
            entry.origin_summary,
            engine::read_models::ResourceListEntry::from(resource).origin_summary
        );
    }
    assert!(
        source_entry.origin_summary.is_some(),
        "a Resource with a native source names where it came from"
    );
    assert!(missing_entry.available_harnesses.is_empty());

    for sort in [ResourceSort::Name, ResourceSort::LastObservedNewest] {
        let request = ResourcePageRequest::new(0, 1, "", Some(ResourceKind::Skill))
            .with_kind_operator(engine::queries::ResourceFilterOperator::IsNot)
            .with_sort(sort);
        let first = store.indexed_resource_page(&request, None)?;
        let second = store.indexed_resource_page(
            &ResourcePageRequest {
                offset: 1,
                ..request
            },
            None,
        )?;
        assert_eq!(first.total_count, 2);
        assert_eq!(first.kind_counts, [1, 1, 1, 0]);
        assert_eq!(first.entries[0].id, missing_resource.id);
        assert_eq!(second.entries[0].id, receipt_resource.id);
    }
    let not_claude = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None)
            .for_harness(HarnessId::ClaudeCode)
            .with_harness_operator(engine::queries::ResourceFilterOperator::IsNot),
        None,
    )?;
    assert_eq!(not_claude.total_count, 2);
    assert_eq!(not_claude.kind_counts, [0, 1, 1, 0]);
    assert!(
        not_claude
            .entries
            .iter()
            .all(|entry| entry.id != source_resource.id)
    );
    let excluded_with_search = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "missing", Some(ResourceKind::Agent))
            .with_kind_operator(engine::queries::ResourceFilterOperator::IsNot)
            .for_harness(HarnessId::Codex)
            .with_harness_operator(engine::queries::ResourceFilterOperator::IsNot),
        None,
    )?;
    assert_eq!(excluded_with_search.total_count, 1);
    assert_eq!(excluded_with_search.entries[0].id, missing_resource.id);

    let claude = resource_page_for_harness(&mut store, "", None, HarnessId::ClaudeCode, 0, 25)?;
    assert_eq!(claude.total_count, 1);
    assert_eq!(claude.kind_counts, [1, 0, 0, 0]);
    assert_eq!(
        claude.harness_counts, library.harness_counts,
        "harness counts ignore the selected harness filter"
    );
    assert_eq!(claude.entries[0].id, source_resource.id);
    assert_eq!(
        claude.entries[0].harness_source_status,
        Some(domain::resource::SourceStatus::InSync)
    );
    assert_eq!(
        claude.entries[0].harness_installation_status,
        Some(InstallationStatus::InSync)
    );

    let codex = resource_page_for_harness(&mut store, "", None, HarnessId::Codex, 0, 25)?;
    assert_eq!(codex.total_count, 2);
    assert_eq!(codex.kind_counts, [1, 1, 0, 0]);
    let codex_receipt = codex
        .entries
        .iter()
        .find(|entry| entry.id == receipt_resource.id)
        .ok_or("receipt entry missing from Codex page")?;
    assert_eq!(codex_receipt.harness_source_status, None);
    assert_eq!(
        codex_receipt.harness_installation_status,
        Some(InstallationStatus::InSync)
    );

    let searched = resource_page_for_harness(
        &mut store,
        "source",
        Some(ResourceKind::Skill),
        HarnessId::ClaudeCode,
        0,
        25,
    )?;
    assert_eq!(searched.total_count, 1);
    assert_eq!(searched.entries[0].name, "Source Skill");
    assert_eq!(
        searched.harness_counts, library.harness_counts,
        "harness counts describe the whole Library, not the search or kind filter"
    );
    assert_eq!(
        resource_page_for_harness(&mut store, "", None, HarnessId::Cursor, 0, 25)?.total_count,
        0
    );
    Ok(())
}

fn codex_user_target() -> HarnessTarget {
    HarnessTarget {
        id: crate::test_support::test_id("codex-user"),
        harness: HarnessId::Codex,
        scope: domain::resource::Scope::User,
        label: "Codex personal".into(),
        root_path: "/native/codex".into(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    }
}

fn receipt(
    resource: &Resource,
    target: &HarnessTarget,
    status: InstallationStatus,
) -> InstallationReceipt {
    InstallationReceipt {
        id: crate::test_support::test_id(resource.id.as_str()),
        resource_id: resource.id.clone(),
        target_id: target.id.clone(),
        harness: target.harness,
        scope: target.scope,
        target_label: target.label.clone(),
        absolute_path: format!("{}/{}", target.root_path, resource.id),
        artifact_root: format!("{}/{}", target.root_path, resource.id),
        digest: resource.bundle_digest.to_string(),
        files: Vec::new(),
        installed_at: "2026-08-12T00:00:00Z".into(),
        status,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    }
}

#[test]
fn an_outdated_copy_awaiting_delivery_needs_no_attention() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let outdated = create_test_resource(root.path(), skill_input("Outdated", "# Outdated"))?;
    let other = create_test_resource(root.path(), skill_input("Other outdated", "# Other"))?;
    let modified = create_test_resource(root.path(), skill_input("Modified", "# Modified"))?;
    let in_sync = create_test_resource(root.path(), skill_input("In sync", "# In sync"))?;
    let target = codex_user_target();
    let mut snapshot = empty_library_snapshot();
    snapshot.installation_receipts = vec![
        receipt(&outdated, &target, InstallationStatus::Outdated),
        receipt(&other, &target, InstallationStatus::Outdated),
        receipt(&modified, &target, InstallationStatus::Modified),
        receipt(&in_sync, &target, InstallationStatus::InSync),
    ];
    let awaiting_outdated =
        AwaitedDelivery::Resources(vec![outdated.id.clone(), modified.id.clone()].into());
    snapshot.resources = vec![outdated, other, modified, in_sync];
    snapshot.targets = vec![target];
    let mut store = LibraryStore::open(root.path())?;
    store.publish_authoritative_snapshot(&snapshot, "test-awaited-delivery")?;

    let status = |store: &mut LibraryStore, awaited: &AwaitedDelivery| {
        let model = store.read_model(awaited, None)?;
        assert_eq!(
            store.attention(awaited, None)?,
            LibraryAttention {
                count: model.attention_count,
                names: model.attention_names.clone(),
                resource_count: model.attention_resource_count,
                awaiting_delivery_count: model.awaiting_delivery_count,
            }
        );
        Ok::<_, LibraryError>((
            model.attention_count,
            model.attention_names,
            model.attention_resource_count,
            model.awaiting_delivery_count,
        ))
    };
    assert_eq!(
        status(&mut store, &AwaitedDelivery::Nothing)?,
        (3, vec!["Modified".into(), "Other outdated".into()], 3, 0)
    );
    assert_eq!(
        status(&mut store, &awaiting_outdated)?,
        (2, vec!["Modified".into(), "Other outdated".into()], 2, 1),
        "a Modified copy counts though a delivery covers its Resource"
    );
    assert_eq!(
        status(&mut store, &AwaitedDelivery::Everything)?,
        (1, vec!["Modified".into()], 1, 2)
    );
    Ok(())
}

#[test]
fn stale_resource_removal_is_not_bounded_by_sqlite_variable_limits()
-> Result<(), Box<dyn std::error::Error>> {
    const SQLITE_MAX_VARIABLE_NUMBER: usize = 32_766;
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let summary = |index: usize| crate::LibraryResourceSummary {
        id: format!("resource-{index}"),
        name: format!("Resource {index}"),
        description: String::new(),
        kind: ResourceKind::Skill,
        file_count: 1,
        source_count: 0,
        tags: Vec::new(),
    };
    let summaries = (0..SQLITE_MAX_VARIABLE_NUMBER + 34)
        .map(summary)
        .collect::<Vec<_>>();
    let transaction = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    replace_resource_metadata(&transaction, &summaries, None)?;
    replace_resource_metadata(&transaction, &summaries[..2], None)?;
    let remaining = transaction.query_row("SELECT COUNT(*) FROM resources", [], |row| {
        row.get::<_, i64>(0)
    })?;
    assert_eq!(remaining, 2);
    Ok(())
}

#[test]
fn the_source_filter_lists_one_sources_members() -> Result<(), Box<dyn std::error::Error>> {
    use engine::queries::ResourceTagFilter;
    let root = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let tagged = |name: &str, tags: &[&str]| CreateResourceInput {
        tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        ..skill_input(name, &format!("# {name}"))
    };
    let learner = authoring.create_resource(root.path(), tagged("Rust Learner", &["rust"]))?;
    let checker = authoring.create_resource(root.path(), tagged("Unsafe Checker", &[]))?;
    authoring.create_resource(root.path(), tagged("Rust Notes", &["rust"]))?;
    let mut store = LibraryStore::open(root.path())?;
    let kind = serde_json::to_string(&domain::upstream::UpstreamSourceKind::Git {
        url: domain::upstream::SourceUrl::parse("https://github.com/acme/rust-skills")?,
        path: None,
        reference: None,
    })?;
    store.connection.execute(
        "INSERT INTO upstream_sources (source_id, kind, kind_json, pin_commit,
             pin_upstream_digest, added_at_ms) VALUES ('source-1', 'git', ?1, ?2, 'digest', 0)",
        params![kind, "a".repeat(40)],
    )?;
    for member in [&learner.id, &checker.id] {
        store.connection.execute(
            "INSERT INTO upstream_members (resource_id, source_id, upstream_path, baseline_digest)
             VALUES (?1, 'source-1', ?1, 'digest')",
            params![member.as_str()],
        )?;
    }

    let mut names = |request: ResourcePageRequest| -> Result<(usize, Vec<String>), LibraryError> {
        let page = store.indexed_resource_page(&request, None)?;
        Ok((
            page.total_count,
            page.entries.into_iter().map(|entry| entry.name).collect(),
        ))
    };
    let source_id = domain::identifiers::UpstreamSourceId::try_new("source-1")?;
    let source = || ResourcePageRequest::new(0, 25, "", None).with_source(Some(source_id.clone()));
    assert_eq!(
        names(source())?,
        (
            2,
            vec!["Rust Learner".to_owned(), "Unsafe Checker".to_owned()]
        )
    );
    assert_eq!(
        names(source().with_tag(Some(ResourceTagFilter::Tag("rust".into()))))?,
        (1, vec!["Rust Learner".to_owned()]),
        "the source binds after the tag"
    );
    assert_eq!(
        names(ResourcePageRequest {
            query: "unsafe".into(),
            ..source()
        })?,
        (1, vec!["Unsafe Checker".to_owned()])
    );
    assert_eq!(
        names(ResourcePageRequest::new(0, 25, "", None).with_source(Some(
            domain::identifiers::UpstreamSourceId::try_new("source-gone")?
        )))?
        .0,
        0
    );
    Ok(())
}

#[test]
fn a_marketplace_members_row_names_its_plugin() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let member = authoring.create_resource(root.path(), skill_input("Wrangler", "# Wrangler"))?;
    authoring.create_resource(root.path(), skill_input("Review", "# Review"))?;
    let mut store = LibraryStore::open(root.path())?;
    let source = domain::upstream::ProposedSource {
        url: domain::upstream::SourceUrl::parse("https://github.com/cloudflare/skills")?,
        reference: None,
        path: None,
    };
    let kind = serde_json::to_string(&domain::upstream::UpstreamSourceKind::Marketplace {
        catalog: source.clone(),
        plugin: domain::upstream::UpstreamName::parse("cloudflare")?,
        location: source,
        definition: None,
    })?;
    store.connection.execute(
        "INSERT INTO upstream_sources (source_id, kind, kind_json, pin_commit,
             pin_upstream_digest, added_at_ms) VALUES ('source-1', 'marketplace', ?1, ?2, 'digest', 0)",
        params![kind, "a".repeat(40)],
    )?;
    store.connection.execute(
        "INSERT INTO upstream_members (resource_id, source_id, upstream_path, baseline_digest)
         VALUES (?1, 'source-1', ?1, 'digest')",
        params![member.id.as_str()],
    )?;

    let page = store.indexed_resource_page(&ResourcePageRequest::new(0, 25, "", None), None)?;
    let plugins: Vec<(String, Option<String>)> = page
        .entries
        .into_iter()
        .map(|entry| (entry.name, entry.plugin))
        .collect();
    assert_eq!(
        plugins,
        [
            ("Review".to_owned(), None),
            ("Wrangler".to_owned(), Some("cloudflare".to_owned())),
        ]
    );

    // The index holds neither the plugin's name nor the slug, but people search for what they
    // type in a harness.
    for (query, found) in [
        ("cloudflare-wrangler", vec!["Wrangler"]),
        ("/cloudflare:wrangler", vec!["Wrangler"]),
        ("cloudflare", vec!["Wrangler"]),
        ("$review", vec!["Review"]),
        ("flare-wrangler", vec![]),
        ("cloudflare review", vec![]),
    ] {
        for sort in [ResourceSort::Name, ResourceSort::LastObservedNewest] {
            let request = ResourcePageRequest {
                sort,
                ..ResourcePageRequest::new(0, 25, query, None)
            };
            let page = store.indexed_resource_page(&request, None)?;
            let names = page
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>();
            assert_eq!(names, found, "{query} by {sort:?}");
            assert_eq!(page.total_count, found.len(), "{query} by {sort:?}");
        }
    }
    Ok(())
}

#[test]
fn tags_count_their_resources_and_filter_the_list() -> Result<(), Box<dyn std::error::Error>> {
    use engine::queries::ResourceTagFilter;
    let root = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let tagged = |name: &str, kind: ResourceKind, tags: &[&str]| CreateResourceInput {
        kind,
        tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        ..skill_input(name, &format!("# {name}"))
    };
    authoring.create_resource(
        root.path(),
        tagged("Code Review", ResourceKind::Skill, &["review", "code"]),
    )?;
    let sql = authoring.create_resource(
        root.path(),
        tagged("SQL Review", ResourceKind::Agent, &["review"]),
    )?;
    authoring.create_resource(
        root.path(),
        tagged("Conventions", ResourceKind::Instruction, &["review"]),
    )?;
    authoring.create_resource(root.path(), tagged("Plain", ResourceKind::Command, &[]))?;
    let mut store = LibraryStore::open(root.path())?;
    for turned_off in store.turn_off(std::slice::from_ref(&sql.id))? {
        turned_off?;
    }

    let (tags, untagged) = store.tag_summaries()?;
    assert_eq!(untagged, 1);
    assert_eq!(
        tags.iter()
            .map(|tag| (tag.name.as_str(), tag.resource_count))
            .collect::<Vec<_>>(),
        [("code", 1), ("review", 3)]
    );
    assert_eq!(
        tags[1]
            .switchable
            .iter()
            .map(|member| (member.name.as_str(), member.off))
            .collect::<Vec<_>>(),
        [("Code Review", false), ("SQL Review", true)],
        "an Instruction is never one a tag turns off"
    );
    assert_eq!(tags[1].idle_tokens, None, "no listing is known yet");
    assert_eq!(
        store.read_model(&AwaitedDelivery::Nothing, None)?.tags,
        tags
    );

    let mut names = |request: ResourcePageRequest| -> Result<(usize, Vec<String>), LibraryError> {
        let page = store.indexed_resource_page(&request, None)?;
        Ok((
            page.total_count,
            page.entries.into_iter().map(|entry| entry.name).collect(),
        ))
    };
    let review = || {
        ResourcePageRequest::new(0, 25, "", None)
            .with_tag(Some(ResourceTagFilter::Tag("review".into())))
    };
    assert_eq!(
        names(review())?,
        (
            3,
            vec![
                "Code Review".to_owned(),
                "Conventions".to_owned(),
                "SQL Review".to_owned()
            ]
        )
    );
    assert_eq!(
        names(
            ResourcePageRequest::new(0, 25, "", None).with_tag(Some(ResourceTagFilter::Untagged))
        )?,
        (1, vec!["Plain".to_owned()])
    );
    assert_eq!(
        names(ResourcePageRequest {
            query: "sql".into(),
            ..review()
        })?,
        (1, vec!["SQL Review".to_owned()])
    );
    assert_eq!(
        names(review().with_off_filter(engine::queries::ResourceOffFilter::OnlyOff))?.0,
        1
    );
    assert_eq!(
        names(
            ResourcePageRequest::new(0, 25, "", None)
                .with_tag(Some(ResourceTagFilter::Tag("missing".into())))
        )?
        .0,
        0
    );
    Ok(())
}

fn seed_off_filter_store()
-> Result<(tempfile::TempDir, LibraryStore, String), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let create =
        |name: &str, kind: ResourceKind, tags: &[&str], description: &str| CreateResourceInput {
            kind,
            description: description.to_owned(),
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            ..skill_input(name, &format!("# {name}\n\n{description}"))
        };
    let alpha_on = authoring.create_resource(
        root.path(),
        create(
            "Review Guide",
            ResourceKind::Skill,
            &["review"],
            "review checklist",
        ),
    )?;
    let exact_off = authoring.create_resource(
        root.path(),
        create("review", ResourceKind::Skill, &["review"], "review exact"),
    )?;
    let agent_off = authoring.create_resource(
        root.path(),
        create(
            "Audit Agent",
            ResourceKind::Agent,
            &["audit"],
            "review helper",
        ),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    for turned_off in store.turn_off(&[exact_off.id.clone(), agent_off.id.clone()])? {
        turned_off?;
    }
    Ok((root, store, alpha_on.id.to_string()))
}

#[test]
fn off_filter_and_off_count_respect_active_filters() -> Result<(), Box<dyn std::error::Error>> {
    use engine::queries::ResourceOffFilter;
    let (_root, mut store, alpha_on_id) = seed_off_filter_store()?;

    let all = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None).with_off_filter(ResourceOffFilter::All),
        None,
    )?;
    let only_on = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None).with_off_filter(ResourceOffFilter::OnlyOn),
        None,
    )?;
    let only_off = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None).with_off_filter(ResourceOffFilter::OnlyOff),
        None,
    )?;
    assert_eq!(
        (
            all.total_count,
            all.on_count,
            all.off_count,
            all.kind_counts
        ),
        (3, 1, 2, [2, 1, 0, 0])
    );
    assert_eq!(
        (
            only_on.total_count,
            only_on.on_count,
            only_on.off_count,
            only_on.kind_counts
        ),
        (1, 1, 2, [1, 0, 0, 0])
    );
    assert_eq!(
        (
            only_off.total_count,
            only_off.on_count,
            only_off.off_count,
            only_off.kind_counts
        ),
        (2, 1, 2, [1, 1, 0, 0])
    );
    assert_eq!(
        only_on
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        [alpha_on_id.as_str()]
    );
    Ok(())
}

#[test]
fn both_status_counts_respect_kind_tag_and_scope() -> Result<(), Box<dyn std::error::Error>> {
    use engine::queries::{
        ResourceFilterOperator, ResourceOffFilter, ResourceScope, ResourceTagFilter,
    };
    let (_root, mut store, _) = seed_off_filter_store()?;

    let skills_on = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", Some(ResourceKind::Skill))
            .with_off_filter(ResourceOffFilter::OnlyOn),
        None,
    )?;
    assert_eq!(
        (
            skills_on.total_count,
            skills_on.on_count,
            skills_on.off_count
        ),
        (1, 1, 1)
    );

    let not_skills_on = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", Some(ResourceKind::Skill))
            .with_kind_operator(ResourceFilterOperator::IsNot)
            .with_off_filter(ResourceOffFilter::OnlyOn),
        None,
    )?;
    assert_eq!(
        (
            not_skills_on.total_count,
            not_skills_on.on_count,
            not_skills_on.off_count
        ),
        (0, 0, 1)
    );

    let audit_tag = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None)
            .with_tag(Some(ResourceTagFilter::Tag("audit".into())))
            .with_off_filter(ResourceOffFilter::OnlyOn),
        None,
    )?;
    assert_eq!(
        (
            audit_tag.total_count,
            audit_tag.on_count,
            audit_tag.off_count
        ),
        (0, 0, 1)
    );

    let missing_project = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None)
            .with_scope(ResourceScope::project_only("other-project"))
            .with_off_filter(ResourceOffFilter::OnlyOn),
        None,
    )?;
    assert_eq!(
        (missing_project.total_count, missing_project.off_count),
        (0, 0)
    );
    Ok(())
}

#[test]
fn mixed_search_orders_on_resources_before_off_resources() -> Result<(), Box<dyn std::error::Error>>
{
    use engine::queries::ResourceOffFilter;
    let (_root, mut store, _) = seed_off_filter_store()?;

    let searched = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "review", None).with_off_filter(ResourceOffFilter::All),
        None,
    )?;
    assert_eq!((searched.total_count, searched.off_count), (3, 2));
    assert_eq!(
        searched
            .entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.off))
            .collect::<Vec<_>>(),
        [
            ("Review Guide", false),
            ("review", true),
            ("Audit Agent", true),
        ]
    );
    let searched_page_2 = store.indexed_resource_page(
        &ResourcePageRequest::new(1, 2, "review", None).with_off_filter(ResourceOffFilter::All),
        None,
    )?;
    assert_eq!(
        searched_page_2
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["review", "Audit Agent"]
    );
    Ok(())
}

/// The `code-review` copy in the `opencode` skills folder.
const OPENCODE_SKILL: &str = "/tmp/home/.config/opencode/skills/code-review/SKILL.md";

#[test]
fn active_harnesses_scope_attention_availability_counts_and_page_cache()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut skill =
        create_test_resource(root.path(), skill_input("Code Review", "# Code Review\n"))?;
    let mut sources = skill.sources.clone();
    sources.push(NativeSourceRef {
        real_path: OPENCODE_SKILL.into(),
        adopted_digest: skill.bundle_digest.to_string(),
        observed_digest: Some(skill.bundle_digest.to_string()),
        ..source_ref("source-opencode", HarnessId::OpenCode, OPENCODE_SKILL)
    });
    skill.replace_sources(sources)?;
    let claude_target = HarnessTarget {
        id: crate::test_support::test_id("claude-code:user:user"),
        harness: HarnessId::ClaudeCode,
        label: "Claude Code".into(),
        root_path: "/tmp/home/.claude/skills".into(),
        ..codex_user_target()
    };
    let opencode_target = HarnessTarget {
        id: crate::test_support::test_id("opencode:user:user"),
        harness: HarnessId::OpenCode,
        label: "OpenCode".into(),
        root_path: "/tmp/home/.config/opencode/skills".into(),
        ..codex_user_target()
    };
    let mut snapshot = empty_library_snapshot();
    snapshot.targets = vec![claude_target.clone(), opencode_target.clone()];
    let mut claude_receipt = receipt(&skill, &claude_target, InstallationStatus::InSync);
    claude_receipt.id = crate::test_support::test_id("install-claude");
    let mut opencode_receipt = receipt(&skill, &opencode_target, InstallationStatus::Outdated);
    opencode_receipt.id = crate::test_support::test_id("install-opencode");
    opencode_receipt.digest = "sha256:stale".into();
    snapshot.installation_receipts = vec![claude_receipt, opencode_receipt];
    snapshot.resources = vec![skill];
    let mut store = LibraryStore::open(root.path())?;
    store.publish_authoritative_snapshot(&snapshot, "test-active-harness-scope")?;

    let unscoped_model = store.read_model(&AwaitedDelivery::Nothing, None)?;
    assert_eq!(unscoped_model.installed_target_count, 2);
    assert_eq!(unscoped_model.attention_count, 1);
    assert_eq!(unscoped_model.attention_names, ["Code Review"]);
    let unscoped_page =
        store.indexed_resource_page(&ResourcePageRequest::new(0, 25, "", None), None)?;
    assert_eq!(
        unscoped_page.entries[0].available_harnesses,
        vec![HarnessId::ClaudeCode, HarnessId::OpenCode]
    );
    let opencode = (HarnessId::OpenCode, OPENCODE_SKILL.to_owned());
    assert!(unscoped_page.entries[0].loaded_paths.contains(&opencode));
    assert_eq!(
        unscoped_page.harness_counts,
        vec![(HarnessId::ClaudeCode, 1), (HarnessId::OpenCode, 1)]
    );

    let active = [HarnessId::ClaudeCode];
    let scoped_model = store.read_model(&AwaitedDelivery::Nothing, Some(&active))?;
    assert_eq!(scoped_model.installed_target_count, 1);
    assert_eq!(scoped_model.attention_count, 0);
    assert!(scoped_model.attention_names.is_empty());
    assert_eq!(
        store.attention(&AwaitedDelivery::Nothing, Some(&active))?,
        LibraryAttention::default()
    );

    let scoped_page =
        store.indexed_resource_page(&ResourcePageRequest::new(0, 25, "", None), Some(&active))?;
    assert_eq!(
        scoped_page.entries[0].available_harnesses,
        vec![HarnessId::ClaudeCode],
        "the page cache tells active-harness masks apart on one generation"
    );
    assert_eq!(scoped_page.harness_counts, vec![(HarnessId::ClaudeCode, 1)]);

    let opencode_only = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None).for_harness(HarnessId::OpenCode),
        Some(&active),
    )?;
    assert_eq!(opencode_only.total_count, 0);
    assert!(opencode_only.entries.is_empty());

    let not_opencode = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None)
            .for_harness(HarnessId::OpenCode)
            .with_harness_operator(engine::queries::ResourceFilterOperator::IsNot),
        Some(&active),
    )?;
    assert_eq!(not_opencode.total_count, 1);
    assert_eq!(not_opencode.entries[0].name, "Code Review");

    let none_active: [HarnessId; 0] = [];
    let empty_model = store.read_model(&AwaitedDelivery::Nothing, Some(&none_active))?;
    assert_eq!(empty_model.installed_target_count, 0);
    assert_eq!(empty_model.attention_count, 0);
    let empty_page = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None),
        Some(&none_active),
    )?;
    assert!(empty_page.entries[0].available_harnesses.is_empty());
    assert!(empty_page.harness_counts.is_empty());
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn tag_counts_and_untagged_count_follow_kind_status_scope_and_ignore_tag_filter()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let create = |name: &str, kind: ResourceKind, tags: &[&str]| CreateResourceInput {
        kind,
        tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
        ..skill_input(name, &format!("# {name}"))
    };
    let _skill_tagged = authoring.create_resource(
        root.path(),
        create(
            "Skill Tagged",
            ResourceKind::Skill,
            &["imported", "security"],
        ),
    )?;
    let _skill_untagged = authoring.create_resource(
        root.path(),
        create("Skill Untagged", ResourceKind::Skill, &[]),
    )?;
    let turned_off_skill = authoring.create_resource(
        root.path(),
        create("Skill Off", ResourceKind::Skill, &["imported"]),
    )?;
    let _agent_tagged = authoring.create_resource(
        root.path(),
        create(
            "Agent Tagged",
            ResourceKind::Agent,
            &["agent-only", "imported"],
        ),
    )?;
    let _agent_untagged = authoring.create_resource(
        root.path(),
        create("Agent Untagged", ResourceKind::Agent, &[]),
    )?;
    let project_skill = authoring.create_resource(
        root.path(),
        create("Project Skill", ResourceKind::Skill, &["project-tag"]),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    let mut snapshot = store.authoritative_snapshot()?;
    snapshot.projects = vec![Project {
        id: "project-a".into(),
        name: "Project A".into(),
        path: "/tmp/project-a".into(),
        resource_ids: vec![project_skill.id.to_string()],
    }];
    store.publish_authoritative_snapshot(&snapshot, "test-tag-counts-scope")?;
    for turned_off in store.turn_off(std::slice::from_ref(&turned_off_skill.id))? {
        turned_off?;
    }
    let skills_on = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", Some(ResourceKind::Skill))
            .with_off_filter(engine::queries::ResourceOffFilter::OnlyOn),
        None,
    )?;
    assert_eq!(
        skills_on.tag_counts,
        vec![("imported".into(), 1), ("security".into(), 1)]
    );
    assert_eq!(skills_on.untagged_count, 1);

    let skills_off = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", Some(ResourceKind::Skill))
            .with_off_filter(engine::queries::ResourceOffFilter::OnlyOff),
        None,
    )?;
    assert_eq!(skills_off.tag_counts, vec![("imported".into(), 1)]);
    assert_eq!(skills_off.untagged_count, 0);

    let skills_filtered_by_tag = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", Some(ResourceKind::Skill))
            .with_off_filter(engine::queries::ResourceOffFilter::OnlyOn)
            .with_tag(Some(engine::queries::ResourceTagFilter::Tag(
                "security".into(),
            ))),
        None,
    )?;
    assert_eq!(skills_filtered_by_tag.total_count, 1);
    assert_eq!(skills_filtered_by_tag.tag_counts, skills_on.tag_counts);
    assert_eq!(
        skills_filtered_by_tag.untagged_count,
        skills_on.untagged_count
    );

    let agents_on = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", Some(ResourceKind::Agent))
            .with_off_filter(engine::queries::ResourceOffFilter::OnlyOn),
        None,
    )?;
    assert_eq!(
        agents_on.tag_counts,
        vec![("agent-only".into(), 1), ("imported".into(), 1)]
    );
    assert_eq!(agents_on.untagged_count, 1);

    let project_page = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None)
            .with_scope(engine::queries::ResourceScope::project_only("project-a"))
            .with_off_filter(engine::queries::ResourceOffFilter::OnlyOn),
        None,
    )?;
    assert_eq!(project_page.tag_counts, vec![("project-tag".into(), 1)]);
    assert_eq!(project_page.untagged_count, 0);

    let all = store.indexed_resource_page(
        &ResourcePageRequest::new(0, 25, "", None)
            .with_off_filter(engine::queries::ResourceOffFilter::All),
        None,
    )?;
    assert_eq!(
        all.tag_counts,
        vec![
            ("agent-only".into(), 1),
            ("imported".into(), 3),
            ("security".into(), 1),
        ]
    );
    assert_eq!(all.untagged_count, 2);
    Ok(())
}
