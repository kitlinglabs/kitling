//! Trust flags and file approvals.
//!
//! A *trust flag* is a heuristic that points a reviewer at something worth reading. A file with
//! no flags is not safe: flags are hints.
//!
//! A *file approval* is the user's decision that one file, at one digest, of one Resource may be
//! delivered with its executable bit and, for an entrypoint or capability file, with its
//! capability fields. Approvals are machine-local: they never travel in a revision, export, sync
//! payload, or manifest, and an approval never carries over to changed bytes.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The reason a Target is lossy when capability fields were left out of its delivery.
pub const WITHOUT_PERMISSIONS_NOTE: &str = "Without tool permissions";

/// Labels a delivery whose capability fields were left out: lossy, with the reason. The one
/// labelling every plan and preview uses.
pub fn mark_without_permissions(
    compatibility: &mut crate::resource::Compatibility,
    note: &mut String,
) {
    *compatibility = crate::resource::Compatibility::Lossy;
    WITHOUT_PERMISSIONS_NOTE.clone_into(note);
}

/// What a trust flag points at.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrustFlagKind {
    /// A file with its executable bit set.
    Executable,
    /// A script by name or `#!`, whatever its mode.
    Script,
    /// Claude Code shell injection: `` !`command` `` runs when the skill loads.
    ShellInjection,
    /// A line that downloads or decodes code and runs it: `curl … | sh`, `eval "$(…)"`,
    /// `npx <url>`.
    FetchAndRun,
    /// An HTML comment, which a Markdown view hides.
    HtmlComment,
    /// Unicode tag, zero-width, or bidirectional characters.
    InvisibleCharacters,
    /// A long base64-like run.
    EncodedText,
    /// Something shaped like a key or token.
    LikelySecret,
    /// A very long line.
    LongLine,
    /// A description longer than a harness loads.
    LongDescription,
    /// A name that looks like another Resource's name.
    LookalikeName,
    /// A capability field: lets the agent do more without asking.
    Permission,
    /// A link to a URL shortener, paste or file-drop site, tunnel, request catcher, raw IP
    /// address, look-alike (punycode) domain, or a program fetched over plain `http://`.
    SuspiciousUrl,
    /// A command that reads keys, credentials, cookies or `.env` files.
    ReadsPrivateFiles,
    /// A command that sends a file to another host: `curl -F @`, `nc`, `scp` to a remote.
    UploadsData,
    /// A write to a harness's settings, hooks or MCP config, a shell profile, a launch agent,
    /// or git hooks.
    EditsAgentSettings,
    /// Text telling the agent to hide something from the user or ignore its instructions.
    ConcealmentPhrase,
}

impl TrustFlagKind {
    /// Every kind, in declaration order. `every_kind_is_listed` fails to compile when a new
    /// variant is added without listing it here, so per-kind tests cannot skip it.
    pub const ALL: [Self; 17] = [
        Self::Executable,
        Self::Script,
        Self::ShellInjection,
        Self::FetchAndRun,
        Self::HtmlComment,
        Self::InvisibleCharacters,
        Self::EncodedText,
        Self::LikelySecret,
        Self::LongLine,
        Self::LongDescription,
        Self::LookalikeName,
        Self::Permission,
        Self::SuspiciousUrl,
        Self::ReadsPrivateFiles,
        Self::UploadsData,
        Self::EditsAgentSettings,
        Self::ConcealmentPhrase,
    ];

    /// Plain-language label for the flag, with no reassurance.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Executable => "Script that can run",
            Self::Script => "Script",
            Self::ShellInjection => "Runs a command when loaded",
            Self::FetchAndRun => "Downloads and runs code",
            Self::HtmlComment => "Hidden comment",
            Self::InvisibleCharacters => "Invisible characters",
            Self::EncodedText => "Encoded text",
            Self::LikelySecret => "Looks like a key or token",
            Self::LongLine => "Very long line",
            Self::LongDescription => "Description too long",
            Self::LookalikeName => "Lookalike name",
            Self::Permission => "Permission",
            Self::SuspiciousUrl => "Unusual link",
            Self::ReadsPrivateFiles => "Reads private files",
            Self::UploadsData => "Sends files out",
            Self::EditsAgentSettings => "Changes agent settings",
            Self::ConcealmentPhrase => "Hiding or overriding instructions",
        }
    }
}

