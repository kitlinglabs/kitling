//! Codex's plugin records (checked 2026-11-03, `harness-compatibility.md`).
//!
//! Codex keeps no install record file. A plugin is installed at
//! `plugins/cache/<marketplace>/<plugin>/<version>/`; when several versions are cached Kitling
//! does not know which one Codex loads, so a skill counts only when every cached version holds
//! it with the same bytes. A plugin is enabled by an explicit
//! `[plugins."<plugin>@<marketplace>"] enabled = true` in `config.toml` (user) or a trusted
//! Project's `.codex/config.toml`; the account or source default (`plugins._default`) is not
//! known to Kitling, so a plugin with no explicit entry is never treated as enabled. A
//! marketplace's repository is its `[marketplaces.<name>] source` when `source_type = "git"`.
//! A cached plugin no `config.toml` enables is reported as installed but disabled.
//!
//! One skill of a plugin is turned off by a `[[skills.config]]` entry in the user's
//! `config.toml` (checked 2026-12-07 against Codex 0.144): `enabled = false` with exactly one
//! selector, `name` (the plugin's skills are named `<plugin>:<skill>`) or `path` (the absolute
//! path of its `SKILL.md`), the last matching entry winning.

use super::{
    Enablement, HarnessPlugins, InstallScope, MAX_PLUGINS, MAX_SKILL_RULES, MAX_VERSIONS, PluginId,
    PluginRecords, RecordedInstall, SkillRule, SkillRules, project_enablement, read_record,
    real_subfolders, repository_identity,
};
use domain::library::Project;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use toml::Value;

// The reader signature is shared with readers whose format can be unreadable.
#[allow(clippy::unnecessary_wraps)]
pub(super) fn read(plugins: &HarnessPlugins, projects: &[Project]) -> Option<PluginRecords> {
    let mut installs = Vec::new();
    for marketplace in real_subfolders(&plugins.cache, MAX_PLUGINS) {
        for plugin in real_subfolders(&marketplace, MAX_PLUGINS) {
            let (Some(marketplace_name), Some(plugin_name)) = (
                marketplace.file_name().and_then(|name| name.to_str()),
                plugin.file_name().and_then(|name| name.to_str()),
            ) else {
                continue;
            };
            let Some(id) = PluginId::parse(&format!("{plugin_name}@{marketplace_name}")) else {
                continue;
            };
            let versions = real_subfolders(&plugin, MAX_VERSIONS + 1);
            if versions.is_empty() || versions.len() > MAX_VERSIONS {
                continue;
            }
            installs.push(RecordedInstall {
                id,
                scope: InstallScope::User,
                install_paths: versions,
                // Codex records no commit, and its version folders are not one version.
                commit: None,
                version: None,
                owner: None,
                unconfirmed_cache: None,
            });
        }
    }
    // `config.toml` is read once, for both its enablement and its marketplaces.
    let user_config = read_record(&plugins.path(&plugins.spec.user_settings))
        .ok()
        .flatten()
        .and_then(|bytes| parse(&bytes));
    let (projects, unreadable_project) = project_enablement(plugins, projects, |bytes| {
        parse(bytes).map(|config| enabled(&config))
    });
    Some(PluginRecords {
        installs,
        marketplaces: user_config.as_ref().map_or_default(marketplaces),
        // Codex records no local marketplace clone.
        marketplace_clones: BTreeMap::new(),
        bundled_marketplaces: user_config
            .as_ref()
            .map_or_default(|config| bundled_marketplaces(plugins, config)),
        user: user_config.as_ref().map_or_default(enabled),
        projects,
        unreadable_project,
        managed_off: std::collections::BTreeSet::new(),
        skill_rules: Some(SkillRules {
            rules: user_config.as_ref().map_or_default(skill_rules),
            namespaced: true,
        }),
    })
}

fn parse(bytes: &[u8]) -> Option<toml::Table> {
    toml::from_str(std::str::from_utf8(bytes).ok()?).ok()
}

fn enabled(config: &toml::Table) -> Enablement {
    config
        .get("plugins")
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(id, plugin)| {
            Some((
                PluginId::parse(id)?,
                plugin.get("enabled").and_then(Value::as_bool)?,
            ))
        })
        .collect()
}

fn marketplaces(config: &toml::Table) -> BTreeMap<String, String> {
    config
        .get("marketplaces")
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(name, marketplace)| {
            let field = |key: &str| marketplace.get(key).and_then(Value::as_str);
            (field("source_type")? == "git")
                .then(|| repository_identity(field("source")?))
                .flatten()
                .map(|repository| (name.clone(), repository))
        })
        .collect()
}

/// Local marketplaces Codex materializes inside `<CODEX_HOME>/.tmp/bundled-marketplaces/`.
///
/// A source on disk counts by where it really is, so neither `..` nor a link leads out of that
/// folder; one not materialized yet counts by its spelling, which must then hold no `..`.
fn bundled_marketplaces(plugins: &HarnessPlugins, config: &toml::Table) -> BTreeSet<String> {
    let bundled_root = plugins.root.join(".tmp").join("bundled-marketplaces");
    let canonical_root = std::fs::canonicalize(&bundled_root).ok();
    let inside_bundled = |source: &Path| {
        std::fs::canonicalize(source).map_or_else(
            |_| {
                !source
                    .components()
                    .any(|component| component == std::path::Component::ParentDir)
                    && (source.starts_with(&bundled_root)
                        || canonical_root
                            .as_deref()
                            .is_some_and(|root| source.starts_with(root)))
            },
            |real| {
                canonical_root
                    .as_deref()
                    .is_some_and(|root| real.starts_with(root))
            },
        )
    };
    config
        .get("marketplaces")
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
        .filter_map(|(name, marketplace)| {
            let field = |key: &str| marketplace.get(key).and_then(Value::as_str);
            if field("source_type")? != "local" {
                return None;
            }
            inside_bundled(Path::new(field("source")?)).then(|| name.clone())
        })
        .collect()
}

/// The user's `[[skills.config]]` entries, in order: one selector each, or the entry is skipped.
fn skill_rules(config: &toml::Table) -> Vec<SkillRule> {
    config
        .get("skills")
        .and_then(|skills| skills.get("config"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(MAX_SKILL_RULES)
        .filter_map(|entry| {
            let enabled = entry.get("enabled").and_then(Value::as_bool)?;
            let field = |key: &str| entry.get(key).and_then(Value::as_str);
            match (field("name").map(str::trim), field("path")) {
                (Some(name), None) if !name.is_empty() => {
                    Some(SkillRule::Name(name.to_owned(), enabled))
                }
                (None, Some(path)) => Some(SkillRule::Path(PathBuf::from(path), enabled)),
                _ => None,
            }
        })
        .collect()
}

pub(super) fn team_plugins(bytes: &[u8]) -> Vec<super::TeamPlugin> {
    let Some(config) = parse(bytes) else {
        return Vec::new();
    };
    let declared = marketplaces(&config);
    let mut plugins = enabled(&config)
        .into_iter()
        .filter(|(_, enabled)| *enabled)
        .filter_map(|(id, _)| {
            Some(super::TeamPlugin {
                harness: domain::harness::HarnessId::Codex,
                repository: declared.get(&id.marketplace)?.clone(),
                plugin: id.name,
            })
        })
        .collect::<Vec<_>>();
    plugins.sort();
    plugins.dedup();
    plugins
}
