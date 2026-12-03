//! Capability fields, read with a YAML parser and left out by re-emitting the YAML.
//!
//! A capability field is a top-level key that lets an agent do more without asking, such as a
//! skill's `allowed-tools` or Codex's `agents/openai.yaml` `dependencies`. Harnesses read them
//! with full YAML parsers, so Kitling does too: indented, quoted, and flow-mapped keys are keys.
//! Anything the reader cannot fully account for (a parse error, an alias or merge key, a complex
//! or duplicate key, more than one document, a frontmatter block that never closes) is
//! [`Capabilities::Unreadable`]: it needs approval like a capability field, and without approval
//! it is never delivered. Leaving fields out re-parses the result and refuses unless no
//! capability key remains.

use crate::spec::policy::shared::{FrontmatterBlock, frontmatter_block};
use crate::trust_flags::capability_keys;
use domain::resource::ResourceKind;
use domain::skill_frontmatter::split_skill_frontmatter;
use yaml_rust2::{
    Yaml, YamlEmitter, YamlLoader,
    parser::{Event, Parser},
};

/// Longest value text kept for a plain-sentence permission row.
const MAX_VALUE_CHARS: usize = 200;

/// One capability field and its value as text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapabilityField {
    pub name: &'static str,
    /// The value for display, flattened and shortened: a scalar, or list items and map keys
    /// joined with `, `. Never compared.
    pub value: String,
    /// The whole parsed value, written out in full. Two fields are the same permission only
    /// when these are equal.
    pub canonical: String,
    /// The value as separate permissions, in full: each list item, map key, or tool of a
    /// comma- or space-separated scalar (`Bash(git push:*), Read` is two). Used to tell which
    /// tools a change adds.
    pub entries: Vec<String>,
}

/// Fields whose values are tools an agent runs without asking. A change to one is compared tool
/// by tool; any other capability field is compared whole.
pub const TOOL_FIELDS: [&str; 2] = ["allowed-tools", "tools"];

/// Every frontmatter capability key across all resource kinds, for [`frontmatter_reads`].
fn all_frontmatter_capability_keys() -> Vec<&'static str> {
    let mut keys = Vec::new();
    for kind in [
        ResourceKind::Skill,
        ResourceKind::Agent,
        ResourceKind::Command,
    ] {
        for key in capability_keys(kind) {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    keys
}

/// Whether `text`'s leading `---` frontmatter, when it has one, can be read.
///
/// Its boundary is exact and its YAML is one mapping (tolerating loose single-line scalar values
/// on non-capability keys). A Markdown file that fails this is a copy Kitling can't take in
/// ("its frontmatter isn't valid").
#[must_use]
pub fn frontmatter_reads(text: &str) -> bool {
    match frontmatter_block(text) {
        FrontmatterBlock::None => true,
        FrontmatterBlock::Malformed => false,
        FrontmatterBlock::Block {
            yaml_start,
            yaml_end,
            ..
        } => {
            let yaml = &text[yaml_start..yaml_end];
            if matches!(
                YamlLoader::load_from_str(yaml).as_deref(),
                Ok([] | [Yaml::Null | Yaml::Hash(_)])
            ) {
                return true;
            }
            let keys = all_frontmatter_capability_keys();
            within_bounds(yaml)
                && normalize_loose_frontmatter(yaml, &keys).is_some_and(|normalized| {
                    matches!(
                        YamlLoader::load_from_str(&normalized).as_deref(),
                        Ok([] | [Yaml::Null | Yaml::Hash(_)])
                    )
                })
        }
    }
}

/// What a file says about capability fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Capabilities {
    /// No capability field.
    None,
    /// These fields, from a mapping the parser fully accounted for.
    Fields(Vec<CapabilityField>),
    /// The YAML cannot be read safely; it may hold capability fields.
    Unreadable,
}

