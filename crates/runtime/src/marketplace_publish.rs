//! Publishing a Skill into the user's local clone of a marketplace repository, and the
//! publications that remember it (docs/marketplace-publishing-plan.md, Runtime and supervisor).
//!
//! - [`candidates`]: the clones the Add to a marketplace sheet offers, most recent first, read
//!   from what the Library already knows (publications, Projects added or suggested, followed
//!   marketplaces), never from a disk scan.
//! - [`publish`]: writes the Skill's head into a clone in the layout it has
//!   (`harnesses::marketplace_publish`), then records the publication. A folder changed outside
//!   Kitling is replaced only when the user asks.
//! - [`create`]: Make it a marketplace (or Start a new marketplace), then [`publish`].
//! - [`state`]: each publication's state, read on demand; git is never polled.
//!
//! Kitling never runs a git command that writes: commit, push and pull request stay with the
//! user. Publication rows are machine-local.

use std::path::{Path, PathBuf};

use domain::identifiers::{ResourceId, RevisionId};
use domain::resource::{Resource, ResourceKind};
use engine::commands::{CommandResult, LibraryCommand};
use engine::marketplace_follow::FollowedMarketplace;
use engine::operation::Actor;
use engine::publication::{
    OnChangedThere, Publication, PublicationLayout, PublicationState, PublicationWrite,
    publication_state,
};
use engine::read_models::{RevisionFile, RevisionFileContent};
use engine::upstream::{UpstreamAnswer, UpstreamQuery};
use harnesses::marketplace::catalog::CATALOG_FILES;
use harnesses::marketplace_publish::{
    Layout, PublishError, SkillFile, apply, can_make_marketplace, create_bundle, folder_digest,
    git_status_of, git_user_name, layout_of, origin_identity, plan_publish,
};

use crate::errors::CommandFailure;
use crate::library::LibraryRuntime;
use crate::marketplace_follows::followed_marketplaces;
use crate::project_suggestions::ProjectSuggestion;
use crate::sources::{read_upstream, unexpected};

/// Why a folder is offered as a place to publish.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateReason {
    /// The Library already published a Skill there.
    Published,
    /// A Project (added, or suggested from agent history) whose root has a plugin catalog.
    HasCatalog,
    /// A Project whose `origin` is the repository of a marketplace the Library follows.
    FollowsMarketplace,
}

/// What the sheet can do with a candidate folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CandidateStatus {
    /// A marketplace Kitling can add to (a bundle, or a plugin per folder).
    Marketplace,
    /// No plugin catalog yet: "isn't a marketplace yet", with Make it a marketplace ([`create`]).
    NotAMarketplaceYet,
    /// No plugin catalog, and the repository has other code: a disabled row ("add it as a
    /// Project instead").
    HasOtherCode,
    /// A catalog Kitling can't add to, or a folder it can't read: a disabled row, with why.
    Unsupported(String),
}

/// A folder the Add to a marketplace sheet offers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub path: PathBuf,
    /// The folder's name, which names the marketplace ("team-plugins").
    pub name: String,
    pub reason: CandidateReason,
    pub status: CandidateStatus,
}

/// What the sheet can do with the folder at `root`, read from its catalogs (and, without one,
/// whether it may be made a marketplace).
fn candidate_status(root: &Path) -> CandidateStatus {
    match layout_of(root) {
        Ok(Layout::Bundle { .. } | Layout::PluginPerFolder { .. }) => CandidateStatus::Marketplace,
        Ok(Layout::None) => match can_make_marketplace(root) {
            Ok(true) => CandidateStatus::NotAMarketplaceYet,
            Ok(false) => CandidateStatus::HasOtherCode,
            Err(error) => CandidateStatus::Unsupported(error.to_string()),
        },
        Ok(Layout::Unsupported(reason)) => CandidateStatus::Unsupported(reason),
        Err(error) => CandidateStatus::Unsupported(error.to_string()),
    }
}

