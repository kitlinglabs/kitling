//! A frame's heading outline, read from its accessibility tree, and the rule it meets.
//!
//! The snapshot (`gpui_base::test_support`) does not carry heading levels, so the outline is
//! read from the tree GPUI builds for screen readers, which the window builds only while
//! accessibility is active.

use crate::report::Failure;
use gpui::Role;
use gpui::accesskit::{Node, NodeId, TreeUpdate};
use std::collections::HashMap;

/// One heading of a frame, as a screen reader lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    pub label: Option<String>,
    pub level: Option<usize>,
}

impl Heading {
    fn describe(&self) -> String {
        let label = self.label.as_deref().unwrap_or("(unnamed)");
        self.level.map_or_else(
            || format!("{label:?} without a level"),
            |level| format!("{label:?} at level {level}"),
        )
    }
}

/// The headings of `tree` in reading (tree) order, outside documents.
///
/// A rendered document (`Role::Document`, such as a Markdown preview) keeps the outline its
/// author wrote, so its headings are not part of the page's.
#[must_use]
pub fn headings(tree: &TreeUpdate) -> Vec<Heading> {
    let nodes: HashMap<NodeId, &Node> = tree.nodes.iter().map(|(id, node)| (*id, node)).collect();
    let mut headings = Vec::new();
    let Some(root) = tree.tree.as_ref().map(|tree| tree.root) else {
        return headings;
    };
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        let Some(node) = nodes.get(&id) else {
            continue;
        };
        match node.role() {
            Role::Document => continue,
            Role::Heading => headings.push(Heading {
                label: node.label().map(str::to_owned),
                level: node.level(),
            }),
            _ => {}
        }
        pending.extend(node.children().iter().rev().copied());
    }
    headings
}

/// The rule a page's outline meets: exactly one level 1 heading, every heading has a level,
/// and no heading is more than one level below the heading before it.
#[must_use]
pub fn outline_failures(headings: &[Heading]) -> Vec<Failure> {
    let failure = |expectation: &str, actual: String| Failure {
        expectation: format!("rule: {expectation}"),
        actual,
    };
    let mut failures = Vec::new();
    let top: Vec<String> = headings
        .iter()
        .filter(|heading| heading.level == Some(1))
        .map(Heading::describe)
        .collect();
    if top.len() != 1 {
        failures.push(failure(
            "exactly one level 1 heading",
            format!("{} level 1 headings: [{}]", top.len(), top.join(", ")),
        ));
    }
    let mut previous = 0;
    for heading in headings {
        let Some(level) = heading.level else {
            failures.push(failure("every heading has a level", heading.describe()));
            continue;
        };
        if level > previous + 1 {
            failures.push(failure(
                "no heading skips a level",
                format!("{} after level {previous}", heading.describe()),
            ));
        }
        previous = level;
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heading(label: &str, level: usize) -> Heading {
        Heading {
            label: Some(label.to_owned()),
            level: Some(level),
        }
    }

    #[test]
    fn a_page_with_one_title_and_nested_sections_passes() {
        let outline = [
            heading("Settings", 1),
            heading("Library", 2),
            heading("Folders", 3),
            heading("Agents", 2),
        ];
        assert_eq!(outline_failures(&outline), []);
    }

    #[test]
    fn two_titles_a_skipped_level_and_a_missing_level_each_fail() {
        let outline = [
            heading("Settings", 1),
            heading("Folders", 3),
            heading("About", 1),
            Heading {
                label: Some("Library".to_owned()),
                level: None,
            },
        ];
        let failures: Vec<String> = outline_failures(&outline)
            .into_iter()
            .map(|failure| format!("{}: {}", failure.expectation, failure.actual))
            .collect();
        assert_eq!(
            failures,
            [
                "rule: exactly one level 1 heading: 2 level 1 headings: \
                 [\"Settings\" at level 1, \"About\" at level 1]",
                "rule: no heading skips a level: \"Folders\" at level 3 after level 1",
                "rule: every heading has a level: \"Library\" without a level",
            ]
        );
    }

    #[test]
    fn a_page_without_a_title_fails() {
        let failures = outline_failures(&[heading("Library", 2)]);
        let expectations: Vec<&str> = failures
            .iter()
            .map(|failure| failure.expectation.as_str())
            .collect();
        assert_eq!(
            expectations,
            [
                "rule: exactly one level 1 heading",
                "rule: no heading skips a level"
            ]
        );
    }
}
