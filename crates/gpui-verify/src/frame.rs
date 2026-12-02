//! What a settled frame exposes to accessibility, and the rules every frame must meet.
//!
//! The runner reads each node from gpui-base's accessibility snapshot into a [`FrameNode`], so
//! the summary and rules here are plain functions over data.

use crate::query::native_name;
use crate::report::Failure;
use gpui::{Bounds, Pixels};
use std::cmp::Ordering;

/// Roles a person can operate, by their lowercased accesskit name.
const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "checkbox",
    "colorwell",
    "combobox",
    "dateinput",
    "datetimeinput",
    "defaultbutton",
    "disclosuretriangle",
    "editablecombobox",
    "emailinput",
    "gridcell",
    "link",
    "listboxoption",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "multilinetextinput",
    "numberinput",
    "passwordinput",
    "phonenumberinput",
    "radiobutton",
    "searchinput",
    "slider",
    "spinbutton",
    "switch",
    "tab",
    "textinput",
    "timeinput",
    "treeitem",
    "urlinput",
];

/// Interactive roles that are items of a scrolling collection (a list's rows, a grid's cells, a
/// tree's items), by their lowercased accesskit name. Each is also in [`INTERACTIVE_ROLES`].
const COLLECTION_ROLES: &[&str] = &["gridcell", "listboxoption", "treeitem"];

/// Roles assistive technology announces by name, so they must have one.
const NAMED_ROLES: &[gpui::Role] = &[
    gpui::Role::Heading,
    gpui::Role::Dialog,
    gpui::Role::AlertDialog,
    gpui::Role::Alert,
    gpui::Role::Status,
];

/// Characters drawn as decoration that a screen reader would read out ("check mark").
const DECORATION_GLYPHS: &[char] = &['✓', '⚑', '‖', '|'];

/// Slack for sub-pixel layout when checking that a control lies inside the viewport.
const VIEWPORT_TOLERANCE: f32 = 0.5;

/// Whether a node holds keyboard focus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Focus {
    Focused,
    Unfocused,
    /// The node exposes no focus binding, or advertises focus without one being observed.
    Unknown,
}

/// One accessibility node of a drawn frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameNode {
    /// The accesskit role.
    pub role: Option<gpui::Role>,
    /// The accessible name.
    pub label: Option<String>,
    /// The last element id of the node's path, as GPUI displays it (`resource-search-control`).
    pub id: String,
    /// Window-relative bounds in logical pixels.
    pub bounds: Bounds<Pixels>,
    /// Whether any of the node was painted (not clipped away or hidden).
    pub visible: bool,
    pub focus: Focus,
    pub disabled: Option<bool>,
    /// Whether the node is the selected one of its set (the current sidebar item, a chosen
    /// tab or option); `None` when the node exposes no selected state.
    pub selected: Option<bool>,
}

impl FrameNode {
    /// Reads one gpui-base snapshot.
    pub fn from_snapshot(node: &gpui_base::test_support::ElementSnapshot) -> Self {
        Self {
            role: node.role(),
            label: node.label().map(str::to_owned),
            id: node.path().last().map_or_default(ToString::to_string),
            bounds: node.bounds(),
            visible: node.visible(),
            focus: focus_of(node),
            disabled: node.disabled(),
            selected: node.selected(),
        }
    }

    /// The lowercased accesskit role name, such as `button` or `listboxoption`.
    pub fn role_name(&self) -> Option<String> {
        self.role.map(native_name)
    }

    fn is_interactive(&self) -> bool {
        self.role_name()
            .is_some_and(|role| INTERACTIVE_ROLES.contains(&role.as_str()))
    }

    fn is_collection_item(&self) -> bool {
        self.role_name()
            .is_some_and(|role| COLLECTION_ROLES.contains(&role.as_str()))
    }

    /// Content that scrolls: a collection item, or a link (a card or row that opens a page).
    /// Chrome such as a footer's buttons does not scroll, so it must fit.
    fn scrolls_with_content(&self) -> bool {
        self.is_collection_item() || self.role == Some(gpui::Role::Link)
    }

