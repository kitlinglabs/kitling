use std::path::PathBuf;

use domain::resource::{RepresentationFormat, Resource};

/// Filesystem layout selected by one harness spec for a discovery scope.
#[allow(
    clippy::struct_excessive_bools,
    reason = "resolved from LayoutSpec: independent per-layout switches"
)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryLayout {
    pub base: PathBuf,
    pub skill_root: PathBuf,
    pub additional_skill_roots: Vec<PathBuf>,
    pub agent_root: PathBuf,
    pub command_root: PathBuf,
    pub instruction_roots: Vec<PathBuf>,
    pub instruction_files: Vec<String>,
    pub first_instruction_file_only: bool,
    pub direct_child_skills: bool,
    pub root_markdown_skills: bool,
    pub skip_system_skills: bool,
    pub scan_agents: bool,
    pub scan_commands: bool,
    pub agent_format: RepresentationFormat,
    pub command_format: RepresentationFormat,
    pub agent_extension: String,
    pub command_extension: String,
}

/// The body after a leading frontmatter block, by the lenient boundary rendering has always
/// used. Capability detection uses the strict [`frontmatter_block`] and treats any text the two
/// read differently as unreadable.
pub fn frontmatter_body(content: &str) -> String {
    if !content.trim_start().starts_with("---") || !content.starts_with("---") {
        return content.trim().to_owned();
    }
    let Some(after_open) = content.find('\n').map(|index| index + 1) else {
        return content.trim().to_owned();
    };
    let remaining = &content[after_open..];
    let mut offset = 0;
    for line_with_newline in remaining.split_inclusive('\n') {
        if line_with_newline.trim() == "---" {
            let body_start = after_open + offset + line_with_newline.len();
            return content[body_start..].trim().to_owned();
        }
        offset += line_with_newline.len();
    }
    content.trim().to_owned()
}

/// Extracts agent instructions using the codec of the spec whose native agent format the
/// resource is already in; other formats are treated as plain instructions.
pub fn agent_instructions(resource: &Resource) -> String {
    let Some(agent) = crate::spec::registry::HarnessRegistry::current()
        .specs()
        .filter_map(|spec| spec.agent.as_ref())
        .find(|agent| agent.native_format == resource.format)
    else {
        return resource.entrypoint_content.trim().to_owned();
    };
    let body_key = agent
        .fields
        .iter()
        .find(|field| field.value.as_deref() == Some("{instructions}"))
        .map(|field| field.key.as_str());
    crate::spec::codec::codec_or_passthrough(&agent.codec)
        .parse_body(&resource.entrypoint_content, body_key)
}

/// A Command's body without a header that only Kitling's fields fill.
///
/// That is when the Resource is in a command format Kitling writes (a Harness that takes
/// Commands as files in it) and the header holds only what Kitling writes there: that format's
/// fields and invocation keys. Such a header is the Resource's description and invocation policy
/// as one Harness reads them, not content, so another Harness's file takes the body and writes
/// the fields its own way. `None` otherwise: the entrypoint is the content.
pub fn command_body(resource: &Resource) -> Option<String> {
    let command = crate::spec::registry::HarnessRegistry::current()
        .specs()
        .filter_map(|spec| spec.command.as_ref())
        .find(|command| command.native_format == Some(resource.format) && !command.user.as_skill)?;
    let (header, body) =
        domain::skill_frontmatter::split_skill_frontmatter(&resource.entrypoint_content)?;
    header
        .iter()
        .filter(|line| !line.trim().is_empty() && !line.starts_with([' ', '\t']))
        .all(|line| {
            let key = line.split_once(':').map_or(line.as_str(), |(key, _)| key);
            command.fields.iter().any(|field| field.key == key)
                || crate::invocation_keys::is_invocation_frontmatter_key(key)
        })
        .then(|| body.trim().to_owned())
}

