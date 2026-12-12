//! State observation over GPUI windows using `gpui_base::test_support`.

use crate::action::TargetQuery;
use gpui::{App, Bounds, Pixels, Point, Window, point, px};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Roles a user can operate directly, by lowercased accesskit role name.
const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "checkbox",
    "colorwell",
    "combobox",
    "defaultbutton",
    "editablecombobox",
    "emailinput",
    "gridcell",
    "link",
    "listboxoption",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "menulistoption",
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
    "treeitem",
    "urlinput",
];

/// Focus state reported for an observed element.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FocusState {
    Focused,
    Unfocused,
    /// Native element advertises focus capability, but its focus handle was not tracked.
    BindingMissed,
    Unknown,
}

/// Which window layer currently holds keyboard focus.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ActiveWindow {
    Root,
    Sheet,
}

/// Serializable fact snapshot of one element registered via `.test_support()`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ElementNode {
    /// Last segment of `path`.
    pub id: String,
    /// Full GPUI `ElementId` path from root to this element.
    pub path: Vec<String>,
    /// Lowercased accesskit role name (`"button"`, `"searchinput"`, `"listboxoption"`, ...).
    pub role: Option<String>,
    pub label: Option<String>,
    pub description: Option<String>,
    pub placeholder: Option<String>,
    /// Native accessibility value (e.g. text input value).
    pub value: Option<String>,
    /// Logical `[x, y, width, height]` in viewport pixels.
    pub bounds: [f32; 4],
    pub visible: bool,
    pub focus: FocusState,
    pub disabled: Option<bool>,
    pub selected: Option<bool>,
    pub checked: Option<bool>,
    pub indeterminate: Option<bool>,
    pub expanded: Option<bool>,
    pub semantic_proxy: bool,
    pub interactive: bool,
}

impl ElementNode {
    /// Converts a `gpui-base` snapshot into an owned, JSON-serializable node.
    #[must_use]
    pub fn from_snapshot(node: &gpui_base::test_support::ElementSnapshot) -> Self {
        let path: Vec<String> = node.path().iter().map(ToString::to_string).collect();
        let id = path.last().cloned().unwrap_or_default();
        let role = node.role().map(role_name);
        let interactive = role
            .as_deref()
            .is_some_and(|name| INTERACTIVE_ROLES.contains(&name));
        let focus = match node.try_focused() {
            Ok(Some(true)) => FocusState::Focused,
            Ok(Some(false)) => FocusState::Unfocused,
            Ok(None) => FocusState::Unknown,
            Err(_) => FocusState::BindingMissed,
        };
        let bounds = bounds_array(node.bounds());

        Self {
            id,
            path,
            role,
            label: node.label().map(str::to_owned),
            description: node.description().map(str::to_owned),
            placeholder: node.placeholder().map(str::to_owned),
            value: node.value().map(str::to_owned),
            bounds,
            visible: node.visible(),
            focus,
            disabled: node.disabled(),
            selected: node.selected(),
            checked: node.checked(),
            indeterminate: node.indeterminate(),
            expanded: node.expanded(),
            semantic_proxy: node.is_semantic_proxy(),
            interactive,
        }
    }

    /// Logical center point of this element's bounding box.
    #[must_use]
    pub const fn center(&self) -> Point<Pixels> {
        point(
            px(self.bounds[2].mul_add(0.5, self.bounds[0])),
            px(self.bounds[3].mul_add(0.5, self.bounds[1])),
        )
    }

    /// Whether this node matches a semantic [`TargetQuery`].
    #[must_use]
    pub fn matches(&self, query: &TargetQuery) -> bool {
        if !self.visible {
            return false;
        }
        if let Some(id) = &query.id
            && &self.id != id
        {
            return false;
        }
        if let Some(role) = &query.role {
            let Some(actual) = self.role.as_deref() else {
                return false;
            };
            if !role_matches(role, actual) {
                return false;
            }
        }
        if let Some(label) = &query.label
            && self.label.as_deref() != Some(label.as_str())
        {
            return false;
        }
        true
    }
}

