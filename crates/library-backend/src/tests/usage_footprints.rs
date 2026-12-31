//! Usage snapshots, activity history, and token footprints.

use super::*;

#[test]
fn usage_snapshot_does_not_acquire_the_writer_lock() -> Result<(), Box<dyn Error>> {
    let missing_root = tempdir()?;
    let missing_home = tempdir()?;
    let mut missing_backend = SqliteLibraryBackend::new(
        missing_root.path(),
        installed_home_environment(missing_home.path()),
    );
    assert_eq!(
        missing_backend.load_usage_snapshot()?,
        UsageRepositorySnapshot::default()
    );
    assert!(!LibraryStore::database_path(missing_root.path()).exists());

    let root = tempdir()?;
    let home = tempdir()?;
    let resource = ResourceAuthoring::default().create_resource(
        root.path(),
        skill_input("Usage snapshot resource", "# Usage snapshot\n"),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    store.clear_activity_history(100)?;
    store.record_activity_events(
        &[],
        Some(&engine::usage::UsageCheckpoint {
            source: engine::usage::UsageSourceKey::new(
                HarnessId::Codex,
                engine::usage::UsageSourceId::try_new("usage-lock-test")?,
            ),
            observer_version: 1,
            cursor: "{}".into(),
            observing_since_ms: 100,
            last_scan_at_ms: Some(200),
            coverage: engine::usage::UsageSourceCoverage::Complete {
                available_since_ms: Some(100),
                covered_through_ms: 200,
            },
        }),
    )?;
    drop(store);
    let backend = SqliteLibraryBackend::new(root.path(), installed_home_environment(home.path()));
    let _session = LibraryWriteSession::acquire(root.path())?;
    let mut backend = backend;
    let snapshot = backend.load_usage_snapshot()?;
    assert_eq!(snapshot.resources.len(), 1);
    assert_eq!(snapshot.resources[0].resource_id.as_str(), resource.id);
    assert_eq!(snapshot.history_start_ms, Some(100));
    assert_eq!(snapshot.checkpoints.len(), 1);
    assert_eq!(snapshot.checkpoints[0].cursor, "{}");
    Ok(())
}

#[test]
fn clear_activity_history_uses_metadata_only_mutation_ledger() -> Result<(), Box<dyn Error>> {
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
    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        root.path().to_path_buf(),
        installed_home_environment(root.path().join("home")),
    ));
    let effective_at_ms = 1_735_689_600_000;
    let result = coordinator.mutate(LibraryMutation::ClearActivityHistory { effective_at_ms })?;
    assert!(matches!(
        result,
        CommandResult::Mutation {
            outcome: MutationOutcome::ActivityHistoryCleared {
                events_removed: 0,
                effective_at_ms: committed_at_ms,
            },
            ..
        } if committed_at_ms == effective_at_ms
    ));
    let store = LibraryStore::open(root.path())?;
    assert_eq!(store.activity_history_start_ms()?, Some(effective_at_ms));
    let operations = store.operations(None)?;
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].kind, "clear-activity-history");
    assert_eq!(operations[0].state, OperationLedgerState::Complete);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&operations[0].details_json)?
            .get("effectiveAtMs")
            .and_then(serde_json::Value::as_i64),
        Some(effective_at_ms)
    );
    let invalid = coordinator.mutate(LibraryMutation::ClearActivityHistory {
        effective_at_ms: -1,
    });
    assert!(matches!(
        invalid,
        Err(CoordinatorError::InvalidCommand { .. })
    ));
    assert_eq!(LibraryStore::open(root.path())?.operations(None)?.len(), 1);
    Ok(())
}

#[test]
fn resource_mutation_populates_current_footprint_without_activity_samples()
-> Result<(), Box<dyn Error>> {
    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".cursor/skills"))?;
    fs::write(
        library.path().join("state.json"),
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
    let environment = installed_home_environment(home.path());
    let coordinator = test_coordinator(SqliteLibraryBackend::new(library.path(), environment));
    let created = coordinator.mutate(LibraryMutation::CreateResource {
        input: skill_input(
            "Footprint without activity",
            "# Footprint\n\nUse this skill.",
        ),
        project_id: None,
        idempotency_key: None,
    })?;
    let CommandResult::Mutation {
        outcome: MutationOutcome::Resource { resource_id },
        ..
    } = created
    else {
        return Err("resource creation did not complete".into());
    };
    let generation = coordinator.request_refresh()?;
    assert!(matches!(
        coordinator.execute(LibraryCommand::Refresh { generation })?,
        CommandResult::Completed { .. }
    ));
    let page = coordinator.execute(LibraryCommand::ReadResourcePage {
        generation: coordinator.current_generation()?,
        request: ResourcePageRequest {
            offset: 0,
            limit: 25,
            query: String::new(),
            kind: None,
            harness: None,
            scope: engine::queries::ResourceScope::default(),
            activity_window: ActivityWindow::Lifetime,
            sort: ResourceSort::CurrentFootprintDescending,
            instruction_filter: engine::queries::ResourceInstructionFilter::All,
            off_filter: engine::queries::ResourceOffFilter::All,
            tag: None,
            source: None,
            not_synced: false,
        },
    })?;
    let CommandResult::Page { page, .. } = page else {
        return Err("resource page did not complete".into());
    };
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].id, resource_id.as_str());
    assert!(
        page.entries[0]
            .insights
            .current_instruction_tokens
            .is_some()
    );
    assert_eq!(page.entries[0].insights.average_tokens_per_load, None);
    Ok(())
}