    /// A scroll area (`Role::ScrollView`): what it holds scrolls inside its bounds.
    pub(crate) fn is_scroll_area(&self) -> bool {
        self.role == Some(gpui::Role::ScrollView)
    }

    fn is_heading(&self) -> bool {
        self.role == Some(gpui::Role::Heading)
    }

    /// Top to bottom, then left to right.
    #[must_use]
    pub fn reading_order(&self, other: &Self) -> Ordering {
        let key = |node: &Self| {
            (
                f32::from(node.bounds.origin.y),
                f32::from(node.bounds.origin.x),
            )
        };
        key(self)
            .partial_cmp(&key(other))
            .unwrap_or(Ordering::Equal)
    }

    /// The center of the node's bounds, where a click lands.
    #[must_use]
    pub fn center(&self) -> gpui::Point<Pixels> {
        self.bounds.center()
    }

    fn name(&self) -> Option<&str> {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
    }

    /// `role "name"`, as reports and failures name a node.
    #[must_use]
    pub fn describe(&self) -> String {
        let role = self.role_name().unwrap_or_else(|| "node".to_owned());
        self.name().map_or_else(
            || format!("{role} (unnamed) at {}", position(self.bounds)),
            |name| format!("{role} {name:?}"),
        )
    }
}

/// Whether `node` holds focus; a missed focus binding is [`Focus::Unknown`], never a panic.
fn focus_of(node: &gpui_base::test_support::ElementSnapshot) -> Focus {
    match node.try_focused() {
        Ok(Some(true)) => Focus::Focused,
        Ok(Some(false)) => Focus::Unfocused,
        Ok(None) | Err(_) => Focus::Unknown,
    }
}

fn position(bounds: Bounds<Pixels>) -> String {
    format!(
        "({:.0},{:.0} {:.0}x{:.0})",
        f32::from(bounds.origin.x),
        f32::from(bounds.origin.y),
        f32::from(bounds.size.width),
        f32::from(bounds.size.height)
    )
}

/// Visible headings and interactive controls in reading order (top to bottom, then left to
/// right), as `role "name"` with ` focused`, ` selected`, and ` disabled` markers.
#[must_use]
pub fn a11y_summary(nodes: &[FrameNode]) -> Vec<String> {
    let mut shown: Vec<&FrameNode> = nodes
        .iter()
        .filter(|node| node.visible && (node.is_interactive() || node.is_heading()))
        .collect();
    shown.sort_by(|a, b| a.reading_order(b));
    shown
        .into_iter()
        .map(|node| {
            let mut line = node.describe();
            if node.focus == Focus::Focused {
                line.push_str(" focused");
            }
            if node.selected == Some(true) {
                line.push_str(" selected");
            }
            if node.disabled == Some(true) {
                line.push_str(" disabled");
            }
            line
        })
        .collect()
}

/// The rules every frame meets: interactive controls are named and lie inside the viewport.
///
/// Each interactive control has a name, and each painted control lies inside the viewport. A
/// control that was not painted at all (scrolled out of a list, or in a collapsed pane) is not
/// reported: the snapshot cannot tell it from one that should show. A collection item (a list
/// row, grid cell, or tree item) or a link cut by the viewport's top or bottom edge, or a
/// control inside one or on its line, is not reported either: it is the next item of a
/// scrolling collection, which scrolling reaches, as it does a row scrolled out entirely. Nor
/// is a control cut by the top or bottom edge within a scroll area (`Role::ScrollView`), such
/// as a form at the end of a long page. See [`fits_viewport`].
#[must_use]
pub fn rule_failures(nodes: &[FrameNode], viewport: Bounds<Pixels>) -> Vec<Failure> {
    let mut failures = Vec::new();
    // Content that scrolls: a control drawn inside one (a card's Install) scrolls with it.
    let scrolling: Vec<Bounds<Pixels>> = nodes
        .iter()
        .filter(|node| node.scrolls_with_content())
        .map(|node| node.bounds)
        .collect();
    let scroll_areas: Vec<Bounds<Pixels>> = nodes
        .iter()
        .filter(|node| node.is_scroll_area())
        .map(|node| node.bounds)
        .collect();
    for node in nodes.iter().filter(|node| node.is_interactive()) {
        if node.name().is_none() {
            failures.push(Failure {
                expectation: "rule: interactive control is named".to_owned(),
                actual: node.describe(),
            });
        }
        // Inside scrolling content, or on its line (its vertical center within the content's
        // height), as a table row's ⋯ beside the row's name link is; or partly inside a scroll
        // area, whose edge cuts what it scrolls.
        let inside_scrolling = scrolling.iter().any(|outer| {
            *outer != node.bounds
                && (contains(*outer, node.bounds) || on_the_line_of(*outer, node.bounds))
        }) || scroll_areas.iter().any(|area| {
            within_horizontally(*area, node.bounds) && overlaps_vertically(*area, node.bounds)
        });
        if node.visible
            && !fits_viewport(node, viewport)
            && !(inside_scrolling && within_horizontally(viewport, node.bounds))
        {
            failures.push(Failure {
                expectation: "rule: interactive control lies inside the viewport".to_owned(),
                actual: format!("{} at {}", node.describe(), position(node.bounds)),
            });
        }
    }
    failures
}

