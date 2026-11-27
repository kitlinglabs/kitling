//! Builds a trial arm from a skill's files.
//!
//! The files are a Revision the Library holds, or a skill folder on disk
//! (`kitling eval <folder>`). Either way the eval reads its suite from the same files, and
//! delivery gets the same Resource and verified bundle a real install would.

use std::path::Path;

use domain::digest::sha256_hex;
use domain::eval_suite::EvalSuite;
use domain::eval_suite_reader::{SuiteFile, SuiteReadError, read_suite};
use domain::identifiers::{BundleDigest, ResourceId, RevisionId};
use domain::resource::{
    InvocationPolicy, RepresentationFormat, Resource, ResourceFields, ResourceFile, ResourceKind,
    ResourceOrigin, slugify,
};
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};

use super::trial::ArmInput;

/// A skill's identity fields, as a Revision or a folder's frontmatter gives them.
#[derive(Clone, Debug)]
pub(crate) struct SkillIdentity {
    pub resource_id: ResourceId,
    pub revision_id: RevisionId,
    pub name: String,
    pub description: String,
    pub invocation_policy: InvocationPolicy,
    pub format: RepresentationFormat,
    pub entrypoint_path: String,
    pub bundle_digest: BundleDigest,
}

/// A skill ready to evaluate: its arm and its suite.
#[derive(Clone, Debug)]
pub struct SkillUnderEval {
    pub arm: ArmInput,
    /// `None` when the skill has no `evals/` cases.
    pub suite: Option<EvalSuite>,
}

/// The fields a skill under eval has no source for: it is evaluated, never installed, so they
/// only need to be valid.
const EVAL_RESOURCE_VERSION: &str = "1.0.0";
const EVAL_RESOURCE_AUTHOR: &str = "You";
const EVAL_RESOURCE_TIMESTAMP: &str = "1970-01-01T00:00:00.000Z";

