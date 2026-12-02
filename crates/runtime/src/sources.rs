//! Git sources and update checks (sources plan, Phase 6): adding a git source, checking every
//! source for updates, and reading an update or a moved folder for review.
//!
//! - **`git`** is [`GitSources`]: found lazily, one fetch at a time, waited for as each
//!   [`Caller`] allows, and anonymous for previews from anything but the app.
//! - **Add.** [`preview_git`] fetches the reference, resolves it to a commit, and returns the
//!   ordinary install preview of every member folder; [`install_from_upstream`] is the
//!   `InstallFromUpstream` bound to exactly that commit and digest, never the moving reference.
//!   [`skill_source`] first narrows a repository to one skill, for `owner/repo@skill`.
//!   A repository holding a marketplace catalog or a plugin is [`SourceError::Marketplace`]:
//!   the app reads its catalog ([`read_marketplace`]) and browses it in Discover, and each
//!   plugin is previewed on its own ([`preview_plugin`]) as one source whose skills, agents,
//!   and commands are members. A plugin's files are read from where its catalog entry says (a
//!   folder of the marketplace repository at the commit the catalog was read at, or another
//!   repository validated by the source rules), under the same caps as any preview, and with
//!   the user's credentials only when that repository shares the catalog's host and owner.
//! - **Check.** [`check_source`] asks the source for its newest pin (a git fetch; for a plugin,
//!   its catalog read again and the plugin fetched from where the catalog now says within its
//!   own repository, a move to another repository recorded as moved and never fetched; or the
//!   current Kitling catalog for a pick) and records the result in the machine-local
//!   `upstream_checks` row: a newer `upstream_digest` is *offered*; a check never applies it.
//!   A failed check records a typed, sanitised error and its time and keeps the pin found
//!   before, so a pinned commit that can no longer be fetched keeps working from the stored
//!   baseline, and an update found before going offline can still be read from the cache.
//! - **Read.** [`read_update`] reads the offered pin (from the git cache, or the pick's
//!   archive) and plans it against every member; [`read_new_folder`] does the same for Change
//!   source folder, which [`prepare_new_folder`] answers. [`resolve_update`] is the `ResolveUpstream` bound to what was read.
//!   Updates never grant approvals: every incoming permission is answered "Don't allow"
//!   (`engine::upstream::declined_reviews`), so a changed capability field is left out. On a
//!   path the user approved it waits in Approvals until they approve it again; on any other path
//!   it stays declined and waits for nothing (scripts are delivered as they are). A flagged row is never taken with the rest of the unit:
//!   the engine refuses it unanswered (`engine::source_review::member_decisions`).
//! - **Apply.** [`prepare_update`] reads an offered update and answers it as Kitling applies it
//!   for the user (every flagged row from the update, no approval granted); a member the user
//!   edited or paused keeps its copy and the update waits on it. [`apply_offered_updates`]
//!   submits it for every source (Update automatically), and [`record_update_notifications`]
//!   says which sources a pass left something waiting on, at most once a day each.
//! - **Daily.** [`check_due`] checks the sources `engine::upstream::due_sources` names.
//! - **Collection.** [`collect_cache`] keeps every URL any Library on this machine references,
//!   and a Library's references are rewritten whenever an install, resolve, Stop updates, or
//!   removal commits ([`SourceReferences`]), so another Library's collection never removes a
//!   source just added.

use domain::harness::HarnessId;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use domain::catalog::Catalog;
use domain::identifiers::{ResourceId, RevisionId, UpstreamSourceId};
use domain::trust::remote_text;
use domain::upstream::{
    CommitId, PluginDefinition, ProposedSource, SourceUrl, UpstreamName, UpstreamPath, UpstreamPin,
    UpstreamSnapshot, UpstreamSourceKind,
};
use engine::commands::{CommandResult, LibraryCommand};
use engine::coordinator::LibraryCoordinator;
use engine::errors::FailureClass;
use engine::marketplace::{CatalogPlugin, MarketplaceCatalog, plugin_location};
use engine::marketplace::{LossyReason, NotImported, lossy_reason};
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::operation::Actor;
use engine::upstream::{
    FoundUpdate, ReviewedMember, ReviewedUpstream, UpdateCheckErrorKind, UpdateCheckFailure,
    UpdateCheckWrite, UpstreamAnswer, UpstreamInstallPreview, UpstreamMemberResolution,
    UpstreamQuery, UpstreamSourceStatus, UpstreamUpdatePlan, declined_reviews, due_sources,
};
use harnesses::bundle_entries::SkippedEntry;
use harnesses::marketplace::CatalogError;
use harnesses::marketplace::catalog::{CATALOG_FILES, catalog_harness, parse_catalog_for};
use harnesses::marketplace::plugin::{
    HARNESS_PLUGIN_MANIFESTS, PluginContents, member_files, plugin_contents,
};
use library_backend::SqliteLibraryBackend;

use crate::catalog::{CatalogTransport, PickError, download_pick};
use crate::errors::CommandFailure;
use crate::git::GitError;
use crate::git::sources::{Caller, GitSources};
use crate::library::LibraryRuntime;

/// Why a source could not be previewed, checked, or read. Text is sanitised remote text.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SourceError {
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Pick(#[from] PickError),
    /// The repository holds a marketplace or plugin: it is browsed in Kitling's Discover, one
    /// plugin at a time, never added as a plain source.
    #[error("a marketplace: open it in Kitling to choose a plugin")]
    Marketplace,
    /// The marketplace catalog was refused: over the size cap, not readable, or absent (a
    /// plugin with no marketplace).
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    /// The catalog no longer lists the plugin, or names a source Kitling does not fetch (a
    /// package manager, a download, a command) or refuses. The text is sanitised.
    #[error("the plugin is unavailable: {0}")]
    PluginUnavailable(String),
    /// The catalog moved the plugin to another repository or host, named by its identity.
    /// Nothing was fetched from there: the plugin is installed again from Discover, with its own
    /// review.
    #[error("the plugin moved to {0}")]
    Moved(String),
    /// No skill folder (`SKILL.md`) at the source path.
    #[error("nothing to add here")]
    NothingToAdd,
    /// No skill of that name in the repository (`owner/repo@skill`). The name is remote text,
    /// as the user typed it.
    #[error("no skill named {0} here")]
    SkillNotFound(String),
    /// The pick left the catalog, or the catalog no longer names the reviewed pin.
    #[error("the Kitling catalog no longer offers this update")]
    NotInCatalog,
    /// The source kind cannot be fetched here (a marketplace plugin).
    #[error("this source cannot be checked yet")]
    Unsupported,
    /// The Library failed.
    #[error("{0}")]
    Library(String),
}

/// What went wrong, for copy and error codes; the words belong to each caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceErrorKind {
    /// The URL, reference, or path was refused before anything ran.
    Refused,
    MissingGit,
    OldGit,
    SignIn,
    /// No connection, a busy cache, or a cancelled fetch: worth trying again.
    Offline,
    /// `git` ran past the fetch time limit: worth trying again.
    Timeout,
    RepositoryNotFound,
    ReferenceNotFound,
    FolderNotFound,
    TooLarge,
    TooManyFiles,
    /// The files break a bundle rule (a link, an unsafe or colliding name).
    BundleRefused,
    Marketplace,
    /// The marketplace catalog was refused.
    CatalogRefused,
    /// The plugin left the catalog, or its source is Not imported or refused.
    PluginUnavailable,
    /// The catalog moved the plugin to another repository or host.
    Moved,
    NothingToAdd,
    /// No skill of the name `owner/repo@skill` asked for.
    SkillNotFound,
    NotInCatalog,
    Unsupported,
    /// The files read at a pinned commit do not reproduce the pin's digest.
    DigestMismatch,
    Other,
}

impl SourceErrorKind {
    /// What went wrong, in words that carry no server text: what a source reached over ssh
    /// stores and returns instead of git's excerpt.
    #[must_use]
    pub const fn summary(self) -> &'static str {
        match self {
            Self::Refused => "the source was refused",
            Self::MissingGit => "git is not installed",
            Self::OldGit => "git is too old",
            Self::SignIn => "git could not sign in to the source",
            Self::Offline => "the source could not be reached",
            Self::Timeout => "the source took too long to answer",
            Self::RepositoryNotFound => "the repository was not found",
            Self::ReferenceNotFound => "the reference was not found",
            Self::FolderNotFound => "the folder is not in the source",
            Self::TooLarge => "the source is too large",
            Self::TooManyFiles => "the source has too many files",
            Self::BundleRefused => "the source files were refused",
            Self::Marketplace => "a marketplace: open it in Kitling to choose a plugin",
            Self::CatalogRefused => "the marketplace catalog was refused",
            Self::PluginUnavailable => "the plugin is unavailable",
            Self::Moved => "the plugin moved to another repository",
            Self::NothingToAdd => "nothing to add here",
            Self::SkillNotFound => "no skill of that name is in the source",
            Self::NotInCatalog => "the Kitling catalog no longer offers this update",
            Self::Unsupported => "this source cannot be checked yet",
            Self::DigestMismatch => "the files differ from the pinned ones",
            Self::Other => "the source could not be read",
        }
    }
}

