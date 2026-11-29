//! `cargo xtask fixtures`: builds local library fixtures from checked-in text sources.
//!
//! The desktop Library fixture (`apps/desktop/tests/fixtures/library`) is generated, never
//! edited or committed: `apps/desktop/tests/fixtures/library-source/fixture.json` lists the
//! Resources and points at their Markdown content, and this command authors them through the same
//! storage code path the app uses, validates the result, and replaces the local library.
//!
//! Resource ids and timestamps are deterministic so regenerated content only differs in the
//! per-library device and library identities and in `SQLite` page layout.

use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use domain::{
    inputs::CreateResourceInput,
    resource::{InvocationPolicy, ResourceKind},
};
use serde::Deserialize;
use storage::{
    authoring::{Clock, IdGenerator, ResourceAuthoring},
    library_store::LibraryStore,
};

use crate::support::fs::{copy_file, copy_tree, repo_root};

/// Library directory relative to the repository root.
pub const LIBRARY_FIXTURE: &str = "apps/desktop/tests/fixtures/library";
/// Text sources relative to the repository root.
pub const LIBRARY_FIXTURE_SOURCE: &str = "apps/desktop/tests/fixtures/library-source";

/// Fixed authoring time recorded on every fixture Resource.
const FIXTURE_TIMESTAMP: &str = "2026-01-01T00:00:00.000Z";

