use super::*;

fn id(name: &str) -> ResourceId {
    crate::test_id(name)
}

fn ids(names: &[&str]) -> BTreeSet<ResourceId> {
    names.iter().map(|name| id(name)).collect()
}

fn request(changes: &mut PendingChanges, names: &[&str], expected: Expected) -> ResourceMutationId {
    changes
        .request(ids(names), expected, 1)
        .unwrap_or_else(|error| panic!("expected admission, got {error:?}"))
}

fn submitted(
    changes: &mut PendingChanges,
    names: &[&str],
    expected: Expected,
) -> ResourceMutationId {
    let change = request(changes, names, expected);
    assert_eq!(changes.submitted(change), Ok(()));
    change
}

fn state(changes: &PendingChanges, change: ResourceMutationId) -> Option<ChangeState> {
    changes.get(change).map(PendingChange::state)
}

/// Every move the state machine draws, each from the state it starts at.
#[test]
fn every_drawn_move_is_allowed() {
    let mut changes = PendingChanges::new(8);

    let settled = request(&mut changes, &["a"], Expected::Deleted);
    assert_eq!(state(&changes, settled), Some(ChangeState::Requested));
    assert_eq!(changes.submitted(settled), Ok(()));
    assert_eq!(state(&changes, settled), Some(ChangeState::Submitted));
    assert_eq!(changes.committed(settled, 4, &ids(&["a"])), Ok(None));
    assert_eq!(
        state(&changes, settled),
        Some(ChangeState::Committed { commit: Commits(1) })
    );
    assert_eq!(changes.settle(|_| true), vec![settled]);
    assert_eq!(state(&changes, settled), None);

    let partly = submitted(&mut changes, &["b", "c"], Expected::Deleted);
    assert_eq!(changes.committed(partly, 5, &ids(&["b"])), Ok(None));
    assert_eq!(
        state(&changes, partly),
        Some(ChangeState::PartlyApplied { commit: Commits(2) })
    );
    assert_eq!(
        changes.get(partly).map(PendingChange::resources),
        Some(&ids(&["b"]))
    );
    assert_eq!(changes.settle(|_| true), vec![partly]);

    let refused = request(&mut changes, &["d"], Expected::Off(true));
    assert_eq!(changes.failed(refused), Ok(ChangeEnd::Failed));
    let write_failed = submitted(&mut changes, &["d"], Expected::Off(true));
    assert_eq!(changes.failed(write_failed), Ok(ChangeEnd::Failed));
    let nothing_done = submitted(&mut changes, &["d"], Expected::Off(true));
    assert_eq!(
        changes.committed(nothing_done, 6, &BTreeSet::new()),
        Ok(Some(ChangeEnd::Failed))
    );
    assert_eq!(changes.pending_count(), 0);
    assert!(!changes.is_busy(&id("d")));
}

/// A move the state machine doesn't draw is an error, and leaves the change where it was.
#[test]
fn a_move_not_drawn_is_an_error() {
    let mut changes = PendingChanges::new(8);
    let change = request(&mut changes, &["a"], Expected::Deleted);
    assert_eq!(
        changes.committed(change, 2, &ids(&["a"])),
        Err(PendingChangeError::Disallowed {
            from: "requested",
            to: "committed"
        })
    );
    assert_eq!(changes.submitted(change), Ok(()));
    assert_eq!(
        changes.submitted(change),
        Err(PendingChangeError::Disallowed {
            from: "submitted",
            to: "submitted"
        })
    );
    assert_eq!(
        changes.committed(change, 0, &ids(&["a"])),
        Err(PendingChangeError::GenerationWentBack)
    );
    assert_eq!(changes.committed(change, 2, &ids(&["a"])), Ok(None));
    assert_eq!(
        changes.failed(change),
        Err(PendingChangeError::Disallowed {
            from: "committed",
            to: "failed"
        })
    );
    assert_eq!(
        changes.committed(change, 3, &ids(&["a"])),
        Err(PendingChangeError::Disallowed {
            from: "committed",
            to: "committed"
        })
    );
    assert_eq!(
        state(&changes, change),
        Some(ChangeState::Committed { commit: Commits(1) })
    );
    assert_eq!(changes.settle(|_| false), Vec::new(), "nothing caught up");
    assert_eq!(changes.settle(|_| true), vec![change]);
    assert_eq!(changes.failed(change), Err(PendingChangeError::Unknown));
    assert_eq!(changes.submitted(change), Err(PendingChangeError::Unknown));
}

