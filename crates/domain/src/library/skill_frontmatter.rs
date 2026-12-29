//! A Skill entrypoint's `---` frontmatter.
//!
//! A Skill's `name` (its slug) and `description` live in the Library's fields; the frontmatter
//! repeats them for the harnesses. [`with_skill_identity`] rewrites those two keys from the
//! fields, keeping every other key, its order, and its quoting, so the fields stay the one
//! source of truth. [`skill_body`] is what an editor shows of an entrypoint.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::ops::Range;

/// Where a text's leading `---` block is, in bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrontmatterSpan {
    /// The lines between the markers, to the end of the text when the block never closes.
    pub header: Range<usize>,
    /// Where the text after the closing marker starts; `None` when the block never closes.
    pub body: Option<usize>,
}

/// Finds a leading frontmatter block.
///
/// Rendering, discovery and the merge of a harness's edit all use this one boundary, and it is
/// lenient: whitespace may come first, and an indented or padded `---` is a marker. Capability
/// detection uses the strict `frontmatter_block` of the harnesses beside it and treats any text
/// the two read differently as unreadable, so the leniency never hides a permission.
#[must_use]
pub fn frontmatter_span(text: &str) -> Option<FrontmatterSpan> {
    let rest = text.trim_start_matches('\u{feff}').trim_start();
    let mut lines = rest.split_inclusive('\n');
    let opening = lines.next().filter(|line| line.trim() == "---")?;
    let start = text.len() - rest.len() + opening.len();
    let mut end = start;
    for line in lines {
        if line.trim() == "---" {
            return Some(FrontmatterSpan {
                header: start..end,
                body: Some(end + line.len()),
            });
        }
        end += line.len();
    }
    Some(FrontmatterSpan {
        header: start..end,
        body: None,
    })
}

/// `text` after its leading whitespace and HTML comments, where discovery and native commands
/// look for a header.
#[must_use]
pub fn after_leading_comments(text: &str) -> &str {
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    while let Some(comment) = rest.strip_prefix("<!--") {
        let Some(end) = comment.find("-->") else {
            break;
        };
        rest = comment[end + 3..].trim_start();
    }
    rest
}

/// Splits a leading frontmatter block, found by [`frontmatter_span`], into header lines and body.
#[must_use]
pub fn split_skill_frontmatter(content: &str) -> Option<(Vec<String>, String)> {
    let (header, body) = split_frontmatter_verbatim(content)?;
    let body = body
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .collect::<Vec<_>>()
        .join("\n");
    Some((header, body))
}

fn split_frontmatter_verbatim(content: &str) -> Option<(Vec<String>, &str)> {
    let span = frontmatter_span(content)?;
    let body = &content[span.body?..];
    let header = content[span.header]
        .split_inclusive('\n')
        .map(|line| {
            let line = line.strip_suffix('\n').unwrap_or(line);
            line.trim_end_matches('\r').to_owned()
        })
        .collect();
    Some((header, body))
}

#[must_use]
pub fn frontmatter_description(content: &str) -> Option<String> {
    let (header, _) = split_frontmatter_verbatim(content)?;
    let mut lines = header.iter().map(String::as_str).peekable();
    while let Some(line) = lines.next() {
        if let Some(value) = line.strip_prefix("description:") {
            let description = frontmatter_value(value, &mut lines);
            return (!description.is_empty()).then_some(description);
        }
    }
    None
}

