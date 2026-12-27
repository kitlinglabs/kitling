//! Retention pruning, the maintenance interval, and reclaiming space with `VACUUM`.

use super::*;
use crate::library_store::retention::{
    FINISHED_OPERATION_RETENTION_MS, MAINTENANCE_INTERVAL_MS, StorageMaintenance,
    USAGE_HISTORY_RETENTION_MS,
};
use engine::content::ContentPageRequest;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 24 * 60 * 60 * 1_000;

fn count(store: &LibraryStore, sql: &str) -> rusqlite::Result<i64> {
    store.connection.query_row(sql, [], |row| row.get(0))
}

fn session_key(name: &str) -> String {
    format!("{name:0>64}")
}

fn seed_history(store: &LibraryStore, resource_id: &str, live_path: &Path) -> rusqlite::Result<()> {
    let kept = NOW - USAGE_HISTORY_RETENTION_MS + DAY;
    let expired = NOW - USAGE_HISTORY_RETENTION_MS - DAY;
    for (key, at) in [("kept", kept), ("expired", expired)] {
        store.connection.execute(
            "INSERT INTO resource_activity_events
             (event_key, resource_id, harness, source_id, observed_at_ms, confidence,
              detection_method)
             VALUES (?1, ?2, 'codex', 'source', ?3, 'confirmed', 'test')",
            params![key, resource_id, at],
        )?;
        store.connection.execute(
            "INSERT INTO usage_sessions (session_key, harness, source_id, started_at_ms)
             VALUES (?1, 'codex', 'source', ?2)",
            params![session_key(key), at],
        )?;
        store.connection.execute(
            "INSERT INTO usage_session_offers (session_key, resource_id) VALUES (?1, ?2)",
            params![session_key(key), resource_id],
        )?;
        store.connection.execute(
            "INSERT INTO usage_context_snapshots (day_start_ms, harness, idle_tokens)
             VALUES (?1, 'codex', 10)",
            params![at],
        )?;
        store.connection.execute(
            "INSERT INTO activity_observer_file_scans
             (harness, source_id, relative_path, offset, device, inode, last_scanned_at_ms)
             VALUES ('codex', 'source', ?1, 0, 1, 1, ?2)",
            params![format!("{key}.jsonl"), at],
        )?;
    }
    for path in [
        live_path.to_string_lossy().into_owned(),
        live_path
            .with_extension("gone")
            .to_string_lossy()
            .into_owned(),
    ] {
        store.connection.execute(
            "INSERT INTO file_verifications (path, size, mtime_ns, inode, digest, verified_at_ms)
             VALUES (?1, 1, 1, 1, 'digest', 1)",
            params![path],
        )?;
    }
    let old = NOW - FINISHED_OPERATION_RETENTION_MS - DAY;
    let recent = NOW - FINISHED_OPERATION_RETENTION_MS + DAY;
    for (id, state, at) in [
        ("old-complete", "complete", old),
        ("old-failed", "failed", old),
        ("old-cancelled", "cancelled", old),
        ("recent-complete", "complete", recent),
        ("old-planned", "planned", old),
        ("old-applying", "applying", old),
        ("old-target-written", "target-written", old),
        ("old-receipt-recorded", "receipt-recorded", old),
    ] {
        insert_operation(store, id, state, at)?;
    }
    Ok(())
}

fn insert_operation(store: &LibraryStore, id: &str, state: &str, at: i64) -> rusqlite::Result<()> {
    store
        .connection
        .execute(
            "INSERT INTO operations
             (operation_id, kind, generation, state, details_json, created_at_ms, updated_at_ms)
             VALUES (?1, 'create-resource', 1, ?2, '{}', ?3, ?3)",
            params![id, state, at],
        )
        .map(|_| ())
}

#[test]
fn pruning_keeps_rows_inside_retention_and_open_operations() -> TestResult {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Used", "# Used"))?;
    let live_path = root.path().join("verified.md");
    fs::write(&live_path, "bytes")?;
    let mut store = LibraryStore::open(root.path())?;
    seed_history(&store, &resource.id, &live_path)?;

    store.prune_retained_history(NOW)?;

    for table in [
        "resource_activity_events",
        "usage_sessions",
        "usage_session_offers",
        "usage_context_snapshots",
        "activity_observer_file_scans",
    ] {
        assert_eq!(
            count(&store, &format!("SELECT COUNT(*) FROM {table}"))?,
            1,
            "{table}"
        );
    }
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM resource_activity_events WHERE event_key = 'kept'"
        )?,
        1
    );
    let verified = |path: &Path| -> rusqlite::Result<i64> {
        store.connection.query_row(
            "SELECT COUNT(*) FROM file_verifications WHERE path = ?1",
            params![path.to_string_lossy()],
            |row| row.get(0),
        )
    };
    assert_eq!(verified(&live_path)?, 1);
    assert_eq!(verified(&live_path.with_extension("gone"))?, 0);
    assert!(
        count(&store, "SELECT COUNT(*) FROM file_verifications")? > 1,
        "records of the Resource's own canonical files stay"
    );
    let mut remaining = store
        .connection
        .prepare("SELECT operation_id FROM operations ORDER BY operation_id")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    remaining.sort();
    assert_eq!(
        remaining,
        [
            "old-applying",
            "old-planned",
            "old-receipt-recorded",
            "old-target-written",
            "recent-complete",
        ]
    );
    Ok(())
}

