//! The accessibility tree as macOS serves it to `VoiceOver`.
//!
//! [`crate::ax`] reads the AccessKit tree GPUI built, before `accesskit_macos` maps it, so a
//! fault in the mapping or in how the adapter is attached (focus reported on the window, a role
//! macOS does not know, a menu with no name) passes there. This walk reads what the window's
//! view answers through `NSAccessibility` (`Window::native_a11y_snapshot`), as `VoiceOver` does,
//! and checks it:
//!
//! - while the AccessKit tree has an element focused, the focused element is not the window (a
//!   dialog, `AXWindow` with subrole `AXDialog`, is not the window) and carries the focused
//!   node's name;
//! - every role is an `AX…` role;
//! - every menu is named.

use crate::report::Failure;
use accesskit_consumer::Tree;
use gpui::accesskit::TreeUpdate;
use gpui::{NativeA11yElement, NativeA11ySnapshot, Window};

/// Whether `element` is the window itself. A dialog is also an `AXWindow` on macOS (subrole
/// `AXDialog`), but focus inside a dialog is focus on an element, not on the window.
fn is_the_window(element: &NativeA11yElement) -> bool {
    element.role.as_deref() == Some("AXWindow") && element.subrole.as_deref() != Some("AXDialog")
}

fn describe(element: &NativeA11yElement) -> String {
    let role = element.role.as_deref().unwrap_or("(no role)");
    element.name.as_ref().map_or_else(
        || format!("{role} (unnamed)"),
        |name| format!("{role} {name:?}"),
    )
}

/// What the AccessKit tree has focused: `None` while focus is on its root (nothing in the
/// window is focused), else the focused node's name.
#[must_use]
pub fn tree_focus(update: &TreeUpdate) -> Option<Option<String>> {
    let tree = Tree::new(update.clone(), true);
    let state = tree.state();
    let focus = state.focus_id().filter(|id| *id != state.root_id())?;
    let node = state.node_by_id(focus)?;
    Some(
        node.label()
            .map(|label| label.trim().to_owned())
            .filter(|label| !label.is_empty()),
    )
}

fn rule(expectation: &str, actual: String) -> Failure {
    Failure {
        expectation: format!("native rule: {expectation}"),
        actual,
    }
}

/// The native rules over `native`, given what the AccessKit tree has focused ([`tree_focus`]).
#[must_use]
pub fn failures(native: &NativeA11ySnapshot, tree_focus: Option<Option<&str>>) -> Vec<Failure> {
    let mut failures = Vec::new();
    if let Some(expected) = tree_focus {
        match &native.focused {
            Some(focused) if !is_the_window(focused) => {
                if let Some(expected) = expected
                    && focused.name.as_deref() != Some(expected)
                {
                    failures.push(rule(
                        "the focused element is the one the accessibility tree has focused",
                        format!(
                            "{expected:?} is focused, but {} is reported",
                            describe(focused)
                        ),
                    ));
                }
            }
            reported => failures.push(rule(
                "the focused element is not the window",
                reported.as_ref().map_or_else(
                    || "nothing is reported focused".to_owned(),
                    |focused| format!("{} is reported focused", describe(focused)),
                ),
            )),
        }
    }
    for element in &native.elements {
        if !element
            .role
            .as_deref()
            .is_some_and(|role| role.starts_with("AX"))
        {
            failures.push(rule("every role is an AX role", describe(element)));
        }
        if element.role.as_deref() == Some("AXMenu") && element.name.is_none() {
            failures.push(rule("every menu is named", describe(element)));
        }
    }
    failures
}

