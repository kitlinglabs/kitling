//! Generated fixtures: create, validate, and mutate a disposable root from a manifest.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use domain::digest::{finalize_hex, sha256_hex};
use gpui_verify_xtask::{write_json_atomic, write_json_replacing};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    FixtureCommand, SCHEMA_VERSION,
    artifact::{FixtureInfo, is_safe_relative_path},
};
use crate::commands::{EXIT_INVALID_ARTIFACT, EXIT_USAGE, failure};

const MAX_MANIFEST_RESOURCES: usize = 10_000;
const MAX_MANIFEST_FILES: usize = 100_000;
const MAX_MANIFEST_FILE_BYTES: u64 = 10 * 1024 * 1024;
const FIXTURE_SUMMARY_FILE: &str = ".kitling-performance-fixture.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FixtureManifest {
    pub schema_version: u32,
    pub name: String,
    pub seed: u64,
    pub resources: usize,
    pub files_per_resource: usize,
    pub path_depth: usize,
    pub fanout: usize,
    pub file_size_bytes: u64,
    pub ignored_extensions: Vec<String>,
    pub symlink_policy: String,
}

#[cfg(test)]
impl Default for FixtureManifest {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            name: "small".to_owned(),
            seed: 7,
            resources: 10,
            files_per_resource: 10,
            path_depth: 1,
            fanout: 10,
            file_size_bytes: 256,
            ignored_extensions: vec!["tmp".to_owned()],
            symlink_policy: "reject".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FixtureLimits {
    pub files: usize,
    pub bytes: u64,
    pub total_bytes: u64,
}

impl Default for FixtureLimits {
    fn default() -> Self {
        Self {
            files: MAX_MANIFEST_FILES,
            bytes: MAX_MANIFEST_FILE_BYTES,
            total_bytes: u64::MAX,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct FixtureSummary {
    schema_version: u32,
    manifest: FixtureManifest,
    manifest_file: String,
    manifest_digest: String,
    fixture_digest: String,
    file_count: usize,
    total_bytes: u64,
    resource_count: usize,
}

pub(super) fn run_fixture(command: FixtureCommand) -> Result<()> {
    match command {
        FixtureCommand::Create { manifest, output } => create_fixture(&manifest, &output),
        FixtureCommand::Validate { manifest, root } => {
            let validation = validate_fixture(&manifest, &root)?;
            println!("{}", serde_json::to_string_pretty(&validation)?);
            Ok(())
        }
        FixtureCommand::Mutate {
            manifest,
            root,
            path,
            mutation_id,
        } => mutate_fixture(&manifest, &root, &path, &mutation_id),
    }
}

fn mutate_fixture(
    manifest_path: &Path,
    root: &Path,
    relative_path: &Path,
    mutation_id: &str,
) -> Result<()> {
    let manifest = load_manifest(manifest_path)?;
    validate_manifest(&manifest)?;
    let before = validate_fixture_with_manifest(&manifest, root)?;
    let relative = relative_path
        .to_str()
        .ok_or_else(|| failure(EXIT_USAGE, "mutation path must be valid UTF-8"))?;
    if !is_safe_relative_path(relative) || relative == FIXTURE_SUMMARY_FILE {
        return Err(failure(
            EXIT_USAGE,
            "mutation path must stay inside the fixture",
        ));
    }
    let target = root.join(relative_path);
    let metadata = fs::symlink_metadata(&target)
        .map_err(|_| failure(EXIT_USAGE, "mutation path is not a fixture file"))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(failure(
            EXIT_USAGE,
            "mutation path is not a regular fixture file",
        ));
    }
    let mut bytes =
        fs::read(&target).map_err(|_| failure(EXIT_USAGE, "could not read fixture file"))?;
    let changed_bytes = apply_mutation(&mut bytes, relative, mutation_id);
    if changed_bytes == 0 {
        return Err(failure(
            EXIT_USAGE,
            "mutation requires a non-empty fixture file",
        ));
    }
    fs::write(&target, bytes)
        .map_err(|_| failure(EXIT_INVALID_ARTIFACT, "could not write fixture mutation"))?;
    let after = validate_fixture_with_manifest(&manifest, root)?;
    if after.fixture_digest == before.fixture_digest {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "fixture mutation did not change the fixture digest",
        ));
    }
    let summary_path = root.join(FIXTURE_SUMMARY_FILE);
    let mut summary: FixtureSummary = serde_json::from_slice(
        &fs::read(&summary_path)
            .map_err(|_| failure(EXIT_INVALID_ARTIFACT, "fixture summary is missing"))?,
    )
    .map_err(|_| failure(EXIT_INVALID_ARTIFACT, "fixture summary is invalid"))?;
    summary.fixture_digest.clone_from(&after.fixture_digest);
    summary.file_count = after.file_count;
    summary.total_bytes = after.total_bytes;
    summary.resource_count = after.resource_count;
    write_json_replacing(&summary_path, &summary)?;
    println!(
        "{}",
        serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "status": "mutated",
            "mutation_id": mutation_id,
            "changed_bytes": changed_bytes,
            "fixture_digest": after.fixture_digest,
        })
    );
    Ok(())
}