#[test]
fn finished_operations_stay_while_one_awaits_recovery() -> TestResult {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let old = NOW - FINISHED_OPERATION_RETENTION_MS - DAY;
    insert_operation(&store, "old-complete", "complete", old)?;
    insert_operation(&store, "old-recovery", "recovery-required", old)?;

    store.prune_retained_history(NOW)?;

    assert_eq!(count(&store, "SELECT COUNT(*) FROM operations")?, 2);
    Ok(())
}

#[test]
fn maintenance_runs_at_most_once_per_interval() -> TestResult {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    assert!(matches!(
        store.maintain(NOW)?,
        StorageMaintenance::Ran(report) if report.integrity_problems == 0
    ));
    assert_eq!(
        store.maintain(NOW + MAINTENANCE_INTERVAL_MS - 1)?,
        StorageMaintenance::NotDue
    );
    assert!(matches!(
        store.maintain(NOW + MAINTENANCE_INTERVAL_MS)?,
        StorageMaintenance::Ran(_)
    ));
    assert!(
        matches!(store.maintain(NOW - DAY)?, StorageMaintenance::Ran(_)),
        "a clock set back before the last pass does not stall maintenance"
    );
    Ok(())
}

#[test]
fn maintenance_waits_while_an_operation_is_live() -> TestResult {
    let root = tempdir()?;
    drop(LibraryStore::open(root.path())?);
    let _admission = crate::authoring::OperationAdmission::acquire(root.path())?;
    let mut session = LibraryWriteSession::acquire(root.path())?;
    assert_eq!(
        session.maintain_storage(NOW)?,
        StorageMaintenance::OperationsLive
    );
    Ok(())
}

#[test]
fn search_finds_every_kind_after_a_forced_vacuum() -> TestResult {
    let root = tempdir()?;
    // Deleted rows leave rowid gaps a VACUUM may close, which shifts later rows' rowids.
    let doomed = create_test_resource(root.path(), skill_input("Doomed", "# Doomed"))?;
    create_test_resource(root.path(), skill_input("Survivor", "# Survivor"))?;
    let mut session = LibraryWriteSession::acquire(root.path())?;
    session.remove_canonical_resource(&doomed.id, &doomed.bundle_digest)?;
    drop(session);
    let mut store = LibraryStore::open(root.path())?;
    let doomed_prompt = store.create_prompt(CreatePromptInput {
        name: "Doomed prompt".into(),
        description: String::new(),
        content: "Gone soon.".into(),
        content_format: ContentFormat::Markdown,
    })?;
    store.create_prompt(CreatePromptInput {
        name: "Release prompt".into(),
        description: String::new(),
        content: "Summarize the release.".into(),
        content_format: ContentFormat::Markdown,
    })?;
    store.delete_prompt_if(
        &doomed_prompt.id,
        &doomed_prompt.digest,
        &doomed_prompt.updated_at,
    )?;
    let doomed_context = store.create_context_collection("Doomed".into(), String::new(), None)?;
    let collection = store.create_context_collection("Needle".into(), String::new(), None)?;
    store.create_context_document(
        collection.id.as_str(),
        "a.md".into(),
        "A".into(),
        String::new(),
        ContentFormat::Markdown,
        "haystack".into(),
    )?;
    store.delete_context_collection_if(doomed_context.id.as_str(), &doomed_context.updated_at)?;

    store.reclaim_space()?;

    for index in [
        "resource_search",
        "prompt_search",
        "context_search",
        "context_collection_search",
    ] {
        store.connection.execute(
            &format!("INSERT INTO {index} ({index}, rank) VALUES ('integrity-check', 1)"),
            [],
        )?;
    }
    let resources = resource_page(&mut store, "survivor", None, 0, 25)?;
    assert_eq!(resources.total_count, 1);
    assert_eq!(resources.entries[0].name, "Survivor");
    let prompts = store.prompt_page(&ContentPageRequest::new(0, 10, "release"))?;
    assert_eq!(prompts.total_count, 1);
    for query in ["needle", "haystack"] {
        let contexts = store.context_collection_page(&ContentPageRequest::new(0, 10, query))?;
        assert_eq!(contexts.total_count, 1, "{query}");
        assert_eq!(contexts.entries[0].title, "Needle", "{query}");
    }
    assert_eq!(
        store
            .connection
            .query_row("PRAGMA freelist_count", [], |row| row.get::<_, i64>(0))?,
        0
    );
    Ok(())
}