/// The naming rules every observed element meets.
///
/// - Headings, dialogs, alerts and status regions are named: they are announced by name. A
///   heading's text child does not name it; its label does.
/// - No name carries decoration (a check mark, a flag, a separator bar, Markdown markup), except
///   code, which is read as written.
/// - A labelled element has a role: only an element with a role is exposed, so the label of one
///   without is never read.
#[must_use]
pub fn naming_failures(nodes: &[FrameNode]) -> Vec<Failure> {
    let failure = |expectation: &str, actual: String| Failure {
        expectation: format!("rule: {expectation}"),
        actual,
    };
    let mut failures = Vec::new();
    for node in nodes {
        let Some(role) = node.role else {
            if let Some(name) = node.name() {
                failures.push(failure(
                    "a labelled element has a role",
                    format!("{} {name:?}", node.id),
                ));
            }
            continue;
        };
        let name = node.name();
        if NAMED_ROLES.contains(&role) && name.is_none() {
            failures.push(failure(
                "headings, dialogs, alerts and status regions are named",
                node.describe(),
            ));
        }
        if let Some(name) = name
            && role != gpui::Role::Code
            && has_decoration(name)
        {
            failures.push(failure(
                "accessible names carry no decoration glyphs or markup",
                node.describe(),
            ));
        }
    }
    failures
}

fn has_decoration(name: &str) -> bool {
    name.contains(DECORATION_GLYPHS) || name.starts_with("**") || name.starts_with('#')
}

/// The rule that a frame never shows an alert beside an empty state.
///
/// A painted `Role::Alert` says something failed and a painted empty state says there is
/// nothing here; a failed read is not an empty one.
///
/// Which nodes are empty states is the app's convention, so `is_empty_state` decides
/// ([`crate::app::VerifyApp::is_empty_state`]); one that marks none turns the rule off.
#[must_use]
pub fn contradiction_failures(
    nodes: &[FrameNode],
    is_empty_state: impl Fn(&FrameNode) -> bool,
) -> Vec<Failure> {
    let painted = |keep: &dyn Fn(&FrameNode) -> bool| -> Vec<String> {
        nodes
            .iter()
            .filter(|node| node.visible && keep(node))
            .map(FrameNode::describe)
            .collect()
    };
    let alerts = painted(&|node| node.role == Some(gpui::Role::Alert));
    let empty_states = painted(&|node| is_empty_state(node));
    if alerts.is_empty() || empty_states.is_empty() {
        return Vec::new();
    }
    vec![Failure {
        expectation: "rule: an alert and an empty state never show together".to_owned(),
        actual: format!("{} beside {}", alerts.join(", "), empty_states.join(", ")),
    }]
}

