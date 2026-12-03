//! Saved-copy revisions: harness copies backed up in Version history without moving the head.

use super::*;
use domain::lineage::{AuthoredDigest, Precondition};
use domain::revision::RevisionOrigin;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Ticks(RefCell<VecDeque<&'static str>>);

impl Clock for Ticks {
    fn now(&self) -> String {
        self.0
            .borrow_mut()
            .pop_front()
            .unwrap_or("2026-08-08T13:00:00.000Z")
            .to_owned()
    }
}

fn ticking(ids: &[&str], times: &[&'static str]) -> ResourceAuthoring<SequenceIds, Ticks> {
    ResourceAuthoring::new(
        SequenceIds::new(ids),
        Ticks(RefCell::new(times.iter().copied().collect())),
    )
}

const TIMES: [&str; 8] = [
    "2026-08-08T12:00:00.000Z",
    "2026-08-08T12:01:00.000Z",
    "2026-08-08T12:02:00.000Z",
    "2026-08-08T12:03:00.000Z",
    "2026-08-08T12:04:00.000Z",
    "2026-08-08T12:05:00.000Z",
    "2026-08-08T12:06:00.000Z",
    "2026-08-08T12:07:00.000Z",
];

fn skill_file(content: &str) -> Vec<AdoptedResourceFile> {
    vec![AdoptedResourceFile {
        relative_path: "SKILL.md".into(),
        content: content.as_bytes().to_vec(),
        executable: false,
        media_type: "text/markdown".into(),
    }]
}

fn cursor_source(real_path: &str) -> NativeSourceRef {
    source_ref("source-cursor", HarnessId::Cursor, real_path)
}

fn update_input(resource: &Resource, content: &str) -> UpdateResourceInput {
    UpdateResourceInput {
        id: resource.id.clone(),
        name: resource.name.clone(),
        description: resource.description.clone(),
        content: content.to_owned(),
        tags: resource.tags.clone(),
        invocation_policy: resource.invocation_policy,
    }
}

fn authored(resource: &Resource) -> Precondition {
    Precondition::Authored(AuthoredDigest::of(resource))
}

fn resource_id(resource: &Resource) -> Result<ResourceId, Box<dyn std::error::Error>> {
    Ok(ResourceId::try_new(resource.id.clone())?)
}

fn revision_ids(revisions: &[domain::revision::ResourceRevision]) -> Vec<RevisionId> {
    revisions
        .iter()
        .map(|revision| revision.revision_id().clone())
        .collect()
}

fn revision_flags(
    revisions: &[domain::revision::ResourceRevision],
) -> Vec<(RevisionId, bool, bool)> {
    revisions
        .iter()
        .map(|revision| {
            (
                revision.revision_id().clone(),
                revision.is_unpublished(),
                revision.is_saved_copy(),
            )
        })
        .collect()
}

#[test]
fn a_saved_copy_leaves_head_and_bundle_alone_and_joins_history_mode() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2"], &TIMES);
    let created = service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;
    let id = resource_id(&created)?;
    let head = head_revision_id(root.path(), &created.id)?;
    LibraryStore::open(root.path())?.record_harness_home(Some(Path::new("/Users/ada")))?;

    let attempt = service.save_attempt(
        root.path(),
        update_input(&created, "# Review\n\nAgent try.\n"),
        &authored(&created),
        "agent:claude-code",
    )?;
    let source = cursor_source("/Users/ada/.cursor/skills/review");
    let SavedCopyOutcome::Saved(saved) = service.save_copy_revision(
        root.path(),
        &id,
        &head,
        (&source, HarnessId::Cursor),
        skill_file("# Review\n\nCursor's copy.\n"),
    )?
    else {
        return Err("expected a new saved copy revision".into());
    };

    assert!(saved.is_saved_copy());
    assert!(!saved.is_unpublished());
    assert_eq!(saved.parents.as_slice(), std::slice::from_ref(&head));
    assert_eq!(
        saved.origin(),
        Some(&RevisionOrigin::SavedFromHarness {
            harness: HarnessId::Cursor,
            path: "~/.cursor/skills/review".to_owned(),
        })
    );
    assert_eq!(head_revision_id(root.path(), &created.id)?, head);

    let mut store = LibraryStore::open(root.path())?;
    let stored = store.resource_revision(saved.revision_id())?;
    assert!(stored.is_saved_copy());
    assert!(!stored.is_unpublished());
    assert_eq!(
        store.revision_origin(saved.revision_id())?,
        Some(RevisionOrigin::SavedFromHarness {
            harness: HarnessId::Cursor,
            path: "~/.cursor/skills/review".to_owned(),
        })
    );

    // Canonical bundle and Resource row stayed untouched.
    let current = store.resource(&created.id)?.ok_or("the Resource")?;
    assert_eq!(current.entrypoint_content, "# Review\n");
    let canonical = crate::load_resource_files(root.path(), &current)?;
    assert_eq!(canonical.files()[0].content, b"# Review\n");

    // Excluded from published pages, limit: 1 reads, and attempts-only reads.
    assert_eq!(
        revision_ids(&store.resource_revisions(&created.id, 10)?),
        vec![head.clone()]
    );
    assert_eq!(
        revision_ids(&store.resource_revisions(&created.id, 1)?),
        vec![head.clone()]
    );
    assert_eq!(
        revision_ids(&store.resource_revision_page(&id, 0, 10)?),
        vec![head.clone()]
    );
    assert_eq!(
        revision_flags(&store.resource_revisions_including_unpublished(&created.id, 10)?),
        vec![
            (attempt.revision_id().clone(), true, false),
            (head.clone(), false, false),
        ]
    );

    // Included in full history mode with accurate flags.
    assert_eq!(
        revision_flags(&store.resource_revision_history(&created.id, 10)?),
        vec![
            (saved.revision_id().clone(), false, true),
            (attempt.revision_id().clone(), true, false),
            (head, false, false),
        ]
    );
    Ok(())
}

#[test]
fn a_saved_copy_can_be_diffed_against_its_parent_and_restored() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2"], &TIMES);
    let created = service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;
    let id = resource_id(&created)?;
    let head = head_revision_id(root.path(), &created.id)?;
    let source = cursor_source("/Users/ada/.cursor/skills/review");
    let SavedCopyOutcome::Saved(saved) = service.save_copy_revision(
        root.path(),
        &id,
        &head,
        (&source, HarnessId::Cursor),
        skill_file("# Review\n\nCursor's copy.\n"),
    )?
    else {
        return Err("expected a new saved copy revision".into());
    };

    let store = LibraryStore::open(root.path())?;
    let changes = store.revision_changes(&id, saved.revision_id())?;
    assert_eq!(changes.base, Some(head.clone()));
    assert_eq!(changes.files.len(), 1);
    drop(store);

    let restored = service.restore_revision(root.path(), &id, saved.revision_id(), &head)?;
    assert_eq!(restored.entrypoint_content, "# Review\n\nCursor's copy.\n");
    let restored_head = head_revision_id(root.path(), &created.id)?;
    assert_ne!(restored_head, *saved.revision_id());
    let store = LibraryStore::open(root.path())?;
    assert_eq!(
        store.revision_origin(&restored_head)?,
        Some(RevisionOrigin::Restored {
            from_revision_id: saved.revision_id().clone(),
        })
    );
    Ok(())
}