#[test]
fn activity_observation_backfills_a_missing_current_footprint() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".cursor/skills"))?;
    let resource = ResourceAuthoring::default().create_resource(
        root.path(),
        skill_input(
            "Backfilled footprint",
            "# Backfilled footprint\n\nUse this skill.",
        ),
    )?;
    let store = LibraryStore::open(root.path())?;
    assert_eq!(
        store.current_token_footprints(&resource.id, &resource.bundle_digest)?,
        [] as [storage::library_store::ResourceTokenFootprint; 0]
    );
    assert_eq!(store.resources_missing_token_footprints()?.len(), 1);
    drop(store);

    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        root.path(),
        installed_home_environment(home.path()),
    ));
    let generation = coordinator.request_refresh()?;
    assert!(matches!(
        coordinator.execute(LibraryCommand::Refresh { generation })?,
        CommandResult::Completed { .. }
    ));
    let request = ResourcePageRequest {
        offset: 0,
        limit: 25,
        query: String::new(),
        kind: None,
        harness: None,
        scope: engine::queries::ResourceScope::default(),
        activity_window: ActivityWindow::Lifetime,
        sort: ResourceSort::Name,
        instruction_filter: engine::queries::ResourceInstructionFilter::All,
        off_filter: engine::queries::ResourceOffFilter::All,
        tag: None,
        source: None,
        not_synced: false,
    };
    let first_page = coordinator.execute(LibraryCommand::ReadResourcePage {
        generation: coordinator.current_generation()?,
        request: request.clone(),
    })?;
    let CommandResult::Page {
        page: first_page, ..
    } = first_page
    else {
        return Err("first resource page did not complete".into());
    };
    assert_eq!(first_page.entries.len(), 1);
    assert_eq!(first_page.entries[0].id, resource.id);
    assert_eq!(
        first_page.entries[0].insights.current_instruction_tokens,
        None
    );
    assert_eq!(
        LibraryStore::open(root.path())?
            .resources_missing_token_footprints()?
            .len(),
        1
    );

    assert!(matches!(
        coordinator.execute(LibraryCommand::ObserveActivity {
            generation: coordinator.current_generation()?,
            request: ActivityScanRequest::full_scan(),
        })?,
        CommandResult::ActivityObserved {
            state_changed: true,
            ..
        }
    ));
    let page = coordinator.execute(LibraryCommand::ReadResourcePage {
        generation: coordinator.current_generation()?,
        request,
    })?;
    let CommandResult::Page { page, .. } = page else {
        return Err("resource page did not complete".into());
    };
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].id, resource.id);
    assert!(
        page.entries[0]
            .insights
            .current_instruction_tokens
            .is_some()
    );
    Ok(())
}

#[test]
fn token_footprint_mutation_refresh_only_verifies_the_affected_resource()
-> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let mut resources = Vec::new();
    for name in ["Changed skill", "Unchanged skill"] {
        resources.push(authoring.create_resource(root.path(), skill_input(name, "# Short skill"))?);
    }
    let backend = SqliteLibraryBackend::new(root.path(), installed_home_environment(home.path()));
    refresh_every_footprint(&backend)?;
    let unaffected = &resources[1];
    let retained = backend.with_index_store(|store| {
        store.current_token_footprints(&unaffected.id, &unaffected.bundle_digest)
    })?;
    assert_ne!(
        retained,
        [] as [storage::library_store::ResourceTokenFootprint; 0]
    );
    let input = UpdateResourceInput {
        invocation_policy: domain::resource::InvocationPolicy::default(),
        id: resources[0].id.clone(),
        name: resources[0].name.clone(),
        description: resources[0].description.clone(),
        content: "# Updated skill\n\nFollow these expanded instructions.\n".repeat(30),
        tags: Vec::new(),
    };
    let changed = authoring.update_resource_at_current_head(root.path(), input)?;
    let canonical_path = |resource: &domain::resource::Resource| {
        root.path()
            .join("resources")
            .join(&resource.id)
            .join("canonical")
            .join(&resource.files[0].relative_path)
    };
    fs::write(canonical_path(unaffected), "invalid unrelated bytes")?;
    // Not a payload that decodes: reading any of the unaffected Resource's metadata fails.
    rusqlite::Connection::open(LibraryStore::database_path(root.path()))?.execute(
        "UPDATE resources SET payload_json = '{}' WHERE id = ?1",
        [unaffected.id.as_str()],
    )?;
    let effects = backend.committed_resource_outcome(&changed)?.effects();
    backend.refresh_mutation_token_footprints(&effects)?;
    let current = backend.with_index_store(|store| {
        store.current_token_footprints(&changed.id, &changed.bundle_digest)
    })?;
    assert_ne!(
        current,
        [] as [storage::library_store::ResourceTokenFootprint; 0]
    );
    assert!(
        current
            .iter()
            .all(|footprint| footprint.instruction_tokens > 100)
    );
    assert_eq!(
        retained,
        backend.with_index_store(|store| {
            store.current_token_footprints(&unaffected.id, &unaffected.bundle_digest)
        })?
    );
    assert_eq!(
        backend.with_index_store(|store| {
            store.current_token_footprints(&resources[0].id, &resources[0].bundle_digest)
        })?,
        [] as [storage::library_store::ResourceTokenFootprint; 0]
    );
    fs::write(canonical_path(&changed), "invalid selected bytes")?;
    backend.refresh_mutation_token_footprints(&effects)?;
    assert_eq!(
        current,
        backend.with_index_store(|store| {
            store.current_token_footprints(&changed.id, &changed.bundle_digest)
        })?,
        "a Resource that can't be read keeps the footprint it had"
    );
    Ok(())
}

#[test]
fn adoption_token_footprints_preserve_unrelated_cache_rows() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = tempdir()?;
    let native_root = home.path().join(".cursor/skills/new-skill");
    fs::create_dir_all(&native_root)?;
    fs::write(
        native_root.join("SKILL.md"),
        skill_md("new-skill", "New native skill", "New skill"),
    )?;
    let unrelated = ResourceAuthoring::default().create_resource(
        root.path(),
        skill_input("Unrelated resource", "# Existing skill"),
    )?;
    let environment = installed_home_environment(home.path());
    let mut scan = discover_native_resources(&environment, &[])?;
    assert_eq!(scan.candidates.len(), 1);
    let mut blocked = scan.candidates[0].clone();
    blocked.item.status = DiscoveryStatus::Blocked;
    scan.candidates.push(blocked);
    let backend = SqliteLibraryBackend::new(root.path(), environment);
    refresh_every_footprint(&backend)?;
    let mut retained = backend.with_index_store(|store| {
        store.current_token_footprints(&unrelated.id, &unrelated.bundle_digest)
    })?;
    assert_ne!(
        retained,
        [] as [storage::library_store::ResourceTokenFootprint; 0]
    );
    for footprint in &mut retained {
        footprint.primary_relative_path = "obsolete/SKILL.md".into();
    }
    backend.with_index_store(|store| store.upsert_token_footprints(&retained))?;
    let outcome = backend.adopt_native_resources(&scan.candidates)?;
    assert!(matches!(
        outcome,
        MutationOutcome::Adoption {
            adopted_count: 1,
            remaining_review_count: 1,
            ..
        }
    ));
    assert_eq!(
        retained,
        backend.with_index_store(|store| {
            store.current_token_footprints(&unrelated.id, &unrelated.bundle_digest)
        })?
    );
    let snapshot =
        backend.with_authoritative_index_store(|store| store.authoritative_metadata_snapshot())?;
    let adopted = snapshot
        .resources
        .iter()
        .find(|resource| resource.id != unrelated.id)
        .ok_or("adopted Resource is missing")?;
    let MutationOutcome::Adoption { resource_ids, .. } = &outcome else {
        return Err("expected adoption result".into());
    };
    assert_eq!(
        resource_ids.as_ref(),
        &[storage::test_support::test_id::<ResourceId>(
            adopted.id.clone()
        )]
    );
    assert_ne!(
        backend.with_index_store(|store| {
            store.current_token_footprints(&adopted.id, &adopted.bundle_digest)
        })?,
        [] as [storage::library_store::ResourceTokenFootprint; 0]
    );
    Ok(())
}

