//! Resource search, display order, page-count caching, and stat-keyed verification records.

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn page_names(page: &LibraryResourcePage) -> Vec<String> {
    page.entries
        .iter()
        .map(|entry| entry.name.clone())
        .collect()
}

#[test]
fn search_follows_resource_rows_and_new_resources_are_listed_first()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let first = authoring.create_resource(
        root.path(),
        skill_input("Original Name", "# Original Name\n"),
    )?;
    authoring.create_resource(root.path(), skill_input("Second", "# Second\n"))?;
    authoring.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: first.id.clone(),
            name: "Renamed Entry".into(),
            description: "Fresh text".into(),
            content: "# Renamed\n".into(),
            tags: first.tags.clone(),
        },
    )?;
    let mut store = LibraryStore::open(root.path())?;
    store.validate_current_schema()?;
    assert!(
        resource_page(&mut store, "original", None, 0, 25)?
            .entries
            .is_empty()
    );
    assert_eq!(
        page_names(&resource_page(&mut store, "renamed", None, 0, 25)?),
        ["Renamed Entry"]
    );
    let order = store
        .authoritative_snapshot()?
        .resources
        .into_iter()
        .map(|resource| resource.name.clone())
        .collect::<Vec<_>>();
    assert_eq!(order, ["Second", "Renamed Entry"]);
    Ok(())
}