/// Where a publish writes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Destination {
    /// One of the [`candidates`]: refused when it is no longer one.
    Candidate(PathBuf),
    /// A folder the user chose in the folder picker (Choose another folder).
    Chosen(PathBuf),
}

impl Destination {
    fn path(&self) -> &Path {
        match self {
            Self::Candidate(path) | Self::Chosen(path) => path,
        }
    }
}

/// What a publish did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Published {
    /// The publication as recorded.
    pub publication: Publication,
    /// The files written, absolute; empty when the clone already held the Skill as it is.
    pub written: Vec<PathBuf>,
}

/// A publication and its state now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublicationStatus {
    pub publication: Publication,
    pub state: PublicationState,
}

/// Why nothing was published. Nothing is written for any of them but [`Self::Publish`] with a
/// write error, and [`Self::Library`] after the files were written (the publication could not
/// be recorded).
#[derive(Debug, thiserror::Error)]
pub enum PublishFailure {
    /// Only a Skill is published.
    #[error("Only a skill can be shared to a marketplace.")]
    NotASkill,
    /// The destination is not a folder the sheet offers any more, and was not chosen.
    #[error("{} is not a marketplace Kitling offers here", .0.display())]
    NotACandidate(PathBuf),
    /// The folder may not be made a marketplace: it is a repository with other code.
    #[error(
        "This repo has other code. To share skills with people working in it, add it as a \
         Project instead."
    )]
    HasOtherCode,
    /// The Skill's folder there differs from what Kitling last published: the user decides
    /// (Replace with yours).
    #[error("{} was changed in the marketplace", .0.display())]
    ChangedThere(PathBuf),
    /// The marketplace layer refused or failed.
    #[error(transparent)]
    Publish(PublishError),
    /// The Library failed.
    #[error("{0}")]
    Library(String),
}

impl PublishFailure {
    /// Why the marketplace's catalog is not one Kitling can add to, when that is the refusal.
    #[must_use]
    pub fn unsupported_reason(&self) -> Option<&str> {
        match self {
            Self::Publish(PublishError::Unsupported(reason)) => Some(reason),
            _ => None,
        }
    }
}

impl From<PublishError> for PublishFailure {
    fn from(error: PublishError) -> Self {
        match error {
            PublishError::ChangedThere(path) => Self::ChangedThere(path),
            error => Self::Publish(error),
        }
    }
}

impl From<CommandFailure> for PublishFailure {
    fn from(failure: CommandFailure) -> Self {
        Self::Library(failure.detail)
    }
}

/// Whether `root` has any of the three plugin catalogs, never read through a link.
fn has_catalog(root: &Path) -> bool {
    CATALOG_FILES.iter().any(|(folder, file)| {
        std::fs::symlink_metadata(root.join(folder).join(file))
            .is_ok_and(|metadata| metadata.is_file())
    })
}

fn folder_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The candidates among what the Library knows, most recent first, each folder once.
///
/// Publications' clones come first (newest publication first); then `projects` (in the order
/// given, most recent first) whose root has a catalog; then those whose `origin` is a followed
/// marketplace's repository. A folder that is gone is left out. Reads each folder's catalogs
/// and `git config`, never anything else.
#[must_use]
pub fn candidates_from(
    publications: &[Publication],
    projects: &[PathBuf],
    followed: &[FollowedMarketplace],
) -> Vec<Candidate> {
    let mut found: Vec<(PathBuf, CandidateReason)> = Vec::new();
    let mut offer = |path: &Path, reason| {
        if !found.iter().any(|(known, _)| known == path) {
            found.push((path.to_path_buf(), reason));
        }
    };
    for publication in publications {
        offer(&publication.clone_path, CandidateReason::Published);
    }
    for project in projects.iter().filter(|project| has_catalog(project)) {
        offer(project, CandidateReason::HasCatalog);
    }
    let followed = followed
        .iter()
        .map(|marketplace| marketplace.catalog.url.identity())
        .collect::<Vec<_>>();
    for project in projects {
        if origin_identity(project).is_some_and(|identity| followed.contains(&identity)) {
            offer(project, CandidateReason::FollowsMarketplace);
        }
    }
    found
        .into_iter()
        .filter(|(path, _)| path.is_absolute() && path.is_dir())
        .map(|(path, reason)| Candidate {
            name: folder_name(&path),
            status: candidate_status(&path),
            path,
            reason,
        })
        .collect()
}

