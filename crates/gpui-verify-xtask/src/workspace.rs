//! The workspace as `cargo metadata --format-version 1 --no-deps` describes it: its members,
//! the workspace dependencies between them, and the build directory intermediates go to.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::Stdio,
};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::cargo_command;
use crate::scope::Package;

/// The workspace members and where they build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub packages: Vec<Package>,
    /// Cargo's `build-dir` for this workspace (intermediates); the target directory when cargo
    /// reports none.
    pub build_dir: PathBuf,
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<MetadataPackage>,
    workspace_members: Vec<String>,
    workspace_root: PathBuf,
    target_directory: PathBuf,
    #[serde(default)]
    build_directory: Option<PathBuf>,
}

#[derive(Deserialize)]
struct MetadataPackage {
    id: String,
    name: String,
    manifest_path: PathBuf,
    dependencies: Vec<MetadataDependency>,
}

#[derive(Deserialize)]
struct MetadataDependency {
    name: String,
    #[serde(default)]
    path: Option<PathBuf>,
}

/// Reads the workspace of `root`.
///
/// # Errors
///
/// Fails when cargo cannot run or prints metadata this does not understand.
pub fn read(root: &Path) -> Result<Workspace> {
    let output = cargo_command()
        .args(["metadata", "--format-version", "1", "--no-deps", "--locked"])
        .current_dir(root)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .context("could not run cargo metadata")?;
    anyhow::ensure!(
        output.status.success(),
        "cargo metadata failed with {}",
        output.status
    );
    parse(&output.stdout)
}

/// Parses `cargo metadata --no-deps` output: members with their directories relative to the
/// workspace root, and only the path dependencies that name another member.
///
/// # Errors
///
/// Fails on malformed metadata.
pub fn parse(bytes: &[u8]) -> Result<Workspace> {
    let metadata: Metadata =
        serde_json::from_slice(bytes).context("could not read cargo metadata")?;
    let members: BTreeSet<&str> = metadata
        .workspace_members
        .iter()
        .map(String::as_str)
        .collect();
    let packages: Vec<&MetadataPackage> = metadata
        .packages
        .iter()
        .filter(|package| members.contains(package.id.as_str()))
        .collect();
    let names: BTreeSet<&str> = packages
        .iter()
        .map(|package| package.name.as_str())
        .collect();
    let packages = packages
        .into_iter()
        .map(|package| {
            let directory = package
                .manifest_path
                .parent()
                .and_then(|directory| directory.strip_prefix(&metadata.workspace_root).ok())
                .map(|directory| directory.to_string_lossy().into_owned())
                .unwrap_or_default();
            Package {
                name: package.name.clone(),
                dir: if directory.is_empty() {
                    directory
                } else {
                    format!("{directory}/")
                },
                dependencies: package
                    .dependencies
                    .iter()
                    .filter(|dependency| {
                        dependency.path.is_some() && names.contains(dependency.name.as_str())
                    })
                    .filter(|dependency| dependency.name != package.name)
                    .map(|dependency| dependency.name.clone())
                    .collect(),
            }
        })
        .collect();
    Ok(Workspace {
        packages,
        build_dir: metadata
            .build_directory
            .unwrap_or(metadata.target_directory),
    })
}

#[cfg(test)]
mod tests {
    use super::parse;
    use std::{collections::BTreeSet, path::PathBuf};

    #[test]
    fn reads_members_and_their_workspace_dependencies() -> anyhow::Result<()> {
        let metadata = serde_json::json!({
            "packages": [
                {"id": "path+file:///w/crates/domain#0.1.0", "name": "domain",
                 "manifest_path": "/w/crates/domain/Cargo.toml", "dependencies": [
                    {"name": "serde", "path": null}]},
                {"id": "path+file:///w/apps/desktop#kitling@0.1.0", "name": "kitling",
                 "manifest_path": "/w/apps/desktop/Cargo.toml", "dependencies": [
                    {"name": "domain", "path": "/w/crates/domain"},
                    {"name": "domain", "path": "/w/crates/domain", "kind": "dev"},
                    {"name": "gpui", "path": "/w/patches/gpui"},
                    {"name": "anyhow"}]}
            ],
            "workspace_members": [
                "path+file:///w/crates/domain#0.1.0",
                "path+file:///w/apps/desktop#kitling@0.1.0"
            ],
            "workspace_root": "/w",
            "target_directory": "/w/target",
            "build_directory": "/home/.cargo/build/6a/2ead"
        });
        let workspace = parse(&serde_json::to_vec(&metadata)?)?;
        assert_eq!(
            workspace.build_dir,
            PathBuf::from("/home/.cargo/build/6a/2ead")
        );
        let summary: Vec<(&str, &str, Vec<&str>)> = workspace
            .packages
            .iter()
            .map(|package| {
                (
                    package.name.as_str(),
                    package.dir.as_str(),
                    package.dependencies.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("domain", "crates/domain/", vec![]),
                ("kitling", "apps/desktop/", vec!["domain"]),
            ]
        );
        assert_eq!(
            workspace.packages[1].dependencies,
            BTreeSet::from(["domain".to_owned()])
        );

        let mut older = metadata;
        older
            .as_object_mut()
            .map(|object| object.remove("build_directory"));
        assert_eq!(
            parse(&serde_json::to_vec(&older)?)?.build_dir,
            PathBuf::from("/w/target"),
            "cargo without build-dir support builds in the target directory"
        );
        Ok(())
    }
}