/// Whether a painted `node` fits `viewport`: wholly inside it, or, for a collection item, inside
/// it horizontally. A collection item cut by the top or bottom edge is the next item of a
/// scrolling list or grid; one running past the side, and any other control cut by any edge,
/// is a layout that does not fit.
fn fits_viewport(node: &FrameNode, viewport: Bounds<Pixels>) -> bool {
    within_horizontally(viewport, node.bounds)
        && (node.scrolls_with_content() || within_vertically(viewport, node.bounds))
}

/// Whether `control` sits on the line `content` is on: `content` is line-sized (a row's link,
/// not a card), and the control's vertical center falls within it.
fn on_the_line_of(content: Bounds<Pixels>, control: Bounds<Pixels>) -> bool {
    if f32::from(content.size.height) > 2. * f32::from(control.size.height) {
        return false;
    }
    let top = f32::from(content.origin.y);
    let bottom = top + f32::from(content.size.height);
    let center = f32::from(control.origin.y) + f32::from(control.size.height) / 2.;
    center >= top && center <= bottom
}

fn contains(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
    within_horizontally(outer, inner) && within_vertically(outer, inner)
}

fn within_horizontally(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
    let left = f32::from(outer.origin.x);
    let right = left + f32::from(outer.size.width);
    let x = f32::from(inner.origin.x);
    x >= left - VIEWPORT_TOLERANCE && x + f32::from(inner.size.width) <= right + VIEWPORT_TOLERANCE
}

fn within_vertically(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
    let top = f32::from(outer.origin.y);
    let bottom = top + f32::from(outer.size.height);
    let y = f32::from(inner.origin.y);
    y >= top - VIEWPORT_TOLERANCE && y + f32::from(inner.size.height) <= bottom + VIEWPORT_TOLERANCE
}