#[test]
fn token_footprint_scan_reuses_the_current_target_cache_key() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".cursor/skills"))?;
    let resource = ResourceAuthoring::default().create_resource(
        root.path(),
        skill_input("Cacheable skill", "# Cacheable skill\n\nUse this skill."),
    )?;
    let environment = installed_home_environment(home.path());
    let mut snapshot = LibraryStore::open(root.path())?.authoritative_snapshot()?;
    apply_harness_inventory(&mut snapshot, &environment);
    let backend = SqliteLibraryBackend::new(root.path(), environment);

    let first = backend.token_footprints_of(&resource, &snapshot)?;
    assert_eq!(first.len(), domain::harness::HarnessId::BUILT_IN.len());
    backend.with_index_store(|store| store.upsert_token_footprints(&first).map(|_| ()))?;
    let second = backend.token_footprints_of(&resource, &snapshot)?;
    assert_eq!(second, first);
    let cached = backend.with_index_store(|store| {
        store.current_token_footprints(&resource.id, &resource.bundle_digest)
    })?;
    assert_eq!(cached.len(), first.len());
    assert!(
        first
            .iter()
            .all(|expected| cached.iter().any(|actual| actual == expected))
    );
    assert!(cached.iter().any(|footprint| footprint.harness == "cursor"));
    assert!(
        cached
            .iter()
            .all(|footprint| !footprint.primary_relative_path.is_empty())
    );

    let mut stale = first
        .iter()
        .find(|footprint| footprint.harness == "cursor")
        .ok_or("cursor footprint is missing")?
        .clone();
    let current_primary_path = stale.primary_relative_path.clone();
    let stale_target_identity = stale.target_identity.clone();
    stale.primary_relative_path = "obsolete/SKILL.md".into();
    stale.instruction_tokens = stale.instruction_tokens.saturating_add(1);
    backend.with_index_store(|store| store.upsert_token_footprints(&[stale]))?;
    let recomputed = backend.token_footprints_of(&resource, &snapshot)?;
    assert_eq!(recomputed.len(), first.len());
    assert!(
        recomputed.iter().any(|footprint| {
            footprint.target_identity == stale_target_identity
                && footprint.primary_relative_path == current_primary_path
        }),
        "a cached row at a moved primary path does not satisfy the lookup"
    );
    backend.with_index_store(|store| store.upsert_token_footprints(&recomputed))?;
    let retained = backend.with_index_store(|store| {
        store.current_token_footprints(&resource.id, &resource.bundle_digest)
    })?;
    assert_eq!(retained.len(), recomputed.len());
    assert!(
        recomputed
            .iter()
            .all(|expected| retained.iter().any(|actual| actual == expected))
    );
    Ok(())
}

/// At launch only Resources without a footprint are read. One that can't be stays without, and
/// the rest still get theirs.
#[test]
fn launch_fills_in_only_the_missing_footprints() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".cursor/skills"))?;
    let [counted, missing, damaged] = ["Counted", "Missing", "Damaged"].map(|name| {
        ResourceAuthoring::default()
            .create_resource(root.path(), skill_input(name, "# Skill\n\nUse this skill."))
    });
    let (counted, missing, damaged) = (counted?, missing?, damaged?);
    let mut backend =
        SqliteLibraryBackend::new(root.path(), installed_home_environment(home.path()));
    let marked = claude_footprint(&counted, 123_456);
    backend.with_index_store(|store| store.upsert_token_footprints(&[marked]))?;
    fs::write(
        root.path()
            .join("resources")
            .join(damaged.id.as_str())
            .join("canonical/SKILL.md"),
        "changed by something else",
    )?;

    assert!(backend.initialize_current_token_footprints());

    let footprints = |resource: &domain::resource::Resource| {
        backend.with_index_store(|store| {
            store.current_token_footprints(&resource.id, &resource.bundle_digest)
        })
    };
    assert_eq!(
        footprints(&counted)?
            .iter()
            .map(|footprint| footprint.instruction_tokens)
            .collect::<Vec<_>>(),
        [123_456],
        "a Resource with a footprint is left alone"
    );
    assert_eq!(
        footprints(&missing)?.len(),
        domain::harness::HarnessId::BUILT_IN.len()
    );
    assert!(footprints(&damaged)?.is_empty());
    Ok(())
}

fn refresh_every_footprint(backend: &SqliteLibraryBackend) -> Result<(), Box<dyn Error>> {
    let snapshot =
        backend.with_authoritative_index_store(|store| store.authoritative_metadata_snapshot())?;
    let resource_ids = snapshot
        .resources
        .iter()
        .map(|resource| resource.id.clone())
        .collect();
    Ok(backend.refresh_current_token_footprints(&resource_ids)?)
}