impl SourceError {
    /// What went wrong.
    #[must_use]
    pub const fn kind(&self) -> SourceErrorKind {
        use crate::git::Limit;
        match self {
            Self::Git(GitError::Refused(_)) => SourceErrorKind::Refused,
            Self::Git(GitError::Missing) => SourceErrorKind::MissingGit,
            Self::Git(GitError::TooOld { .. }) => SourceErrorKind::OldGit,
            Self::Git(GitError::AuthenticationFailed { .. }) => SourceErrorKind::SignIn,
            Self::Git(GitError::Timeout(_)) => SourceErrorKind::Timeout,
            Self::Git(
                GitError::Offline { .. }
                | GitError::Busy
                | GitError::Cancelled
                | GitError::NotCached,
            )
            | Self::Pick(PickError::Fetch(crate::catalog::FetchError::Offline(_))) => {
                SourceErrorKind::Offline
            }
            Self::Git(GitError::RepositoryNotFound { .. }) => SourceErrorKind::RepositoryNotFound,
            Self::Git(GitError::ReferenceNotFound { .. }) => SourceErrorKind::ReferenceNotFound,
            Self::Git(GitError::PathNotFound { .. }) => SourceErrorKind::FolderNotFound,
            Self::Git(GitError::LimitExceeded(Limit::Files(_) | Limit::TreeEntries(_))) => {
                SourceErrorKind::TooManyFiles
            }
            Self::Git(GitError::LimitExceeded(_)) => SourceErrorKind::TooLarge,
            Self::Git(GitError::BundleRefused(_)) => SourceErrorKind::BundleRefused,
            Self::Git(GitError::DigestMismatch) => SourceErrorKind::DigestMismatch,
            // A plugin with no marketplace around it is not added as a plain source either.
            Self::Marketplace | Self::Catalog(CatalogError::Missing) => {
                SourceErrorKind::Marketplace
            }
            Self::Catalog(_) => SourceErrorKind::CatalogRefused,
            Self::PluginUnavailable(_) => SourceErrorKind::PluginUnavailable,
            Self::Moved(_) => SourceErrorKind::Moved,
            Self::NothingToAdd => SourceErrorKind::NothingToAdd,
            Self::SkillNotFound(_) => SourceErrorKind::SkillNotFound,
            Self::NotInCatalog => SourceErrorKind::NotInCatalog,
            Self::Unsupported => SourceErrorKind::Unsupported,
            _ => SourceErrorKind::Other,
        }
    }
}

impl From<CommandFailure> for SourceError {
    fn from(failure: CommandFailure) -> Self {
        Self::Library(failure.detail)
    }
}

/// How the update source of every kind is reached: `git` for git sources, the current catalog
/// and its transport for Kitling picks.
#[derive(Clone, Copy, Default)]
pub struct UpdateAccess<'a> {
    pub git: Option<&'a GitSources>,
    pub catalog: Option<&'a Catalog>,
    pub transport: Option<&'a dyn CatalogTransport>,
}

/// A git source fetched and previewed for install.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitPreview {
    pub kind: UpstreamSourceKind,
    /// The files at the commit the reference resolved to; install binds to them.
    pub snapshot: Arc<UpstreamSnapshot>,
    /// Links, gitlinks, and version-control folders left out. Paths are remote text.
    pub skipped: Vec<SkippedEntry>,
    pub preview: UpstreamInstallPreview,
    /// The parts of a plugin Kitling does not import (hooks, MCP servers, …); empty for a git
    /// source.
    pub not_imported: Vec<NotImported>,
    /// Members of a plugin that would only partly work on their own, and why.
    pub lossy: Vec<(Option<UpstreamPath>, LossyReason)>,
}

/// Runs one upstream read as the app.
pub(crate) fn read_upstream(
    runtime: &LibraryRuntime,
    query: UpstreamQuery,
) -> Result<UpstreamAnswer, CommandFailure> {
    let generation = runtime.coordinator().current_generation()?;
    match runtime.execute_direct(
        LibraryCommand::ReadUpstream { generation, query },
        Actor::app(),
    )? {
        CommandResult::Upstream { answer } => Ok(*answer),
        _ => Err(unexpected("an upstream read")),
    }
}

pub(crate) fn unexpected(what: &str) -> CommandFailure {
    CommandFailure {
        class: FailureClass::Unexpected,
        detail: format!("the Library answered {what} with another result"),
    }
}

/// Whether the source path holds a marketplace catalog (`CATALOG_FILES`) or a harness's plugin
/// manifest (`HARNESS_PLUGIN_MANIFESTS`).
fn is_marketplace(snapshot: &UpstreamSnapshot) -> bool {
    snapshot.files.iter().any(|file| {
        HARNESS_PLUGIN_MANIFESTS.contains(&file.path.as_str())
            || CATALOG_FILES.iter().any(|(folder, name)| {
                file.path
                    .strip_prefix(folder)
                    .and_then(|rest| rest.strip_prefix('/'))
                    == Some(name)
            })
    })
}

/// Fetches `source` as `caller` and reads what installing it into `project_id` (user scope
/// when `None`) would do. Writes nothing.
///
/// # Errors
///
/// Returns why the source could not be fetched or holds nothing to add, or that the Project is
/// not trusted.
pub fn preview_git(
    runtime: &LibraryRuntime,
    git: &GitSources,
    source: &ProposedSource,
    project_id: Option<&str>,
    caller: Caller<'_>,
) -> Result<GitPreview, SourceError> {
    let fetched = match git.fetch(source, caller) {
        Ok(fetched) => fetched,
        // A marketplace repository is often over the bundle limits as a whole: look for its
        // catalog before saying it is too large.
        Err(error @ GitError::LimitExceeded(_)) => {
            return Err(if find_catalog(git, source, caller)?.is_some() {
                SourceError::Marketplace
            } else {
                SourceError::Git(error)
            });
        }
        Err(error) => return Err(error.into()),
    };
    if is_marketplace(&fetched.snapshot) {
        return Err(SourceError::Marketplace);
    }
    if fetched.snapshot.member_folders().is_empty() {
        return Err(SourceError::NothingToAdd);
    }
    let kind = source.kind();
    let preview = preview_install(runtime, &kind, &fetched.snapshot, project_id)?;
    let snapshot = Arc::new(fetched.snapshot);
    Ok(GitPreview {
        kind,
        snapshot,
        skipped: fetched.skipped,
        preview,
        not_imported: Vec::new(),
        lossy: Vec::new(),
    })
}

/// `source` narrowed to one skill of its repository, for GitHub's short form `owner/repo@skill`.
///
/// Within `source`'s folder: the skill folder named `skill` (any case; the shallowest, then the
/// first by name, when several are), the root when the repository is one skill named like it,
/// or else the member folder whose `SKILL.md` declares that name. Folder names come from the
/// tree alone, so a repository over the bundle limits still resolves by folder name.
///
/// # Errors
///
/// Returns [`SourceError::SkillNotFound`] when no skill has that name, or why the repository
/// could not be read.
pub fn skill_source(
    git: &GitSources,
    source: &ProposedSource,
    skill: &str,
    caller: Caller<'_>,
) -> Result<ProposedSource, SourceError> {
    let not_found = || SourceError::SkillNotFound(remote_text(skill));
    let within = source.path.as_ref().map(UpstreamPath::as_str);
    let repository = source.url.short_name();
    let repository = repository.rsplit('/').next().unwrap_or_default();
    let folder_name = |folder: &str| -> String {
        if folder.is_empty() {
            repository.to_owned()
        } else {
            folder.rsplit('/').next().unwrap_or_default().to_owned()
        }
    };
    let under = |folder: &str| {
        source.path.as_ref().is_none_or(|within| {
            UpstreamPath::parse(folder).is_ok_and(|folder| within.contains(&folder))
        })
    };
    let depth = |folder: &str| {
        if folder.is_empty() {
            0
        } else {
            folder.matches('/').count() + 1
        }
    };
    let narrowed = |folder: &str| -> Result<ProposedSource, SourceError> {
        Ok(ProposedSource {
            path: (!folder.is_empty())
                .then(|| UpstreamPath::parse(folder))
                .transpose()
                .map_err(|_| not_found())?,
            ..source.clone()
        })
    };
    let folders = git.list_skill_folders(source, caller)?;
    if let Some(folder) = folders
        .iter()
        .filter(|folder| under(folder) && folder_name(folder).eq_ignore_ascii_case(skill))
        .min_by_key(|folder| (depth(folder), folder.as_str()))
    {
        return narrowed(folder);
    }
    // No folder has the name: the skill may declare it in its `SKILL.md`.
    let fetched = match git.fetch(source, caller) {
        Ok(fetched) => fetched,
        Err(GitError::LimitExceeded(_)) => return Err(not_found()),
        Err(error) => return Err(error.into()),
    };
    let declares = |folder: &Option<UpstreamPath>| {
        let entrypoint = |path: &str| {
            folder
                .as_ref()
                .map_or(Some(path), |folder| {
                    path.strip_prefix(folder.as_str())
                        .and_then(|rest| rest.strip_prefix('/'))
                })
                .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
        };
        fetched.snapshot.files.iter().any(|file| {
            entrypoint(&file.path)
                && std::str::from_utf8(&file.content)
                    .ok()
                    .and_then(declared_name)
                    .is_some_and(|name| name.eq_ignore_ascii_case(skill))
        })
    };
    let member = fetched
        .snapshot
        .member_folders()
        .into_iter()
        .find(declares)
        .ok_or_else(not_found)?;
    let folder = match (within, member) {
        (Some(within), Some(member)) => format!("{within}/{member}"),
        (Some(within), None) => within.to_owned(),
        (None, Some(member)) => member.as_str().to_owned(),
        (None, None) => String::new(),
    };
    narrowed(&folder)
}