/// One trust flag on one file.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustFlag {
    pub kind: TrustFlagKind,
    /// Bundle-relative path the flag is about.
    pub path: String,
    /// One-based line of the first match, when the flag is about text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// The capability field or lookalike name, when there is one. Untrusted text: show it
    /// through the sanitiser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What an approval lets a file do when it is delivered.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    /// Delivered executable. No longer asked about: scripts are delivered as they are. Kept so
    /// stored `executable` approvals and declines from older databases still load; they have
    /// no effect.
    Executable,
    /// Delivered with its capability fields.
    Permissions,
}

impl ApprovalKind {
    /// The stored name: `executable` or `permissions`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Executable => "executable",
            Self::Permissions => "permissions",
        }
    }

    /// The kind with stored name `name`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "executable" => Some(Self::Executable),
            "permissions" => Some(Self::Permissions),
            _ => None,
        }
    }
}

/// One approved file: a bundle path at a digest, for one kind of approval.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileApproval {
    pub path: String,
    pub digest: String,
    pub kind: ApprovalKind,
}

/// The approvals of one Resource.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ApprovedFiles(BTreeSet<FileApproval>);

impl ApprovedFiles {
    /// Whether the file at `path` with `digest` is approved for `kind`.
    #[must_use]
    pub fn approves(&self, path: &str, digest: &str, kind: ApprovalKind) -> bool {
        self.0.contains(&FileApproval {
            path: path.to_owned(),
            digest: digest.to_owned(),
            kind,
        })
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The approvals, in path order.
    pub fn iter(&self) -> impl Iterator<Item = &FileApproval> {
        self.0.iter()
    }
}

impl FromIterator<FileApproval> for ApprovedFiles {
    fn from_iter<T: IntoIterator<Item = FileApproval>>(approvals: T) -> Self {
        Self(approvals.into_iter().collect())
    }
}

/// Untrusted text made safe to show, the one sanitiser for every screen.
///
/// Control, bidirectional, zero-width, format, variation-selector, filler, and Unicode tag
/// characters in a folder name, file path, file content, or description are shown as
/// `⟦U+200B⟧`, so text cannot reorder or hide what is on screen.
#[must_use]
pub fn visible_text(text: &str) -> String {
    text.chars()
        .map(|character| {
            if is_hidden_character(character) {
                format!("⟦U+{:04X}⟧", u32::from(character))
            } else {
                character.to_string()
            }
        })
        .collect()
}

/// Longest remote text kept, in characters, before [`remote_text`] cuts it.
pub const MAX_REMOTE_TEXT_CHARS: usize = 1_024;

/// Text that came over the network, made safe to log, store, show, or return to an agent.
///
/// Covers git stderr, provider responses, catalog and plugin names, and fetched file text bound
/// for a log, the ledger, `last_error`, the UI, or an MCP response. The one sanitiser for remote
/// text: URL userinfo is redacted (an `insteadOf` rule can put a token into a URL git prints),
/// ANSI escape sequences (colours, cursor moves, terminal titles) are removed, other hidden
/// characters are shown as [`visible_text`] shows them, and the result is cut to
/// [`MAX_REMOTE_TEXT_CHARS`] characters.
#[must_use]
pub fn remote_text(text: &str) -> String {
    let visible = visible_text(&redact_userinfo(&strip_ansi(text)));
    if visible.chars().count() <= MAX_REMOTE_TEXT_CHARS {
        return visible;
    }
    let mut cut = visible
        .chars()
        .take(MAX_REMOTE_TEXT_CHARS)
        .collect::<String>();
    cut.push('…');
    cut
}

/// Removes ANSI escape sequences: CSI (`ESC [`, parameter bytes `0`–`?`, intermediate bytes
/// ` `–`/`, then one final byte `@`–`~`), OSC (`ESC ]` … BEL or `ESC \\`), and two-character
/// escapes. A sequence ends at the first byte outside its grammar, and never runs past a line
/// break, so a hostile `ESC ]` cannot swallow the text after it.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character != '\u{1b}' {
            out.push(character);
            continue;
        }
        match characters.peek() {
            Some('[') => {
                characters.next();
                while characters
                    .next_if(|next| ('\u{20}'..='\u{3f}').contains(next))
                    .is_some()
                {}
                characters.next_if(|next| ('@'..='~').contains(next));
            }
            Some(']') => {
                characters.next();
                while let Some(next) = characters.next_if(|next| *next != '\n' && *next != '\r') {
                    if next == '\u{7}' {
                        break;
                    }
                    if next == '\u{1b}' {
                        characters.next_if_eq(&'\\');
                        break;
                    }
                }
            }
            Some(next) if !next.is_control() => {
                characters.next();
            }
            _ => {}
        }
    }
    out
}