/// Why a skill can't be evaluated.
#[derive(Debug, thiserror::Error)]
pub enum SkillLoadError {
    #[error(transparent)]
    Folder(#[from] harnesses::folder_import::FolderImportError),
    #[error("the skill's files are invalid: SKILL.md is missing or isn't text")]
    NoEntrypoint,
    #[error("the skill's files are invalid: {0}")]
    Invalid(#[from] domain::errors::ValidationError),
    #[error("the skill's files are invalid: {0}")]
    Bundle(#[from] engine::canonical_bundle::CanonicalBundleError),
    #[error("the tests can't be read: {0}")]
    Suite(#[from] SuiteReadError),
}

/// The skill's arm and suite from its verified files.
///
/// # Errors
///
/// Returns an error when the files don't make a valid Resource and bundle, or the suite can't
/// be read.
pub(crate) fn from_files(
    identity: SkillIdentity,
    files: Vec<(ResourceFile, Vec<u8>)>,
) -> Result<SkillUnderEval, SkillLoadError> {
    let (arm, suite) = arm_and_suite(identity, files)?;
    Ok(SkillUnderEval { arm, suite: suite? })
}

/// The skill's arm from its verified files, and its suite read on its own: a skill whose
/// `evals/` can't be read is still a skill.
///
/// # Errors
///
/// Returns an error when the files don't make a valid Resource and bundle.
fn arm_and_suite(
    identity: SkillIdentity,
    files: Vec<(ResourceFile, Vec<u8>)>,
) -> Result<(ArmInput, Result<Option<EvalSuite>, SuiteReadError>), SkillLoadError> {
    let suite = {
        let suite_files: Vec<SuiteFile<'_>> = files
            .iter()
            .map(|(file, content)| SuiteFile {
                relative_path: &file.relative_path,
                content,
            })
            .collect();
        read_suite(&suite_files)
    };
    let entrypoint_content = files
        .iter()
        .find(|(file, _)| file.relative_path == identity.entrypoint_path)
        .and_then(|(_, content)| std::str::from_utf8(content).ok().map(str::to_owned))
        .ok_or(SkillLoadError::NoEntrypoint)?;
    let resource = Resource::try_from_fields(ResourceFields {
        id: identity.resource_id,
        slug: slugify(&identity.name),
        name: identity.name,
        description: identity.description,
        kind: ResourceKind::Skill,
        invocation_policy: identity.invocation_policy,
        instruction: None,
        version: EVAL_RESOURCE_VERSION.to_owned(),
        author: EVAL_RESOURCE_AUTHOR.to_owned(),
        tags: Vec::new(),
        created_at: EVAL_RESOURCE_TIMESTAMP.to_owned(),
        updated_at: EVAL_RESOURCE_TIMESTAMP.to_owned(),
        origin: ResourceOrigin::Created,
        format: identity.format,
        entrypoint_path: identity.entrypoint_path,
        entrypoint_content,
        bundle_digest: identity.bundle_digest,
        files: files.iter().map(|(file, _)| file.clone()).collect(),
        sources: Vec::new(),
    })?;
    let bundle = CanonicalBundle::from_verified_files(
        files
            .into_iter()
            .map(|(file, content)| CanonicalBundleFile {
                relative_path: file.relative_path,
                content,
                executable: file.executable,
                media_type: file.media_type,
            })
            .collect(),
    )?;
    Ok((
        ArmInput::Revision {
            revision_id: identity.revision_id,
            resource: Box::new(resource),
            bundle,
        },
        suite,
    ))
}

/// The skill folder at `path`, read with the same checks as a folder import.
///
/// Its revision id is derived from its bundle digest, so the same files give the same id.
///
/// # Errors
///
/// Returns an error when the folder can't be read as a skill or its suite can't be read.
pub fn from_folder(path: &Path) -> Result<SkillUnderEval, SkillLoadError> {
    let folder = harnesses::folder_import::read_folder(path)?;
    let resource_id = ResourceId::try_new(format!("folder-{}", slugify(&folder.name).as_str()))?;
    let revision_id = revision_id_of(folder.digest.as_str())?;
    from_folder_bundle(folder, resource_id, revision_id)
}

/// A revision id derived from `digest`, for files with no Revision of their own.
fn revision_id_of(digest: &str) -> Result<RevisionId, domain::errors::ValidationError> {
    RevisionId::try_new(format!("sha256:{}", sha256_hex(digest)))
}

/// The skill in `folder`, read as a folder import, under the given ids.
fn from_folder_bundle(
    folder: harnesses::folder_import::FolderBundle,
    resource_id: ResourceId,
    revision_id: RevisionId,
) -> Result<SkillUnderEval, SkillLoadError> {
    let identity = SkillIdentity {
        resource_id,
        revision_id,
        name: folder.name,
        description: folder.description,
        invocation_policy: folder.invocation_policy,
        format: folder.format,
        entrypoint_path: folder.entrypoint_path,
        bundle_digest: folder.digest,
    };
    let files = folder
        .files
        .into_iter()
        .map(|file| (file.manifest, file.content))
        .collect();
    from_files(identity, files)
}

/// The Quality checks, Security level and idle cost of a Revision arm; `None` for no skill.
///
/// The `evals/` folder is left out: it is never delivered, so it neither adds risk nor counts
/// as the skill's files.
#[must_use]
pub fn revision_facts(arm: &ArmInput) -> Option<engine::eval_scoring::RevisionFacts> {
    let ArmInput::Revision {
        resource, bundle, ..
    } = arm
    else {
        return None;
    };
    let delivered: Vec<&engine::canonical_bundle::CanonicalBundleFile> = bundle
        .files()
        .iter()
        .filter(|file| !domain::eval_suite::is_eval_path(&file.relative_path))
        .collect();
    let flag_files: Vec<harnesses::trust_flags::FlagFile<'_>> = delivered
        .iter()
        .map(|file| harnesses::trust_flags::FlagFile {
            path: &file.relative_path,
            content: &file.content,
            executable: file.executable,
        })
        .collect();
    let flags = harnesses::trust_flags::trust_flags(
        &harnesses::trust_flags::FlagSubject {
            kind: resource.kind,
            entrypoint_path: &resource.entrypoint_path,
            name: &resource.name,
            description: &resource.description,
            library_names: &[],
        },
        &flag_files,
    );
    let kinds: Vec<domain::trust::TrustFlagKind> = flags.iter().map(|flag| flag.kind).collect();
    // Counted as Usage counts it: the delivered `SKILL.md`'s `name` and `description` values.
    let rendered = harnesses::catalog::skill_document(resource);
    let listing = harnesses::discovery::candidate_metadata::rendered_listing_text(
        &resource.entrypoint_path,
        &rendered,
    );
    let idle_tokens = engine::insights::token_footprint::estimate_listing_footprint(
        resource.kind,
        &rendered,
        listing.as_deref(),
    )
    .map(|footprint| footprint.listing_tokens);
    let paths: Vec<&str> = delivered
        .iter()
        .map(|file| file.relative_path.as_str())
        .collect();
    let quality = engine::eval_scoring::quality_checks(&engine::eval_scoring::SkillFacts {
        slug: resource.slug.as_str(),
        description: &resource.description,
        entrypoint: &resource.entrypoint_content,
        files: &paths,
        long_description: kinds.contains(&domain::trust::TrustFlagKind::LongDescription),
        idle_tokens,
    });
    Some(engine::eval_scoring::RevisionFacts {
        quality,
        security: engine::eval_scoring::SecurityLevel::of_flags(kinds),
        idle_tokens,
    })
}

/// A Library Revision as a skill under eval.
///
/// # Errors
///
/// Returns an error when the Revision's files don't make a valid skill or its suite can't be
/// read.
pub fn from_revision(
    revision: engine::eval_records::EvalRevision,
) -> Result<SkillUnderEval, SkillLoadError> {
    let (identity, files) = revision_identity(revision);
    from_files(identity, files)
}

/// A Library Revision's arm, and its suite or why that can't be read.
///
/// # Errors
///
/// Returns an error when the Revision's files don't make a valid skill.
pub fn revision_arm_and_suite(
    revision: engine::eval_records::EvalRevision,
) -> Result<(ArmInput, Result<Option<EvalSuite>, SuiteReadError>), SkillLoadError> {
    let (identity, files) = revision_identity(revision);
    arm_and_suite(identity, files)
}

fn revision_identity(
    revision: engine::eval_records::EvalRevision,
) -> (SkillIdentity, Vec<(ResourceFile, Vec<u8>)>) {
    let (revision_id, content) = revision.revision.into_parts();
    (
        SkillIdentity {
            resource_id: content.resource_id,
            revision_id,
            name: content.name,
            description: content.description,
            invocation_policy: content.invocation_policy,
            format: RepresentationFormat::AgentSkill,
            entrypoint_path: content.entrypoint_path,
            bundle_digest: content.bundle_digest,
        },
        revision.files,
    )
}

/// A followed skill's waiting update, read with the same checks as an install, under a revision
/// id derived from its bundle digest: it has no Revision until it applies.
///
/// # Errors
///
/// Returns an error when the files don't make a valid skill or its suite can't be read.
pub fn from_upstream(
    resource_id: &ResourceId,
    folder_name: &str,
    baseline_digest: &str,
    files: &[domain::upstream::UpstreamFile],
) -> Result<SkillUnderEval, SkillLoadError> {
    let folder = harnesses::folder_import::read_upstream(ResourceKind::Skill, folder_name, files)?;
    from_folder_bundle(
        folder,
        resource_id.clone(),
        revision_id_of(baseline_digest)?,
    )
}