/// The Library closing in the window ends a change at every state it can be in: none is left
/// hanging, and nothing stays busy.
#[test]
fn a_library_switch_abandons_a_change_at_every_state() {
    let mut changes = PendingChanges::new(8);
    let requested = request(&mut changes, &["a"], Expected::Deleted);
    let submitted = submitted(&mut changes, &["b"], Expected::Off(true));
    let committed = self::submitted(&mut changes, &["c"], Expected::Kept(true));
    assert_eq!(changes.committed(committed, 3, &ids(&["c"])), Ok(None));
    let partly = self::submitted(&mut changes, &["d", "e"], Expected::Deleted);
    assert_eq!(changes.committed(partly, 3, &ids(&["d"])), Ok(None));

    let mut abandoned = changes.abandon_all();
    abandoned.sort_by_key(|change| change.get());
    let mut expected = vec![requested, submitted, committed, partly];
    expected.sort_by_key(|change| change.get());
    assert_eq!(abandoned, expected);
    assert_eq!(changes.pending_count(), 0);
    for name in ["a", "b", "c", "d", "e"] {
        assert!(!changes.is_busy(&id(name)), "{name} stayed busy");
        assert!(!changes.snapshot().is_busy(&id(name)));
    }
    // A late answer for an abandoned change matches nothing.
    assert_eq!(
        changes.committed(submitted, 4, &ids(&["b"])),
        Err(PendingChangeError::Unknown)
    );
    assert_eq!(changes.failed(requested), Err(PendingChangeError::Unknown));
}

/// One action's Resources are admitted as one change, all or nothing: a set that overlaps a
/// change in flight is refused whole and makes none of the others busy.
#[test]
fn a_set_of_resources_is_admitted_all_or_nothing() {
    let mut changes = PendingChanges::new(4);
    let edit = submitted(&mut changes, &["b"], Expected::Written);
    assert_eq!(
        changes.request(ids(&["a", "b", "c"]), Expected::Off(true), 1),
        Err(PendingChangeError::ResourceBusy)
    );
    assert!(!changes.is_busy(&id("a")));
    assert!(!changes.is_busy(&id("c")));
    assert_eq!(changes.pending_count(), 1);

    assert_eq!(changes.committed(edit, 2, &ids(&["b"])), Ok(None));
    assert_eq!(
        changes.request(ids(&["b"]), Expected::Off(true), 2),
        Err(PendingChangeError::ResourceBusy),
        "a committed change keeps its Resources until it settles"
    );
    assert_eq!(changes.settle(|_| true), vec![edit]);
    let action = request(&mut changes, &["a", "b", "c"], Expected::Off(true));
    assert_eq!(
        changes.pending_count(),
        1,
        "one change for the whole action"
    );
    for name in ["a", "b", "c"] {
        assert!(changes.is_busy(&id(name)));
        assert!(changes.is_writing(&id(name)));
    }
    assert_eq!(changes.failed(action), Ok(ChangeEnd::Failed));
    assert!(changes.busy.is_empty());
}

/// A save queued behind a save of the same Resource is submitted once the first commits: it
/// takes the Resource over, and the first ends. A write still being written, or another kind of
/// change, still holds the Resource.
#[test]
fn a_write_follows_a_committed_write_of_the_same_resource() {
    let mut changes = PendingChanges::new(4);
    let first = submitted(&mut changes, &["a"], Expected::Written);
    assert_eq!(
        changes.request(ids(&["a"]), Expected::Written, 1),
        Err(PendingChangeError::ResourceBusy),
        "a write still being written holds its Resource"
    );
    assert_eq!(changes.committed(first, 2, &ids(&["a"])), Ok(None));
    assert_eq!(
        changes.request(ids(&["a"]), Expected::Off(true), 2),
        Err(PendingChangeError::ResourceBusy),
        "only a write follows a committed write"
    );
    let next = request(&mut changes, &["a"], Expected::Written);
    assert_eq!(state(&changes, first), None, "the first write ended");
    assert_eq!(changes.pending_count(), 1);
    assert!(changes.is_writing(&id("a")));
    assert_eq!(changes.failed(next), Ok(ChangeEnd::Failed));
    assert!(changes.busy.is_empty());
}

#[test]
fn independent_resources_and_creates_can_be_pending_together() {
    let mut changes = PendingChanges::new(4);
    request(&mut changes, &["a"], Expected::Deleted);
    request(&mut changes, &["b"], Expected::Off(true));
    let create = request(&mut changes, &[], Expected::Written);
    assert_eq!(changes.pending_count(), 3);
    assert_eq!(changes.submitted(create), Ok(()));
    assert_eq!(changes.committed(create, 2, &BTreeSet::new()), Ok(None));
}

#[test]
fn ending_a_change_frees_a_place_for_the_next_admission() {
    let mut changes = PendingChanges::new(2);
    let first = request(&mut changes, &["first"], Expected::Deleted);
    request(&mut changes, &["pending"], Expected::Deleted);
    assert_eq!(
        changes.request(BTreeSet::new(), Expected::Written, 1),
        Err(PendingChangeError::TooManyPending)
    );
    assert_eq!(changes.failed(first), Ok(ChangeEnd::Failed));
    request(&mut changes, &["replacement"], Expected::Deleted);
}

