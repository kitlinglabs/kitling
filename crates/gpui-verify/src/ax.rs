//! Rules over the accessibility tree assistive technology actually reads.
//!
//! The snapshot ([`crate::frame::FrameNode`]) says what each observed element meant to expose;
//! the AccessKit tree GPUI built for the frame (`Window::last_a11y_tree`, with accessibility
//! forced on by [`activate`]) is what `VoiceOver` gets. They can disagree: a cached view that
//! dropped its nodes, focus reported on the window, a control with no Click action, a heading
//! with no name. The rules here check the tree, read through `accesskit_consumer` so names are
//! computed as the macOS adapter computes them.

use crate::query::native_name;
use crate::report::Failure;
use accesskit_consumer::{FilterResult, NodeRef as Node, Tree, common_filter};
use gpui::accesskit::{Action, Live, NodeId, Role, TreeUpdate};
use gpui::{GlobalElementId, Window};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

/// Roles whose control is operated by focusing it and typing.
const TEXT_ROLES: &[Role] = &[
    Role::TextInput,
    Role::MultilineTextInput,
    Role::SearchInput,
    Role::EmailInput,
    Role::PasswordInput,
    Role::NumberInput,
    Role::PhoneNumberInput,
    Role::UrlInput,
    Role::DateInput,
    Role::DateTimeInput,
    Role::TimeInput,
    Role::EditableComboBox,
];

/// Roles operated by focusing them and stepping (arrow keys, Increment and Decrement).
const STEPPED_ROLES: &[Role] = &[Role::Slider, Role::SpinButton];

/// Other roles a person operates, which assistive technology presses (Click).
const PRESSED_ROLES: &[Role] = &[
    Role::Button,
    Role::DefaultButton,
    Role::CheckBox,
    Role::ColorWell,
    Role::ComboBox,
    Role::DisclosureTriangle,
    Role::GridCell,
    Role::Link,
    Role::ListBoxOption,
    Role::MenuItem,
    Role::MenuItemCheckBox,
    Role::MenuItemRadio,
    Role::RadioButton,
    Role::Switch,
    Role::Tab,
    Role::TreeItem,
];

/// Table cells and headers: each is read as it is reached, so each needs words.
const CELL_ROLES: &[Role] = &[
    Role::Cell,
    Role::GridCell,
    Role::ColumnHeader,
    Role::RowHeader,
];

/// Roles assistive technology announces by name, so they must have one.
const NAMED_ROLES: &[Role] = &[
    Role::Heading,
    Role::Dialog,
    Role::AlertDialog,
    Role::Alert,
    Role::Status,
];

/// Characters drawn as decoration that a screen reader would read out ("check mark").
const DECORATION_GLYPHS: &[char] = &['✓', '⚑', '‖', '|'];

/// Turns accessibility on for `window`, as a connected screen reader does.
///
/// Every frame drawn from now on builds the tree these rules read. The platform's adapter
/// (macOS's `accesskit_macos`) is asked once too, as a screen reader's first question wakes it,
/// so it takes every later frame's tree and the native walk ([`crate::ax_native`]) reads that.
pub fn activate(window: &mut Window) {
    window.force_a11y_active_for_tests(true);
    let _ = window.native_a11y_snapshot();
}

/// The last tree `window` built, if accessibility was on when it was drawn.
#[must_use]
pub fn last_tree(window: &Window) -> Option<TreeUpdate> {
    window.last_a11y_tree().cloned()
}

/// Where each node of the last tree came from, keyed by node id.
///
/// Each entry is the element id that built the node and, in debug builds, its view and source
/// location. A failure about an unnamed node says this, since the node itself has nothing else
/// to tell it apart.
pub type Origins = HashMap<NodeId, String>;