#[test]
fn saved_copy_rejects_a_stale_expected_head() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2"], &TIMES);
    let created = service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;
    let id = resource_id(&created)?;
    let stale_head = head_revision_id(root.path(), &created.id)?;
    service.update_resource(
        root.path(),
        update_input(&created, "# Review\n\nUpdated.\n"),
        &authored(&created),
    )?;
    let source = cursor_source("/Users/ada/.cursor/skills/review");

    let result = service.save_copy_revision(
        root.path(),
        &id,
        &stale_head,
        (&source, HarnessId::Cursor),
        skill_file("# Review\n\nCursor's copy.\n"),
    );
    assert!(
        matches!(result, Err(AuthoringError::Conflict(_))),
        "{result:?}"
    );
    assert_eq!(
        LibraryStore::open(root.path())?.saved_copy_revision_count()?,
        0
    );
    Ok(())
}

#[test]
fn saved_copy_deduplicates_against_recoverable_revisions_and_not_attempts() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2"], &TIMES);
    let v1 = service.create_resource(root.path(), skill_input("Review", "# Version 1\n"))?;
    let id = resource_id(&v1)?;
    let v2 = service.update_resource(
        root.path(),
        update_input(&v1, "# Version 2\n"),
        &authored(&v1),
    )?;
    let head = head_revision_id(root.path(), &v2.id)?;
    let cursor = cursor_source("/Users/ada/.cursor/skills/review");
    let codex = source_ref(
        "source-codex",
        HarnessId::Codex,
        "/Users/ada/.codex/skills/review",
    );

    // Matches the current head.
    assert_eq!(
        service.save_copy_revision(
            root.path(),
            &id,
            &head,
            (&cursor, HarnessId::Cursor),
            skill_file("# Version 2\n"),
        )?,
        SavedCopyOutcome::AlreadyKept
    );
    // Matches an earlier published revision.
    assert_eq!(
        service.save_copy_revision(
            root.path(),
            &id,
            &head,
            (&cursor, HarnessId::Cursor),
            skill_file("# Version 1\n"),
        )?,
        SavedCopyOutcome::AlreadyKept
    );
    // A new digest is saved once; saving the same digest again (different timestamp & harness)
    // yields AlreadyKept and leaves one revision.
    let SavedCopyOutcome::Saved(saved) = service.save_copy_revision(
        root.path(),
        &id,
        &head,
        (&cursor, HarnessId::Cursor),
        skill_file("# Harness copy\n"),
    )?
    else {
        return Err("expected first save to commit".into());
    };
    assert_eq!(
        service.save_copy_revision(
            root.path(),
            &id,
            &head,
            (&codex, HarnessId::Codex),
            skill_file("# Harness copy\n"),
        )?,
        SavedCopyOutcome::AlreadyKept
    );
    assert_eq!(
        LibraryStore::open(root.path())?.saved_copy_revision_count()?,
        1
    );

    // An unpublished attempt does not count as recoverable, so a matching harness copy is still
    // saved permanently.
    service.save_attempt(
        root.path(),
        update_input(&v2, "# Attempt text\n"),
        &authored(&v2),
        "agent:claude-code",
    )?;
    let SavedCopyOutcome::Saved(from_attempt_bytes) = service.save_copy_revision(
        root.path(),
        &id,
        &head,
        (&cursor, HarnessId::Cursor),
        skill_file("# Attempt text\n"),
    )?
    else {
        return Err("an unpublished attempt must not suppress saving a harness copy".into());
    };
    assert_ne!(from_attempt_bytes.revision_id(), saved.revision_id());
    assert_eq!(
        LibraryStore::open(root.path())?.saved_copy_revision_count()?,
        2
    );
    Ok(())
}

