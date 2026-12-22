//! Kitling's own plugin folder in a harness that loads plugins from a folder with no install
//! step, such as Claude Code's `--plugin-dir`.
//!
//! Only an eval trial writes one, inside its own trial home ([`write_trial_plugin`]): what the
//! person owns goes to the harness's own folders. An earlier Kitling delivered into such a folder
//! in the person's `config` root, so the rest of this module recognises and retires that one.

use std::path::{Path, PathBuf};

use domain::installation::{HarnessTarget, InstallationReceipt};
use domain::resource::Scope;

use crate::error::{HarnessError, Result};
use crate::filesystem::confinement::{
    ensure_parent_directories, read_record, replace_file_atomically,
};
use crate::fingerprint::TargetArtifactEntry;
use crate::inventory::HarnessEnvironment;
use crate::spec::registry::HarnessRegistry;
use crate::spec::{HarnessSpec, TrialPluginSpec};

const MAX_MANIFEST_BYTES: u64 = 16 * 1024;

/// Writes the plugin a trial of `spec`'s harness delivers in, below the trial home of
/// `environment`, and returns its folder. `None` when its trials need no plugin.
pub(crate) fn write_trial_plugin(
    environment: &HarnessEnvironment,
    spec: &HarnessSpec,
) -> Result<Option<PathBuf>> {
    let (Some(plugin), Some(config)) = (spec.trial_plugin(), spec.configuration_root(environment))
    else {
        return Ok(None);
    };
    let folder = config.join(&plugin.path);
    write_manifest(config, &folder.join(&plugin.manifest), plugin)?;
    Ok(Some(folder))
}

fn is_kitlings(folder: &Path, manifest: &str, name: &str) -> bool {
    std::fs::symlink_metadata(folder).is_ok_and(|metadata| metadata.is_dir())
        && read_record(&folder.join(manifest), MAX_MANIFEST_BYTES)
            .ok()
            .flatten()
            .is_some_and(|bytes| bytes == manifest_bytes(name))
}

fn is_kitling_folder(plugin: &TrialPluginSpec, folder: &Path) -> bool {
    folder
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| is_kitlings(folder, &plugin.manifest, name))
}

fn kitling_folder_holding<'a>(
    plugin: &TrialPluginSpec,
    root: &Path,
    path: &'a Path,
) -> Option<&'a Path> {
    path.ancestors()
        .skip(1)
        .take_while(|ancestor| *ancestor != root && ancestor.starts_with(root))
        .find(|ancestor| is_kitling_folder(plugin, ancestor))
}

/// Every harness with a Kitling plugin folder: its plugin, and its `config` root.
fn plugin_roots(
    environment: &HarnessEnvironment,
) -> impl Iterator<Item = (&'static TrialPluginSpec, &Path)> {
    HarnessRegistry::current()
        .specs()
        .filter_map(|spec| Some((spec.trial_plugin()?, spec.configuration_root(environment)?)))
}

/// Whether `path` lies in a plugin folder an earlier Kitling delivered into, under whatever name:
/// a copy Kitling wrote, never the person's.
///
/// A folder of theirs named `kitling` has no manifest
/// of Kitling's, so it is never one.
#[must_use]
pub fn is_in_kitling_folder(environment: &HarnessEnvironment, path: &Path) -> bool {
    plugin_roots(environment)
        .any(|(plugin, root)| kitling_folder_holding(plugin, root, path).is_some())
}