/// The `name` a `SKILL.md`'s frontmatter declares, if any.
fn declared_name(content: &str) -> Option<String> {
    let (header, _) = domain::skill_frontmatter::split_skill_frontmatter(content)?;
    let mut lines = header.iter().map(String::as_str).peekable();
    while let Some(line) = lines.next() {
        if let Some(value) = line.strip_prefix("name:") {
            let name = domain::skill_frontmatter::frontmatter_value(value, &mut lines);
            return (!name.is_empty()).then_some(name);
        }
    }
    None
}

/// A marketplace read for browsing: the repository it was read from (its path the marketplace
/// root), the commit, and the parsed catalog. Shown by its repository, never its own name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Marketplace {
    pub source: ProposedSource,
    pub commit: CommitId,
    pub catalog: MarketplaceCatalog,
    /// The harness whose catalog format this is.
    pub harness: HarnessId,
    /// Read with none of the user's authority (a repository discovery found): every plugin
    /// reached from it is fetched anonymously too, whoever previews it (sources plan,
    /// Decisions → Access).
    pub anonymous: bool,
}

/// The catalog file at the marketplace root `source`, read from the first catalog folder that
/// exists (Claude Code's, then Codex's, then Cursor's), the commit it was read at, and that format's harness;
/// `None` when there is none.
fn find_catalog(
    git: &GitSources,
    source: &ProposedSource,
    caller: Caller<'_>,
) -> Result<Option<(CommitId, Vec<u8>, HarnessId)>, SourceError> {
    for (name, file) in CATALOG_FILES {
        let folder = ProposedSource {
            path: Some(catalog_folder(source, name)?),
            ..source.clone()
        };
        match git.fetch(&folder, caller) {
            Ok(fetched) => {
                if let Some(found) = fetched
                    .snapshot
                    .files
                    .into_iter()
                    .find(|entry| entry.path == file)
                {
                    return Ok(Some((
                        fetched.snapshot.commit,
                        found.content,
                        catalog_harness(name),
                    )));
                }
            }
            Err(GitError::PathNotFound { .. }) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(None)
}

/// The catalog folder `folder` (one of [`CATALOG_FILES`]) under the marketplace root `source`.
fn catalog_folder(source: &ProposedSource, folder: &str) -> Result<UpstreamPath, SourceError> {
    let path = source
        .path
        .as_ref()
        .map_or_else(|| folder.to_owned(), |root| format!("{root}/{folder}"));
    Ok(UpstreamPath::parse(&path).map_err(|error| GitError::refused(&error))?)
}

/// Reads the catalog a followed marketplace plugin came from, from the git cache alone.
///
/// `kind` is the plugin's source and `pin` its pin. Nothing is fetched, so it works offline
/// (Discover seeds its local search from it after a restart), and nothing is written. A plugin in a folder of the catalog repository is pinned to the catalog's commit, so the
/// catalog is read at `pin.commit`.
///
/// # Errors
///
/// Returns [`SourceError::Unsupported`] for another kind of source, or a plugin in another
/// repository (the catalog's commit is not known offline); [`GitError::NotCached`] when the
/// cache lacks the commit; a catalog over the size cap or unreadable; or
/// [`CatalogError::Missing`] when the commit holds no catalog.
pub fn read_followed_marketplace(
    git: &GitSources,
    kind: &UpstreamSourceKind,
    pin: &UpstreamPin,
    caller: Caller<'_>,
) -> Result<Marketplace, SourceError> {
    let UpstreamSourceKind::Marketplace {
        catalog, location, ..
    } = kind
    else {
        return Err(SourceError::Unsupported);
    };
    if location.url != catalog.url {
        return Err(SourceError::Unsupported);
    }
    for (folder, file) in CATALOG_FILES {
        let path = catalog_folder(catalog, folder)?;
        match git.read_cached(&catalog.url, Some(&path), &pin.commit, caller) {
            Ok(read) => {
                if let Some(found) = read
                    .snapshot
                    .files
                    .into_iter()
                    .find(|entry| entry.path == file)
                {
                    return Ok(Marketplace {
                        catalog: parse_catalog_for(
                            &found.content,
                            &catalog.url.identity(),
                            catalog_harness(folder),
                        )?,
                        source: catalog.clone(),
                        commit: pin.commit.clone(),
                        harness: catalog_harness(folder),
                        anonymous: caller.anonymous,
                    });
                }
            }
            Err(GitError::PathNotFound { .. }) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(CatalogError::Missing.into())
}

/// Reads the marketplace catalog at the root `source` for Discover. Writes nothing.
///
/// # Errors
///
/// Returns why the repository could not be fetched, a catalog over the size cap or unreadable,
/// or [`CatalogError::Missing`] when there is no catalog.
pub fn read_marketplace(
    git: &GitSources,
    source: &ProposedSource,
    caller: Caller<'_>,
) -> Result<Marketplace, SourceError> {
    let (commit, bytes, harness) =
        find_catalog(git, source, caller)?.ok_or(CatalogError::Missing)?;
    Ok(Marketplace {
        catalog: parse_catalog_for(&bytes, &source.url.identity(), harness)?,
        source: source.clone(),
        commit,
        harness,
        anonymous: caller.anonymous,
    })
}

/// The catalog entry of the plugin `plugin` of `marketplace`, and where its files are read from
/// now (a folder of the catalog repository at the commit the catalog was read at).
fn locate_plugin<'a>(
    marketplace: &'a Marketplace,
    plugin: &UpstreamName,
) -> Result<(ProposedSource, &'a CatalogPlugin), SourceError> {
    let entry = marketplace
        .catalog
        .plugin(plugin)
        .ok_or_else(|| SourceError::PluginUnavailable("not in the catalog".to_owned()))?;
    let location = plugin_location(&marketplace.source, &marketplace.commit, &entry.source)
        .map_err(SourceError::PluginUnavailable)?;
    // A catalog chooses this URL, not the user: never one on the user's own network.
    if location.url.is_private_address() && location.url.host() != marketplace.source.url.host() {
        return Err(SourceError::PluginUnavailable(
            "a private network address".to_owned(),
        ));
    }
    Ok((location, entry))
}

/// How `caller` fetches the plugin at `location` that the catalog repository `catalog` names:
/// with the caller's own authority only when the plugin shares the catalog's host and owner,
/// otherwise anonymously, with the caller's own wait and fetch limits (sources plan, Decisions
/// → Access). Applied wherever a plugin is fetched or read, so a catalog moving a plugin can
/// never turn an anonymous fetch into one with the user's credentials.
fn plugin_caller<'a>(
    caller: Caller<'a>,
    catalog: &ProposedSource,
    location: &ProposedSource,
) -> Caller<'a> {
    if location.url.shares_host_and_owner(&catalog.url) {
        caller
    } else {
        caller.anonymous()
    }
}

/// The catalog, location, and definition of a marketplace plugin `kind`.
fn plugin_parts(
    kind: &UpstreamSourceKind,
) -> Result<(&ProposedSource, &ProposedSource, Option<&str>), SourceError> {
    match kind {
        UpstreamSourceKind::Marketplace {
            catalog,
            location,
            definition,
            ..
        } => Ok((
            catalog,
            location,
            definition.as_ref().map(PluginDefinition::as_str),
        )),
        _ => Err(SourceError::Unsupported),
    }
}

/// Fetches the plugin `kind` from its location, as [`plugin_caller`] allows, and checks its
/// files hold something to install.
fn fetch_plugin(
    git: &GitSources,
    kind: &UpstreamSourceKind,
    caller: Caller<'_>,
) -> Result<(crate::git::GitSnapshot, PluginContents), SourceError> {
    let (catalog, location, definition) = plugin_parts(kind)?;
    let fetched = git.fetch(location, plugin_caller(caller, catalog, location))?;
    let contents = plugin_contents(&fetched.snapshot.files, definition)?;
    if contents.members.is_empty() {
        return Err(SourceError::NothingToAdd);
    }
    Ok((fetched, contents))
}

/// Reads the pin `incoming` of the plugin `kind` from its location (from the cache when it
/// holds the commit), as [`plugin_caller`] allows.
fn read_plugin_pin(
    git: &GitSources,
    kind: &UpstreamSourceKind,
    incoming: &UpstreamPin,
    caller: Caller<'_>,
) -> Result<UpstreamSnapshot, SourceError> {
    let (catalog, location, _) = plugin_parts(kind)?;
    Ok(git
        .read_pinned(
            &location.url,
            location.path.as_ref(),
            incoming,
            plugin_caller(caller, catalog, location),
        )?
        .snapshot)
}

/// Fetches the plugin `plugin` of `marketplace` and reads what installing it would do.
///
/// The plugin is read from where its catalog entry says, as one source whose skills, agents,
/// and commands are members, with the parts that are Not imported and the members that only
/// partly work on their own. It is fetched with the caller's credentials only when it shares
/// the catalog's host and owner and the marketplace was not read anonymously
/// ([`Marketplace::anonymous`]). Writes nothing.
///
/// # Errors
///
/// Returns why the plugin is unavailable (not listed, Not imported, or refused by the source
/// rules, before anything is fetched), could not be fetched, or holds nothing to add.
pub fn preview_plugin(
    runtime: &LibraryRuntime,
    git: &GitSources,
    marketplace: &Marketplace,
    plugin: &UpstreamName,
    project_id: Option<&str>,
    caller: Caller<'_>,
) -> Result<GitPreview, SourceError> {
    let (location, entry) = locate_plugin(marketplace, plugin)?;
    let kind = UpstreamSourceKind::Marketplace {
        catalog: marketplace.source.clone(),
        plugin: plugin.clone(),
        location,
        definition: entry.definition.clone(),
    };
    let caller = if marketplace.anonymous {
        caller.anonymous()
    } else {
        caller
    };
    let (fetched, contents) = fetch_plugin(git, &kind, caller)?;
    plugin_preview(
        runtime,
        kind,
        fetched.snapshot,
        fetched.skipped,
        contents,
        &entry.declares,
        project_id,
    )
}

/// Reads what installing the plugin `plugin` of `marketplace` from a harness's installed copy
/// at `folder` would do, for a plugin its marketplace no longer lists.
///
/// The copy's files are read through the same entry checks as a fetched plugin, and recorded
/// as the marketplace's plugin, pinned to the commit the catalog was read at, so later checks
/// still ask the marketplace for it. Writes nothing.
///
/// # Errors
///
/// Returns why the copy could not be read or holds nothing to add.
pub fn preview_installed_plugin(
    runtime: &LibraryRuntime,
    marketplace: &Marketplace,
    plugin: &UpstreamName,
    folder: &Path,
    project_id: Option<&str>,
) -> Result<GitPreview, SourceError> {
    use harnesses::folder_import::{InstalledPluginError, read_installed_plugin};
    let copy = read_installed_plugin(folder, None).map_err(|error| match error {
        InstalledPluginError::Unreadable(error) => {
            tracing::info!(%error, "could not read a plugin's installed copy");
            SourceError::PluginUnavailable("its installed copy could not be read".to_owned())
        }
        InstalledPluginError::Contents(error) => SourceError::Catalog(error),
        InstalledPluginError::NothingToAdd => SourceError::NothingToAdd,
    })?;
    let snapshot = UpstreamSnapshot::new(marketplace.commit.clone(), copy.files)
        .map_err(|error| SourceError::PluginUnavailable(remote_text(&error.message)))?;
    let location = plugin_location(
        &marketplace.source,
        &marketplace.commit,
        &engine::marketplace::PluginSource::Folder(None),
    )
    .map_err(SourceError::PluginUnavailable)?;
    let kind = UpstreamSourceKind::Marketplace {
        catalog: marketplace.source.clone(),
        plugin: plugin.clone(),
        location,
        definition: None,
    };
    plugin_preview(
        runtime,
        kind,
        snapshot,
        copy.skipped,
        copy.contents,
        &[],
        project_id,
    )
}

/// The install preview of the plugin `kind` whose files are `snapshot`, with the parts Not
/// imported (its own and the `declares` of its catalog entry) and the members that only partly
/// work on their own.
fn plugin_preview(
    runtime: &LibraryRuntime,
    kind: UpstreamSourceKind,
    snapshot: UpstreamSnapshot,
    skipped: Vec<SkippedEntry>,
    contents: PluginContents,
    declares: &[NotImported],
    project_id: Option<&str>,
) -> Result<GitPreview, SourceError> {
    let preview = preview_install(runtime, &kind, &snapshot, project_id)?;
    let lossy = contents
        .members
        .iter()
        .filter_map(|(path, _)| {
            lossy_reason(&member_files(&snapshot, path.as_ref()))
                .map(|reason| (path.clone(), reason))
        })
        .collect();
    let mut not_imported = contents.not_imported;
    not_imported.extend(declares);
    not_imported.sort();
    not_imported.dedup();
    Ok(GitPreview {
        kind,
        snapshot: Arc::new(snapshot),
        skipped,
        preview,
        not_imported,
        lossy,
    })
}

/// The marketplace catalogs one pass read, by catalog and whether it was read anonymously, so a
/// pass reads each marketplace's catalog at most once however many of its plugins it checks. A
/// failed read is kept too: a marketplace that can't be reached is tried once a pass.
#[derive(Default)]
pub(crate) struct Catalogs(HashMap<(ProposedSource, bool), Result<Marketplace, SourceError>>);

impl Catalogs {
    /// The catalog at the marketplace root `source`, read for the first plugin of it this pass
    /// asks about ([`read_marketplace`]).
    ///
    /// # Errors
    ///
    /// Returns why the catalog could not be read, as its first read failed.
    pub(crate) fn read(
        &mut self,
        git: &GitSources,
        source: &ProposedSource,
        caller: Caller<'_>,
    ) -> Result<&Marketplace, SourceError> {
        self.0
            .entry((source.clone(), caller.anonymous))
            .or_insert_with(|| read_marketplace(git, source, caller))
            .as_ref()
            .map_err(Clone::clone)
    }
}

/// The plugin source `stored` as its catalog defines it now: the catalog read again (once a
/// pass, through `catalogs`) and the plugin's entry resolved, within the plugin's own repository
/// (fetched by the URL the source already uses, so its cache stays the one the Library
/// references).
///
/// # Errors
///
/// Returns [`SourceError::Moved`], before anything is fetched from there, when the catalog
/// moved the plugin to another repository or host; or why the catalog could not be read.
fn current_plugin(
    git: &GitSources,
    stored: &UpstreamSourceKind,
    caller: Caller<'_>,
    catalogs: &mut Catalogs,
) -> Result<UpstreamSourceKind, SourceError> {
    let UpstreamSourceKind::Marketplace {
        catalog,
        plugin,
        location: stored_location,
        ..
    } = stored
    else {
        return Err(SourceError::Unsupported);
    };
    let marketplace = catalogs.read(git, catalog, caller)?;
    let (location, entry) = locate_plugin(marketplace, plugin)?;
    if location.url.identity() != stored_location.url.identity() {
        return Err(SourceError::Moved(location.kind().identity()));
    }
    Ok(UpstreamSourceKind::Marketplace {
        catalog: catalog.clone(),
        plugin: plugin.clone(),
        location: ProposedSource {
            url: stored_location.url.clone(),
            ..location
        },
        definition: entry.definition.clone(),
    })
}

/// What installing `snapshot` as a new source of `kind` would do.
///
/// It is the ordinary install preview of every member folder into `project_id` (user scope when
/// `None`), listing that scope's Targets and the Project's name. Shared by git sources and
/// Kitling picks.
///
/// # Errors
///
/// Returns the Library's failure, or that the Project is not registered or not trusted
/// (`engine::install_preview::PROJECT_UNTRUSTED`).
pub fn preview_install(
    runtime: &LibraryRuntime,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
    project_id: Option<&str>,
) -> Result<UpstreamInstallPreview, CommandFailure> {
    match read_upstream(
        runtime,
        UpstreamQuery::PreviewInstall {
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
            project_id: project_id.map(ToOwned::to_owned),
        },
    )? {
        UpstreamAnswer::PreviewInstall(preview) => Ok(preview),
        _ => Err(unexpected("a preview")),
    }
}

/// The install the user reviewed, shared by git sources and Kitling picks.
///
/// `InstallFromUpstream` of `kind`, bound to the snapshot's commit and digest (never a moving
/// reference) and each member's review. `request_id` names the `source` proposal it answers.
/// `project_id` is the trusted Project the new Resources belong to (never user scope then), or
/// `None` for user scope; an install answering a request takes the request's scope (`None`).
#[must_use]
pub fn install_from_upstream(
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
    members: Vec<ReviewedMember>,
    request_id: Option<String>,
    project_id: Option<String>,
) -> LibraryMutation {
    LibraryMutation::InstallFromUpstream {
        kind: kind.clone(),
        snapshot: Box::new(snapshot.clone()),
        reviewed: Box::new(ReviewedUpstream {
            kind: kind.clone(),
            base_pin: None,
            commit: snapshot.commit.clone(),
            upstream_digest: snapshot.upstream_digest.clone(),
            members,
            request_id,
            project_id,
            origin: engine::upstream::InstallOrigin::Reviewed,
        }),
    }
}

/// Every source with its members and last update check, read page by page.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn source_statuses(
    runtime: &LibraryRuntime,
) -> Result<Vec<UpstreamSourceStatus>, CommandFailure> {
    statuses_in_pages(runtime, engine::upstream::MAX_UPSTREAM_SOURCE_PAGE)
}