#[test]
fn saved_copy_counts_in_recoverable_digests_and_revision_holds_file() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1"], &TIMES);
    let created = service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;
    let id = resource_id(&created)?;
    let head = head_revision_id(root.path(), &created.id)?;
    let attempt = service.save_attempt(
        root.path(),
        update_input(&created, "# Attempt only\n"),
        &authored(&created),
        "agent:claude-code",
    )?;
    let extra_bytes = b"extra harness note\n";
    let extra_digest = domain::digest::sha256_hex(extra_bytes);
    let source = cursor_source("/Users/ada/.cursor/skills/review");
    let SavedCopyOutcome::Saved(saved) = service.save_copy_revision(
        root.path(),
        &id,
        &head,
        (&source, HarnessId::Cursor),
        vec![
            AdoptedResourceFile {
                relative_path: "SKILL.md".into(),
                content: b"# Review\n\nWith extra.\n".to_vec(),
                executable: false,
                media_type: "text/markdown".into(),
            },
            AdoptedResourceFile {
                relative_path: "notes.txt".into(),
                content: extra_bytes.to_vec(),
                executable: false,
                media_type: "text/plain".into(),
            },
        ],
    )?
    else {
        return Err("expected saved copy".into());
    };

    let store = LibraryStore::open(root.path())?;
    let recoverable = store.recoverable_bundle_digests(&id)?;
    assert!(
        recoverable
            .iter()
            .any(|digest| digest == saved.bundle_digest.as_str()),
        "saved copy bundle digest must count as recoverable"
    );
    assert!(
        !recoverable
            .iter()
            .any(|digest| digest == attempt.bundle_digest.as_str()),
        "unpublished attempt must not count as recoverable"
    );
    assert!(store.revision_holds_file(&id, &extra_digest)?);
    assert!(!store.revision_holds_file(&id, &attempt.files[0].digest)?);
    Ok(())
}

