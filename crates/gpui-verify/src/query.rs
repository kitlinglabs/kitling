//! Queries over a frame's accessibility nodes: which role names a scenario may use, how a query
//! matches a node, and the `nearest:` candidates a failure suggests.

use crate::frame::FrameNode;
use serde::{Deserialize, Serialize};
use std::fmt;

const NEAREST_LIMIT: usize = 3;

/// A role a query matches. The ARIA-style names match every GPUI role an agent would call by
/// that name; any lowercased accesskit role name (`listboxoption`, `label`) matches that
/// role alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum RoleName {
    Button,
    Textbox,
    Listitem,
    Heading,
    Link,
    Checkbox,
    Radio,
    Tab,
    Menuitem,
    Switch,
    Combobox,
    Option,
    /// One accesskit role, by its lowercased name.
    Native(gpui::Role),
}

/// Each ARIA-style name with the GPUI roles it matches.
const ARIA_ROLES: &[(&str, RoleName, &[gpui::Role])] = {
    use gpui::Role;
    &[
        (
            "button",
            RoleName::Button,
            &[Role::Button, Role::DefaultButton],
        ),
        (
            "textbox",
            RoleName::Textbox,
            &[
                Role::TextInput,
                Role::SearchInput,
                Role::MultilineTextInput,
                Role::EmailInput,
                Role::PasswordInput,
                Role::NumberInput,
                Role::PhoneNumberInput,
                Role::UrlInput,
                Role::EditableComboBox,
            ],
        ),
        (
            "listitem",
            RoleName::Listitem,
            &[Role::ListItem, Role::ListBoxOption],
        ),
        ("heading", RoleName::Heading, &[Role::Heading]),
        ("link", RoleName::Link, &[Role::Link]),
        (
            "checkbox",
            RoleName::Checkbox,
            &[Role::CheckBox, Role::MenuItemCheckBox],
        ),
        (
            "radio",
            RoleName::Radio,
            &[Role::RadioButton, Role::MenuItemRadio],
        ),
        ("tab", RoleName::Tab, &[Role::Tab]),
        (
            "menuitem",
            RoleName::Menuitem,
            &[Role::MenuItem, Role::MenuItemCheckBox, Role::MenuItemRadio],
        ),
        ("switch", RoleName::Switch, &[Role::Switch]),
        (
            "combobox",
            RoleName::Combobox,
            &[Role::ComboBox, Role::EditableComboBox],
        ),
        (
            "option",
            RoleName::Option,
            &[Role::ListBoxOption, Role::MenuListOption],
        ),
    ]
};

/// The lowercased accesskit name of `role`, as reports name it (`listboxoption`, `textinput`).
#[must_use]
pub fn native_name(role: gpui::Role) -> String {
    format!("{role:?}").to_lowercase()
}

/// A role name that is neither an ARIA-style name nor an accesskit role.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error(
    "unknown role {0:?}; use one of button, textbox, listitem, heading, link, checkbox, radio, \
     tab, menuitem, switch, combobox, option, or a lowercased accesskit role such as \
     listboxoption, textinput, label, or image"
)]
pub struct UnknownRole(String);

impl TryFrom<String> for RoleName {
    type Error = UnknownRole;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if let Some((_, name, _)) = ARIA_ROLES.iter().find(|(text, _, _)| *text == value) {
            return Ok(*name);
        }
        (0..=u8::MAX)
            .filter_map(gpui::Role::n)
            .find(|role| native_name(*role) == value)
            .map(Self::Native)
            .ok_or(UnknownRole(value))
    }
}

impl From<RoleName> for String {
    fn from(role: RoleName) -> Self {
        role.to_string()
    }
}

impl fmt::Display for RoleName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Self::Native(role) = self {
            return f.write_str(&native_name(*role));
        }
        let name = ARIA_ROLES
            .iter()
            .find(|(_, name, _)| name == self)
            .map_or("unknown", |(text, _, _)| text);
        f.write_str(name)
    }
}

impl RoleName {
    #[must_use]
    pub fn matches(self, role: gpui::Role) -> bool {
        match self {
            Self::Native(native) => native == role,
            aria => ARIA_ROLES
                .iter()
                .find(|(_, name, _)| *name == aria)
                .is_some_and(|(_, _, roles)| roles.contains(&role)),
        }
    }
}

/// Which nodes a query names.
///
/// Every given field must match: `role` by [`RoleName::matches`],
/// `name` the accessible label exactly (case-sensitive), `id` the last element id of the node's
/// path. Only painted nodes match.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RawQuery")]
pub struct Query {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<RoleName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawQuery {
    role: Option<RoleName>,
    name: Option<String>,
    id: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("a query needs at least one of `role`, `name`, or `id`")]
pub struct EmptyQuery;

impl TryFrom<RawQuery> for Query {
    type Error = EmptyQuery;