/// Identities are never reused, even by another Library's changes, so a late answer can only
/// match its own change.
#[test]
fn change_identities_are_never_reused() {
    let mut first = PendingChanges::new(4);
    let mut second = PendingChanges::new(4);
    let a = request(&mut first, &["a"], Expected::Deleted);
    let b = request(&mut second, &["a"], Expected::Deleted);
    assert_ne!(a, b);
    assert_eq!(second.submitted(a), Err(PendingChangeError::Unknown));
}

/// The overlay: shown on everything until the change settles, committed or not; once settled,
/// a deletion still shows everywhere, and any other result only on data read before its commit.
#[test]
fn the_overlay_shows_each_change_until_its_reads_caught_up() {
    let mut changes = PendingChanges::new(4);
    let before = changes.snapshot().commits();
    let change = submitted(&mut changes, &["a"], Expected::Off(true));
    let shown = |changes: &PendingChanges, read_at| changes.snapshot().expected(&id("a"), read_at);
    assert_eq!(shown(&changes, Some(before)), Some(Expected::Off(true)));
    assert_eq!(shown(&changes, None), Some(Expected::Off(true)));

    assert_eq!(changes.committed(change, 5, &ids(&["a"])), Ok(None));
    let after = changes.snapshot().commits();
    assert!(after > before, "a commit moves the count on");
    for read_at in [Some(before), Some(after), None] {
        assert_eq!(
            shown(&changes, read_at),
            Some(Expected::Off(true)),
            "a committed change shows until its reads caught up ({read_at:?})"
        );
    }
    assert!(changes.snapshot().is_busy(&id("a")));

    let revision = changes.snapshot().revision();
    assert_eq!(changes.settle(|_| true), vec![change]);
    assert!(changes.snapshot().revision() > revision);
    assert!(!changes.snapshot().is_busy(&id("a")));
    assert_eq!(
        shown(&changes, Some(before)),
        Some(Expected::Off(true)),
        "data read before the commit still shows it"
    );
    assert_eq!(shown(&changes, Some(after)), None);
    assert_eq!(shown(&changes, None), None, "undated data was read again");

    // A new change of the same Resource replaces what the settled one left.
    let back_on = request(&mut changes, &["a"], Expected::Off(false));
    assert_eq!(shown(&changes, Some(before)), Some(Expected::Off(false)));
    assert_eq!(changes.failed(back_on), Ok(ChangeEnd::Failed));
    assert_eq!(
        shown(&changes, Some(before)),
        None,
        "a failed change shows the Library as it is"
    );
}

/// A settled deletion stays hidden on every view, dated or not: a deleted Resource never
/// comes back, so no data, however old, shows it for a frame.
#[test]
fn a_settled_deletion_shows_everywhere() {
    let mut changes = PendingChanges::new(4);
    let change = submitted(&mut changes, &["a"], Expected::Deleted);
    assert_eq!(changes.committed(change, 1, &ids(&["a"])), Ok(None));
    let after = changes.snapshot().commits();
    assert_eq!(changes.settle(|_| true), vec![change]);
    let snapshot = changes.snapshot();
    assert!(snapshot.deleted(&id("a"), None));
    assert!(snapshot.deleted(&id("a"), Some(after)));
    assert!(!snapshot.is_busy(&id("a")));
}

/// A run that stopped part-way keeps what went and shows the rest as they are at once.
#[test]
fn a_partly_applied_change_releases_what_did_not_go() {
    let mut changes = PendingChanges::new(4);
    let run = submitted(&mut changes, &["a", "b", "c"], Expected::Deleted);
    assert_eq!(changes.committed(run, 3, &ids(&["a", "b"])), Ok(None));
    let snapshot = changes.snapshot();
    assert!(snapshot.deleted(&id("a"), None));
    assert!(snapshot.deleted(&id("b"), None));
    assert!(!snapshot.deleted(&id("c"), None));
    assert!(!changes.is_busy(&id("c")));
    assert!(changes.is_busy(&id("a")));
    assert!(
        !changes.is_writing(&id("a")),
        "committed: its reads may run"
    );
}

#[test]
fn own_writes_are_recent_only_within_the_echo_window() {
    let mut changes = PendingChanges::new(4);
    let (own, foreign) = (id("own"), id("foreign"));
    let written = Instant::now();
    changes.record_own_writes([&own], written);

    assert!(changes.wrote_all_recently(std::slice::from_ref(&own), written));
    assert!(!changes.wrote_all_recently(&[own.clone(), foreign], written));
    assert!(!changes.wrote_all_recently(&[], written));
    let later = written + OWN_WRITE_ECHO_WINDOW + Duration::from_millis(1);
    assert!(!changes.wrote_all_recently(std::slice::from_ref(&own), later));
    assert!(changes.own_writes.is_empty(), "the stale entry was kept");
}