#[test]
fn saved_copy_is_excluded_from_eval_versions_and_portable_export() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2"], &TIMES);
    let v1 = service.create_resource(root.path(), skill_input("Review", "# Version 1\n"))?;
    let id = resource_id(&v1)?;
    let first_head = head_revision_id(root.path(), &v1.id)?;
    let source = cursor_source("/Users/ada/.cursor/skills/review");
    let SavedCopyOutcome::Saved(saved) = service.save_copy_revision(
        root.path(),
        &id,
        &first_head,
        (&source, HarnessId::Cursor),
        skill_file("# Cursor copy\n"),
    )?
    else {
        return Err("expected saved copy".into());
    };
    service.update_resource(
        root.path(),
        update_input(&v1, "# Version 2\n"),
        &authored(&v1),
    )?;
    let second_head = head_revision_id(root.path(), &v1.id)?;

    let store = LibraryStore::open(root.path())?;
    let eval_skills = store.eval_skills_including_untested()?;
    assert_eq!(eval_skills.len(), 1);
    let versions: Vec<(RevisionId, u32)> = eval_skills[0]
        .versions
        .iter()
        .map(|version| (version.revision_id.clone(), version.number))
        .collect();
    assert_eq!(
        versions,
        vec![(second_head.clone(), 2), (first_head.clone(), 1)],
        "saved copy must neither appear in eval versions nor shift their numbering"
    );

    let (exported, exported_heads) = store.exported_history(&[])?;
    let exported_ids: Vec<RevisionId> = exported
        .iter()
        .map(|entry| entry.revision.revision_id().clone())
        .collect();
    assert_eq!(
        exported_ids,
        vec![first_head, second_head.clone()],
        "saved copies are machine-local and excluded from portable export (D5)"
    );
    assert!(!exported_ids.contains(saved.revision_id()));
    assert_eq!(exported_heads, vec![(id, second_head)]);
    Ok(())
}

#[test]
fn deleting_a_resource_cascades_its_saved_copies_and_files() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2"], &TIMES);
    let created = service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;
    let id = resource_id(&created)?;
    let head = head_revision_id(root.path(), &created.id)?;
    let source = cursor_source("/Users/ada/.cursor/skills/review");
    let SavedCopyOutcome::Saved(saved) = service.save_copy_revision(
        root.path(),
        &id,
        &head,
        (&source, HarnessId::Cursor),
        skill_file("# Cursor copy\n"),
    )?
    else {
        return Err("expected saved copy".into());
    };
    let saved_files = LibraryStore::open(root.path())?
        .revision_files_root(&created.id, saved.revision_id().as_str())?;
    assert!(saved_files.exists());

    let mut session = LibraryWriteSession::acquire(root.path())?;
    session.remove_canonical_resource(&created.id, &created.bundle_digest)?;
    drop(session);

    let store = LibraryStore::open(root.path())?;
    assert_eq!(store.saved_copy_revision_count()?, 0);
    assert_eq!(store.revision_owner(saved.revision_id())?, None);
    assert!(!saved_files.exists());
    Ok(())
}