/// Reads [`Origins`] from GPUI's debug dump of the last tree `window` built.
#[must_use]
pub fn origins(window: &Window) -> Origins {
    let Some(dump) = window.debug_a11y_tree_json() else {
        return Origins::new();
    };
    let Ok(dump) = serde_json::from_str::<serde_json::Value>(&dump) else {
        return Origins::new();
    };
    let Some(nodes) = dump.get("nodes").and_then(serde_json::Value::as_object) else {
        return Origins::new();
    };
    nodes
        .iter()
        .filter_map(|(id, node)| {
            let id = NodeId(id.parse().ok()?);
            let field = |key: &str| node.get(key).and_then(serde_json::Value::as_str);
            let element = field("element_id")?;
            let origin = match (field("view"), field("source_location")) {
                (Some(view), Some(source)) => format!("{element} in {view} at {source}"),
                (None, Some(source)) => format!("{element} at {source}"),
                (Some(view), None) => format!("{element} in {view}"),
                (None, None) => element.to_owned(),
            };
            Some((id, origin))
        })
        .collect()
}

/// One observed element (a gpui-base snapshot with a role), as the tree rules see it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Observed {
    /// The element's AccessKit node id, from its element path.
    pub node: NodeId,
    pub role: Role,
    /// Whether the element tracking focus is focused or contains focus.
    pub focused: bool,
    /// How deep the element is (its path's length): of two focused elements, the deeper one is
    /// where focus really is.
    pub depth: usize,
    /// How failures name it: `role "label"` or its element path.
    pub describe: String,
}

/// Reads every observed element with a role from `window`'s last drawn frame.
#[must_use]
pub fn observed(window: &Window) -> Vec<Observed> {
    gpui_base::test_support::snapshots(window)
        .iter()
        // A proxy (an input's frame) carries its editor's semantics; the editor is the node.
        .filter(|snapshot| !snapshot.is_semantic_proxy())
        .filter_map(|snapshot| {
            let role = snapshot.role()?;
            let path = snapshot.path();
            let describe = match snapshot.label() {
                Some(label) if !label.trim().is_empty() => {
                    format!("{} {label:?}", native_name(role))
                }
                _ => format!(
                    "{} {}",
                    native_name(role),
                    path.last().map_or_default(ToString::to_string)
                ),
            };
            Some(Observed {
                node: GlobalElementId::accesskit_node_id_of(path),
                role,
                focused: matches!(snapshot.try_focused(), Ok(Some(true))),
                depth: path.len(),
                describe,
            })
        })
        .collect()
}

/// The tree's nodes that assistive technology can reach: every node under the root, outside
/// any hidden subtree, with its parent.
struct Reachable<'a> {
    nodes: Vec<Node<'a>>,
    parents: HashMap<NodeId, NodeId>,
}

fn reachable(tree: &Tree) -> Reachable<'_> {
    let mut nodes = Vec::new();
    let mut parents = HashMap::new();
    let mut stack = vec![tree.state().root()];
    while let Some(node) = stack.pop() {
        if node.is_hidden() {
            continue;
        }
        let id = node.locate().0;
        // Reversed onto the stack, so nodes come out in document order.
        for child in node.children().rev() {
            parents.insert(child.locate().0, id);
            stack.push(child);
        }
        nodes.push(node);
    }
    Reachable { nodes, parents }
}

fn name(node: &Node<'_>) -> Option<String> {
    node.label()
        .map(|label| label.trim().to_owned())
        .filter(|label| !label.is_empty())
}

/// `role "name"`; an unnamed node by where it came from ([`Origins`]), else its id.
fn describe(node: &Node<'_>, origins: &Origins) -> String {
    let role = native_name(node.role());
    let id = node.locate().0;
    name(node).map_or_else(
        || {
            origins.get(&id).map_or_else(
                || format!("{role} (unnamed, node {})", id.0),
                |origin| format!("{role} (unnamed, {origin})"),
            )
        },
        |name| format!("{role} {name:?}"),
    )
}

