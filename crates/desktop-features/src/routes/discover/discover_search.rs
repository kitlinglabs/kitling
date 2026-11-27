//! Discover's search (sources plan Phase 9, design spec S7b): what a query finds, local first.
//!
//! - **Picks first.** Matching Kitling picks always lead, ranked among themselves by
//!   `domain::text_relevance` (the Prompt search ranking; catalogs are bounded, so no search
//!   index).
//! - **Then the rest of the Library's world**, ranked by relevance: the members of the Library's
//!   sources, and the marketplaces read this session or followed by the Library (their catalogs
//!   read from the git cache) with their plugins not installed yet. Nothing here touches the
//!   network.
//! - **Then the directory** ([`runtime::discovery`]), ranked by relevance. A repository already
//!   shown as a marketplace or pick is left out; one the Library already follows shows
//!   "Added", or Open when it is a marketplace the Library follows a plugin from.
//! - **By name.** A skill or pick whose name a Skill of the Library has, though no source of the
//!   Library holds it (adopted from an AI tool's folder, or written here), is "In your Library"
//!   ([`pick_in_library`], [`skill_in_library`]); its page offers Open in Library, and Install
//!   there asks Keep yours or Replace (the install's name question) rather than duplicating it.
//! - **Identity.** Every result is shown by its owner/repository; names are display text. Each
//!   result carries its flags ([`CatalogFlag`]): what its catalog's or plugin's name claims, and
//!   an owner that imitates one the user already follows or a harness maker's
//!   (`lookalike_owner`), or a repository named for a maker it is not from.
//! - **Install** goes through the existing reviewed path: a pick or plugin opens the Install
//!   sheet (S2); a repository is fetched anonymously and previewed in S2 (or, for a
//!   marketplace, opens Discover scoped to it); a marketplace opens its scope.

use crate::routes::discover::discover_presenters::{
    bundle_line, bundle_number, plugin_kind, sort_number, top_skill_installs,
};
use crate::routes::library::git_sheet_preview::PluginRef;
use crate::routes::library::sources_state::{SourcesState, follows_plugin};
use domain::catalog::{Catalog, CatalogEntry};
use domain::identifiers::ResourceId;
use domain::text_relevance::{TextQuery, rank};
use domain::trust::visible_text;
use domain::upstream::{UpstreamPath, UpstreamSourceKind};
use engine::marketplace::{CatalogFlag, PluginSource};
use engine::marketplace::{MAKER_OWNERS, lookalike_owner, maker_name_in_repository};
use engine::upstream::UpstreamSourceStatus;
use runtime::discovery::{
    Bundle, DirectoryEntry, EntryKind, PopularRow, PopularSort, popular_rows,
};
use runtime::sources::Marketplace;
use std::sync::Arc;

/// What a result is, and so what Install does.
#[derive(Clone, Debug)]
pub(crate) enum ResultKind {
    /// A Kitling pick: Install installs it in one click.
    Pick(Box<CatalogEntry>),
    /// A plugin of a marketplace read this session or followed, not installed: Install installs
    /// it in one click.
    Plugin(PluginRef),
    /// A marketplace read this session or followed: Open shows Discover scoped to it.
    Marketplace(Arc<Marketplace>),
    /// A Resource the Library already follows from a source.
    Member,
    /// A public repository from the directory: Install fetches it anonymously and installs it.
    Repository(Arc<DirectoryEntry>),
    /// Several skills of one repository, a Popular row: Open shows them.
    Bundle(Arc<Bundle>),
}

/// One search result, its text sanitised for display.
#[derive(Clone, Debug)]
pub(crate) struct DiscoverResult {
    /// Unique among the results; names its row's controls.
    pub(crate) key: String,
    pub(crate) name: String,
    /// The line under the name: owner/repository, the result's identity; empty for a pick,
    /// whose row shows the "Kitling pick" marker instead (its source is under Show details).
    pub(crate) identity: String,
    /// Verbatim, sanitised; never rendered as Markdown.
    pub(crate) description: String,
    /// What its names claim, and an owner that imitates a known one.
    pub(crate) flags: Vec<CatalogFlag>,
    /// On Popular, the best skill's installs of an entry that stands for its skills.
    pub(crate) top_installs: Option<u64>,
    pub(crate) kind: ResultKind,
}