struct Instants(std::cell::RefCell<std::collections::VecDeque<&'static str>>);

impl crate::authoring::Clock for Instants {
    fn now(&self) -> String {
        self.0
            .borrow_mut()
            .pop_front()
            .unwrap_or("2027-01-15T07:00:00.000Z")
            .to_owned()
    }
}

const EIGHT_DAYS_AGO: &str = "2027-01-07T08:00:00.000Z";
const SIX_DAYS_AGO: &str = "2027-01-09T08:00:00.000Z";

fn authoring_at(
    times: &[&'static str],
) -> ResourceAuthoring<crate::authoring::SystemDependencies, Instants> {
    ResourceAuthoring::new(
        crate::authoring::SystemDependencies,
        Instants(std::cell::RefCell::new(times.iter().copied().collect())),
    )
}

fn authored(resource: &Resource) -> domain::lineage::Precondition {
    domain::lineage::Precondition::Authored(domain::lineage::AuthoredDigest::of(resource))
}

fn revision_exists(store: &LibraryStore, revision_id: &RevisionId) -> rusqlite::Result<bool> {
    store.connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM resource_revisions WHERE revision_id = ?1)",
        params![revision_id.as_str()],
        |row| row.get(0),
    )
}

#[test]
fn abandoned_attempts_are_pruned_with_their_files_after_seven_days() -> TestResult {
    let root = tempdir()?;
    let service = authoring_at(&[
        "2027-01-01T08:00:00.000Z",
        EIGHT_DAYS_AGO,
        SIX_DAYS_AGO,
        EIGHT_DAYS_AGO,
        EIGHT_DAYS_AGO,
    ]);
    let resource = service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;
    let old = service.save_attempt(
        root.path(),
        UpdateResourceInput::of(&resource, "# Old try\n"),
        &authored(&resource),
        "agent:claude-code",
    )?;
    let recent = service.save_attempt(
        root.path(),
        UpdateResourceInput::of(&resource, "# Recent try\n"),
        &authored(&resource),
        "agent:claude-code",
    )?;
    let scored = service.save_attempt(
        root.path(),
        UpdateResourceInput::of(&resource, "# Scored try\n"),
        &authored(&resource),
        "agent:codex",
    )?;
    let published = service.save_attempt(
        root.path(),
        UpdateResourceInput::of(&resource, "# Published try\n"),
        &authored(&resource),
        "agent:cursor",
    )?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    service.publish_attempt(
        root.path(),
        &resource_id,
        published.revision_id(),
        &authored(&resource),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    store.connection.execute(
        "INSERT INTO eval_runs (run_id, resource_id, started_at_ms, finished_at_ms, trigger, status)
         VALUES ('run-1', ?1, 1, 2, 'manual', 'done')",
        params![resource.id.as_str()],
    )?;
    store.connection.execute(
        "INSERT INTO eval_arm_runs (run_id, arm, harness, model, harness_version, suite_digest,
             delivered_digest)
         VALUES ('run-1', ?1, 'claude-code', 'model', '1.0', ?2, ?2)",
        params![
            scored.revision_id().as_str(),
            format!("sha256:{}", "a".repeat(64))
        ],
    )?;
    let old_files = store.revision_files_root(&resource.id, old.revision_id().as_str())?;
    assert!(old_files.exists());

    store.prune_retained_history(NOW)?;

    assert!(!revision_exists(&store, old.revision_id())?);
    assert!(!old_files.exists(), "its bundle folder goes with it");
    assert!(
        revision_exists(&store, recent.revision_id())?,
        "six days old"
    );
    assert!(
        revision_exists(&store, scored.revision_id())?,
        "a kept eval result names it"
    );
    assert!(revision_exists(&store, published.revision_id())?);
    assert_eq!(
        store
            .resource_head(&resource_id)?
            .map(|head| head.revision_id),
        Some(published.revision_id().clone())
    );
    Ok(())
}

#[test]
fn retention_never_prunes_a_revision_with_children() -> TestResult {
    let root = tempdir()?;
    let service = authoring_at(&[EIGHT_DAYS_AGO, EIGHT_DAYS_AGO]);
    let resource = service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;
    let first = crate::test_support::head_revision_id(root.path(), &resource.id)?;
    service.update_resource(
        root.path(),
        UpdateResourceInput::of(&resource, "# Second\n"),
        &authored(&resource),
    )?;
    let mut store = LibraryStore::open(root.path())?;
    store.connection.execute(
        "INSERT INTO unpublished_revisions (revision_id, resource_id, actor, created_at_ms)
         VALUES (?1, ?2, 'agent:claude-code', 0)",
        params![first.as_str(), resource.id.as_str()],
    )?;

    store.prune_retained_history(NOW)?;

    assert!(revision_exists(&store, &first)?);
    Ok(())
}