/// Replaces the userinfo of every `scheme://userinfo@host` in `text` with `***`.
#[must_use]
pub fn redact_userinfo(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("://") {
        let (before, after) = rest.split_at(index + 3);
        out.push_str(before);
        // The authority ends at the first character that cannot be part of it.
        let authority_end = after
            .find(|character: char| {
                character == '/' || character.is_whitespace() || is_hidden_character(character)
            })
            .unwrap_or(after.len());
        let authority = &after[..authority_end];
        if let Some(at) = authority.rfind('@') {
            out.push_str("***");
            out.push_str(&authority[at..]);
        } else {
            out.push_str(authority);
        }
        rest = &after[authority_end..];
    }
    out.push_str(rest);
    out
}

/// Whether `character` can hide or reorder text.
///
/// That is a control, Unicode format (bidirectional, zero-width, tag), variation-selector, or
/// filler character. [`visible_text`] shows these, and the invisible-characters trust flag looks
/// for them.
#[must_use]
pub fn is_hidden_character(character: char) -> bool {
    let code = u32::from(character);
    character.is_control()
        || is_format_character(code)
        || matches!(
            code,
            0xFE00..=0xFE0F | 0xE0100..=0xE01EF | 0x3164 | 0x115F | 0x1160 | 0xFFA0
        )
        || (0xE0000..=0xE007F).contains(&code)
}

/// Unicode format characters (general category Cf), which change how text is laid out or
/// joined without drawing anything: soft hyphen, Arabic letter mark, zero-width and
/// bidirectional controls, word joiners, the byte-order mark, interlinear annotations, and
/// the rest of the category's ranges outside the tag block.
const fn is_format_character(code: u32) -> bool {
    matches!(
        code,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
    )
}

/// Extensions of files an agent or a shell may run, whatever their mode.
const SCRIPT_EXTENSIONS: [&str; 15] = [
    "sh", "bash", "zsh", "fish", "py", "rb", "pl", "js", "mjs", "cjs", "ts", "ps1", "php", "lua",
    "command",
];

/// Whether `path` is a script by its mode or its name alone, so its bytes need no reading.
#[must_use]
pub fn script_by_name(path: &str, executable: bool) -> bool {
    executable
        || path.rsplit_once('.').is_some_and(|(stem, extension)| {
            !stem.is_empty()
                && !stem.ends_with('/')
                && SCRIPT_EXTENSIONS
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(extension))
        })
}