/// Whether `folder`, about to take an item of its own name, is a plugin folder an earlier Kitling
/// delivered into; then every entry in it must be `former` (that item's own copy there) or
/// Kitling's manifest.
///
/// # Errors
/// [`HarnessError::FormerFolderInTheWay`] while the folder still holds anything else.
pub(crate) fn replaces_former_folder(
    target: &HarnessTarget,
    folder: &Path,
    current: &[TargetArtifactEntry],
    former: Option<&InstallationReceipt>,
) -> Result<bool> {
    let Some(plugin) = crate::spec::spec(target.harness)
        .trial_plugin()
        .filter(|plugin| target.scope == Scope::User && is_kitling_folder(plugin, folder))
    else {
        return Ok(false);
    };
    let manifest = folder.join(&plugin.manifest);
    let only_its_own = current.iter().all(|entry| {
        Path::new(&entry.path) == manifest
            || former.is_some_and(|former| {
                former.files.iter().any(|file| {
                    (&file.absolute_path, &file.digest, file.executable)
                        == (&entry.path, &entry.digest, entry.executable)
                })
            })
    });
    if only_its_own {
        Ok(true)
    } else {
        Err(HarnessError::FormerFolderInTheWay(folder.to_path_buf()))
    }
}

/// Removes the plugin folder an earlier Kitling delivered into, once a copy has moved out of it
/// and it holds nothing but empty folders and Kitling's manifest.
///
/// `moved_from` is the copy that just moved; the folder is its nearest ancestor below the Target
/// root that is Kitling's under its own name. Only empty folders, that exact manifest, and
/// Finder's and Python's leftovers are removed, never through a link, so a copy the person changed (left in place by the verified
/// removal) keeps the folder. Best effort: a folder that cannot be removed waits for the next
/// move.
pub fn retire_former_folder(target: &HarnessTarget, moved_from: &Path) {
    let Some(plugin) = crate::spec::spec(target.harness).trial_plugin() else {
        return;
    };
    let Some(former) = kitling_folder_holding(plugin, Path::new(&target.root_path), moved_from)
    else {
        return;
    };
    remove_empty_folders(former);
    let manifest = former.join(&plugin.manifest);
    if folder_holds_only(former, &manifest) {
        crate::leftovers::clear(Path::new(&target.root_path), former);
        let _ = std::fs::remove_file(&manifest);
        for folder in manifest.ancestors().skip(1) {
            if !folder.starts_with(former) || std::fs::remove_dir(folder).is_err() {
                break;
            }
        }
    }
}

/// Removes every empty real folder below `folder`, deepest first; never follows a link.
fn remove_empty_folders(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let path = entry.path();
            remove_empty_folders(&path);
            let _ = std::fs::remove_dir(&path);
        }
    }
}

fn folder_holds_only(folder: &Path, file: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return false;
    };
    entries.flatten().all(|entry| {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => folder_holds_only(&path, file),
            Ok(kind) if kind.is_file() => {
                path == file || crate::leftovers::is_leftover(Path::new(&entry.file_name()))
            }
            _ => false,
        }
    })
}

fn write_manifest(config: &Path, manifest: &Path, plugin: &TrialPluginSpec) -> Result<()> {
    if !manifest.starts_with(config) {
        return Err(HarnessError::PathEscapesRoot {
            root: config.to_path_buf(),
            path: manifest.to_path_buf(),
        });
    }
    let bytes = manifest_bytes(&plugin.name);
    if read_record(manifest, MAX_MANIFEST_BYTES).ok().flatten() == Some(bytes.clone()) {
        return Ok(());
    }
    ensure_parent_directories(config, manifest)?;
    replace_file_atomically(config, manifest, &bytes, || true)?;
    Ok(())
}

