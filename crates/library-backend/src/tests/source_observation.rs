//! Native source observation, inventory, and discovery.

use super::*;
use crate::source_reconciliation::{SourceInventory, refresh_snapshot_resources};

#[test]
#[allow(clippy::too_many_lines)]
fn missing_sources_on_one_resource_share_one_authoritative_publication()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let resource = ResourceAuthoring::default().create_resource(
        library.path(),
        skill_input("Missing source batch", "# Missing source batch\n"),
    )?;
    let mut snapshot = load_test_snapshot(library.path())?;
    let original_updated_at = snapshot.resources[0].updated_at.clone();
    let cursor_source = NativeSourceRef {
        adopted_digest: resource.bundle_digest.to_string(),
        status: SourceStatus::InSync,
        ..source_ref(
            "missing-cursor-source",
            HarnessId::Cursor,
            &home.path().join(".cursor/skills/missing").to_string_lossy(),
        )
    };
    let codex_source = NativeSourceRef {
        adopted_digest: resource.bundle_digest.to_string(),
        status: SourceStatus::InSync,
        ..source_ref(
            "missing-codex-source",
            HarnessId::Codex,
            &home.path().join(".agents/skills/missing").to_string_lossy(),
        )
    };
    snapshot.resources[0].add_source(cursor_source.clone())?;
    snapshot.resources[0].add_source(codex_source.clone())?;
    LibraryStore::open(library.path())?
        .publish_authoritative_snapshot(&snapshot, "missing-source-batch-fixture")?;
    let missing_sources = [
        MissingTrackedSource {
            resource_id: resource.id.to_string(),
            resource_name: resource.name.clone(),
            source: cursor_source,
        },
        MissingTrackedSource {
            resource_id: resource.id.to_string(),
            resource_name: resource.name.clone(),
            source: codex_source,
        },
    ];
    let backend =
        SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path()));

    assert!(backend.persist_source_statuses(
        &missing_sources,
        &[],
        &[],
        &[],
        &[],
        &[],
        &[],
        &[],
        42
    )?);

    let mut store = LibraryStore::open(library.path())?;
    assert_eq!(
        store.authoritative_operation_id()?.as_deref(),
        Some("source-observation-42")
    );
    let persisted = store
        .authoritative_snapshot()?
        .resources
        .into_iter()
        .find(|candidate| candidate.id == resource.id)
        .ok_or("persisted Resource is missing")?;
    assert_eq!(persisted.updated_at, original_updated_at);
    assert!(
        persisted
            .sources
            .iter()
            .all(|source| source.status == SourceStatus::Missing)
    );
    assert!(!backend.persist_source_statuses(
        &missing_sources,
        &[],
        &[],
        &[],
        &[],
        &[],
        &[],
        &[],
        43
    )?);
    assert_eq!(
        LibraryStore::open(library.path())?
            .authoritative_operation_id()?
            .as_deref(),
        Some("source-observation-42")
    );
    Ok(())
}

#[test]
fn source_observation_runs_without_a_window_and_ignores_safe_new_resources()
-> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = root.path().join("home");
    let skill = home.join(".cursor/skills/review");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: Review changes\n---\nReview this change.\n",
    )?;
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
        SqliteLibraryBackend::new(root.path(), HarnessEnvironment::for_home(&home)),
        CoordinatorConfig::default(),
    );
    let generation = coordinator.request_refresh()?;
    let _ = coordinator.execute(LibraryCommand::Refresh { generation })?;
    let result = coordinator.execute(LibraryCommand::ObserveSources {
        generation,
        request: SourceRefreshRequest::full_scan(),
    })?;
    let CommandResult::SourceRefresh {
        read_model, result, ..
    } = result
    else {
        return Err("source observation did not complete".into());
    };

    assert_eq!(read_model.attention_count, 0);
    assert_eq!(result.candidates.len(), 1);
    assert_eq!(
        result.candidates[0].candidate.item.status,
        DiscoveryStatus::New
    );
    assert!(result.watch_roots.contains(&home.join(".cursor")));
    Ok(())
}

#[test]
fn disabled_harnesses_are_detected_without_deeper_source_discovery() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = root.path().join("home");
    let skill = home.join(".cursor/skills/review");
    fs::create_dir_all(&skill)?;
    fs::write(skill.join("SKILL.md"), "# Review\n")?;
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
    let environment = HarnessEnvironment::for_home(&home);
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::with_harness_configuration(
            root.path(),
            environment,
            HarnessConfiguration::new(true, [HarnessId::Codex]),
        ),
        CoordinatorConfig::default(),
    );
    let generation = coordinator.request_refresh()?;
    coordinator.execute(LibraryCommand::Refresh { generation })?;
    let result = coordinator.execute(LibraryCommand::ObserveSources {
        generation,
        request: SourceRefreshRequest::full_scan(),
    })?;
    let CommandResult::SourceRefresh {
        read_model, result, ..
    } = result
    else {
        return Err("source observation did not complete".into());
    };
    let cursor = read_model
        .harnesses
        .iter()
        .find(|summary| summary.harness == HarnessId::Cursor)
        .ok_or("Cursor summary was not published")?;

    assert!(cursor.detected);
    assert_eq!(
        result.candidates,
        [] as [engine::read_models::SourceRefreshCandidate; 0]
    );
    assert!(!result.watch_roots.contains(&home.join(".cursor")));
    Ok(())
}