/// The plugins the user has installed in a harness, as last observed. Only the app asks.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn installed_plugins(
    runtime: &LibraryRuntime,
) -> Result<Vec<engine::plugin_provision::InstalledPlugin>, CommandFailure> {
    match read_upstream(runtime, UpstreamQuery::InstalledPlugins)? {
        UpstreamAnswer::InstalledPlugins(plugins) => Ok(plugins),
        _ => Err(unexpected("installed plugins")),
    }
}

/// Every Skill of the Library by name, whatever it came from: what Discover matches its entries
/// against. Only the app asks.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn library_skills(
    runtime: &LibraryRuntime,
) -> Result<Vec<engine::upstream::LibrarySkill>, CommandFailure> {
    match read_upstream(runtime, UpstreamQuery::LibrarySkills)? {
        UpstreamAnswer::LibrarySkills(skills) => Ok(skills),
        _ => Err(unexpected("library skills")),
    }
}

pub(crate) fn statuses_in_pages(
    runtime: &LibraryRuntime,
    page_size: usize,
) -> Result<Vec<UpstreamSourceStatus>, CommandFailure> {
    let mut sources = Vec::new();
    loop {
        let UpstreamAnswer::Sources(page) = read_upstream(
            runtime,
            UpstreamQuery::Sources {
                limit: page_size,
                offset: sources.len(),
            },
        )?
        else {
            return Err(unexpected("sources"));
        };
        let full = page.len() == page_size;
        sources.extend(page);
        if !full {
            return Ok(sources);
        }
    }
}