impl DiscoverResult {
    /// The source installing this result records; `None` for one that installs nothing itself
    /// (a marketplace opens its plugins; a member is already in the Library), or a plugin
    /// Kitling does not fetch.
    #[cfg(test)]
    pub(crate) fn source_kind(&self) -> Option<UpstreamSourceKind> {
        match &self.kind {
            ResultKind::Pick(entry) => Some(entry.source_kind()),
            ResultKind::Plugin(plugin) => plugin
                .marketplace
                .catalog
                .plugin(&plugin.plugin)
                .and_then(|entry| plugin_kind(&plugin.marketplace, entry)),
            ResultKind::Repository(repository) => Some(repository.source.kind()),
            ResultKind::Marketplace(_) | ResultKind::Member | ResultKind::Bundle(_) => None,
        }
    }
}

/// The owners a lookalike is measured against: every owner the Library follows a source from
/// (a marketplace's own repository included), and the harness makers'.
pub(crate) fn known_owners(
    sources: &[UpstreamSourceStatus],
    catalog: Option<&Catalog>,
) -> Vec<String> {
    let mut owners: Vec<String> = MAKER_OWNERS
        .iter()
        .map(|owner| (*owner).to_owned())
        .collect();
    for status in sources {
        let kind = &status.source.kind;
        let owner = match kind {
            UpstreamSourceKind::KitlingCatalog { entry } => catalog
                .and_then(|catalog| catalog.entry(entry))
                .map(|entry| entry.source.owner().to_owned()),
            _ => Some(kind.owner().to_owned()),
        };
        owners.extend(owner);
        if let UpstreamSourceKind::Marketplace { catalog, .. } = kind {
            owners.push(catalog.url.owner().to_owned());
        }
    }
    owners.retain(|owner| !owner.is_empty());
    owners.sort_unstable_by_key(|owner| owner.to_ascii_lowercase());
    owners.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
    owners
}

/// The flags of the repository `identity` (owner/repository): an owner imitating one among
/// `known`, and a repository named for a harness maker it is not from.
pub(crate) fn owner_flags(identity: &str, known: &[String]) -> Vec<CatalogFlag> {
    let Some((owner, repository)) = identity.split_once('/') else {
        return Vec::new();
    };
    let mut flags: Vec<CatalogFlag> = lookalike_owner(owner, known.iter().map(String::as_str))
        .map(|known| CatalogFlag::LookalikeOwner {
            known: known.to_owned(),
        })
        .into_iter()
        .collect();
    flags.extend(
        maker_name_in_repository(owner, repository).map(|known| CatalogFlag::Lookalike { known }),
    );
    flags
}

/// Which kind of results a search shows: all of them, one skill each, or what stands for several.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ResultFilter {
    #[default]
    All,
    Skills,
    Collections,
}

impl ResultFilter {
    /// The filters, in the order the control shows them.
    pub(crate) const ALL: [Self; 3] = [Self::All, Self::Skills, Self::Collections];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Skills => "Skills",
            Self::Collections => "Collections",
        }
    }

    /// What "No … match" calls this kind.
    pub(crate) const fn noun(self) -> &'static str {
        match self {
            Self::All | Self::Skills => "skills",
            Self::Collections => "collections",
        }
    }

    /// Whether `result` is of this kind.
    pub(crate) fn keeps(self, result: &DiscoverResult) -> bool {
        match self {
            Self::All => true,
            Self::Skills => !result.is_collection(),
            Self::Collections => result.is_collection(),
        }
    }
}

/// What a local search looks through.
#[derive(Clone, Copy)]
pub(crate) struct LocalCatalogs<'a> {
    pub(crate) picks: Option<&'a Catalog>,
    pub(crate) sources: &'a [UpstreamSourceStatus],
    /// Marketplaces read this session (Add from Git, Open marketplace) and the Library's own.
    pub(crate) marketplaces: &'a [Arc<Marketplace>],
    /// The directory's repositories.
    pub(crate) directory: &'a [Arc<DirectoryEntry>],
}

/// One result before ranking, with the text its fields rank on.
struct Candidate {
    result: DiscoverResult,
    fields: [String; 4],
}

/// The picks, as candidates.
fn pick_candidates(catalog: Option<&Catalog>) -> impl Iterator<Item = Candidate> + '_ {
    catalog
        .map(|catalog| catalog.entries.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|entry| Candidate {
            fields: [
                entry.name.clone(),
                entry.id.to_string(),
                entry.summary.clone(),
                entry.category.label().to_owned(),
            ],
            result: DiscoverResult {
                key: format!("pick-{}", entry.id),
                name: visible_text(&entry.name),
                identity: String::new(),
                description: visible_text(&entry.summary),
                flags: Vec::new(),
                top_installs: None,
                kind: ResultKind::Pick(Box::new(entry.clone())),
            },
        })
}

