//! The Kitling directory: public skills and marketplaces Discover lists.
//!
//! The directory is one JSON file in this repository, compiled into the app, so it needs no host,
//! key, or request and reaches people with each release. Listing is not a review: every entry
//! still goes through the install preview.
//!
//! Only the app's Discover page reads it; no protocol request, CLI command, or MCP tool reaches
//! it, so third-party text never reaches an agent through Kitling (Decisions, "Discovery is
//! app-only"). Search is local: nothing a person types leaves the Mac.

use crate::catalog::{CatalogTransport, FetchError, FetchLimits, read_capped};
use chrono::NaiveDate;
use domain::discover_link::DiscoverLink;
use domain::skill_frontmatter::frontmatter_description;
use domain::trust::visible_text;
use domain::upstream::ProposedSource;
use harnesses::spec::codec::{MARKDOWN_FRONTMATTER, codec_or_passthrough};
use serde::Deserialize;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const BUNDLED_DIRECTORY: &[u8] = include_bytes!("../catalog/kitling-directory.json");

const MAX_INSTRUCTIONS_BYTES: u64 = 32 * 1024;

const INSTRUCTIONS_LIMITS: FetchLimits = FetchLimits {
    bytes: MAX_INSTRUCTIONS_BYTES + 1,
    body_timeout: Duration::from_secs(30),
};

const CONTENTS_LIMITS: FetchLimits = FetchLimits {
    bytes: 8 * 1024 * 1024,
    body_timeout: Duration::from_secs(30),
};
const MAX_SKILLS_LISTED: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instructions {
    /// Its Markdown, without frontmatter. Untrusted: hidden characters show as their code points.
    pub text: String,
    /// The whole description from its frontmatter, which the directory may list cut short.
    pub description: Option<String>,
    pub shortened: bool,
}

const DIRECTORY_FORMAT: &str = "kitling-directory/1";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    #[default]
    Skill,
    Marketplace,
    Repository,
}

/// How the Popular tab orders the directory. The numbers are never blended into one score.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PopularSort {
    #[default]
    MostInstalls,
    MostStars,
    MostActive,
    FromMakers,
}

/// One entry. Every text field is remote text, to be sanitised for display; the identity is the
/// URL and path, never the name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub kind: EntryKind,
    pub name: String,
    pub source: ProposedSource,
    pub owner: String,
    pub repository: String,
    pub description: String,
    pub updated: Option<NaiveDate>,
    pub created: Option<NaiveDate>,
    pub licence: Option<String>,
    pub installs: Option<u64>,
    pub stars: u32,
    pub active_weeks: u8,
    pub skills: Option<u32>,
    /// On the hand-kept list of makers. It says who publishes this, never that it is safe.
    pub maker: bool,
    pub collected: NaiveDate,
}

impl DirectoryEntry {
    #[must_use]
    pub fn identity(&self) -> String {
        format!("{}/{}", self.owner, self.repository)
    }

    #[must_use]
    pub fn key(&self) -> String {
        let identity = self.identity();
        match &self.source.path {
            Some(path) => format!("{identity}/{path}"),
            None => identity,
        }
        .to_ascii_lowercase()
    }
}

#[derive(Deserialize)]
struct DirectoryFile {
    format: String,
    collected: String,
    entries: Vec<FileEntry>,
}

#[derive(Deserialize)]
struct FileEntry {
    #[serde(default)]
    kind: EntryKind,
    name: String,
    owner: String,
    repository: String,
    path: Option<String>,
    description: String,
    licence: Option<String>,
    installs: Option<u64>,
    stars: u32,
    active_weeks: u8,
    skills: Option<u32>,
    #[serde(default)]
    maker: bool,
    updated: Option<String>,
    created: Option<String>,
}

fn date(text: Option<&str>) -> Option<NaiveDate> {
    text?.parse().ok()
}

