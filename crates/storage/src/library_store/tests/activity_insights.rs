//! Activity ledger, history baselines, and token footprints.

use super::*;

#[test]
fn activity_checkpoints_are_per_source_and_confirmed_evidence_upgrades_inferred()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource =
        create_test_resource(root.path(), skill_input("Usage upgrade", "# Usage upgrade"))?;
    let mut inferred = activity_event(&resource.id, "semantic-event", 1_000, None);
    inferred.confidence = "inferred".into();
    inferred.detection_method = "path".into();
    let first_cursor = ActivityObserverCursor {
        harness: "codex".into(),
        source_id: "sessions-jsonl-v1".into(),
        observer_version: 1,
        cursor_json: "{}".into(),
        observing_since_ms: 0,
        last_scan_at_ms: Some(1_000),
        status: "complete".into(),
    };
    let second_cursor = ActivityObserverCursor {
        harness: "codex".into(),
        source_id: "audit-log-v1".into(),
        observer_version: 1,
        cursor_json: "{}".into(),
        observing_since_ms: 0,
        last_scan_at_ms: Some(2_000),
        status: "partial".into(),
    };
    let file_scan = ActivityObserverFileScan {
        harness: "codex".into(),
        source_id: "sessions-jsonl-v1".into(),
        relative_path: "2026/08/22/rollout.jsonl".into(),
        offset: 99,
        device: 7,
        inode: 11,
        last_scanned_at_ms: 1_000,
    };
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(
        store.record_activity_batch(
            &[inferred.clone()],
            &[],
            &[],
            &[],
            Some(&first_cursor),
            std::slice::from_ref(&file_scan),
        )?,
        1
    );
    let mut confirmed = inferred;
    confirmed.confidence = "confirmed".into();
    confirmed.detection_method = "native-injection".into();
    assert_eq!(store.record_activity_events(&[confirmed], None)?, 1);
    assert_eq!(store.record_activity_events(&[], Some(&second_cursor))?, 0);
    let events = store.resource_activity_events_at(
        &resource.id,
        ActivityWindow::Lifetime,
        None,
        10,
        3_000,
    )?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].confidence, "confirmed");
    assert_eq!(events[0].detection_method, "native-injection");
    assert_eq!(
        observer_cursor(&store, "codex", "sessions-jsonl-v1")?,
        Some(first_cursor)
    );
    assert_eq!(
        observer_cursor(&store, "codex", "audit-log-v1")?,
        Some(second_cursor)
    );
    assert_eq!(store.activity_observer_file_scans()?, vec![file_scan]);
    Ok(())
}