#[test]
fn catalog_runtime_observation_publishes_bounded_evidence() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = root.path().join("home");
    fs::create_dir_all(home.join(".cursor"))?;
    fs::write(
        home.join(".cursor/version.json"),
        br#"{"version":"0.9.0","capabilities":["skills","agents"]}"#,
    )?;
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
    let environment = HarnessEnvironment::for_home(&home);
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(root.path(), environment),
        CoordinatorConfig::default(),
    );
    let generation = coordinator.request_refresh()?;
    coordinator.execute(LibraryCommand::Refresh { generation })?;
    let result = coordinator.execute(LibraryCommand::ProbeHarnessRuntime {
        generation,
        harness: HarnessId::Cursor,
    })?;
    let CommandResult::Completed { read_model, .. } = result else {
        return Err("runtime probe did not publish a compact model".into());
    };
    let cursor = read_model
        .harnesses
        .iter()
        .find(|summary| summary.harness == HarnessId::Cursor)
        .ok_or("cursor summary was not published")?;
    assert_eq!(
        cursor.runtime_version,
        engine::read_models::HarnessVersionSummary::Observed("0.9.0".into())
    );
    assert_eq!(
        cursor.runtime_evidence.capabilities,
        engine::read_models::HarnessCapabilityEvidenceSummary::Observed(vec![
            "agents".into(),
            "skills".into(),
        ])
    );
    assert_eq!(cursor.runtime_evidence.files_inspected, 1);
    assert!(cursor.runtime_evidence.bytes_inspected > 0);
    assert!(!cursor.runtime_evidence.truncated);
    Ok(())
}

#[cfg(unix)]
#[test]
#[allow(clippy::too_many_lines)]
fn symlinked_claude_skill_adds_a_harness_source_to_the_existing_resource()
-> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::symlink;

    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(home.path().join(".dsh"))?;
    let shared_skill = home.path().join(".agents/skills/agents-sdk");
    fs::create_dir_all(&shared_skill)?;
    let native_content = "---\nname: agents-sdk\ndescription: Build agents\n---\n\n# Agents SDK\n";
    fs::write(shared_skill.join("SKILL.md"), native_content)?;
    let before = fs::read(shared_skill.join("SKILL.md"))?;
    let environment = HarnessEnvironment::for_home(home.path());
    let initial = discover_native_resources(&environment, &[])?;
    assert_eq!(initial.candidates.len(), 1);
    assert_eq!(initial.candidates[0].item.locations.len(), 3);
    assert!(
        initial.candidates[0]
            .item
            .locations
            .iter()
            .any(|location| location.harness == HarnessId::Codex)
    );
    assert!(
        initial.candidates[0]
            .item
            .locations
            .iter()
            .any(|location| location.harness == HarnessId::DeepSeek)
    );

    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: initial.candidates.into_boxed_slice(),
        },
    })?;
    let first_snapshot = load_test_snapshot(library.path())?;
    assert_eq!(first_snapshot.resources[0].sources.len(), 3);

    let claude_skills = home.path().join(".claude/skills");
    fs::create_dir_all(&claude_skills)?;
    let claude_alias = claude_skills.join("agents-sdk");
    symlink("../../.agents/skills/agents-sdk", &claude_alias)?;

    let observation = coordinator.execute(LibraryCommand::ObserveSources {
        generation: coordinator.current_generation()?,
        request: SourceRefreshRequest::full_scan(),
    })?;
    let CommandResult::SourceRefresh { result, .. } = observation else {
        return Err("source observation did not complete".into());
    };
    let candidate = result
        .candidates
        .into_iter()
        .find(|candidate| candidate.candidate.item.name == "agents-sdk")
        .ok_or("symlinked candidate missing")?
        .candidate;
    assert_eq!(candidate.item.status, DiscoveryStatus::Updated);
    assert_eq!(candidate.item.locations.len(), 3);
    // The adopted baseline (V1) and the discovery fingerprint (legacy encoding) identify the
    // same bytes under their own schemes.
    assert!(domain::bundle_digest::bundle_digest_matches(
        &first_snapshot.resources[0].sources[0].adopted_digest,
        &candidate.item.files,
    ));
    assert!(domain::bundle_digest::bundle_digest_matches(
        &candidate.item.fingerprint,
        &candidate.item.files,
    ));

    let mutation = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: vec![candidate].into_boxed_slice(),
        },
    })?;
    assert!(matches!(
        mutation,
        CommandResult::Mutation {
            outcome: MutationOutcome::Adoption {
                linked_count: 1,
                ..
            },
            ..
        }
    ));
    let resource = &load_test_snapshot(library.path())?.resources[0];
    assert_eq!(resource.sources.len(), 4);
    assert!(
        resource
            .sources
            .iter()
            .any(|source| source.harness == HarnessId::ClaudeCode)
    );
    assert!(
        resource
            .sources
            .iter()
            .any(|source| source.harness == HarnessId::Codex)
    );
    assert!(
        fs::symlink_metadata(&claude_alias)?
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(shared_skill.join("SKILL.md"))?, before);
    Ok(())
}