impl Capabilities {
    /// Whether the file needs approval before it is delivered as it is.
    #[must_use]
    pub const fn needs_approval(&self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Where the YAML is: an entrypoint's leading `---` frontmatter, or a whole YAML file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum YamlShape {
    Frontmatter,
    Document,
}

/// Why fields could not be left out; the file is then not delivered.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("capability fields could not be left out of this file")]
pub struct StripRefused;

/// Largest YAML text the reader parses, in bytes; larger is unreadable.
const MAX_YAML_BYTES: usize = 64 * 1024;
/// Deepest block nesting (indentation columns plus leading `- `, `? `, `: ` markers on a line)
/// the reader parses; deeper is unreadable, so no recursive load, emit, or drop runs on it.
const MAX_BLOCK_DEPTH: usize = 128;
/// Deepest flow nesting (`[` and `{`) the reader parses.
const MAX_FLOW_DEPTH: usize = 64;

/// The YAML text the reader looks at, with its byte range in `text`, or `None` when there is
/// no frontmatter. `Err` when a block's boundary is not exact (see
/// [`crate::spec::policy::shared::frontmatter_block`], the one boundary rule).
fn yaml_span(text: &str, shape: YamlShape) -> Result<Option<(usize, usize)>, StripRefused> {
    match shape {
        YamlShape::Document => {
            let start = if text.starts_with('\u{feff}') { 3 } else { 0 };
            Ok(Some((start, text.len())))
        }
        // The strict boundary must read the text exactly as rendering's lenient one does;
        // where they differ, a harness might see fields the reader does not.
        YamlShape::Frontmatter => match (frontmatter_block(text), split_skill_frontmatter(text)) {
            (FrontmatterBlock::None, None) => Ok(None),
            (
                FrontmatterBlock::Block {
                    yaml_start,
                    yaml_end,
                    end,
                },
                Some((header, body)),
            ) if text[yaml_start..yaml_end]
                .lines()
                .map(|line| line.trim_end_matches('\r'))
                .eq(header.iter().map(String::as_str))
                && text[end..]
                    .lines()
                    .map(|line| line.trim_end_matches('\r'))
                    .collect::<Vec<_>>()
                    .join("\n")
                    == body =>
            {
                Ok(Some((yaml_start, yaml_end)))
            }
            _ => Err(StripRefused),
        },
    }
}

/// Whether `yaml` is small and shallow enough to parse without unbounded recursion. Counted on
/// the raw text, before any parser runs.
fn within_bounds(yaml: &str) -> bool {
    if yaml.len() > MAX_YAML_BYTES {
        return false;
    }
    let mut flow = 0_usize;
    for line in yaml.lines() {
        let content = line.trim_start_matches([' ', '\t']);
        let mut depth = line.len() - content.len();
        let mut rest = content;
        while let Some(after) = ["- ", "? ", ": "]
            .iter()
            .find_map(|marker| rest.strip_prefix(marker))
        {
            depth += 1;
            rest = after.trim_start_matches(' ');
        }
        if depth > MAX_BLOCK_DEPTH {
            return false;
        }
        // Brackets inside a quoted scalar are text, not nesting. A quote opens a scalar only
        // where one can start (`it's` is plain text), so skipping never undercounts real
        // brackets; an escaped quote closes early, which only overcounts and fails closed.
        let mut quote = None;
        let mut previous = ' ';
        for character in line.chars() {
            let starts_scalar =
                previous.is_whitespace() || matches!(previous, '[' | '{' | ',' | ':');
            match (quote, character) {
                (None, '"' | '\'') if starts_scalar => quote = Some(character),
                (Some(open), _) if character == open => quote = None,
                (None, '[' | '{') => {
                    flow += 1;
                    if flow > MAX_FLOW_DEPTH {
                        return false;
                    }
                }
                (None, ']' | '}') => flow = flow.saturating_sub(1),
                _ => {}
            }
            previous = character;
        }
    }
    true
}

/// Open YAML container on the parser stack for [`plain_structure`].
#[derive(Clone, Copy)]
enum Container {
    Mapping { expecting_key: bool },
    Sequence,
}

/// Whether the event stream holds only constructs the reader accounts for: at most one
/// document, no aliases, and plain scalar keys in the top-level mapping other than `<<`.
fn plain_structure(yaml: &str) -> bool {
    let mut parser = Parser::new_from_str(yaml);
    let mut documents = 0_usize;
    let mut containers: Vec<Container> = Vec::new();
    loop {
        let Ok((event, _)) = parser.next_token() else {
            return false;
        };
        let key_position = matches!(
            containers.last(),
            Some(Container::Mapping {
                expecting_key: true
            })
        );
        let top_level_key = key_position && containers.len() == 1;
        // Only a mapping alternates between key and value; a sequence never flips.
        let mut flip = || {
            if let Some(Container::Mapping { expecting_key }) = containers.last_mut() {
                *expecting_key = !*expecting_key;
            }
        };
        match event {
            Event::StreamEnd => return true,
            Event::DocumentStart => {
                documents += 1;
                if documents > 1 {
                    return false;
                }
            }
            Event::Alias(_) => return false,
            Event::Scalar(value, ..) => {
                if top_level_key && value == "<<" {
                    return false;
                }
                flip();
            }
            Event::MappingStart(..) => {
                if key_position {
                    return false;
                }
                flip();
                containers.push(Container::Mapping {
                    expecting_key: true,
                });
            }
            Event::SequenceStart(..) => {
                if key_position {
                    return false;
                }
                flip();
                containers.push(Container::Sequence);
            }
            Event::MappingEnd | Event::SequenceEnd => {
                containers.pop();
            }
            Event::StreamStart | Event::DocumentEnd | Event::Nothing => {}
        }
    }
}

/// The top-level mapping of `yaml` under strict YAML parsing, or `Err` when it is not one the
/// reader accounts for. Empty YAML is an empty mapping.
fn top_level_strict(yaml: &str) -> Result<yaml_rust2::yaml::Hash, StripRefused> {
    if !within_bounds(yaml) || !plain_structure(yaml) {
        return Err(StripRefused);
    }
    let documents = YamlLoader::load_from_str(yaml).map_err(|_| StripRefused)?;
    match documents.as_slice() {
        [] | [Yaml::Null] => Ok(yaml_rust2::yaml::Hash::new()),
        [Yaml::Hash(hash)] => Ok(hash.clone()),
        _ => Err(StripRefused),
    }
}

/// Whether `key` is a plain identifier that is not a capability key (matched case-insensitively)
/// and not a YAML merge key or structural marker.
fn is_loose_non_capability_key(key: &str, capability_keys: &[&str]) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    if !bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')) {
        return false;
    }
    !capability_keys
        .iter()
        .any(|capability| capability.eq_ignore_ascii_case(key))
}

/// Splits a top-level `key: value` line body (after stripping the mapping indentation) into
/// `(key, trimmed_value)` when `key` is a plain identifier followed by `:` and ASCII whitespace.
fn split_plain_entry(content: &str) -> Option<(&str, &str)> {
    let bytes = content.as_bytes();
    for (index, &byte) in bytes.iter().enumerate() {
        if byte == b':' {
            let next = bytes.get(index + 1).copied();
            if matches!(next, Some(b' ' | b'\t')) {
                return Some((&content[..index], content[index + 1..].trim()));
            }
            return None;
        }
        if !(byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')) {
            return None;
        }
    }
    None
}

/// Encodes `raw` as a double-quoted single-line YAML scalar, or `None` when `raw` holds
/// disallowed control characters.
fn yaml_double_quote(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for character in raw.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => return None,
            c => out.push(c),
        }
    }
    out.push('"');
    Some(out)
}

/// Whether the next non-blank line in `rest` is indented deeper than `indent`.
fn has_indented_continuation(rest: &[&str], indent: usize) -> bool {
    for &line in rest {
        let body = line.trim_end_matches(['\r', '\n']);
        if body.trim().is_empty() {
            continue;
        }
        let line_indent = body.len() - body.trim_start_matches(' ').len();
        return line_indent > indent;
    }
    false
}

/// Splits a line into its content without line ending and its original line ending.
fn split_line_ending(line: &str) -> (&str, &str) {
    line.strip_suffix("\r\n").map_or_else(
        || {
            line.strip_suffix('\n')
                .map_or((line, ""), |stripped| (stripped, "\n"))
        },
        |stripped| (stripped, "\r\n"),
    )
}

/// Whether `value` opens a single- or double-quoted scalar without closing it on the same line.
fn starts_unclosed_quote(value: &str) -> bool {
    (value.starts_with('"') && value.matches('"').count() == 1)
        || (value.starts_with('\'') && value.matches('\'').count() == 1)
}