/// Where a leading `---` frontmatter block lies, by the one boundary rule every reader and
/// writer of frontmatter uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrontmatterBlock {
    /// The text opens with no frontmatter.
    None,
    /// The YAML is `text[yaml_start..yaml_end]`; the block, delimiters included, ends at `end`.
    Block {
        yaml_start: usize,
        yaml_end: usize,
        end: usize,
    },
    /// A block opens but its boundary is not exact: an indented or disguised `---`, a `---`
    /// with invisible characters, or no closing line. Harnesses may read it differently.
    Malformed,
}

fn exact_delimiter(line: &str) -> bool {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line) == "---"
}

/// A line that reads as `---` once whitespace or invisible characters are dropped, but is not
/// exactly `---`.
fn disguised_delimiter(line: &str) -> bool {
    !exact_delimiter(line)
        && line
            .chars()
            .filter(|character| {
                !character.is_whitespace() && !domain::trust::is_hidden_character(*character)
            })
            .eq("---".chars())
}

/// Finds the leading frontmatter block. A byte-order mark is allowed only as the very first
/// character and blank ASCII lines may precede the block; the opening and closing lines must be
/// exactly `---` (with an optional `\r`).
#[must_use]
pub fn frontmatter_block(text: &str) -> FrontmatterBlock {
    let mut position = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let mut lines = text[position..].split_inclusive('\n');
    let opening = loop {
        let Some(line) = lines.next() else {
            return FrontmatterBlock::None;
        };
        if line
            .trim_matches(|character: char| character.is_ascii_whitespace())
            .is_empty()
        {
            position += line.len();
            continue;
        }
        break line;
    };
    if !exact_delimiter(opening) {
        return if disguised_delimiter(opening) {
            FrontmatterBlock::Malformed
        } else {
            FrontmatterBlock::None
        };
    }
    let yaml_start = position + opening.len();
    let mut cursor = yaml_start;
    for line in lines {
        if exact_delimiter(line) {
            return FrontmatterBlock::Block {
                yaml_start,
                yaml_end: cursor,
                end: cursor + line.len(),
            };
        }
        if disguised_delimiter(line) {
            return FrontmatterBlock::Malformed;
        }
        cursor += line.len();
    }
    FrontmatterBlock::Malformed
}

#[cfg(test)]
mod rendering_boundary_tests {
    use super::*;
    use domain::skill_frontmatter::split_skill_frontmatter;

    /// Rendering keeps the lenient boundary it always had, so delivered bytes never change;
    /// each expectation is the `sources` branch's output for the same input.
    #[test]
    fn rendering_reads_frontmatter_exactly_as_before() {
        let parsed = |header: &[&str], body: &str| {
            Some((
                header
                    .iter()
                    .map(|line| (*line).to_owned())
                    .collect::<Vec<_>>(),
                body.to_owned(),
            ))
        };
        let header = ["name: x", "description: d"];
        let cases = [
            (
                "--- \nname: x\ndescription: d\n--- \n# Body\n",
                parsed(&header, "# Body"),
                "# Body",
            ),
            (
                "---\nname: x\ndescription: d\n  ---\n# Body\n",
                parsed(&header, "# Body"),
                "# Body",
            ),
            (
                "---\r\nname: x\r\ndescription: d\r\n---\r\n# Body\r\n",
                parsed(&header, "# Body"),
                "# Body",
            ),
            (
                "\u{feff}---\nname: x\ndescription: d\n---\n# Body\n",
                parsed(&header, "# Body"),
                "\u{feff}---\nname: x\ndescription: d\n---\n# Body",
            ),
            (
                "\n\n---\nname: x\ndescription: d\n---\n# Body\n",
                parsed(&header, "# Body"),
                "---\nname: x\ndescription: d\n---\n# Body",
            ),
            (
                "# Title\n\nText\n\n---\n\nMore\n",
                None,
                "# Title\n\nText\n\n---\n\nMore",
            ),
            (
                "---\nname: x\ndescription: d\n---\n# Body\n\n```\n---\n```\n",
                parsed(&header, "# Body\n\n```\n---\n```"),
                "# Body\n\n```\n---\n```",
            ),
        ];
        for (input, split, body) in cases {
            assert_eq!(split_skill_frontmatter(input), split, "{input:?}");
            assert_eq!(frontmatter_body(input), body, "{input:?}");
        }
    }
}