fn manifest_bytes(name: &str) -> Vec<u8> {
    #[derive(serde::Serialize)]
    struct Manifest<'a> {
        name: &'a str,
        version: &'static str,
        description: &'static str,
    }
    let manifest = Manifest {
        name,
        version: "1.0.0",
        description: "Your Kitling library. Kitling writes this folder; edit its skills in Kitling.",
    };
    let mut bytes = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::TestResult;

    fn plugin() -> TrialPluginSpec {
        TrialPluginSpec {
            path: "skills/kitling".to_owned(),
            name: "kitling".to_owned(),
            manifest: ".claude-plugin/plugin.json".to_owned(),
        }
    }

    #[test]
    fn writes_the_manifest_once_and_leaves_an_unchanged_one_alone() -> TestResult {
        let home = tempfile::tempdir()?;
        let config = home.path().join(".claude");
        std::fs::create_dir(&config)?;
        let manifest = config.join("skills/kitling/.claude-plugin/plugin.json");

        write_manifest(&config, &manifest, &plugin())?;
        let written = std::fs::read(&manifest)?;
        let parsed: serde_json::Value = serde_json::from_slice(&written)?;
        assert_eq!(parsed["name"], "kitling");

        let modified = std::fs::metadata(&manifest).and_then(|metadata| metadata.modified())?;
        write_manifest(&config, &manifest, &plugin())?;
        let unchanged = std::fs::metadata(&manifest).and_then(|metadata| metadata.modified())?;
        assert_eq!(
            modified, unchanged,
            "an identical manifest is not rewritten"
        );
        Ok(())
    }

    fn claude_target(config: &Path) -> HarnessTarget {
        serde_json::from_value(serde_json::json!({
            "id": "claude-user",
            "harness": "claude-code",
            "scope": "user",
            "label": "Claude Code",
            "rootPath": config.to_string_lossy(),
            "installRoots": {},
            "projectId": null,
            "available": true,
        }))
        .unwrap_or_else(|error| panic!("target: {error}"))
    }

    #[test]
    fn a_former_plugin_folder_goes_once_nothing_of_kitlings_is_left() -> TestResult {
        let home = tempfile::tempdir()?;
        let config = home.path().join(".claude");
        let former = config.join("skills/kitling");
        std::fs::create_dir_all(&config)?;
        write_manifest(
            &config,
            &former.join(".claude-plugin/plugin.json"),
            &plugin(),
        )?;
        std::fs::create_dir_all(former.join("skills/review"))?;
        std::fs::create_dir_all(former.join("skills/edited"))?;
        std::fs::write(former.join("skills/edited/SKILL.md"), "the user's edit")?;
        let target = claude_target(&config);

        retire_former_folder(&target, &former.join("skills/review"));
        assert!(
            former.join("skills/edited/SKILL.md").is_file(),
            "a copy the user changed stays, so the folder stays"
        );
        assert!(!former.join("skills/review").exists(), "empty folders go");

        std::fs::remove_dir_all(former.join("skills/edited"))?;
        std::fs::write(former.join(".DS_Store"), "Finder")?;
        retire_former_folder(&target, &former.join("skills/edited"));
        assert!(!former.exists());
        assert!(config.join("skills").is_dir(), "the skills folder stays");
        Ok(())
    }

    #[test]
    fn a_folder_with_another_manifest_is_never_retired() -> TestResult {
        let home = tempfile::tempdir()?;
        let config = home.path().join(".claude");
        let theirs = config.join("skills/team");
        std::fs::create_dir_all(theirs.join(".claude-plugin"))?;
        std::fs::write(
            theirs.join(".claude-plugin/plugin.json"),
            "{\"name\":\"team\"}\n",
        )?;
        std::fs::create_dir_all(theirs.join("skills/review"))?;

        retire_former_folder(&claude_target(&config), &theirs.join("skills/review"));
        assert!(theirs.join(".claude-plugin/plugin.json").is_file());
        assert!(theirs.join("skills/review").is_dir());
        Ok(())
    }

    #[test]
    fn refuses_a_manifest_outside_the_configuration_root() -> TestResult {
        let home = tempfile::tempdir()?;
        let config = home.path().join(".claude");
        std::fs::create_dir(&config)?;
        let outside = home.path().join("elsewhere/.claude-plugin/plugin.json");

        let error = write_manifest(&config, &outside, &plugin());
        assert!(matches!(error, Err(HarnessError::PathEscapesRoot { .. })));
        assert!(!outside.exists());
        Ok(())
    }
}
