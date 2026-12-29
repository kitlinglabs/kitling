//! Format codecs for the native file formats that need code rather than data.
//!
//! Specs name a codec by id. Every codec renders ordered metadata fields plus an optional body,
//! extracts the instruction body and metadata from native bytes, and merges Kitling-owned fields
//! into an existing file while preserving everything it does not own.

use std::fmt::Write as _;

use crate::capabilities::top_level_strict;
use crate::spec::policy::shared::frontmatter_body;
use domain::skill_frontmatter::{
    decode_yaml_scalar, set_frontmatter_field, split_skill_frontmatter, split_yaml_comment,
    yaml_scalar,
};
use yaml_rust2::{Yaml, yaml::Hash};

pub const PASSTHROUGH: &str = "passthrough";
pub const MARKDOWN_FRONTMATTER: &str = "markdown-frontmatter";
pub const TOML: &str = "toml";
pub const YAML_SECTIONS: &str = "yaml-sections";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Field<'a> {
    pub key: &'a str,
    pub value: Option<String>,
    /// Insert the value verbatim instead of escaping it for the format.
    pub raw: bool,
}

pub trait FormatCodec: Send + Sync {
    fn id(&self) -> &'static str;

    fn render(&self, fields: &[Field<'_>], body: Option<&str>) -> String;

    fn parse_body(&self, content: &str, body_key: Option<&str>) -> String;

    fn metadata_values(&self, content: &str, key: &str) -> Vec<String>;

    /// `None` when `existing` can't be changed safely.
    fn merge_preserving_unknown(&self, existing: &str, fields: &[Field<'_>]) -> Option<String>;
}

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

    fn merge_preserving_unknown(&self, existing: &str, _fields: &[Field<'_>]) -> Option<String> {
        Some(existing.to_owned())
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

    fn merge_preserving_unknown(&self, existing: &str, fields: &[Field<'_>]) -> Option<String> {
        let (mut header, body) =
            split_skill_frontmatter(existing).unwrap_or_else(|| (Vec::new(), existing.to_owned()));
        for field in fields {
            set_frontmatter_field(&mut header, field.key, yaml_value(field).as_deref());
        }
        if header.is_empty() {
            return Some(existing.to_owned());
        }
        Some(format!(
            "---\n{}\n---\n\n{}\n",
            header.join("\n"),
            body.trim()
        ))
    }
}

struct Toml;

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

    fn merge_preserving_unknown(&self, existing: &str, fields: &[Field<'_>]) -> Option<String> {
        let mut merged = existing.to_owned();
        for field in fields {
            merged = set_toml_key(&merged, field.key, toml_value(field).as_deref())?;
        }
        Some(merged)
    }
}

/// Sets or removes the top-level `key` by one line, keeping comments, order and every other key.
///
/// The line is found by its text, so each way of placing it is read back, and `None` is the
/// answer when none leaves exactly the wanted document: a harness ignores a whole file it can't
/// parse, so none is ever written.
fn set_toml_key(content: &str, key: &str, value: Option<&str>) -> Option<String> {
    let before = toml_document(content)?;
    let line = value.map(|value| format!("{key} = {value}"));
    let mut wanted = before.clone();
    match &line {
        Some(line) => overlay_toml(&mut wanted, toml_document(line)?),
        None => {
            wanted.remove(key);
        }
    }
    if wanted == before {
        return Some(content.to_owned());
    }
    let lines = content.lines().collect::<Vec<_>>();
    let places = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| {
            line.split_once('=')
                .is_some_and(|(name, _)| name.trim() == key)
        })
        .map(|(index, _)| index..index + 1)
        // A new key goes last, or above the first table.
        .chain([lines.len()..lines.len(), 0..0]);
    places
        .map(|place| {
            let mut lines = lines.clone();
            lines.splice(place, line.as_deref());
            let mut merged = lines.join("\n");
            merged.push('\n');
            merged
        })
        .find(|merged| toml_document(merged).as_ref() == Some(&wanted))
}

/// Puts the keys of `wanted` into `document`; a dotted key reaches into its tables.
fn overlay_toml(document: &mut toml::Table, wanted: toml::Table) {
    for (key, value) in wanted {
        match (document.get_mut(&key), value) {
            (Some(toml::Value::Table(table)), toml::Value::Table(wanted)) => {
                overlay_toml(table, wanted);
            }
            (_, value) => {
                document.insert(key, value);
            }
        }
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

    /// The value a YAML parser finds. Without one it is deliberately loose: any line whose
    /// trimmed text starts with the leaf key counts, which matches how the native harness
    /// tolerates hand-edited files.
    fn metadata_values(&self, content: &str, key: &str) -> Vec<String> {
        let (section, leaf) = split_section_key(key);
        if let Some(value) = top_level_strict(content).ok().and_then(|document| {
            scalar_text(take_section_value(document, section.unwrap_or_default(), leaf).0?)
        }) {
            return vec![value];
        }
        let prefix = format!("{leaf}:");
        content
            .lines()
            .filter_map(|line| line.trim().strip_prefix(&prefix))
            .map(|value| value.trim().to_owned())
            .collect()
    }

    fn merge_preserving_unknown(&self, existing: &str, fields: &[Field<'_>]) -> Option<String> {
        let mut merged = existing.to_owned();
        for field in fields {
            let Some(value) = yaml_value(field) else {
                continue;
            };
            let (section, leaf) = split_section_key(field.key);
            merged = set_section_value(&merged, section.unwrap_or_default(), leaf, &value)?;
        }
        Some(merged)
    }
}

/// Sets `section.leaf` in line-oriented YAML, preserving comments, ordering, and unknown keys.
///
/// `None` when the text can't be read, or can't be changed without risking its other keys: a
/// harness ignores a whole file it can't parse, so none is ever written.
fn set_section_value(content: &str, section: &str, leaf: &str, value: &str) -> Option<String> {
    let (before, others) = take_section_value(top_level_strict(content).ok()?, section, leaf);
    if before.and_then(scalar_text).as_deref() == Some(value) {
        return Some(content.to_owned());
    }
    let changed = write_section_value(content, section, leaf, value);
    let (after, kept) = take_section_value(top_level_strict(&changed).ok()?, section, leaf);
    (after.and_then(scalar_text).as_deref() == Some(value) && kept == others).then_some(changed)
}

/// Takes `section.leaf` out of `document`, with a section left empty.
fn take_section_value(mut document: Hash, section: &str, leaf: &str) -> (Option<Yaml>, Hash) {
    let section = Yaml::String(section.to_owned());
    let mut taken = None;
    let emptied = match document.get_mut(&section) {
        Some(Yaml::Hash(fields)) => {
            taken = fields.remove(&Yaml::String(leaf.to_owned()));
            fields.is_empty()
        }
        Some(Yaml::Null) => true,
        _ => false,
    };
    if emptied {
        document.remove(&section);
    }
    (taken, document)
}

fn scalar_text(value: Yaml) -> Option<String> {
    match value {
        Yaml::Boolean(value) => Some(value.to_string()),
        Yaml::String(value) => Some(value),
        _ => None,
    }
}

/// What follows the colon when `line` starts with `key`, quoted or not.
pub(crate) fn after_yaml_key<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = ['"', '\'']
        .into_iter()
        .find_map(|quote| {
            line.strip_prefix(quote)?
                .strip_prefix(key)?
                .strip_prefix(quote)
        })
        .or_else(|| line.strip_prefix(key))?;
    let value = rest.trim_start().strip_prefix(':')?;
    (value.is_empty() || value.starts_with([' ', '\t'])).then_some(value)
}

/// Whether `line` opens the block mapping `section`, whose keys are on the lines below it.
pub(crate) fn opens_yaml_section(line: &str, section: &str) -> bool {
    after_yaml_key(line, section).is_some_and(|rest| split_yaml_comment(rest).0.trim().is_empty())
}

fn write_section_value(content: &str, section: &str, leaf: &str, value: &str) -> String {
    let mut lines = content.lines().map(ToOwned::to_owned).collect::<Vec<_>>();
    if let Some(section_index) = lines
        .iter()
        .position(|line| opens_yaml_section(line, section))
    {
        let section_end = lines[section_index + 1..]
            .iter()
            .position(|line| !line.is_empty() && !line.starts_with([' ', '\t', '#']))
            .map_or(lines.len(), |offset| section_index + 1 + offset);
        let fields = section_index + 1..section_end;
        let field = fields.clone().find_map(|index| {
            let old = after_yaml_key(lines[index].trim_start(), leaf)?;
            Some((index, old))
        });
        if let Some((index, old)) = field {
            let key = &lines[index][..lines[index].len() - old.len()];
            let (text, comment) = split_yaml_comment(old);
            let gap = &text[text.trim_end().len()..];
            lines[index] = if comment.is_empty() {
                format!("{key} {value}")
            } else {
                format!("{key} {value}{gap}{comment}")
            };
        } else {
            let sibling = lines[fields]
                .iter()
                .map(|line| (line, line.trim_start()))
                .find(|(_, text)| !text.is_empty() && !text.starts_with('#'));
            let indentation = sibling.map_or("  ", |(line, text)| &line[..line.len() - text.len()]);
            let field = format!("{indentation}{leaf}: {value}");
            lines.insert(section_index + 1, field);
        }
    } else if let Some((line, fields)) = lines.iter_mut().find_map(|line| {
        let fields = after_yaml_key(line, section)?
            .trim_start()
            .strip_prefix('{')?;
        let fields = fields.to_owned();
        Some((line, fields))
    }) {
        let separator = if fields.trim_start().starts_with('}') {
            ""
        } else {
            ", "
        };
        line.truncate(line.len() - fields.len());
        let _ = write!(line, "{leaf}: {value}{separator}{fields}");
    } else {
        if lines.last().is_some_and(|line| !line.is_empty()) {
            lines.push(String::new());
        }
        lines.push(format!("{section}:"));
        lines.push(format!("  {leaf}: {value}"));
    }
    let mut result = lines.join("\n");
    if !result.is_empty() {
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
            merged.as_deref(),
            Some(
                "interface:\n  name: x\npolicy:\n  allow_implicit_invocation: false\n  # keep\n  other: 1\n"
            )
        );
        assert_eq!(
            YamlSections.metadata_values(
                merged.as_deref().unwrap_or_default(),
                "policy.allow_implicit_invocation"
            ),
            vec!["false".to_owned()]
        );
    }

    #[test]
    fn a_yaml_section_is_changed_in_the_shape_it_has_or_refused() {
        let deny = [field("policy.allow_implicit_invocation", "false", true)];
        for (existing, expected) in [
            (
                "policy: # who may run it\n  other: 1\n",
                Some("policy: # who may run it\n  allow_implicit_invocation: false\n  other: 1\n"),
            ),
            (
                "\"policy\":\n    other: 1\n",
                Some("\"policy\":\n    allow_implicit_invocation: false\n    other: 1\n"),
            ),
            (
                "policy:\n    allow_implicit_invocation: true  # for now\n    other: 1\n",
                Some("policy:\n    allow_implicit_invocation: false  # for now\n    other: 1\n"),
            ),
            (
                "policy:\n  \"allow_implicit_invocation\": true\n",
                Some("policy:\n  \"allow_implicit_invocation\": false\n"),
            ),
            (
                "policy:\n  allow_implicit_invocation: False # manual\n",
                Some("policy:\n  allow_implicit_invocation: False # manual\n"),
            ),
            (
                "policy: {}\ninterface:\n  name: x\n",
                Some("policy: {allow_implicit_invocation: false}\ninterface:\n  name: x\n"),
            ),
            (
                "policy: {other: 1} # c\n",
                Some("policy: {allow_implicit_invocation: false, other: 1} # c\n"),
            ),
            (
                "policy: {allow_implicit_invocation: false}\n",
                Some("policy: {allow_implicit_invocation: false}\n"),
            ),
            ("policy: {allow_implicit_invocation: true}\n", None),
            ("{interface: {name: x}}\n", None),
            ("policy: later\n", None),
            ("interface:\n  name: x\n bad\n", None),
        ] {
            assert_eq!(
                YamlSections
                    .merge_preserving_unknown(existing, &deny)
                    .as_deref(),
                expected,
                "{existing:?}"
            );
        }
        assert_eq!(
            YamlSections.metadata_values(
                "policy: {allow_implicit_invocation: false}\n",
                "policy.allow_implicit_invocation"
            ),
            ["false"]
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
        assert_eq!(
            merged.as_deref(),
            Some("# comment\nname = \"new\"\nextra = 1\n")
        );
    }

    /// A harness ignores a whole file it can't parse, so a merge changes the key it names and
    /// nothing else, or gives up.
    #[test]
    fn a_toml_merge_sets_top_level_keys_only() {
        let merge =
            |existing: &str, field: Field<'_>| Toml.merge_preserving_unknown(existing, &[field]);
        assert_eq!(
            merge("[t]\na = 1\n", field("name", "x", false)).as_deref(),
            Some("name = \"x\"\n[t]\na = 1\n"),
            "a new key goes above the first table"
        );
        assert_eq!(
            merge("a = 1\n", field("name", "x", false)).as_deref(),
            Some("a = 1\nname = \"x\"\n")
        );
        assert_eq!(
            merge("[t]\nname = \"theirs\"\n", field("name", "x", false)).as_deref(),
            Some("name = \"x\"\n[t]\nname = \"theirs\"\n"),
            "a table's key of the same name is another key"
        );
        assert_eq!(
            merge(
                "text = \"\"\"\nname = 1\n\"\"\"\nname = \"old\"\n",
                field("name", "x", false)
            )
            .as_deref(),
            Some("text = \"\"\"\nname = 1\n\"\"\"\nname = \"x\"\n"),
            "text that looks like the key is not it"
        );
        let removed = Field {
            key: "name",
            value: None,
            raw: false,
        };
        assert_eq!(
            merge("name = \"old\"\n[t]\nname = 1\n", removed).as_deref(),
            Some("[t]\nname = 1\n")
        );
        assert_eq!(
            merge("name = \"x\" # theirs\n", field("name", "x", false)).as_deref(),
            Some("name = \"x\" # theirs\n"),
            "a value already there keeps its line"
        );
        assert_eq!(
            merge("name = \"\"\"\nold\n\"\"\"\n", field("name", "x", false)),
            None,
            "a value over several lines is not replaced"
        );
        assert_eq!(merge("not toml = =\n", field("name", "x", false)), None);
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
        assert_eq!(
            Toml.parse_body(document, Some("absent")),
            document.trim(),
            "a missing key falls back to the trimmed document"
        );
        assert_eq!(
            Toml.parse_body(
                "developer_instructions = 3\n",
                Some("developer_instructions")
            ),
            "developer_instructions = 3",
            "a non-string value falls back to the trimmed document"
        );
        assert_eq!(
            Toml.parse_body("not toml = = \n", Some("developer_instructions")),
            "not toml = =",
            "malformed TOML falls back to the trimmed document"
        );
        assert!(Toml.metadata_values("not toml = =", "name").is_empty());
    }
}