#[test]
fn search_lists_exact_and_prefix_name_matches_first() -> TestResult {
    let root = tempdir()?;
    let mut described = skill_input("Accessibility audit", "# Audit\n");
    described.description = "Review a page for accessibility.".into();
    create_test_resource(root.path(), described)?;
    create_test_resource(root.path(), skill_input("Code review", "# Code\n"))?;
    create_test_resource(root.path(), skill_input("Reviewer notes", "# Notes\n"))?;
    create_test_resource(root.path(), skill_input("Review", "# Review\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(
        page_names(&resource_page(&mut store, "review", None, 0, 25)?),
        [
            "Review",
            "Reviewer notes",
            "Code review",
            "Accessibility audit"
        ]
    );
    let first = resource_page(&mut store, "review", None, 0, 2)?;
    let second = resource_page(&mut store, "review", None, 2, 2)?;
    assert_eq!(page_names(&first), ["Review", "Reviewer notes"]);
    assert_eq!(page_names(&second), ["Code review", "Accessibility audit"]);
    Ok(())
}

#[test]
fn search_ignores_words_that_are_only_punctuation() -> TestResult {
    let root = tempdir()?;
    create_test_resource(
        root.path(),
        skill_input("Research & Development", "# Lab\n"),
    )?;
    create_test_resource(root.path(), skill_input("Research notes", "# Notes\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    for query in ["Research & Development", "& Research dev", "Research - Dev"] {
        assert_eq!(
            page_names(&resource_page(&mut store, query, None, 0, 25)?),
            ["Research & Development"],
            "{query}"
        );
    }
    Ok(())
}

#[test]
fn global_instructions_are_excluded_from_filtered_pages() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    ResourceAuthoring::default().create_harness_instruction(
        &crate::test_support::NoPermissionRules,
        root.path(),
        HarnessId::Codex,
        "Global rules.".into(),
    )?;
    create_test_resource(root.path(), skill_input("Plain skill", "# Plain skill\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut request = ResourcePageRequest::new(0, 25, "", None);
    request.instruction_filter = engine::queries::ResourceInstructionFilter::ExcludeGlobal;
    assert_eq!(
        page_names(&store.indexed_resource_page(&request, None)?),
        ["Plain skill"]
    );
    Ok(())
}

#[test]
fn the_ready_line_counts_what_the_library_lists() -> TestResult {
    let root = tempdir()?;
    ResourceAuthoring::default().create_harness_instruction(
        &crate::test_support::NoPermissionRules,
        root.path(),
        HarnessId::Codex,
        "Global rules.".into(),
    )?;
    create_test_resource(root.path(), skill_input("Plain skill", "# Plain skill\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let mut request = ResourcePageRequest::new(0, 25, "", None);
    request.instruction_filter = engine::queries::ResourceInstructionFilter::ExcludeGlobal;
    let listed = store.indexed_resource_page(&request, None)?.total_count;
    assert_eq!(listed, 1);
    assert_eq!(
        store
            .read_model(&AwaitedDelivery::Nothing, None)?
            .resource_count,
        listed
    );
    Ok(())
}

#[test]
fn page_counts_are_cached_until_any_connection_writes() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("Cached A", "# Cached A\n"))?;
    let mut reader = LibraryStore::open(root.path())?;
    assert_eq!(resource_page(&mut reader, "", None, 0, 25)?.total_count, 1);
    create_test_resource(root.path(), skill_input("Cached B", "# Cached B\n"))?;
    let page = resource_page(&mut reader, "", None, 0, 25)?;
    assert_eq!(page.total_count, 2);
    assert_eq!(page.kind_counts, [2, 0, 0, 0]);
    Ok(())
}

#[test]
fn contiguous_name_pages_match_offset_pages() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    for name in ["delta", "Alpha", "charlie", "Bravo", "echo"] {
        create_test_resource(root.path(), skill_input(name, &format!("# {name}\n")))?;
    }
    let mut store = LibraryStore::open(root.path())?;
    let mut sequential = Vec::new();
    for offset in 0..5 {
        sequential.extend(page_names(&resource_page(&mut store, "", None, offset, 1)?));
    }
    assert_eq!(sequential, ["Alpha", "Bravo", "charlie", "delta", "echo"]);
    let mut fresh = LibraryStore::open(root.path())?;
    assert_eq!(
        page_names(&resource_page(&mut fresh, "", None, 3, 2)?),
        ["delta", "echo"]
    );
    assert_eq!(
        page_names(&resource_page(&mut store, "", None, 1, 1)?),
        ["Bravo"],
        "a non-contiguous request after a contiguous walk still uses the offset"
    );
    Ok(())
}

#[test]
fn unchanged_publication_reuses_verification_records_until_a_file_changes()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let resource = create_test_resource(root.path(), skill_input("Verified", "# Verified\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let snapshot = store.authoritative_snapshot()?;
    store.publish_authoritative_snapshot(&snapshot, "verify-1")?;
    let recorded =
        store
            .connection
            .query_row("SELECT COUNT(*) FROM file_verifications", [], |row| {
                row.get::<_, i64>(0)
            })?;
    assert!(recorded >= 2, "canonical and pinned files are recorded");

    let canonical = root
        .path()
        .join("resources")
        .join(&resource.id)
        .join("canonical")
        .join(&resource.entrypoint_path);
    let original = fs::read(&canonical)?;
    let mut tampered = original.clone();
    tampered[0] ^= 1;
    fs::write(&canonical, &tampered)?;
    for operation_id in ["verify-2", "verify-3"] {
        let verified = store.verify_resource_files_cached(&snapshot.resources);
        assert!(
            matches!(verified, Err(LibraryError::DigestMismatch { .. })),
            "before {operation_id}: {verified:?}"
        );
        // The Resource's version stays, so the publication goes through; it must not record the
        // changed file as verified.
        store.publish_authoritative_snapshot(&snapshot, operation_id)?;
    }
    fs::write(&canonical, &original)?;
    store.verify_resource_files_cached(&snapshot.resources)?;
    Ok(())
}

fn machine_rows(store: &LibraryStore, resource_id: &str) -> rusqlite::Result<[i64; 3]> {
    store.connection.query_row(
        "SELECT (SELECT COUNT(*) FROM file_approvals WHERE resource_id = ?1),
                (SELECT COUNT(*) FROM file_declines WHERE resource_id = ?1),
                (SELECT COUNT(*) FROM delivery_exclusions WHERE resource_id = ?1)",
        params![resource_id],
        |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]),
    )
}

fn record_machine_rows(store: &mut LibraryStore, resource_id: &str) -> TestResult {
    let answer = |path: &str| domain::trust::FileApproval {
        path: path.into(),
        digest: "digest".into(),
        kind: domain::trust::ApprovalKind::Executable,
    };
    crate::library_store::file_approvals::insert_file_approvals(
        &store.connection,
        resource_id,
        &[answer("allowed.sh")],
        1,
    )?;
    crate::library_store::file_approvals::insert_file_declines(
        &store.connection,
        resource_id,
        &[answer("declined.sh")],
        1,
    )?;
    store.exclude_delivery_targets(resource_id, &["target-1".into()])?;
    Ok(())
}

#[test]
fn upserting_a_resource_keeps_its_machine_rows() -> TestResult {
    let root = tempdir()?;
    let authoring = ResourceAuthoring::default();
    let resource = authoring.create_resource(root.path(), skill_input("Kept", "# Kept\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    record_machine_rows(&mut store, resource.id.as_str())?;
    drop(store);

    authoring.update_resource_at_current_head(
        root.path(),
        UpdateResourceInput {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            id: resource.id.clone(),
            name: "Renamed".into(),
            description: "Fresh text".into(),
            content: "# Renamed\n".into(),
            tags: resource.tags.clone(),
        },
    )?;
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(machine_rows(&store, resource.id.as_str())?, [1, 1, 1]);

    let snapshot = store.authoritative_snapshot()?;
    store.publish_authoritative_snapshot(&snapshot, "republish")?;
    assert_eq!(machine_rows(&store, resource.id.as_str())?, [1, 1, 1]);
    Ok(())
}

#[test]
fn deleting_a_resource_cascades_its_machine_rows() -> TestResult {
    let root = tempdir()?;
    let kept = create_test_resource(root.path(), skill_input("Kept", "# Kept\n"))?;
    let removed = create_test_resource(root.path(), skill_input("Removed", "# Removed\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    record_machine_rows(&mut store, kept.id.as_str())?;
    record_machine_rows(&mut store, removed.id.as_str())?;
    drop(store);

    LibraryWriteSession::acquire(root.path())?
        .remove_canonical_resource(&removed.id, &removed.bundle_digest)?;

    let store = LibraryStore::open(root.path())?;
    assert_eq!(machine_rows(&store, removed.id.as_str())?, [0, 0, 0]);
    assert_eq!(machine_rows(&store, kept.id.as_str())?, [1, 1, 1]);
    Ok(())
}

#[test]
fn deleting_a_resource_prunes_its_verification_records() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let kept = create_test_resource(root.path(), skill_input("Kept", "# Kept\n"))?;
    let removed = create_test_resource(root.path(), skill_input("Removed", "# Removed\n"))?;
    let mut store = LibraryStore::open(root.path())?;
    let snapshot = store.authoritative_snapshot()?;
    store.publish_authoritative_snapshot(&snapshot, "record-verifications")?;
    let canonical_records = |store: &LibraryStore, resource: &Resource| {
        store.connection.query_row(
            "SELECT COUNT(*) FROM file_verifications WHERE path LIKE ?1",
            params![format!("%/resources/{}/canonical/%", resource.id)],
            |row| row.get::<_, i64>(0),
        )
    };
    assert!(canonical_records(&store, &kept)? > 0);
    assert!(canonical_records(&store, &removed)? > 0);
    drop(store);

    LibraryWriteSession::acquire(root.path())?
        .remove_canonical_resource(&removed.id, &removed.bundle_digest)?;

    let store = LibraryStore::open(root.path())?;
    assert_eq!(canonical_records(&store, &removed)?, 0);
    assert!(canonical_records(&store, &kept)? > 0);
    Ok(())
}