pub fn run() -> Result<()> {
    let root = repo_root()?;
    let resources = regenerate_library(
        &root.join(LIBRARY_FIXTURE_SOURCE),
        &root.join(LIBRARY_FIXTURE),
    )?;
    println!("regenerated {LIBRARY_FIXTURE} with {resources} resources");
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureManifest {
    /// Required for authors reading the manifest; regeneration never uses it.
    #[serde(rename = "description")]
    _description: String,
    resources: Vec<FixtureResource>,
    /// Recorded eval runs, so the Evals page has rows to show (docs/evals-plan.md).
    #[serde(default, rename = "evalRuns")]
    eval_runs: Vec<storage::library_store::evals::FixtureEvalRun>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureResource {
    kind: ResourceKind,
    name: String,
    description: String,
    tags: Vec<String>,
    /// Markdown content path relative to the source directory.
    content: PathBuf,
    /// Folder (relative to the source directory) holding the skill's `evals/` files, saved as
    /// its second version the way Save in the eval sheet does.
    #[serde(default)]
    evals: Option<PathBuf>,
}

/// Deterministic, UUID-shaped identifiers in authoring order.
#[derive(Default)]
struct SequentialIds(Cell<u64>);

impl IdGenerator for SequentialIds {
    fn next_id(&self) -> String {
        let next = self.0.get().saturating_add(1);
        self.0.set(next);
        format!("00000000-0000-4000-8000-{next:012x}")
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> String {
        FIXTURE_TIMESTAMP.to_owned()
    }
}

/// Authors the fixture from `source` and atomically replaces `output`.
///
/// Returns the number of Resources written.
///
/// # Errors
///
/// Returns an error when a source is missing or invalid, authoring fails, the generated library
/// fails full schema validation, or `output` cannot be replaced.
pub fn regenerate_library(source: &Path, output: &Path) -> Result<usize> {
    let parent = output
        .parent()
        .context("fixture output has no parent directory")?;
    let staging = tempfile::Builder::new()
        .prefix(".library-build-")
        .tempdir_in(parent)
        .with_context(|| format!("could not stage a library below {}", parent.display()))?;
    let count = build_library(source, staging.path())?;
    let published = staging.path().join("published");
    publish_library(staging.path(), &published)?;
    if output.exists() {
        fs::remove_dir_all(output)
            .with_context(|| format!("could not remove {}", output.display()))?;
    }
    fs::rename(&published, output)
        .with_context(|| format!("could not publish {}", output.display()))?;
    validate_library(output).context("published fixture failed schema validation")?;
    Ok(count)
}

/// Checks that the library at `library` opens with the current schema.
///
/// # Errors
///
/// Fails when the library cannot be opened or was written by another schema version.
pub fn validate_library(library: &Path) -> Result<()> {
    LibraryStore::open(library)?.validate_current_schema()?;
    Ok(())
}

/// Authors every manifest Resource into a new library at `library` and validates it.
fn build_library(source: &Path, library: &Path) -> Result<usize> {
    let manifest_path = source.join("fixture.json");
    let manifest: FixtureManifest = serde_json::from_slice(
        &fs::read(&manifest_path)
            .with_context(|| format!("could not read {}", manifest_path.display()))?,
    )
    .with_context(|| format!("invalid fixture manifest {}", manifest_path.display()))?;
    let authoring = ResourceAuthoring::new(SequentialIds::default(), FixedClock);
    for resource in &manifest.resources {
        let content_path = source.join(&resource.content);
        let content = fs::read_to_string(&content_path)
            .with_context(|| format!("could not read {}", content_path.display()))?;
        let created = authoring
            .create_resource(
                library,
                CreateResourceInput {
                    name: resource.name.clone(),
                    description: resource.description.clone(),
                    kind: resource.kind,
                    content,
                    tags: resource.tags.clone(),
                    invocation_policy: InvocationPolicy::default(),
                },
            )
            .with_context(|| format!("could not author fixture resource {}", resource.name))?;
        if let Some(evals) = &resource.evals {
            save_evals(&authoring, library, &created.id, &source.join(evals))
                .with_context(|| format!("could not save the eval of {}", resource.name))?;
        }
    }
    let mut store = LibraryStore::open(library)?;
    for (index, run) in manifest.eval_runs.iter().enumerate() {
        store
            .record_fixture_eval_run(index, run, &|revision| {
                runtime::evals::loaded_head(revision).ok()
            })
            .with_context(|| format!("could not record the eval run of {}", run.resource))?;
    }
    store
        .validate_current_schema()
        .context("generated fixture failed schema validation")?;
    Ok(manifest.resources.len())
}

/// Saves every file under `folder` as the skill's `evals/` folder, on top of its head.
fn save_evals(
    authoring: &ResourceAuthoring<SequentialIds, FixedClock>,
    library: &Path,
    resource_id: &str,
    folder: &Path,
) -> Result<()> {
    fn collect(folder: &Path, prefix: &str, files: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
        let mut entries = fs::read_dir(folder)
            .with_context(|| format!("could not read {}", folder.display()))?
            .collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = format!("{prefix}/{name}");
            if entry.file_type()?.is_dir() {
                collect(&entry.path(), &path, files)?;
            } else {
                files.push((path, fs::read(entry.path())?));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    collect(folder, domain::eval_suite::EVALS_FOLDER, &mut files)?;
    let resource_id = domain::identifiers::ResourceId::try_new(resource_id.to_owned())?;
    let head = LibraryStore::open(library)?
        .resource_head(&resource_id)?
        .context("a new Resource has a head")?
        .revision_id;
    authoring.save_eval_suite(
        library,
        &resource_id,
        &files,
        &head,
        domain::revision::RevisionOrigin::EditedInKitling,
    )?;
    Ok(())
}

/// Copies the durable library files, leaving out lock and admission files (dot files) and
/// `SQLite` sidecars, which only exist while a connection is open.
fn publish_library(library: &Path, published: &Path) -> Result<()> {
    fs::create_dir_all(published)
        .with_context(|| format!("could not create {}", published.display()))?;
    for entry in
        fs::read_dir(library).with_context(|| format!("could not read {}", library.display()))?
    {
        let entry = entry.with_context(|| format!("could not read {}", library.display()))?;
        let name = entry.file_name();
        let text = name.to_string_lossy();
        if name == "published"
            || text.starts_with('.')
            || text.ends_with("-wal")
            || text.ends_with("-shm")
        {
            continue;
        }
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            copy_tree(&path, &published.join(&name))?;
        } else {
            copy_file(&path, &published.join(&name))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checked_in_sources_build_a_valid_library() -> Result<()> {
        let root = repo_root()?;
        let output = tempfile::tempdir()?;
        let library = output.path().join("library");
        let count = regenerate_library(&root.join(LIBRARY_FIXTURE_SOURCE), &library)?;
        assert!(count > 0);
        let mut store = LibraryStore::open(&library)?;
        store.validate_current_schema()?;
        assert_eq!(
            store
                .read_model(&storage::library_store::AwaitedDelivery::Nothing)?
                .resource_count,
            count
        );
        Ok(())
    }
}