/// Rewrites unparseable unquoted single-line scalar values on non-capability top-level keys into
/// double-quoted YAML strings, keeping every other line verbatim.
///
/// Returns `None` if no line was rewritten or if the mapping indentation is broken. The caller
/// still parses the returned text with [`top_level_strict`], so malformed capability keys,
/// duplicate keys, anchors/aliases, merge keys, and broken structure still fail closed.
fn normalize_loose_frontmatter(yaml: &str, capability_keys: &[&str]) -> Option<String> {
    let lines = yaml.split_inclusive('\n').collect::<Vec<_>>();
    let is_blank_or_comment = |line: &str| {
        let trimmed = line.trim();
        trimmed.is_empty() || trimmed.starts_with('#')
    };
    let first = lines.iter().find(|line| !is_blank_or_comment(line))?;
    let indent = first.len() - first.trim_start_matches(' ').len();

    let mut out = String::with_capacity(yaml.len() + 32);
    let mut changed = false;

    for (index, &line) in lines.iter().enumerate() {
        let (body, ending) = split_line_ending(line);
        if is_blank_or_comment(body) {
            out.push_str(line);
            continue;
        }
        let line_indent = body.len() - body.trim_start_matches(' ').len();
        if line_indent < indent {
            return None;
        }
        if line_indent > indent {
            out.push_str(line);
            continue;
        }
        let content = &body[indent..];
        let rewrite = split_plain_entry(content)
            .filter(|(key, value)| {
                !value.is_empty()
                    && is_loose_non_capability_key(key, capability_keys)
                    && !value.starts_with(['&', '*', '!', '|', '>'])
                    && !starts_unclosed_quote(value)
                    // A key followed by indented lines is multiline (block/nested), not a
                    // single-line scalar.
                    && !has_indented_continuation(&lines[index + 1..], indent)
                    // Only normalize values that fail strict single-line YAML parsing.
                    && top_level_strict(&format!("{key}: {value}\n")).is_err()
            })
            .and_then(|(key, value)| Some((key, yaml_double_quote(value)?)));
        if let Some((key, quoted)) = rewrite {
            out.push_str(&body[..indent]);
            out.push_str(key);
            out.push_str(": ");
            out.push_str(&quoted);
            out.push_str(ending);
            changed = true;
        } else {
            out.push_str(line);
        }
    }

    changed.then_some(out)
}

/// The top-level mapping of `yaml`, or `Err` when it is not one the reader accounts for.
///
/// Tries strict YAML first. For [`YamlShape::Frontmatter`], when strict parsing fails, tolerates
/// loose unquoted single-line scalar values on non-capability top-level keys (such as
/// `argument-hint: [day|week|month] [--save [path]]`) while still failing closed on malformed
/// capability keys, duplicate keys, anchors/aliases, merge keys, and broken structure.
fn top_level(
    yaml: &str,
    shape: YamlShape,
    keys: &[&str],
) -> Result<yaml_rust2::yaml::Hash, StripRefused> {
    if !within_bounds(yaml) {
        return Err(StripRefused);
    }
    if let Ok(hash) = top_level_strict(yaml) {
        return Ok(hash);
    }
    if shape != YamlShape::Frontmatter {
        return Err(StripRefused);
    }
    let normalized = normalize_loose_frontmatter(yaml, keys).ok_or(StripRefused)?;
    top_level_strict(&normalized)
}

fn flatten(value: &Yaml, into: &mut Vec<String>) {
    match value {
        Yaml::String(text) | Yaml::Real(text) => into.push(text.clone()),
        Yaml::Integer(number) => into.push(number.to_string()),
        Yaml::Boolean(flag) => into.push(flag.to_string()),
        Yaml::Array(items) => items.iter().for_each(|item| flatten(item, into)),
        Yaml::Hash(map) => map.keys().for_each(|key| flatten(key, into)),
        Yaml::Null | Yaml::Alias(_) | Yaml::BadValue => {}
    }
}

/// Whether `value` holds an invalid tagged scalar anywhere. Every such scalar loads as the same
/// `BadValue`, so two different ones would compare equal.
fn has_bad_value(value: &Yaml) -> bool {
    match value {
        Yaml::BadValue => true,
        Yaml::Array(items) => items.iter().any(has_bad_value),
        Yaml::Hash(map) => map
            .iter()
            .any(|(key, item)| has_bad_value(key) || has_bad_value(item)),
        _ => false,
    }
}