/// Every publication, newest first.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn publications(runtime: &LibraryRuntime) -> Result<Vec<Publication>, CommandFailure> {
    match read_upstream(runtime, UpstreamQuery::Publications)? {
        UpstreamAnswer::Publications(publications) => Ok(publications),
        _ => Err(unexpected("publications")),
    }
}

/// The folders the Add to a marketplace sheet offers, most recent first ([`candidates_from`]).
///
/// They come from the Library's publications, its Projects and the `suggested` ones (newest
/// first), and its followed marketplaces. No disk scan.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn candidates(
    runtime: &LibraryRuntime,
    suggested: &[ProjectSuggestion],
) -> Result<Vec<Candidate>, CommandFailure> {
    let UpstreamAnswer::Projects(registered) = read_upstream(runtime, UpstreamQuery::Projects)?
    else {
        return Err(unexpected("projects"));
    };
    let projects = registered
        .iter()
        .map(|project| PathBuf::from(&project.path))
        .chain(suggested.iter().map(|suggestion| suggestion.path.clone()))
        .collect::<Vec<_>>();
    Ok(candidates_from(
        &publications(runtime)?,
        &projects,
        &followed_marketplaces(runtime)?,
    ))
}

/// The Skill `resource_id`, its head Revision, and that Revision's files.
fn head(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
) -> Result<(Resource, RevisionId, Vec<RevisionFile>), CommandFailure> {
    let generation = runtime.coordinator().current_generation()?;
    let CommandResult::Resource { detail } = runtime.execute_direct(
        LibraryCommand::ReadResource {
            generation,
            resource_id: resource_id.clone(),
        },
        Actor::app(),
    )?
    else {
        return Err(unexpected("a Resource"));
    };
    let generation = runtime.coordinator().current_generation()?;
    let CommandResult::RevisionFiles { files } = runtime.execute_direct(
        LibraryCommand::ReadRevisionFiles {
            generation,
            resource_id: resource_id.clone(),
            revision_id: detail.head_revision_id.clone(),
        },
        Actor::app(),
    )?
    else {
        return Err(unexpected("a Revision's files"));
    };
    Ok((detail.resource, detail.head_revision_id, files.files))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

fn record(runtime: &LibraryRuntime, write: PublicationWrite) -> Result<(), CommandFailure> {
    let generation = runtime.coordinator().current_generation()?;
    let command = match write {
        PublicationWrite::Record(publication) => LibraryCommand::RecordPublication {
            generation,
            publication,
        },
        PublicationWrite::Forget {
            resource_id,
            clone_path,
        } => LibraryCommand::ForgetPublication {
            generation,
            resource_id,
            clone_path,
        },
    };
    match runtime.execute_direct(command, Actor::app())? {
        CommandResult::PublicationRecorded {} => Ok(()),
        _ => Err(unexpected("a publication")),
    }
}

/// Who made the clone a marketplace, for the publication.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Made {
    ByKitling,
    Already,
}