#[test]
fn retention_keeps_saved_copies_and_their_files_past_seven_days() -> TestResult {
    let root = tempdir()?;
    let service = authoring_at(&["2027-01-01T08:00:00.000Z", EIGHT_DAYS_AGO, EIGHT_DAYS_AGO]);
    let resource = service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;
    let resource_id = ResourceId::try_new(resource.id.clone())?;
    let head = crate::test_support::head_revision_id(root.path(), &resource.id)?;
    let old_attempt = service.save_attempt(
        root.path(),
        UpdateResourceInput::of(&resource, "# Old try\n"),
        &authored(&resource),
        "agent:claude-code",
    )?;
    let source = crate::test_support::source_ref(
        "source-cursor",
        HarnessId::Cursor,
        "/Users/ada/.cursor/skills/review",
    );
    let crate::authoring::SavedCopyOutcome::Saved(saved) = service.save_copy_revision(
        root.path(),
        &resource_id,
        &head,
        (&source, HarnessId::Cursor),
        vec![crate::authoring::AdoptedResourceFile {
            relative_path: "SKILL.md".into(),
            content: b"# Saved cursor copy\n".to_vec(),
            executable: false,
            media_type: "text/markdown".into(),
        }],
    )?
    else {
        return Err("expected saved copy".into());
    };
    let mut store = LibraryStore::open(root.path())?;
    let saved_files = store.revision_files_root(&resource.id, saved.revision_id().as_str())?;
    assert!(saved_files.exists());

    store.prune_retained_history(NOW)?;

    assert!(!revision_exists(&store, old_attempt.revision_id())?);
    assert!(
        revision_exists(&store, saved.revision_id())?,
        "saved copies are kept forever (D10)"
    );
    assert_eq!(store.saved_copy_revision_count()?, 1);
    assert!(saved_files.exists(), "saved copy bytes stay intact");
    assert_eq!(
        store
            .resource_head(&resource_id)?
            .map(|head| head.revision_id),
        Some(head)
    );
    Ok(())
}

#[test]
fn maintenance_sweeps_revision_files_whose_publication_never_committed() -> TestResult {
    let root = tempdir()?;
    let service = ResourceAuthoring::default();
    let resource = service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;
    service.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput::of(&resource, "# Second\n"),
    )?;
    let revisions = root.path().join(REVISIONS_DIR).join(&resource.id);
    let folders = || -> Result<Vec<_>, std::io::Error> {
        let mut names = fs::read_dir(&revisions)?
            .map(|entry| Ok(entry?.file_name()))
            .collect::<Result<Vec<_>, std::io::Error>>()?;
        names.sort();
        Ok(names)
    };
    let committed = folders()?;
    assert_eq!(committed.len(), 2, "one folder per version");
    let leftover = revisions.join(format!("sha256-{}", "0".repeat(64)));
    fs::create_dir_all(leftover.join("files"))?;
    fs::write(leftover.join("files/SKILL.md"), "# Never committed\n")?;

    let mut session = LibraryWriteSession::acquire(root.path())?;
    assert!(matches!(
        session.maintain_storage(NOW)?,
        StorageMaintenance::Ran(_)
    ));
    drop(session);

    assert_eq!(folders()?, committed);
    Ok(())
}

#[test]
fn maintenance_sweeps_stages_a_crash_left_without_a_journal() -> TestResult {
    let root = tempdir()?;
    let kept = create_test_resource(root.path(), skill_input("Kept", "# Kept"))?;
    let resources = root.path().join(crate::authoring::RESOURCES_DIR);
    let kept_root = resources.join(&kept.id);
    let kept_stage = kept_root.join(".canonical-abandoned.tmp");
    fs::create_dir_all(&kept_stage)?;
    fs::write(kept_stage.join("SKILL.md"), b"# Half written")?;
    let new_root = resources.join("resource-never-committed");
    fs::create_dir_all(new_root.join(".canonical-abandoned.tmp"))?;

    let mut session = LibraryWriteSession::acquire(root.path())?;
    assert!(matches!(
        session.maintain_storage(NOW)?,
        StorageMaintenance::Ran(_)
    ));
    drop(session);

    assert!(!kept_stage.exists());
    assert!(!new_root.exists());
    assert!(kept_root.join(crate::authoring::CANONICAL_DIR).is_dir());
    LibraryStore::open(root.path())?.authoritative_snapshot()?;
    Ok(())
}