    fn try_from(raw: RawQuery) -> Result<Self, Self::Error> {
        if raw.role.is_none() && raw.name.is_none() && raw.id.is_none() {
            return Err(EmptyQuery);
        }
        Ok(Self {
            role: raw.role,
            name: raw.name,
            id: raw.id,
        })
    }
}

impl Query {
    #[must_use]
    pub fn role(role: RoleName) -> Self {
        Self {
            role: Some(role),
            ..Self::default()
        }
    }

    pub fn name(name: impl Into<String>) -> Self {
        Self {
            name: Some(name.into()),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn id(id: impl Into<String>) -> Self {
        Self {
            id: Some(id.into()),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// A button by its label (the ARIA-style `button`).
    pub fn button(name: impl Into<String>) -> Self {
        Self::role(RoleName::Button).named(name)
    }

    /// A heading by its text (the ARIA-style `heading`).
    pub fn heading(name: impl Into<String>) -> Self {
        Self::role(RoleName::Heading).named(name)
    }

    /// A status message by its text (accesskit's `status`).
    pub fn status(name: impl Into<String>) -> Self {
        Self::role(RoleName::Native(gpui::Role::Status)).named(name)
    }

    #[must_use]
    pub fn matches(&self, node: &FrameNode) -> bool {
        node.visible
            && self
                .role
                .is_none_or(|role| node.role.is_some_and(|actual| role.matches(actual)))
            && self
                .name
                .as_deref()
                .is_none_or(|name| node.label.as_deref() == Some(name))
            && self.id.as_deref().is_none_or(|id| node.id == id)
    }

    #[must_use]
    pub fn find<'a>(&self, nodes: &'a [FrameNode]) -> Vec<&'a FrameNode> {
        let mut found: Vec<&FrameNode> = nodes.iter().filter(|node| self.matches(node)).collect();
        found.sort_by(|a, b| a.reading_order(b));
        found
    }

    /// Up to three painted nodes closest to what this query names, for a failure's `nearest:`:
    /// nodes with the query's role (any role when it gives none) ranked by how few edits turn
    /// their label (or id, for an id-only query) into the queried one.
    #[must_use]
    pub fn nearest(&self, nodes: &[FrameNode]) -> Vec<String> {
        let same_role = |node: &&FrameNode| {
            self.role
                .is_none_or(|role| node.role.is_some_and(|actual| role.matches(actual)))
        };
        let target = self.name.as_deref().or(self.id.as_deref());
        let key = |node: &FrameNode| -> Option<String> {
            if self.name.is_some() || self.id.is_none() {
                node.label.clone()
            } else {
                Some(node.id.clone())
            }
        };
        let mut candidates: Vec<(usize, &FrameNode)> = nodes
            .iter()
            .filter(|node| node.visible)
            .filter(same_role)
            .filter(|node| !self.matches(node))
            .filter_map(|node| {
                let key = key(node)?;
                Some((target.map_or(0, |target| edit_distance(&key, target)), node))
            })
            .collect();
        candidates.sort_by(|(a_distance, a), (b_distance, b)| {
            a_distance.cmp(b_distance).then_with(|| a.reading_order(b))
        });
        let mut nearest: Vec<String> = Vec::new();
        for (_, node) in candidates {
            let described = node.describe();
            if !nearest.contains(&described) {
                nearest.push(described);
            }
            if nearest.len() == NEAREST_LIMIT {
                break;
            }
        }
        nearest
    }
}

impl fmt::Display for Query {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if let Some(role) = self.role {
            parts.push(role.to_string());
        }
        if let Some(name) = &self.name {
            parts.push(format!("{name:?}"));
        }
        if let Some(id) = &self.id {
            parts.push(format!("#{id}"));
        }
        f.write_str(&parts.join(" "))
    }
}

#[must_use]
pub fn with_nearest(actual: &str, nearest: &[String]) -> String {
    if nearest.is_empty() {
        actual.to_owned()
    } else {
        format!("{actual}; nearest: {}", nearest.join(", "))
    }
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, a_char) in a.chars().enumerate() {
        let mut current = vec![i + 1];
        for (j, b_char) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(a_char != *b_char);
            current.push(substitution.min(previous[j + 1] + 1).min(current[j] + 1));
        }
        previous = current;
    }
    previous[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Focus, FrameNode};
    use gpui::{Bounds, point, px, size};