/// Writes the Skill's head into the marketplace at `root` and records the publication.
fn publish_into(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    root: &Path,
    on_changed: OnChangedThere,
    made: Made,
) -> Result<Published, PublishFailure> {
    let (resource, revision_id, files) = head(runtime, resource_id)?;
    if resource.kind != ResourceKind::Skill {
        return Err(PublishFailure::NotASkill);
    }
    let layout = layout_of(root)?;
    let publication_layout = match &layout {
        Layout::Bundle { .. } => PublicationLayout::Bundle,
        Layout::PluginPerFolder { .. } => PublicationLayout::PluginPerFolder,
        Layout::None => return Err(PublishError::NotAMarketplace.into()),
        Layout::Unsupported(reason) => return Err(PublishError::Unsupported(reason.clone()).into()),
    };
    let recorded = publications(runtime)?.into_iter().find(|publication| {
        &publication.resource_id == resource_id && publication.clone_path == root
    });
    let files = skill_files(files);
    let plan = plan_publish(
        root,
        &layout,
        resource.slug.as_str(),
        &files,
        recorded
            .as_ref()
            .map(|publication| &publication.files_digest),
        on_changed,
    )?;
    let (Some(skill_path), Some(files_digest)) = (plan.skill_path(), plan.files_digest()) else {
        return Err(PublishFailure::Library(
            "the publish planned no skill folder".into(),
        ));
    };
    let publication = Publication {
        resource_id: resource_id.clone(),
        clone_path: root.to_path_buf(),
        remote_identity: origin_identity(root),
        skill_path: skill_path
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        layout: publication_layout,
        created_by_kitling: made == Made::ByKitling
            || recorded.is_some_and(|publication| publication.created_by_kitling),
        revision_id,
        files_digest: files_digest.clone(),
        published_at_ms: now_ms(),
    };
    let written = apply(&plan)?;
    record(
        runtime,
        PublicationWrite::Record(Box::new(publication.clone())),
    )?;
    Ok(Published {
        publication,
        written,
    })
}

fn checked_root(path: &Path) -> Result<&Path, PublishFailure> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(PublishFailure::NotACandidate(path.to_path_buf()))
    }
}

/// Publishes the Skill `resource_id`'s head into the marketplace clone at `destination`.
///
/// It writes in the layout the clone has, and records the publication (the Revision and the
/// digest of the folder as written). A [`Destination::Candidate`] must still be one of [`candidates`] (with
/// `suggested`); a [`Destination::Chosen`] folder is the user's own choice. A folder changed
/// outside Kitling (or someone else's Skill of that name) is replaced only with
/// [`OnChangedThere::Replace`].
///
/// # Errors
///
/// Returns why nothing was published: not a Skill, not a candidate, a folder with no catalog
/// ([`PublishError::NotAMarketplace`]: [`create`] makes it one), [`PublishFailure::ChangedThere`],
/// or the marketplace layer's refusal.
pub fn publish(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    destination: &Destination,
    on_changed: OnChangedThere,
    suggested: &[ProjectSuggestion],
) -> Result<Published, PublishFailure> {
    let root = checked_root(destination.path())?;
    if let Destination::Candidate(path) = destination
        && !candidates(runtime, suggested)?
            .iter()
            .any(|candidate| &candidate.path == path)
    {
        return Err(PublishFailure::NotACandidate(path.clone()));
    }
    publish_into(runtime, resource_id, root, on_changed, Made::Already)
}

/// Make it a marketplace: makes `folder` a marketplace, then publishes the Skill into it.
///
/// The folder gets the bundle layout. Only an empty folder, or a repository holding nothing but
/// Skills and the usual repository files, may be made one (`can_make_marketplace`). The
/// marketplace and its plugin take the folder's name; its owner is the clone's
/// `git config user.name`, or the folder's name.
///
/// # Errors
///
/// Returns [`PublishFailure::HasOtherCode`], [`PublishError::AlreadyAMarketplace`] for a folder
/// with a catalog, and anything [`publish`] returns.
pub fn create(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    folder: &Path,
) -> Result<Published, PublishFailure> {
    let root = checked_root(folder)?;
    if layout_of(root)? != Layout::None {
        return Err(PublishError::AlreadyAMarketplace.into());
    }
    if !can_make_marketplace(root)? {
        return Err(PublishFailure::HasOtherCode);
    }
    let name = folder_name(root).to_ascii_lowercase();
    let owner = git_user_name(root).unwrap_or_else(|| name.clone());
    let mut written = apply(&create_bundle(root, &name, &owner)?)?;
    let mut published = publish_into(
        runtime,
        resource_id,
        root,
        OnChangedThere::Refuse,
        Made::ByKitling,
    )?;
    written.append(&mut published.written);
    written.sort();
    written.dedup();
    published.written = written;
    Ok(published)
}