fn claude_footprint(
    resource: &domain::resource::Resource,
    instruction_tokens: u64,
) -> storage::library_store::ResourceTokenFootprint {
    storage::library_store::ResourceTokenFootprint {
        resource_id: resource.id.to_string(),
        bundle_digest: resource.bundle_digest.to_string(),
        harness: "claude-code".into(),
        scope: "user".into(),
        target_identity: "claude-code-user".into(),
        primary_relative_path: "SKILL.md".into(),
        tokenizer_profile: "test-bpe".into(),
        adapter_contract_version: 1,
        instruction_tokens,
        supporting_text_tokens: 0,
        full_text_tokens: instruction_tokens,
        excluded_file_count: 0,
        computed_at_ms: 1,
        listing_tokens: None,
        listing_chars: None,
    }
}

fn claude_skill_load_batch(
    loads: &[(&str, &str, i64)],
) -> Result<engine::usage::UsageObservationBatch, Box<dyn Error>> {
    use engine::insights::activity::{ActivityConfidence, ActivityObservation};
    use engine::usage::{
        UsageCheckpoint, UsageObservationBatch, UsageSourceCoverage, UsageSourceId, UsageSourceKey,
    };
    let source = UsageSourceKey::new(
        HarnessId::ClaudeCode,
        UsageSourceId::try_new("projects-jsonl-v1")?,
    );
    Ok(UsageObservationBatch {
        source: source.clone(),
        observations: loads
            .iter()
            .map(|(resource_id, event_key, observed_at_ms)| {
                Ok(ActivityObservation {
                    event_key: (*event_key).to_owned(),
                    resource_id: ResourceId::try_new(*resource_id)?,
                    harness: HarnessId::ClaudeCode,
                    source_id: source.source_id.clone(),
                    scope: None,
                    observed_at_ms: *observed_at_ms,
                    bundle_digest: None,
                    confidence: ActivityConfidence::Confirmed,
                    detection_method: "claude-skill-base-directory-v1".into(),
                    instruction_tokens: None,
                })
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?,
        sessions: Vec::new(),
        offers: Vec::new(),
        checkpoint: UsageCheckpoint {
            source,
            observer_version: 2,
            cursor: "{}".into(),
            observing_since_ms: 0,
            last_scan_at_ms: Some(10_000),
            coverage: UsageSourceCoverage::Complete {
                available_since_ms: Some(0),
                covered_through_ms: 10_000,
            },
        },
        file_states: Vec::new(),
        resume_recommended: false,
    })
}

#[test]
fn committed_claude_skill_load_carries_its_current_footprint_tokens() -> Result<(), Box<dyn Error>>
{
    let root = tempdir()?;
    let home = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let measured = authoring.create_resource(
        root.path(),
        skill_input("Measured skill", "# Measured\n\nUse this skill."),
    )?;
    let unmeasured = authoring.create_resource(
        root.path(),
        skill_input("Unmeasured skill", "# Unmeasured\n\nUse this skill."),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    store.upsert_token_footprints(&[claude_footprint(&measured, 321)])?;
    drop(store);

    let mut backend =
        SqliteLibraryBackend::new(root.path(), installed_home_environment(home.path()));
    backend.commit_usage_batch(&claude_skill_load_batch(&[
        (measured.id.as_str(), "measured-load", 1_000),
        (unmeasured.id.as_str(), "unmeasured-load", 1_000),
    ])?)?;

    let page = LibraryStore::open(root.path())?
        .indexed_resource_page(&ResourcePageRequest::new(0, 10, "", None), None)?;
    let insights = |id: &ResourceId| {
        page.entries
            .iter()
            .find(|entry| entry.id == *id)
            .map(|entry| {
                let insights = &entry.insights;
                (
                    insights.load_count,
                    insights.total_context_tokens,
                    insights.average_tokens_per_load,
                )
            })
    };
    assert_eq!(insights(&measured.id), Some((1, 321, Some(321))));
    assert_eq!(insights(&unmeasured.id), Some((1, 0, None)));
    Ok(())
}

#[test]
fn committed_loads_add_up_each_resources_context_tokens() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let small = authoring.create_resource(root.path(), skill_input("Alpha small", "# Small"))?;
    let large = authoring.create_resource(root.path(), skill_input("Beta large", "# Large"))?;
    let mut store = LibraryStore::open(root.path())?;
    store
        .upsert_token_footprints(&[claude_footprint(&small, 10), claude_footprint(&large, 900)])?;
    drop(store);

    let mut backend =
        SqliteLibraryBackend::new(root.path(), installed_home_environment(home.path()));
    backend.commit_usage_batch(&claude_skill_load_batch(&[
        (small.id.as_str(), "small-1", 1_000),
        (small.id.as_str(), "small-2", 1_001),
        (small.id.as_str(), "small-3", 1_002),
        (large.id.as_str(), "large-1", 1_000),
    ])?)?;

    let mut store = LibraryStore::open(root.path())?;
    let page = store.indexed_resource_page(&ResourcePageRequest::new(0, 10, "", None), None)?;
    let totals = page
        .entries
        .iter()
        .map(|entry| (entry.name.as_str(), entry.insights.total_context_tokens))
        .collect::<Vec<_>>();
    assert_eq!(totals, [("Alpha small", 30), ("Beta large", 900)]);
    Ok(())
}

fn session_key(seed: char) -> String {
    std::iter::repeat_n(seed, 64).collect()
}

fn session_batch(
    harness: HarnessId,
    source_id: &str,
    sessions: &[(String, i64)],
) -> Result<engine::usage::UsageObservationBatch, Box<dyn Error>> {
    use engine::insights::activity::SessionObservation;
    use engine::usage::{UsageSourceId, UsageSourceKey};
    let mut batch = claude_skill_load_batch(&[])?;
    let source = UsageSourceKey::new(harness, UsageSourceId::try_new(source_id)?);
    batch.source = source.clone();
    batch.checkpoint.source = source.clone();
    batch.sessions = sessions
        .iter()
        .map(|(session_key, started_at_ms)| SessionObservation {
            session_key: session_key.clone(),
            harness,
            source_id: source.source_id.clone(),
            started_at_ms: *started_at_ms,
        })
        .collect();
    Ok(batch)
}

#[test]
fn sessions_are_counted_once_per_window_and_cleared_with_history() -> Result<(), Box<dyn Error>> {
    use engine::insights::activity::HarnessSessionCount;
    const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
    let root = tempdir()?;
    let home = tempdir()?;
    drop(LibraryStore::open(root.path())?);
    let now = 100 * DAY_MS;
    let mut backend =
        SqliteLibraryBackend::new(root.path(), installed_home_environment(home.path()));
    let claude = [
        (session_key('a'), now - DAY_MS),
        (session_key('b'), now - 20 * DAY_MS),
    ];
    assert_eq!(
        backend.commit_usage_batch(&session_batch(
            HarnessId::ClaudeCode,
            "projects-jsonl-v1",
            &claude
        )?)?,
        2
    );
    assert_eq!(
        backend.commit_usage_batch(&session_batch(
            HarnessId::ClaudeCode,
            "projects-jsonl-v1",
            &claude
        )?)?,
        0,
        "a rescan of the same transcripts records nothing new"
    );
    backend.commit_usage_batch(&session_batch(
        HarnessId::Codex,
        "sessions-jsonl-v1",
        &[(session_key('c'), now - 2 * DAY_MS)],
    )?)?;

    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(
        store.usage_session_counts(ActivityWindow::Days7, now)?,
        [
            HarnessSessionCount {
                harness: HarnessId::ClaudeCode,
                sessions: 1,
            },
            HarnessSessionCount {
                harness: HarnessId::Codex,
                sessions: 1,
            },
        ]
    );
    assert_eq!(
        store.usage_session_counts(ActivityWindow::Days30, now)?[0],
        HarnessSessionCount {
            harness: HarnessId::ClaudeCode,
            sessions: 2,
        }
    );

    store.clear_activity_history(now)?;
    assert_eq!(
        store.usage_session_counts(ActivityWindow::Lifetime, now)?,
        [] as [engine::insights::activity::HarnessSessionCount; 0]
    );
    drop(store);
    assert_eq!(
        backend.commit_usage_batch(&session_batch(
            HarnessId::ClaudeCode,
            "projects-jsonl-v1",
            &[
                (session_key('a'), now - DAY_MS),
                (session_key('d'), now + 1)
            ]
        )?)?,
        1,
        "a session that started before the history baseline is not recorded again"
    );
    assert_eq!(
        LibraryStore::open(root.path())?.usage_session_counts(ActivityWindow::Lifetime, now + 1)?,
        [HarnessSessionCount {
            harness: HarnessId::ClaudeCode,
            sessions: 1,
        }]
    );
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "each kind's listing and per-use cost, rendered from one Library"
)]
fn rendered_footprints_record_listing_tokens_apart_from_per_use_tokens()
-> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".claude/skills"))?;
    let authoring = ResourceAuthoring::default();
    let body = "# Review\n\nFollow the checklist.";
    let short = authoring.create_resource(
        root.path(),
        CreateResourceInput {
            description: "Reviews code.".into(),
            invocation_policy: domain::resource::InvocationPolicy {
                allow_model_invocation: true,
                ..Default::default()
            },
            ..skill_input("Short review", body)
        },
    )?;
    let long = authoring.create_resource(
        root.path(),
        CreateResourceInput {
            description: "Reviews code carefully and thoroughly. ".repeat(20),
            invocation_policy: domain::resource::InvocationPolicy {
                allow_model_invocation: true,
                ..Default::default()
            },
            ..skill_input("Long review", body)
        },
    )?;
    let long_body = authoring.create_resource(
        root.path(),
        CreateResourceInput {
            description: "Reviews code.".into(),
            invocation_policy: domain::resource::InvocationPolicy {
                allow_model_invocation: true,
                ..Default::default()
            },
            ..skill_input(
                "Other review",
                &format!("{body}\n\n{}", "Check every line. ".repeat(200)),
            )
        },
    )?;
    let instruction = authoring.create_resource(
        root.path(),
        CreateResourceInput {
            kind: ResourceKind::Instruction,
            ..skill_input("House rules", "# House rules\n\nAlways run the tests.\n")
        },
    )?;
    let backend = SqliteLibraryBackend::new(root.path(), installed_home_environment(home.path()));
    refresh_every_footprint(&backend)?;
    let store = LibraryStore::open(root.path())?;
    let claude = |resource: &domain::resource::Resource| {
        store
            .current_token_footprints(&resource.id, &resource.bundle_digest)
            .map(|footprints| {
                footprints
                    .into_iter()
                    .find(|footprint| footprint.harness == "claude-code")
            })
    };
    let (Some(short), Some(long), Some(long_body), Some(instruction)) = (
        claude(&short)?,
        claude(&long)?,
        claude(&long_body)?,
        claude(&instruction)?,
    ) else {
        return Err("Claude Code footprints were not rendered".into());
    };
    let (Some(short_listing), Some(long_listing)) = (short.listing_tokens, long.listing_tokens)
    else {
        return Err("rendered skills have listings".into());
    };
    assert!(long_listing > short_listing);
    assert!(long.listing_chars > short.listing_chars);
    assert!(
        short_listing < short.instruction_tokens,
        "the listing holds only the name and description"
    );
    assert!(long_body.instruction_tokens > short.instruction_tokens);
    assert_eq!(
        long_body.listing_tokens, short.listing_tokens,
        "a longer body is per-use cost only"
    );
    assert_eq!(long_body.listing_chars, short.listing_chars);
    assert_eq!(
        instruction.listing_tokens,
        Some(instruction.instruction_tokens),
        "an Instruction is always loaded: its listing is its whole file"
    );
    assert!(instruction.listing_chars.is_some_and(|chars| chars > 0));

    let evidence = backend.usage_evidence_set(
        &engine::insights::usage_overview::UsageOverviewRequest::new(ActivityWindow::Days30, 1),
    )?;
    let lines = |name: &str| {
        evidence
            .resources
            .iter()
            .find(|resource| resource.name == name)
            .map(|resource| resource.instruction_lines)
    };
    assert_eq!(lines("House rules"), Some(Some(3)));
    assert_eq!(lines("Short review"), Some(None));
    Ok(())
}

