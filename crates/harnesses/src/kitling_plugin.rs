//! Kitling's own plugin in a harness that loads plugins from a folder with no install step,
//! such as Claude Code's skills-directory plugins.
//!
//! The plugin folder lies inside the harness's `config` root (`[user.plugin] path`); Skills,
//! Agents and Commands install below it like any other Target root. This module only makes sure the folder
//! and its manifest exist before something is written into it.

use engine::plugin_name::{PluginNameProblem, valid_plugin_name};
use std::path::Path;

use domain::installation::HarnessTarget;
use domain::resource::ResourceKind;

use crate::error::{HarnessError, Result};
use crate::filesystem::confinement::{
    ensure_parent_directories, read_record, replace_file_atomically,
};
use crate::inventory::HarnessEnvironment;
use crate::spec::UserPluginSpec;

/// Largest manifest compared before rewriting it; Kitling's own is far smaller.
const MAX_MANIFEST_BYTES: u64 = 16 * 1024;

/// Whether `kind` installs into the plugin folder of `target`, per the Target's spec.
fn installs_into_plugin(target: &HarnessTarget, kind: ResourceKind) -> bool {
    crate::spec::spec(target.harness).installs_into_plugin(target.scope, kind)
}

/// Whether a Target can take `kind` now: its install folder exists, or it is the plugin folder
/// of a Target whose own root exists, which [`ensure`] creates before the first write.
#[must_use]
pub fn install_root_ready(target: &HarnessTarget, kind: ResourceKind) -> bool {
    target.install_root(kind).is_dir()
        || (installs_into_plugin(target, kind) && Path::new(&target.root_path).is_dir())
}

/// Creates a user Target's plugin folder and writes its manifest before `kind` is installed.
///
/// Does nothing when `kind` does not install into a plugin (a Project Target, a spec without
/// `[user.plugin]`, an Instruction at the Target root) or the plugin root is unresolved.
/// An existing manifest with the same bytes is left alone, so a delivery that changes nothing
/// writes nothing.
///
/// # Errors
///
/// Returns an error when the plugin folder is outside the configuration root, a folder on the
/// way is a link or a file, or the manifest cannot be written.
pub fn ensure(
    environment: &HarnessEnvironment,
    target: &HarnessTarget,
    kind: ResourceKind,
) -> Result<()> {
    if !installs_into_plugin(target, kind) {
        return Ok(());
    }
    let spec = crate::spec::spec(target.harness);
    let Some(plugin) = spec.active_plugin(environment) else {
        return Ok(());
    };
    let (Some(config), Some(folder)) = (
        spec.configuration_root(environment),
        spec.plugin_folder(environment),
    ) else {
        return Ok(());
    };
    let manifest = folder.join(&plugin.manifest);
    // A user's own skill named like the plugin folder is theirs: Kitling never turns it into
    // its plugin, and delivery there stops until it is renamed.
    if folder.join("SKILL.md").exists() && !manifest.exists() {
        return Err(HarnessError::TargetShape(folder));
    }
    write_manifest(config, &manifest, &plugin)
}

/// Checks `name` for Kitling's plugin in every harness of `environment` that has one.
///
/// A folder of that name must be absent, or already Kitling's plugin (its manifest is the one
/// Kitling writes for that name).
///
/// # Errors
///
/// Returns the first problem found.
pub fn check_plugin_name(
    environment: &HarnessEnvironment,
    name: &str,
) -> std::result::Result<(), PluginNameProblem> {
    if !valid_plugin_name(name) {
        return Err(PluginNameProblem::NotPlain);
    }
    let renamed = environment.clone().with_plugin_name(Some(name.to_owned()));
    for spec in crate::spec::registry::HarnessRegistry::current().specs() {
        let (Some(plugin), Some(folder)) =
            (spec.active_plugin(&renamed), spec.plugin_folder(&renamed))
        else {
            continue;
        };
        if std::fs::symlink_metadata(&folder).is_ok()
            && !is_kitlings(&folder, &plugin.manifest, name)
        {
            return Err(PluginNameProblem::Taken);
        }
    }
    Ok(())
}