/// An edit made in the harness to a tracked copy that held the head is an edit to that version:
/// observation adopts it as the head, the source takes it as its baseline, and nothing waits for
/// the user.
#[test]
fn observe_sources_adopts_a_native_edit_to_a_copy_holding_the_head() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let native_skill = home.path().join(".cursor/skills/baseline");
    fs::create_dir_all(&native_skill)?;
    fs::write(
        native_skill.join("SKILL.md"),
        "---\nname: baseline\ndescription: Baseline\n---\n\n# Original\n",
    )?;
    let environment = HarnessEnvironment::for_home(home.path());
    let initial = discover_native_resources(&environment, &[])?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: initial.candidates.into_boxed_slice(),
        },
    })?;
    let adopted = load_test_snapshot(library.path())?.resources[0].clone();
    assert_eq!(
        adopted.sources[0].adopted_digest, adopted.bundle_digest,
        "adoption must establish the source baseline"
    );
    assert_eq!(
        adopted.sources[0].observed_digest.as_deref(),
        Some(adopted.bundle_digest.as_str()),
        "adoption records the bytes it read"
    );

    fs::write(
        native_skill.join("SKILL.md"),
        "---\nname: baseline\ndescription: Baseline\n---\n\n# Changed in tool\n",
    )?;
    let observation = coordinator.execute(LibraryCommand::ObserveSources {
        generation: coordinator.current_generation()?,
        request: SourceRefreshRequest::full_scan(),
    })?;
    let CommandResult::SourceRefresh {
        result, read_model, ..
    } = observation
    else {
        return Err("native-edit source observation did not complete".into());
    };
    assert_eq!(
        read_model.attention_count, 0,
        "a native edit raises no review notification"
    );
    let candidate = result
        .candidates
        .into_iter()
        .find(|candidate| candidate.candidate.item.name == "baseline")
        .ok_or("native-edit candidate missing")?
        .candidate;
    // The edited copy is still the tracked copy.
    assert_eq!(candidate.item.status, DiscoveryStatus::Adopted);
    assert_eq!(
        candidate.item.linked_resource_id.as_deref(),
        Some(adopted.id.as_str())
    );
    let settled = load_test_snapshot(library.path())?.resources[0].clone();
    assert_eq!(settled.id, adopted.id);
    assert_eq!(
        settled.entrypoint_content,
        "---\nname: baseline\ndescription: Baseline\n---\n\n# Changed in tool\n"
    );
    assert_eq!(settled.bundle_digest.as_str(), candidate.item.fingerprint);
    let [source] = settled.sources.as_slice() else {
        return Err(format!("one source: {:?}", settled.sources).into());
    };
    assert_eq!(source.adopted_digest, settled.bundle_digest.as_str());
    assert_eq!(
        source.observed_digest.as_deref(),
        Some(settled.bundle_digest.as_str())
    );
    assert!(fs::read_to_string(native_skill.join("SKILL.md"))?.contains("# Changed in tool"));
    Ok(())
}

#[test]
fn detection_loss_pauses_deepseek_source_observation_without_marking_it_missing()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let skill = home.path().join(".agents/skills/shared");
    fs::create_dir_all(home.path().join(".dsh"))?;
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: shared\ndescription: Shared\n---\n\n# Shared\n",
    )?;
    let environment = HarnessEnvironment::for_home(home.path());
    let initial = discover_native_resources_for_harness(&environment, &[], HarnessId::DeepSeek)?;
    assert_eq!(initial.candidates.len(), 1);
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: initial.candidates.into_boxed_slice(),
        },
    })?;

    fs::remove_dir_all(home.path().join(".dsh"))?;
    let observation = coordinator.execute(LibraryCommand::ObserveSources {
        generation: coordinator.current_generation()?,
        request: SourceRefreshRequest::full_scan(),
    })?;
    let CommandResult::SourceRefresh { result, .. } = observation else {
        return Err("DeepSeek source observation did not complete".into());
    };
    assert_eq!(
        result.missing_sources,
        [] as [engine::read_models::MissingTrackedSource; 0]
    );

    let snapshot = load_test_snapshot(library.path())?;
    assert_eq!(snapshot.resources.len(), 1);
    assert!(snapshot.resources[0].sources.iter().any(|source| {
        source.harness == HarnessId::DeepSeek && source.status == SourceStatus::InSync
    }));
    let page = LibraryStore::open(library.path())?.indexed_resource_page(
        &ResourcePageRequest::new(0, 100, "", None).for_harness(HarnessId::DeepSeek),
        &AwaitedDelivery::Nothing,
    )?;
    assert_eq!(page.total_count, 1);
    Ok(())
}