/// One source's status, by id.
///
/// # Errors
///
/// Returns the Library's failure (not found for an unknown id).
pub fn source_status(
    runtime: &LibraryRuntime,
    source_id: &UpstreamSourceId,
) -> Result<UpstreamSourceStatus, CommandFailure> {
    match read_upstream(
        runtime,
        UpstreamQuery::Source {
            source_id: source_id.clone(),
        },
    )? {
        UpstreamAnswer::Source(status) => Ok(status),
        _ => Err(unexpected("a source")),
    }
}

/// Writes one machine-local update check row as the app: an ordinary serialized write that is
/// not authority, so it publishes no revision and wakes no reconciliation.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn record_update_check(
    runtime: &LibraryRuntime,
    source_id: &UpstreamSourceId,
    write: UpdateCheckWrite,
) -> Result<(), CommandFailure> {
    let generation = runtime.coordinator().current_generation()?;
    match runtime.execute_direct(
        LibraryCommand::RecordUpdateCheck {
            generation,
            source_id: source_id.clone(),
            write,
        },
        Actor::app(),
    )? {
        CommandResult::UpdateCheckRecorded { .. } => Ok(()),
        _ => Err(unexpected("an update check")),
    }
}

/// Records a notification for every source the user may be told about at `now_ms`.
///
/// At most one per source per day, and it returns the ones recorded: a notification is shown
/// only once it is recorded, so two passes in one day never notify twice.
#[must_use]
pub fn record_notifications(
    runtime: &LibraryRuntime,
    statuses: &[UpstreamSourceStatus],
    now_ms: i64,
) -> Vec<UpstreamSourceStatus> {
    engine::upstream::sources_to_notify(statuses, now_ms)
        .into_iter()
        .filter(|status| {
            record_update_check(
                runtime,
                &status.source.id,
                UpdateCheckWrite::Notified { at_ms: now_ms },
            )
            .inspect_err(|failure| {
                tracing::warn!(error = %failure.detail, "could not record a notification");
            })
            .is_ok()
        })
        .cloned()
        .collect()
}

/// The kind and sanitised message of a failed check of a source of `source_kind`. Over ssh the
/// server's text can steer git's own lines, so only the kind's summary is kept. A plugin moved
/// to another repository keeps that repository's identity as its message.
#[must_use]
fn check_failure(error: &SourceError, source_kind: &UpstreamSourceKind) -> UpdateCheckFailure {
    let kind = match error.kind() {
        SourceErrorKind::FolderNotFound => UpdateCheckErrorKind::FolderMissing,
        SourceErrorKind::Offline | SourceErrorKind::Timeout => UpdateCheckErrorKind::Offline,
        SourceErrorKind::Moved => UpdateCheckErrorKind::Moved,
        _ => UpdateCheckErrorKind::Unavailable,
    };
    UpdateCheckFailure {
        kind,
        message: match error {
            SourceError::Moved(identity) => remote_text(identity),
            _ => failure_text(error, source_kind),
        },
    }
}

/// The text of `error` for a source of `kind`: the typed, sanitised message, or over ssh (the
/// source, or a plugin's catalog or location) only the kind's summary.
#[must_use]
pub fn failure_text(error: &SourceError, kind: &UpstreamSourceKind) -> String {
    let over_ssh = match kind {
        UpstreamSourceKind::Git { url, .. } => url.uses_ssh(),
        UpstreamSourceKind::Marketplace {
            catalog, location, ..
        } => catalog.url.uses_ssh() || location.url.uses_ssh(),
        UpstreamSourceKind::KitlingCatalog { .. } => false,
    };
    if over_ssh && matches!(error, SourceError::Git(_)) {
        error.kind().summary().to_owned()
    } else {
        remote_text(&error.to_string())
    }
}

/// The newest pin a source offers, the members it changes and the new members it holds, without
/// recording anything: a git fetch of its reference (for a plugin, from where its catalog says
/// it is now), or the current catalog's pin for a pick. `None` when nothing is newer and no new
/// member waits, and for git when no member's files would change and none is new (a README at
/// the repository root or a folder outside every member moved the commit, not the skills). New
/// members found at the source's own pin (an update applied without them) are offered at that
/// pin.
fn newest_pin(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    status: &UpstreamSourceStatus,
    caller: Caller<'_>,
    catalogs: &mut Catalogs,
) -> Result<Option<FoundUpdate>, SourceError> {
    let pin = &status.source.pin;
    let every_member = || {
        status
            .members
            .iter()
            .map(|member| member.resource_id.clone())
            .collect::<Vec<_>>()
    };
    let git = || access.git.ok_or(SourceError::Unsupported);
    let (kind, fetched) = match &status.source.kind {
        UpstreamSourceKind::KitlingCatalog { entry } => {
            // A pick the catalog no longer lists stops offering updates; its copy stays.
            let Some(entry) = access.catalog.ok_or(SourceError::Unsupported)?.entry(entry) else {
                return Ok(None);
            };
            let incoming = entry.pin();
            let members = every_member();
            return Ok(
                (incoming.upstream_digest != pin.upstream_digest && !members.is_empty()).then_some(
                    FoundUpdate {
                        pin: incoming,
                        changed_members: members,
                        new_members: Vec::new(),
                    },
                ),
            );
        }
        kind @ UpstreamSourceKind::Git { .. } => {
            let source = kind.proposed().ok_or(SourceError::Unsupported)?;
            (kind.clone(), git()?.fetch(&source, caller)?.snapshot)
        }
        kind @ UpstreamSourceKind::Marketplace { .. } => {
            let git = git()?;
            let current = current_plugin(git, kind, caller, catalogs)?;
            let snapshot = fetch_plugin(git, &current, caller)?.0.snapshot;
            (current, snapshot)
        }
    };
    answer_folders_at_pin(runtime, access, status, caller)?;
    let planned = planned_changes(runtime, status, &kind, &fetched);
    if fetched.upstream_digest == pin.upstream_digest {
        let new_members = planned.map_or_default(|(_, new)| new);
        return Ok((!new_members.is_empty()).then(|| FoundUpdate {
            pin: pin.clone(),
            changed_members: Vec::new(),
            new_members,
        }));
    }
    let (changed, new_members) = planned.unwrap_or_else(|| (every_member(), Vec::new()));
    Ok(
        (!changed.is_empty() || !new_members.is_empty()).then(|| FoundUpdate {
            pin: fetched.pin(),
            changed_members: changed,
            new_members,
        }),
    )
}

