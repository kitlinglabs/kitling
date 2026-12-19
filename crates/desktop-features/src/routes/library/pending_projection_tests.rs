use super::*;
use desktop_app::pending_changes::{ChangeEnd, PendingChanges};
use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
use engine::{
    queries::ResourcePageRequest,
    read_models::{ResourceListEntry, TagMember},
};
use std::collections::BTreeSet;

fn id(name: &str) -> ResourceId {
    desktop_app::test_id(name)
}

fn entry(name: &str, kind: domain::resource::ResourceKind) -> ResourceListEntry {
    ResourceListEntry {
        kind,
        tags: vec!["imported".to_owned()],
        ..test_list_entry(name)
    }
}

fn page(names: &[&str]) -> ResourcePage {
    let request = ResourcePageRequest::new(0, 10, "", None);
    let entries = names
        .iter()
        .map(|name| entry(name, domain::resource::ResourceKind::Skill))
        .collect();
    ResourcePage {
        total_count: names.len(),
        kind_counts: [names.len(), 0, 0, 0],
        ..test_resource_page(&request, entries)
    }
}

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

#[test]
fn only_on_page_removes_turned_off_row_and_increments_off_count() {
    let (changes, _) = pending(&["a"], Expected::Off(true));
    let request = ResourcePageRequest::new(0, 10, "", None)
        .with_off_filter(engine::queries::ResourceOffFilter::OnlyOn);
    let page = ResourcePage {
        total_count: 2,
        on_count: 2,
        off_count: 1,
        kind_counts: [2, 0, 0, 0],
        ..test_resource_page(
            &request,
            vec![
                entry("a", domain::resource::ResourceKind::Skill),
                entry("b", domain::resource::ResourceKind::Skill),
            ],
        )
    };
    let projected = project_page(Cow::Borrowed(&page), &changes.snapshot());
    assert_eq!(projected.entries.len(), 1);
    assert_eq!(projected.entries[0].id, id("b"));
    assert_eq!(projected.total_count, 1);
    assert_eq!(projected.kind_counts, [1, 0, 0, 0]);
    assert_eq!((projected.on_count, projected.off_count), (1, 2));
}

#[test]
fn only_off_page_removes_turned_on_row_and_decrements_off_count() {
    let (changes, _) = pending(&["a"], Expected::Off(false));
    let request = ResourcePageRequest::new(0, 10, "", None)
        .with_off_filter(engine::queries::ResourceOffFilter::OnlyOff);
    let mut a = entry("a", domain::resource::ResourceKind::Skill);
    a.off = true;
    let mut b = entry("b", domain::resource::ResourceKind::Skill);
    b.off = true;
    let page = ResourcePage {
        total_count: 2,
        on_count: 5,
        off_count: 2,
        kind_counts: [2, 0, 0, 0],
        ..test_resource_page(&request, vec![a, b])
    };
    let projected = project_page(Cow::Borrowed(&page), &changes.snapshot());
    assert_eq!(projected.entries.len(), 1);
    assert_eq!(projected.entries[0].id, id("b"));
    assert_eq!(projected.total_count, 1);
    assert_eq!(projected.kind_counts, [1, 0, 0, 0]);
    assert_eq!((projected.on_count, projected.off_count), (6, 1));
}

#[test]
fn mixed_page_flips_off_in_place_and_adjusts_off_count() {
    let (changes, _) = pending(&["a"], Expected::Off(true));
    let mut page = page(&["a", "b"]);
    page.on_count = 1;
    page.off_count = 1;
    let projected = project_page(Cow::Borrowed(&page), &changes.snapshot());
    assert_eq!(projected.entries.len(), 2);
    assert!(projected.entries[0].off);
    assert_eq!(projected.total_count, 2);
    assert_eq!((projected.on_count, projected.off_count), (0, 2));
}