/// Decodes a top-level frontmatter value, where `value` is the text after the key's colon.
///
/// A block (`|`) or folded (`>`) scalar, or a plain or quoted one wrapped over several lines,
/// takes its indented lines from `lines`.
pub fn frontmatter_value<'a, I>(value: &str, lines: &mut std::iter::Peekable<I>) -> String
where
    I: Iterator<Item = &'a str>,
{
    let value = value.trim();
    let (literal, mut content_indent) = match block_header(value) {
        Some(header) => header,
        None if value.is_empty() => (false, None),
        None => return decode_yaml_scalar(&folded_scalar(value, lines)),
    };

    let mut block_lines = Vec::new();
    while let Some(&line) = lines.peek() {
        if line.trim().is_empty() {
            block_lines.push(String::new());
            lines.next();
            continue;
        }

        // YAML indents with ASCII only; any other space, such as U+3000, is text.
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        let required_indent = *content_indent.get_or_insert(indent);
        if required_indent == 0 || indent < required_indent {
            break;
        }
        block_lines.push(line[required_indent..].to_owned());
        lines.next();
    }

    let mut result = String::new();
    for (index, line) in block_lines.iter().enumerate() {
        result.push_str(line);
        if index + 1 < block_lines.len() {
            let next = &block_lines[index + 1];
            if literal || line.is_empty() || next.is_empty() {
                result.push('\n');
            } else {
                result.push(' ');
            }
        }
    }
    result.trim().to_owned()
}

/// Splits an unquoted YAML value, the text after its key's colon, from the comment ending it.
#[must_use]
pub fn split_yaml_comment(value: &str) -> (&str, &str) {
    let start = value
        .match_indices('#')
        .map(|(index, _)| index)
        .find(|&index| index == 0 || value[..index].ends_with([' ', '\t']))
        .unwrap_or(value.len());
    value.split_at(start)
}