/// The state of `publication` now, for a Skill whose head is `head_revision`: reads the folder's
/// digest and `git status` of it (read-only).
#[must_use]
pub fn state_of(publication: &Publication, head_revision: &RevisionId) -> PublicationState {
    let folder = publication.clone_path.join(&publication.skill_path);
    // A folder that cannot be read (now a link, or over the limits) is not Kitling's to show as
    // published: it is offered to Locate again.
    let digest = folder_digest(&folder).ok().flatten();
    let waiting =
        !git_status_of(&publication.clone_path, Path::new(&publication.skill_path)).is_empty();
    publication_state(publication, head_revision, digest.as_ref(), waiting)
}

/// Every publication of the Skill `resource_id`, newest first, with its state now. Read when
/// the Skill's details open and after each publish; nothing polls git.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn state(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
) -> Result<Vec<PublicationStatus>, CommandFailure> {
    let mine = publications(runtime)?
        .into_iter()
        .filter(|publication| &publication.resource_id == resource_id)
        .collect::<Vec<_>>();
    if mine.is_empty() {
        return Ok(Vec::new());
    }
    let (_, head_revision, _) = head(runtime, resource_id)?;
    Ok(mine
        .into_iter()
        .map(|publication| PublicationStatus {
            state: state_of(&publication, &head_revision),
            publication,
        })
        .collect())
}

/// Forgets one publication (its folder is gone and the user removed the row). The clone is
/// never touched.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn forget(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    clone_path: &Path,
) -> Result<(), CommandFailure> {
    record(
        runtime,
        PublicationWrite::Forget {
            resource_id: resource_id.clone(),
            clone_path: clone_path.to_path_buf(),
        },
    )
}

/// What the sheet can do with a folder the user chose (Choose another folder, Start a new
/// marketplace…): the same reading as a candidate's. A path that is not absolute is
/// unsupported.
#[must_use]
pub fn status_of(folder: &Path) -> CandidateStatus {
    if folder.is_absolute() {
        candidate_status(folder)
    } else {
        CandidateStatus::Unsupported(format!("{} is not a folder path", folder.display()))
    }
}

/// The files a publish of the Skill into `folder` would write or remove, without writing.
///
/// Paths are relative to the clone: "3 files to add" in the sheet, and with
/// [`OnChangedThere::Replace`], what Replace with yours changes.
///
/// A folder that is not a marketplace yet lists what Make it a marketplace writes: the bundle's
/// manifests and the Skill's files.
///
/// # Errors
///
/// Returns what [`publish`] would refuse: not a Skill, a layout Kitling can't add to, a folder
/// changed there (with [`OnChangedThere::Refuse`]), or the marketplace layer's refusal.
pub fn preview(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    folder: &Path,
    on_changed: OnChangedThere,
) -> Result<Vec<PathBuf>, PublishFailure> {
    let root = checked_root(folder)?;
    let (resource, _, files) = head(runtime, resource_id)?;
    if resource.kind != ResourceKind::Skill {
        return Err(PublishFailure::NotASkill);
    }
    let layout = layout_of(root)?;
    if layout == Layout::None {
        let name = folder_name(root).to_ascii_lowercase();
        let owner = git_user_name(root).unwrap_or_else(|| name.clone());
        let bundle = create_bundle(root, &name, &owner)?;
        let skill = Path::new("skills").join(resource.slug.as_str());
        let mut paths = bundle
            .writes()
            .map(Path::to_path_buf)
            .chain(files.iter().map(|file| skill.join(&file.relative_path)))
            .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        return Ok(paths);
    }
    let recorded = publications(runtime)?.into_iter().find(|publication| {
        &publication.resource_id == resource_id && publication.clone_path == root
    });
    let plan = plan_publish(
        root,
        &layout,
        resource.slug.as_str(),
        &skill_files(files),
        recorded
            .as_ref()
            .map(|publication| &publication.files_digest),
        on_changed,
    )?;
    Ok(plan
        .writes()
        .map(Path::to_path_buf)
        .chain(plan.removals().iter().cloned())
        .collect())
}