#[test]
fn project_page_updates_tag_and_untagged_counts_when_rows_leave() {
    let mut changes = PendingChanges::new(8);
    let off_change = changes
        .request([id("a")], Expected::Off(true), 0)
        .unwrap_or_else(|error| panic!("admission: {error}"));
    changes
        .submitted(off_change)
        .unwrap_or_else(|error| panic!("submission: {error}"));
    let del_change = changes
        .request([id("c")], Expected::Deleted, 0)
        .unwrap_or_else(|error| panic!("admission: {error}"));
    changes
        .submitted(del_change)
        .unwrap_or_else(|error| panic!("submission: {error}"));
    let request = ResourcePageRequest::new(0, 10, "", None)
        .with_off_filter(engine::queries::ResourceOffFilter::OnlyOn);
    let mut a = entry("a", domain::resource::ResourceKind::Skill);
    a.tags = vec!["imported".into(), "security".into()];
    let mut b = entry("b", domain::resource::ResourceKind::Skill);
    b.tags = vec!["imported".into()];
    let mut c = entry("c", domain::resource::ResourceKind::Skill);
    c.tags.clear();
    let page = ResourcePage {
        total_count: 3,
        on_count: 3,
        kind_counts: [3, 0, 0, 0],
        tag_counts: vec![("imported".into(), 2), ("security".into(), 1)],
        untagged_count: 1,
        ..test_resource_page(&request, vec![a, b, c])
    };
    let projected = project_page(Cow::Borrowed(&page), &changes.snapshot());
    assert_eq!(projected.tag_counts, vec![("imported".into(), 1)]);
    assert_eq!(projected.untagged_count, 0);
}

#[test]
fn a_failed_change_restores_its_rows() {
    let (mut changes, change) = pending(&["a"], Expected::Deleted);
    assert_eq!(changes.failed(change), Ok(ChangeEnd::Failed));
    let page = page(&["a", "b"]);
    assert!(matches!(
        project_page(Cow::Borrowed(&page), &changes.snapshot()),
        Cow::Borrowed(_)
    ));
}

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

#[test]
fn usage_hides_a_deletion_and_a_turn_off_and_keeps_kept_rows_as_earning() {
    use crate::routes::usage::usage_presenters::tests::overview_with_candidates;
    let overview = overview_with_candidates();
    let never = overview.candidates[0].resource_id.clone();
    let last = overview.candidates[1].resource_id.clone();
    let copy = overview.candidates[2].resource_id.clone();
    let mut changes = PendingChanges::new(8);
    for (resource, expected) in [
        (&never, Expected::Deleted),
        (&last, Expected::Kept(true)),
        (&copy, Expected::Off(true)),
    ] {
        let change = changes
            .request([resource.clone()], expected, 0)
            .unwrap_or_else(|error| panic!("admission: {error}"));
        assert_eq!(changes.submitted(change), Ok(()));
    }

    let projected = project_usage(&overview, None, &changes.snapshot());

    assert!(projected.candidates.is_empty());
    assert_eq!(projected.candidate_count, overview.candidate_count - 3);
    assert!(
        projected
            .listed
            .iter()
            .all(|row| row.resource_id != never && row.resource_id != copy),
        "one deleted and one turned off load nothing"
    );
    let kept = projected
        .listed
        .iter()
        .find(|row| row.resource_id == last)
        .map(|row| row.verdict.clone());
    assert_eq!(kept, Some(UsageVerdict::HeldBack(HeldBack::Kept)));
    let mut recounted = engine::insights::usage_overview::ListedCounts::default();
    let mut published = engine::insights::usage_overview::ListedCounts::default();
    for row in &projected.listed {
        recounted.add(row);
    }
    for row in &overview.listed {
        published.add(row);
    }
    assert_eq!(
        published, overview.listed_counts,
        "the fixture counts what it lists"
    );
    assert_eq!(
        projected.listed_counts, recounted,
        "the counts follow the rows a pending change hides or keeps"
    );
}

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

#[test]
fn sources_lose_their_members_being_deleted() {
    let mut source = crate::routes::discover::sources::sources_state::tests::status(None);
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