    fn node(role: gpui::Role, label: &str, y: f32) -> FrameNode {
        FrameNode {
            role: Some(role),
            label: Some(label.to_owned()),
            id: label.to_lowercase().replace(' ', "-"),
            bounds: Bounds::new(point(px(0.), px(y)), size(px(10.), px(10.))),
            visible: true,
            focus: Focus::Unknown,
            disabled: None,
            selected: None,
        }
    }

    fn query(json: &str) -> Query {
        serde_json::from_str(json).unwrap_or_else(|error| panic!("{json}: {error}"))
    }

    #[test]
    fn aria_names_cover_the_gpui_roles_agents_mean_and_native_names_one_role() {
        let textbox = query(r#"{"role":"textbox"}"#);
        assert!(textbox.matches(&node(gpui::Role::TextInput, "Search", 0.)));
        assert!(textbox.matches(&node(gpui::Role::SearchInput, "Search", 0.)));
        assert!(!textbox.matches(&node(gpui::Role::Button, "Search", 0.)));
        let row = node(gpui::Role::ListBoxOption, "Code Review", 0.);
        assert!(query(r#"{"role":"listitem"}"#).matches(&row));
        assert!(query(r#"{"role":"option"}"#).matches(&row));
        assert!(query(r#"{"role":"listboxoption"}"#).matches(&row));
        assert!(!query(r#"{"role":"treeitem"}"#).matches(&row));
        assert_eq!(
            RoleName::try_from("label".to_owned()),
            Ok(RoleName::Native(gpui::Role::Label))
        );
        // Names round-trip through their written form.
        for name in ["button", "textbox", "listitem", "listboxoption", "label"] {
            let role = RoleName::try_from(name.to_owned())
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(role.to_string(), name);
        }
        let error = RoleName::try_from("textfield".to_owned())
            .err()
            .map_or_default(|error| error.to_string());
        assert!(
            error.contains("textbox") && error.contains("listboxoption"),
            "{error}"
        );
    }

    #[test]
    fn names_and_ids_match_exactly_and_only_painted_nodes_match() {
        let mut hidden = node(gpui::Role::Button, "Add", 0.);
        hidden.visible = false;
        let add = node(gpui::Role::Button, "Add", 0.);
        assert!(query(r#"{"name":"Add"}"#).matches(&add));
        assert!(!query(r#"{"name":"add"}"#).matches(&add));
        assert!(!query(r#"{"name":"Ad"}"#).matches(&add));
        assert!(query(r#"{"id":"add"}"#).matches(&add));
        assert!(!query(r#"{"name":"Add"}"#).matches(&hidden));
    }

    #[test]
    fn nearest_prefers_the_same_role_and_the_closest_label() {
        let nodes = [
            node(gpui::Role::Button, "Add skill", 0.),
            node(gpui::Role::Button, "Settings", 10.),
            node(gpui::Role::Heading, "Add", 20.),
            node(gpui::Role::Button, "Ad", 30.),
        ];
        assert_eq!(
            query(r#"{"role":"button","name":"Add"}"#).nearest(&nodes),
            [
                "button \"Ad\"",
                "button \"Add skill\"",
                "button \"Settings\""
            ]
        );
        assert_eq!(
            with_nearest(
                "absent",
                &query(r#"{"name":"Ad skill"}"#).nearest(&nodes)[..1]
            ),
            "absent; nearest: button \"Add skill\""
        );
        assert_eq!(
            query(r#"{"role":"checkbox"}"#).nearest(&nodes),
            Vec::<String>::new()
        );
    }

    #[test]
    fn queries_describe_themselves() {
        assert_eq!(
            query(r#"{"role":"button","name":"Add","id":"add"}"#).to_string(),
            "button \"Add\" #add"
        );
        assert_eq!(Query::name("Save").to_string(), "\"Save\"");
    }

    #[test]
    fn shorthands_build_the_queries_scenarios_write_out() {
        assert_eq!(
            query(r#"{"role":"button","name":"Add","id":"add"}"#),
            Query::button("Add").with_id("add")
        );
        assert_eq!(
            query(r#"{"role":"heading","name":"Usage"}"#),
            Query::heading("Usage")
        );
        assert_eq!(
            query(r#"{"role":"status","name":"Saved"}"#),
            Query::status("Saved")
        );
        assert_eq!(query(r#"{"id":"add"}"#), Query::id("add"));
    }

    #[test]
    fn edit_distance_counts_single_character_edits() {
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(edit_distance("", "abc"), 3);
        assert_eq!(edit_distance("same", "same"), 0);
    }
}