/// Newer observer rules key loads differently and read the history again, so what older rules
/// recorded for that source is dropped rather than counted a second time.
#[test]
fn a_newer_observer_version_replaces_the_sources_events() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Rekeyed", "# Rekeyed"))?;
    let cursor = |observer_version| ActivityObserverCursor {
        harness: "codex".into(),
        source_id: "sessions-jsonl-v1".into(),
        observer_version,
        cursor_json: "{}".into(),
        observing_since_ms: 0,
        last_scan_at_ms: Some(1_000),
        status: "complete".into(),
    };
    let mut other_source = activity_event(&resource.id, "other-source", 1_000, None);
    other_source.source_id = "audit-log-v1".into();
    let mut store = LibraryStore::open(root.path())?;
    store.record_activity_events(&[other_source], None)?;
    store.record_activity_events(
        &[activity_event(&resource.id, "old-rules", 1_000, None)],
        Some(&cursor(2)),
    )?;
    store.record_activity_events(
        &[activity_event(&resource.id, "new-rules", 1_000, None)],
        Some(&cursor(3)),
    )?;
    store.record_activity_events(
        &[activity_event(&resource.id, "next-page", 1_000, None)],
        Some(&cursor(3)),
    )?;
    let mut keys = store
        .resource_activity_events_at(&resource.id, ActivityWindow::Lifetime, None, 10, 3_000)?
        .into_iter()
        .map(|event| event.event_key)
        .collect::<Vec<_>>();
    keys.sort_unstable();
    assert_eq!(keys, ["new-rules", "next-page", "other-source"]);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn clearing_activity_history_is_atomic_idempotent_and_retains_current_footprints()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(
        root.path(),
        skill_input("Clearable activity", "# Clearable"),
    )?;
    let now = Utc::now().timestamp_millis();
    let mut store = LibraryStore::open(root.path())?;
    store.upsert_token_footprints(&[ResourceTokenFootprint {
        resource_id: resource.id.to_string(),
        bundle_digest: resource.bundle_digest.to_string(),
        harness: "codex".into(),
        scope: "user".into(),
        target_identity: "codex-user".into(),
        primary_relative_path: "SKILL.md".into(),
        tokenizer_profile: "test-bpe".into(),
        adapter_contract_version: 1,
        instruction_tokens: 256,
        supporting_text_tokens: 32,
        full_text_tokens: 288,
        excluded_file_count: 0,
        computed_at_ms: now,
        listing_tokens: None,
        listing_chars: None,
    }])?;
    let cursor = ActivityObserverCursor {
        harness: "codex".into(),
        source_id: "sessions-jsonl-v1".into(),
        observer_version: 1,
        cursor_json: "{}".into(),
        observing_since_ms: now - 1_000,
        last_scan_at_ms: Some(now),
        status: "complete".into(),
    };
    assert_eq!(
        store.record_activity_events(
            &[activity_event(
                &resource.id,
                "before-clear",
                now - 1_000,
                None
            )],
            Some(&cursor),
        )?,
        1
    );

    let (removed, effective_at_ms) = store.clear_activity_history(now)?;
    assert_eq!(removed, 1);
    assert_eq!(effective_at_ms, now);
    assert_eq!(store.activity_history_start_ms()?, Some(now));
    assert!(observer_cursor(&store, "codex", "sessions-jsonl-v1")?.is_none());
    assert!(
        store
            .resource_activity_summary_at(
                &resource.id,
                ActivityWindow::Lifetime,
                None,
                Utc::now().timestamp_millis()
            )?
            .is_some_and(|summary| summary.load_count == 0)
    );
    assert_eq!(
        store
            .current_token_footprints(&resource.id, &resource.bundle_digest)?
            .len(),
        1
    );

    assert_eq!(
        store.record_activity_events(
            &[activity_event(
                &resource.id,
                "after-first-clear",
                now + 1,
                None
            )],
            None,
        )?,
        1
    );
    let (removed, repeated_effective_at_ms) = store.clear_activity_history(now)?;
    assert_eq!(removed, 0);
    assert_eq!(repeated_effective_at_ms, now);
    assert_eq!(store.activity_history_start_ms()?, Some(now));
    assert_eq!(
        store
            .resource_activity_summary_at(
                &resource.id,
                ActivityWindow::Lifetime,
                None,
                Utc::now().timestamp_millis()
            )?
            .map(|summary| summary.load_count),
        Some(1)
    );

    // A stale observer result cannot repopulate the cleared history, while a new observation
    // at or after the baseline is accepted.
    assert_eq!(
        store.record_activity_events(
            &[activity_event(&resource.id, "stale", now - 1, None)],
            None,
        )?,
        0
    );
    assert_eq!(
        store.record_activity_events(
            &[activity_event(&resource.id, "after-clear", now, None)],
            None,
        )?,
        1
    );
    Ok(())
}

#[test]
fn malformed_activity_history_baseline_is_rejected_by_all_storage_paths()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    store.connection.execute(
        "INSERT INTO workspace_meta (key, value) VALUES (?1, ?2)",
        params![ACTIVITY_HISTORY_START_KEY, "-1"],
    )?;
    assert!(store.activity_history_start_ms().is_err());
    assert!(store.record_activity_events(&[], None).is_err());
    assert!(store.clear_activity_history(0).is_err());
    Ok(())
}

#[test]
fn activity_batches_are_idempotent_and_windowed_before_pagination()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let alpha = create_test_resource(root.path(), skill_input("Alpha Skill", "# Alpha"))?;
    let beta = create_test_resource(root.path(), skill_input("Beta Skill", "# Beta"))?;
    let gamma = create_test_resource(root.path(), skill_input("Gamma Skill", "# Gamma"))?;
    let now = Utc::now().timestamp_millis();
    let events = [
        activity_event(
            &alpha.id,
            "alpha-old",
            now - 8 * 24 * 60 * 60 * 1_000,
            Some(900),
        ),
        activity_event(
            &alpha.id,
            "alpha-recent",
            now - 2 * 24 * 60 * 60 * 1_000,
            Some(100),
        ),
        activity_event(
            &beta.id,
            "beta-recent",
            now - 3 * 24 * 60 * 60 * 1_000,
            Some(2_000),
        ),
    ];
    let cursor = ActivityObserverCursor {
        harness: "codex".into(),
        source_id: "sessions-jsonl-v1".into(),
        observer_version: 1,
        cursor_json: "{\"offset\":3}".into(),
        observing_since_ms: now - 10 * 24 * 60 * 60 * 1_000,
        last_scan_at_ms: Some(now),
        status: "complete".into(),
    };
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(store.record_activity_events(&events, Some(&cursor))?, 3);
    assert_eq!(store.record_activity_events(&events, Some(&cursor))?, 0);
    assert_eq!(
        observer_cursor(&store, "codex", "sessions-jsonl-v1")?,
        Some(cursor)
    );

    let page = resource_page_with_insights(
        &mut store,
        "",
        None,
        0,
        25,
        ActivityWindow::Days7,
        ResourceSort::AverageTokensDescending,
    )?;
    assert_eq!(page.entries.len(), 3);
    assert_eq!(page.entries[0].id, beta.id);
    assert_eq!(
        page.entries[0].insights.average_tokens_per_load,
        Some(2_000)
    );
    assert_eq!(page.entries[1].id, alpha.id);
    assert_eq!(page.entries[1].insights.load_count, 1);
    assert_eq!(page.entries[1].insights.total_context_tokens, 100);
    assert_eq!(page.entries[2].id, gamma.id);
    assert_eq!(page.entries[2].insights.average_tokens_per_load, None);

    let alpha_summary = store
        .resource_activity_summary_at(
            &alpha.id,
            ActivityWindow::Lifetime,
            None,
            Utc::now().timestamp_millis(),
        )?
        .ok_or("alpha activity summary missing")?;
    assert_eq!(alpha_summary.load_count, 2);
    assert_eq!(alpha_summary.total_context_tokens, 1_000);
    assert_eq!(alpha_summary.average_tokens_per_load, Some(500));
    Ok(())
}

