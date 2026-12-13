//! Marketplace listings as read models.
//!
//! The plugins a catalog lists, where each one's files are, what its names claim, the parts a
//! plugin declares that Kitling does not import, and why a member only partly works on its own.
//! The `harnesses` crate parses catalogs into these.

use domain::harness::HarnessId;
use domain::trust::remote_text;
use domain::upstream::{
    CommitId, GitReference, PluginDefinition, ProposedSource, UpstreamFile, UpstreamName,
    UpstreamPath,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CatalogFlag {
    Lookalike { known: &'static str },
    ClaimsOfficial,
    LookalikeOwner { known: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PluginSource {
    Folder(Option<UpstreamPath>),
    Repository(ProposedSource),
    NotImported(&'static str),
    Refused(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogPlugin {
    /// The identifier users install by; never shown as the plugin's identity.
    pub name: UpstreamName,
    pub display_name: String,
    pub description: String,
    pub version: Option<String>,
    pub category: Option<String>,
    pub source: PluginSource,
    pub flags: Vec<CatalogFlag>,
    /// For an entry that defines its plugin itself (`strict: false`): its member fields, as the
    /// JSON object the plugin reader overlays on the plugin's manifest
    /// (`harnesses::marketplace::plugin::plugin_contents`).
    pub definition: Option<PluginDefinition>,
    pub declares: Vec<NotImported>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarketplaceCatalog {
    pub name: String,
    pub plugins: Vec<CatalogPlugin>,
    pub unreadable: usize,
    pub flags: Vec<CatalogFlag>,
}

impl MarketplaceCatalog {
    #[must_use]
    pub fn plugin(&self, name: &UpstreamName) -> Option<&CatalogPlugin> {
        self.plugins.iter().find(|plugin| &plugin.name == name)
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum NotImported {
    Hooks,
    McpServers,
    LspServers,
    Settings,
    Monitors,
    OutputStyles,
    Executables,
    Apps,
    /// Commands written inline in the manifest instead of in a file.
    InlineCommands,
}

impl NotImported {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hooks => "Hooks",
            Self::McpServers => "MCP servers",
            Self::LspServers => "Language servers",
            Self::Settings => "Settings",
            Self::Monitors => "Monitors",
            Self::OutputStyles => "Output styles",
            Self::Executables => "Programs in bin",
            Self::Apps => "Apps",
            Self::InlineCommands => "Inline commands",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LossyReason {
    UsesPluginFolder,
    UsesOutsideFiles,
}

impl LossyReason {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::UsesPluginFolder => "Uses files from its plugin.",
            Self::UsesOutsideFiles => "Uses files outside its folder.",
        }
    }
}

const PLUGIN_ROOT_VARIABLES: [&str; 3] = [
    "${CLAUDE_PLUGIN_ROOT}",
    "${CLAUDE_PLUGIN_DATA}",
    "${PLUGIN_ROOT}",
];

#[must_use]
pub fn lossy_reason(files: &[UpstreamFile]) -> Option<LossyReason> {
    lossy_reason_of(
        files
            .iter()
            .map(|file| (file.path.as_str(), file.content.as_slice())),
    )
}

#[must_use]
pub fn lossy_reason_of<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
) -> Option<LossyReason> {
    let texts = files
        .into_iter()
        .filter_map(|(path, content)| std::str::from_utf8(content).ok().map(|text| (path, text)));
    let mut outside = false;
    for (path, text) in texts {
        if PLUGIN_ROOT_VARIABLES
            .iter()
            .any(|variable| text.contains(variable))
        {
            return Some(LossyReason::UsesPluginFolder);
        }
        outside |= is_markdown(path) && text.contains("../");
    }
    outside.then_some(LossyReason::UsesOutsideFiles)
}

fn is_markdown(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

/// Resolves `source` against the marketplace it was read from.
///
/// A folder of the catalog repository is read at `commit`, the commit the catalog was read at
/// (never its moving reference); another repository is the one the catalog names.
pub fn plugin_location(
    catalog: &ProposedSource,
    commit: &CommitId,
    source: &PluginSource,
) -> Result<ProposedSource, String> {
    match source {
        PluginSource::Folder(path) => Ok(ProposedSource {
            url: catalog.url.clone(),
            reference: Some(
                GitReference::parse(commit.as_str())
                    .map_err(|error| remote_text(&error.message))?,
            ),
            path: join(catalog.path.as_ref(), path.clone())?,
        }),
        PluginSource::Repository(location) => Ok(location.clone()),
        PluginSource::NotImported(what) => Err(format!("{what}: not imported")),
        PluginSource::Refused(reason) => Err(reason.clone()),
    }
}

fn join(
    root: Option<&UpstreamPath>,
    path: Option<UpstreamPath>,
) -> Result<Option<UpstreamPath>, String> {
    match (root, path) {
        (None, path) => Ok(path),
        (Some(root), None) => Ok(Some(root.clone())),
        (Some(root), Some(path)) => UpstreamPath::parse(&format!("{root}/{path}"))
            .map(Some)
            .map_err(|error| remote_text(&error.message)),
    }
}

/// A plugin a Project's committed harness settings (`.claude/settings.json` or
/// `.codex/config.toml`) enable (a team plugin).
///
/// Its marketplace is one the same file declares.
/// Untrusted: whoever committed the file chose both names, so it is only ever offered
/// for review.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct TeamPlugin {
    pub harness: HarnessId,
    pub plugin: String,
    pub repository: String,
}

// --- What names claim -------------------------------------------------------------------

const ANTHROPIC_OWNER: &str = "anthropics";
const OPENAI_OWNER: &str = "openai";

pub const MAKER_OWNERS: [&str; 2] = [ANTHROPIC_OWNER, OPENAI_OWNER];

const MIN_EDIT_DISTANCE_CHARS: usize = 4;

const KNOWN_MARKETPLACES: [&str; 19] = [
    "claude-code-marketplace",
    "claude-code-plugins",
    "claude-plugins-official",
    "anthropic-marketplace",
    "anthropic-plugins",
    "agent-skills",
    "anthropic-agent-skills",
    "life-sciences",
    "knowledge-work-plugins",
    "claude-for-legal",
    "claude-for-financial-services",
    "financial-services-plugins",
    "first-party-plugins",
    "claude-tag-plugins",
    "claude-community",
    "claude-plugins-community",
    "healthcare",
    "anthropic-plugin-directory",
    "claude-plugin-directory",
];

const MAKER_WORDS: [(&str, &str); 4] = [
    ("anthropic", ANTHROPIC_OWNER),
    ("claude", ANTHROPIC_OWNER),
    ("openai", OPENAI_OWNER),
    ("codex", OPENAI_OWNER),
];

/// What `name` claims that the repository `identity` is not.
///
/// Names compare as Claude Code compares them (case, and any run of other characters as one
/// separator), with simple ASCII confusables folded (`0` as `o`, `1` and `l` as `i`) and
/// separators ignored, so `c1aude-plugins0fficial` reads as `claude-plugins-official`.
#[must_use]
pub fn catalog_flags(name: &str, identity: &str) -> Vec<CatalogFlag> {
    let identity = identity.to_ascii_lowercase();
    let squashed = squash(name);
    let mut flags = Vec::new();
    if let Some(known) = KNOWN_MARKETPLACES
        .iter()
        .find(|known| squash(known) == squashed && !owned_by(&identity, ANTHROPIC_OWNER))
    {
        flags.push(CatalogFlag::Lookalike { known });
    }
    let maker_repository = MAKER_OWNERS.iter().any(|owner| owned_by(&identity, owner));
    let claims_maker = MAKER_WORDS
        .iter()
        .any(|(word, owner)| squashed.contains(&squash(word)) && !owned_by(&identity, owner));
    let claims_official = squashed.contains(&squash("official")) && !maker_repository;
    if !name.is_ascii() || claims_maker || claims_official {
        flags.push(CatalogFlag::ClaimsOfficial);
    }
    flags
}

fn owned_by(identity: &str, owner: &str) -> bool {
    identity
        .strip_prefix("github.com/")
        .and_then(|path| path.strip_prefix(owner))
        .is_some_and(|rest| rest.starts_with('/'))
}

/// The owner among `known` that `owner` imitates, if any. The same owner in another case is
/// not an imitation, since owners are case-insensitive.
///
/// Owners are compared folded ([`fold_owner`]: case, separators, the ASCII confusables `0` as
/// `o` and `1` and `l` as `i`, and `rn` as `m` and `vv` as `w`). An imitation:
///
/// - reads the same folded (`anthrop1cs`, `acrne` for `acme`);
/// - is one edit (a letter changed, added, or dropped) from it folded, when both are at least
///   four characters (`anthropic`, `acne`);
/// - or is it with a word added before or after a separator (`anthropics-ai`, `ai_openai`),
///   when it is at least four characters folded (`aws-samples` does not imitate `aws`).
pub fn lookalike_owner<'a>(
    owner: &str,
    known: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let folded = fold_owner(owner);
    if folded.is_empty() {
        return None;
    }
    known.into_iter().find(|known| {
        if known.eq_ignore_ascii_case(owner) {
            return false;
        }
        let known_folded = fold_owner(known);
        !known_folded.is_empty()
            && (within_one_edit(&folded, &known_folded)
                || extends_with_separator(owner, &known_folded))
    })
}

/// The harness maker whose owner name the repository `owner/repository` is named after, if
/// not its own.
///
/// The repository's name is named after a maker when it is mostly the maker's name (the same,
/// or one edit from it), or starts with it up to a separator.
///
/// `evil/anthropics-skills` and `evil/openai-official` name a maker;
/// `anthropics/anthropics-skills` names none, nor do names that only mention one
/// (`langchain-openai`, `anthropic-sdk`). Names compare folded, as [`lookalike_owner`] folds
/// them.
#[must_use]
pub fn maker_name_in_repository(owner: &str, repository: &str) -> Option<&'static str> {
    let folded = fold_owner(repository);
    MAKER_OWNERS.into_iter().find(|maker| {
        let maker_folded = fold_owner(maker);
        !maker.eq_ignore_ascii_case(owner)
            && (within_one_edit(&folded, &maker_folded)
                || separator_prefixes(repository).any(|prefix| fold_owner(prefix) == maker_folded))
    })
}

fn separator_prefixes(name: &str) -> impl Iterator<Item = &str> {
    name.char_indices()
        .filter(|(_, character)| !character.is_ascii_alphanumeric())
        .map(|(at, _)| &name[..at])
}

fn fold_owner(name: &str) -> String {
    squash(name).replace("rn", "m").replace("vv", "w")
}

fn within_one_edit(left: &str, right: &str) -> bool {
    if left == right {
        return true;
    }
    let (left, right): (Vec<char>, Vec<char>) = (left.chars().collect(), right.chars().collect());
    if left.len().min(right.len()) < MIN_EDIT_DISTANCE_CHARS {
        return false;
    }
    let (shorter, longer) = if left.len() <= right.len() {
        (&left, &right)
    } else {
        (&right, &left)
    };
    if longer.len() - shorter.len() > 1 {
        return false;
    }
    let prefix = shorter
        .iter()
        .zip(longer.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let skip = usize::from(shorter.len() == longer.len());
    shorter.get(prefix + skip..) == longer.get(prefix + 1..)
}

fn extends_with_separator(owner: &str, known: &str) -> bool {
    known.chars().count() >= MIN_EDIT_DISTANCE_CHARS
        && owner
            .char_indices()
            .filter(|(_, character)| !character.is_ascii_alphanumeric())
            .any(|(at, character)| {
                let (before, after) = (&owner[..at], &owner[at + character.len_utf8()..]);
                (fold_owner(before) == known && !fold_owner(after).is_empty())
                    || (fold_owner(after) == known && !fold_owner(before).is_empty())
            })
}

fn squash(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| match character.to_ascii_lowercase() {
            '0' => 'o',
            '1' | 'l' => 'i',
            other => other,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{MAKER_OWNERS, lookalike_owner, maker_name_in_repository};

    #[test]
    fn an_owner_that_reads_like_a_known_one_is_a_lookalike() {
        let known = [
            "acme",
            "anthropics",
            "abc",
            "aws",
            "ai",
            "go",
            "widget",
            "micro",
        ];
        for (owner, expected, why) in [
            ("anthrop1cs", Some("anthropics"), "a digit for a letter"),
            ("Anthr0pics", Some("anthropics"), "case folds too"),
            ("ac-me", Some("acme"), "separators fold"),
            ("acrne", Some("acme"), "rn reads as m"),
            ("rnicro", Some("micro"), "rn reads as m"),
            ("vvidget", Some("widget"), "vv reads as w"),
            ("anthropic", Some("anthropics"), "one letter dropped"),
            ("anthropicss", Some("anthropics"), "one letter added"),
            ("anthrapics", Some("anthropics"), "one letter changed"),
            ("acne", Some("acme"), "one letter changed"),
            ("acmes", Some("acme"), "one letter added"),
            ("acme-corp", Some("acme"), "a word after a separator"),
            ("antrhopics", None, "two edits"),
            ("acm", None, "an edit under four characters"),
            ("abd", None, "an edit of a short owner"),
            ("ab", None, "an edit of a short owner"),
            ("aws-samples", None, "a word after a short owner"),
            ("ai-tools", None, "a word after a short owner"),
            ("awesome_ai", None, "a word before a short owner"),
            ("go-kit", None, "a word after a short owner"),
            ("acmecorp", None, "a word with no separator"),
            ("my-acmes-tools", None, "words on both sides"),
            ("Anthropics", None, "the same owner"),
            ("ACME", None, "the same owner"),
            ("acme", None, "the same owner"),
            ("widget", None, "the same owner"),
            ("globex", None, "unrelated"),
            ("initech", None, "unrelated"),
            ("corner", None, "unrelated, though rn folds"),
            ("--", None, "nothing left once folded"),
        ] {
            assert_eq!(lookalike_owner(owner, known), expected, "{owner}: {why}");
        }
    }

    #[test]
    fn harness_makers_are_known_owners() {
        for (owner, expected) in [
            ("0penai", Some("openai")),
            ("opena1", Some("openai")),
            ("openai-labs", Some("openai")),
            ("open-ai-labs", Some("openai")),
            ("ai_openai", Some("openai")),
            ("anthropics-ai", Some("anthropics")),
            ("anthr0pics-hq", Some("anthropics")),
            ("globex-labs", None),
        ] {
            assert_eq!(lookalike_owner(owner, MAKER_OWNERS), expected, "{owner}");
        }
    }

    /// The maker's name must be most of the repository's name, or its first word: a repository
    /// that only mentions a maker is not named after it.
    #[test]
    fn a_repository_named_after_another_owners_maker_is_found() {
        for (owner, repository, expected) in [
            ("evil", "anthropics-skills", Some("anthropics")),
            ("evil", "Anthr0pics_Skills", Some("anthropics")),
            ("evil", "anthr0pic", Some("anthropics")),
            ("someone", "openai-official", Some("openai")),
            ("someone", "Open-AI_skills", Some("openai")),
            ("anthropics", "anthropics-skills", None),
            ("Anthropics", "anthropics-skills", None),
            ("openai", "skills", None),
            ("acme", "release-notes", None),
            ("acme", "anthropic-notes", None),
            ("langchain-ai", "langchain-openai", None),
            ("someone", "anthropic-sdk", None),
            ("someone", "skills-for-openai", None),
            ("someone", "openaiskills", None),
            ("someone", "awesome-anthropics", None),
        ] {
            assert_eq!(
                maker_name_in_repository(owner, repository),
                expected,
                "{owner}/{repository}"
            );
        }
    }
}