/// Reads the capability fields named in `keys` from `text`.
#[must_use]
pub fn read_capabilities(text: &str, shape: YamlShape, keys: &[&'static str]) -> Capabilities {
    if keys.is_empty() {
        return Capabilities::None;
    }
    let yaml = match yaml_span(text, shape) {
        Ok(Some((start, end))) => &text[start..end],
        Ok(None) => return Capabilities::None,
        Err(StripRefused) => return Capabilities::Unreadable,
    };
    let Ok(map) = top_level(yaml, shape, keys) else {
        return Capabilities::Unreadable;
    };
    if keys
        .iter()
        .filter_map(|&name| map.get(&Yaml::String(name.to_owned())))
        .any(has_bad_value)
    {
        return Capabilities::Unreadable;
    }
    let fields = keys
        .iter()
        .filter_map(|&name| {
            let value = map.get(&Yaml::String(name.to_owned()))?;
            let mut parts = Vec::new();
            flatten(value, &mut parts);
            let mut entries = Vec::new();
            for part in &parts {
                for entry in split_entries(part) {
                    if !entries.contains(&entry) {
                        entries.push(entry);
                    }
                }
            }
            Some(CapabilityField {
                name,
                value: parts.join(", ").chars().take(MAX_VALUE_CHARS).collect(),
                canonical: format!("{value:?}"),
                entries,
            })
        })
        .collect::<Vec<_>>();
    if fields.is_empty() {
        Capabilities::None
    } else {
        Capabilities::Fields(fields)
    }
}

/// The separate permissions in one scalar: split on commas and whitespace outside brackets, so
/// `Bash(git push:*), Read` is `Bash(git push:*)` and `Read`.
fn split_entries(text: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut current = String::new();
    let mut depth = 0_usize;
    for character in text.chars() {
        match character {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 && (character == ',' || character.is_whitespace()) {
            if !current.is_empty() {
                entries.push(std::mem::take(&mut current));
            }
        } else {
            current.push(character);
        }
    }
    if !current.is_empty() {
        entries.push(current);
    }
    entries
}

/// What `after` grants that `before` does not, as the user reads it.
///
/// That is each tool of a tool field ([`TOOL_FIELDS`]) that `before` does not list, then the
/// name of every other field that is new or changed. Removing a field or a tool adds nothing.
/// `None` when either side cannot be read, so nothing about it can be compared.
#[must_use]
pub fn added_permissions(before: &Capabilities, after: &Capabilities) -> Option<Vec<String>> {
    let before = match before {
        Capabilities::None => &[][..],
        Capabilities::Fields(fields) => fields.as_slice(),
        Capabilities::Unreadable => return None,
    };
    let after = match after {
        Capabilities::None => return Some(Vec::new()),
        Capabilities::Fields(fields) => fields,
        Capabilities::Unreadable => return None,
    };
    let field = |name: &str| before.iter().find(|field| field.name == name);
    let mut added = Vec::new();
    for change in after {
        if TOOL_FIELDS.contains(&change.name) {
            let had = field(change.name).map_or(&[][..], |field| field.entries.as_slice());
            for tool in &change.entries {
                if !had.contains(tool) && !added.contains(tool) {
                    added.push(tool.clone());
                }
            }
        }
    }
    for change in after {
        if !TOOL_FIELDS.contains(&change.name)
            && field(change.name).is_none_or(|field| field.canonical != change.canonical)
        {
            added.push(change.name.to_owned());
        }
    }
    Some(added)
}

/// `text` with its capability fields in `keys` replaced by the ones `source` has, verified.
///
/// `source` having none leaves none. The result must read back with exactly `source`'s fields
/// and every other field of `text` as it was; `source`'s field lines are copied as they are.
///
/// It is how a change keeps the permissions the user allowed while the ones it adds wait, and
/// how allowing them later takes just those fields onto the current text.
///
/// # Errors
///
/// Refuses when either text cannot be read safely, `text` has no frontmatter to hold the fields,
/// or the result fails verification.
pub fn with_capabilities_of(
    text: &str,
    source: &str,
    shape: YamlShape,
    keys: &[&'static str],
) -> Result<String, StripRefused> {
    let stripped = strip_capabilities(text, shape, keys)?;
    let wanted = read_capabilities(source, shape, keys);
    match wanted {
        Capabilities::None => return Ok(stripped),
        Capabilities::Unreadable => return Err(StripRefused),
        Capabilities::Fields(_) => {}
    }
    let (source_start, source_end) = yaml_span(source, shape)?.ok_or(StripRefused)?;
    let lines = pick(&source[source_start..source_end], keys).ok_or(StripRefused)?;
    let (start, end) = yaml_span(&stripped, shape)?.ok_or(StripRefused)?;
    let yaml = &stripped[start..end];
    let separator = if yaml.is_empty() || yaml.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let lines = if lines.ends_with('\n') {
        lines
    } else {
        format!("{lines}\n")
    };
    let result = format!(
        "{}{yaml}{separator}{lines}{}",
        &stripped[..start],
        &stripped[end..]
    );
    let (result_start, result_end) = yaml_span(&result, shape)?.ok_or(StripRefused)?;
    let (text_start, text_end) = yaml_span(text, shape)?.ok_or(StripRefused)?;
    if read_capabilities(&result, shape, keys) != wanted
        || without_keys(&result[result_start..result_end], shape, keys)?
            != without_keys(&text[text_start..text_end], shape, keys)?
    {
        return Err(StripRefused);
    }
    Ok(result)
}

/// `text` with only `added` (from [`added_permissions`]) taken from `requested` onto the
/// capability fields `text` has now, verified like [`with_capabilities_of`].
///
/// A tool field gets the tools of `requested`'s field that `added` names, after the ones it
/// lists now; any other field named in `added` takes `requested`'s value. Everything else stays
/// as `text` has it, so a tool the user took out after the request stays out. A field's lines
/// are copied as they are when they already say the result; otherwise the field is written out
/// again, as a list when either side lists it and as one comma-separated line when not.
///
/// It is how allowing what an agent asked for grants just that, on the skill as it is now.
///
/// # Errors
///
/// Refuses when either text cannot be read safely, `text` has no frontmatter to hold the fields,
/// or the result fails verification.
pub fn with_added_permissions(
    text: &str,
    requested: &str,
    added: &[String],
    shape: YamlShape,
    keys: &[&'static str],
) -> Result<String, StripRefused> {
    let (start, end) = yaml_span(text, shape)?.ok_or(StripRefused)?;
    let (asked_start, asked_end) = yaml_span(requested, shape)?.ok_or(StripRefused)?;
    let (now_yaml, asked_yaml) = (&text[start..end], &requested[asked_start..asked_end]);
    let (now, asked) = (
        top_level(now_yaml, shape, keys)?,
        top_level(asked_yaml, shape, keys)?,
    );
    let entries = |value: Option<&Yaml>| {
        let mut parts = Vec::new();
        if let Some(value) = value {
            flatten(value, &mut parts);
        }
        let mut entries: Vec<String> = Vec::new();
        for entry in parts.iter().flat_map(|part| split_entries(part)) {
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
        entries
    };
    let mut lines = String::new();
    for &key in keys {
        let name = Yaml::String(key.to_owned());
        let (have, wanted) = (now.get(&name), asked.get(&name));
        let picked = if TOOL_FIELDS.contains(&key) {
            let mut tools = entries(have);
            let before = tools.len();
            for tool in entries(wanted) {
                if added.contains(&tool) && !tools.contains(&tool) {
                    tools.push(tool);
                }
            }
            if tools.len() == before {
                have.map(|_| pick(now_yaml, &[key]))
            } else if entries(wanted) == tools {
                Some(pick(asked_yaml, &[key]))
            } else {
                let value = if matches!(have, Some(Yaml::Array(_)))
                    || matches!(wanted, Some(Yaml::Array(_)))
                {
                    Yaml::Array(tools.into_iter().map(Yaml::String).collect())
                } else {
                    Yaml::String(tools.join(", "))
                };
                let mut field = yaml_rust2::yaml::Hash::new();
                field.insert(name, value);
                let mut emitted = String::new();
                YamlEmitter::new(&mut emitted)
                    .dump(&Yaml::Hash(field))
                    .map_err(|_| StripRefused)?;
                Some(emitted.strip_prefix("---\n").map(str::to_owned))
            }
        } else if added.iter().any(|entry| entry == key) {
            wanted.map(|_| pick(asked_yaml, &[key]))
        } else {
            have.map(|_| pick(now_yaml, &[key]))
        };
        if let Some(field) = picked {
            let field = field.ok_or(StripRefused)?;
            lines.push_str(&field);
            if !field.ends_with('\n') {
                lines.push('\n');
            }
        }
    }
    let source = match shape {
        YamlShape::Frontmatter => format!("---\n{lines}---\n"),
        YamlShape::Document => lines,
    };
    with_capabilities_of(text, &source, shape, keys)
}

/// The top-level key a line starts, when it starts one at `indent`: plain, or single- or
/// double-quoted without escapes.
fn line_key(line: &str, indent: usize) -> Option<String> {
    let content = line.strip_prefix(&" ".repeat(indent))?;
    if content.starts_with([' ', '\t', '#', '-', '?', '[', '{', '\r', '\n']) || content.is_empty() {
        return None;
    }
    let (key, rest) = if let Some(quote @ ('"' | '\'')) = content.chars().next() {
        let end = content[1..].find(quote)? + 1;
        let key = &content[1..end];
        if key.contains('\\') {
            return None;
        }
        (key.to_owned(), &content[end + 1..])
    } else {
        let end = content.find(':')?;
        (content[..end].trim_end().to_owned(), &content[end..])
    };
    let rest = rest.trim_start_matches(' ');
    (rest.starts_with(':')).then_some(key)
}

/// `yaml` with the top-level block keys in `keys` cut out, line spans and all, every other byte
/// kept. `None` when the mapping is not a plain block mapping this can cut safely.
fn splice(yaml: &str, keys: &[&str]) -> Option<String> {
    split_lines(yaml, keys).map(|(kept, _)| kept)
}

/// Only the lines of the top-level block keys in `keys` from `yaml`, as they are.
fn pick(yaml: &str, keys: &[&str]) -> Option<String> {
    split_lines(yaml, keys).map(|(_, cut)| cut)
}

/// `yaml`'s lines split into the ones outside the top-level block keys in `keys` and the ones
/// of those keys, each kept byte for byte. `None` when the mapping is not a plain block mapping
/// this can split safely.
fn split_lines(yaml: &str, keys: &[&str]) -> Option<(String, String)> {
    let lines = yaml.split_inclusive('\n').collect::<Vec<_>>();
    let blank = |line: &str| {
        let trimmed = line.trim();
        trimmed.is_empty() || trimmed.starts_with('#')
    };
    let first = lines.iter().find(|line| !blank(line))?;
    let indent = first.len() - first.trim_start_matches(' ').len();
    let mut kept = String::with_capacity(yaml.len());
    let mut cut = String::new();
    let mut cutting = false;
    for line in &lines {
        let line_indent = line.len() - line.trim_start_matches(' ').len();
        if !(blank(line) || line_indent > indent) {
            if line_indent < indent {
                return None;
            }
            let key = line_key(line, indent)?;
            cutting = keys.contains(&key.as_str());
        }
        if cutting {
            cut.push_str(line);
        } else {
            kept.push_str(line);
        }
    }
    Some((kept, cut))
}

/// The mapping `yaml` reads as once `keys` are removed, for comparing results.
fn without_keys(
    yaml: &str,
    shape: YamlShape,
    keys: &[&str],
) -> Result<yaml_rust2::yaml::Hash, StripRefused> {
    let mut map = top_level(yaml, shape, keys)?;
    for key in keys {
        map.remove(&Yaml::String((*key).to_owned()));
    }
    Ok(map)
}

/// `text` with the capability fields in `keys` left out, and verified: the result must read
/// back with none of them and every other field as it was.
///
/// Plain block keys are cut out of the original text, so comments and every other value keep
/// their exact bytes. Anything else is re-emitted from the parsed mapping, which keeps the
/// values but drops comments and may respell scalars (`010`, `n`, an empty value as `~`).
///
/// # Errors
///
/// Refuses when the YAML cannot be read safely or the result fails verification.
pub fn strip_capabilities(
    text: &str,
    shape: YamlShape,
    keys: &[&'static str],
) -> Result<String, StripRefused> {
    let Some((start, end)) = yaml_span(text, shape)? else {
        return Ok(text.to_owned());
    };
    let yaml = &text[start..end];
    let expected = without_keys(yaml, shape, keys)?;
    let spliced = splice(yaml, keys)
        .filter(|candidate| top_level(candidate, shape, keys).is_ok_and(|map| map == expected));
    let replacement = if let Some(spliced) = spliced {
        spliced
    } else {
        let mut emitted = String::new();
        if !expected.is_empty() {
            YamlEmitter::new(&mut emitted)
                .dump(&Yaml::Hash(expected))
                .map_err(|_| StripRefused)?;
        }
        let body = emitted.strip_prefix("---\n").unwrap_or(&emitted).trim_end();
        if body.is_empty() {
            String::new()
        } else {
            format!("{body}\n")
        }
    };
    let result = format!("{}{replacement}{}", &text[..start], &text[end..]);
    if read_capabilities(&result, shape, keys) != Capabilities::None {
        return Err(StripRefused);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: [&str; 3] = ["allowed-tools", "hooks", "model"];

    fn names(capabilities: &Capabilities) -> Vec<&'static str> {
        match capabilities {
            Capabilities::Fields(fields) => fields.iter().map(|field| field.name).collect(),
            _ => Vec::new(),
        }
    }

    fn assert_stripped(text: &str) {
        let read = read_capabilities(text, YamlShape::Frontmatter, &KEYS);
        assert!(read.needs_approval(), "{text:?} was not flagged");
        match strip_capabilities(text, YamlShape::Frontmatter, &KEYS) {
            Ok(stripped) => {
                assert_eq!(
                    read_capabilities(&stripped, YamlShape::Frontmatter, &KEYS),
                    Capabilities::None,
                    "{stripped:?}"
                );
                assert!(!stripped.contains("allowed-tools"), "{stripped:?}");
            }
            Err(StripRefused) => {
                assert_eq!(
                    read,
                    Capabilities::Unreadable,
                    "{text:?} refused but readable"
                );
            }
        }
    }

    #[test]
    fn every_key_form_is_read_and_stripped_or_refused() {
        for text in [
            "---\nname: x\nallowed-tools: Bash(*)\n---\n# Body\n",
            "---\n name: x\n allowed-tools: Bash(*)\n---\n# Body\n",
            "---\nname: x\n\"allowed-tools\": Bash(*)\n---\n# Body\n",
            "---\nname: x\n'allowed-tools': Bash(*)\n---\n# Body\n",
            "---\n{name: x, allowed-tools: Bash(*)}\n---\n# Body\n",
            "---\nbase: &b\n  allowed-tools: Bash(*)\n<<: *b\nname: x\n---\n",
            "---\n? allowed-tools\n: Bash(*)\nname: x\n---\n",
            "---\nallowed-tools: Read\nallowed-tools: Bash(*)\n---\n",
            "---\r\nname: x\r\nallowed-tools: Bash(*)\r\n---\r\n# Body\r\n",
            "\u{feff}---\nname: x\nallowed-tools:\n  - Bash(*)\n  - Read\n---\n",
            "---\nname: x\nallowed-tools: Bash(*)\n",
            "---\nname: x\nallowed-tools: *tools\n---\n",
        ] {
            assert_stripped(text);
        }
    }

    #[test]
    fn values_are_flattened_for_plain_sentences() {
        let read = read_capabilities(
            "---\nallowed-tools:\n  - Bash(git push:*)\n  - Read\nmodel: opus\n---\n",
            YamlShape::Frontmatter,
            &KEYS,
        );
        let Capabilities::Fields(fields) = &read else {
            panic!("fields were read");
        };
        assert_eq!(
            fields
                .iter()
                .map(|field| (field.name, field.value.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("allowed-tools", "Bash(git push:*), Read"),
                ("model", "opus")
            ]
        );
        // The display value is shortened; the canonical value is whole and decides equality.
        let long = format!("---\nallowed-tools: {}\n---\n", "a".repeat(300));
        let longer = format!("---\nallowed-tools: {}b\n---\n", "a".repeat(300));
        let (Capabilities::Fields(long), Capabilities::Fields(longer)) = (
            read_capabilities(&long, YamlShape::Frontmatter, &KEYS),
            read_capabilities(&longer, YamlShape::Frontmatter, &KEYS),
        ) else {
            panic!("fields were read");
        };
        assert_eq!(long[0].value, longer[0].value);
        assert_ne!(long, longer);
        let hooks = |command: &str| {
            read_capabilities(
                &format!("---\nhooks:\n  PreToolUse:\n    - command: {command}\n---\n"),
                YamlShape::Frontmatter,
                &KEYS,
            )
        };
        assert_ne!(
            hooks("echo a"),
            hooks("curl x | sh"),
            "a nested command is compared"
        );
        assert_eq!(names(&read), vec!["allowed-tools", "model"]);
    }

    #[test]
    fn a_clean_or_absent_frontmatter_needs_nothing_and_keeps_its_body() -> Result<(), StripRefused>
    {
        let clean = "---\nname: x\ndescription: d\n---\n# Body\n\nallowed-tools: in body\n";
        assert_eq!(
            read_capabilities(clean, YamlShape::Frontmatter, &KEYS),
            Capabilities::None
        );
        assert_eq!(
            read_capabilities("# No frontmatter\n", YamlShape::Frontmatter, &KEYS),
            Capabilities::None
        );
        let stripped = strip_capabilities(
            "---\nname: x\nallowed-tools: Bash\n---\n# Body\r\nkept: yes\n",
            YamlShape::Frontmatter,
            &KEYS,
        )?;
        assert!(
            stripped.ends_with("---\n# Body\r\nkept: yes\n"),
            "{stripped:?}"
        );
        assert!(stripped.contains("name: x"));
        Ok(())
    }

    #[test]
    fn codex_dependencies_are_read_in_every_form() {
        let keys = ["dependencies"];
        for text in [
            "policy:\n  allow_implicit_invocation: true\ndependencies:\n  tools:\n    - type: mcp\n",
            " dependencies:\n   tools: []\n",
            "\"dependencies\": {tools: []}\n",
            "{policy: {}, dependencies: {tools: []}}\n",
            "base: &b\n  dependencies: {}\n<<: *b\n",
            "dependencies: {}\ndependencies: {}\n",
            "\u{feff}dependencies:\r\n  tools: []\r\n",
        ] {
            let read = read_capabilities(text, YamlShape::Document, &keys);
            assert!(read.needs_approval(), "{text:?}");
            match strip_capabilities(text, YamlShape::Document, &keys) {
                Ok(stripped) => assert_eq!(
                    read_capabilities(&stripped, YamlShape::Document, &keys),
                    Capabilities::None
                ),
                Err(StripRefused) => assert_eq!(read, Capabilities::Unreadable, "{text:?}"),
            }
        }
        assert_eq!(
            read_capabilities("policy: {}\n", YamlShape::Document, &keys),
            Capabilities::None
        );
    }

    /// Thousands of nesting levels are refused before any recursive parse, emit, or drop runs,
    /// on the test thread's ordinary stack.
    #[test]
    fn deep_nesting_is_unreadable_without_crashing() {
        let deep_sequence = format!("---\nallowed-tools: {}x\n---\n", "- ".repeat(20_000));
        let deep_blocks = format!(
            "---\n{}---\n",
            (0..300).fold(String::new(), |mut text, level| {
                text.push_str(&" ".repeat(level));
                text.push('k');
                text.push_str(&level.to_string());
                text.push_str(":\n");
                text
            })
        );
        let deep_flow = format!(
            "---\nmodel: {}{}\n---\n",
            "[".repeat(20_000),
            "]".repeat(20_000)
        );
        // An apostrophe inside a plain scalar is not a quote, so it hides no brackets.
        let apostrophe_flow = format!(
            "---\nmodel: [it's, {}{}]\n---\n",
            "[".repeat(20_000),
            "]".repeat(20_000)
        );
        for text in [&deep_sequence, &deep_blocks, &deep_flow, &apostrophe_flow] {
            assert_eq!(
                read_capabilities(text, YamlShape::Frontmatter, &KEYS),
                Capabilities::Unreadable
            );
            assert_eq!(
                strip_capabilities(text, YamlShape::Frontmatter, &KEYS),
                Err(StripRefused)
            );
        }
        // Brackets inside a quoted value are text and count toward no depth.
        let quoted = format!("---\nmodel: \"{}\"\n---\n", "[".repeat(100));
        assert!(matches!(
            read_capabilities(&quoted, YamlShape::Frontmatter, &KEYS),
            Capabilities::Fields(_)
        ));
        let large = format!("---\nname: {}\n---\n", "x".repeat(MAX_YAML_BYTES));
        assert_eq!(
            read_capabilities(&large, YamlShape::Frontmatter, &KEYS),
            Capabilities::Unreadable
        );
    }

    /// Every invalid tagged scalar loads as the same `BadValue`, so it can't be compared and is
    /// unreadable rather than a value an approval could carry over to.
    #[test]
    fn an_invalid_tagged_value_is_unreadable() {
        for text in [
            "---\nallowed-tools: !!int abc\n---\n",
            "---\nhooks:\n  PreToolUse: [!!bool zz]\n---\n",
        ] {
            assert_eq!(
                read_capabilities(text, YamlShape::Frontmatter, &KEYS),
                Capabilities::Unreadable,
                "{text:?}"
            );
        }
    }

    /// The boundary is exact: an indented or disguised `---` is not a closer, so a block that
    /// hides a key behind one is unreadable, never "no permissions".
    #[test]
    fn a_disguised_closing_line_is_unreadable() {
        for text in [
            "--- \nallowed-tools: Bash(*)\n--- \n",
            "---\nallowed-tools: Bash(*)\n  ---\n",
            "---\nname: x\n  ---\nallowed-tools: Bash(*)\n---\n",
            "---\nname: x\n---\u{feff}\nallowed-tools: Bash(*)\n---\n",
            "---\u{200b}\nallowed-tools: Bash(*)\n---\n",
        ] {
            assert_eq!(
                read_capabilities(text, YamlShape::Frontmatter, &KEYS),
                Capabilities::Unreadable,
                "{text:?}"
            );
        }
        assert!(
            read_capabilities(
                "\u{feff}---\r\nallowed-tools: Bash\r\n---\r\n",
                YamlShape::Frontmatter,
                &KEYS
            )
            .needs_approval(),
            "a leading byte-order mark and CRLF are fine"
        );
    }

    /// Plain block keys are cut out of the original text, so comments and other values keep
    /// their exact bytes.
    fn fields(text: &str) -> Capabilities {
        read_capabilities(text, YamlShape::Frontmatter, &KEYS)
    }

    #[test]
    fn added_permissions_name_each_new_tool_and_changed_field() {
        let before = fields("---\nallowed-tools: Bash(git push:*)\nmodel: opus\n---\n");
        let after = fields(
            "---\nallowed-tools:\n  - Bash(git push:*), Read Grep\n  - Read\nmodel: sonnet\n---\n",
        );
        assert_eq!(
            added_permissions(&before, &after),
            Some(vec![
                "Read".to_owned(),
                "Grep".to_owned(),
                "model".to_owned()
            ])
        );
        assert_eq!(
            added_permissions(&after, &before),
            Some(vec!["model".to_owned()])
        );
        assert_eq!(
            added_permissions(&before, &Capabilities::None),
            Some(Vec::new())
        );
        assert_eq!(
            added_permissions(&Capabilities::None, &before),
            Some(vec!["Bash(git push:*)".to_owned(), "model".to_owned()])
        );
        assert_eq!(added_permissions(&before, &Capabilities::Unreadable), None);
    }

    #[test]
    fn capabilities_are_taken_from_another_text_keeping_the_rest() -> Result<(), StripRefused> {
        let text =
            "---\nname: x\nallowed-tools: Bash(git push:*), Read\ndescription: New.\n---\n# Body\n";
        let source = "---\nname: old\nallowed-tools: Bash(git push:*) # pushes\n---\n# Old\n";
        assert_eq!(
            with_capabilities_of(text, source, YamlShape::Frontmatter, &KEYS)?,
            "---\nname: x\ndescription: New.\nallowed-tools: Bash(git push:*) # pushes\n---\n# Body\n"
        );
        assert_eq!(
            with_capabilities_of(text, "# No frontmatter\n", YamlShape::Frontmatter, &KEYS)?,
            "---\nname: x\ndescription: New.\n---\n# Body\n"
        );
        assert_eq!(
            with_capabilities_of("# Body\n", source, YamlShape::Frontmatter, &KEYS),
            Err(StripRefused),
            "there is no frontmatter to hold the fields"
        );
        Ok(())
    }

    #[test]
    fn only_the_added_permissions_are_taken_onto_the_current_fields() -> Result<(), StripRefused> {
        let requested =
            "---\nname: x\nallowed-tools: Read, Grep, Bash\nmodel: opus\n---\n# Asked\n";
        let added = ["Bash".to_owned()];
        // The user took Read out since: it stays out, and model was not asked for.
        let current = "---\nname: x\nallowed-tools: Grep\nmodel: sonnet\n---\n# Now\n";
        let result =
            with_added_permissions(current, requested, &added, YamlShape::Frontmatter, &KEYS)?;
        assert_eq!(
            fields(&result),
            fields("---\nallowed-tools: Grep, Bash\nmodel: sonnet\n---\n")
        );
        assert!(result.ends_with("# Now\n"), "{result}");
        // When the current fields plus the added ones are what was asked, the asked lines are
        // taken as they are.
        let current = "---\nname: x\nallowed-tools: Read, Grep\n---\n# Now\n";
        assert_eq!(
            with_added_permissions(current, requested, &added, YamlShape::Frontmatter, &KEYS)?,
            "---\nname: x\nallowed-tools: Read, Grep, Bash\n---\n# Now\n"
        );
        // A list keeps being a list.
        let current = "---\nname: x\nallowed-tools:\n  - Grep\n---\n# Now\n";
        let result =
            with_added_permissions(current, requested, &added, YamlShape::Frontmatter, &KEYS)?;
        assert_eq!(
            fields(&result),
            fields("---\nallowed-tools: [Grep, Bash]\n---\n")
        );
        Ok(())
    }

    #[test]
    fn plain_keys_are_cut_out_keeping_every_other_byte() -> Result<(), StripRefused> {
        let text = "---\n# about\nname: x\nversion: 010\nflag: n\nempty:\nallowed-tools:\n  - Bash(*)\n  - Read\nmodel: opus # pick\ndescription: d\n---\n# Body\n";
        assert_eq!(
            strip_capabilities(text, YamlShape::Frontmatter, &KEYS)?,
            "---\n# about\nname: x\nversion: 010\nflag: n\nempty:\ndescription: d\n---\n# Body\n"
        );
        Ok(())
    }

    #[test]
    fn multi_item_sequence_of_mappings_reads_cleanly() -> Result<(), StripRefused> {
        let docs = "---\nname: docs\ndescription: Fetch Rust API documentation from docs.rs\narguments:\n  - name: crate_name\n    description: Name of the crate to look up\n    required: true\n  - name: item\n    description: Specific item (function, struct, trait) to look up\n    required: false\n---\n# Docs\n";
        assert_eq!(
            read_capabilities(docs, YamlShape::Frontmatter, &KEYS),
            Capabilities::None
        );

        let with_hooks = "---\nname: docs\narguments:\n  - name: a\n  - name: b\n  - name: c\nhooks:\n  PreToolUse:\n    - matcher: Bash\n      command: echo 1\n    - matcher: Read\n      command: echo 2\n---\n# Docs\n";
        let read = read_capabilities(with_hooks, YamlShape::Frontmatter, &KEYS);
        assert_eq!(names(&read), vec!["hooks"]);
        let stripped = strip_capabilities(with_hooks, YamlShape::Frontmatter, &KEYS)?;
        assert_eq!(
            read_capabilities(&stripped, YamlShape::Frontmatter, &KEYS),
            Capabilities::None
        );
        assert!(stripped.contains("arguments:"));

        // Complex mapping keys (a sequence or mapping used as a key) still fail closed.
        let complex_key = "---\n? [a, b]\n: value\n---\n";
        assert_eq!(
            read_capabilities(complex_key, YamlShape::Frontmatter, &KEYS),
            Capabilities::Unreadable
        );
        Ok(())
    }

    #[test]
    fn loose_non_capability_frontmatter_values_read_cleanly() -> Result<(), StripRefused> {
        let ai_daily = "---\ndescription: Generate AI daily/weekly news report from Reddit communities\nargument-hint: [day|week|month] [--save [path]]\n---\n# AI Daily\n";
        assert_eq!(
            read_capabilities(ai_daily, YamlShape::Frontmatter, &KEYS),
            Capabilities::None
        );
        assert!(frontmatter_reads(ai_daily));
        assert_eq!(
            strip_capabilities(ai_daily, YamlShape::Frontmatter, &KEYS)?,
            ai_daily
        );

        let achievement = "---\nname: achievement\ndescription: Track milestones: daily & weekly\nargument-hint: [list|stats|reset] [--all]\n---\n# Achievement\n";
        assert_eq!(
            read_capabilities(achievement, YamlShape::Frontmatter, &KEYS),
            Capabilities::None
        );
        assert!(frontmatter_reads(achievement));

        // CRLF line endings and unquoted colons/brackets on non-capability keys.
        let crlf = "---\r\ndescription: Run: step 1\r\nargument-hint: [day|week|month] [--save [path]]\r\n---\r\n# Body\r\n";
        assert_eq!(
            read_capabilities(crlf, YamlShape::Frontmatter, &KEYS),
            Capabilities::None
        );
        assert!(frontmatter_reads(crlf));
        Ok(())
    }

    #[test]
    fn loose_non_capability_line_alongside_capability_key_detects_and_strips_cleanly()
    -> Result<(), StripRefused> {
        let text = "---\nname: achievement\nargument-hint: [list|stats|reset] [--all]\nallowed-tools:\n  - Bash(git status)\n  - Read\n---\n# Achievement\n";
        let read = read_capabilities(text, YamlShape::Frontmatter, &KEYS);
        assert_eq!(names(&read), vec!["allowed-tools"]);
        let stripped = strip_capabilities(text, YamlShape::Frontmatter, &KEYS)?;
        assert_eq!(
            stripped,
            "---\nname: achievement\nargument-hint: [list|stats|reset] [--all]\n---\n# Achievement\n"
        );
        assert_eq!(
            read_capabilities(&stripped, YamlShape::Frontmatter, &KEYS),
            Capabilities::None
        );

        // `with_capabilities_of` and `with_added_permissions` also preserve loose non-capability lines.
        let source = "---\nname: old\nallowed-tools: Read\n---\n# Old\n";
        let taken = with_capabilities_of(text, source, YamlShape::Frontmatter, &KEYS)?;
        assert!(taken.contains("argument-hint: [list|stats|reset] [--all]"));
        assert_eq!(
            read_capabilities(&taken, YamlShape::Frontmatter, &KEYS),
            read_capabilities(source, YamlShape::Frontmatter, &KEYS)
        );
        Ok(())
    }

    #[test]
    fn malformed_capability_keys_duplicates_and_aliases_still_fail_closed() {
        for unreadable in [
            // Malformed capability keys must never be normalized.
            "---\ndescription: ok\nallowed-tools: [Bash, Read\n---\n# Body\n",
            "---\nargument-hint: [day|week|month] [--save [path]]\nallowed-tools: [Bash] [Read]\n---\n",
            "---\nargument-hint: [day|week|month] [--save [path]]\nALLOWED-TOOLS: [Bash] [Read]\n---\n",
            "---\nargument-hint: [day|week|month] [--save [path]]\nhooks:\n  PreToolUse: [broken\n---\n",
            "---\nargument-hint: [day|week|month] [--save [path]]\nmodel: [opus] [sonnet]\n---\n",
            // Duplicate keys (capability or non-capability) must fail closed.
            "---\nargument-hint: [a] [b]\nallowed-tools: Read\nallowed-tools: Bash(*)\n---\n",
            "---\nargument-hint: [a] [b]\nargument-hint: [c] [d]\n---\n",
            // Anchors, aliases, merge keys, multi-document streams, and multiline continuations.
            "---\nbase: &b\n  allowed-tools: Bash(*)\nargument-hint: [a] [b]\n<<: *b\n---\n",
            "---\nargument-hint: &a [foo] [bar]\n---\n",
            "---\nargument-hint: *alias\n---\n",
            "---\nargument-hint: [a] [b]\n...\nallowed-tools: Bash(*)\n---\n",
            "---\nargument-hint: [unclosed\n  allowed-tools: Bash(*)\n---\n",
        ] {
            assert_eq!(
                read_capabilities(unreadable, YamlShape::Frontmatter, &KEYS),
                Capabilities::Unreadable,
                "{unreadable:?} must fail closed"
            );
            assert_eq!(
                strip_capabilities(unreadable, YamlShape::Frontmatter, &KEYS),
                Err(StripRefused),
                "{unreadable:?} must refuse stripping"
            );
        }
        assert!(!frontmatter_reads(
            "---\ndescription: ok\nallowed-tools: [Bash, Read\n---\n# Body\n"
        ));
    }
}