#[test]
fn a_skill_the_model_may_not_invoke_has_no_listing_cost_where_the_harness_hides_it()
-> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = tempdir()?;
    for config in [".claude/skills", ".codex", ".gemini"] {
        fs::create_dir_all(home.path().join(config))?;
    }
    let authoring = ResourceAuthoring::default();
    let automatic_invocation_off = authoring.create_resource(
        root.path(),
        CreateResourceInput {
            description: "Reviews code carefully and thoroughly.".into(),
            invocation_policy: domain::resource::InvocationPolicy {
                allow_model_invocation: false,
                ..domain::resource::InvocationPolicy::default()
            },
            ..skill_input("Review", "# Review\n\nFollow the checklist.")
        },
    )?;
    let backend = SqliteLibraryBackend::new(root.path(), installed_home_environment(home.path()));
    refresh_every_footprint(&backend)?;
    let footprints = LibraryStore::open(root.path())?.current_token_footprints(
        &automatic_invocation_off.id,
        &automatic_invocation_off.bundle_digest,
    )?;
    let listing = |harness: &str| {
        footprints
            .iter()
            .find(|footprint| footprint.harness == harness && footprint.scope == "user")
            .map(|footprint| {
                (
                    footprint.listing_tokens,
                    footprint.listing_chars,
                    footprint.instruction_tokens,
                )
            })
    };
    for harness in ["claude-code", "codex"] {
        let Some((tokens, chars, per_use)) = listing(harness) else {
            return Err(format!("{harness} footprint was not rendered").into());
        };
        assert_eq!((tokens, chars), (Some(0), Some(0)), "{harness}");
        assert!(
            per_use > 0,
            "{harness}: asked for by name, it still loads in full"
        );
    }
    let Some((Some(gemini_tokens), _, _)) = listing("gemini") else {
        return Err("Gemini CLI footprint has no listing".into());
    };
    assert!(gemini_tokens > 0);
    let evidence = backend.usage_evidence_set(
        &engine::insights::usage_overview::UsageOverviewRequest::new(ActivityWindow::Days30, 1),
    )?;
    let automatic_invocation_off = evidence
        .resources
        .iter()
        .find(|resource| resource.name == "Review")
        .map(|resource| resource.automatic_invocation_off);
    assert_eq!(automatic_invocation_off, Some(true));
    Ok(())
}

