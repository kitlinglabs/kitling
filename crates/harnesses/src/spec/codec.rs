//! Format codecs for the native file formats that need code rather than data.
//!
//! Specs name a codec by id. Every codec renders ordered metadata fields plus an optional body,
//! extracts the instruction body and metadata from native bytes, and merges Kitling-owned fields
//! into an existing file while preserving everything it does not own.

use std::fmt::Write as _;

use crate::spec::policy::shared::frontmatter_body;
use domain::skill_frontmatter::{
    decode_yaml_scalar, set_frontmatter_field, split_skill_frontmatter, yaml_scalar,
};

/// Copies the document body verbatim.
pub const PASSTHROUGH: &str = "passthrough";
/// Markdown with a YAML frontmatter header.
pub const MARKDOWN_FRONTMATTER: &str = "markdown-frontmatter";
/// Flat TOML key/value documents such as Codex custom agents.
pub const TOML: &str = "toml";
/// Line-oriented YAML with `section.key` fields, such as Codex `agents/openai.yaml`.
pub const YAML_SECTIONS: &str = "yaml-sections";

/// One rendered metadata field.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Field<'a> {
    pub key: &'a str,
    /// `None` removes the key when merging.
    pub value: Option<String>,
    /// Insert the value verbatim instead of escaping it for the format.
    pub raw: bool,
}

/// Code for one native document format.
pub trait FormatCodec: Send + Sync {
    /// Stable codec id referenced by specs.
    fn id(&self) -> &'static str;

