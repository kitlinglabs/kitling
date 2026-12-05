use super::*;
use desktop_app::pending_changes::PendingChanges;
use engine::{
    ids::{Generation, LibraryId},
    queries::ResourcePageRequest,
    read_models::{ResourceListEntry, TagMember},
};
use std::collections::BTreeSet;

fn id(name: &str) -> ResourceId {
    desktop_app::test_id(name)
}

fn entry(name: &str, kind: domain::resource::ResourceKind) -> ResourceListEntry {
    ResourceListEntry {
        id: id(name),
        slug: desktop_app::test_id(name),
        name: name.to_owned(),
        description: String::new(),
        kind,
        file_count: 1,
        source_count: 0,
        tags: vec!["imported".to_owned()],
        available_harnesses: Vec::new(),
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: None,
        insights: engine::insights::activity::ResourceInsightSummary::empty(
            engine::insights::activity::ActivityWindow::default(),
        ),
        head: None,
        off: false,
        origin_summary: None,
        edited_in: None,
    }
}

/// A page of Skills `names`, read at the first generation.
fn page(names: &[&str]) -> ResourcePage {
    let request = ResourcePageRequest::new(0, 10, "", None);
    let mut page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
    page.entries = names
        .iter()
        .map(|name| entry(name, domain::resource::ResourceKind::Skill))
        .collect();
    page.total_count = names.len();
    page.kind_counts = [names.len(), 0, 0, 0];
    page
}

/// The pending changes after one change of `names` to `expected` was submitted.
fn pending(
    names: &[&str],
    expected: Expected,
) -> (PendingChanges, runtime::scheduling::ResourceMutationId) {
    let mut changes = PendingChanges::new(8);
    let change = changes
        .request(names.iter().map(|name| id(name)), expected, 0)
        .unwrap_or_else(|error| panic!("admission: {error}"));
    changes
        .submitted(change)
        .unwrap_or_else(|error| panic!("submission: {error}"));
    (changes, change)
}

/// The click hides the rows a Delete takes, with the counts, before anything is written.
#[test]
fn the_list_hides_a_deletion_from_the_click() {
    let (changes, _) = pending(&["a"], Expected::Deleted);
    let page = page(&["a", "b"]);
    let projected = project_page(Cow::Borrowed(&page), &changes.snapshot());
    assert_eq!(projected.entries.len(), 1);
    assert_eq!(projected.entries[0].id, id("b"));
    assert_eq!(projected.total_count, 1);
    assert_eq!(projected.kind_counts, [1, 0, 0, 0]);
}

/// A Turn off marks its rows Off at once; only that field changes.
#[test]
fn the_list_marks_a_turn_off_from_the_click() {
    let (changes, _) = pending(&["a"], Expected::Off(true));
    let page = page(&["a", "b"]);
    let projected = project_page(Cow::Borrowed(&page), &changes.snapshot());
    assert!(projected.entries[0].off);
    assert!(!projected.entries[1].off);
    assert_eq!(projected.entries[0].name, "a");
    assert_eq!(projected.total_count, 2);
}

/// A failed write shows the Library as published again: the rows come back as they were.
#[test]
fn a_failed_change_restores_its_rows() {
    let (mut changes, change) = pending(&["a"], Expected::Deleted);
    assert!(changes.failed(change).is_ok());
    let page = page(&["a", "b"]);
    assert!(matches!(
        project_page(Cow::Borrowed(&page), &changes.snapshot()),
        Cow::Borrowed(_)
    ));
}

/// A Delete run that stopped part-way keeps what went hidden and shows the rest again.
#[test]
fn a_partly_applied_run_shows_what_stayed() {
    let (mut changes, change) = pending(&["a", "b", "c"], Expected::Deleted);
    let done = [id("a"), id("b")].into_iter().collect::<BTreeSet<_>>();
    assert_eq!(changes.committed(change, 1, &done), Ok(None));
    let page = page(&["a", "b", "c", "d"]);
    let projected = project_page(Cow::Borrowed(&page), &changes.snapshot());
    let shown = projected
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(shown, ["c", "d"]);
}

/// A settled deletion keeps the row hidden on any page, so a row never comes back for a frame
/// between the commit and the page read after it, the Library's generation being the same on
/// both sides of a commit.
#[test]
fn a_settled_deletion_stays_hidden_on_any_page() {
    let (mut changes, change) = pending(&["a"], Expected::Deleted);
    assert_eq!(changes.committed(change, 1, &[id("a")].into()), Ok(None));
    assert_eq!(changes.settle(|_| true), vec![change]);
    let page = page(&["a", "b"]);
    let projected = project_page(Cow::Borrowed(&page), &changes.snapshot());
    assert_eq!(projected.entries.len(), 1);
}