#[test]
fn usage_overview_command_classifies_library_evidence() -> Result<(), Box<dyn Error>> {
    use engine::insights::usage_overview::{ResourceOrigin, UsageOverviewRequest, UsageVerdict};
    const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
    let root = tempdir()?;
    let home = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let used = authoring.create_resource(root.path(), skill_input("Used skill", "# Used"))?;
    authoring.create_resource(root.path(), skill_input("Idle skill", "# Idle"))?;
    let mut store = LibraryStore::open(root.path())?;
    store.upsert_token_footprints(&[claude_footprint(&used, 640)])?;
    drop(store);
    let now = chrono::Utc::now().timestamp_millis();
    let mut backend =
        SqliteLibraryBackend::new(root.path(), installed_home_environment(home.path()));
    backend.commit_usage_batch(&claude_skill_load_batch(&[(
        used.id.as_str(),
        "used-load",
        now - DAY_MS,
    )])?)?;
    let coordinator = test_coordinator(backend);

    let result = coordinator.execute(LibraryCommand::ReadUsageOverview {
        generation: coordinator.current_generation()?,
        request: UsageOverviewRequest::new(ActivityWindow::Days30, now),
    })?;
    let CommandResult::UsageOverview { overview } = result else {
        return Err("usage overview did not complete".into());
    };
    assert_eq!(overview.window, ActivityWindow::Days30);
    assert_eq!(
        overview.candidate_count, 0,
        "an undelivered Resource cannot be judged unused"
    );
    assert_eq!(
        overview.listed.len(),
        2,
        "both Skills are listed, used or not"
    );
    let row = overview
        .listed
        .iter()
        .find(|row| row.resource_id == used.id)
        .ok_or("the used Skill is listed")?;
    assert_eq!(row.resource_id, used.id);
    assert_eq!(row.origin, ResourceOrigin::Local);
    assert_eq!(row.per_use_tokens, Some(640));
    assert_eq!(
        row.verdict,
        UsageVerdict::Used {
            loads: 1,
            days: 1,
            last_at_ms: now - DAY_MS,
        }
    );
    assert_eq!(row.idle_tokens, 0, "an unknown listing adds no idle cost");

    let invalid = coordinator.execute(LibraryCommand::ReadUsageOverview {
        generation: coordinator.current_generation()?,
        request: UsageOverviewRequest::new(ActivityWindow::Days30, -1),
    });
    assert!(
        matches!(&invalid, Err(CoordinatorError::InvalidCommand { reason, .. }) if reason == "activity timestamp is invalid"),
        "{invalid:?}"
    );
    Ok(())
}