/// Whether a file's first bytes are a shebang (`#!`), which makes it a script in any mode.
#[must_use]
pub fn starts_with_shebang(prefix: &[u8]) -> bool {
    prefix.starts_with(b"#!")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character that can hide or reorder text is shown as its code point, once for the
    /// Project trust sheet and Approvals alike.
    #[test]
    fn visible_text_shows_invisible_and_format_characters() {
        for (hidden, shown) in [
            ('\u{00AD}', "⟦U+00AD⟧"),
            ('\u{061C}', "⟦U+061C⟧"),
            ('\u{200B}', "⟦U+200B⟧"),
            ('\u{202E}', "⟦U+202E⟧"),
            ('\u{2066}', "⟦U+2066⟧"),
            ('\u{FE0F}', "⟦U+FE0F⟧"),
            ('\u{E0100}', "⟦U+E0100⟧"),
            ('\u{E0041}', "⟦U+E0041⟧"),
            ('\u{3164}', "⟦U+3164⟧"),
            ('\u{115F}', "⟦U+115F⟧"),
            ('\u{0007}', "⟦U+0007⟧"),
        ] {
            assert_eq!(visible_text(&format!("a{hidden}b")), format!("a{shown}b"));
        }
        assert_eq!(visible_text("release-notes ✓ é"), "release-notes ✓ é");
    }

    /// Remote text is redacted, made visible, and bounded by one sanitiser.
    #[test]
    fn remote_text_redacts_credentials_shows_escapes_and_bounds_length() {
        let stderr = "fatal: could not read from https://x-access-token:ghp_secret@github.com/a/b \
                      or ssh://git@host/c\u{1b}[31m red \u{202E}evil";
        let clean = remote_text(stderr);
        assert!(!clean.contains("ghp_secret"), "{clean}");
        assert!(!clean.contains("x-access-token"), "{clean}");
        assert!(clean.contains("https://***@github.com/a/b"), "{clean}");
        assert!(clean.contains("ssh://***@host/c"), "{clean}");
        assert!(!clean.contains('\u{1b}'), "{clean}");
        assert!(
            !clean.contains("[31m"),
            "ANSI sequences are removed: {clean}"
        );
        assert!(clean.contains(" red "), "{clean}");
        assert_eq!(
            remote_text("a\u{1b}]0;title\u{7}b\u{1b}]8;;https://x\u{1b}\\c\u{1b}[1;2Hd\u{1b}"),
            "abcd"
        );
        // A sequence never runs past a line break or a byte outside its grammar.
        assert_eq!(
            remote_text("a\u{1b}]0;never closed\nfatal: shown"),
            "a⟦U+000A⟧fatal: shown"
        );
        assert_eq!(remote_text("a\u{1b}[12\u{e9}b"), "a\u{e9}b");
        assert_eq!(remote_text("a\u{1b}[31\nb"), "a⟦U+000A⟧b");
        assert!(clean.contains("⟦U+202E⟧"), "{clean}");
        assert_eq!(
            remote_text("plain https://github.com/a/b"),
            "plain https://github.com/a/b"
        );
        let long = remote_text(&"x".repeat(5_000));
        assert_eq!(long.chars().count(), MAX_REMOTE_TEXT_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn an_approval_binds_to_its_digest() {
        let approved = std::iter::once(FileApproval {
            path: "scripts/x.sh".into(),
            digest: "abc".into(),
            kind: ApprovalKind::Executable,
        })
        .collect::<ApprovedFiles>();
        assert!(approved.approves("scripts/x.sh", "abc", ApprovalKind::Executable));
        assert!(!approved.approves("scripts/x.sh", "abc", ApprovalKind::Permissions));
        assert!(!approved.approves("scripts/x.sh", "abd", ApprovalKind::Executable));
        assert!(!approved.approves("scripts/y.sh", "abc", ApprovalKind::Executable));
    }

    /// `ALL` holds every variant at its declaration index. The exhaustive match stops a new
    /// variant from compiling until it is listed.
    #[test]
    fn every_kind_is_listed() {
        for (index, kind) in TrustFlagKind::ALL.into_iter().enumerate() {
            let declared = match kind {
                TrustFlagKind::Executable => 0,
                TrustFlagKind::Script => 1,
                TrustFlagKind::ShellInjection => 2,
                TrustFlagKind::FetchAndRun => 3,
                TrustFlagKind::HtmlComment => 4,
                TrustFlagKind::InvisibleCharacters => 5,
                TrustFlagKind::EncodedText => 6,
                TrustFlagKind::LikelySecret => 7,
                TrustFlagKind::LongLine => 8,
                TrustFlagKind::LongDescription => 9,
                TrustFlagKind::LookalikeName => 10,
                TrustFlagKind::Permission => 11,
                TrustFlagKind::SuspiciousUrl => 12,
                TrustFlagKind::ReadsPrivateFiles => 13,
                TrustFlagKind::UploadsData => 14,
                TrustFlagKind::EditsAgentSettings => 15,
                TrustFlagKind::ConcealmentPhrase => 16,
            };
            assert_eq!(index, declared, "{kind:?}");
        }
    }

    #[test]
    fn labels_never_reassure() {
        for kind in TrustFlagKind::ALL {
            let label = kind.label().to_lowercase();
            for word in ["safe", "verified", "no issues"] {
                assert!(!label.contains(word), "{label}");
            }
        }
    }
}