/// The members of the Library's git and plugin sources (a pick is found as a pick, with
/// "Added").
fn member_candidates(sources: &[UpstreamSourceStatus]) -> impl Iterator<Item = Candidate> + '_ {
    sources
        .iter()
        .filter(|status| {
            !matches!(
                status.source.kind,
                UpstreamSourceKind::KitlingCatalog { .. }
            )
        })
        .flat_map(|status| {
            let identity = status.source.kind.short_name();
            status.members.iter().map(move |member| Candidate {
                fields: [
                    member.name.clone(),
                    identity.clone(),
                    member.description.clone(),
                    String::new(),
                ],
                result: DiscoverResult {
                    key: format!("member-{}", member.resource_id),
                    name: visible_text(&member.name),
                    identity: visible_text(&identity),
                    description: visible_text(&member.description),
                    flags: Vec::new(),
                    top_installs: None,
                    kind: ResultKind::Member,
                },
            })
        })
}

/// A marketplace (its catalog's name, its repository under it), then its plugins the Library
/// does not have.
fn marketplace_candidates(
    marketplace: &Arc<Marketplace>,
    sources: &[UpstreamSourceStatus],
    known: &[String],
) -> Vec<Candidate> {
    let identity = marketplace.source.url.short_name();
    let mut flags = marketplace.catalog.flags.clone();
    flags.extend(owner_flags(&identity, known));
    let mut candidates = vec![Candidate {
        fields: [
            marketplace.catalog.name.clone(),
            identity.clone(),
            String::new(),
            String::new(),
        ],
        result: DiscoverResult {
            key: format!("marketplace-{}", marketplace.source.url.identity()),
            name: visible_text(&marketplace.catalog.name),
            identity: visible_text(&identity),
            description: String::new(),
            flags,
            top_installs: None,
            kind: ResultKind::Marketplace(Arc::clone(marketplace)),
        },
    }];
    for plugin in &marketplace.catalog.plugins {
        if plugin_kind(marketplace, plugin).is_some_and(|kind| follows_plugin(sources, &kind)) {
            continue;
        }
        let location = match &plugin.source {
            PluginSource::Repository(location) => location.url.short_name(),
            _ => identity.clone(),
        };
        let mut flags = plugin.flags.clone();
        flags.extend(owner_flags(&location, known));
        candidates.push(Candidate {
            fields: [
                plugin.display_name.clone(),
                format!("{} {location}", plugin.name),
                plugin.description.clone(),
                plugin.category.clone().unwrap_or_default(),
            ],
            result: DiscoverResult {
                key: format!(
                    "plugin-{}-{}",
                    marketplace.source.url.identity(),
                    plugin.name
                ),
                name: visible_text(&plugin.display_name),
                identity: visible_text(&location),
                description: visible_text(&plugin.description),
                top_installs: None,
                kind: ResultKind::Plugin(PluginRef {
                    marketplace: Arc::clone(marketplace),
                    plugin: plugin.name.clone(),
                    flags: flags.clone(),
                }),
                flags,
            },
        });
    }
    candidates
}

/// `candidates` that match `query`, best first.
fn ranked(query: &TextQuery, candidates: Vec<Candidate>) -> impl Iterator<Item = DiscoverResult> {
    let fields: Vec<[&str; 4]> = candidates
        .iter()
        .map(|candidate| candidate.fields.each_ref().map(String::as_str))
        .collect();
    let order = rank(query, &fields);
    let mut candidates: Vec<Option<Candidate>> = candidates.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(move |index| candidates[index].take().map(|candidate| candidate.result))
}

impl DiscoverResult {
    /// Whether this result stands for several things: a marketplace, a bundle, or a repository
    /// of skills.
    pub(crate) fn is_collection(&self) -> bool {
        match &self.kind {
            ResultKind::Marketplace(_) | ResultKind::Bundle(_) => true,
            ResultKind::Repository(entry) => entry.kind != EntryKind::Skill,
            ResultKind::Pick(_) | ResultKind::Plugin(_) | ResultKind::Member => false,
        }
    }

    /// Whether this result is a marketplace: Open shows its plugins, and a pill says so.
    pub(crate) fn is_marketplace(&self) -> bool {
        match &self.kind {
            ResultKind::Marketplace(_) => true,
            ResultKind::Repository(entry) => entry.kind == EntryKind::Marketplace,
            _ => false,
        }
    }
}