#[test]
fn observe_sources_does_not_replace_canonical_edit_with_unchanged_native_baseline()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let native_skill = home.path().join(".cursor/skills/canonical");
    fs::create_dir_all(&native_skill)?;
    fs::write(
        native_skill.join("SKILL.md"),
        "---\nname: canonical\ndescription: Canonical\n---\n\n# Native baseline\n",
    )?;
    let environment = HarnessEnvironment::for_home(home.path());
    let initial = discover_native_resources(&environment, &[])?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: initial.candidates.into_boxed_slice(),
        },
    })?;
    let adopted = load_test_snapshot(library.path())?.resources[0].clone();

    ResourceAuthoring::default().update_resource_at_current_head(
        library.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: adopted.id.clone(),
            name: adopted.name.clone(),
            description: adopted.description.clone(),
            content: "---\nname: canonical\ndescription: Canonical\n---\n\n# Canonical edit\n"
                .into(),
            tags: adopted.tags.clone(),
        },
    )?;

    let observation = coordinator.execute(LibraryCommand::ObserveSources {
        generation: coordinator.current_generation()?,
        request: SourceRefreshRequest::full_scan(),
    })?;
    let CommandResult::SourceRefresh { result, .. } = observation else {
        return Err("canonical-only source observation did not complete".into());
    };
    let candidate = result
        .candidates
        .into_iter()
        .find(|candidate| candidate.candidate.item.name == "canonical")
        .ok_or("canonical-only candidate missing")?
        .candidate;
    assert_eq!(candidate.item.status, DiscoveryStatus::Adopted);
    assert_ne!(candidate.item.status, DiscoveryStatus::Updated);
    let current = load_test_snapshot(library.path())?.resources[0].clone();
    assert!(current.entrypoint_content.contains("# Canonical edit"));
    let later_source = home.path().join(".claude/skills/canonical");
    fs::create_dir_all(&later_source)?;
    let later_content =
        "---\nname: canonical\ndescription: Later copy\n---\n\n# Later Harness variant\n";
    fs::write(later_source.join("SKILL.md"), later_content)?;
    let CommandResult::SourceRefresh { result, .. } =
        coordinator.execute(LibraryCommand::ObserveSources {
            generation: coordinator.current_generation()?,
            request: SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("later source observation did not complete".into());
    };
    let candidate = result
        .candidates
        .into_iter()
        .find(|candidate| candidate.candidate.item.status == DiscoveryStatus::Updated)
        .ok_or("new Harness variant was not eligible for automatic linking")?
        .candidate;
    assert_eq!(
        candidate.item.linked_resource_id.as_deref(),
        Some(current.id.as_str())
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: vec![candidate].into_boxed_slice(),
        },
    })?;
    let linked = load_test_snapshot(library.path())?.resources[0].clone();
    assert_eq!(linked.bundle_digest, current.bundle_digest);
    assert_eq!(linked.entrypoint_content, current.entrypoint_content);
    assert!(linked.sources.len() > current.sources.len());
    assert_eq!(
        fs::read_to_string(later_source.join("SKILL.md"))?,
        later_content
    );
    Ok(())
}