#[test]
fn activity_aggregates_all_events_and_marks_bounded_daily_history()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(
        root.path(),
        skill_input("Long-lived activity", "# Activity\n"),
    )?;
    let now = Utc::now().timestamp_millis();
    let events = (0..=MAX_ACTIVITY_EVENTS)
        .map(|index| {
            let day = i64::try_from(index % 367).unwrap_or(0);
            activity_event(
                &resource.id,
                &format!("long-lived-{index}"),
                now - day * 24 * 60 * 60 * 1_000,
                None,
            )
        })
        .collect::<Vec<_>>();
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(
        store.record_activity_events(&events, None)?,
        MAX_ACTIVITY_EVENTS + 1
    );

    let summary = store
        .resource_activity_summary_at(&resource.id, ActivityWindow::Lifetime, None, now)?
        .ok_or("long-lived activity summary missing")?;
    assert_eq!(summary.load_count, u64::try_from(MAX_ACTIVITY_EVENTS + 1)?);
    let (days, days_truncated) =
        store.resource_activity_days_at(&resource.id, ActivityWindow::Lifetime, None, now)?;
    assert!(days_truncated);
    assert_eq!(days.len(), MAX_ACTIVITY_DAY_BUCKETS);
    let bounded_day_loads = days.iter().map(|day| day.load_count).sum::<u64>();
    assert!(bounded_day_loads <= summary.load_count);
    Ok(())
}

#[test]
fn resource_publication_upsert_preserves_activity_and_fk_delete_cascades()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource =
        create_test_resource(root.path(), skill_input("Persistent Skill", "# Persistent"))?;
    let now = Utc::now().timestamp_millis();
    let mut store = LibraryStore::open(root.path())?;
    let event = activity_event(&resource.id, "persistent-load", now, Some(256));
    assert_eq!(store.record_activity_events(&[event], None)?, 1);
    store.upsert_token_footprints(&[
        ResourceTokenFootprint {
            resource_id: resource.id.to_string(),
            bundle_digest: resource.bundle_digest.to_string(),
            harness: "codex".into(),
            scope: "user".into(),
            target_identity: "target-v1".into(),
            primary_relative_path: "SKILL.md".into(),
            tokenizer_profile: "test-bpe".into(),
            adapter_contract_version: 1,
            instruction_tokens: 256,
            supporting_text_tokens: 64,
            full_text_tokens: 320,
            excluded_file_count: 0,
            computed_at_ms: now,
            listing_tokens: None,
            listing_chars: None,
        },
        ResourceTokenFootprint {
            resource_id: resource.id.to_string(),
            bundle_digest: resource.bundle_digest.to_string(),
            harness: "codex".into(),
            scope: "project".into(),
            target_identity: "target-v2".into(),
            primary_relative_path: "nested/SKILL.md".into(),
            tokenizer_profile: "test-bpe".into(),
            adapter_contract_version: 1,
            instruction_tokens: 512,
            supporting_text_tokens: 32,
            full_text_tokens: 544,
            excluded_file_count: 0,
            computed_at_ms: now + 1,
            listing_tokens: None,
            listing_chars: None,
        },
    ])?;
    let current = store.current_token_footprints(&resource.id, &resource.bundle_digest)?;
    assert_eq!(current.len(), 2);
    assert!(current.iter().any(|footprint| {
        footprint.target_identity == "target-v1" && footprint.primary_relative_path == "SKILL.md"
    }));
    assert!(current.iter().any(|footprint| {
        footprint.target_identity == "target-v2"
            && footprint.primary_relative_path == "nested/SKILL.md"
    }));
    drop(store);

    ResourceAuthoring::default().update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: resource.id.clone(),
            name: resource.name.clone(),
            description: "Updated without clearing activity".into(),
            content: resource.entrypoint_content.clone(),
            tags: resource.tags.clone(),
        },
    )?;
    let store = LibraryStore::open(root.path())?;
    let summary = store
        .resource_activity_summary_at(
            &resource.id,
            ActivityWindow::Lifetime,
            None,
            Utc::now().timestamp_millis(),
        )?
        .ok_or("activity was lost during publication")?;
    assert_eq!(summary.load_count, 1);

    store.connection.execute(
        "DELETE FROM resources WHERE id = ?1",
        params![resource.id.as_str()],
    )?;
    let activity_rows = store.connection.query_row(
        "SELECT COUNT(*) FROM resource_activity_events WHERE resource_id = ?1",
        params![resource.id.as_str()],
        |row| row.get::<_, i64>(0),
    )?;
    let token_rows = store.connection.query_row(
        "SELECT COUNT(*) FROM resource_token_footprints WHERE resource_id = ?1",
        params![resource.id.as_str()],
        |row| row.get::<_, i64>(0),
    )?;
    assert_eq!(activity_rows, 0);
    assert_eq!(token_rows, 0);
    Ok(())
}