fn apply_mutation(bytes: &mut [u8], relative_path: &str, mutation_id: &str) -> usize {
    let mut digest = Sha256::new();
    digest.update(b"kitling-performance-mutation-v1");
    digest.update(relative_path.as_bytes());
    digest.update([0]);
    digest.update(mutation_id.as_bytes());
    let seed = digest.finalize();
    let mut changed = 0;
    for (index, byte) in bytes.iter_mut().take(32).enumerate() {
        let original = *byte;
        *byte = seed[index];
        changed += usize::from(*byte != original);
    }
    if changed == 0
        && let Some(byte) = bytes.first_mut()
    {
        *byte ^= 1;
        changed = 1;
    }
    changed
}

fn fixture_resource_root(manifest: &FixtureManifest, resource: usize) -> PathBuf {
    let fanout_group = resource / manifest.fanout;
    let mut resource_root = PathBuf::from(".cursor")
        .join("skills")
        .join(format!("fanout-{fanout_group:04}"));
    for depth in 0..manifest.path_depth.saturating_sub(1) {
        resource_root = resource_root.join(format!("group-{depth:03}"));
    }
    resource_root.join(format!("performance-fixture-{resource:04}"))
}

fn support_file_name(manifest: &FixtureManifest, file: usize) -> String {
    let extension = if manifest.ignored_extensions.is_empty() {
        "md"
    } else {
        manifest.ignored_extensions[(file - 1) % manifest.ignored_extensions.len()].as_str()
    };
    format!("support-{file:04}.{extension}")
}

fn expected_fixture_paths(manifest: &FixtureManifest) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    let files_per_resource = manifest.files_per_resource.max(1);
    for resource in 0..manifest.resources {
        let resource_root = fixture_resource_root(manifest, resource);
        paths.insert(
            resource_root
                .join("SKILL.md")
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
        );
        for file in 1..files_per_resource {
            paths.insert(
                resource_root
                    .join(support_file_name(manifest, file))
                    .to_string_lossy()
                    .replace(std::path::MAIN_SEPARATOR, "/"),
            );
        }
    }
    paths
}