#[test]
fn newly_discovered_harness_location_does_not_collide_with_legacy_source_ids()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    let claude = home.path().join(".claude/skills/shared");
    fs::create_dir_all(&claude)?;
    let content = "---\nname: shared\ndescription: Shared\n---\n# Shared instructions\n";
    fs::write(claude.join("SKILL.md"), content)?;
    let environment = HarnessEnvironment::for_home(home.path());
    let initial = discover_native_resources(&environment, &[])?;
    assert_eq!(initial.candidates.len(), 1);
    let candidate = &initial.candidates[0];
    let mut input = delivery::adopted_input(candidate)?;
    // Persist the old positional identity scheme to cover existing Libraries, not only
    // Libraries created after the stable source identity fix.
    for (index, source) in input.sources.iter_mut().enumerate() {
        source.id = format!("{}-{index}", candidate.item.id);
    }
    let existing = ResourceAuthoring::default().adopt_native_resource(library.path(), input)?;
    assert_eq!(existing.sources.len(), 2);
    let shared = home.path().join(".agents/skills/shared");
    fs::create_dir_all(&shared)?;
    fs::write(shared.join("SKILL.md"), content)?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment.clone()),
        CoordinatorConfig::default(),
    );
    let scan = refresh_snapshot_resources(
        &load_test_snapshot(library.path())?,
        &environment,
        &mut SourceInventory::default(),
        &SourceRefreshRequest::full_scan(),
        &harnesses::inventory::supported_harnesses(),
    )?;
    assert_eq!(scan.candidates.len(), 1);
    let candidate = scan.candidates[0].candidate.clone();
    assert_eq!(candidate.item.status, DiscoveryStatus::Updated);
    let stable = delivery::adopted_input(&candidate)?;
    let mut reordered = candidate.clone();
    reordered.item.id = "different-coalesced-candidate".into();
    reordered.item.locations.reverse();
    let reversed = delivery::adopted_input(&reordered)?;
    for source in &stable.sources {
        assert!(
            reversed.sources.contains(source),
            "source identity must ignore discovery order and candidate identity"
        );
    }
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: vec![candidate].into_boxed_slice(),
        },
    })?;
    let current = load_test_snapshot(library.path())?;
    assert_eq!(
        current.resources[0].sources.len(),
        4,
        "every newly discovered Harness location must attach"
    );
    for original in &existing.sources {
        assert!(
            current.resources[0].sources.contains(original),
            "existing source identities must remain stable"
        );
    }
    for _ in 0..3 {
        let rescanned = refresh_snapshot_resources(
            &current,
            &environment,
            &mut SourceInventory::default(),
            &SourceRefreshRequest::full_scan(),
            &harnesses::inventory::supported_harnesses(),
        )?;
        assert!(
            rescanned
                .candidates
                .iter()
                .all(|candidate| candidate.candidate.item.status == DiscoveryStatus::Adopted),
            "successful adoption must not be requested on every observation"
        );
    }
    assert_eq!(fs::read_to_string(claude.join("SKILL.md"))?, content);
    assert_eq!(fs::read_to_string(shared.join("SKILL.md"))?, content);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn divergent_same_name_copies_load_automatically_and_survive_cold_start()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let native_roots = [".claude/skills/shared", ".cursor/skills/shared"];
    let contents = [
        "---\nname: shared\ndescription: Claude copy\n---\n\n# Claude instructions\n",
        "---\nname: shared\ndescription: Cursor copy\n---\n\n# Cursor instructions\n",
    ];
    for (path, content) in native_roots.iter().zip(contents) {
        let root = home.path().join(path);
        fs::create_dir_all(&root)?;
        fs::write(root.join("SKILL.md"), content)?;
    }
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path())),
        CoordinatorConfig::default(),
    );
    let CommandResult::SourceRefresh { result, .. } =
        coordinator.execute(LibraryCommand::ObserveSources {
            generation: coordinator.current_generation()?,
            request: SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("source observation did not complete".into());
    };
    assert_eq!(result.candidates.len(), 2);
    assert!(
        result
            .candidates
            .iter()
            .all(|candidate| { candidate.candidate.item.status == DiscoveryStatus::New }),
        "same-name Harness copies must be eligible for automatic adoption"
    );

    // Separate mutations reproduce copies arriving in different desktop adoption batches.
    for candidate in result.candidates {
        let CommandResult::Mutation {
            outcome:
                MutationOutcome::Adoption {
                    remaining_review_count,
                    failures,
                    ..
                },
            ..
        } = coordinator.execute(LibraryCommand::Mutate {
            generation: coordinator.current_generation()?,
            mutation: LibraryMutation::AdoptNativeResources {
                candidates: vec![candidate.candidate].into_boxed_slice(),
            },
        })?
        else {
            return Err("native adoption did not complete".into());
        };
        assert_eq!(remaining_review_count, 0);
        assert!(failures.is_empty(), "{failures:?}");
    }
    let snapshot = load_test_snapshot(library.path())?;
    assert_eq!(snapshot.resources.len(), 1);
    let resource = &snapshot.resources[0];
    assert!(resource.sources.len() >= 2);
    // The copy that joined by name with other bytes stays the user's: in sync, with the
    // Library version it joined as its baseline.
    assert!(resource.sources.iter().all(|source| {
        source.status == domain::resource::SourceStatus::InSync
            && source.adopted_digest == resource.bundle_digest.as_str()
    }));
    drop(coordinator);
    let reopened = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path())),
        CoordinatorConfig::default(),
    );
    let CommandResult::SourceRefresh { result, .. } =
        reopened.execute(LibraryCommand::ObserveSources {
            generation: reopened.current_generation()?,
            request: SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("cold-start observation did not complete".into());
    };
    assert_eq!(result.candidates.len(), 2);
    let mut statuses = result
        .candidates
        .iter()
        .map(|candidate| format!("{:?}", candidate.candidate.item.status))
        .collect::<Vec<_>>();
    statuses.sort();
    assert_eq!(
        statuses,
        ["Adopted", "Adopted"],
        "after a cold start both copies are the tracked copies"
    );
    for (path, content) in native_roots.iter().zip(contents) {
        assert_eq!(
            fs::read_to_string(home.path().join(path).join("SKILL.md"))?,
            content
        );
    }
    Ok(())
}