fn overlaps_vertically(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
    let top = f32::from(outer.origin.y);
    let bottom = top + f32::from(outer.size.height);
    let y = f32::from(inner.origin.y);
    y < bottom && y + f32::from(inner.size.height) > top
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    fn node(role: gpui::Role, label: Option<&str>, x: f32, y: f32) -> FrameNode {
        FrameNode {
            role: Some(role),
            label: label.map(str::to_owned),
            id: String::new(),
            bounds: Bounds::new(point(px(x), px(y)), size(px(40.), px(20.))),
            visible: true,
            focus: Focus::Unknown,
            disabled: None,
            selected: None,
        }
    }

    fn viewport() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(0.)), size(px(720.), px(800.)))
    }

    #[test]
    fn the_summary_lists_visible_headings_and_controls_in_reading_order() {
        let mut add = node(gpui::Role::Button, Some("Add"), 600., 10.);
        add.focus = Focus::Focused;
        let mut save = node(gpui::Role::Button, Some("Save"), 10., 500.);
        save.disabled = Some(true);
        let mut usage = node(gpui::Role::Button, Some("Usage"), 10., 50.);
        usage.selected = Some(true);
        let mut prompts = node(gpui::Role::Button, Some("Prompts"), 10., 30.);
        prompts.selected = Some(false);
        let mut hidden = node(gpui::Role::Button, Some("Hidden"), 10., 5.);
        hidden.visible = false;
        let nodes = [
            save,
            node(gpui::Role::Heading, Some("No skills yet"), 10., 100.),
            node(gpui::Role::Label, Some("Body"), 10., 120.),
            add,
            usage,
            prompts,
            hidden,
        ];
        assert_eq!(
            a11y_summary(&nodes),
            [
                "button \"Add\" focused",
                "button \"Prompts\"",
                "button \"Usage\" selected",
                "heading \"No skills yet\"",
                "button \"Save\" disabled",
            ]
        );
    }

    #[test]
    fn unnamed_and_overflowing_controls_fail_the_frame_rules() {
        let mut hidden_overflow = node(gpui::Role::Button, Some("Scrolled"), 10., 900.);
        hidden_overflow.visible = false;
        let nodes = [
            node(gpui::Role::Button, Some("Fine"), 10., 10.),
            node(gpui::Role::Button, Some("  "), 10., 40.),
            node(gpui::Role::TextInput, Some("Clipped"), 700., 10.),
            // Not interactive: never checked.
            node(gpui::Role::Label, None, 900., 900.),
            hidden_overflow,
        ];
        let failures = rule_failures(&nodes, viewport());
        let actual: Vec<&str> = failures
            .iter()
            .map(|failure| failure.actual.as_str())
            .collect();
        assert_eq!(
            actual,
            [
                "button (unnamed) at (10,40 40x20)",
                "textinput \"Clipped\" at (700,10 40x20)",
            ]
        );
        assert_eq!(
            failures[1].expectation,
            "rule: interactive control lies inside the viewport"
        );
    }

    /// An error beside "nothing here" is a contradiction; either alone, a hidden one, or a
    /// status the app does not mark as an empty state is not.
    #[test]
    fn headings_dialogs_alerts_and_status_regions_are_named() {
        let mut unroled = node(gpui::Role::Label, Some("No notes yet"), 10., 90.);
        unroled.role = None;
        unroled.id = "notes-empty".to_owned();
        let nodes = [
            node(gpui::Role::Heading, None, 10., 10.),
            node(gpui::Role::Dialog, Some("  "), 10., 30.),
            node(gpui::Role::Status, Some("Up to date"), 10., 50.),
            // Not announced by name: never checked.
            node(gpui::Role::Label, None, 10., 70.),
            unroled,
        ];
        let failures = naming_failures(&nodes);
        let actual: Vec<(&str, &str)> = failures
            .iter()
            .map(|failure| (failure.expectation.as_str(), failure.actual.as_str()))
            .collect();
        assert_eq!(
            actual,
            [
                (
                    "rule: headings, dialogs, alerts and status regions are named",
                    "heading (unnamed) at (10,10 40x20)"
                ),
                (
                    "rule: headings, dialogs, alerts and status regions are named",
                    "dialog (unnamed) at (10,30 40x20)"
                ),
                (
                    "rule: a labelled element has a role",
                    "notes-empty \"No notes yet\""
                ),
            ]
        );
    }

    #[test]
    fn names_with_decoration_fail() {
        let nodes = [
            node(gpui::Role::Label, Some("✓ anthropics/skills"), 10., 10.),
            node(gpui::Role::Label, Some("| Name | Kind |"), 10., 30.),
            node(gpui::Role::Label, Some("**Bold** lead"), 10., 50.),
            node(gpui::Role::Label, Some("anthropics/skills"), 10., 70.),
            // Code is read as written.
            node(gpui::Role::Code, Some("# install | sh"), 10., 90.),
        ];
        let failures = naming_failures(&nodes);
        assert_eq!(failures.len(), 3, "{failures:?}");
        assert!(failures.iter().all(|failure| failure.expectation
            == "rule: accessible names carry no decoration glyphs or markup"));
    }

    #[test]
    fn an_alert_beside_an_empty_state_fails_the_frame_rules() {
        let is_empty_state = |node: &FrameNode| node.id.ends_with("-empty-state");
        let with_id = |role: gpui::Role, label: &str, id: &str| FrameNode {
            id: id.to_owned(),
            ..node(role, Some(label), 10., 10.)
        };
        let alert = with_id(gpui::Role::Alert, "Couldn't load", "list-error");
        let empty = with_id(
            gpui::Role::Status,
            "No contexts yet",
            "contexts-empty-state",
        );
        let status = with_id(gpui::Role::Status, "Updating", "refresh-status");
        let mut hidden_alert = alert.clone();
        hidden_alert.visible = false;

        let failures = contradiction_failures(&[alert.clone(), empty.clone()], is_empty_state);
        assert_eq!(
            failures,
            [Failure {
                expectation: "rule: an alert and an empty state never show together".to_owned(),
                actual: "alert \"Couldn't load\" beside status \"No contexts yet\"".to_owned(),
            }]
        );
        for fine in [
            vec![alert.clone(), status],
            vec![empty.clone()],
            vec![hidden_alert, empty.clone()],
        ] {
            assert_eq!(
                contradiction_failures(&fine, is_empty_state),
                [],
                "{fine:?}"
            );
        }
        assert_eq!(contradiction_failures(&[alert, empty], |_| false), []);
    }

    /// A button inside a card that scrolls (an Install on a Discover card), or on the same line
    /// as a row's link (a table row's ⋯), scrolls with it: cut by the window's bottom edge, it
    /// is reached the way its card or row is. A footer with no scrolling content on its line is
    /// still reported.
    #[test]
    fn a_control_inside_scrolling_content_scrolls_with_it() {
        let at = |role: gpui::Role, label: &str, x: f32, y: f32, w: f32, h: f32| FrameNode {
            bounds: Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
            ..node(role, Some(label), x, y)
        };
        let nodes = [
            at(gpui::Role::Link, "Card", 16., 700., 300., 160.),
            at(gpui::Role::Button, "Install", 240., 780., 60., 28.),
            // A table row's ⋯ on the same line as the row's name link.
            at(gpui::Role::Link, "Test Plan", 330., 790., 80., 20.),
            at(
                gpui::Role::Button,
                "More for Test Plan",
                680.,
                786.,
                28.,
                28.,
            ),
            at(gpui::Role::Button, "Footer button", 600., 785., 100., 60.),
        ];
        let actual: Vec<String> = rule_failures(&nodes, viewport())
            .into_iter()
            .map(|failure| failure.actual)
            .collect();
        assert_eq!(actual, ["button \"Footer button\" at (600,785 100x60)"]);
    }

    /// A control cut by the window's bottom edge inside a scroll area (a form at the end of a
    /// long Settings page) is reached by scrolling the area; one outside it, or running past
    /// its side, is not.
    #[test]
    fn a_control_cut_inside_a_scroll_area_is_reached_by_scrolling() {
        let at = |role: gpui::Role, label: &str, x: f32, y: f32, w: f32, h: f32| FrameNode {
            bounds: Bounds::new(point(px(x), px(y)), size(px(w), px(h))),
            ..node(role, Some(label), x, y)
        };
        let nodes = [
            at(gpui::Role::ScrollView, "Page", 260., 0., 460., 800.),
            at(gpui::Role::TextInput, "Plugin name", 320., 782., 160., 24.),
            at(gpui::Role::Button, "Too wide", 300., 782., 500., 28.),
            at(gpui::Role::Button, "Sidebar button", 10., 785., 100., 28.),
        ];
        let actual: Vec<String> = rule_failures(&nodes, viewport())
            .into_iter()
            .map(|failure| failure.actual)
            .collect();
        assert_eq!(
            actual,
            [
                "button \"Too wide\" at (300,782 500x28)",
                "button \"Sidebar button\" at (10,785 100x28)",
            ]
        );
    }

    /// A row of a scrolling collection, or a link (a card or row that opens a page), cut by the
    /// window's bottom edge is the next item of the content, as one scrolled out entirely is:
    /// scrolling reaches it. A button cut the same way, or a row running past the window's
    /// side, is a layout that does not fit.
    #[test]
    fn a_collection_row_cut_by_the_top_or_bottom_edge_is_not_a_failure() {
        let row = |role: gpui::Role, label: &str, x: f32, y: f32, width: f32| FrameNode {
            bounds: Bounds::new(point(px(x), px(y)), size(px(width), px(52.))),
            ..node(role, Some(label), x, y)
        };
        let nodes = [
            row(gpui::Role::ListBoxOption, "Last row", 0., 769., 700.),
            row(gpui::Role::ListBoxOption, "First row", 0., -20., 700.),
            row(gpui::Role::GridCell, "Last card", 16., 761., 221.),
            row(gpui::Role::Link, "Next card", 320., 765., 300.),
            row(gpui::Role::ListItem, "Last item", 0., 770., 700.),
            row(gpui::Role::Button, "Footer button", 600., 800., 100.),
            row(gpui::Role::ListBoxOption, "Too wide", 0., 100., 800.),
        ];
        let actual: Vec<String> = rule_failures(&nodes, viewport())
            .into_iter()
            .map(|failure| failure.actual)
            .collect();
        assert_eq!(
            actual,
            [
                "button \"Footer button\" at (600,800 100x52)",
                "listboxoption \"Too wide\" at (0,100 800x52)",
            ]
        );
    }
}
