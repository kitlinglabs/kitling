//! Marketplace listings as read models.
//!
//! The plugins a catalog lists, where each one's files are, what its names claim, the parts a
//! plugin declares that Kitling does not import, and why a member only partly works on its own.
//! The `harnesses` crate parses catalogs into these.

use domain::trust::remote_text;
use domain::upstream::{
    CommitId, GitReference, PluginDefinition, ProposedSource, UpstreamFile, UpstreamName,
    UpstreamPath,
};

/// What a catalog's or plugin's name claims, for a flag on its page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CatalogFlag {
    /// The name is a known marketplace's, from a repository that is not that marketplace's.
    Lookalike { known: &'static str },
    /// The name claims to be official or a harness maker's, or uses characters outside ASCII.
    ClaimsOfficial,
    /// The owner imitates `known`, an owner the user follows or a harness maker.
    LookalikeOwner { known: String },
}

/// Where one plugin's files are.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PluginSource {
    /// A folder of the marketplace repository, relative to the marketplace root (`None` for the
    /// root itself).
    Folder(Option<UpstreamPath>),
    /// Another git repository (or another folder or commit of one), validated by the source
    /// rules.
    Repository(ProposedSource),
    /// A kind of source Kitling does not fetch: a package manager, an archive download, or a
    /// command. The words say which.
    NotImported(&'static str),
    /// A git source that breaks the source rules (another transport, credentials, an unsafe
    /// path), or an entry too large to keep. The text is sanitised.
    Refused(String),
}

/// One catalog entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogPlugin {
    /// The identifier users install by; never shown as the plugin's identity.
    pub name: UpstreamName,
    /// Display text, sanitised.
    pub display_name: String,
    /// Display text, sanitised.
    pub description: String,
    /// Display only: the pin keys on the files' digest.
    pub version: Option<String>,
    pub category: Option<String>,
    pub source: PluginSource,
    /// What the plugin's name or display name claims that its repository is not.
    pub flags: Vec<CatalogFlag>,
    /// For an entry that defines its plugin itself (`strict: false`): its member fields, as the
    /// JSON object the plugin reader overlays on the plugin's manifest
    /// (`harnesses::marketplace::plugin::plugin_contents`).
    pub definition: Option<PluginDefinition>,
    /// The parts such an entry declares that Kitling does not import (its hooks, MCP servers,
    /// …).
    pub declares: Vec<NotImported>,
}

/// A parsed marketplace catalog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarketplaceCatalog {
    /// Display text, sanitised; the marketplace is shown by its repository.
    pub name: String,
    pub plugins: Vec<CatalogPlugin>,
    /// Entries left out: a name that is not a usable identifier or repeats one, and every entry
    /// past [`MAX_CATALOG_PLUGINS`].
    pub unreadable: usize,
    pub flags: Vec<CatalogFlag>,
}

impl MarketplaceCatalog {
    /// The entry named `name`.
    #[must_use]
    pub fn plugin(&self, name: &UpstreamName) -> Option<&CatalogPlugin> {
        self.plugins.iter().find(|plugin| &plugin.name == name)
    }
}

/// A part of a plugin Kitling does not import.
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
    /// Plain words for a list ("Hooks, MCP servers").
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

/// Why a member only partly works outside its plugin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LossyReason {
    /// It names the plugin's folder (`${CLAUDE_PLUGIN_ROOT}`, `${PLUGIN_ROOT}`), which a
    /// harness sets only for a plugin it loaded itself.
    UsesPluginFolder,
    /// It reaches outside its own folder (`../`), which Kitling does not deliver.
    UsesOutsideFiles,
}

impl LossyReason {
    /// The reason, as the tooltip of "Partly works".
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::UsesPluginFolder => "Uses files from its plugin.",
            Self::UsesOutsideFiles => "Uses files outside its folder.",
        }
    }
}

/// Plugin folder variables a member may name.
const PLUGIN_ROOT_VARIABLES: [&str; 3] = [
    "${CLAUDE_PLUGIN_ROOT}",
    "${CLAUDE_PLUGIN_DATA}",
    "${PLUGIN_ROOT}",
];

/// Why the member `files` (relative to the member) would only partly work once delivered on
/// their own, or `None`.
#[must_use]
pub fn lossy_reason(files: &[UpstreamFile]) -> Option<LossyReason> {
    lossy_reason_of(
        files
            .iter()
            .map(|file| (file.path.as_str(), file.content.as_slice())),
    )
}

/// [`lossy_reason`] over borrowed `(path, content)` pairs, so a caller holding the text
/// elsewhere copies nothing.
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
///
/// # Errors
///
/// Returns the words for a source that is Not imported or refused.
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

/// A plugin a Project's committed Claude Code settings enable (a team plugin)./// A plugin a Project's committed Claude Code settings enable.
///
/// Its marketplace is one the same file declares.
/// Untrusted: whoever committed the file chose both names, so it is only ever offered
/// for review.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct TeamPlugin {
    /// The plugin's name in its marketplace.
    pub plugin: String,
    /// The repository the marketplace is fetched from (`github.com/acme/tools`).
    pub repository: String,
}

// --- What names claim -------------------------------------------------------------------

/// The GitHub owner whose repositories may use Anthropic's reserved marketplace names and words.
const ANTHROPIC_OWNER: &str = "anthropics";
/// The GitHub owner whose repositories may use `OpenAI`'s words.
const OPENAI_OWNER: &str = "openai";

/// Owners every user is taken to know: the harness makers' (their repositories hold the
/// official marketplaces and skills).
pub const MAKER_OWNERS: [&str; 2] = [ANTHROPIC_OWNER, OPENAI_OWNER];

/// The shortest folded owner compared by edit distance, or found extended with a word; shorter
/// owners are too often one edit apart, or a common word, by chance.
const MIN_EDIT_DISTANCE_CHARS: usize = 4;

/// Marketplace names Claude Code reserves for repositories under [`ANTHROPIC_OWNER`]
/// (`harness-compatibility.md`).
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

/// Words that claim to speak for a harness maker, and the owner whose repositories may use them.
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

/// Whether the repository `identity` (lower-case host and owner/repository) is on GitHub under
/// `owner`.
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

/// Each start of `name` that ends just before one of its separators.
fn separator_prefixes(name: &str) -> impl Iterator<Item = &str> {
    name.char_indices()
        .filter(|(_, character)| !character.is_ascii_alphanumeric())
        .map(|(at, _)| &name[..at])
}

/// `name` as [`squash`] folds it, with `rn` read as `m` and `vv` as `w`.
fn fold_owner(name: &str) -> String {
    squash(name).replace("rn", "m").replace("vv", "w")
}

/// Whether two folded owners are the same, or one edit apart and both at least
/// [`MIN_EDIT_DISTANCE_CHARS`] long.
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

/// Whether `owner`, cut at one of its separators, has the folded owner `known` on one side and
/// more of a name on the other. A `known` under [`MIN_EDIT_DISTANCE_CHARS`] is too common a word
/// (`aws`, `ai`, `go`) to count.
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

/// `name` lower case, with only its ASCII letters and digits, and the confusable characters
/// folded to one spelling.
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