/// Whether `folder` is a plugin folder Kitling wrote under `name`: a real folder whose manifest
/// holds exactly the bytes Kitling writes for that name.
fn is_kitlings(folder: &Path, manifest: &str, name: &str) -> bool {
    std::fs::symlink_metadata(folder).is_ok_and(|metadata| metadata.is_dir())
        && read_record(&folder.join(manifest), MAX_MANIFEST_BYTES)
            .ok()
            .flatten()
            .is_some_and(|bytes| bytes == manifest_bytes(name))
}

/// The nearest ancestor of `path`, below `root`, that is a plugin folder Kitling wrote under its
/// own folder name (the active plugin, or one used before a rename).
fn kitling_folder_holding<'a>(
    plugin: &UserPluginSpec,
    root: &Path,
    path: &'a Path,
) -> Option<&'a Path> {
    path.ancestors()
        .skip(1)
        .take_while(|ancestor| *ancestor != root && ancestor.starts_with(root))
        .find(|ancestor| {
            ancestor
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| is_kitlings(ancestor, &plugin.manifest, name))
        })
}

/// Whether `path`, a copy in `harness`'s user folder, lies in a plugin folder Kitling wrote
/// (under its current name or a former one): a copy Kitling itself delivered, never the user's.
#[must_use]
pub fn is_in_kitling_folder(
    environment: &HarnessEnvironment,
    harness: domain::harness::HarnessId,
    path: &Path,
) -> bool {
    let spec = crate::spec::spec(harness);
    let (Some(plugin), Some(root)) = (&spec.user.plugin, spec.configuration_root(environment))
    else {
        return false;
    };
    kitling_folder_holding(plugin, root, path).is_some()
}

/// Removes a plugin folder Kitling used before the plugin was renamed, once a copy has moved
/// out of it and it holds nothing but empty folders and Kitling's manifest.
///
/// `moved_from` is the copy that just moved and `current` the plugin folder now in use. The
/// former folder is the nearest ancestor of `moved_from`, below the Target root, that is
/// Kitling's plugin under its own folder name. Only empty folders and that exact manifest are
/// removed, never through a link, so a copy the user changed (left in place by the verified
/// removal) keeps the folder. Best effort: a folder that cannot be removed waits for the next
/// move.
pub fn retire_former_folder(target: &HarnessTarget, moved_from: &Path, current: &Path) {
    let Some(plugin) = &crate::spec::spec(target.harness).user.plugin else {
        return;
    };
    let Some(former) = kitling_folder_holding(plugin, Path::new(&target.root_path), moved_from)
    else {
        return;
    };
    if former == current || current.starts_with(former) {
        return;
    }
    remove_empty_folders(former);
    let manifest = former.join(&plugin.manifest);
    if folder_holds_only(former, &manifest) {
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

/// Whether the only file below `folder` is `file` (and nothing is a link or other entry).
fn folder_holds_only(folder: &Path, file: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return false;
    };
    entries.flatten().all(|entry| {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => folder_holds_only(&path, file),
            Ok(kind) if kind.is_file() => path == file,
            _ => false,
        }
    })
}

