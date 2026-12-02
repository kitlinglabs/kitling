//! Claude Code's plugin records (checked 2026-11-03, `harness-compatibility.md`).
//!
//! - `plugins/installed_plugins.json`: `{ "version": 2, "plugins": { "<name>@<marketplace>":
//!   [ { "scope": "user" | "project" | "local" | "managed", "installPath": "…",
//!   "projectPath": "…", "version": "…", "gitCommitSha": "…" } ] } }`. Any other `version`,
//!   or a file that is not that shape, is unreadable: no plugin. A record that does not parse
//!   is skipped; a `version` or `gitCommitSha` that is not a string is left out.
//! - `plugins/known_marketplaces.json`: `{ "<marketplace>": { "source": { "source": "github",
//!   "repo": "owner/repo" } | { "source": "git", "url": "…" }, "installLocation": "…" } }`,
//!   for the repository a marketplace came from (other sources name no repository) and the
//!   local clone of it (used only below `plugins/marketplaces`).
//! - `enabledPlugins` in `settings.json`, `.claude/settings.json`,
//!   `.claude/settings.local.json`, and the managed settings files (`managed-settings.json`, then
//!   `managed-settings.d/*.json` in name order): `{ "<name>@<marketplace>": true | false }`. A
//!   managed file that cannot be read means no plugin is provided.

use super::{
    Enablement, HarnessPlugins, InstallScope, PluginId, PluginRecords, RecordedInstall,
    managed_off, project_enablement, read_record, repository_identity,
};
use domain::library::Project;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The only install record format this reader knows.
const RECORDS_VERSION: u64 = 2;

pub(super) fn read(plugins: &HarnessPlugins, projects: &[Project]) -> Option<PluginRecords> {
    let managed_off = managed_off(plugins, enabled_plugins).ok()?;
    let records = plugins.path(plugins.spec.records.as_deref()?);
    let installs = installs(&read_record(&records).ok()??)?;
    let known = plugins
        .spec
        .marketplaces
        .as_deref()
        .and_then(|relative| read_record(&plugins.path(relative)).ok().flatten())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let user = read_record(&plugins.path(&plugins.spec.user_settings))
        .ok()
        .flatten()
        .and_then(|bytes| enabled_plugins(&bytes))
        .unwrap_or_default();
    let (projects, unreadable_project) = project_enablement(plugins, projects, enabled_plugins);
    Some(PluginRecords {
        installs,
        marketplaces: known.as_ref().map_or_default(marketplace_repositories),
        marketplace_clones: known.as_ref().map_or_default(marketplace_clones),
        user,
        projects,
        unreadable_project,
        managed_off,
    })
}

fn installs(bytes: &[u8]) -> Option<Vec<RecordedInstall>> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let file = value.as_object()?;
    if file.get("version").and_then(Value::as_u64) != Some(RECORDS_VERSION) {
        return None;
    }
    let plugins = file.get("plugins")?.as_object()?;
    let mut installs = Vec::new();
    for (id, records) in plugins {
        let Some(id) = PluginId::parse(id) else {
            continue;
        };
        for record in records.as_array().into_iter().flatten() {
            if let Some(install) = install(&id, record) {
                installs.push(install);
            }
        }
    }
    Some(installs)
}

fn install(id: &PluginId, record: &Value) -> Option<RecordedInstall> {
    let record = record.as_object()?;
    let text = |key: &str| record.get(key).and_then(Value::as_str);
    let scope = match text("scope")? {
        "user" | "managed" => InstallScope::User,
        "project" | "local" => InstallScope::Project(PathBuf::from(text("projectPath")?)),
        _ => return None,
    };
    Some(RecordedInstall {
        id: id.clone(),
        scope,
        install_paths: vec![PathBuf::from(text("installPath")?)],
        commit: text("gitCommitSha").map(str::to_owned),
        version: text("version").map(str::to_owned),
    })
}

/// Each marketplace's local clone as `known_marketplaces.json` records it (`installLocation`),
/// not checked yet.
fn marketplace_clones(value: &Value) -> BTreeMap<String, PathBuf> {
    let Value::Object(marketplaces) = value else {
        return BTreeMap::new();
    };
    marketplaces
        .iter()
        .filter_map(|(name, entry)| {
            let location = entry.get("installLocation")?.as_str()?;
            Some((name.clone(), PathBuf::from(location)))
        })
        .collect()
}

/// Each marketplace's repository identity, from a `known_marketplaces.json` object or a
/// settings file's `extraKnownMarketplaces`, which share one shape.
fn marketplace_repositories(value: &Value) -> BTreeMap<String, String> {
    let Value::Object(marketplaces) = value else {
        return BTreeMap::new();
    };
    marketplaces
        .iter()
        .filter_map(|(name, entry)| {
            let source = entry.get("source")?;
            let field = |key: &str| source.get(key).and_then(Value::as_str);
            let repository = match field("source")? {
                "github" => {
                    repository_identity(&domain::upstream::github_url(field("repo")?).ok()?)
                }
                "git" => repository_identity(field("url")?),
                _ => None,
            }?;
            Some((name.clone(), repository))
        })
        .collect()
}

/// A settings file's `enabledPlugins`: `None` when the file is not a JSON object; entries that
/// are not a plugin id with a boolean are left out.
fn enabled_plugins(bytes: &[u8]) -> Option<Enablement> {
    let Value::Object(settings) = serde_json::from_slice::<Value>(bytes).ok()? else {
        return None;
    };
    Some(enablement(&settings))
}

/// A settings object's `enabledPlugins`, leaving out entries that are not a plugin id with a
/// boolean.
fn enablement(settings: &serde_json::Map<String, Value>) -> Enablement {
    settings
        .get("enabledPlugins")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(id, enabled)| Some((PluginId::parse(id)?, enabled.as_bool()?)))
        .collect()
}

/// The team plugins a Project's committed `.claude/settings.json` enables: each enabled plugin
/// whose marketplace the same file declares in `extraKnownMarketplaces` from a git or GitHub
/// repository, sorted by name. A file that is not a JSON object names none.
pub(super) fn team_plugins(bytes: &[u8]) -> Vec<super::TeamPlugin> {
    let Ok(Value::Object(settings)) = serde_json::from_slice::<Value>(bytes) else {
        return Vec::new();
    };
    let declared = settings
        .get("extraKnownMarketplaces")
        .map_or_default(marketplace_repositories);
    let mut plugins = enablement(&settings)
        .into_iter()
        .filter(|(_, enabled)| *enabled)
        .filter_map(|(id, _)| {
            Some(super::TeamPlugin {
                repository: declared.get(&id.marketplace)?.clone(),
                plugin: id.name,
            })
        })
        .collect::<Vec<_>>();
    plugins.sort();
    plugins.dedup();
    plugins
}