/// Reads a YAML boolean in any case, where `value` is the text after the key's colon and may
/// end in a comment. `None` for anything else.
#[must_use]
pub fn yaml_bool(value: &str) -> Option<bool> {
    let value = split_yaml_comment(value).0.trim();
    if value.eq_ignore_ascii_case("true") {
        Some(true)
    } else if value.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

/// Whether a block scalar's header (`>`, `|-`, `>2 # note`) starts a literal one, and the
/// indentation it states. `None` for a value that is no such header.
fn block_header(value: &str) -> Option<(bool, Option<usize>)> {
    let literal = value.starts_with('|');
    let rest = value.strip_prefix(['|', '>'])?;
    let (indicators, comment) = rest
        .split_once([' ', '\t'])
        .map_or((rest, ""), |(indicators, comment)| {
            (indicators, comment.trim_start())
        });
    let known = indicators
        .bytes()
        .all(|byte| matches!(byte, b'+' | b'-' | b'1'..=b'9'));
    if !known || !(comment.is_empty() || comment.starts_with('#')) {
        return None;
    }
    let indent = indicators
        .bytes()
        .find(u8::is_ascii_digit)
        .map(|digit| usize::from(digit - b'0'));
    Some((literal, indent))
}

/// Joins a plain or quoted scalar that starts with `value` with its indented continuation
/// lines: a line break reads as a space, and each blank line as a line break.
fn folded_scalar<'v, 'a, I>(value: &'v str, lines: &mut std::iter::Peekable<I>) -> Cow<'v, str>
where
    I: Iterator<Item = &'a str>,
{
    let quote = value
        .chars()
        .next()
        .filter(|first| matches!(first, '"' | '\''));
    let mut folded = Cow::Borrowed(value);
    let mut blank_lines = 0;
    while !quote.is_some_and(|quote| closes_quote(&folded, quote)) {
        let Some(&line) = lines.peek() else { break };
        let text = line.trim();
        if text.is_empty() {
            blank_lines += 1;
        } else if !line.starts_with([' ', '\t']) || (quote.is_none() && text.starts_with('#')) {
            break;
        } else {
            let folded = folded.to_mut();
            if blank_lines == 0 {
                folded.push(' ');
            }
            folded.extend(std::iter::repeat_n('\n', blank_lines));
            folded.push_str(text);
            blank_lines = 0;
        }
        lines.next();
    }
    folded
}

/// Whether the scalar `text`, which starts with `quote`, also holds the quote that ends it.
fn closes_quote(text: &str, quote: char) -> bool {
    after_quoted(text, quote).is_some()
}

/// What follows the quote that ends the scalar `text`, which starts with `quote`.
fn after_quoted(text: &str, quote: char) -> Option<&str> {
    let mut characters = text.char_indices().skip(1).peekable();
    while let Some((index, character)) = characters.next() {
        if quote == '"' && character == '\\' {
            characters.next();
        } else if character == quote {
            if quote == '\'' && characters.peek().is_some_and(|(_, next)| *next == quote) {
                characters.next();
            } else {
                return Some(&text[index + quote.len_utf8()..]);
            }
        }
    }
    None
}

/// The comment ending the one-line `value`, with the space before it; empty without one.
fn trailing_comment(value: &str) -> &str {
    let text = value.trim_start();
    let rest = match text.chars().next() {
        Some(quote @ ('"' | '\'')) => after_quoted(text, quote).unwrap_or(""),
        _ => value,
    };
    let (before, comment) = split_yaml_comment(rest);
    if comment.is_empty() {
        ""
    } else {
        &rest[before.trim_end().len()..]
    }
}

/// The lines of `header` that hold the top-level `field`: its key and the lines its value
/// continues on. A key nested in another field is that field's, never this one.
fn top_level_field(header: &[String], field: &str) -> Option<std::ops::Range<usize>> {
    let start = header.iter().position(|line| {
        line.strip_prefix(field)
            .is_some_and(|rest| rest.trim_start().starts_with(':'))
    })?;
    // YAML lets a list's items sit unindented under their key.
    let continues =
        |line: &str| line.starts_with([' ', '\t']) || line == "-" || line.starts_with("- ");
    let mut end = start + 1;
    for (index, line) in header.iter().enumerate().skip(end) {
        if continues(line) {
            end = index + 1;
        } else if !line.trim().is_empty() {
            break;
        }
    }
    Some(start..end)
}

/// Whether `header` gives the top-level `field` a value, on its own line or the ones after it.
#[must_use]
pub fn frontmatter_field_present(header: &[String], field: &str) -> bool {
    top_level_field(header, field).is_some_and(|lines| {
        lines.len() > 1
            || header[lines.start]
                .split_once(':')
                .is_some_and(|(_, value)| !value.trim().is_empty())
    })
}

/// Sets the top-level `field` in place, or takes it out, with every line of its old value. A
/// comment after a value on one line stays with the key. A new field goes last.
pub fn set_frontmatter_field(header: &mut Vec<String>, field: &str, value: Option<&str>) {
    let old = top_level_field(header, field);
    let comment = old
        .as_ref()
        .filter(|lines| lines.len() == 1)
        .and_then(|lines| header[lines.start].split_once(':'))
        .map_or("", |(_, value)| trailing_comment(value));
    let line = value.map(|value| format!("{field}: {value}{comment}"));
    match old {
        Some(lines) => {
            header.splice(lines, line);
        }
        None => header.extend(line),
    }
}

#[must_use]
pub fn skill_body(content: &str) -> String {
    match split_skill_frontmatter(content) {
        Some((_, body)) => body.trim_start_matches(['\n', '\r']).to_owned(),
        None => content.to_owned(),
    }
}

#[must_use]
pub fn editable_entrypoint(resource: &crate::resource::Resource) -> String {
    if resource.kind == crate::resource::ResourceKind::Skill {
        skill_body(&resource.entrypoint_content)
    } else {
        resource.entrypoint_content.clone()
    }
}

/// `content` with its frontmatter's `name` and `description` set to `slug` and `description`.
///
/// `content` may be a whole entrypoint, whose body keeps its bytes, or, from an editor that
/// shows only the body, a body alone; then `previous` (the entrypoint being replaced) gives the
/// frontmatter and the blank lines that separated it from its body, and the body ends with one
/// newline. A top-level key's indented continuation lines go with it. Every other key keeps its
/// line, order, and quoting, a whole entrypoint keeps its line endings and what comes before its
/// header, and content whose two keys already match is returned unchanged.
/// Content with no frontmatter of its own or in `previous` stays as it is; delivery frames it.
#[must_use]
pub fn with_skill_identity(
    content: &str,
    previous: Option<&str>,
    slug: &str,
    description: &str,
) -> String {
    let whole = split_frontmatter_verbatim(content);
    let (before, line_end) = whole
        .as_ref()
        .and_then(|_| opening_marker(content))
        .unwrap_or(("", "\n"));
    let is_whole = whole.is_some();
    let (header, tail) = match whole {
        Some((header, body)) => (header, Cow::Borrowed(body)),
        None => match previous.and_then(split_frontmatter_verbatim) {
            Some((header, previous_body)) => {
                let body = content.trim_start_matches(['\n', '\r']).trim_end();
                let tail = if body.is_empty() {
                    Cow::Borrowed("")
                } else {
                    let rest = previous_body.trim_start_matches(['\n', '\r']);
                    // An editor's text ends its lines in `\n`, so the whole file does.
                    let separator =
                        previous_body[..previous_body.len() - rest.len()].replace('\r', "");
                    Cow::Owned(format!("{separator}{body}\n"))
                };
                (header, tail)
            }
            None => return content.to_owned(),
        },
    };
    let mut rebuilt = header.clone();
    set_frontmatter_field(&mut rebuilt, "name", Some(&yaml_scalar(slug)));
    set_frontmatter_field(&mut rebuilt, "description", Some(&yaml_scalar(description)));
    if is_whole && rebuilt == header {
        return content.to_owned();
    }
    let header = rebuilt.join(line_end);
    format!("{before}---{line_end}{header}{line_end}---{line_end}{tail}")
}

/// What comes before the header's opening marker, and how its line ends.
fn opening_marker(content: &str) -> Option<(&str, &'static str)> {
    let opened = &content[..frontmatter_span(content)?.header.start];
    let line_end = if opened.ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    Some((&opened[..opened.rfind("---")?], line_end))
}

/// Renders `value` as a single-line YAML scalar that is safe to interpolate after `key: `.
///
/// Simple strings stay plain so existing native output is unchanged. Anything YAML could
/// reinterpret (indicators, `: `, ` #`, reserved words, numbers, surrounding whitespace,
/// newlines, or other non-printable characters) is emitted as an escaped double-quoted scalar,
/// so untrusted text can never add keys or close the frontmatter block.
#[must_use]
pub fn yaml_scalar(value: &str) -> String {
    if is_plain_yaml_safe(value) {
        return value.to_owned();
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        match character {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            character if needs_yaml_escape(character) => {
                let _ = write!(quoted, "\\u{:04X}", u32::from(character));
            }
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

const fn needs_yaml_escape(character: char) -> bool {
    matches!(
        character,
        '\u{0}'..='\u{1f}'
            | '\u{7f}'..='\u{9f}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{feff}'
            | '\u{fffe}'
            | '\u{ffff}'
    )
}

fn is_plain_yaml_safe(value: &str) -> bool {
    const RESERVED: &[&str] = &[
        "~", "null", "true", "false", "yes", "no", "on", "off", "y", "n", ".inf", "-.inf", "+.inf",
        ".nan",
    ];
    let Some(first) = value.chars().next() else {
        return false;
    };
    value.trim() == value
        && !"-?:,[]{}#&*!|>'\"%@`".contains(first)
        && !value.chars().any(needs_yaml_escape)
        && !value.contains(": ")
        && !value.contains(" #")
        && !value.ends_with(':')
        && !RESERVED
            .iter()
            .any(|reserved| value.eq_ignore_ascii_case(reserved))
        && value.parse::<f64>().is_err()
        && !value.starts_with("0x")
        && !value.starts_with("0o")
}

/// Decodes a single-line YAML scalar emitted by [`yaml_scalar`] or written by hand.
///
/// Double-quoted scalars are unescaped, single-quoted scalars collapse `''`, and plain scalars
/// keep the historical behaviour of trimming stray quote characters.
#[must_use]
pub fn decode_yaml_scalar(value: &str) -> String {
    let value = value.trim();
    if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
        return unescape_double_quoted(&value[1..value.len() - 1]);
    }
    if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
        return value[1..value.len() - 1].replace("''", "'");
    }
    value.trim_matches(['"', '\'']).to_owned()
}

fn unescape_double_quoted(inner: &str) -> String {
    let mut decoded = String::with_capacity(inner.len());
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            decoded.push(character);
            continue;
        }
        let Some(escape) = characters.next() else {
            decoded.push('\\');
            break;
        };
        let hex_digits = match escape {
            'x' => 2,
            'u' => 4,
            'U' => 8,
            _ => 0,
        };
        if hex_digits > 0 {
            let digits = characters.by_ref().take(hex_digits).collect::<String>();
            match u32::from_str_radix(&digits, 16)
                .ok()
                .and_then(char::from_u32)
            {
                Some(character) if digits.len() == hex_digits => decoded.push(character),
                _ => {
                    decoded.push('\\');
                    decoded.push(escape);
                    decoded.push_str(&digits);
                }
            }
            continue;
        }
        match escape {
            'n' => decoded.push('\n'),
            'r' => decoded.push('\r'),
            't' | '\t' => decoded.push('\t'),
            '0' => decoded.push('\0'),
            'a' => decoded.push('\u{7}'),
            'b' => decoded.push('\u{8}'),
            'e' => decoded.push('\u{1b}'),
            'f' => decoded.push('\u{c}'),
            'v' => decoded.push('\u{b}'),
            ' ' => decoded.push(' '),
            'N' => decoded.push('\u{85}'),
            '_' => decoded.push('\u{a0}'),
            'L' => decoded.push('\u{2028}'),
            'P' => decoded.push('\u{2029}'),
            '"' | '\\' | '/' => decoded.push(escape),
            other => {
                decoded.push('\\');
                decoded.push(other);
            }
        }
    }
    decoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_leading_block_is_found_at_one_boundary() {
        for (text, expected) in [
            ("---\na: 1\n---\nBody\n", Some(("a: 1\n", Some("Body\n")))),
            ("\u{feff}---\na: 1\n---\n", Some(("a: 1\n", Some("")))),
            ("\n \n---\na: 1\n---\nB", Some(("a: 1\n", Some("B")))),
            ("--- \na: 1\n  ---\nB", Some(("a: 1\n", Some("B")))),
            (
                "---\r\na: 1\r\n---\r\nB\r\n",
                Some(("a: 1\r\n", Some("B\r\n"))),
            ),
            ("---\n---\n", Some(("", Some("")))),
            ("---\na: 1\n", Some(("a: 1\n", None))),
            ("---", Some(("", None))),
            ("----\na: 1\n----\n", None),
            ("Body\n---\na: 1\n---\n", None),
            ("<!-- c -->\n---\na: 1\n---\n", None),
            ("", None),
        ] {
            let found = frontmatter_span(text)
                .map(|span| (&text[span.header], span.body.map(|body| &text[body..])));
            assert_eq!(found, expected, "{text:?}");
        }
    }

    #[test]
    fn a_boolean_is_read_in_any_case_and_before_a_comment() {
        for (value, expected) in [
            (" true", Some(true)),
            (" True", Some(true)),
            (" FALSE ", Some(false)),
            (" true # deploys to prod", Some(true)),
            (" false\t# manual", Some(false)),
            (" true#no comment", None),
            (" # only a comment", None),
            (" yes", None),
            ("", None),
        ] {
            assert_eq!(yaml_bool(value), expected, "{value:?}");
        }
    }

    #[test]
    fn identity_rewrites_only_name_and_description() {
        let content = "---\nname: old\nallowed-tools: 'Read'\ndescription: >\n  Old text\n  wraps\nmetadata:\n  owner: me\n---\n\n# Body\n";
        assert_eq!(
            with_skill_identity(content, None, "review", "Checks: diffs"),
            "---\nname: review\nallowed-tools: 'Read'\ndescription: \"Checks: diffs\"\nmetadata:\n  owner: me\n---\n\n# Body\n"
        );
    }

    #[test]
    fn matching_identity_keeps_the_bytes() {
        let content = "---\nname: review\ndescription: Checks diffs\n---\n# Body";
        assert_eq!(
            with_skill_identity(content, None, "review", "Checks diffs"),
            content
        );
    }

    #[test]
    fn a_body_takes_the_previous_frontmatter() {
        let previous = "---\nname: review\nlicense: MIT\ndescription: Old\n---\n\n# Old\n";
        assert_eq!(skill_body(previous), "# Old");
        assert_eq!(
            with_skill_identity("# New", Some(previous), "review", "New"),
            "---\nname: review\nlicense: MIT\ndescription: New\n---\n\n# New\n"
        );
    }

    #[test]
    fn rebuilding_keeps_the_body_where_it_was() {
        assert_eq!(
            with_skill_identity(
                "---\nname: old\ndescription: Old\n---\n# Review\r\n\n  indented",
                None,
                "review",
                "New"
            ),
            "---\nname: review\ndescription: New\n---\n# Review\r\n\n  indented"
        );
        let previous = "---\nname: review\ndescription: Old\n---\n# Old\n";
        assert_eq!(
            with_skill_identity("# New\n", Some(previous), "review", "New"),
            "---\nname: review\ndescription: New\n---\n# New\n"
        );
        assert_eq!(
            with_skill_identity("", Some(previous), "review", "New"),
            "---\nname: review\ndescription: New\n---\n"
        );
    }

    #[test]
    fn rebuilding_keeps_line_endings_the_mark_before_the_header_and_comments() {
        assert_eq!(
            with_skill_identity(
                "\u{feff}---\r\nname: old\r\ndescription: Old\r\n---\r\n# Review\r\n",
                None,
                "review",
                "New"
            ),
            "\u{feff}---\r\nname: review\r\ndescription: New\r\n---\r\n# Review\r\n"
        );
        let commented = |name: &str, description: &str| {
            format!(
                "---\nname: {name} # the folder's name\ndescription: {description}  # short\n---\n"
            )
        };
        assert_eq!(
            with_skill_identity(&commented("old", "\"Old: # one\""), None, "review", "New"),
            commented("review", "New")
        );
        assert_eq!(
            with_skill_identity(&commented("review", "New"), None, "review", "New"),
            commented("review", "New"),
            "a comment is no reason to rewrite a matching key"
        );
    }

    /// The editor writes `\n`, so a body from it doesn't join a header that ends in `\r\n`.
    #[test]
    fn a_body_from_the_editor_makes_the_whole_file_end_lines_one_way() {
        assert_eq!(
            with_skill_identity(
                "# New\nText",
                Some("---\r\nname: review\r\ndescription: Old\r\n---\r\n\r\n# Old\r\n"),
                "review",
                "New"
            ),
            "---\nname: review\ndescription: New\n---\n\n# New\nText\n"
        );
    }

    #[test]
    fn the_declared_description_is_read_as_discovery_reads_it() {
        let declared = frontmatter_description;
        assert_eq!(
            declared("---\nname: a\ndescription: Reviews a screen.\n---\n# A\n").as_deref(),
            Some("Reviews a screen.")
        );
        assert_eq!(
            declared("---\ndescription: \"Checks: diffs\"\n---\n").as_deref(),
            Some("Checks: diffs")
        );
        assert_eq!(
            declared("---\ndescription: >\n  Old text\n  wraps\nname: a\n---\n").as_deref(),
            Some("Old text wraps")
        );
        assert_eq!(declared("---\nname: a\ndescription: \"\"\n---\n"), None);
        assert_eq!(declared("---\nname: a\n---\n"), None);
        assert_eq!(declared("description: Not frontmatter\n"), None);
    }

    #[test]
    fn a_wrapped_description_is_read_whole_and_survives_a_rewrite() {
        for (written, read) in [
            (
                "Reviews diffs and\n  flags risks.",
                "Reviews diffs and flags risks.",
            ),
            (
                "\"Reviews: diffs\n  and \\\"risks\\\"\"",
                "Reviews: diffs and \"risks\"",
            ),
            ("'It''s for\n  reviews'", "It's for reviews"),
            ("One\n\n  Two", "One\nTwo"),
            ("Reviews diffs\n  # a comment", "Reviews diffs"),
            (">2\n  Reviews\n  diffs", "Reviews diffs"),
            ("|2-\n  Reviews\n  diffs", "Reviews\ndiffs"),
            ("> # folded\n  Reviews\n  diffs", "Reviews diffs"),
            ("> 5 files", "> 5 files"),
        ] {
            let content = format!("---\ndescription: {written}\nname: a\n---\nBody\n");
            assert_eq!(
                frontmatter_description(&content).as_deref(),
                Some(read),
                "{written}"
            );
            let rewritten = with_skill_identity(&content, None, "b", read);
            assert_eq!(
                frontmatter_description(&rewritten).as_deref(),
                Some(read),
                "{rewritten}"
            );
            assert!(rewritten.contains("\nname: b\n"), "{rewritten}");
        }
    }

    #[test]
    fn a_closed_quote_takes_no_further_line() {
        assert_eq!(
            frontmatter_description("---\ndescription: \"Done\"\n  stray\n---\n").as_deref(),
            Some("Done")
        );
    }

    #[test]
    fn a_non_ascii_space_is_text_never_indentation() {
        assert_eq!(
            frontmatter_description("---\ndescription: >\n  First\n  \u{3000}second\n---\n")
                .as_deref(),
            Some("First \u{3000}second")
        );
        assert_eq!(
            frontmatter_description("---\ndescription: >\n  \u{3000}First\n  second\n---\n")
                .as_deref(),
            Some("First second")
        );
        for unindented in ["\u{3000}second", " \u{a0}second"] {
            assert_eq!(
                frontmatter_description(&format!(
                    "---\ndescription: >\n  First\n{unindented}\n---\n"
                ))
                .as_deref(),
                Some("First")
            );
        }
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_field_is_set_at_the_top_level_with_every_line_of_its_old_value() {
        for (header, field, value, expected) in [
            (
                "metadata:\n  model: inner",
                "model",
                Some("outer"),
                "metadata:\n  model: inner\nmodel: outer",
            ),
            (
                "metadata:\n  name: x\nname: old\nmodel: m",
                "name",
                Some("new"),
                "metadata:\n  name: x\nname: new\nmodel: m",
            ),
            (
                "metadata:\n  model: inner",
                "model",
                None,
                "metadata:\n  model: inner",
            ),
            (
                "description: >\n  one\n\n  two\n\nmodel: m",
                "description",
                Some("short"),
                "description: short\n\nmodel: m",
            ),
            (
                "tools:\n- Read\n- Bash\nmodel: m",
                "tools",
                None,
                "model: m",
            ),
            ("name: a\nnames: b", "names", None, "name: a"),
        ] {
            let mut edited = lines(header);
            set_frontmatter_field(&mut edited, field, value);
            assert_eq!(edited, lines(expected), "{field} in {header:?}");
        }
    }

    #[test]
    fn only_a_top_level_value_makes_a_field_present() {
        for (header, present) in [
            ("description: Reviews", true),
            ("description:\n  Reviews", true),
            ("description:", false),
            ("metadata:\n  description: inner", false),
        ] {
            assert_eq!(
                frontmatter_field_present(&lines(header), "description"),
                present,
                "{header:?}"
            );
        }
    }

    #[test]
    fn content_without_frontmatter_stays_as_it_is() {
        assert_eq!(
            with_skill_identity("# Review", None, "review", "d"),
            "# Review"
        );
        assert_eq!(
            with_skill_identity("# Review", Some("# Old"), "review", "d"),
            "# Review"
        );
        assert_eq!(skill_body("# Review\n"), "# Review\n");
    }
}