fn write_manifest(config: &Path, manifest: &Path, plugin: &UserPluginSpec) -> Result<()> {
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

/// The manifest Kitling writes: a name, a fixed version, and what the plugin is.
///
/// A struct keeps the keys in this order whatever `serde_json` features the build turns on
/// (the desktop app's UI crates keep insertion order, other builds sort keys), so every build
/// writes, and recognises as Kitling's, the same bytes.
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

    fn plugin() -> UserPluginSpec {
        UserPluginSpec {
            path: "skills/kitling".to_owned(),
            name: "kitling".to_owned(),
            manifest: ".claude-plugin/plugin.json".to_owned(),
        }
    }

    #[test]
    fn writes_the_manifest_once_and_leaves_an_unchanged_one_alone()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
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

    #[test]
    fn plugin_names_are_plain_lowercase() {
        for name in ["moonpay", "acme-tools", "a1", "k"] {
            assert!(valid_plugin_name(name), "{name}");
        }
        for name in [
            "", "MoonPay", "1team", "-team", "team-", "team--x", "team_x", "team.x", "team:x",
            "../x", "é",
        ] {
            assert!(!valid_plugin_name(name), "{name}");
        }
        assert!(!valid_plugin_name(
            &"a".repeat(engine::plugin_name::MAX_PLUGIN_NAME + 1)
        ));
    }

    #[test]
    fn a_renamed_environment_names_the_folder_and_manifest()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        let spec = crate::spec::spec(domain::harness::HarnessId::ClaudeCode);
        let default = spec.plugin_folder(&environment).ok_or("folder")?;
        assert!(default.ends_with(".claude/skills/kitling"));

        let renamed = environment.with_plugin_name(Some("moonpay".to_owned()));
        assert!(
            spec.plugin_folder(&renamed)
                .ok_or("folder")?
                .ends_with(".claude/skills/moonpay")
        );
        assert_eq!(
            spec.active_plugin(&renamed).ok_or("plugin")?.name,
            "moonpay"
        );

        let refused = HarnessEnvironment::for_home(home.path())
            .with_plugin_name(Some("Not Plain".to_owned()));
        assert_eq!(
            refused.plugin_name(),
            None,
            "an invalid name keeps the default"
        );
        Ok(())
    }

    #[test]
    fn renaming_reaches_every_clone_but_not_a_renamed_copy()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        let clone = environment.clone();
        let copy = environment
            .clone()
            .with_plugin_name(Some("acme".to_owned()));
        let spec = crate::spec::spec(domain::harness::HarnessId::ClaudeCode);

        environment.rename_plugin(Some("moonpay".to_owned()));
        assert!(
            spec.plugin_folder(&clone)
                .ok_or("folder")?
                .ends_with(".claude/skills/moonpay")
        );
        assert_eq!(copy.plugin_name().as_deref(), Some("acme"));

        clone.rename_plugin(Some("Not Plain".to_owned()));
        assert_eq!(
            environment.plugin_name(),
            None,
            "an invalid name is the default"
        );
        Ok(())
    }

    #[test]
    fn a_name_is_taken_by_a_folder_kitling_did_not_write()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let skills = home.path().join(".claude/skills");
        std::fs::create_dir_all(skills.join("deploy"))?;
        std::fs::write(skills.join("deploy/SKILL.md"), "---\nname: deploy\n---\n")?;
        let environment = HarnessEnvironment::for_home(home.path());

        assert_eq!(check_plugin_name(&environment, "moonpay"), Ok(()));
        assert_eq!(
            check_plugin_name(&environment, "deploy"),
            Err(PluginNameProblem::Taken)
        );
        assert_eq!(
            check_plugin_name(&environment, "Deploy"),
            Err(PluginNameProblem::NotPlain)
        );

        // Kitling's own former plugin folder can be chosen again.
        let config = home.path().join(".claude");
        write_manifest(
            &config,
            &skills.join("acme/.claude-plugin/plugin.json"),
            &UserPluginSpec {
                path: "skills/acme".to_owned(),
                name: "acme".to_owned(),
                manifest: ".claude-plugin/plugin.json".to_owned(),
            },
        )?;
        assert_eq!(check_plugin_name(&environment, "acme"), Ok(()));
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
    fn a_former_plugin_folder_goes_once_nothing_of_kitlings_is_left()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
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
        let current = config.join("skills/moonpay");

        // A copy the user changed stays, so the folder stays.
        retire_former_folder(&target, &former.join("skills/review"), &current);
        assert!(former.join("skills/edited/SKILL.md").is_file());
        assert!(!former.join("skills/review").exists(), "empty folders go");

        std::fs::remove_dir_all(former.join("skills/edited"))?;
        retire_former_folder(&target, &former.join("skills/edited"), &current);
        assert!(!former.exists());
        assert!(config.join("skills").is_dir(), "the skills folder stays");
        Ok(())
    }

    #[test]
    fn a_folder_with_another_manifest_is_never_retired()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let config = home.path().join(".claude");
        let theirs = config.join("skills/team");
        std::fs::create_dir_all(theirs.join(".claude-plugin"))?;
        std::fs::write(
            theirs.join(".claude-plugin/plugin.json"),
            "{\"name\":\"team\"}\n",
        )?;
        std::fs::create_dir_all(theirs.join("skills/review"))?;

        retire_former_folder(
            &claude_target(&config),
            &theirs.join("skills/review"),
            &config.join("skills/kitling"),
        );
        assert!(theirs.join(".claude-plugin/plugin.json").is_file());
        assert!(theirs.join("skills/review").is_dir());
        Ok(())
    }

    #[test]
    fn refuses_a_manifest_outside_the_configuration_root()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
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
