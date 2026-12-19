//! GitHub Copilot CLI's plugin records (checked 2026-12-07 against Copilot CLI 1.0.122, by
//! installing plugins into a throwaway home).
//!
//! `~/.copilot/config.json` (JSON after `//` comment lines, managed by Copilot) lists
//! `installedPlugins`: each with its `name`, `marketplace` (empty for a direct install), the
//! `cache_path` it is installed at below `installed-plugins/`, and `enabled`. An
//! `enabledPlugins` entry in `~/.copilot/settings.json` (`"<name>@<marketplace>": bool`, the bare
//! name for a direct install) decides over `enabled`; a trusted Project's
//! `.github/copilot/settings.json` can turn one on or off there.
//!
//! One skill is turned off by its bare name in the user's `settings.json` `disabledSkills`
//! (Copilot matches it without case). Copilot's plugins are never brought into the Library.

use super::{
    Enablement, HarnessPlugins, InstallScope, MAX_PLUGINS, MAX_SKILL_RULES, PluginId,
    PluginRecords, RecordedInstall, SkillRule, SkillRules, project_enablement, read_record,
};
use domain::library::Project;
use serde_json::Value;
use std::path::PathBuf;

/// The marketplace part Kitling gives a directly installed plugin's id (Copilot keeps it in
/// `installed-plugins/_direct/`; an id part starts with a letter or digit).
const DIRECT: &str = "direct";

#[expect(
    clippy::unnecessary_wraps,
    reason = "the reader signature is shared with readers whose format can be unreadable"
)]
pub(super) fn read(plugins: &HarnessPlugins, projects: &[Project]) -> Option<PluginRecords> {
    let config = plugins
        .spec
        .records
        .as_deref()
        .and_then(|records| read_record(&plugins.path(records)).ok().flatten())
        .and_then(|bytes| parse(&bytes));
    let settings = read_record(&plugins.path(&plugins.spec.user_settings))
        .ok()
        .flatten()
        .and_then(|bytes| parse(&bytes));
    let chosen = settings.as_ref().map_or_default(enabled_plugins);
    let mut installs = Vec::new();
    let mut user = Enablement::new();
    for entry in config
        .as_ref()
        .and_then(|config| config.get("installedPlugins"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(MAX_PLUGINS)
    {
        let field = |key: &str| entry.get(key).and_then(Value::as_str);
        let (Some(name), Some(cache_path)) = (field("name"), field("cache_path")) else {
            continue;
        };
        let Some(id) = plugin_id(name, field("marketplace").unwrap_or_default()) else {
            continue;
        };
        let recorded = entry
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        user.insert(id.clone(), chosen.get(&id).copied().unwrap_or(recorded));
        installs.push(RecordedInstall {
            id,
            scope: InstallScope::User,
            install_paths: vec![PathBuf::from(cache_path)],
            commit: None,
            version: field("version").map(str::to_owned),
            owner: None,
            unconfirmed_cache: None,
        });
    }
    let (projects, unreadable_project) = project_enablement(plugins, projects, |bytes| {
        parse(bytes).map(|settings| enabled_plugins(&settings))
    });
    Some(PluginRecords {
        installs,
        user,
        projects,
        unreadable_project,
        skill_rules: Some(SkillRules {
            rules: settings.as_ref().map_or_default(disabled_skills),
            namespaced: false,
        }),
        ..PluginRecords::default()
    })
}

/// Copilot's JSON, whose managed files start with `//` comment lines.
fn parse(bytes: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    let json = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str(&json).ok()
}

/// `name@marketplace`, or the bare name with [`DIRECT`] for a direct install.
fn plugin_id(name: &str, marketplace: &str) -> Option<PluginId> {
    let marketplace = if marketplace.is_empty() {
        DIRECT
    } else {
        marketplace
    };
    PluginId::parse(&format!("{name}@{marketplace}"))
}

fn enabled_plugins(settings: &Value) -> Enablement {
    settings
        .get("enabledPlugins")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .take(MAX_PLUGINS)
        .filter_map(|(key, enabled)| {
            let (name, marketplace) = key.split_once('@').unwrap_or((key.as_str(), ""));
            Some((plugin_id(name, marketplace)?, enabled.as_bool()?))
        })
        .collect()
}

fn disabled_skills(settings: &Value) -> Vec<SkillRule> {
    settings
        .get("disabledSkills")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .take(MAX_SKILL_RULES)
        .map(|name| SkillRule::Name(name.to_owned(), false))
        .collect()
}
