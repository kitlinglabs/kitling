//! Attempts: an agent's unpublished versions (docs/mcp-agent-ux-plan.md, 5.1).

use super::*;
use domain::lineage::{AuthoredDigest, Precondition};
use domain::revision::RevisionOrigin;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A clock that reads one instant per call, so each attempt gets its own `created_at`.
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

/// A skill "Review" whose content is `# Review\n`, created at the first tick.
fn review(
    root: &Path,
    service: &ResourceAuthoring<SequenceIds, Ticks>,
) -> Result<Resource, AuthoringError> {
    service.create_resource(root, skill_input("Review", "# Review\n"))
}

fn change(resource: &Resource, content: &str) -> UpdateResourceInput {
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

const TIMES: [&str; 6] = [
    "2026-08-08T12:00:00.000Z",
    "2026-08-08T12:01:00.000Z",
    "2026-08-08T12:02:00.000Z",
    "2026-08-08T12:03:00.000Z",
    "2026-08-08T12:04:00.000Z",
    "2026-08-08T12:05:00.000Z",
];

#[test]
fn an_attempt_is_a_revision_on_the_head_that_leaves_the_head_and_bundle_alone() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1"], &TIMES);
    let created = review(root.path(), &service)?;
    let head = head_revision_id(root.path(), &created.id)?;

    let attempt = service.save_attempt(
        root.path(),
        change(&created, "# Review\n\nTry harder.\n"),
        &authored(&created),
        "agent:claude-code",
    )?;

    assert_eq!(attempt.parents.as_slice(), std::slice::from_ref(&head));
    assert!(attempt.is_unpublished());
    assert_eq!(
        attempt.origin(),
        Some(&RevisionOrigin::TriedByAgent {
            agent: "claude-code".to_owned()
        })
    );
    assert_eq!(head_revision_id(root.path(), &created.id)?, head);
    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(
        store.revision_origin(attempt.revision_id())?,
        Some(RevisionOrigin::TriedByAgent {
            agent: "claude-code".to_owned()
        })
    );
    let current = store.resource(&created.id)?.ok_or("the Resource")?;
    assert_eq!(current.entrypoint_content, "# Review\n");
    let canonical = crate::load_resource_files(root.path(), &current)?;
    assert_eq!(canonical.files()[0].content, b"# Review\n");
    // History is the published versions unless the attempts are asked for.
    let history = store.resource_revisions(&created.id, 10)?;
    assert_eq!(
        history
            .iter()
            .map(|revision| revision.revision_id().clone())
            .collect::<Vec<_>>(),
        std::slice::from_ref(&head)
    );
    let with_attempts = store.resource_revisions_including_unpublished(&created.id, 10)?;
    assert_eq!(
        with_attempts
            .iter()
            .map(|revision| (revision.revision_id().clone(), revision.is_unpublished()))
            .collect::<Vec<_>>(),
        [(attempt.revision_id().clone(), true), (head, false)]
    );
    let files = store.revision_files(&resource_id(&created)?, attempt.revision_id())?;
    assert_eq!(
        files.files[0].content,
        engine::read_models::RevisionFileContent::Text("# Review\n\nTry harder.\n".to_owned())
    );
    Ok(())
}

#[test]
fn an_attempt_with_a_stale_etag_is_a_conflict() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2"], &TIMES);
    let created = review(root.path(), &service)?;
    service.update_resource(
        root.path(),
        change(&created, "# Review\n\nEdited.\n"),
        &authored(&created),
    )?;
    let result = service.save_attempt(
        root.path(),
        change(&created, "# Review\n\nTry.\n"),
        &authored(&created),
        "agent:claude-code",
    );
    assert!(
        matches!(result, Err(AuthoringError::Conflict(_))),
        "{result:?}"
    );
    let store = LibraryStore::open(root.path())?;
    assert_eq!(
        count_unpublished(&store)?,
        0,
        "a refused attempt records nothing"
    );
    Ok(())
}

fn count_unpublished(store: &LibraryStore) -> Result<i64, Box<dyn std::error::Error>> {
    Ok(store.unpublished_revision_count()?)
}