fn supports(node: &Node<'_>, action: Action) -> bool {
    node.supports_action(action, &|node: &Node<'_>| -> FilterResult {
        common_filter(node)
    })
}

fn has_decoration(name: &str) -> bool {
    name.contains(DECORATION_GLYPHS) || name.starts_with("**") || name.starts_with('#')
}

fn rule(expectation: &str, actual: String) -> Failure {
    Failure {
        expectation: format!("rule: {expectation}"),
        actual,
    }
}

/// The rules every frame's accessibility tree meets.
///
/// - Every observed element with a role has a node in the tree (a cached view keeps its nodes).
/// - Focus is reported where the observed focus is: on the deepest focused element's node or a
///   node inside it (its active descendant), never on the window.
/// - While the window has a focused element (`window_focused`), tree focus is not the root.
/// - Every control can be operated: a text input supports Focus, a slider or spin button Focus
///   or Increment, any other control Click (`VoiceOver`'s press), unless it is disabled.
/// - Headings, dialogs, alerts and status regions are named.
/// - Every table cell and column header is named, or holds a named node.
/// - Every alert is a live region, so it is announced when it appears.
/// - No name carries decoration (a check mark, a flag, a separator bar, Markdown markup).
#[must_use]
pub fn tree_rule_failures(
    update: &TreeUpdate,
    observed: &[Observed],
    origins: &Origins,
    window_focused: bool,
) -> Vec<Failure> {
    let tree = Tree::new(update.clone(), true);
    let present: BTreeSet<NodeId> = update.nodes.iter().map(|(id, _)| *id).collect();
    let reachable = reachable(&tree);
    let mut failures = Vec::new();

    if window_focused
        && tree
            .state()
            .focus_id()
            .is_none_or(|id| id == tree.state().root_id())
    {
        failures.push(rule(
            "accessibility focus is not the window while an element has focus",
            "the window is reported focused".to_owned(),
        ));
    }

    for element in observed {
        if !present.contains(&element.node) {
            failures.push(rule(
                "every observed element is in the accessibility tree",
                format!("{} is missing", element.describe),
            ));
        }
    }

    if let Some(failure) = misplaced_focus(update, &tree, observed, &present, &reachable, origins) {
        failures.push(failure);
    }

    for node in &reachable.nodes {
        let role = node.role();
        let operable = if TEXT_ROLES.contains(&role) {
            Some(("supports Focus", supports(node, Action::Focus)))
        } else if STEPPED_ROLES.contains(&role) {
            Some((
                "supports Focus or Increment",
                supports(node, Action::Focus) || supports(node, Action::Increment),
            ))
        } else if PRESSED_ROLES.contains(&role) {
            Some(("supports Click", supports(node, Action::Click)))
        } else {
            None
        };
        if let Some((what, false)) = operable
            && !node.is_disabled()
        {
            failures.push(rule(
                &format!("a control assistive technology operates {what}"),
                describe(node, origins),
            ));
        }
        let name = name(node);
        if NAMED_ROLES.contains(&role) && name.is_none() {
            failures.push(rule(
                "headings, dialogs, alerts and status regions are named",
                describe(node, origins),
            ));
        }
        if CELL_ROLES.contains(&role) && name.is_none() && !holds_a_name(node) {
            failures.push(rule(
                "table cells and column headers are named",
                describe(node, origins),
            ));
        }
        if role == Role::Alert && matches!(node.live(), Live::Off) {
            failures.push(rule(
                "every alert is a live region",
                describe(node, origins),
            ));
        }
        // Code is read as written: a shell comment or a pipe in it is content.
        if let Some(name) = name
            && role != Role::Code
            && has_decoration(&name)
        {
            failures.push(rule(
                "accessible names carry no decoration glyphs or markup",
                describe(node, origins),
            ));
        }
    }
    failures
}

