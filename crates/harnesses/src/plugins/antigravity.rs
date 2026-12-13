//! Antigravity's installed plugins (checked 2026-12-12 against Antigravity docs, `agy` 1.5.30,
//! and `Antigravity.app` 2.40.0).
//!
//! Both Antigravity App and Antigravity CLI stage installed plugins under
//! `~/.gemini/config/plugins/<name>/` and share `~/.gemini/config/config.json` for enablement
//! (`plugins.<name>.enabled`, enabled unless explicitly `false`). Antigravity knows a plugin by
//! that folder name (`agy plugin uninstall <name>` takes it), whatever its manifest calls it, so
//! Kitling's id for it uses the folder name too. A plugin's manifest lives at `plugin.json`,
//! `.antigravity-plugin/plugin.json`, or `.gemini-plugin/plugin.json`; only its version is read.
//!
//! Antigravity's `config.json` does not record a git marketplace commit Kitling can follow, so
//! installed plugins are observed to prevent duplicate delivery rather than adopted as followed
//! upstream sources.

use super::{
    HarnessPlugins, InstallScope, MAX_PLUGINS, PluginId, PluginRecords, RecordedInstall,
    read_record, real_subfolders,
};
use domain::library::Project;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

const MANIFEST_PATHS: [&str; 3] = [
    ".antigravity-plugin/plugin.json",
    ".gemini-plugin/plugin.json",
    "plugin.json",
];

/// The marketplace part Kitling gives every Antigravity plugin id. Antigravity has no
/// marketplaces: this never reaches `agy`.
pub(super) const MARKETPLACE: &str = "antigravity-plugins";

pub(super) fn read(plugins: &HarnessPlugins, _projects: &[Project]) -> Option<PluginRecords> {
    let config = match read_record(&plugins.path(&plugins.spec.user_settings)) {
        Ok(Some(bytes)) => {
            let parsed = serde_json::from_slice::<Value>(&bytes).ok()?;
            if !parsed.is_object() {
                return None;
            }
            if let Some(plugins_section) = parsed.get("plugins")
                && !plugins_section.is_null()
                && !plugins_section.is_object()
            {
                return None;
            }
            Some(parsed)
        }
        Ok(None) => None,
        Err(()) => return None,
    };
    let mut installs = Vec::new();
    let mut user = BTreeMap::new();
    for folder in real_subfolders(&plugins.cache, MAX_PLUGINS) {
        let Some(folder_name) = folder.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let on = plugin_enabled(config.as_ref(), folder_name);
        let version = manifest_version(&folder);
        let id = PluginId {
            name: folder_name.to_owned(),
            marketplace: MARKETPLACE.to_owned(),
        };
        user.insert(id.clone(), on);
        installs.push(RecordedInstall {
            id,
            scope: InstallScope::User,
            install_paths: vec![folder],
            commit: None,
            version,
            owner: None,
            unconfirmed_cache: None,
        });
    }
    Some(PluginRecords {
        installs,
        user,
        ..PluginRecords::default()
    })
}

fn manifest_version(folder: &Path) -> Option<String> {
    for relative in MANIFEST_PATHS {
        let Ok(Some(bytes)) = read_record(&folder.join(relative)) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        return manifest
            .get("version")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
    }
    None
}

fn plugin_enabled(config: Option<&Value>, folder_name: &str) -> bool {
    config
        .and_then(|value| value.get("plugins"))
        .and_then(|plugins| plugins.get(folder_name))
        .and_then(|entry| entry.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true)
}