/// Serializable fact snapshot of one painted text run from `gpui_base::test_support::texts`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextNode {
    pub path: Vec<String>,
    pub text: String,
    pub bounds: [f32; 4],
    pub visible: bool,
    pub alternative: bool,
}

impl TextNode {
    /// Converts a `gpui-base` text snapshot into an owned, JSON-serializable node.
    #[must_use]
    pub fn from_snapshot(node: &gpui_base::test_support::TextSnapshot) -> Self {
        Self {
            path: node.path().iter().map(ToString::to_string).collect(),
            text: node.text().to_owned(),
            bounds: bounds_array(node.bounds()),
            visible: node.visible(),
            alternative: node.is_alternative(),
        }
    }
}

/// Complete observed state of a GPUI session after a step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Observation {
    pub viewport: [f32; 2],
    pub active_window: ActiveWindow,
    pub sheet_depth: usize,
    pub settled: bool,
    pub elements: Vec<ElementNode>,
    pub texts: Vec<TextNode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<Value>,
}

/// Reads all observed elements and painted texts from `window`.
#[must_use]
pub fn read_window(
    window: &Window,
    active_window: ActiveWindow,
    sheet_depth: usize,
    settled: bool,
    app_extra: Option<Value>,
) -> Observation {
    let viewport_size = window.viewport_size();
    let elements = gpui_base::test_support::snapshots(window)
        .iter()
        .map(ElementNode::from_snapshot)
        .collect();
    let texts = gpui_base::test_support::texts(window)
        .iter()
        .map(TextNode::from_snapshot)
        .collect();
    Observation {
        viewport: [
            f32::from(viewport_size.width),
            f32::from(viewport_size.height),
        ],
        active_window,
        sheet_depth,
        settled,
        elements,
        texts,
        app: app_extra,
    }
}

/// Reads only the element nodes currently registered on `window`.
#[must_use]
pub fn read_elements(window: &Window) -> Vec<ElementNode> {
    gpui_base::test_support::snapshots(window)
        .iter()
        .map(ElementNode::from_snapshot)
        .collect()
}

/// Reads `window`'s active layer (`Root` vs `Sheet`) and sheet count relative to `root`.
#[must_use]
pub fn sheet_info(
    root: gpui::AnyWindowHandle,
    cx: &App,
) -> (gpui::AnyWindowHandle, ActiveWindow, usize) {
    let topmost = cx.topmost_sheet(root);
    let depth = cx.sheets_above(root).count();
    let active = if topmost == root {
        ActiveWindow::Root
    } else {
        ActiveWindow::Sheet
    };
    (topmost, active, depth)
}

#[must_use]
fn role_name(role: gpui::Role) -> String {
    format!("{role:?}").to_lowercase()
}

#[must_use]
fn bounds_array(bounds: Bounds<Pixels>) -> [f32; 4] {
    [
        f32::from(bounds.origin.x),
        f32::from(bounds.origin.y),
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
    ]
}

/// Matches either an ARIA-style alias (`"button"`, `"textbox"`, `"listitem"`, ...) or an exact
/// lowercased accesskit role name (`"searchinput"`, `"listboxoption"`, ...).
#[must_use]
fn role_matches(query: &str, actual: &str) -> bool {
    let query = query.to_ascii_lowercase();
    if query == actual {
        return true;
    }
    match query.as_str() {
        "button" => matches!(actual, "button" | "defaultbutton"),
        "textbox" => matches!(
            actual,
            "textinput"
                | "searchinput"
                | "multilinetextinput"
                | "emailinput"
                | "passwordinput"
                | "numberinput"
                | "phonenumberinput"
                | "urlinput"
                | "editablecombobox"
        ),
        "listitem" => matches!(actual, "listitem" | "listboxoption" | "treeitem"),
        "checkbox" => matches!(actual, "checkbox" | "menuitemcheckbox"),
        "radio" => matches!(actual, "radiobutton" | "menuitemradio"),
        "menuitem" => matches!(actual, "menuitem" | "menuitemcheckbox" | "menuitemradio"),
        "combobox" => matches!(actual, "combobox" | "editablecombobox"),
        "option" => matches!(actual, "listboxoption" | "menulistoption"),
        _ => false,
    }
}