/// Answers every member folder at the pin of a source this machine has answered none of: one
/// imported from a Library file, which never carries a machine's answers. Read at the pin (from
/// the cache when it holds it), so a folder skipped on the first machine is not offered as new,
/// and only one added upstream after that pin is. Once any folder is answered, reads nothing.
fn answer_folders_at_pin(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    status: &UpstreamSourceStatus,
    caller: Caller<'_>,
) -> Result<(), SourceError> {
    let UpstreamAnswer::KnownMembers(known) = read_upstream(
        runtime,
        UpstreamQuery::KnownMembers {
            source_id: status.source.id.clone(),
        },
    )?
    else {
        return Err(unexpected("the known members").into());
    };
    if !known.is_empty() {
        return Ok(());
    }
    let at_pin = read_update(runtime, access, status, &status.source.pin, caller)?.plan;
    let paths = status
        .members
        .iter()
        .map(|member| member.upstream_path.clone())
        .chain(at_pin.new_members.into_iter().map(|new| new.upstream_path))
        .collect();
    Ok(record_update_check(
        runtime,
        &status.source.id,
        UpdateCheckWrite::FoldersAtPin { paths },
    )?)
}

/// The members whose files `snapshot` changes (or loses): those whose plan against it has a
/// row the upstream side changed; and the new members it holds that this machine never
/// answered. `None` when the plan cannot be read, so every member is offered the review and it
/// says why.
fn planned_changes(
    runtime: &LibraryRuntime,
    status: &UpstreamSourceStatus,
    kind: &UpstreamSourceKind,
    snapshot: &UpstreamSnapshot,
) -> Option<(Vec<ResourceId>, Vec<Option<UpstreamPath>>)> {
    let Ok(UpstreamAnswer::PlanUpdate(plan)) = read_upstream(
        runtime,
        UpstreamQuery::PlanUpdate {
            source_id: status.source.id.clone(),
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
        },
    ) else {
        return None;
    };
    Some((
        plan.members
            .into_iter()
            .filter(engine::upstream::UpstreamMemberUpdate::changes)
            .map(|member| member.resource_id)
            .collect(),
        plan.new_members
            .into_iter()
            .map(|member| member.upstream_path)
            .collect(),
    ))
}

/// Checks one source for an update and records the result machine-locally. Never applies
/// anything: the app applies an offered update ([`apply_offered_updates`]).
///
/// # Errors
///
/// Returns the Library's failure to record; a failed check is recorded and returned as
/// `Ok(Err(..))`.
pub fn check_source(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    status: &UpstreamSourceStatus,
    now_ms: i64,
    caller: Caller<'_>,
) -> Result<Result<Option<UpstreamPin>, UpdateCheckFailure>, CommandFailure> {
    check_one(
        runtime,
        access,
        status,
        now_ms,
        caller,
        &mut Catalogs::default(),
    )
}

/// [`check_source`] in a pass that reads each marketplace's catalog once, through `catalogs`.
fn check_one(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    status: &UpstreamSourceStatus,
    now_ms: i64,
    caller: Caller<'_>,
    catalogs: &mut Catalogs,
) -> Result<Result<Option<UpstreamPin>, UpdateCheckFailure>, CommandFailure> {
    let outcome = match newest_pin(runtime, access, status, caller, catalogs) {
        Err(SourceError::Unsupported) => return Ok(Ok(None)),
        // A cancelled check learned nothing about the source: nothing is recorded.
        Err(error @ SourceError::Git(GitError::Cancelled)) => {
            return Ok(Err(check_failure(&error, &status.source.kind)));
        }
        Err(error) => {
            tracing::info!(
                source = %status.source.id,
                error = %failure_text(&error, &status.source.kind),
                "an update check failed"
            );
            Err(check_failure(&error, &status.source.kind))
        }
        Ok(found) => Ok(found),
    };
    // Bound to the source as it was read: a check that lands after the source moved its pin,
    // folder, or kind is dropped by storage.
    record_update_check(
        runtime,
        &status.source.id,
        UpdateCheckWrite::Checked {
            checked_at_ms: now_ms,
            base_pin: status.source.pin.clone(),
            kind: status.source.kind.clone(),
            outcome: outcome.clone(),
        },
    )?;
    Ok(outcome.map(|found| found.map(|found| found.pin)))
}

/// Runs every due check, one at a time, and returns the sources as they stand after. A
/// cancelled pass stops between checks.
///
/// # Errors
///
/// Returns the Library's failure to read or record.
pub fn check_due(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    now_ms: i64,
    caller: Caller<'_>,
) -> Result<Vec<UpstreamSourceStatus>, CommandFailure> {
    check_where(runtime, access, now_ms, caller, |statuses| {
        due_sources(statuses, now_ms)
    })
}

/// Checks the sources `select` picks, one at a time, and returns the sources as they stand
/// after.
///
/// The pass reads each marketplace's catalog once, however many of its plugins it checks. A
/// cancelled pass stops between checks.
///
/// # Errors
///
/// Returns the Library's failure to read or record.
pub fn check_where(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    now_ms: i64,
    caller: Caller<'_>,
    select: impl for<'a> Fn(&'a [UpstreamSourceStatus]) -> Vec<&'a UpstreamSourceStatus>,
) -> Result<Vec<UpstreamSourceStatus>, CommandFailure> {
    let statuses = source_statuses(runtime)?;
    let mut catalogs = Catalogs::default();
    for status in select(&statuses) {
        if caller.cancel.load(Ordering::Relaxed) {
            break;
        }
        // Recorded; the statuses read below show it.
        let _checked = check_one(runtime, access, status, now_ms, caller, &mut catalogs)?;
    }
    source_statuses(runtime)
}

/// An update read for review: the kind it was read as (another folder for Change source
/// folder), the incoming files, and the plan of every member against them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdateRead {
    pub kind: UpstreamSourceKind,
    pub snapshot: Arc<UpstreamSnapshot>,
    pub plan: UpstreamUpdatePlan,
}

fn plan_update(
    runtime: &LibraryRuntime,
    status: &UpstreamSourceStatus,
    kind: UpstreamSourceKind,
    snapshot: UpstreamSnapshot,
) -> Result<UpdateRead, SourceError> {
    let UpstreamAnswer::PlanUpdate(plan) = read_upstream(
        runtime,
        UpstreamQuery::PlanUpdate {
            source_id: status.source.id.clone(),
            kind: kind.clone(),
            snapshot: Box::new(snapshot.clone()),
        },
    )?
    else {
        return Err(unexpected("a plan").into());
    };
    Ok(UpdateRead {
        kind,
        snapshot: Arc::new(snapshot),
        plan,
    })
}

/// Reads the offered pin `incoming` of a source and plans it against every member.
///
/// A git update is read from the cache when it holds the commit (so it works offline), a pick's
/// from its archive; either way the files must reproduce the offered digest.
///
/// # Errors
///
/// Returns why the update could not be read.
pub fn read_update(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    status: &UpstreamSourceStatus,
    incoming: &UpstreamPin,
    caller: Caller<'_>,
) -> Result<UpdateRead, SourceError> {
    let kind = status.source.kind.clone();
    let snapshot = match &kind {
        UpstreamSourceKind::Git { url, path, .. } => {
            access
                .git
                .ok_or(SourceError::Unsupported)?
                .read_pinned(url, path.as_ref(), incoming, caller)?
                .snapshot
        }
        UpstreamSourceKind::KitlingCatalog { entry } => {
            let entry = access
                .catalog
                .ok_or(SourceError::Unsupported)?
                .entry(entry)
                .filter(|entry| &entry.pin() == incoming)
                .ok_or(SourceError::NotInCatalog)?;
            download_pick(access.transport.ok_or(SourceError::Unsupported)?, entry)?
        }
        UpstreamSourceKind::Marketplace { .. } => {
            let git = access.git.ok_or(SourceError::Unsupported)?;
            // Where the catalog says the plugin is now, within its own repository; otherwise
            // (the catalog cannot be read or moved the plugin elsewhere, or the pin cannot be
            // read there) where it was, so an update found before can still be reviewed from
            // the cache. A move to another repository is never read: a check records it.
            if let Ok(current) = current_plugin(git, &kind, caller, &mut Catalogs::default())
                && current != kind
                && let Ok(snapshot) = read_plugin_pin(git, &current, incoming, caller)
            {
                return plan_update(runtime, status, current, snapshot);
            }
            read_plugin_pin(git, &kind, incoming, caller)?
        }
    };
    plan_update(runtime, status, kind, snapshot)
}