#[test]
fn indexed_refresh_preserves_unaffected_source_bytes() -> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    for (directory, name) in [(".cursor", "cursor"), (".config/opencode", "opencode")] {
        let root = home.path().join(directory).join("skills").join(name);
        fs::create_dir_all(&root)?;
        fs::write(
            root.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: fixture\n---\n# Original\n"),
        )?;
    }
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), HarnessEnvironment::for_home(home.path())),
        CoordinatorConfig::default(),
    );
    let generation = coordinator.request_refresh()?;
    coordinator.execute(LibraryCommand::Refresh { generation })?;
    let observe = |generation, request| -> Result<_, Box<dyn Error>> {
        let CommandResult::SourceRefresh { result, .. } =
            coordinator.execute(LibraryCommand::ObserveSources {
                generation,
                request,
            })?
        else {
            return Err("source observation did not complete".into());
        };
        Ok(result)
    };
    let initial = observe(generation, SourceRefreshRequest::full_scan())?;
    let original_files = initial
        .candidates
        .iter()
        .find(|candidate| candidate.candidate.item.name == "opencode")
        .ok_or("initial OpenCode candidate missing")?
        .candidate
        .files
        .clone();
    fs::write(
        home.path()
            .join(".config/opencode/skills/opencode/SKILL.md"),
        "---\nname: opencode\ndescription: fixture\n---\n# Modified\n",
    )?;
    let generation = coordinator.request_refresh()?;
    coordinator.execute(LibraryCommand::Refresh { generation })?;
    let localized = observe(
        generation,
        SourceRefreshRequest::dirty_roots([home.path().join(".cursor/skills")]),
    )?;
    let retained = localized
        .candidates
        .iter()
        .find(|candidate| candidate.candidate.item.name == "opencode")
        .ok_or("retained OpenCode candidate missing")?;
    assert!(Arc::ptr_eq(&original_files, &retained.candidate.files));
    let verified = observe(generation, SourceRefreshRequest::full_scan())?;
    let refreshed = verified
        .candidates
        .iter()
        .find(|candidate| candidate.candidate.item.name == "opencode")
        .ok_or("verified OpenCode candidate missing")?;
    assert_ne!(original_files, refreshed.candidate.files);
    Ok(())
}

#[test]
fn source_inventory_localizes_cursor_changes_and_retains_unaffected_harnesses()
-> Result<(), Box<dyn Error>> {
    let home = tempdir()?;
    let environment = HarnessEnvironment::for_home(home.path());
    let roots = [
        (
            HarnessId::ClaudeCode,
            home.path().join(".claude/skills/claude"),
        ),
        (HarnessId::Codex, home.path().join(".codex/skills/codex")),
        (HarnessId::Cursor, home.path().join(".cursor/skills/cursor")),
        (
            HarnessId::OpenCode,
            home.path().join(".config/opencode/skills/opencode"),
        ),
    ];
    for (_, root) in &roots {
        fs::create_dir_all(root)?;
        let name = root
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("fixture resource name missing")?;
        fs::write(
            root.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name}\n---\n\n# {name}\n"),
        )?;
    }
    let snapshot: LibrarySnapshot = serde_json::from_value(json!({
        "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION,
        "resources": [],
        "projects": [],
        "targets": [],
        "installations": [],
        "history": [],
        "harnesses": []
    }))?;
    let mut inventory = source_reconciliation::SourceInventory::default();
    let first = inventory.refresh(&snapshot, &environment, &SourceRefreshRequest::full_scan())?;
    assert_eq!(first.candidates.len(), roots.len());
    let retained_claude_files = first
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "claude")
        .ok_or("Claude candidate missing from initial inventory")?
        .files
        .clone();
    assert_eq!(inventory.scan_counts().len(), SUPPORTED_HARNESSES.len());
    assert!(inventory.scan_counts().values().all(|count| *count == 1));

    fs::write(
        roots[2].1.join("SKILL.md"),
        "---\nname: cursor\ndescription: cursor\n---\n\n# Cursor changed\n",
    )?;
    let second = inventory.refresh(
        &snapshot,
        &environment,
        &SourceRefreshRequest::dirty_roots(vec![home.path().join(".cursor/skills")]),
    )?;
    assert_eq!(second.candidates.len(), roots.len());
    assert_eq!(inventory.scan_counts()[&HarnessId::Cursor], 2);
    for harness in [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::OpenCode] {
        assert_eq!(inventory.scan_counts()[&harness], 1);
    }
    let retained_claude = second
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "claude")
        .ok_or("Claude candidate missing from partial refresh")?;
    assert!(std::sync::Arc::ptr_eq(
        &retained_claude_files,
        &retained_claude.files
    ));
    assert!(second.candidates.iter().any(|candidate| {
        candidate.item.name == "cursor"
            && candidate.item.entrypoint_path == "SKILL.md"
            && candidate.files.iter().any(|file| {
                file.content
                    .windows(b"# Cursor changed".len())
                    .any(|window| window == b"# Cursor changed")
            })
    }));
    Ok(())
}