/// The failure when tree focus is neither on the deepest focused observed element's node nor
/// inside it.
fn misplaced_focus(
    update: &TreeUpdate,
    tree: &Tree,
    observed: &[Observed],
    present: &BTreeSet<NodeId>,
    reachable: &Reachable<'_>,
    origins: &Origins,
) -> Option<Failure> {
    let focused = observed
        .iter()
        .filter(|element| element.focused)
        .max_by_key(|element| element.depth)
        .filter(|focused| present.contains(&focused.node))?;
    let reported = update.focus;
    let mut at = Some(reported);
    while let Some(node) = at
        && node != focused.node
    {
        at = reachable.parents.get(&node).copied();
    }
    if at.is_some() {
        return None;
    }
    let reported = tree
        .state()
        .node_by_id(
            tree.state()
                .focus_id()
                .unwrap_or_else(|| tree.state().root_id()),
        )
        .map_or_else(
            || format!("node {}", reported.0),
            |node| match (name(&node), origins.get(&node.locate().0)) {
                (Some(_), Some(origin)) => format!("{} ({origin})", describe(&node, origins)),
                _ => describe(&node, origins),
            },
        );
    Some(rule(
        "accessibility focus is on the focused control",
        format!(
            "{} is focused, but {reported} is reported",
            focused.describe
        ),
    ))
}

/// Whether a node below `node` (outside any hidden subtree) is named.
fn holds_a_name(node: &Node<'_>) -> bool {
    node.children()
        .filter(|child| !child.is_hidden())
        .any(|child| name(&child).is_some() || holds_a_name(&child))
}

/// Every element with an accessible label but no role, by its element path: the label is
/// never read, since only an element with a role has a node.
#[must_use]
pub fn labelled_without_role(window: &Window) -> Vec<String> {
    gpui_base::test_support::snapshots(window)
        .iter()
        .filter(|snapshot| snapshot.role().is_none())
        .filter_map(|snapshot| {
            let label = snapshot.label().filter(|label| !label.trim().is_empty())?;
            let path = snapshot.path();
            let id = path.last().map_or_default(ToString::to_string);
            Some(format!("{id} {label:?}"))
        })
        .collect()
}

/// The rule that a labelled snapshot has a role ([`labelled_without_role`]).
#[must_use]
pub fn unroled_label_failures(unroled: &[String]) -> Vec<Failure> {
    unroled
        .iter()
        .map(|element| rule("a labelled element has a role", element.clone()))
        .collect()
}

/// Every node with its parent, and what it is, for comparing two frames.
fn edges(update: &TreeUpdate) -> BTreeMap<u64, (Option<u64>, String)> {
    let mut parents = HashMap::new();
    for (id, node) in &update.nodes {
        for child in node.children() {
            parents.insert(child.0, id.0);
        }
    }
    update
        .nodes
        .iter()
        .map(|(id, node)| {
            let what = node.label().map_or_else(
                || native_name(node.role()),
                |label| format!("{} {label:?}", native_name(node.role())),
            );
            (id.0, (parents.get(&id.0).copied(), what))
        })
        .collect()
}