/// Whether a directory entry is the same thing as a pick: its repository for a marketplace, else
/// its folder too.
fn is_pick(picks: Option<&Catalog>, entry: &DirectoryEntry) -> bool {
    let identity = entry.source.url.identity();
    picks
        .map(|picks| picks.entries.as_slice())
        .unwrap_or_default()
        .iter()
        .any(|pick| {
            pick.source.identity().eq_ignore_ascii_case(&identity)
                && (entry.kind == EntryKind::Marketplace || pick.path == entry.source.path)
        })
}

/// The directory's entries as candidates, in their order, each with its owner's flags. An entry
/// the page already shows another way is left out: a pick, or a marketplace read or followed.
fn directory_candidates(catalogs: LocalCatalogs<'_>, known: &[String]) -> Vec<Candidate> {
    catalogs
        .directory
        .iter()
        .filter(|entry| {
            let identity = entry.source.url.identity();
            let read = entry.kind == EntryKind::Marketplace
                && catalogs.marketplaces.iter().any(|marketplace| {
                    marketplace
                        .source
                        .url
                        .identity()
                        .eq_ignore_ascii_case(&identity)
                });
            !read && !is_pick(catalogs.picks, entry)
        })
        .map(|entry| Candidate {
            fields: [
                entry.name.clone(),
                entry.identity(),
                entry.description.clone(),
                String::new(),
            ],
            result: directory_result(entry, known),
        })
        .collect()
}

/// One directory entry as a result, with its owner's flags.
/// The key of a directory entry's result: its row's, and its page's when open.
pub(crate) fn directory_result_key(entry: &DirectoryEntry) -> String {
    format!("repository-{}", entry.key())
}

fn directory_result(entry: &Arc<DirectoryEntry>, known: &[String]) -> DiscoverResult {
    let identity = entry.identity();
    DiscoverResult {
        key: directory_result_key(entry),
        name: visible_text(&entry.name),
        description: visible_text(&entry.description),
        flags: owner_flags(&identity, known),
        identity: visible_text(&identity),
        top_installs: None,
        kind: ResultKind::Repository(Arc::clone(entry)),
    }
}

/// The skills of an open bundle, most installed first.
pub(crate) fn bundle_results(bundle: &Bundle, catalogs: LocalCatalogs<'_>) -> Vec<DiscoverResult> {
    let known = known_owners(catalogs.sources, catalogs.picks);
    bundle
        .members
        .iter()
        .map(|entry| directory_result(entry, &known))
        .collect()
}

/// Popular's rows, in `sort`'s order, one per repository. A pick is left out, shown above as a pick;
/// a marketplace the person opened stays, since Popular has no other row for it.
pub(crate) fn popular_results(
    catalogs: LocalCatalogs<'_>,
    sort: PopularSort,
) -> Vec<DiscoverResult> {
    let known = known_owners(catalogs.sources, catalogs.picks);
    let listed: Vec<Arc<DirectoryEntry>> = catalogs
        .directory
        .iter()
        .filter(|entry| !is_pick(catalogs.picks, entry))
        .cloned()
        .collect();
    popular_rows(&listed, sort)
        .into_iter()
        .map(|row| match row {
            PopularRow::Entry {
                entry,
                top_installs,
            } => DiscoverResult {
                top_installs,
                ..directory_result(&entry, &known)
            },
            PopularRow::Bundle(bundle) => {
                let identity = bundle.identity();
                DiscoverResult {
                    key: format!("bundle-{}", identity.to_ascii_lowercase()),
                    name: visible_text(&identity),
                    description: bundle_line(&bundle),
                    flags: owner_flags(&identity, &known),
                    identity: visible_text(&identity),
                    top_installs: None,
                    kind: ResultKind::Bundle(bundle),
                }
            }
        })
        .collect()
}

/// The number a Popular or bundle card shows: the one its list sorts by.
pub(crate) fn popular_number(
    result: &DiscoverResult,
    sort: PopularSort,
) -> Option<crate::routes::discover::discover_presenters::CardNumber> {
    match &result.kind {
        ResultKind::Repository(_)
            if sort == PopularSort::MostInstalls && result.top_installs.is_some() =>
        {
            result.top_installs.map(top_skill_installs)
        }
        ResultKind::Repository(entry) => Some(sort_number(entry, sort)),
        ResultKind::Bundle(bundle) => Some(bundle_number(bundle, sort)),
        _ => None,
    }
}