    /// Renders ordered fields and an optional body into a new native document.
    fn render(&self, fields: &[Field<'_>], body: Option<&str>) -> String;

    /// Extracts the instruction body; `body_key` names the field carrying it for formats without
    /// a separate body section.
    fn parse_body(&self, content: &str, body_key: Option<&str>) -> String;

    /// Returns every value recorded for `key`, in document order.
    fn metadata_values(&self, content: &str, key: &str) -> Vec<String>;

    /// Sets `fields` in `existing` while preserving unknown content.
    fn merge_preserving_unknown(&self, existing: &str, fields: &[Field<'_>]) -> String;
}

/// Returns the codec registered under `id`.
#[must_use]
pub fn codec(id: &str) -> Option<&'static dyn FormatCodec> {
    match id {
        PASSTHROUGH => Some(&Passthrough),
        MARKDOWN_FRONTMATTER => Some(&MarkdownFrontmatter),
        TOML => Some(&Toml),
        YAML_SECTIONS => Some(&YamlSections),
        _ => None,
    }
}

/// Returns the codec registered under `id`, falling back to passthrough.
///
/// Spec validation rejects unknown codec ids, so the fallback only guards unvalidated input.
#[must_use]
pub fn codec_or_passthrough(id: &str) -> &'static dyn FormatCodec {
    codec(id).unwrap_or(&Passthrough)
}

struct Passthrough;

impl FormatCodec for Passthrough {
    fn id(&self) -> &'static str {
        PASSTHROUGH
    }

    fn render(&self, _fields: &[Field<'_>], body: Option<&str>) -> String {
        body.unwrap_or_default().to_owned()
    }

    fn parse_body(&self, content: &str, _body_key: Option<&str>) -> String {
        content.trim().to_owned()
    }

    fn metadata_values(&self, _content: &str, _key: &str) -> Vec<String> {
        Vec::new()
    }

    fn merge_preserving_unknown(&self, existing: &str, _fields: &[Field<'_>]) -> String {
        existing.to_owned()
    }
}

struct MarkdownFrontmatter;

fn yaml_value(field: &Field<'_>) -> Option<String> {
    field.value.as_ref().map(|value| {
        if field.raw {
            value.clone()
        } else {
            yaml_scalar(value)
        }
    })
}

impl FormatCodec for MarkdownFrontmatter {
    fn id(&self) -> &'static str {
        MARKDOWN_FRONTMATTER
    }

    fn render(&self, fields: &[Field<'_>], body: Option<&str>) -> String {
        let header = fields
            .iter()
            .filter_map(|field| yaml_value(field).map(|value| format!("{}: {value}", field.key)))
            .collect::<Vec<_>>()
            .join("\n");
        format!("---\n{header}\n---\n\n{}\n", body.unwrap_or_default())
    }

    fn parse_body(&self, content: &str, _body_key: Option<&str>) -> String {
        frontmatter_body(content)
    }

    fn metadata_values(&self, content: &str, key: &str) -> Vec<String> {
        let Some((header, _)) = split_skill_frontmatter(content) else {
            return Vec::new();
        };
        let prefix = format!("{key}:");
        header
            .iter()
            .filter_map(|line| line.trim_start().strip_prefix(&prefix))
            .map(decode_yaml_scalar)
            .collect()
    }

    fn merge_preserving_unknown(&self, existing: &str, fields: &[Field<'_>]) -> String {
        let (mut header, body) =
            split_skill_frontmatter(existing).unwrap_or_else(|| (Vec::new(), existing.to_owned()));
        for field in fields {
            set_frontmatter_field(&mut header, field.key, yaml_value(field).as_deref());
        }
        if header.is_empty() {
            return existing.to_owned();
        }
        format!("---\n{}\n---\n\n{}\n", header.join("\n"), body.trim())
    }
}

struct Toml;

/// Renders a TOML basic string. JSON string escapes are a subset of TOML's, except that JSON
/// leaves U+007F (DEL) raw while TOML rejects it, so DEL is escaped explicitly.
fn toml_string(value: &str) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "\"\"".to_owned())
        .replace('\u{7f}', "\\u007F")
}

fn toml_value(field: &Field<'_>) -> Option<String> {
    field.value.as_ref().map(|value| {
        if field.raw {
            value.clone()
        } else {
            toml_string(value)
        }
    })
}

/// Parses a complete TOML document. `str::parse::<toml::Value>` would parse a single value in
/// `toml` 0.9, so documents must go through [`toml::Table`].
fn toml_document(content: &str) -> Option<toml::Table> {
    toml::from_str::<toml::Table>(content).ok()
}

impl FormatCodec for Toml {
    fn id(&self) -> &'static str {
        TOML
    }

    fn render(&self, fields: &[Field<'_>], _body: Option<&str>) -> String {
        fields
            .iter()
            .filter_map(|field| toml_value(field).map(|value| format!("{} = {value}\n", field.key)))
            .collect()
    }

    /// Parses `content` as a whole TOML document and returns the string at `body_key`. A missing
    /// key, a non-string value, or a document that is not valid TOML falls back to the trimmed
    /// text so a hand-edited file still yields something reviewable.
    fn parse_body(&self, content: &str, body_key: Option<&str>) -> String {
        if let Some(key) = body_key
            && let Some(body) = toml_document(content)
                .as_ref()
                .and_then(|document| document.get(key))
                .and_then(toml::Value::as_str)
        {
            return body.to_owned();
        }
        content.trim().to_owned()
    }

    fn metadata_values(&self, content: &str, key: &str) -> Vec<String> {
        toml_document(content)
            .as_ref()
            .and_then(|document| document.get(key))
            .and_then(toml::Value::as_str)
            .map(ToOwned::to_owned)
            .into_iter()
            .collect()
    }

    fn merge_preserving_unknown(&self, existing: &str, fields: &[Field<'_>]) -> String {
        let mut lines = existing.lines().map(ToOwned::to_owned).collect::<Vec<_>>();
        for field in fields {
            let position = lines.iter().position(|line| {
                line.split_once('=')
                    .is_some_and(|(key, _)| key.trim() == field.key)
            });
            match (position, toml_value(field)) {
                (Some(index), Some(value)) => lines[index] = format!("{} = {value}", field.key),
                (Some(index), None) => {
                    lines.remove(index);
                }
                (None, Some(value)) => lines.push(format!("{} = {value}", field.key)),
                (None, None) => {}
            }
        }
        let mut merged = lines.join("\n");
        merged.push('\n');
        merged
    }
}

struct YamlSections;

fn split_section_key(key: &str) -> (Option<&str>, &str) {
    key.split_once('.')
        .map_or((None, key), |(section, leaf)| (Some(section), leaf))
}

impl FormatCodec for YamlSections {
    fn id(&self) -> &'static str {
        YAML_SECTIONS
    }

    fn render(&self, fields: &[Field<'_>], _body: Option<&str>) -> String {
        let mut rendered = String::new();
        let mut open_section: Option<&str> = None;
        for field in fields {
            let Some(value) = yaml_value(field) else {
                continue;
            };
            match split_section_key(field.key) {
                (Some(section), leaf) => {
                    if open_section != Some(section) {
                        let _ = writeln!(rendered, "{section}:");
                        open_section = Some(section);
                    }
                    let _ = writeln!(rendered, "  {leaf}: {value}");
                }
                (None, key) => {
                    open_section = None;
                    let _ = writeln!(rendered, "{key}: {value}");
                }
            }
        }
        rendered
    }

    fn parse_body(&self, content: &str, _body_key: Option<&str>) -> String {
        content.trim().to_owned()
    }

    /// Deliberately loose: any line whose trimmed text starts with the leaf key counts, which
    /// matches how the native harness tolerates hand-edited files.
    fn metadata_values(&self, content: &str, key: &str) -> Vec<String> {
        let prefix = format!("{}:", split_section_key(key).1);
        content
            .lines()
            .filter_map(|line| line.trim().strip_prefix(&prefix))
            .map(|value| value.trim().to_owned())
            .collect()
    }

    fn merge_preserving_unknown(&self, existing: &str, fields: &[Field<'_>]) -> String {
        let mut merged = existing.to_owned();
        for field in fields {
            let Some(value) = yaml_value(field) else {
                continue;
            };
            let (section, leaf) = split_section_key(field.key);
            merged = set_section_value(&merged, section.unwrap_or_default(), leaf, &value);
        }
        merged
    }
}

/// Sets `section.leaf` in line-oriented YAML, preserving comments, ordering, and unknown keys.
fn set_section_value(content: &str, section: &str, leaf: &str, value: &str) -> String {
    let mut lines = content.lines().map(ToOwned::to_owned).collect::<Vec<_>>();
    let header = format!("{section}:");
    let header_with_space = format!("{section}: ");
    let field_prefix = format!("{leaf}:");
    let section_index = lines
        .iter()
        .position(|line| *line == header || *line == header_with_space);
    if let Some(section_index) = section_index {
        let section_end = lines[section_index + 1..]
            .iter()
            .position(|line| {
                !line.is_empty()
                    && !line.starts_with([' ', '\t'])
                    && !line.trim_start().starts_with('#')
            })
            .map_or(lines.len(), |offset| section_index + 1 + offset);
        if let Some(field_index) = (section_index + 1..section_end)
            .find(|index| lines[*index].trim_start().starts_with(&field_prefix))
        {
            let indentation = &lines[field_index]
                [..lines[field_index].len() - lines[field_index].trim_start().len()];
            lines[field_index] = format!("{indentation}{leaf}: {value}");
        } else {
            lines.insert(section_index + 1, format!("  {leaf}: {value}"));
        }
    } else {
        if lines.last().is_some_and(|line| !line.is_empty()) {
            lines.push(String::new());
        }
        lines.push(header);
        lines.push(format!("  {leaf}: {value}"));
    }
    let mut result = lines.join("\n");
    if content.ends_with('\n') || !result.is_empty() {
        result.push('\n');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field<'a>(key: &'a str, value: &str, raw: bool) -> Field<'a> {
        Field {
            key,
            value: Some(value.to_owned()),
            raw,
        }
    }

    #[test]
    fn every_registered_codec_reports_its_own_id() {
        for id in [PASSTHROUGH, MARKDOWN_FRONTMATTER, TOML, YAML_SECTIONS] {
            assert_eq!(codec(id).map(FormatCodec::id), Some(id));
        }
        assert!(codec("unknown").is_none());
    }

    #[test]
    fn markdown_escapes_values_but_not_raw_fields() {
        let rendered = MarkdownFrontmatter.render(
            &[
                field("description", "a: b", false),
                field("flag", "true", true),
            ],
            Some("Body"),
        );
        assert_eq!(
            rendered,
            "---\ndescription: \"a: b\"\nflag: true\n---\n\nBody\n"
        );
        assert_eq!(MarkdownFrontmatter.parse_body(&rendered, None), "Body");
        assert_eq!(
            MarkdownFrontmatter.metadata_values(&rendered, "description"),
            vec!["a: b".to_owned()]
        );
    }

    #[test]
    fn yaml_sections_merge_preserves_unknown_lines() {
        let merged = YamlSections.merge_preserving_unknown(
            "interface:\n  name: x\npolicy:\n  # keep\n  other: 1\n",
            &[field("policy.allow_implicit_invocation", "false", true)],
        );
        assert_eq!(
            merged,
            "interface:\n  name: x\npolicy:\n  allow_implicit_invocation: false\n  # keep\n  other: 1\n"
        );
        assert_eq!(
            YamlSections.metadata_values(&merged, "policy.allow_implicit_invocation"),
            vec!["false".to_owned()]
        );
    }

    #[test]
    fn toml_round_trips_the_body_field_and_merges_by_key() {
        let rendered = Toml.render(
            &[
                field("name", "a_b", false),
                field("developer_instructions", "Do \u{7f}", false),
            ],
            None,
        );
        assert_eq!(
            rendered,
            "name = \"a_b\"\ndeveloper_instructions = \"Do \\u007F\"\n"
        );
        assert_eq!(
            Toml.parse_body(&rendered, Some("developer_instructions")),
            "Do \u{7f}"
        );
        assert_eq!(
            Toml.metadata_values(&rendered, "name"),
            vec!["a_b".to_owned()]
        );
        let merged = Toml.merge_preserving_unknown(
            "# comment\nname = \"old\"\nextra = 1\n",
            &[field("name", "new", false)],
        );
        assert_eq!(merged, "# comment\nname = \"new\"\nextra = 1\n");
    }

    #[test]
    fn toml_parses_a_whole_agent_document_rather_than_a_single_value() {
        let document = "name = \"reviewer\"\n\
                        developer_instructions = \"\"\"\nLine one.\nLine two.\"\"\"\n\n\
                        [mcp_servers.docs]\ncommand = \"docs\"\n";
        assert_eq!(
            Toml.parse_body(document, Some("developer_instructions")),
            "Line one.\nLine two."
        );
        assert_eq!(
            Toml.metadata_values(document, "name"),
            vec!["reviewer".to_owned()]
        );
        // A missing key, a non-string value, or malformed TOML fall back to the trimmed document.
        assert_eq!(Toml.parse_body(document, Some("absent")), document.trim());
        assert_eq!(
            Toml.parse_body(
                "developer_instructions = 3\n",
                Some("developer_instructions")
            ),
            "developer_instructions = 3"
        );
        assert_eq!(
            Toml.parse_body("not toml = = \n", Some("developer_instructions")),
            "not toml = ="
        );
        assert!(Toml.metadata_values("not toml = =", "name").is_empty());
    }
}
