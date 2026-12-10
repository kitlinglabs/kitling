use super::ManySelection;
use domain::identifiers::ResourceId;

fn id(name: &str) -> ResourceId {
    ResourceId::try_new(name).unwrap_or_else(|error| panic!("invalid id {name}: {error}"))
}

fn ids(names: &[&str]) -> Vec<ResourceId> {
    names.iter().map(|name| id(name)).collect()
}

fn selected(selection: &ManySelection) -> Vec<ResourceId> {
    selection.ids().cloned().collect()
}

#[test]
fn toggling_adds_and_removes_and_moves_the_anchor() {
    let mut selection = ManySelection::new(Vec::new(), None);
    selection.toggle(&id("b"));
    selection.toggle(&id("d"));
    assert_eq!(selected(&selection), ids(&["b", "d"]));
    selection.toggle(&id("b"));
    assert_eq!(selected(&selection), ids(&["d"]));
    assert_eq!(selection.anchor(), Some(&id("b")));
    assert_eq!(selection.cursor(), Some(&id("b")));
}

/// Shift extends from the anchor over the rows between, in either direction, and a new range
/// replaces the last one rather than adding to it.
#[test]
fn a_range_runs_from_the_anchor_and_replaces_the_last_range() {
    let shown = ids(&["a", "b", "c", "d", "e"]);
    let mut selection = ManySelection::new(Vec::new(), None);
    selection.toggle(&id("a"));
    selection.toggle(&id("c"));
    selection.extend_to(&id("e"), &shown);
    assert_eq!(selected(&selection), ids(&["a", "c", "d", "e"]));
    selection.extend_to(&id("b"), &shown);
    assert_eq!(selected(&selection), ids(&["a", "c", "b"]));
    assert_eq!(selection.anchor(), Some(&id("c")));
    assert_eq!(selection.cursor(), Some(&id("b")));
}

#[test]
fn shift_arrows_grow_and_shrink_the_range() {
    let shown = ids(&["a", "b", "c", "d"]);
    let mut selection = ManySelection::new(Vec::new(), None);
    selection.toggle(&id("b"));
    selection.extend_to(&id("c"), &shown);
    selection.extend_to(&id("d"), &shown);
    assert_eq!(selected(&selection), ids(&["b", "c", "d"]));
    selection.extend_to(&id("c"), &shown);
    assert_eq!(selected(&selection), ids(&["b", "c"]));
    selection.move_to(id("a"));
    assert_eq!(selection.cursor(), Some(&id("a")));
    assert_eq!(selected(&selection), ids(&["b", "c"]));
    // With no anchor, the keyboard's row becomes one.
    let mut fresh = ManySelection::new(Vec::new(), None);
    fresh.move_to(id("b"));
    fresh.set_anchor_at_cursor();
    fresh.extend_to(&id("d"), &shown);
    assert_eq!(selected(&fresh), ids(&["b", "c", "d"]));
}

#[test]
fn select_all_takes_every_shown_row_and_keeps_hidden_ones() {
    let mut selection = ManySelection::new(ids(&["z"]), Some(id("z")));
    let filtered = ids(&["b", "d"]);
    assert!(!selection.all_selected(&filtered));
    selection.select_all(&filtered);
    assert_eq!(selected(&selection), ids(&["z", "b", "d"]));
    assert!(selection.all_selected(&filtered));
}

#[test]
fn the_anchor_survives_filtering() {
    let mut selection = ManySelection::new(Vec::new(), None);
    selection.toggle(&id("c"));
    let filtered = ids(&["a", "c", "e"]);
    selection.extend_to(&id("e"), &filtered);
    assert_eq!(selection.anchor(), Some(&id("c")));
    assert_eq!(selected(&selection), ids(&["c", "e"]));

    let hidden = ids(&["a", "b"]);
    selection.extend_to(&id("b"), &hidden);
    assert_eq!(selection.anchor(), Some(&id("b")));
    assert_eq!(selected(&selection), ids(&["c", "e", "b"]));
}

#[test]
fn retain_prunes_removed_ids_and_reports_when_empty() {
    let mut selection = ManySelection::new(ids(&["a", "b", "c"]), Some(id("b")));
    assert!(selection.retain(|candidate| *candidate != id("b")));
    assert_eq!(selected(&selection), ids(&["a", "c"]));
    assert_eq!(selection.anchor(), Some(&id("c")));
    assert_eq!(selection.cursor(), Some(&id("c")));
    assert!(!selection.retain(|_| false));
    assert!(selected(&selection).is_empty());
    assert_eq!(selection.anchor(), None);
    assert_eq!(selection.cursor(), None);
}