/// The results for `query`: matching picks first, ranked among themselves; then source members,
/// marketplaces, and their plugins not installed, ranked together by relevance; then the
/// directory's repositories. All local: nothing typed leaves the Mac.
pub(crate) fn local_results(query: &str, catalogs: LocalCatalogs<'_>) -> Vec<DiscoverResult> {
    let query = TextQuery::parse(query);
    if query.is_empty() {
        return Vec::new();
    }
    let known = known_owners(catalogs.sources, catalogs.picks);
    let mut others: Vec<Candidate> = member_candidates(catalogs.sources).collect();
    for marketplace in catalogs.marketplaces {
        others.extend(marketplace_candidates(
            marketplace,
            catalogs.sources,
            &known,
        ));
    }
    ranked(&query, pick_candidates(catalogs.picks).collect())
        .chain(ranked(&query, others))
        .chain(ranked(&query, directory_candidates(catalogs, &known)))
        .collect()
}

/// Whether, and how, the Library already follows a repository result's repository.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Follows {
    /// Not at all: Install.
    No,
    /// A git source, a pick, or a plugin lives in it: "Added".
    Added,
    /// It is a marketplace the Library follows a plugin from: Open (its other plugins).
    Marketplace,
}

/// Whether the Library follows the entry `repository` already: a git source or pick covering it,
/// a plugin whose files live in it, or a plugin of the marketplace it holds. A plugin its catalog
/// moved away counts for neither. A skill or a repository of skills is what its folder holds, so
/// another folder of the repository doesn't count, and neither does a plugin.
pub(crate) fn follows_repository(
    sources: &[UpstreamSourceStatus],
    picks: Option<&Catalog>,
    repository: &DirectoryEntry,
) -> Follows {
    let identity = repository.source.url.identity();
    let same = |other: String| other.eq_ignore_ascii_case(&identity);
    let wanted = repository.source.path.as_ref();
    // A marketplace is reached through any of its repository; anything else only through a source
    // holding what it would add: the root, or its folder or a parent of it.
    let whole = repository.kind == EntryKind::Marketplace;
    let covers = |path: Option<&UpstreamPath>| {
        whole
            || match (path, wanted) {
                (None, _) => true,
                (Some(path), Some(wanted)) => path.contains(wanted),
                (Some(_), None) => false,
            }
    };
    let mut follows = Follows::No;
    for status in sources {
        match &status.source.kind {
            UpstreamSourceKind::Git { url, path, .. }
                if same(url.identity()) && covers(path.as_ref()) =>
            {
                return Follows::Added;
            }
            UpstreamSourceKind::KitlingCatalog { entry }
                if picks
                    .and_then(|picks| picks.entry(entry))
                    .is_some_and(|entry| {
                        same(entry.source.identity()) && covers(entry.path.as_ref())
                    }) =>
            {
                return Follows::Added;
            }
            // A plugin its catalog moved away is followed nowhere (as `follows_plugin`).
            UpstreamSourceKind::Marketplace { .. }
                if status
                    .last_check
                    .as_ref()
                    .is_some_and(|check| check.moved_to().is_some()) => {}
            UpstreamSourceKind::Marketplace { .. } if !whole => {}
            UpstreamSourceKind::Marketplace {
                catalog, location, ..
            } => {
                if !location.url.is_same_repository(&catalog.url) && same(location.url.identity()) {
                    return Follows::Added;
                }
                if same(catalog.url.identity()) {
                    follows = Follows::Marketplace;
                }
            }
            _ => {}
        }
    }
    follows
}

/// The Library's Skill the pick `entry` is by name (its name, else its id), for a pick no source
/// of the Library holds: a skill adopted from an AI tool's folder or written here has none.
pub(crate) fn pick_in_library<'a>(
    sources: &'a SourcesState,
    entry: &CatalogEntry,
) -> Option<&'a ResourceId> {
    sources
        .library_skill(&entry.name)
        .or_else(|| sources.library_skill(entry.id.as_str()))
}

/// The Library's Skill the directory entry `repository` is by name: only a single skill has
/// one, since a repository or marketplace holds several.
pub(crate) fn skill_in_library<'a>(
    sources: &'a SourcesState,
    repository: &DirectoryEntry,
) -> Option<&'a ResourceId> {
    (repository.kind == EntryKind::Skill)
        .then(|| sources.library_skill(&repository.name))
        .flatten()
}

#[cfg(test)]
#[path = "discover_search_tests.rs"]
pub(crate) mod tests;