/// Change source folder: fetches the same repository and reference at `path` and plans it
/// against every member, as an ordinary update.
///
/// # Errors
///
/// Returns why the folder could not be read, or [`SourceError::Unsupported`] for a source that
/// is not a git source.
pub fn read_new_folder(
    runtime: &LibraryRuntime,
    git: &GitSources,
    status: &UpstreamSourceStatus,
    path: Option<UpstreamPath>,
    caller: Caller<'_>,
) -> Result<UpdateRead, SourceError> {
    let kind = status
        .source
        .kind
        .with_path(path)
        .ok_or(SourceError::Unsupported)?;
    let source = kind.proposed().ok_or(SourceError::Unsupported)?;
    let fetched = git.fetch(&source, caller)?;
    if fetched.snapshot.member_folders().is_empty() {
        return Err(SourceError::NothingToAdd);
    }
    plan_update(runtime, status, kind, fetched.snapshot)
}

/// Change source folder, as the user chose it: the `ResolveUpstream` to submit as the app.
///
/// Reads `path` and answers it as Kitling applies an update
/// (`engine::source_review::folder_move_answers`), so nothing is approved and a member with the
/// user's own edits keeps its copy. It is bound to the pin the plan was read against.
///
/// # Errors
///
/// Returns why the folder could not be read or a member's files cannot be installed.
pub fn prepare_new_folder(
    runtime: &LibraryRuntime,
    git: &GitSources,
    status: &UpstreamSourceStatus,
    path: Option<UpstreamPath>,
    caller: Caller<'_>,
) -> Result<LibraryMutation, SourceError> {
    let read = read_new_folder(runtime, git, status, path, caller)?;
    let answers = engine::source_review::folder_move_answers(&read.plan);
    resolve_update(&read, answers.resolutions)
}

/// Folders of a git source's repository it could move to (Change source folder).
///
/// Every skill folder for a source of one skill, or every folder holding skill folders for a
/// source of several; never the current folder. Lists tree names at the same reference and
/// reads no file, so a large repository still lists.
///
/// # Errors
///
/// Returns why the repository could not be listed, or [`SourceError::Unsupported`] for a
/// source that is not a git source.
pub fn folder_candidates(
    git: &GitSources,
    status: &UpstreamSourceStatus,
    caller: Caller<'_>,
) -> Result<Vec<Option<UpstreamPath>>, SourceError> {
    let UpstreamSourceKind::Git { path: current, .. } = &status.source.kind else {
        return Err(SourceError::Unsupported);
    };
    let root = status
        .source
        .kind
        .with_path(None)
        .and_then(|kind| kind.proposed())
        .ok_or(SourceError::Unsupported)?;
    let one_skill = status
        .source
        .members
        .iter()
        .all(|member| member.upstream_path.is_none());
    let mut folders = git
        .list_skill_folders(&root, caller)?
        .into_iter()
        .filter_map(|folder| {
            let folder = if one_skill {
                folder
            } else {
                folder
                    .rsplit_once('/')
                    .map(|(parent, _)| parent.to_owned())?
            };
            if folder.is_empty() {
                Some(None)
            } else {
                UpstreamPath::parse(&folder).ok().map(Some)
            }
        })
        .filter(|folder| folder != current)
        .collect::<Vec<_>>();
    folders.sort();
    folders.dedup();
    Ok(folders)
}

/// The resolve of an update read with [`read_update`] or [`read_new_folder`].
///
/// It is bound to the read files, the pin the plan was read against, and the kind it was read
/// as. `members` carry the answers (`engine::source_review::update_answers`).
///
/// # Errors
///
/// Returns why a member's incoming files cannot be installed.
pub fn resolve_update(
    read: &UpdateRead,
    members: Vec<UpstreamMemberResolution>,
) -> Result<LibraryMutation, SourceError> {
    Ok(LibraryMutation::ResolveUpstream {
        source_id: read.plan.source_id.clone(),
        snapshot: Box::new((*read.snapshot).clone()),
        members,
        reviewed: Box::new(ReviewedUpstream {
            kind: read.kind.clone(),
            base_pin: Some(read.plan.pin.clone()),
            commit: read.snapshot.commit.clone(),
            upstream_digest: read.snapshot.upstream_digest.clone(),
            members: declined_reviews(&read.plan)
                .map_err(|refusal| SourceError::Library(remote_text(&refusal.to_string())))?,
            request_id: None,
            project_id: None,
            origin: engine::upstream::InstallOrigin::Reviewed,
        }),
    })
}

/// An offered update made ready to apply for the user.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateApply {
    /// The `ResolveUpstream` to submit as the app, bound to the pin the update was read
    /// against. `leaves_waiting` says a new or changed permission field on a path the user
    /// approved arrives left out and waits in Approvals.
    Ready {
        mutation: Box<LibraryMutation>,
        leaves_waiting: bool,
    },
}

/// Reads the update `status` offers and answers it as Kitling applies it for the user.
///
/// Every flagged row takes the update and no approval is granted
/// (`engine::source_review::update_answers`). A member the user edited, or whose updates are
/// paused, keeps its copy and the rest of the source updates; the update then waits on that
/// member until it is used (`LibraryMutation::UseSourceVersion`). `None` when nothing is
/// offered, or when
/// `status` was read before the source's pin moved: the resolve is bound to the pin the plan
/// was read against, so an update never applies twice.
///
/// Building the resolve grants nothing: `ResolveUpstream` is accepted only from the app actor
/// (`engine::commands`' `granted_by_user`), so the daily pass and Update submit it
/// as the app acting on the user's setting or click, and no agent or command-line caller can.
///
/// # Errors
///
/// Returns why the update could not be read or a member's files cannot be installed.
pub fn prepare_update(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    status: &UpstreamSourceStatus,
    caller: Caller<'_>,
) -> Result<Option<UpdateApply>, SourceError> {
    let Some(incoming) = status.offered_update().cloned() else {
        return Ok(None);
    };
    let read = read_update(runtime, access, status, &incoming, caller)?;
    if read.plan.pin != status.source.pin {
        return Ok(None);
    }
    let answers = engine::source_review::update_answers(&read.plan);
    Ok(Some(UpdateApply::Ready {
        mutation: Box::new(resolve_update(&read, answers.resolutions)?),
        leaves_waiting: answers.leaves_waiting,
    }))
}

/// What applying one source's offered update did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateOutcome {
    /// Applied; `leaves_waiting` says a permission field now waits on a Resource. A member the
    /// user edited or paused kept its copy, and the update waits on it. `updated` lists the
    /// members whose content changed, so the app can say so and offer Undo.
    Applied {
        leaves_waiting: bool,
        updated: Vec<UpdatedMember>,
    },
    /// Nothing applied: the update could not be read or resolved. It stays offered.
    Failed(String),
}

/// A member an applied update changed: the version it had just before, read when the update
/// applied, so Undo puts back exactly that one even if the skill changes again later.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpdatedMember {
    pub resource_id: ResourceId,
    /// Its name. Untrusted text.
    pub name: String,
    pub previous_revision_id: RevisionId,
    pub revision_id: RevisionId,
}

/// The head version of `resource_id`; `None` when it has none or cannot be read.
fn head_revision(runtime: &LibraryRuntime, resource_id: &ResourceId) -> Option<RevisionId> {
    let generation = runtime.coordinator().current_generation().ok()?;
    match runtime.execute_direct(
        LibraryCommand::ReadResourceRevisions {
            generation,
            resource_id: resource_id.clone(),
            limit: 1,
            include_unpublished: false,
        },
        Actor::app(),
    ) {
        Ok(CommandResult::Revisions { revisions, .. }) => revisions
            .first()
            .map(|revision| revision.revision_id().clone()),
        _ => None,
    }
}