/// The entries of a directory file, leaving out any the source rules refuse. A file in another
/// format, or one that doesn't parse, lists nothing.
#[must_use]
pub fn parse_directory(bytes: &[u8]) -> Vec<Arc<DirectoryEntry>> {
    let Ok(file) = serde_json::from_slice::<DirectoryFile>(bytes) else {
        return Vec::new();
    };
    if file.format != DIRECTORY_FORMAT {
        return Vec::new();
    }
    let Some(collected) = date(Some(&file.collected)) else {
        return Vec::new();
    };
    file.entries
        .into_iter()
        .filter_map(|entry| {
            let url = format!("https://github.com/{}/{}", entry.owner, entry.repository);
            let source = ProposedSource::parse(&url, None, entry.path.as_deref()).ok()?;
            Some(Arc::new(DirectoryEntry {
                kind: entry.kind,
                name: entry.name,
                source,
                owner: entry.owner,
                repository: entry.repository,
                description: entry.description,
                updated: date(entry.updated.as_deref()),
                created: date(entry.created.as_deref()),
                licence: entry.licence,
                installs: entry.installs,
                stars: entry.stars,
                active_weeks: entry.active_weeks.min(26),
                skills: entry.skills,
                maker: entry.maker,
                collected,
            }))
        })
        .collect()
}

#[must_use]
pub fn bundled_directory() -> Vec<Arc<DirectoryEntry>> {
    static CACHE: OnceLock<Vec<Arc<DirectoryEntry>>> = OnceLock::new();
    CACHE
        .get_or_init(|| parse_directory(BUNDLED_DIRECTORY))
        .clone()
}

/// `entries` in `sort`'s order. An entry's key breaks any tie, so the order is stable.
///
/// Stars and active weeks belong to a repository, not a skill, so those two sorts show each
/// repository once, by its most-installed entry. From the makers lists only the makers'
/// marketplaces and repositories.
#[must_use]
pub fn sorted_directory(
    entries: &[Arc<DirectoryEntry>],
    sort: PopularSort,
) -> Vec<Arc<DirectoryEntry>> {
    let mut sorted: Vec<Arc<DirectoryEntry>> = entries
        .iter()
        .filter(|entry| {
            sort != PopularSort::FromMakers || (entry.maker && entry.kind != EntryKind::Skill)
        })
        .cloned()
        .collect();
    sorted.sort_by_cached_key(|entry| {
        let installs = entry.installs.unwrap_or(0);
        let stars = u64::from(entry.stars);
        let weeks = u64::from(entry.active_weeks);
        let numbers = match sort {
            PopularSort::MostInstalls => [installs, stars, 0],
            PopularSort::MostStars | PopularSort::FromMakers => [stars, weeks, installs],
            PopularSort::MostActive => [weeks, stars, installs],
        };
        (numbers.map(Reverse), entry.key())
    });
    if sort != PopularSort::MostInstalls {
        let mut seen = HashSet::new();
        sorted.retain(|entry| seen.insert(entry.identity().to_ascii_lowercase()));
    }
    sorted
}

/// A repository with several skills of its own in the directory, listed as one row. Its numbers
/// are never summed: its best skill's stand for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    pub owner: String,
    pub repository: String,
    pub source: ProposedSource,
    /// Most installed first; never empty.
    pub members: Vec<Arc<DirectoryEntry>>,
}

impl Bundle {
    #[must_use]
    pub fn identity(&self) -> String {
        format!("{}/{}", self.owner, self.repository)
    }

