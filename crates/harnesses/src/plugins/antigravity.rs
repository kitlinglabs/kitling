//! Antigravity's installed plugins (checked 2026-12-12 against Antigravity docs, `agy` 1.5.30,
//! and `Antigravity.app` 2.40.0).
//!
//! Both Antigravity App and Antigravity CLI stage installed plugins under
//! `~/.gemini/config/plugins/<name>/` and share `~/.gemini/config/config.json` for enablement
//! (`plugins.<name>.enabled`, enabled unless explicitly `false`). A plugin's manifest lives at
//! `plugin.json`, `.antigravity-plugin/plugin.json`, or `.gemini-plugin/plugin.json`.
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

/// The marketplace part Kitling gives every Antigravity plugin id.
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
        let (manifest_name, version) = manifest_metadata(&folder);
        let name = manifest_name.unwrap_or_else(|| folder_name.to_owned());
        let on = plugin_enabled(config.as_ref(), &name, folder_name);
        let id = PluginId {
            name,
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

fn manifest_metadata(folder: &Path) -> (Option<String>, Option<String>) {
    for relative in MANIFEST_PATHS {
        let Ok(Some(bytes)) = read_record(&folder.join(relative)) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let name = manifest
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let version = manifest
            .get("version")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        return (name, version);
    }
    (None, None)
}

fn plugin_enabled(config: Option<&Value>, manifest_name: &str, folder_name: &str) -> bool {
    let Some(plugins) = config
        .and_then(|value| value.get("plugins"))
        .and_then(Value::as_object)
    else {
        return true;
    };
    for key in [manifest_name, folder_name] {
        if let Some(enabled) = plugins
            .get(key)
            .and_then(|entry| entry.get("enabled"))
            .and_then(Value::as_bool)
        {
            return enabled;
        }
    }
    true
}