fn create_fixture(manifest_path: &Path, output: &Path) -> Result<()> {
    let manifest = load_manifest(manifest_path)?;
    validate_manifest(&manifest)?;
    reject_symlink_root(output, "fixture output")?;
    match fs::symlink_metadata(output) {
        Ok(metadata) if !metadata.is_dir() => {
            return Err(failure(EXIT_USAGE, "fixture output must be a directory"));
        }
        Ok(_) if fs::read_dir(output)?.next().is_some() => {
            return Err(failure(
                EXIT_USAGE,
                "fixture output must be a new or empty directory",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    fs::create_dir_all(output).context("could not create fixture output")?;
    reject_live_library_root(output)?;

    let content = |resource: usize, file: usize| {
        let header = if file == 0 {
            format!(
                "---\nname: performance-fixture-{resource:04}\ndescription: deterministic performance fixture\n---\n\n"
            )
        } else {
            format!("# support {file} for performance fixture {resource}\n")
        };
        deterministic_bytes(
            &header,
            manifest.file_size_bytes,
            manifest.seed,
            resource,
            file,
        )
    };
    let files_per_resource = manifest.files_per_resource.max(1);
    for resource in 0..manifest.resources {
        let resource_root = output.join(fixture_resource_root(&manifest, resource));
        fs::create_dir_all(&resource_root)?;
        for file in 0..files_per_resource {
            let file_name = if file == 0 {
                "SKILL.md".to_owned()
            } else {
                support_file_name(&manifest, file)
            };
            fs::write(resource_root.join(file_name), content(resource, file))?;
        }
    }

    let validation = validate_fixture_with_manifest(&manifest, output)?;
    let summary = FixtureSummary {
        schema_version: SCHEMA_VERSION,
        manifest: manifest.clone(),
        manifest_file: manifest_path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| is_safe_relative_path(name))
            .map_or_else(|| "manifest.json".to_owned(), ToOwned::to_owned),
        manifest_digest: sha256_hex(&serde_json::to_vec(&manifest)?),
        fixture_digest: validation.fixture_digest.clone(),
        file_count: validation.file_count,
        total_bytes: validation.total_bytes,
        resource_count: validation.resource_count,
    };
    write_json_atomic(&output.join(FIXTURE_SUMMARY_FILE), &summary)?;
    println!("{}", serde_json::to_string_pretty(&validation)?);
    Ok(())
}

pub(super) fn load_manifest(path: &Path) -> Result<FixtureManifest> {
    let bytes = fs::read(path).context("could not read manifest")?;
    serde_json::from_slice(&bytes).context("could not parse JSON manifest")
}

pub(super) fn validate_manifest(manifest: &FixtureManifest) -> Result<()> {
    if manifest.schema_version != SCHEMA_VERSION {
        return Err(failure(
            EXIT_USAGE,
            format!(
                "unsupported fixture manifest schema {}",
                manifest.schema_version
            ),
        ));
    }
    if manifest.name.is_empty()
        || manifest.name.len() > 64
        || !manifest.name.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        || manifest.resources == 0
        || manifest.resources > MAX_MANIFEST_RESOURCES
        || manifest.files_per_resource == 0
        || manifest.files_per_resource > MAX_MANIFEST_FILES
        || manifest.path_depth == 0
        || manifest.fanout == 0
        || manifest.file_size_bytes == 0
        || manifest.file_size_bytes > MAX_MANIFEST_FILE_BYTES
        || manifest.ignored_extensions.iter().any(|extension| {
            extension.is_empty()
                || extension.len() > 32
                || !extension.chars().all(|character| {
                    character.is_ascii_alphanumeric() || matches!(character, '-' | '_')
                })
        })
    {
        return Err(failure(
            EXIT_USAGE,
            "fixture manifest dimensions are outside supported bounds",
        ));
    }
    let total_files = manifest
        .resources
        .checked_mul(manifest.files_per_resource)
        .ok_or_else(|| failure(EXIT_USAGE, "fixture file count overflows"))?;
    if total_files > MAX_MANIFEST_FILES {
        return Err(failure(
            EXIT_USAGE,
            "fixture file count exceeds supported maximum",
        ));
    }
    if manifest.symlink_policy != "reject" {
        return Err(failure(
            EXIT_USAGE,
            "only symlink_policy=reject is supported",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct FixtureValidation {
    schema_version: u32,
    manifest_name: String,
    fixture_digest: String,
    file_count: usize,
    total_bytes: u64,
    pub(super) resource_count: usize,
    status: String,
}

fn validate_fixture(manifest_path: &Path, root: &Path) -> Result<FixtureValidation> {
    let manifest = load_manifest(manifest_path)?;
    validate_manifest(&manifest)?;
    validate_fixture_with_manifest(&manifest, root)
}

fn validate_fixture_with_manifest(
    manifest: &FixtureManifest,
    root: &Path,
) -> Result<FixtureValidation> {
    reject_symlink_root(root, "fixture root")?;
    if !root.is_dir() {
        return Err(failure(EXIT_USAGE, "fixture root is not a directory"));
    }
    reject_live_library_root(root)?;
    let mut files = Vec::new();
    collect_fixture_files(root, root, &mut files)?;
    let expected_files = manifest
        .resources
        .checked_mul(manifest.files_per_resource)
        .ok_or_else(|| failure(EXIT_USAGE, "fixture file count overflows"))?;
    let total_bytes = files.iter().try_fold(0_u64, |total, (_, _, size)| {
        total
            .checked_add(*size)
            .ok_or_else(|| failure(EXIT_USAGE, "fixture byte count overflows"))
    })?;
    let resource_count = files
        .iter()
        .filter(|(relative, _, _)| {
            relative.ends_with("/SKILL.md") || relative == ".cursor/skills/SKILL.md"
        })
        .count();
    if files.len() != expected_files || resource_count != manifest.resources {
        return Err(failure(
            EXIT_USAGE,
            format!(
                "fixture dimensions mismatch: expected {expected_files} files and {} resources, found {} files and {resource_count} resources",
                manifest.resources,
                files.len()
            ),
        ));
    }
    let actual_paths = files
        .iter()
        .map(|(relative, _, _)| relative.clone())
        .collect::<BTreeSet<_>>();
    if actual_paths != expected_fixture_paths(manifest) {
        return Err(failure(
            EXIT_USAGE,
            "fixture paths do not match manifest dimensions",
        ));
    }
    if files
        .iter()
        .any(|(_, _, size)| *size != manifest.file_size_bytes)
    {
        return Err(failure(
            EXIT_USAGE,
            "fixture file sizes do not match manifest",
        ));
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut digest = Sha256::new();
    digest.update(serde_json::to_vec(manifest)?);
    for (relative, path, _) in &files {
        digest.update(relative.as_bytes());
        digest.update([0]);
        digest.update(fs::read(path)?);
        digest.update([0]);
    }
    Ok(FixtureValidation {
        schema_version: SCHEMA_VERSION,
        manifest_name: manifest.name.clone(),
        fixture_digest: finalize_hex(digest),
        file_count: files.len(),
        total_bytes,
        resource_count,
        status: "valid".to_owned(),
    })
}

fn collect_fixture_files(
    root: &Path,
    current: &Path,
    files: &mut Vec<(String, PathBuf, u64)>,
) -> Result<()> {
    for entry in fs::read_dir(current).context("could not read fixture directory")? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            return Err(failure(
                EXIT_USAGE,
                "fixture contains a symlink; symlink policy is reject",
            ));
        }
        if metadata.is_dir() {
            collect_fixture_files(root, &path, files)?;
        } else if metadata.is_file() {
            if current == root
                && path
                    .file_name()
                    .is_some_and(|name| name == FIXTURE_SUMMARY_FILE)
            {
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|_| failure(EXIT_INVALID_ARTIFACT, "fixture path escaped its root"))?
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/");
            files.push((relative, path, metadata.len()));
        } else {
            return Err(failure(EXIT_USAGE, "fixture contains a special file"));
        }
    }
    Ok(())
}

fn reject_live_library_root(root: &Path) -> Result<()> {
    if root.join("workspace.db").is_file() || root.join(".kitling-library.lock").exists() {
        return Err(failure(
            EXIT_USAGE,
            "refusing a live Kitling Library root; use a disposable fixture",
        ));
    }
    Ok(())
}

pub(super) fn reject_symlink_root(path: &Path, label: &str) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(failure(
            EXIT_USAGE,
            format!("{label} must not be a symlink"),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn deterministic_bytes(
    header: &str,
    size: u64,
    seed: u64,
    resource: usize,
    file: usize,
) -> Vec<u8> {
    let target = usize::try_from(size).unwrap_or(usize::MAX);
    let mut bytes = Vec::with_capacity(target);
    bytes.extend_from_slice(header.as_bytes());
    let mut state = seed
        .wrapping_add(u64::try_from(resource).unwrap_or(u64::MAX))
        .wrapping_mul(1_000_003)
        .wrapping_add(u64::try_from(file).unwrap_or(u64::MAX));
    while bytes.len() < target {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        bytes.push(b'a'.saturating_add(u8::try_from(state % 26).unwrap_or(0)));
    }
    bytes.truncate(target);
    bytes
}

pub(super) fn validate_fixture_from_summary(root: &Path) -> Result<FixtureValidation> {
    reject_live_library_root(root)?;
    let summary_path = root.join(FIXTURE_SUMMARY_FILE);
    let summary: FixtureSummary =
        serde_json::from_slice(&fs::read(&summary_path).with_context(|| {
            format!("fixture is missing {FIXTURE_SUMMARY_FILE}; create it with perf fixture create")
        })?)
        .context("fixture summary is invalid")?;
    if !is_safe_relative_path(&summary.manifest_file) {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "fixture summary contains an unsafe manifest name",
        ));
    }
    validate_manifest(&summary.manifest)?;
    let validation = validate_fixture_with_manifest(&summary.manifest, root)?;
    if validation.fixture_digest != summary.fixture_digest {
        return Err(failure(
            EXIT_INVALID_ARTIFACT,
            "fixture digest does not match immutable summary",
        ));
    }
    Ok(validation)
}

pub(super) fn fixture_info(
    validation: &FixtureValidation,
    cache_state: &str,
    root: &Path,
) -> Result<FixtureInfo> {
    let summary: FixtureSummary =
        serde_json::from_slice(&fs::read(root.join(FIXTURE_SUMMARY_FILE))?)?;
    let mut dimensions = BTreeMap::new();
    dimensions.insert(
        "resources".to_owned(),
        summary.manifest.resources.to_string(),
    );
    dimensions.insert("files".to_owned(), validation.file_count.to_string());
    dimensions.insert("total_bytes".to_owned(), validation.total_bytes.to_string());
    dimensions.insert(
        "path_depth".to_owned(),
        summary.manifest.path_depth.to_string(),
    );
    dimensions.insert("fanout".to_owned(), summary.manifest.fanout.to_string());
    Ok(FixtureInfo {
        manifest_name: summary.manifest.name,
        manifest_file: summary.manifest_file,
        manifest_digest: summary.manifest_digest,
        fixture_digest: validation.fixture_digest.clone(),
        dimensions,
        cache_state: cache_state.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_creation_uses_declared_fanout_and_extensions() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let manifest = FixtureManifest {
            name: "shape-test".to_owned(),
            resources: 5,
            files_per_resource: 4,
            path_depth: 2,
            fanout: 2,
            file_size_bytes: 256,
            ignored_extensions: vec!["tmp".to_owned(), "bak".to_owned()],
            ..FixtureManifest::default()
        };
        let manifest_path = temporary.path().join("manifest.json");
        fs::write(&manifest_path, serde_json::to_vec(&manifest)?)?;
        let fixture = temporary.path().join("fixture");

        create_fixture(&manifest_path, &fixture)?;

        let skills = fixture.join(".cursor/skills");
        let first_fanout = skills.join("fanout-0000/group-000");
        assert_eq!(fs::read_dir(&first_fanout)?.count(), 2);
        assert!(
            skills
                .join("fanout-0001/group-000/performance-fixture-0002/SKILL.md")
                .is_file()
        );
        assert!(
            skills
                .join("fanout-0002/group-000/performance-fixture-0004/support-0001.tmp")
                .is_file()
        );
        assert!(
            skills
                .join("fanout-0002/group-000/performance-fixture-0004/support-0002.bak")
                .is_file()
        );
        assert_eq!(
            validate_fixture(&manifest_path, &fixture)?.resource_count,
            manifest.resources
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn fixture_creation_rejects_a_symlinked_output_root() -> Result<()> {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir()?;
        let manifest_path = temporary.path().join("manifest.json");
        fs::write(
            &manifest_path,
            serde_json::to_vec(&FixtureManifest::default())?,
        )?;
        let target = temporary.path().join("target");
        fs::create_dir(&target)?;
        let output = temporary.path().join("output-link");
        symlink(&target, &output)?;

        assert_eq!(
            create_fixture(&manifest_path, &output)
                .err()
                .map(|error| error.to_string())
                .as_deref(),
            Some("fixture output must not be a symlink")
        );
        assert!(fs::read_dir(target)?.next().is_none());
        Ok(())
    }

    #[test]
    fn validation_rejects_a_library_root() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        fs::write(temporary.path().join("workspace.db"), b"not a fixture")?;
        assert_eq!(
            reject_live_library_root(temporary.path())
                .err()
                .map(|error| error.to_string())
                .as_deref(),
            Some("refusing a live Kitling Library root; use a disposable fixture")
        );
        Ok(())
    }

    #[test]
    fn mutation_changes_bytes_without_changing_fixture_shape() {
        let mut bytes = vec![b'a'; 64];
        let original = bytes.clone();
        let changed = apply_mutation(&mut bytes, ".cursor/skills/example/SKILL.md", "edit-1");
        assert!(changed > 0);
        assert_eq!(bytes.len(), original.len());
        assert_ne!(bytes, original);
        assert!(apply_mutation(&mut bytes, ".cursor/skills/example/SKILL.md", "edit-1") > 0);
    }
}