/// The rule that node ids do not change between two frames drawn with no input between them.
///
/// The same nodes stay under the same parents. A node that appears, disappears, or moves is how
/// a screen reader loses its place.
#[must_use]
pub fn stability_failures(before: &TreeUpdate, after: &TreeUpdate) -> Vec<Failure> {
    const LISTED: usize = 5;
    let before = edges(before);
    let after = edges(after);
    let mut changed: Vec<String> = Vec::new();
    for (id, (parent, what)) in &before {
        match after.get(id) {
            None => changed.push(format!("{what} disappeared")),
            Some((other, _)) if other != parent => changed.push(format!("{what} moved")),
            Some(_) => {}
        }
    }
    for (id, (_, what)) in &after {
        if !before.contains_key(id) {
            changed.push(format!("{what} appeared"));
        }
    }
    if changed.is_empty() {
        return Vec::new();
    }
    let more = changed.len().saturating_sub(LISTED);
    changed.truncate(LISTED);
    let mut actual = changed.join(", ");
    if more > 0 {
        // Writing to a String cannot fail.
        let _ = write!(actual, ", and {more} more");
    }
    vec![rule(
        "accessibility node ids are stable across two settled frames",
        actual,
    )]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::accesskit::{Node as AxNode, TreeId, TreeInfo as AxTree};

    const ROOT: NodeId = NodeId(0);

    fn update(nodes: Vec<(NodeId, AxNode)>, focus: NodeId) -> TreeUpdate {
        TreeUpdate {
            nodes,
            tree: Some(AxTree::new(ROOT)),
            tree_id: TreeId::ROOT,
            focus,
        }
    }

    fn window(children: &[u64]) -> AxNode {
        let mut node = AxNode::new(Role::Window);
        node.set_children(children.iter().copied().map(NodeId).collect::<Vec<_>>());
        node
    }

    fn named(role: Role, label: &str) -> AxNode {
        let mut node = AxNode::new(role);
        node.set_label(label);
        node
    }

    fn observed(node: u64, role: Role, focused: bool, depth: usize) -> Observed {
        Observed {
            node: NodeId(node),
            role,
            focused,
            depth,
            describe: format!("{} #{node}", native_name(role)),
        }
    }

    fn expectations(failures: &[Failure]) -> Vec<&str> {
        failures
            .iter()
            .map(|failure| failure.expectation.as_str())
            .collect()
    }

    #[test]
    fn an_observed_element_missing_from_the_tree_fails() {
        let mut button = named(Role::Button, "Save");
        button.add_action(Action::Click);
        let tree = update(vec![(ROOT, window(&[1])), (NodeId(1), button)], ROOT);

        let failures = tree_rule_failures(
            &tree,
            &[
                observed(1, Role::Button, false, 2),
                observed(2, Role::Button, false, 2),
            ],
            &Origins::new(),
            false,
        );

        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(
            failures[0].expectation,
            "rule: every observed element is in the accessibility tree"
        );
        assert_eq!(failures[0].actual, "button #2 is missing");
    }

    #[test]
    fn focus_on_the_window_while_a_control_is_focused_fails() {
        let mut field = named(Role::TextInput, "Name");
        field.add_action(Action::Focus);
        let nodes = vec![(ROOT, window(&[1])), (NodeId(1), field)];
        let element = [observed(1, Role::TextInput, true, 2)];

        let stuck = tree_rule_failures(
            &update(nodes.clone(), ROOT),
            &element,
            &Origins::new(),
            false,
        );
        assert_eq!(
            expectations(&stuck),
            ["rule: accessibility focus is on the focused control"]
        );
        assert_eq!(
            stuck[0].actual,
            "textinput #1 is focused, but window (unnamed, node 0) is reported"
        );

        assert!(
            tree_rule_failures(&update(nodes, NodeId(1)), &element, &Origins::new(), false)
                .is_empty()
        );
    }

    #[test]
    fn focus_on_an_active_descendant_of_the_focused_control_passes() {
        let mut list = AxNode::new(Role::ListBox);
        list.set_label("Skills");
        list.set_children(vec![NodeId(2)]);
        let mut option = named(Role::ListBoxOption, "grill-me");
        option.add_action(Action::Click);
        let tree = update(
            vec![(ROOT, window(&[1])), (NodeId(1), list), (NodeId(2), option)],
            NodeId(2),
        );

        let failures = tree_rule_failures(
            &tree,
            &[
                observed(1, Role::ListBox, true, 2),
                // A shallower focused container does not decide where focus is.
                Observed {
                    focused: true,
                    ..observed(0, Role::Window, true, 1)
                },
            ],
            &Origins::new(),
            true,
        );

        assert!(failures.is_empty(), "{failures:?}");
    }

    #[test]
    fn controls_must_support_their_action_unless_disabled() {
        let pressable = named(Role::Button, "Filters");
        let mut disabled = named(Role::Button, "Install");
        disabled.set_disabled();
        let field = named(Role::TextInput, "Name");
        let mut slider = named(Role::Slider, "Volume");
        slider.add_action(Action::Increment);
        let tree = update(
            vec![
                (ROOT, window(&[1, 2, 3, 4])),
                (NodeId(1), pressable),
                (NodeId(2), disabled),
                (NodeId(3), field),
                (NodeId(4), slider),
            ],
            ROOT,
        );

        let failures = tree_rule_failures(&tree, &[], &Origins::new(), false);

        let actual: Vec<(&str, &str)> = failures
            .iter()
            .map(|failure| (failure.expectation.as_str(), failure.actual.as_str()))
            .collect();
        assert_eq!(actual.len(), 2, "{actual:?}");
        assert!(actual.contains(&(
            "rule: a control assistive technology operates supports Click",
            "button \"Filters\""
        )));
        assert!(actual.contains(&(
            "rule: a control assistive technology operates supports Focus",
            "textinput \"Name\""
        )));
    }

    #[test]
    fn headings_dialogs_alerts_and_status_regions_are_named() {
        let mut heading = AxNode::new(Role::Heading);
        heading.set_children(vec![NodeId(2)]);
        let text = named(Role::Label, "Your Library is ready");
        let dialog = AxNode::new(Role::Dialog);
        let status = named(Role::Status, "Up to date");
        let tree = update(
            vec![
                (ROOT, window(&[1, 3, 4])),
                (NodeId(1), heading),
                (NodeId(2), text),
                (NodeId(3), dialog),
                (NodeId(4), status),
            ],
            ROOT,
        );

        // An unnamed node is told apart by the element that built it, when that is known.
        let origins = Origins::from([(NodeId(3), "Name(\"dialog-0\") at src/dialog.rs:9".into())]);
        let failures = tree_rule_failures(&tree, &[], &origins, false);

        let unnamed: Vec<&str> = failures
            .iter()
            .map(|failure| failure.actual.as_str())
            .collect();
        // A heading is never named by its text child, as macOS's adapter computes names.
        assert_eq!(
            unnamed,
            [
                "heading (unnamed, node 1)",
                "dialog (unnamed, Name(\"dialog-0\") at src/dialog.rs:9)"
            ]
        );
    }

    #[test]
    fn names_with_decoration_fail() {
        let tree = update(
            vec![
                (ROOT, window(&[1, 2, 3, 4])),
                (NodeId(1), named(Role::Label, "✓ anthropics/skills")),
                (NodeId(2), named(Role::Label, "| Name | Kind |")),
                (NodeId(3), named(Role::Label, "**Bold** lead")),
                (NodeId(4), named(Role::Label, "anthropics/skills")),
            ],
            ROOT,
        );

        let failures = tree_rule_failures(&tree, &[], &Origins::new(), false);

        assert_eq!(failures.len(), 3, "{failures:?}");
        assert!(failures.iter().all(|failure| failure.expectation
            == "rule: accessible names carry no decoration glyphs or markup"));
    }

    #[test]
    fn a_hidden_subtree_is_not_checked() {
        let mut hidden = AxNode::new(Role::GenericContainer);
        hidden.set_hidden();
        hidden.set_children(vec![NodeId(2)]);
        let tree = update(
            vec![
                (ROOT, window(&[1])),
                (NodeId(1), hidden),
                (NodeId(2), named(Role::Button, "Behind the dialog")),
            ],
            ROOT,
        );

        assert!(tree_rule_failures(&tree, &[], &Origins::new(), false).is_empty());
    }

    #[test]
    fn focus_on_the_root_while_the_window_has_a_focused_element_fails() {
        let mut field = named(Role::TextInput, "Name");
        field.add_action(Action::Focus);
        let nodes = vec![(ROOT, window(&[1])), (NodeId(1), field)];

        let stuck = tree_rule_failures(&update(nodes.clone(), ROOT), &[], &Origins::new(), true);
        assert_eq!(
            expectations(&stuck),
            ["rule: accessibility focus is not the window while an element has focus"]
        );
        assert!(
            tree_rule_failures(
                &update(nodes.clone(), NodeId(1)),
                &[],
                &Origins::new(),
                true
            )
            .is_empty()
        );
        // With nothing focused in the window, the window is where focus is.
        assert!(tree_rule_failures(&update(nodes, ROOT), &[], &Origins::new(), false).is_empty());
    }

    #[test]
    fn cells_and_column_headers_are_named_or_hold_a_name() {
        let mut table = AxNode::new(Role::Table);
        table.set_label("Trim");
        table.set_children(vec![NodeId(2), NodeId(3), NodeId(4), NodeId(6)]);
        let mut holding = AxNode::new(Role::Cell);
        holding.set_children(vec![NodeId(5)]);
        let tree = update(
            vec![
                (ROOT, window(&[1])),
                (NodeId(1), table),
                (NodeId(2), named(Role::ColumnHeader, "Name")),
                (NodeId(3), AxNode::new(Role::ColumnHeader)),
                (NodeId(4), holding),
                (NodeId(5), named(Role::Label, "grill-me")),
                (NodeId(6), AxNode::new(Role::Cell)),
            ],
            ROOT,
        );

        let failures = tree_rule_failures(&tree, &[], &Origins::new(), false);

        let actual: Vec<(&str, &str)> = failures
            .iter()
            .map(|failure| (failure.expectation.as_str(), failure.actual.as_str()))
            .collect();
        assert_eq!(
            actual,
            [
                (
                    "rule: table cells and column headers are named",
                    "columnheader (unnamed, node 3)"
                ),
                (
                    "rule: table cells and column headers are named",
                    "cell (unnamed, node 6)"
                ),
            ]
        );
    }

    #[test]
    fn an_alert_that_is_not_live_fails() {
        let mut live = named(Role::Alert, "Couldn't install");
        live.set_live(Live::Assertive);
        let tree = update(
            vec![
                (ROOT, window(&[1, 2])),
                (NodeId(1), live),
                (NodeId(2), named(Role::Alert, "Couldn't save")),
            ],
            ROOT,
        );

        let failures = tree_rule_failures(&tree, &[], &Origins::new(), false);

        assert_eq!(
            expectations(&failures),
            ["rule: every alert is a live region"]
        );
        assert_eq!(failures[0].actual, "alert \"Couldn't save\"");
    }

    #[test]
    fn a_labelled_element_without_a_role_fails() {
        let failures = unroled_label_failures(&["notes-empty \"No notes yet\"".to_owned()]);
        assert_eq!(
            expectations(&failures),
            ["rule: a labelled element has a role"]
        );
        assert_eq!(failures[0].actual, "notes-empty \"No notes yet\"");
        assert!(unroled_label_failures(&[]).is_empty());
    }

    #[test]
    fn ids_must_not_change_between_settled_frames() {
        let before = update(
            vec![
                (ROOT, window(&[1, 2])),
                (NodeId(1), named(Role::Button, "Save")),
                (NodeId(2), named(Role::Button, "Cancel")),
            ],
            ROOT,
        );
        assert!(stability_failures(&before, &before).is_empty());

        let after = update(
            vec![
                (ROOT, window(&[1, 3])),
                (NodeId(1), named(Role::Button, "Save")),
                (NodeId(3), named(Role::Button, "Cancel")),
            ],
            ROOT,
        );
        let failures = stability_failures(&before, &after);
        assert_eq!(failures.len(), 1);
        assert_eq!(
            failures[0].actual,
            "button \"Cancel\" disappeared, button \"Cancel\" appeared"
        );
    }
}