#[test]
fn recent_saved_copies_lists_current_head_backups_and_clears_when_head_moves() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2", "tx-3", "tx-4"], &TIMES);
    let created = service.create_resource(root.path(), skill_input("Review", "# Review v1\n"))?;
    let id = resource_id(&created)?;
    let v1 = head_revision_id(root.path(), &created.id)?;

    let cursor = cursor_source("/Users/ada/.cursor/skills/review");
    let pi = source_ref(
        "source-pi",
        HarnessId::Pi,
        "/Users/ada/.pi/agent/skills/review",
    );
    let SavedCopyOutcome::Saved(first_cursor) = service.save_copy_revision(
        root.path(),
        &id,
        &v1,
        (&cursor, HarnessId::Cursor),
        skill_file("# Cursor edit A\n"),
    )?
    else {
        return Err("expected first cursor saved copy".into());
    };
    let SavedCopyOutcome::Saved(pi_saved) = service.save_copy_revision(
        root.path(),
        &id,
        &v1,
        (&pi, HarnessId::Pi),
        skill_file("# Pi edit\n"),
    )?
    else {
        return Err("expected pi saved copy".into());
    };
    let SavedCopyOutcome::Saved(latest_cursor) = service.save_copy_revision(
        root.path(),
        &id,
        &v1,
        (&cursor, HarnessId::Cursor),
        skill_file("# Cursor edit B\n"),
    )?
    else {
        return Err("expected second cursor saved copy".into());
    };
    assert_ne!(first_cursor.revision_id(), latest_cursor.revision_id());

    let store = LibraryStore::open(root.path())?;
    let recent = store.recent_saved_copies(&id, &v1)?;
    assert_eq!(
        recent,
        vec![
            engine::read_models::SavedCopyNote {
                harness: HarnessId::Cursor,
                revision_id: latest_cursor.revision_id().clone(),
            },
            engine::read_models::SavedCopyNote {
                harness: HarnessId::Pi,
                revision_id: pi_saved.revision_id().clone(),
            },
        ],
        "newest saved copy per harness on current head"
    );

    // Moving the head to v2 clears recent_saved_copies automatically.
    let updated = service.update_resource(
        root.path(),
        update_input(&created, "# Review v2\n"),
        &authored(&created),
    )?;
    let v2 = head_revision_id(root.path(), &updated.id)?;
    assert_ne!(v1, v2);
    assert_eq!(
        store.recent_saved_copies(&id, &v2)?,
        Vec::<engine::read_models::SavedCopyNote>::new()
    );
    Ok(())
}

#[test]
fn auto_sync_notice_counts_new_backups_and_stops_after_dismiss() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1"], &TIMES);
    service.create_resource(root.path(), skill_input("Review", "# Review\n"))?;

    let awaited = crate::library_store::AwaitedDelivery::default();
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(store.pending_auto_sync_notice_count()?, 0);
    assert_eq!(store.read_model(&awaited)?.auto_sync_notice_count, 0);

    store.record_auto_sync_notice_copy()?;
    store.record_auto_sync_notice_copy()?;
    assert_eq!(store.pending_auto_sync_notice_count()?, 2);
    assert_eq!(store.read_model(&awaited)?.auto_sync_notice_count, 2);

    store.dismiss_auto_sync_notice()?;
    assert_eq!(store.pending_auto_sync_notice_count()?, 0);
    assert_eq!(store.read_model(&awaited)?.auto_sync_notice_count, 0);

    // Further automatic syncs after dismiss do not re-arm the one-time notice.
    store.record_auto_sync_notice_copy()?;
    assert_eq!(store.pending_auto_sync_notice_count()?, 0);
    Ok(())
}