    #[must_use]
    pub fn best(&self) -> &Arc<DirectoryEntry> {
        &self.members[0]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PopularRow {
    Entry {
        entry: Arc<DirectoryEntry>,
        top_installs: Option<u64>,
    },
    Bundle(Arc<Bundle>),
}

/// Where a listed skill's `SKILL.md` can be read on its own, without fetching its repository.
///
/// Only a skill's own folder on GitHub, whose path needs no escaping. Built from the validated
/// address, so it is always `https://`.
#[must_use]
pub fn instructions_url(entry: &DirectoryEntry) -> Option<String> {
    if entry.kind != EntryKind::Skill || !entry.source.url.host().eq_ignore_ascii_case("github.com")
    {
        return None;
    }
    let path = entry.source.path.as_ref()?.as_str();
    if !path
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "-_./".contains(ch))
    {
        return None;
    }
    let page = entry.source.url.web_page();
    let repository = page.get("https://github.com/".len()..)?;
    Some(format!(
        "https://raw.githubusercontent.com/{repository}/HEAD/{path}/SKILL.md"
    ))
}

/// Where a listed repository's file list can be read without fetching the repository, so its
/// page can name its skills. Only a repository on GitHub.
#[must_use]
pub fn contents_url(entry: &DirectoryEntry) -> Option<String> {
    if entry.kind == EntryKind::Skill || !entry.source.url.host().eq_ignore_ascii_case("github.com")
    {
        return None;
    }
    let page = entry.source.url.web_page();
    let repository = page.get("https://github.com/".len()..)?;
    Some(format!(
        "https://api.github.com/repos/{repository}/git/trees/HEAD?recursive=1"
    ))
}

#[derive(Deserialize)]
struct RepositoryTree {
    tree: Vec<TreeEntry>,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
struct TreeEntry {
    path: String,
}

/// The skills of a repository as a Markdown list, each linked to its `SKILL.md`. Folders of the
/// repository's own tests and examples count too: Install offers them as well.
fn list_skills(tree: &RepositoryTree, entry: &DirectoryEntry) -> Instructions {
    let page = entry.source.url.web_page();
    let within = entry
        .source
        .path
        .as_ref()
        .map(domain::upstream::UpstreamPath::as_str);
    let mut skills = tree
        .tree
        .iter()
        .filter_map(|file| {
            let folder = match file.path.rsplit_once('/') {
                Some((folder, "SKILL.md")) => folder,
                None if file.path == "SKILL.md" => "",
                _ => return None,
            };
            if within.is_some_and(|within| {
                folder != within
                    && folder
                        .strip_prefix(within)
                        .is_none_or(|rest| !rest.starts_with('/'))
            }) || !folder
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "-_./ ".contains(ch))
            {
                return None;
            }
            let name = folder.rsplit('/').next().filter(|name| !name.is_empty());
            Some((name.unwrap_or(&entry.name), file.path.replace(' ', "%20")))
        })
        .collect::<Vec<_>>();
    skills.sort_unstable();
    let shortened = tree.truncated || skills.len() > MAX_SKILLS_LISTED;
    skills.truncate(MAX_SKILLS_LISTED);
    Instructions {
        text: skills
            .iter()
            .map(|(name, path)| format!("- [{name}]({page}/blob/HEAD/{path})"))
            .collect::<Vec<_>>()
            .join("\n"),
        description: None,
        shortened,
    }
}

fn read_contents(
    entry: &DirectoryEntry,
    url: &str,
    transport: &dyn CatalogTransport,
) -> Result<Instructions, FetchError> {
    let bytes = transport.open(url, CONTENTS_LIMITS).and_then(|reader| {
        read_capped(reader, CONTENTS_LIMITS.bytes)
            .map_err(|error| FetchError::Offline(error.to_string()))
    })?;
    let tree = serde_json::from_slice::<RepositoryTree>(&bytes)
        .map_err(|error| FetchError::Offline(error.to_string()))?;
    let listed = list_skills(&tree, entry);
    if listed.text.is_empty() {
        return Err(FetchError::Offline(
            "the repository lists no skills".to_owned(),
        ));
    }
    Ok(listed)
}

/// What to read of `entry` before installing it: a skill's instructions, or a repository's list
/// of skills.
pub fn read_instructions(
    entry: &DirectoryEntry,
    transport: &dyn CatalogTransport,
) -> Option<Result<Instructions, FetchError>> {
    if let Some(url) = contents_url(entry) {
        return Some(read_contents(entry, &url, transport));
    }
    let url = instructions_url(entry)?;
    Some(
        transport
            .open(&url, INSTRUCTIONS_LIMITS)
            .and_then(|reader| {
                let mut bytes = Vec::new();
                reader
                    .take(MAX_INSTRUCTIONS_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|error| FetchError::Offline(error.to_string()))?;
                Ok(parse_instructions(bytes))
            }),
    )
}

/// What to show of a `SKILL.md`: its body, cut to the cap if it is longer. `visible_text` is per
/// line because it would show the line breaks themselves as code points.
fn parse_instructions(mut bytes: Vec<u8>) -> Instructions {
    let cap = usize::try_from(MAX_INSTRUCTIONS_BYTES).unwrap_or(usize::MAX);
    let shortened = bytes.len() > cap;
    bytes.truncate(cap);
    let content = String::from_utf8_lossy(&bytes);
    Instructions {
        text: codec_or_passthrough(MARKDOWN_FRONTMATTER)
            .parse_body(&content, None)
            .lines()
            .map(|line| visible_text(&line.replace('\t', "    ")))
            .collect::<Vec<_>>()
            .join("\n"),
        description: frontmatter_description(&content).map(|description| {
            visible_text(&description.split_whitespace().collect::<Vec<_>>().join(" "))
        }),
        shortened,
    }
}

fn sort_numbers(sort: PopularSort, entry: &DirectoryEntry, installs: u64) -> [Reverse<u64>; 3] {
    let stars = u64::from(entry.stars);
    let weeks = u64::from(entry.active_weeks);
    match sort {
        PopularSort::MostInstalls => [installs, stars, 0],
        PopularSort::MostStars | PopularSort::FromMakers => [stars, weeks, installs],
        PopularSort::MostActive => [weeks, stars, installs],
    }
    .map(Reverse)
}

/// The Popular list: one row per repository, in `sort`'s order.
///
/// An entry of the repository's own (a marketplace, a repository of skills) stands for its skills,
/// at its best skill's place; two or more skills with none become a [`Bundle`]; one skill is its
/// own row. From the makers lists the makers' marketplaces and repositories alone, as
/// [`sorted_directory`] does.
#[must_use]
pub fn popular_rows(entries: &[Arc<DirectoryEntry>], sort: PopularSort) -> Vec<PopularRow> {
    if sort == PopularSort::FromMakers {
        return sorted_directory(entries, sort)
            .into_iter()
            .map(|entry| PopularRow::Entry {
                entry,
                top_installs: None,
            })
            .collect();
    }
    let mut repositories: HashMap<String, Vec<Arc<DirectoryEntry>>> = HashMap::new();
    for entry in entries {
        repositories
            .entry(entry.identity().to_ascii_lowercase())
            .or_default()
            .push(Arc::clone(entry));
    }
    let mut rows: Vec<_> = repositories
        .into_values()
        .filter_map(|mut group| {
            group.sort_by_cached_key(|entry| (Reverse(entry.installs.unwrap_or(0)), entry.key()));
            let installs = group.first()?.installs.unwrap_or(0);
            let own = group.iter().find(|entry| entry.kind != EntryKind::Skill);
            let (row, numbers, key) = match (own, group.as_slice()) {
                (Some(own), _) => (
                    PopularRow::Entry {
                        entry: Arc::clone(own),
                        top_installs: (own.installs.is_none() && installs > 0).then_some(installs),
                    },
                    sort_numbers(sort, own, installs),
                    own.key(),
                ),
                (None, [only]) => (
                    PopularRow::Entry {
                        entry: Arc::clone(only),
                        top_installs: None,
                    },
                    sort_numbers(sort, only, installs),
                    only.key(),
                ),
                (None, [best, ..]) => (
                    PopularRow::Bundle(Arc::new(Bundle {
                        owner: best.owner.clone(),
                        repository: best.repository.clone(),
                        source: ProposedSource {
                            url: best.source.url.clone(),
                            reference: None,
                            path: None,
                        },
                        members: group.clone(),
                    })),
                    sort_numbers(sort, best, installs),
                    best.key(),
                ),
                (None, []) => return None,
            };
            Some((numbers, key, row))
        })
        .collect();
    rows.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));
    rows.into_iter().map(|(_, _, row)| row).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkedEntry {
    Entry(Arc<DirectoryEntry>),
    Bundle(Arc<Bundle>),
    Skill {
        bundle: Arc<Bundle>,
        skill: Arc<DirectoryEntry>,
    },
}

