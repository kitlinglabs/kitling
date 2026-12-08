//! Amp loads every skill in Claude Code's plugin cache (checked 2026-12-07 against the Amp CLI in
//! a throwaway home): `plugins/cache/<marketplace>/<plugin>/<version>/`, every cached version,
//! whether Claude Code has the plugin on, off, or no longer installs it (a version Claude Code
//! marked `.orphaned_at`). Claude Code's settings and install records are never read.
//!
//! So each cached version is an install of Claude Code's ([`RecordedInstall::owner`]) at user
//! scope that is always on. Amp turns none off, but a skill in its own folder wins over a
//! plugin's skill of the same name: the placeholders Kitling writes there
//! (`skill_placeholders`) are the skills turned off.

use super::{
    HarnessPlugins, InstallScope, MAX_PLUGINS, MAX_VERSIONS, PluginId, PluginRecords,
    RecordedInstall, SkillRule, SkillRules, read_record, real_subfolders,
};
use domain::harness::HarnessId;
use domain::library::Project;

#[expect(
    clippy::unnecessary_wraps,
    reason = "every plugin reader returns `None` for records it cannot read; this one reads none"
)]
pub(super) fn read(plugins: &HarnessPlugins, _projects: &[Project]) -> Option<PluginRecords> {
    let mut installs = Vec::new();
    for marketplace_folder in real_subfolders(&plugins.cache, MAX_PLUGINS) {
        for plugin_folder in real_subfolders(&marketplace_folder, MAX_PLUGINS) {
            let (Some(marketplace), Some(plugin)) = (
                marketplace_folder
                    .file_name()
                    .and_then(|name| name.to_str()),
                plugin_folder.file_name().and_then(|name| name.to_str()),
            ) else {
                continue;
            };
            let Some(id) = PluginId::parse(&format!("{plugin}@{marketplace}")) else {
                continue;
            };
            for version in real_subfolders(&plugin_folder, MAX_VERSIONS) {
                installs.push(RecordedInstall {
                    id: id.clone(),
                    scope: InstallScope::User,
                    version: version
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned),
                    install_paths: vec![version],
                    commit: None,
                    owner: Some(HarnessId::ClaudeCode),
                    unconfirmed_cache: None,
                });
            }
        }
    }
    let known = plugins
        .spec
        .marketplaces
        .as_deref()
        .and_then(|relative| read_record(&plugins.path(relative)).ok().flatten())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let user = installs
        .iter()
        .map(|install| (install.id.clone(), true))
        .collect();
    let rules = plugins
        .placeholders
        .as_deref()
        .map_or_default(crate::skill_placeholders::placeholders)
        .into_iter()
        .map(|name| SkillRule::Name(name, false))
        .collect();
    Some(PluginRecords {
        installs,
        marketplaces: known
            .as_ref()
            .map_or_default(super::claude::marketplace_repositories),
        user,
        skill_rules: Some(SkillRules {
            rules,
            namespaced: false,
        }),
        ..PluginRecords::default()
    })
}