#[test]
fn replacing_current_token_footprints_prunes_superseded_revisions()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(
        root.path(),
        skill_input("Revision footprint retention", "# Revision footprint"),
    )?;
    let old_digest = resource.bundle_digest.clone();
    let mut store = LibraryStore::open(root.path())?;
    store.upsert_token_footprints(&[ResourceTokenFootprint {
        resource_id: resource.id.to_string(),
        bundle_digest: old_digest.to_string(),
        harness: "codex".into(),
        scope: "user".into(),
        target_identity: "codex-user".into(),
        primary_relative_path: "SKILL.md".into(),
        tokenizer_profile: "test-bpe".into(),
        adapter_contract_version: 1,
        instruction_tokens: 128,
        supporting_text_tokens: 32,
        full_text_tokens: 160,
        excluded_file_count: 0,
        computed_at_ms: 1,
        listing_tokens: None,
        listing_chars: None,
    }])?;
    drop(store);
    let updated = ResourceAuthoring::default().update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: resource.id.clone(),
            name: resource.name.clone(),
            description: resource.description.clone(),
            content: "# Revision footprint updated".into(),
            tags: resource.tags.clone(),
        },
    )?;
    let new_digest = updated.bundle_digest.clone();
    let mut store = LibraryStore::open(root.path())?;
    store.replace_current_token_footprints(
        &[(resource.id.to_string(), new_digest.to_string())],
        &[ResourceTokenFootprint {
            resource_id: resource.id.to_string(),
            bundle_digest: new_digest.to_string(),
            harness: "codex".into(),
            scope: "user".into(),
            target_identity: "codex-user".into(),
            primary_relative_path: "SKILL.md".into(),
            tokenizer_profile: "test-bpe".into(),
            adapter_contract_version: 1,
            instruction_tokens: 256,
            supporting_text_tokens: 64,
            full_text_tokens: 320,
            excluded_file_count: 0,
            computed_at_ms: 2,
            listing_tokens: None,
            listing_chars: None,
        }],
    )?;
    assert!(
        store
            .current_token_footprints(&resource.id, &old_digest)?
            .is_empty()
    );
    let current = store.current_token_footprints(&resource.id, &new_digest)?;
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].instruction_tokens, 256);
    Ok(())
}

#[test]
fn journaled_canonical_resource_removal_cascades_local_insights()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource =
        create_test_resource(root.path(), skill_input("Journaled Removal", "# Remove me"))?;
    let mut store = LibraryStore::open(root.path())?;
    store.record_activity_events(
        &[activity_event(
            &resource.id,
            "remove-load",
            Utc::now().timestamp_millis(),
            Some(128),
        )],
        None,
    )?;
    drop(store);
    let mut session = LibraryWriteSession::acquire(root.path())?;
    let snapshot = session.remove_canonical_resource(&resource.id, &resource.bundle_digest)?;
    assert!(snapshot.resources.is_empty());
    assert!(!root.path().join("resources").join(&resource.id).exists());
    drop(session);
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(resource_page(&mut store, "", None, 0, 25)?.total_count, 0);
    let event_count = store.connection.query_row(
        "SELECT COUNT(*) FROM resource_activity_events WHERE resource_id = ?1",
        params![resource.id.as_str()],
        |row| row.get::<_, i64>(0),
    )?;
    assert_eq!(event_count, 0);
    let machine_rows = store.connection.query_row(
        "SELECT (SELECT COUNT(*) FROM native_sources WHERE resource_id = ?1)
              + (SELECT COUNT(*) FROM installations WHERE resource_id = ?1)",
        params![resource.id.as_str()],
        |row| row.get::<_, i64>(0),
    )?;
    assert_eq!(machine_rows, 0);
    Ok(())
}