#[test]
fn a_skill_loaded_through_a_claude_plugin_is_used() -> Result<(), Box<dyn Error>> {
    use engine::insights::usage_overview::{UsageOverviewRequest, UsageVerdict};
    const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
    let root = tempdir()?;
    let home = tempdir()?;
    let used = ResourceAuthoring::default()
        .create_resource(root.path(), skill_input("Plugin loaded", "# Plugin loaded"))?;
    let now = chrono::Utc::now().timestamp_millis();
    let loaded_at = now - DAY_MS;
    let timestamp = chrono::DateTime::from_timestamp_millis(loaded_at)
        .ok_or("load time")?
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let plugin_copy = home
        .path()
        .join(".claude/plugins/cache/kitling/kitling/1.0.0/skills")
        .join(used.slug.as_str());
    let records = [
        serde_json::json!({
            "type": "assistant", "uuid": "a-1", "timestamp": timestamp,
            "message": {"role": "assistant", "content": [{
                "type": "tool_use", "id": "toolu_1", "name": "Skill",
                "input": {"skill": format!("kitling:{}", used.slug.as_str())}
            }]}
        }),
        serde_json::json!({
            "type": "user", "uuid": "u-1", "timestamp": timestamp, "isMeta": true,
            "sourceToolUseID": "toolu_1",
            "message": {"role": "user", "content": [{"type": "text", "text": format!(
                "Base directory for this skill: {}\n\nbody", plugin_copy.display()
            )}]}
        }),
    ];
    let session = home
        .path()
        .join(".claude/projects/-Users-me-project/5b19752c.jsonl");
    fs::create_dir_all(session.parent().ok_or("session folder")?)?;
    fs::write(
        &session,
        records
            .iter()
            .map(|record| record.to_string() + "\n")
            .collect::<String>(),
    )?;
    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        root.path(),
        installed_home_environment(home.path()),
    ));
    coordinator.execute(LibraryCommand::ObserveActivity {
        generation: coordinator.current_generation()?,
        request: ActivityScanRequest::full_scan(),
    })?;
    let CommandResult::UsageOverview { overview } =
        coordinator.execute(LibraryCommand::ReadUsageOverview {
            generation: coordinator.current_generation()?,
            request: UsageOverviewRequest::new(ActivityWindow::Days30, now),
        })?
    else {
        return Err("usage overview did not complete".into());
    };
    let row = overview
        .listed
        .iter()
        .find(|row| row.resource_id == used.id)
        .ok_or("the Skill is listed")?;
    assert_eq!(
        row.verdict,
        UsageVerdict::Used {
            loads: 1,
            days: 1,
            last_at_ms: loaded_at,
        }
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn keep_holds_a_candidate_back_until_its_content_changes() -> Result<(), Box<dyn Error>> {
    use domain::resource::Scope;
    use engine::insights::activity::ActivityCoverageStatus;
    use engine::insights::usage_overview::{
        DeletionCandidate, HarnessEvidence, HeldBack, ResourceDelivery, UsageOverviewRequest,
        UsageVerdict, classify,
    };
    const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
    let (library, _home, resource, _target, coordinator) = setup_installed_cursor_resource()?;
    let resource_id = storage::test_support::test_id::<ResourceId>(resource.id.clone());
    let two_months_after_the_resource_was_added =
        chrono::Utc::now().timestamp_millis() + 60 * DAY_MS;
    let request = UsageOverviewRequest::new(
        ActivityWindow::Days30,
        two_months_after_the_resource_was_added,
    );
    let harnesses = [HarnessEvidence {
        harness: HarnessId::ClaudeCode,
        support: engine::usage::UsageSupport::Supported,
        coverage: ActivityCoverageStatus::Complete,
        sessions: 10,
        first_session_at_ms: Some(0),
        listing_budget_chars: None,
        records_offered_skills: false,
        times_loads: true,
    }];
    let verdict = || -> Result<UsageVerdict, Box<dyn Error>> {
        let store = LibraryStore::open(library.path())?;
        let mut evidence = store
            .usage_evidence(request.window, request.now_ms)?
            .resources
            .into_iter()
            .find(|evidence| evidence.resource_id == resource_id)
            .ok_or("the Resource has no usage evidence")?;
        evidence.deliveries = vec![ResourceDelivery {
            harness: HarnessId::ClaudeCode,
            scope: Scope::User,
            since_ms: None,
        }];
        evidence.automatic_invocation_off = false;
        Ok(classify(&evidence, &harnesses, None, &request))
    };
    let never_used = UsageVerdict::Candidate(DeletionCandidate::NeverUsed);
    assert_eq!(verdict()?, never_used);

    let mutate = |mutation| -> Result<CommandResult, Box<dyn Error>> {
        Ok(coordinator.execute(LibraryCommand::Mutate {
            generation: coordinator.current_generation()?,
            mutation,
        })?)
    };
    let head = current_precondition(&coordinator, &resource_id)?;
    let digest = head.bundle_digest().cloned().ok_or("no head digest")?;
    let keep = |bundle_digest| LibraryMutation::KeepResources {
        resources: vec![engine::mutations::KeptResource {
            resource_id: resource_id.clone(),
            bundle_digest,
        }],
    };
    let kept = mutate(keep(digest.clone()))?;
    assert!(matches!(
        kept,
        CommandResult::Mutation {
            outcome: MutationOutcome::ResourcesKept { ref kept, ref refused },
            ..
        } if *kept == [resource_id.clone()] && refused.is_empty()
    ));
    assert_eq!(verdict()?, UsageVerdict::HeldBack(HeldBack::Kept));

    let unkept = mutate(LibraryMutation::UnkeepResources {
        resource_ids: vec![resource_id.clone()],
    })?;
    assert!(matches!(
        unkept,
        CommandResult::Mutation {
            outcome: MutationOutcome::ResourcesUnkept { .. },
            ..
        }
    ));
    assert_eq!(verdict()?, never_used, "undo restores the candidate");
    mutate(keep(digest.clone()))?;

    mutate(LibraryMutation::ClearActivityHistory {
        effective_at_ms: chrono::Utc::now().timestamp_millis(),
    })?;
    assert_eq!(
        verdict()?,
        UsageVerdict::HeldBack(HeldBack::Kept),
        "clearing history leaves Keep decisions"
    );

    mutate(LibraryMutation::UpdateResource {
        input: UpdateResourceInput::of(&resource, "# Changed after Keep\n"),
        precondition: head,
    })?;
    assert_eq!(verdict()?, never_used, "new content is judged again");
    let kept = mutate(keep(digest));
    assert!(
        matches!(&kept, Err(error) if error.to_string().ends_with("changed since it was shown")),
        "a Keep of changed content is refused: {kept:?}"
    );

    let head = current_precondition(&coordinator, &resource_id)?;
    mutate(keep(head.bundle_digest().cloned().ok_or("no head digest")?))?;
    let CommandResult::ResourceDeletionPlan { plan, .. } =
        coordinator.execute(LibraryCommand::PrepareResourceDeletion {
            generation: coordinator.current_generation()?,
            resource_id: resource_id.clone(),
            precondition: head,
        })?
    else {
        return Err("deletion plan did not complete".into());
    };
    mutate(LibraryMutation::DeleteResource {
        plan: Box::new(plan),
    })?;
    let keeps: i64 = rusqlite::Connection::open(LibraryStore::database_path(library.path()))?
        .query_row("SELECT count(*) FROM usage_keeps", [], |row| row.get(0))?;
    assert_eq!(keeps, 0, "deleting the Resource takes its Keep with it");
    Ok(())
}

#[test]
fn context_snapshots_keep_one_row_per_day_and_go_with_history() -> Result<(), Box<dyn Error>> {
    // Harness, day start, idle tokens.
    type SnapshotRow = (String, i64, i64);
    use engine::insights::usage_overview::{ContextSnapshot, UsageOverviewRequest};
    const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
    // The day rows storage keeps per harness.
    const KEPT_DAYS: usize = 366;
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let snapshot = |harness, day: i64, idle_tokens| ContextSnapshot {
        harness,
        day_start_ms: day * DAY_MS,
        idle_tokens,
        listing_chars: Some(idle_tokens * 4),
    };
    let database = LibraryStore::database_path(root.path());
    let rows = || -> Result<Vec<SnapshotRow>, Box<dyn Error>> {
        let connection = rusqlite::Connection::open(&database)?;
        let mut statement = connection.prepare(
            "SELECT harness, day_start_ms, idle_tokens FROM usage_context_snapshots
             ORDER BY harness, day_start_ms",
        )?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    };

    for idle in [300, 250, 180] {
        store.record_context_snapshots(&[
            snapshot(HarnessId::ClaudeCode, 400, idle),
            snapshot(HarnessId::Codex, 400, 40),
        ])?;
    }
    assert_eq!(
        rows()?,
        [
            ("claude-code".to_owned(), 400 * DAY_MS, 180),
            ("codex".to_owned(), 400 * DAY_MS, 40),
        ],
        "several scans on one day leave one row per harness, holding the latest"
    );

    store.record_context_snapshots(&[snapshot(HarnessId::ClaudeCode, 430, 120)])?;
    let now = 430 * DAY_MS + 5;
    let baselines = |store: &LibraryStore, window| -> Result<Vec<u64>, Box<dyn Error>> {
        Ok(store
            .usage_evidence(window, now)?
            .baselines
            .iter()
            .map(|baseline| baseline.idle_tokens)
            .collect())
    };
    assert_eq!(
        baselines(&store, ActivityWindow::Days30)?,
        [180, 40],
        "a window's baseline is the earliest snapshot from its start day on"
    );
    assert_eq!(baselines(&store, ActivityWindow::Days7)?, [120]);
    assert_eq!(baselines(&store, ActivityWindow::Lifetime)?, [180, 40]);
    assert_eq!(
        UsageOverviewRequest::new(ActivityWindow::Days30, now).window_start_day_ms(),
        Some(400 * DAY_MS)
    );

    let days = i64::try_from(KEPT_DAYS)?;
    let many = (0..days + 3)
        .map(|day| snapshot(HarnessId::ClaudeCode, 1_000 + day, 10))
        .collect::<Vec<_>>();
    store.record_context_snapshots(&many)?;
    let claude = rows()?
        .into_iter()
        .filter(|(harness, ..)| harness == "claude-code")
        .map(|(_, day, _)| day)
        .collect::<Vec<_>>();
    assert_eq!(claude.len(), KEPT_DAYS);
    assert_eq!(
        claude.first(),
        Some(&((1_003) * DAY_MS)),
        "the oldest go first"
    );
    assert_eq!(rows()?.len(), KEPT_DAYS + 1, "Codex keeps its row");

    store.clear_activity_history(now)?;
    assert_eq!(rows()?, [] as [(std::string::String, i64, i64); 0]);
    assert_eq!(baselines(&store, ActivityWindow::Lifetime)?, [] as [u64; 0]);
    Ok(())
}

#[test]
fn activity_observation_records_todays_context_snapshot() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".claude/skills"))?;
    fs::create_dir_all(home.path().join(".codex"))?;
    drop(LibraryStore::open(root.path())?);
    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        root.path(),
        installed_home_environment(home.path()),
    ));
    let count = || -> Result<(i64, i64), Box<dyn Error>> {
        Ok(
            rusqlite::Connection::open(LibraryStore::database_path(root.path()))?.query_row(
                "SELECT count(*), count(DISTINCT day_start_ms) FROM usage_context_snapshots",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?,
        )
    };
    for _ in 0..2 {
        coordinator.execute(LibraryCommand::ObserveActivity {
            generation: coordinator.current_generation()?,
            request: ActivityScanRequest::full_scan(),
        })?;
    }
    let (rows, days) = count()?;
    assert!(rows > 0, "the reporting harnesses have a row");
    assert!(
        days <= 2,
        "two scans straddling midnight write at most two days"
    );
    let CommandResult::UsageOverview { overview } =
        coordinator.execute(LibraryCommand::ReadUsageOverview {
            generation: coordinator.current_generation()?,
            request: engine::insights::usage_overview::UsageOverviewRequest::new(
                ActivityWindow::Lifetime,
                chrono::Utc::now().timestamp_millis(),
            ),
        })?
    else {
        return Err("usage overview did not complete".into());
    };
    assert_eq!(
        usize::try_from(rows)?,
        overview.harnesses.len() * usize::try_from(days)?
    );
    assert!(
        overview
            .harnesses
            .iter()
            .all(|context| { context.idle_tokens_at_window_start == Some(context.idle_tokens) }),
        "all time compares with the oldest snapshot: here, today's"
    );
    Ok(())
}