/// The native rules for the frame `window` last drew: what its view answers against the
/// AccessKit tree it was built from. Empty when there is no tree (accessibility off) or the
/// platform cannot be asked.
#[must_use]
pub fn frame_failures(window: &Window) -> Vec<Failure> {
    let Some(update) = crate::ax::last_tree(window) else {
        return Vec::new();
    };
    let Some(native) = window.native_a11y_snapshot() else {
        return Vec::new();
    };
    let focus = tree_focus(&update);
    failures(&native, focus.as_ref().map(Option::as_deref))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::accesskit::{Node, NodeId, Role, TreeId, TreeInfo as AxTree};

    fn native(role: &str, name: Option<&str>) -> NativeA11yElement {
        NativeA11yElement {
            role: Some(role.to_owned()),
            subrole: None,
            name: name.map(str::to_owned),
        }
    }

    fn dialog(name: &str) -> NativeA11yElement {
        NativeA11yElement {
            subrole: Some("AXDialog".to_owned()),
            ..native("AXWindow", Some(name))
        }
    }

    fn expectations(failures: &[Failure]) -> Vec<&str> {
        failures
            .iter()
            .map(|failure| failure.expectation.as_str())
            .collect()
    }

    #[test]
    fn focus_reported_on_the_window_fails_while_an_element_is_focused() {
        let on_window = NativeA11ySnapshot {
            focused: Some(native("AXWindow", Some("Kitling"))),
            elements: Vec::new(),
        };
        assert_eq!(
            expectations(&failures(&on_window, Some(Some("Search")))),
            ["native rule: the focused element is not the window"]
        );
        let nothing = NativeA11ySnapshot::default();
        assert_eq!(
            failures(&nothing, Some(Some("Search")))[0].actual,
            "nothing is reported focused"
        );
        // Nothing in the window is focused: the window may be what is reported.
        assert!(failures(&on_window, None).is_empty());
    }

    #[test]
    fn a_focused_dialog_is_not_the_window() {
        let on_dialog = NativeA11ySnapshot {
            focused: Some(dialog("Share")),
            elements: vec![dialog("Share")],
        };
        assert!(failures(&on_dialog, Some(Some("Share"))).is_empty());
        assert_eq!(
            expectations(&failures(&on_dialog, Some(Some("Name")))),
            ["native rule: the focused element is the one the accessibility tree has focused"]
        );
    }

    #[test]
    fn the_focused_element_carries_the_tree_focus_name() {
        let tree = NativeA11ySnapshot {
            focused: Some(native("AXTextField", Some("Search"))),
            elements: Vec::new(),
        };
        assert!(failures(&tree, Some(Some("Search"))).is_empty());
        let other = failures(&tree, Some(Some("Name")));
        assert_eq!(
            expectations(&other),
            ["native rule: the focused element is the one the accessibility tree has focused"]
        );
        assert_eq!(
            other[0].actual,
            "\"Name\" is focused, but AXTextField \"Search\" is reported"
        );
    }

    #[test]
    fn roles_must_be_ax_roles_and_menus_named() {
        let tree = NativeA11ySnapshot {
            focused: None,
            elements: vec![
                native("AXButton", Some("Save")),
                native("Heading", Some("Library")),
                NativeA11yElement::default(),
                native("AXMenu", None),
                native("AXMenu", Some("More actions")),
            ],
        };
        let failures = failures(&tree, None);
        let actual: Vec<(&str, &str)> = failures
            .iter()
            .map(|failure| (failure.expectation.as_str(), failure.actual.as_str()))
            .collect();
        assert_eq!(
            actual,
            [
                (
                    "native rule: every role is an AX role",
                    "Heading \"Library\""
                ),
                (
                    "native rule: every role is an AX role",
                    "(no role) (unnamed)"
                ),
                ("native rule: every menu is named", "AXMenu (unnamed)"),
            ]
        );
    }

    #[test]
    fn tree_focus_is_none_on_the_root_and_the_node_name_elsewhere() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut field = Node::new(Role::TextInput);
        field.set_label("Search");
        let update = |focus| TreeUpdate {
            nodes: vec![(NodeId(0), root.clone()), (NodeId(1), field.clone())],
            tree: Some(AxTree::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus,
        };
        assert_eq!(tree_focus(&update(NodeId(0))), None);
        assert_eq!(
            tree_focus(&update(NodeId(1))),
            Some(Some("Search".to_owned()))
        );
    }
}