/// Applies every offered update of a source that is not paused (Update automatically).
///
/// One source at a time, through `submit` (the app's write path, as the app). A member the
/// user edited or paused keeps its copy and never holds up the rest of its source. A cancelled
/// pass stops between sources.
///
/// # Errors
///
/// Returns the Library's failure to read the sources.
pub fn apply_offered_updates(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    caller: Caller<'_>,
    submit: impl Fn(LibraryMutation) -> Result<(), CommandFailure>,
) -> Result<Vec<(UpstreamSourceId, UpdateOutcome)>, CommandFailure> {
    let statuses = source_statuses(runtime)?;
    let mut outcomes = Vec::new();
    // New members alone are never applied for the user: they wait for Add or Skip.
    for status in statuses
        .iter()
        .filter(|status| !status.paused() && status.offered_changes().is_some())
    {
        if caller.cancel.load(Ordering::Relaxed) {
            break;
        }
        let outcome = match prepare_update(runtime, access, status, caller) {
            Ok(None) => continue,
            Ok(Some(UpdateApply::Ready {
                mutation,
                leaves_waiting,
            })) => {
                // Read each member's version just before the update, so Undo restores that one.
                // Collected eagerly: the heads must be read before the update applies, not
                // lazily after.
                let before = status
                    .members
                    .iter()
                    .filter_map(|member| {
                        head_revision(runtime, &member.resource_id).map(|head| (member, head))
                    })
                    .collect::<Vec<_>>();
                match submit(*mutation) {
                    Ok(()) => UpdateOutcome::Applied {
                        leaves_waiting,
                        updated: before
                            .into_iter()
                            .filter_map(|(member, previous_revision_id)| {
                                let revision_id = head_revision(runtime, &member.resource_id)?;
                                (revision_id != previous_revision_id).then(|| UpdatedMember {
                                    resource_id: member.resource_id.clone(),
                                    name: member.name.clone(),
                                    previous_revision_id,
                                    revision_id,
                                })
                            })
                            .collect(),
                    },
                    Err(failure) => UpdateOutcome::Failed(failure.detail),
                }
            }
            Err(error) => UpdateOutcome::Failed(failure_text(&error, &status.source.kind)),
        };
        if let UpdateOutcome::Failed(error) = &outcome {
            tracing::info!(source = %status.source.id, %error, "an update did not apply");
        }
        outcomes.push((status.source.id.clone(), outcome));
    }
    Ok(outcomes)
}

/// Why the user is told about a source after a pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UpdateNotice {
    /// An update waits for Update (Update automatically is off, or it did not apply), or waits
    /// on a member the user edited.
    Available,
    /// An update applied and a changed permission field waits on the Resource.
    NeedsApproval,
}

/// Records a notification for every source a pass left something waiting on.
///
/// At most one per source per day; returns the ones recorded, with why. An update that applied
/// with nothing waiting is not told about; nor is a paused source.
///
/// # Errors
///
/// Returns the Library's failure to read the sources.
pub fn record_update_notifications(
    runtime: &LibraryRuntime,
    outcomes: &[(UpstreamSourceId, UpdateOutcome)],
    now_ms: i64,
) -> Result<Vec<(UpstreamSourceStatus, UpdateNotice)>, CommandFailure> {
    let notices = source_statuses(runtime)?
        .into_iter()
        .filter(|status| {
            !status.paused()
                && status
                    .last_check
                    .as_ref()
                    .is_none_or(|check| check.may_notify(now_ms))
        })
        .filter_map(|status| {
            let applied_waiting = outcomes.iter().any(|(source_id, outcome)| {
                *source_id == status.source.id
                    && matches!(
                        outcome,
                        UpdateOutcome::Applied {
                            leaves_waiting: true,
                            ..
                        }
                    )
            });
            let notice = if applied_waiting {
                UpdateNotice::NeedsApproval
            } else if status.offered_update().is_some() {
                UpdateNotice::Available
            } else {
                return None;
            };
            Some((status, notice))
        })
        .filter(|(status, _)| {
            record_update_check(
                runtime,
                &status.source.id,
                UpdateCheckWrite::Notified { at_ms: now_ms },
            )
            .inspect_err(|failure| {
                tracing::warn!(error = %failure.detail, "could not record a notification");
            })
            .is_ok()
        })
        .collect();
    Ok(notices)
}

/// The git URLs the sources of a Library fetch from (a plugin's catalog and its own
/// repository), read page by page with `read`.
fn git_urls(
    read: impl Fn(UpstreamQuery) -> Result<UpstreamAnswer, CommandFailure>,
) -> Result<Vec<String>, CommandFailure> {
    let page_size = engine::upstream::MAX_UPSTREAM_SOURCE_PAGE;
    let mut urls = Vec::new();
    let mut offset = 0;
    loop {
        let UpstreamAnswer::Sources(page) = read(UpstreamQuery::Sources {
            limit: page_size,
            offset,
        })?
        else {
            return Err(unexpected("sources"));
        };
        offset += page.len();
        let full = page.len() == page_size;
        urls.extend(page.iter().flat_map(|status| match &status.source.kind {
            UpstreamSourceKind::Git { url, .. } => vec![url.as_str().to_owned()],
            UpstreamSourceKind::Marketplace {
                catalog, location, ..
            } => vec![
                catalog.url.as_str().to_owned(),
                location.url.as_str().to_owned(),
            ],
            UpstreamSourceKind::KitlingCatalog { .. } => Vec::new(),
        }));
        if !full {
            return Ok(urls);
        }
    }
}

/// Records the git URLs the Library of `runtime` references and collects the git cache.
/// Starts no `git`; runs whatever the daily switch says.
///
/// # Errors
///
/// Returns why the sources could not be read or the cache collected.
pub fn collect_cache(
    runtime: &LibraryRuntime,
    git: &GitSources,
    caller: Caller<'_>,
) -> Result<usize, SourceError> {
    let urls = git_urls(|query| read_upstream(runtime, query))?;
    Ok(git.collect(&runtime.location().root, &urls, caller)?)
}

/// Collects the git cache after a preview fetched `url`, unless this Library already references
/// `url`: then the preview added nothing collectable, and the fetch slot is not taken again.
///
/// # Errors
///
/// Returns why the sources could not be read or the cache collected.
pub fn collect_after_preview(
    runtime: &LibraryRuntime,
    git: &GitSources,
    url: &SourceUrl,
    caller: Caller<'_>,
) -> Result<usize, SourceError> {
    let urls = git_urls(|query| read_upstream(runtime, query))?;
    if urls.iter().any(|referenced| referenced == url.as_str()) {
        return Ok(0);
    }
    Ok(git.collect(&runtime.location().root, &urls, caller)?)
}

/// Rewrites a Library's `referenced/` file after its sources change, so collection by any
/// Library on this machine keeps what it just added. Every runtime has one; it does nothing
/// until a [`GitSources`] is tracked.
#[derive(Debug, Default)]
pub(crate) struct SourceReferences {
    git: Mutex<Option<Arc<GitSources>>>,
}

impl SourceReferences {
    /// Records references in `git`'s cache from now on.
    pub(crate) fn track(&self, git: Arc<GitSources>) {
        *self.git.lock().unwrap_or_else(PoisonError::into_inner) = Some(git);
    }

    /// After `outcome` commits: an install, resolve, Stop updates, a removed source, or a
    /// deleted Resource (which leaves its source) rewrites the file. Failures are logged; collection rewrites
    /// it again.
    pub(crate) fn after_commit(
        &self,
        coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
        library_root: &Path,
        outcome: &MutationOutcome,
    ) {
        if !matches!(
            outcome,
            MutationOutcome::UpstreamCommitted { .. }
                | MutationOutcome::UpstreamUpdatesStopped { .. }
                | MutationOutcome::UpstreamSourceRemoved { .. }
                | MutationOutcome::ResourceDeleted { .. }
        ) {
            return;
        }
        self.rewrite(coordinator, library_root);
    }

    /// Rewrites the file from the Library's sources now: after a commit that may change them
    /// ([`Self::after_commit`]), or a run that brought in harness plugins. Failures are logged.
    pub(crate) fn rewrite(
        &self,
        coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
        library_root: &Path,
    ) {
        let Some(git) = self
            .git
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        let urls = git_urls(|query| {
            let generation = coordinator.current_generation()?;
            match coordinator
                .execute_as(
                    LibraryCommand::ReadUpstream { generation, query },
                    Actor::app(),
                )
                .map_err(|error| CommandFailure::from_coordinator(&error))?
            {
                CommandResult::Upstream { answer } => Ok(*answer),
                _ => Err(unexpected("an upstream read")),
            }
        });
        let recorded = urls.map_err(|failure| failure.detail).and_then(|urls| {
            git.record_references(library_root, &urls)
                .map_err(|error| error.to_string())
        });
        if let Err(error) = recorded {
            tracing::info!(%error, "could not record the sources this Library references");
        }
    }
}

pub mod harness_plugins;
pub mod new_members;

#[cfg(test)]
#[path = "sources/tests.rs"]
mod tests;