#[test]
fn out_of_range_file_scan_positions_are_rejected_instead_of_saturated()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let cursor = ActivityObserverCursor {
        harness: "codex".into(),
        source_id: "sessions-jsonl-v1".into(),
        observer_version: 1,
        cursor_json: "{}".into(),
        observing_since_ms: 0,
        last_scan_at_ms: Some(1_000),
        status: "complete".into(),
    };
    let in_range = ActivityObserverFileScan {
        harness: "codex".into(),
        source_id: "sessions-jsonl-v1".into(),
        relative_path: "2026/08/22/rollout.jsonl".into(),
        offset: 99,
        device: 7,
        inode: 11,
        last_scanned_at_ms: 1_000,
    };
    for (field, file_scan) in [
        (
            "offset",
            ActivityObserverFileScan {
                offset: u64::MAX,
                ..in_range.clone()
            },
        ),
        (
            "device",
            ActivityObserverFileScan {
                device: u64::MAX,
                ..in_range.clone()
            },
        ),
        (
            "inode",
            ActivityObserverFileScan {
                inode: u64::MAX,
                ..in_range
            },
        ),
    ] {
        let error = store
            .record_activity_batch(
                &[],
                &[],
                &[],
                &[],
                Some(&cursor),
                std::slice::from_ref(&file_scan),
            )
            .err()
            .ok_or_else(|| format!("an out-of-range file scan {field} was saturated"))?;
        assert!(
            matches!(&error, LibraryError::Invalid(message)
                if message.contains(field) && message.contains("exceeds")),
            "{error}"
        );
        assert!(store.activity_observer_cursors()?.is_empty());
        assert!(store.activity_observer_file_scans()?.is_empty());
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn usage_evidence_reads_loads_deliveries_footprints_and_sessions()
-> Result<(), Box<dyn std::error::Error>> {
    use engine::insights::usage_overview::{
        HarnessFootprint, HarnessLoads, ResourceDelivery, ResourceOrigin,
    };
    const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
    let now = 100 * DAY_MS;
    let root = tempdir()?;
    let installed = create_test_resource(root.path(), skill_input("Installed", "# Installed"))?;
    let mut sourced = create_test_resource(root.path(), skill_input("Sourced", "# Sourced"))?;
    // A real native file: its birth time is when the harness first had the Resource.
    let native = tempdir()?;
    let native_skill = native.path().join("SKILL.md");
    let before_birth_ms = chrono::Utc::now().timestamp_millis() - 60_000;
    std::fs::write(&native_skill, "# Sourced")?;
    let mut native_sources = sourced.sources.clone();
    native_sources.push(NativeSourceRef {
        id: "sourced-claude".into(),
        harness: HarnessId::ClaudeCode,
        scope: Scope::User,
        project_id: None,
        logical_path: "~/.claude/skills/sourced/SKILL.md".into(),
        real_path: native_skill.display().to_string(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: sourced.bundle_digest.to_string(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
    });
    sourced.replace_sources(native_sources)?;
    let target = |id: &str, harness: HarnessId| HarnessTarget {
        id: crate::test_support::test_id(id),
        harness,
        scope: Scope::User,
        label: id.into(),
        root_path: format!("/native/{id}"),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    };
    let claude = target("claude-user", HarnessId::ClaudeCode);
    let cursor = target("cursor-user", HarnessId::Cursor);
    let receipt =
        |id: &str, target: &HarnessTarget, status: InstallationStatus| InstallationReceipt {
            id: crate::test_support::test_id(id),
            resource_id: installed.id.clone(),
            target_id: target.id.clone(),
            harness: target.harness,
            scope: target.scope,
            target_label: target.label.clone(),
            absolute_path: format!("{}/installed", target.root_path),
            artifact_root: format!("{}/installed", target.root_path),
            digest: installed.bundle_digest.to_string(),
            files: Vec::new(),
            installed_at: "2026-08-12T00:00:00Z".into(),
            status,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        };
    let mut snapshot = empty_library_snapshot();
    snapshot.resources = vec![installed.clone(), sourced.clone()];
    snapshot.targets = vec![claude.clone(), cursor.clone()];
    snapshot.installation_receipts = vec![
        receipt("installed-claude", &claude, InstallationStatus::InSync),
        receipt("installed-cursor", &cursor, InstallationStatus::InSync),
    ];
    let mut store = LibraryStore::open(root.path())?;
    store.publish_authoritative_snapshot(&snapshot, "test-usage-evidence")?;

    let footprint = |resource: &Resource, bundle_digest: &str| ResourceTokenFootprint {
        resource_id: resource.id.to_string(),
        bundle_digest: bundle_digest.into(),
        harness: "claude-code".into(),
        scope: "user".into(),
        target_identity: "claude-code-user".into(),
        primary_relative_path: "SKILL.md".into(),
        tokenizer_profile: "test-bpe".into(),
        adapter_contract_version: 1,
        instruction_tokens: 300,
        supporting_text_tokens: 0,
        full_text_tokens: 300,
        excluded_file_count: 0,
        computed_at_ms: 1,
        listing_tokens: Some(40),
        listing_chars: Some(160),
    };
    store.upsert_token_footprints(&[
        footprint(&installed, installed.bundle_digest.as_str()),
        // A footprint of another revision is not current.
        footprint(&sourced, "sha256-older-revision"),
    ])?;
    let claude_event = |resource: &Resource, key: &str, at: i64| ResourceActivityEvent {
        harness: "claude-code".into(),
        source_id: "projects-jsonl-v1".into(),
        ..activity_event(resource.id.as_str(), key, at, None)
    };
    store.record_activity_batch(
        &[
            claude_event(&installed, "installed-old", now - 60 * DAY_MS),
            claude_event(&installed, "installed-1", now - 2 * DAY_MS),
            claude_event(&installed, "installed-2", now - DAY_MS),
            claude_event(&sourced, "sourced-old", now - 40 * DAY_MS),
            // After the window end: ignored.
            claude_event(&sourced, "sourced-future", now + DAY_MS),
        ],
        &[
            UsageSessionRecord {
                session_key: "a".repeat(64),
                harness: "claude-code".into(),
                source_id: "projects-jsonl-v1".into(),
                started_at_ms: now - DAY_MS,
            },
            UsageSessionRecord {
                session_key: "b".repeat(64),
                harness: "claude-code".into(),
                source_id: "projects-jsonl-v1".into(),
                started_at_ms: now - 50 * DAY_MS,
            },
        ],
        &[],
        &[],
        None,
        &[],
    )?;

    let evidence = store.usage_evidence(ActivityWindow::Days30, now)?;
    assert_eq!(
        evidence.sessions,
        [engine::insights::activity::HarnessSessionCount {
            harness: HarnessId::ClaudeCode,
            sessions: 1,
        }]
    );
    let find = |resource: &Resource| {
        evidence
            .resources
            .iter()
            .find(|evidence| evidence.resource_id == resource.id)
            .ok_or("Resource evidence missing")
    };
    let installed_evidence = find(&installed)?;
    assert_eq!(installed_evidence.name, "Installed");
    assert_eq!(installed_evidence.kind, ResourceKind::Skill);
    assert_eq!(installed_evidence.origin, ResourceOrigin::Local);
    assert_eq!(
        installed_evidence.precondition.bundle_digest(),
        Some(&installed.bundle_digest)
    );
    assert!(installed_evidence.created_at_ms.is_some_and(|at| at > 0));
    // The installed artifacts are not on disk, so when the harness got them is unknown.
    assert_eq!(
        installed_evidence.deliveries,
        [
            ResourceDelivery {
                harness: HarnessId::ClaudeCode,
                scope: Scope::User,
                since_ms: None,
            },
            ResourceDelivery {
                harness: HarnessId::Cursor,
                scope: Scope::User,
                since_ms: None,
            },
        ]
    );
    // The earliest session ever recorded, not only those in the window.
    assert_eq!(
        evidence.first_sessions,
        [(HarnessId::ClaudeCode, now - 50 * DAY_MS)]
    );
    assert_eq!(
        installed_evidence.loads,
        [HarnessLoads {
            harness: HarnessId::ClaudeCode,
            loads: 2,
            last_at_ms: now - DAY_MS,
        }]
    );
    assert_eq!(installed_evidence.last_loaded_at_ms, Some(now - DAY_MS));
    // Both loads in the window fall in its newest eighth; the 60-day-old one is outside it.
    assert_eq!(installed_evidence.load_buckets, [0, 0, 0, 0, 0, 0, 0, 2]);
    assert!(find(&sourced)?.load_buckets.is_empty());
    let week = store.usage_evidence(ActivityWindow::Days7, now)?;
    let week_installed = week
        .resources
        .iter()
        .find(|evidence| evidence.resource_id == installed.id)
        .ok_or("Resource evidence missing")?;
    // Five and six days into a seven-day window: its sixth and seventh eighths.
    assert_eq!(week_installed.load_buckets, [0, 0, 0, 0, 0, 1, 1, 0]);
    assert_eq!(
        installed_evidence.footprints,
        [HarnessFootprint {
            harness: HarnessId::ClaudeCode,
            scope: Scope::User,
            listing_tokens: Some(40),
            listing_chars: Some(160),
            per_use_tokens: 300,
        }]
    );
    assert_eq!(installed_evidence.kept_bundle_digest, None);

    let sourced_evidence = find(&sourced)?;
    let [delivery] = sourced_evidence.deliveries.as_slice() else {
        return Err("one delivery per harness and scope".into());
    };
    assert_eq!(
        (delivery.harness, delivery.scope),
        (HarnessId::ClaudeCode, Scope::User)
    );
    let after_birth_ms = chrono::Utc::now().timestamp_millis() + 60_000;
    assert!(
        delivery
            .since_ms
            .is_some_and(|since| (before_birth_ms..=after_birth_ms).contains(&since)),
        "the native file's birth time, got {:?}",
        delivery.since_ms
    );
    assert!(sourced_evidence.loads.is_empty());
    assert_eq!(sourced_evidence.last_loaded_at_ms, Some(now - 40 * DAY_MS));
    assert!(sourced_evidence.footprints.is_empty());
    Ok(())
}

/// Kitling's own first-seen time only ever moves earlier: rewriting the harness's file does not
/// make a Resource new again, and the earliest session that offered it moves it back. Offers
/// are counted once per session however often a transcript is read, and Clear history removes
/// them but keeps the first-seen time, a fact about the machine.
#[test]
#[allow(clippy::too_many_lines)]
fn first_seen_never_moves_later_and_offers_count_once() -> Result<(), Box<dyn std::error::Error>> {
    use engine::insights::usage_overview::HarnessAvailability;
    const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
    let root = tempdir()?;
    let mut skill = create_test_resource(root.path(), skill_input("Offered", "# Offered"))?;
    let native = tempdir()?;
    let native_skill = native.path().join("SKILL.md");
    std::fs::write(&native_skill, "# Offered")?;
    let mut native_sources = skill.sources.clone();
    native_sources.push(NativeSourceRef {
        id: "offered-claude".into(),
        harness: HarnessId::ClaudeCode,
        scope: Scope::User,
        project_id: None,
        logical_path: "~/.claude/skills/offered/SKILL.md".into(),
        real_path: native_skill.display().to_string(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: skill.bundle_digest.to_string(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
    });
    skill.replace_sources(native_sources)?;
    let mut snapshot = empty_library_snapshot();
    snapshot.resources = vec![skill.clone()];
    let mut store = LibraryStore::open(root.path())?;
    store.publish_authoritative_snapshot(&snapshot, "test-first-seen")?;
    let now = chrono::Utc::now().timestamp_millis() + DAY_MS;
    let since = |store: &LibraryStore| -> Result<Option<i64>, Box<dyn std::error::Error>> {
        let evidence = store.usage_evidence(ActivityWindow::Days30, now)?;
        let resource = evidence
            .resources
            .iter()
            .find(|resource| resource.resource_id == skill.id)
            .ok_or("Resource evidence missing")?;
        Ok(resource
            .deliveries
            .first()
            .and_then(|delivery| delivery.since_ms))
    };

    let born = since(&store)?.ok_or("the file's birth time seeds first-seen")?;
    // Kitling rewrites the file: its birth time moves later, first-seen does not.
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::remove_file(&native_skill)?;
    std::fs::write(&native_skill, "# Offered again")?;
    assert_eq!(since(&store)?, Some(born), "a rewritten file is not new");

    let session = |key: char, started_at_ms: i64| UsageSessionRecord {
        session_key: key.to_string().repeat(64),
        harness: "claude-code".into(),
        source_id: "projects-jsonl-v1".into(),
        started_at_ms,
    };
    let offer = |key: char| UsageSessionOfferRecord {
        session_key: key.to_string().repeat(64),
        resource_id: skill.id.to_string(),
    };
    let sessions = [
        session('a', born - 10 * DAY_MS),
        session('b', born - 5 * DAY_MS),
        session('c', born - 60 * DAY_MS),
        // Offers nothing: counts toward exposure, not toward offers.
        session('d', born - 2 * DAY_MS),
    ];
    let offers = [offer('a'), offer('b'), offer('c')];
    store.record_activity_batch(&[], &sessions, &offers, &[], None, &[])?;
    // A rescan records the same pairs again.
    store.record_activity_batch(&[], &sessions, &offers, &[], None, &[])?;
    assert_eq!(
        since(&store)?,
        Some(born - 60 * DAY_MS),
        "the earliest session that offered it moves first-seen earlier"
    );
    let availability = |store: &LibraryStore| -> Result<_, Box<dyn std::error::Error>> {
        Ok(store
            .usage_evidence(ActivityWindow::Days30, now)?
            .resources
            .into_iter()
            .find(|resource| resource.resource_id == skill.id)
            .ok_or("Resource evidence missing")?
            .availability)
    };
    assert_eq!(
        availability(&store)?,
        [HarnessAvailability {
            harness: HarnessId::ClaudeCode,
            // `c` is outside the 30-day window.
            offered_sessions: 2,
            exposed_sessions: Some(3),
        }]
    );

    store.clear_activity_history(chrono::Utc::now().timestamp_millis())?;
    assert_eq!(
        since(&store)?,
        Some(born - 60 * DAY_MS),
        "Clear history keeps first-seen"
    );
    let offers_left: i64 =
        store
            .connection
            .query_row("SELECT count(*) FROM usage_session_offers", [], |row| {
                row.get(0)
            })?;
    assert_eq!(offers_left, 0, "Clear history removes offers");
    Ok(())
}

fn usage_session(key: &str, harness: &str, started_at_ms: i64) -> UsageSessionRecord {
    UsageSessionRecord {
        session_key: format!("{key:0>64}"),
        harness: harness.into(),
        source_id: "sessions-jsonl-v1".into(),
        started_at_ms,
    }
}

fn usage_model(key: &str, model: &str) -> UsageSessionModelRecord {
    UsageSessionModelRecord {
        session_key: format!("{key:0>64}"),
        model: model.into(),
    }
}

/// Each harness's models come back recent first, each once, and the harness used most is the
/// one with the most sessions since the cutoff, the latest session breaking a tie.
#[test]
fn harness_models_seen_lists_recent_models_and_the_harness_used_most()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(
        store.harness_models_seen(0)?,
        engine::insights::models_seen::HarnessModelsSeen::default(),
        "no sessions: no models and no harness used most"
    );
    let sessions = [
        usage_session("a1", "claude-code", 100),
        usage_session("a2", "claude-code", 300),
        usage_session("c1", "codex", 200),
        usage_session("c2", "codex", 250),
        // A harness value this build cannot parse is skipped, though it has the most sessions.
        usage_session("e1", "Not a harness", 40),
        usage_session("e2", "Not a harness", 41),
        usage_session("e3", "Not a harness", 42),
    ];
    let models = [
        usage_model("a1", "claude-sonnet-4-5"),
        usage_model("a1", "claude-opus-4-1"),
        usage_model("a2", "claude-opus-4-1"),
        usage_model("a2", "claude-haiku-4-5"),
        usage_model("c1", "gpt-5.5"),
        usage_model("c2", "gpt-6"),
        usage_model("c2", "gpt-5.5"),
        usage_model("e1", "old-model"),
        // A session never recorded keeps no model.
        usage_model("f1", "ghost-model"),
    ];
    store.record_activity_batch(&[], &sessions, &[], &models, None, &[])?;
    // A rescan records the same pairs again; each is kept once.
    store.record_activity_batch(&[], &sessions, &[], &models, None, &[])?;

    let seen = store.harness_models_seen(0)?;
    assert_eq!(
        seen.models,
        std::collections::BTreeMap::from([
            (
                HarnessId::ClaudeCode,
                vec![
                    // Both last ran at 300: ordered by id.
                    "claude-haiku-4-5".to_owned(),
                    "claude-opus-4-1".to_owned(),
                    "claude-sonnet-4-5".to_owned(),
                ]
            ),
            (
                HarnessId::Codex,
                vec!["gpt-5.5".to_owned(), "gpt-6".to_owned()]
            ),
        ])
    );
    assert_eq!(seen.models_for(HarnessId::Cursor), [] as [String; 0]);
    assert_eq!(
        seen.most_used,
        Some(HarnessId::ClaudeCode),
        "two sessions each: Claude Code's latest is newer"
    );
    assert_eq!(
        store.harness_models_seen(200)?.most_used,
        Some(HarnessId::Codex),
        "a session starting at the cutoff counts"
    );
    assert_eq!(store.harness_models_seen(301)?.most_used, None);
    let stored: i64 =
        store
            .connection
            .query_row("SELECT count(*) FROM usage_session_models", [], |row| {
                row.get(0)
            })?;
    assert_eq!(
        stored, 8,
        "each recorded pair once, none for the unrecorded session"
    );

    store.clear_activity_history(chrono::Utc::now().timestamp_millis())?;
    assert_eq!(
        store.harness_models_seen(0)?,
        engine::insights::models_seen::HarnessModelsSeen::default(),
        "Clear history removes models"
    );
    Ok(())
}

/// A harness keeps only its most recently used models.
#[test]
fn harness_models_seen_keeps_each_harness_most_recent_models()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let count = engine::insights::models_seen::MAX_MODELS_SEEN_PER_HARNESS + 2;
    let sessions = (0..count)
        .zip(1_000_i64..)
        .map(|(index, started_at_ms)| usage_session(&format!("{index:x}"), "codex", started_at_ms))
        .collect::<Vec<_>>();
    let models = (0..count)
        .map(|index| usage_model(&format!("{index:x}"), &format!("model-{index:02}")))
        .collect::<Vec<_>>();
    store.record_activity_batch(&[], &sessions, &[], &models, None, &[])?;

    assert_eq!(
        store.harness_models_seen(0)?.models_for(HarnessId::Codex),
        (2..count)
            .rev()
            .map(|index| format!("model-{index:02}"))
            .collect::<Vec<_>>()
    );
    Ok(())
}

/// A batch's models must be model ids of recorded-shape session keys.
#[test]
fn session_models_are_validated_before_they_are_recorded() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let sessions = [usage_session("a1", "codex", 1)];
    for (case, model) in [
        (
            "a path for a key",
            UsageSessionModelRecord {
                session_key: "rollout.jsonl".into(),
                model: "gpt-5.5".into(),
            },
        ),
        ("an empty model", usage_model("a1", "")),
        ("a control character", usage_model("a1", "gpt\u{7}")),
        (
            "a model past its bound",
            usage_model("a1", &"m".repeat(257)),
        ),
    ] {
        let result = store.record_activity_batch(&[], &sessions, &[], &[model], None, &[]);
        assert!(
            matches!(result, Err(LibraryError::Invalid(_))),
            "{case}: {result:?}"
        );
    }
    Ok(())
}