/// The watcher reports the layout folder that changed (`~/.cursor/skills`) or a path inside it,
/// never the harness's top-level folder: either localises the scan to the harnesses reading it.
#[test]
fn source_inventory_localizes_layout_root_changes() -> Result<(), Box<dyn Error>> {
    let home = tempdir()?;
    let environment = HarnessEnvironment::for_home(home.path());
    let cursor = home.path().join(".cursor/skills/cursor");
    let claude = home.path().join(".claude/skills/claude");
    for root in [&cursor, &claude] {
        fs::create_dir_all(root)?;
        fs::write(
            root.join("SKILL.md"),
            "---\nname: fixture\ndescription: fixture\n---\n\n# Fixture\n",
        )?;
    }
    let snapshot: LibrarySnapshot = serde_json::from_value(json!({
        "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION,
        "resources": [],
        "projects": [],
        "targets": [],
        "installations": [],
        "history": [],
        "harnesses": []
    }))?;
    let mut inventory = source_reconciliation::SourceInventory::default();
    inventory.refresh(&snapshot, &environment, &SourceRefreshRequest::full_scan())?;
    let readers_of = |root: &std::path::Path| {
        SUPPORTED_HARNESSES
            .iter()
            .copied()
            .filter(|harness| {
                harnesses::discovery::discovery_watch_roots_for_harnesses(
                    &environment,
                    &[],
                    [*harness],
                )
                .iter()
                .any(|watched| root.starts_with(watched))
            })
            .collect::<Vec<_>>()
    };
    let cursor_readers = readers_of(&cursor);
    assert!(cursor_readers.contains(&HarnessId::Cursor));
    assert!(!cursor_readers.contains(&HarnessId::Codex));

    for (scan, dirty) in [
        (2, home.path().join(".cursor/skills")),
        (3, cursor.join("SKILL.md")),
    ] {
        inventory.refresh(
            &snapshot,
            &environment,
            &SourceRefreshRequest::dirty_roots([dirty]),
        )?;
        for (harness, count) in inventory.scan_counts() {
            let expected = if cursor_readers.contains(harness) {
                scan
            } else {
                1
            };
            assert_eq!(*count, expected, "{harness:?} scans");
        }
    }
    Ok(())
}

/// Warnings logged while `run` runs on this thread, by message and fields.
fn warnings_logged(run: impl FnOnce()) -> Vec<String> {
    use tracing_subscriber::layer::SubscriberExt as _;
    #[derive(Clone, Default)]
    struct Warnings(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            struct Fields(String);
            impl tracing::field::Visit for Fields {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    use std::fmt::Write as _;
                    let _ = write!(self.0, " {}={value:?}", field.name());
                }
            }
            if *event.metadata().level() == tracing::Level::WARN {
                let mut fields = Fields(String::new());
                event.record(&mut fields);
                if let Ok(mut warnings) = self.0.lock() {
                    warnings.push(fields.0);
                }
            }
        }
    }
    // A second dispatcher keeps callsite interest per thread (see the scheduler's span tests).
    let _second_dispatcher = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let warnings = Warnings::default();
    tracing::subscriber::with_default(tracing_subscriber::registry().with(warnings.clone()), run);
    warnings
        .0
        .lock()
        .map_or_default(|warnings| warnings.clone())
}

/// A dangling link in a harness folder is reported once, with its path, not on every scan, and
/// never as an incomplete observation.
#[cfg(unix)]
#[test]
fn two_scans_of_a_broken_link_log_one_warning() -> Result<(), Box<dyn Error>> {
    let home = tempdir()?;
    let environment = HarnessEnvironment::for_home(home.path());
    let skills = home.path().join(".cursor/skills");
    fs::create_dir_all(&skills)?;
    let broken = skills.join("gone");
    std::os::unix::fs::symlink(home.path().join("nowhere"), &broken)?;
    let snapshot: LibrarySnapshot = serde_json::from_value(json!({
        "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION,
        "resources": [],
        "projects": [],
        "targets": [],
        "installations": [],
        "history": [],
        "harnesses": []
    }))?;
    let mut inventory = source_reconciliation::SourceInventory::default();
    let mut results = Vec::new();
    let warnings = warnings_logged(|| {
        for _ in 0..2 {
            results.push(inventory.refresh(
                &snapshot,
                &environment,
                &SourceRefreshRequest::full_scan(),
            ));
        }
    });
    for result in results {
        result?;
    }
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains(&broken.display().to_string()),
        "{warnings:?}"
    );
    assert!(!warnings[0].contains("incomplete"), "{warnings:?}");
    Ok(())
}

#[test]
fn source_inventory_full_fallback_handles_deletion_and_ambiguous_dirty_roots()
-> Result<(), Box<dyn Error>> {
    let home = tempdir()?;
    let environment = HarnessEnvironment::for_home(home.path());
    let cursor = home.path().join(".cursor/skills/deleted");
    fs::create_dir_all(&cursor)?;
    fs::write(
        cursor.join("SKILL.md"),
        "---\nname: deleted\ndescription: deleted\n---\n\n# Deleted\n",
    )?;
    let snapshot: LibrarySnapshot = serde_json::from_value(json!({
        "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION,
        "resources": [],
        "projects": [],
        "targets": [],
        "installations": [],
        "history": [],
        "harnesses": []
    }))?;
    let mut inventory = source_reconciliation::SourceInventory::default();
    let first = inventory.refresh(&snapshot, &environment, &SourceRefreshRequest::full_scan())?;
    assert_eq!(first.candidates.len(), 1);
    let renamed = home.path().join(".cursor/skills/renamed");
    fs::rename(&cursor, &renamed)?;
    let after_rename =
        inventory.refresh(&snapshot, &environment, &SourceRefreshRequest::full_scan())?;
    assert_eq!(after_rename.candidates.len(), 1);
    assert!(
        after_rename.candidates[0]
            .item
            .locations
            .iter()
            .any(|location| location.real_path.contains("/renamed"))
    );

    fs::remove_dir_all(&renamed)?;
    let after_delete =
        inventory.refresh(&snapshot, &environment, &SourceRefreshRequest::full_scan())?;
    assert_eq!(
        after_delete.candidates,
        [] as [domain::discovery::DiscoveryCandidate; 0]
    );

    let before_counts = inventory.scan_counts().clone();
    let after_ambiguous = inventory.refresh(
        &snapshot,
        &environment,
        &SourceRefreshRequest::dirty_roots(vec![home.path().join("unknown-root")]),
    )?;
    assert_eq!(
        after_ambiguous.candidates,
        [] as [domain::discovery::DiscoveryCandidate; 0]
    );
    assert!(
        inventory
            .scan_counts()
            .iter()
            .all(|(harness, count)| *count > before_counts[harness])
    );
    Ok(())
}