#[test]
fn activity_observation_prunes_history_past_retention() -> Result<(), Box<dyn Error>> {
    let root = tempdir()?;
    let home = tempdir()?;
    drop(LibraryStore::open(root.path())?);
    let now = chrono::Utc::now().timestamp_millis();
    let expired = now - storage::library_store::retention::FINISHED_OPERATION_RETENTION_MS - 1;
    let connection = rusqlite::Connection::open(LibraryStore::database_path(root.path()))?;
    for (id, at) in [("old-complete", expired), ("recent-complete", now)] {
        connection.execute(
            "INSERT INTO operations
             (operation_id, kind, generation, state, details_json, created_at_ms, updated_at_ms)
             VALUES (?1, 'create-resource', 1, 'complete', '{}', ?2, ?2)",
            rusqlite::params![id, at],
        )?;
    }
    let coordinator = test_coordinator(SqliteLibraryBackend::new(
        root.path(),
        installed_home_environment(home.path()),
    ));
    coordinator.execute(LibraryCommand::ObserveActivity {
        generation: coordinator.current_generation()?,
        request: ActivityScanRequest::full_scan(),
    })?;
    let remaining: Vec<String> = connection
        .prepare("SELECT operation_id FROM operations WHERE operation_id LIKE '%-complete'")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    assert_eq!(remaining, ["recent-complete"]);
    Ok(())
}