/// The archive Export a copy saves: one zip.
pub const EXPORT_EXTENSION: &str = "zip";

/// Export a copy: saves the Skill's current files at `destination` as one zip.
///
/// The zip holds the Skill's folder (`<slug>/SKILL.md`, …), each file with its executable
/// bit. The file appears only once it is complete; a file already there is replaced.
///
/// # Errors
///
/// Returns [`PublishFailure::NotASkill`], and [`PublishFailure::Library`] when the Skill cannot
/// be read or the file cannot be written (nothing is left behind).
pub fn export_copy(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    destination: &Path,
) -> Result<(), PublishFailure> {
    let (resource, _, files) = head(runtime, resource_id)?;
    if resource.kind != ResourceKind::Skill {
        return Err(PublishFailure::NotASkill);
    }
    crate::private_fs::replace_file_with(destination, |file| {
        pack_skill(resource.slug.as_str(), &skill_files(files), file)
    })
    .map_err(|error| PublishFailure::Library(format!("couldn't save the copy: {error}")))
}

/// Writes `files` under the folder `slug` into `file` as a zip.
fn pack_skill(slug: &str, files: &[SkillFile], file: &mut std::fs::File) -> std::io::Result<()> {
    use std::io::Write as _;
    use zip::{CompressionMethod, write::SimpleFileOptions};
    let mut archive = zip::ZipWriter::new(std::io::BufWriter::new(file));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut files = files.iter().collect::<Vec<_>>();
    files.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    for skill_file in files {
        archive.start_file(
            format!("{slug}/{}", skill_file.relative_path),
            options.unix_permissions(if skill_file.executable { 0o755 } else { 0o644 }),
        )?;
        archive.write_all(&skill_file.content)?;
    }
    archive
        .finish()?
        .into_inner()
        .map_err(std::io::IntoInnerError::into_error)?;
    Ok(())
}

/// A Revision's files as the marketplace layer writes them, text or not.
fn skill_files(files: Vec<RevisionFile>) -> Vec<SkillFile> {
    files
        .into_iter()
        .map(|file| SkillFile {
            content: match file.content {
                RevisionFileContent::Text(text) => text.into_bytes(),
                RevisionFileContent::Binary(bytes) => bytes,
            },
            relative_path: file.relative_path,
            executable: file.executable,
        })
        .collect()
}

/// Share to a marketplace from the folder picker: publishes into `folder`.
///
/// This is the current menu item until the Share sheet replaces it. A folder with no catalog is
/// made a marketplace first when it may be made one. Returns the files written.
///
/// # Errors
///
/// Why nothing was published, in words for the app.
pub fn share_to_folder(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    folder: &Path,
) -> Result<Vec<PathBuf>, String> {
    let root = checked_root(folder).map_err(|failure| failure.to_string())?;
    let published = if layout_of(root).map_err(|error| error.to_string())? == Layout::None {
        create(runtime, resource_id, root)
    } else {
        publish(
            runtime,
            resource_id,
            &Destination::Chosen(root.to_path_buf()),
            OnChangedThere::Refuse,
            &[],
        )
    };
    published
        .map(|published| published.written)
        .map_err(|failure| failure.to_string())
}

#[cfg(test)]
mod tests;