/// macOS empties a Library kept under `/tmp`: every file goes, folders stay. A harness copy whose
/// bytes still match restores the canonical bundle and its current revision silently.
#[test]
fn observe_sources_restores_emptied_library_files_from_a_matching_harness_copy()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let native_skill = home.path().join(".cursor/skills/emptied");
    fs::create_dir_all(native_skill.join("references"))?;
    fs::write(
        native_skill.join("SKILL.md"),
        "---\nname: emptied\ndescription: Emptied\n---\n\n# Original\n",
    )?;
    fs::write(native_skill.join("references/notes.md"), "# Notes\n")?;
    let environment = HarnessEnvironment::for_home(home.path());
    let initial = discover_native_resources(&environment, &[])?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: initial.candidates.into_boxed_slice(),
        },
    })?;
    let adopted = load_test_snapshot(library.path())?.resources[0].clone();

    empty_library_files(library.path(), adopted.id.as_str())?;
    assert!(
        LibraryStore::open(library.path())?
            .resource(adopted.id.as_str())
            .is_err()
    );

    let observation = coordinator.execute(LibraryCommand::ObserveSources {
        generation: coordinator.current_generation()?,
        request: SourceRefreshRequest::full_scan(),
    })?;
    let CommandResult::SourceRefresh { read_model, .. } = observation else {
        return Err("source observation did not complete".into());
    };
    assert_eq!(read_model.attention_count, 0, "repair must stay silent");

    let restored = LibraryStore::open(library.path())?
        .resource(adopted.id.as_str())?
        .ok_or("restored resource missing")?;
    assert_eq!(restored.bundle_digest, adopted.bundle_digest);
    assert!(restored.entrypoint_content.contains("# Original"));
    let CommandResult::Revisions { revisions, .. } =
        coordinator.execute(LibraryCommand::ReadResourceRevisions {
            generation: coordinator.current_generation()?,
            resource_id: ResourceId::try_new(adopted.id.as_str().to_owned())?,
            limit: 10,
            include_unpublished: false,
        })?
    else {
        return Err("revision history did not complete".into());
    };
    assert!(
        revisions[0].content_available,
        "current revision bytes restored"
    );
    Ok(())
}

/// A harness copy that differs from the manifest is never used to restore emptied Library files;
/// it is the user's.
#[test]
fn observe_sources_does_not_restore_emptied_library_files_from_a_differing_harness_copy()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    let native_skill = home.path().join(".cursor/skills/emptied");
    fs::create_dir_all(native_skill.join("references"))?;
    fs::write(
        native_skill.join("SKILL.md"),
        "---\nname: emptied\ndescription: Emptied\n---\n\n# Original\n",
    )?;
    fs::write(native_skill.join("references/notes.md"), "# Notes\n")?;
    let environment = HarnessEnvironment::for_home(home.path());
    let initial = discover_native_resources(&environment, &[])?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        SqliteLibraryBackend::new(library.path(), environment),
        CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources {
            candidates: initial.candidates.into_boxed_slice(),
        },
    })?;
    let adopted = load_test_snapshot(library.path())?.resources[0].clone();
    empty_library_files(library.path(), adopted.id.as_str())?;
    fs::write(
        native_skill.join("SKILL.md"),
        "---\nname: emptied\ndescription: Emptied\n---\n\n# Changed\n",
    )?;

    let observation = coordinator.execute(LibraryCommand::ObserveSources {
        generation: coordinator.current_generation()?,
        request: SourceRefreshRequest::full_scan(),
    })?;

    assert!(matches!(observation, CommandResult::SourceRefresh { .. }));
    let canonical = library
        .path()
        .join("resources")
        .join(adopted.id.as_str())
        .join("canonical");
    assert!(!canonical.join("SKILL.md").exists());
    assert!(!canonical.join("references/notes.md").exists());
    assert!(
        LibraryStore::open(library.path())?
            .resource(adopted.id.as_str())
            .is_err()
    );
    Ok(())
}

/// Deletes every file under a Resource's canonical and revision folders, keeping the folders, as
/// macOS does to a Library kept under `/tmp`.
fn empty_library_files(library: &Path, resource_id: &str) -> Result<(), Box<dyn Error>> {
    for folder in ["resources", "revisions"] {
        let mut pending = vec![library.join(folder).join(resource_id)];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(&directory)? {
                let path = entry?.path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    fs::remove_file(path)?;
                }
            }
        }
    }
    Ok(())
}
