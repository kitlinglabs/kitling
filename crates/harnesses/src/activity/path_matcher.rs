//! Path-boundary and agent-name matching of transcript evidence against Library Resources.

use super::ActivityResource;
use std::collections::HashMap;

pub fn path_boundary(value: Option<char>) -> bool {
    value.is_none_or(|value| {
        value.is_whitespace()
            || matches!(
                value,
                '\'' | '"' | '`' | ';' | '|' | '&' | '(' | ')' | '<' | '>'
            )
    })
}

pub(super) fn path_prefix_boundary(value: Option<char>) -> bool {
    path_boundary(value) || matches!(value, Some('=' | ':'))
}

#[derive(Debug, Default)]
pub(super) struct PathMatcherNode {
    edges: Vec<(u8, usize)>,
    resource_indices: Vec<usize>,
}

impl PathMatcherNode {
    fn child(&self, byte: u8) -> Option<usize> {
        self.edges
            .binary_search_by_key(&byte, |(edge, _)| *edge)
            .ok()
            .map(|index| self.edges[index].1)
    }
}

#[derive(Debug)]
pub(super) struct ActivityPathMatcher<'a> {
    resources: &'a [ActivityResource],
    nodes: Vec<PathMatcherNode>,
}

impl<'a> ActivityPathMatcher<'a> {
    pub(super) fn new(resources: &'a [ActivityResource]) -> Self {
        let mut matcher = Self {
            resources,
            nodes: vec![PathMatcherNode::default()],
        };
        for (resource_index, resource) in resources.iter().enumerate() {
            for path in resource
                .native_paths
                .iter()
                .filter_map(|path| path.to_str())
            {
                if !path.is_empty() {
                    matcher.insert(path.as_bytes(), resource_index);
                }
            }
        }
        matcher
    }

    fn insert(&mut self, path: &[u8], resource_index: usize) {
        let mut node_index = 0;
        for &byte in path {
            let edge = self.nodes[node_index]
                .edges
                .binary_search_by_key(&byte, |(edge, _)| *edge);
            node_index = match edge {
                Ok(edge_index) => self.nodes[node_index].edges[edge_index].1,
                Err(edge_index) => {
                    let child_index = self.nodes.len();
                    self.nodes.push(PathMatcherNode::default());
                    self.nodes[node_index]
                        .edges
                        .insert(edge_index, (byte, child_index));
                    child_index
                }
            };
        }
        let matches = &mut self.nodes[node_index].resource_indices;
        if !matches.contains(&resource_index) {
            matches.push(resource_index);
        }
    }

    pub(super) fn matched_resource(&self, input: &str) -> Option<&'a str> {
        let bytes = input.as_bytes();
        let mut matched_resource_index = None;
        for (start, _) in input.char_indices() {
            let Some(mut node_index) = self.nodes[0].child(bytes[start]) else {
                continue;
            };
            if !path_prefix_boundary(input[..start].chars().next_back()) {
                continue;
            }
            let mut end = start + 1;
            loop {
                if !self.nodes[node_index].resource_indices.is_empty()
                    && path_boundary(input[end..].chars().next())
                {
                    for &resource_index in &self.nodes[node_index].resource_indices {
                        if matched_resource_index.is_some_and(|matched| matched != resource_index) {
                            return None;
                        }
                        matched_resource_index = Some(resource_index);
                    }
                }
                let Some(&byte) = bytes.get(end) else {
                    break;
                };
                let Some(child_index) = self.nodes[node_index].child(byte) else {
                    break;
                };
                node_index = child_index;
                end += 1;
            }
        }
        matched_resource_index.map(|index| self.resources[index].resource_key.as_str())
    }
}

/// Exact name matching for harnesses that name Resources rather than give their path: agents a
/// harness invokes by name, and Skills a harness lists by name.
///
/// A name registered by more than one Resource is ambiguous and matches nothing.
#[derive(Debug, Default)]
pub(super) struct NameMatcher<'a> {
    resources: HashMap<&'a str, Option<&'a str>>,
}

impl<'a> NameMatcher<'a> {
    /// Matches [`ActivityResource::agent_names`].
    pub(super) fn agents(resources: &'a [ActivityResource]) -> Self {
        Self::new(resources, |resource| &resource.agent_names)
    }

    /// Matches [`ActivityResource::skill_names`].
    pub(super) fn skills(resources: &'a [ActivityResource]) -> Self {
        Self::new(resources, |resource| &resource.skill_names)
    }

    fn new(
        resources: &'a [ActivityResource],
        names: impl Fn(&'a ActivityResource) -> &'a [String],
    ) -> Self {
        let mut matcher = HashMap::new();
        for resource in resources {
            for name in names(resource).iter().filter(|name| !name.is_empty()) {
                matcher
                    .entry(name.as_str())
                    .and_modify(|existing: &mut Option<&'a str>| {
                        if *existing != Some(resource.resource_key.as_str()) {
                            *existing = None;
                        }
                    })
                    .or_insert(Some(resource.resource_key.as_str()));
            }
        }
        Self { resources: matcher }
    }

    pub(super) fn matched_resource(&self, name: &str) -> Option<&'a str> {
        self.resources.get(name).copied().flatten()
    }
}