#[test]
fn publishing_fast_forwards_the_head_and_reads_as_the_agents_change() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2"], &TIMES);
    let created = review(root.path(), &service)?;
    let head = head_revision_id(root.path(), &created.id)?;
    let attempt = service.save_attempt(
        root.path(),
        change(&created, "# Review\n\nTry harder.\n"),
        &authored(&created),
        "agent:claude-code",
    )?;

    let published = service.publish_attempt(
        root.path(),
        &resource_id(&created)?,
        attempt.revision_id(),
        &authored(&created),
    )?;

    assert_eq!(published.entrypoint_content, "# Review\n\nTry harder.\n");
    assert_eq!(
        head_revision_id(root.path(), &created.id)?,
        *attempt.revision_id(),
        "the head is the attempt itself, not a copy"
    );
    let mut store = LibraryStore::open(root.path())?;
    let current = store.resource(&created.id)?.ok_or("the Resource")?;
    let canonical = crate::load_resource_files(root.path(), &current)?;
    assert_eq!(canonical.files()[0].content, b"# Review\n\nTry harder.\n");
    let history = store.resource_revisions_including_unpublished(&created.id, 10)?;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].revision_id(), attempt.revision_id());
    assert!(!history[0].is_unpublished());
    assert_eq!(
        history[0].origin(),
        Some(&RevisionOrigin::ChangedByAgent {
            agent: "claude-code".to_owned()
        })
    );
    assert_eq!(history[1].revision_id(), &head);
    assert_eq!(count_unpublished(&store)?, 0);
    // The head's origin, read on its own, is what history shows for it.
    assert_eq!(
        store.revision_origin(attempt.revision_id())?,
        Some(RevisionOrigin::ChangedByAgent {
            agent: "claude-code".to_owned()
        })
    );
    assert_eq!(
        store.revision_origin(&head)?,
        Some(RevisionOrigin::EditedInKitling)
    );

    // Publishing it again (a retried call) changes nothing.
    let again = service.publish_attempt(
        root.path(),
        &resource_id(&created)?,
        attempt.revision_id(),
        &authored(&created),
    )?;
    assert_eq!(again.entrypoint_content, "# Review\n\nTry harder.\n");
    assert_eq!(
        LibraryStore::open(root.path())?
            .resource_revisions(&created.id, 10)?
            .len(),
        2
    );
    Ok(())
}

#[test]
fn publishing_after_the_head_moved_is_a_conflict_and_changes_nothing() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2", "tx-3"], &TIMES);
    let created = review(root.path(), &service)?;
    let attempt = service.save_attempt(
        root.path(),
        change(&created, "# Review\n\nTry.\n"),
        &authored(&created),
        "agent:claude-code",
    )?;
    let edited = service.update_resource(
        root.path(),
        change(&created, "# Review\n\nThe user's edit.\n"),
        &authored(&created),
    )?;
    let head = head_revision_id(root.path(), &created.id)?;

    // Even with the current etag, the attempt is not on the current head.
    let result = service.publish_attempt(
        root.path(),
        &resource_id(&created)?,
        attempt.revision_id(),
        &authored(&edited),
    );
    assert!(
        matches!(result, Err(AuthoringError::Conflict(_))),
        "{result:?}"
    );
    // A stale etag is a conflict too.
    let stale = service.publish_attempt(
        root.path(),
        &resource_id(&created)?,
        attempt.revision_id(),
        &authored(&created),
    );
    assert!(
        matches!(stale, Err(AuthoringError::Conflict(_))),
        "{stale:?}"
    );
    assert_eq!(head_revision_id(root.path(), &created.id)?, head);
    let store = LibraryStore::open(root.path())?;
    assert_eq!(
        store
            .resource(&created.id)?
            .ok_or("the Resource")?
            .entrypoint_content,
        "# Review\n\nThe user's edit.\n"
    );
    assert_eq!(
        count_unpublished(&store)?,
        1,
        "the attempt stays unpublished"
    );
    Ok(())
}

#[test]
fn publishing_deletes_the_same_agents_sibling_attempts_and_their_files() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2"], &TIMES);
    let created = review(root.path(), &service)?;
    let first = service.save_attempt(
        root.path(),
        change(&created, "# Review\n\nOne.\n"),
        &authored(&created),
        "agent:claude-code",
    )?;
    let second = service.save_attempt(
        root.path(),
        change(&created, "# Review\n\nTwo.\n"),
        &authored(&created),
        "agent:claude-code",
    )?;
    let other_agents = service.save_attempt(
        root.path(),
        change(&created, "# Review\n\nCodex.\n"),
        &authored(&created),
        "agent:codex",
    )?;
    let id = resource_id(&created)?;
    let second_files = LibraryStore::open(root.path())?
        .revision_files_root(&created.id, second.revision_id().as_str())?;
    assert!(second_files.exists());

    service.publish_attempt(root.path(), &id, first.revision_id(), &authored(&created))?;

    let store = LibraryStore::open(root.path())?;
    assert_eq!(store.revision_owner(second.revision_id())?, None);
    assert!(
        !second_files.exists(),
        "the discarded attempt's files go with it"
    );
    assert_eq!(
        store.revision_owner(other_agents.revision_id())?,
        Some(id),
        "another agent's attempt is not this one's to discard"
    );
    assert_eq!(count_unpublished(&store)?, 1);
    Ok(())
}

#[test]
fn a_published_revision_is_not_an_attempt_to_publish() -> TestResult {
    let root = tempdir()?;
    let service = ticking(&["resource-1", "tx-1", "tx-2"], &TIMES);
    let created = review(root.path(), &service)?;
    let first = head_revision_id(root.path(), &created.id)?;
    let edited = service.update_resource(
        root.path(),
        change(&created, "# Review\n\nEdited.\n"),
        &authored(&created),
    )?;
    let result = service.publish_attempt(
        root.path(),
        &resource_id(&created)?,
        &first,
        &authored(&edited),
    );
    assert!(
        matches!(result, Err(AuthoringError::Conflict(_))),
        "{result:?}"
    );
    Ok(())
}