/// The entry `link` names in `entries`, matched without regard to case.
///
/// `None` when the directory does not list it. A link only finds what the directory lists: it
/// never names a repository for the app to fetch.
#[must_use]
pub fn linked_entry(entries: &[Arc<DirectoryEntry>], link: &DiscoverLink) -> Option<LinkedEntry> {
    let identity = format!("{}/{}", link.owner(), link.repository()).to_ascii_lowercase();
    let repository: Vec<Arc<DirectoryEntry>> = entries
        .iter()
        .filter(|entry| entry.identity().to_ascii_lowercase() == identity)
        .cloned()
        .collect();
    let row = popular_rows(&repository, PopularSort::MostInstalls)
        .into_iter()
        .next()?;
    let Some(name) = link.skill() else {
        return Some(match row {
            PopularRow::Entry { entry, .. } => LinkedEntry::Entry(entry),
            PopularRow::Bundle(bundle) => LinkedEntry::Bundle(bundle),
        });
    };
    let skill = repository
        .iter()
        .find(|entry| entry.kind == EntryKind::Skill && entry.name.eq_ignore_ascii_case(name))?;
    Some(match row {
        PopularRow::Entry { entry, .. } if Arc::ptr_eq(&entry, skill) => LinkedEntry::Entry(entry),
        PopularRow::Bundle(bundle) => LinkedEntry::Skill {
            bundle,
            skill: Arc::clone(skill),
        },
        // The repository's own entry stands for its skills on Popular, so the skill opens among
        // them, as a search for it would show them.
        PopularRow::Entry { entry: own, .. } => {
            let mut members: Vec<Arc<DirectoryEntry>> = repository
                .iter()
                .filter(|entry| entry.kind == EntryKind::Skill)
                .cloned()
                .collect();
            members.sort_by_cached_key(|entry| (Reverse(entry.installs.unwrap_or(0)), entry.key()));
            LinkedEntry::Skill {
                bundle: Arc::new(Bundle {
                    owner: own.owner.clone(),
                    repository: own.repository.clone(),
                    source: ProposedSource {
                        url: own.source.url.clone(),
                        reference: None,
                        path: None,
                    },
                    members,
                }),
                skill: Arc::clone(skill),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(kind: &str, name: &str, repository: &str, installs: &str) -> String {
        format!(
            r#"{{"kind":"{kind}","name":"{name}","owner":"acme","repository":"{repository}",
               "path":{path},"description":"","licence":null,"installs":{installs},"stars":5,
               "active_weeks":1,"updated":null,"created":null}}"#,
            path = if kind == "skill" {
                format!(r#""skills/{name}""#)
            } else {
                "null".to_owned()
            }
        )
    }

    fn row_names(rows: &[PopularRow]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                PopularRow::Entry { entry, .. } => entry.name.clone(),
                PopularRow::Bundle(bundle) => format!("bundle {}", bundle.identity()),
            })
            .collect()
    }

    fn skill_at(url: &str, path: &str) -> DirectoryEntry {
        DirectoryEntry {
            kind: EntryKind::Skill,
            source: ProposedSource::parse(url, None, Some(path))
                .unwrap_or_else(|error| panic!("{error}")),
            ..parse_directory(&file(&listed("skill", "tdd", "kit", "1")))[0]
                .as_ref()
                .clone()
        }
    }

    #[test]
    fn only_a_skill_on_github_has_instructions_to_read() {
        assert_eq!(
            instructions_url(&skill_at("https://github.com/acme/kit", "skills/tdd")).as_deref(),
            Some("https://raw.githubusercontent.com/acme/kit/HEAD/skills/tdd/SKILL.md")
        );
        assert_eq!(
            instructions_url(&skill_at("https://gitlab.com/acme/kit", "skills/tdd")),
            None,
            "another host"
        );
        assert_eq!(
            instructions_url(&skill_at("https://github.com/acme/kit", "skills/a+b")),
            None,
            "a path a URL would have to escape"
        );
        let mut marketplace = skill_at("https://github.com/acme/kit", "skills/tdd");
        marketplace.kind = EntryKind::Marketplace;
        assert_eq!(instructions_url(&marketplace), None, "not one skill");
    }

    #[test]
    fn a_repositorys_page_lists_its_skills() -> Result<(), serde_json::Error> {
        let mut kit = skill_at("https://github.com/acme/kit", "skills");
        assert_eq!(contents_url(&kit), None, "a skill shows its instructions");
        kit.kind = EntryKind::Repository;
        assert_eq!(
            contents_url(&kit).as_deref(),
            Some("https://api.github.com/repos/acme/kit/git/trees/HEAD?recursive=1")
        );
        let tree = serde_json::from_str(
            r#"{"sha": "1", "tree": [
                {"path": "SKILL.md"}, {"path": "skills/web/SKILL.md"},
                {"path": "skills/api/SKILL.md"}, {"path": "skills/api/notes.md"},
                {"path": "skills-old/x/SKILL.md"}, {"path": "skills/a](b/SKILL.md"}
            ]}"#,
        )?;
        let listed = list_skills(&tree, &kit);
        assert_eq!(
            listed.text,
            "- [api](https://github.com/acme/kit/blob/HEAD/skills/api/SKILL.md)\n\
             - [web](https://github.com/acme/kit/blob/HEAD/skills/web/SKILL.md)"
        );
        assert!(!listed.shortened);
        Ok(())
    }

    #[test]
    fn instructions_show_the_body_and_hidden_characters() {
        let read = parse_instructions(
            "---\nname: tdd\n---\n# Title\n\nFirst\tpart\u{200b}\n[link](https://x)\n"
                .as_bytes()
                .to_vec(),
        );
        assert_eq!(
            read.text,
            "# Title\n\nFirst    part⟦U+200B⟧\n[link](https://x)"
        );
        assert!(!read.shortened);
    }

    #[test]
    fn instructions_carry_their_whole_description() {
        let described = |content: &str| parse_instructions(content.as_bytes().to_vec()).description;
        assert_eq!(
            described(
                "---\nname: a\ndescription: >\n  Finds skills.\n  Use it\u{200b} often.\n---\n# A"
            )
            .as_deref(),
            Some("Finds skills. Use it⟦U+200B⟧ often.")
        );
        assert_eq!(described("---\nname: a\n---\n# A"), None);
        assert_eq!(described("# A"), None);
    }

    #[test]
    fn long_instructions_are_shortened() {
        let cap = usize::try_from(MAX_INSTRUCTIONS_BYTES).unwrap_or(0);
        let read = parse_instructions("é".repeat(cap).into_bytes());
        assert!(read.shortened);
        assert!(!read.text.contains('\n'));
    }

    #[test]
    fn popular_lists_each_repository_once() {
        let entries = parse_directory(&file(
            &[
                listed("skill", "small", "kit", "10"),
                listed("skill", "big", "kit", "90"),
                listed("skill", "alone", "solo", "50"),
                listed("skill", "docs", "plugins", "70"),
                listed("marketplace", "plugins", "plugins", "null"),
                listed("repository", "whole", "whole", "null"),
            ]
            .join(","),
        ));
        let rows = popular_rows(&entries, PopularSort::MostInstalls);
        assert_eq!(
            row_names(&rows),
            ["bundle acme/kit", "plugins", "alone", "whole"]
        );
        let PopularRow::Bundle(bundle) = &rows[0] else {
            panic!("a bundle");
        };
        assert_eq!(bundle.best().name, "big", "its best skill stands for it");
        assert_eq!(bundle.members.len(), 2);
        let PopularRow::Entry { top_installs, .. } = &rows[1] else {
            panic!("the marketplace's own entry");
        };
        assert_eq!(*top_installs, Some(70), "it shows what placed it");
        let PopularRow::Entry { top_installs, .. } = &rows[2] else {
            panic!("a skill alone");
        };
        assert_eq!(*top_installs, None, "a skill has its own count");
        assert!(
            bundle.source.path.is_none(),
            "Install all takes the repository"
        );
    }

    #[test]
    fn from_the_makers_lists_the_same_rows_as_before() {
        let entries = bundled_directory();
        assert_eq!(
            popular_rows(&entries, PopularSort::FromMakers).len(),
            sorted_directory(&entries, PopularSort::FromMakers).len()
        );
    }

    #[test]
    fn the_bundled_directory_has_one_row_per_repository() {
        let entries = bundled_directory();
        for sort in [
            PopularSort::MostInstalls,
            PopularSort::MostStars,
            PopularSort::MostActive,
        ] {
            let rows = popular_rows(&entries, sort);
            let mut seen = HashSet::new();
            for row in &rows {
                let identity = match row {
                    PopularRow::Entry { entry, .. } => entry.identity(),
                    PopularRow::Bundle(bundle) => bundle.identity(),
                };
                assert!(seen.insert(identity.to_ascii_lowercase()), "{identity}");
            }
        }
    }

    fn file(entries: &str) -> Vec<u8> {
        format!(
            r#"{{"format":"kitling-directory/1","collected":"2026-11-07","entries":[{entries}]}}"#
        )
        .into_bytes()
    }

    fn entry(name: &str, installs: &str, stars: u32, weeks: u8) -> String {
        format!(
            r#"{{"name":"{name}","owner":"acme","repository":"{name}","description":"","licence":null,
               "installs":{installs},"stars":{stars},"active_weeks":{weeks},"updated":null,"created":null}}"#
        )
    }

    fn names(entries: &[Arc<DirectoryEntry>]) -> Vec<&str> {
        entries.iter().map(|entry| entry.name.as_str()).collect()
    }

    fn link(repository: &str, skill: Option<&str>) -> DiscoverLink {
        DiscoverLink::new("acme", repository, skill).unwrap_or_else(|error| panic!("{error}"))
    }

    fn opened(linked: LinkedEntry) -> String {
        match linked {
            LinkedEntry::Entry(entry) => format!("entry {}", entry.name),
            LinkedEntry::Bundle(bundle) => format!("bundle {}", names(&bundle.members).join(",")),
            LinkedEntry::Skill { bundle, skill } => {
                format!("{} in {}", skill.name, names(&bundle.members).join(","))
            }
        }
    }

    #[test]
    fn a_link_opens_the_entry_popular_lists() {
        let entries = parse_directory(&file(
            &[
                listed("skill", "small", "kit", "10"),
                listed("skill", "big", "kit", "90"),
                listed("skill", "alone", "solo", "50"),
                listed("skill", "docs", "plugins", "70"),
                listed("skill", "notes", "plugins", "80"),
                listed("marketplace", "plugins", "plugins", "null"),
            ]
            .join(","),
        ));
        let cases = [
            (link("kit", None), Some("bundle big,small")),
            (link("Kit", Some("SMALL")), Some("small in big,small")),
            (link("solo", None), Some("entry alone")),
            (link("solo", Some("alone")), Some("entry alone")),
            (link("plugins", None), Some("entry plugins")),
            // The marketplace stands for its skills on Popular, so a skill opens among them.
            (link("plugins", Some("docs")), Some("docs in notes,docs")),
            (link("kit", Some("missing")), None),
            (link("solo", Some("small")), None),
            (link("plugins", Some("plugins")), None),
            (link("elsewhere", None), None),
        ];
        for (link, want) in cases {
            assert_eq!(
                linked_entry(&entries, &link).map(opened).as_deref(),
                want,
                "{}",
                link.url()
            );
        }
    }

    #[test]
    fn the_websites_links_open_in_the_bundled_directory() {
        let entries = bundled_directory();
        let linked = |owner: &str, repository: &str, skill: Option<&str>| {
            let link = DiscoverLink::new(owner, repository, skill)
                .unwrap_or_else(|error| panic!("{error}"));
            linked_entry(&entries, &link)
        };
        assert!(
            matches!(
                linked("mattpocock", "skills", Some("grill-me")),
                Some(LinkedEntry::Skill { ref skill, .. }) if skill.name == "grill-me"
            ),
            "a skill of a bundle"
        );
        assert!(
            matches!(
                linked("vercel-labs", "skills", Some("find-skills")),
                Some(LinkedEntry::Entry(ref entry)) if entry.name == "find-skills"
            ),
            "a skill alone in its repository"
        );
        assert!(
            matches!(
                linked("anthropics", "skills", None),
                Some(LinkedEntry::Entry(ref entry)) if entry.kind == EntryKind::Marketplace
            ),
            "a marketplace"
        );
    }

    #[test]
    fn the_bundled_directory_loads_offline() {
        let entries = bundled_directory();
        assert!(!entries.is_empty());
        let mut keys: Vec<String> = entries.iter().map(|entry| entry.key()).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), entries.len());
        assert!(entries.iter().all(|entry| match entry.kind {
            EntryKind::Skill =>
                entry.source.path.is_some() && entry.installs.is_some() && !entry.maker,
            EntryKind::Marketplace =>
                entry.source.path.is_none() && entry.installs.is_none() && entry.skills.is_none(),
            EntryKind::Repository => entry.installs.is_none() && entry.skills.is_some(),
        }));
        assert!(
            !sorted_directory(&entries, PopularSort::FromMakers).is_empty(),
            "the makers' sort lists something"
        );
    }

    #[test]
    fn each_sort_orders_by_its_own_number_then_the_next() {
        let entries = parse_directory(&file(
            &[
                entry("few-installs", "10", 900, 1),
                entry("many-installs", "500", 5, 2),
                entry("no-count", "null", 2000, 26),
                entry("no-count-quiet", "null", 3000, 0),
                entry("same-stars-busy", "null", 900, 9),
            ]
            .join(","),
        ));
        assert_eq!(
            names(&sorted_directory(&entries, PopularSort::MostInstalls)),
            [
                "many-installs",
                "few-installs",
                "no-count-quiet",
                "no-count",
                "same-stars-busy"
            ]
        );
        assert_eq!(
            names(&sorted_directory(&entries, PopularSort::MostStars)),
            [
                "no-count-quiet",
                "no-count",
                "same-stars-busy",
                "few-installs",
                "many-installs"
            ]
        );
        assert_eq!(
            names(&sorted_directory(&entries, PopularSort::MostActive)),
            [
                "no-count",
                "same-stars-busy",
                "many-installs",
                "few-installs",
                "no-count-quiet"
            ]
        );
    }

    #[test]
    fn a_tie_is_broken_by_the_entry_not_the_file_order() {
        let forward = parse_directory(&file(
            &[entry("a", "1", 1, 1), entry("b", "1", 1, 1)].join(","),
        ));
        let backward = parse_directory(&file(
            &[entry("b", "1", 1, 1), entry("a", "1", 1, 1)].join(","),
        ));
        for sort in [
            PopularSort::MostInstalls,
            PopularSort::MostStars,
            PopularSort::MostActive,
        ] {
            assert_eq!(names(&sorted_directory(&forward, sort)), ["a", "b"]);
            assert_eq!(names(&sorted_directory(&backward, sort)), ["a", "b"]);
        }
    }

    #[test]
    fn another_format_or_a_broken_file_lists_nothing() {
        assert!(parse_directory(b"not json").is_empty());
        assert!(
            parse_directory(
                br#"{"format":"kitling-directory/2","collected":"2026-11-07","entries":[]}"#
            )
            .is_empty()
        );
    }

    /// Stars describe the whole repository, so its skills don't fill the top of those sorts.
    #[test]
    fn stars_and_activity_show_a_repository_once() {
        let skill = |name: &str, installs: u32| {
            format!(
                r#"{{"name":"{name}","owner":"acme","repository":"skills","path":"skills/{name}",
                   "description":"","licence":null,"installs":{installs},"stars":9,"active_weeks":3,
                   "updated":null,"created":null}}"#
            )
        };
        let entries = parse_directory(&file(
            &[
                skill("quiet", 1),
                skill("loud", 500),
                entry("other", "2", 1, 1),
            ]
            .join(","),
        ));
        assert_eq!(
            names(&sorted_directory(&entries, PopularSort::MostStars)),
            ["loud", "other"]
        );
        assert_eq!(
            names(&sorted_directory(&entries, PopularSort::MostActive)),
            ["loud", "other"]
        );
        assert_eq!(
            names(&sorted_directory(&entries, PopularSort::MostInstalls)),
            ["loud", "other", "quiet"]
        );
    }

    #[test]
    fn from_the_makers_lists_only_their_marketplaces_and_repositories() {
        let row = |name: &str, kind: &str, stars: u32, maker: bool, extra: &str| {
            format!(
                r#"{{"kind":"{kind}","name":"{name}","owner":"acme","repository":"{name}",{extra}
                   "description":"","licence":null,"stars":{stars},"active_weeks":1,"maker":{maker},
                   "installs":null,"skills":null,"updated":null,"created":null}}"#
            )
        };
        let entries = parse_directory(&file(
            &[
                row("small", "marketplace", 5, true, ""),
                row("big", "repository", 50, true, ""),
                row("a-skill", "skill", 500, true, r#""path":"skills/a","#),
                row("not-a-maker", "marketplace", 900, false, ""),
            ]
            .join(","),
        ));
        assert_eq!(
            names(&sorted_directory(&entries, PopularSort::FromMakers)),
            ["big", "small"]
        );
    }

    #[test]
    fn an_entry_whose_folder_climbs_out_of_its_repository_is_left_out() {
        let entries = parse_directory(&file(
            r#"{"name":"bad","owner":"acme","repository":"bad","path":"../../etc","description":"",
                "licence":null,"installs":1,"stars":1,"active_weeks":1,"updated":null,"created":null}"#,
        ));
        assert!(entries.is_empty());
    }

    #[test]
    fn active_weeks_stay_within_the_window() {
        let entries = parse_directory(&file(&entry("a", "1", 1, 200)));
        assert_eq!(entries[0].active_weeks, 26);
    }

    #[test]
    fn a_skill_is_keyed_by_its_folder() {
        let entries = parse_directory(&file(
            r#"{"name":"Tdd","owner":"Acme","repository":"Skills","path":"skills/tdd","description":"",
                "licence":null,"installs":1,"stars":1,"active_weeks":1,"updated":null,"created":null}"#,
        ));
        assert_eq!(entries[0].identity(), "Acme/Skills");
        assert_eq!(entries[0].key(), "acme/skills/skills/tdd");
    }

    #[test]
    fn bundled_directory_is_memoized() {
        let first = bundled_directory();
        let second = bundled_directory();
        assert_eq!(first.len(), second.len());
        assert!(!first.is_empty());
        assert!(Arc::ptr_eq(&first[0], &second[0]));
    }
}