#[test]
fn nothing_pending_shares_the_published_page() {
    let changes = PendingChanges::new(8);
    let page = page(&["a"]);
    assert!(matches!(
        project_page(Cow::Borrowed(&page), &changes.snapshot()),
        Cow::Borrowed(_)
    ));
}

/// Usage: a Delete takes its rows from every list; a Keep takes its rows out of the
/// suggestions and its listed row says it is kept.
#[test]
fn usage_hides_a_deletion_and_drops_kept_rows_from_the_suggestions() {
    use crate::routes::usage::usage_presenters::tests::overview_with_candidates;
    let overview = overview_with_candidates();
    let never = overview.candidates[0].resource_id.clone();
    let last = overview.candidates[1].resource_id.clone();
    let mut changes = PendingChanges::new(8);
    for (resource, expected) in [(&never, Expected::Deleted), (&last, Expected::Kept(true))] {
        let change = changes
            .request([resource.clone()], expected, 0)
            .unwrap_or_else(|error| panic!("admission: {error}"));
        assert_eq!(changes.submitted(change), Ok(()));
    }

    let projected = project_usage(&overview, None, &changes.snapshot());

    assert!(
        projected
            .candidates
            .iter()
            .all(|row| row.resource_id != never && row.resource_id != last)
    );
    assert_eq!(projected.candidate_count, overview.candidate_count - 2);
    assert!(projected.listed.iter().all(|row| row.resource_id != never));
    let kept = projected
        .listed
        .iter()
        .find(|row| row.resource_id == last)
        .map(|row| row.verdict.clone());
    assert_eq!(kept, Some(UsageVerdict::HeldBack(HeldBack::Kept)));
}

/// The details of a Resource being turned off say Off from the click.
#[test]
fn the_details_say_off_from_the_click() {
    let detail = Arc::new(desktop_app::resource_test_support::test_resource_detail(
        "resource:one",
        "revision:one",
        "# One",
    ));
    let (changes, _) = pending(&["resource:one"], Expected::Off(true));
    assert!(project_detail(&detail, &changes.snapshot()).off);
    assert!(!detail.off, "the published detail is never changed");
    let (changes, _) = pending(&["resource:two"], Expected::Off(true));
    assert!(Arc::ptr_eq(
        &project_detail(&detail, &changes.snapshot()),
        &detail
    ));
}

/// Settings › Sources: a member being deleted leaves its source's count; a source whose last
/// member is being deleted goes with it.
#[test]
fn sources_lose_their_members_being_deleted() {
    let mut source = crate::routes::library::sources_state::tests::status(None);
    let mut second = source.members[0].clone();
    second.resource_id = id("second");
    source.members.push(second);
    let member = source.members[0].resource_id.clone();
    let sources = vec![source];

    let (changes, _) = pending(&[member.as_str()], Expected::Deleted);
    let projected = project_sources(&sources, &changes.snapshot());
    assert_eq!(projected[0].members.len(), 1);
    assert_eq!(projected[0].members[0].resource_id, id("second"));

    let (changes, _) = pending(&[member.as_str(), "second"], Expected::Deleted);
    assert!(project_sources(&sources, &changes.snapshot()).is_empty());
}

/// The sidebar's tag counts lose a Resource being deleted (a tag left with none goes), and a
/// Tag page's members show a Turn off at once.
#[test]
fn tag_counts_lose_deletions_and_members_show_a_turn_off() {
    let member = |name: &str| TagMember {
        resource_id: id(name),
        name: name.to_owned(),
        kind: domain::resource::ResourceKind::Skill,
        off: false,
    };
    let tags = vec![
        TagSummary {
            name: "imported".to_owned(),
            resource_count: 3,
            switchable: vec![member("a"), member("b")],
            idle_tokens: None,
        },
        TagSummary {
            name: "solo".to_owned(),
            resource_count: 1,
            switchable: vec![member("c")],
            idle_tokens: None,
        },
    ];
    // An Instruction carries `imported` too: the list names its tags.
    let mut page = page(&[]);
    page.entries = vec![entry(
        "instruction",
        domain::resource::ResourceKind::Instruction,
    )];

    let (changes, _) = pending(&["a", "c", "instruction"], Expected::Deleted);
    let projected = project_tags(&tags, Some(&page), &changes.snapshot());
    assert_eq!(projected.len(), 1, "a tag left with none goes");
    assert_eq!(projected[0].resource_count, 1);
    assert_eq!(projected[0].switchable, vec![member("b")]);

    let (changes, _) = pending(&["a", "b"], Expected::Off(true));
    let projected = project_tags(&tags, None, &changes.snapshot());
    assert!(projected[0].switchable.iter().all(|member| member.off));
    assert_eq!(projected[0].resource_count, 3);
}
