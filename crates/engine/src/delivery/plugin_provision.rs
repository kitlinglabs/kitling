//! Harness plugins (sources plan, Phase 8): which Targets an enabled plugin already provides a
//! Resource to, decided from the plugin inventory the harnesses crate last observed.
//!
//! The inventory has three states, so a Target is never delivered to on a guess: before the
//! first observation completes, a Skill's Targets in a harness that can load plugins wait
//! ([`PluginTargets::deferred`]); after it, a Target is provided only by a plugin skill the
//! observation found.

use crate::read_models::PluginProvidedTarget;
use domain::{
    harness::HarnessId,
    identifiers::BundleDigest,
    installation::HarnessTarget,
    library::Project,
    resource::{ResourceKind, Scope},
};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// One skill an installed plugin provides, and where the plugin is enabled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginSkill {
    pub harness: HarnessId,
    /// The plugin's name in its marketplace (the install and enable key): untrusted text.
    pub plugin: String,
    /// The repository the marketplace was added from (`github.com/acme/tools`), when the
    /// harness records it.
    pub marketplace_repository: Option<String>,
    /// The marketplace's name in the harness, the part after `@` in the plugin's id
    /// (`release-tools@acme`): untrusted text.
    pub marketplace: String,
    /// The skill's folder in the plugin (`skills/release-notes`), or `None` for a plugin that is
    /// one root skill: the same member path a marketplace source records.
    pub path: Option<String>,
    /// The bundle digest of the skill's files.
    pub digest: BundleDigest,
    /// Loaded at user scope: a user-scope install the user enabled, which no managed setting
    /// and no trusted Project's settings turn off.
    pub user: bool,
    /// The Projects (by path) whose own settings enable it, with an install that covers them.
    pub projects: BTreeSet<PathBuf>,
    /// The plugin's installed folder (Claude Code's `installPath` below its plugin cache), when
    /// the install is one folder; `None` for an install of several cached versions (Codex).
    pub folder: Option<PathBuf>,
}

/// The skills enabled plugins provide.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum PluginInventory {
    /// No observation has completed yet: nothing is known about plugins.
    #[default]
    NotObserved,
    /// The skills the last completed observation found (possibly none).
    Observed(Vec<PluginSkill>),
}

impl PluginInventory {
    /// The observed skills; none before the first observation.
    #[must_use]
    pub fn skills(&self) -> &[PluginSkill] {
        match self {
            Self::NotObserved => &[],
            Self::Observed(skills) => skills,
        }
    }
}

/// A plugin the user has installed in a harness, with the harnesses that load it at user scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledPlugin {
    /// The plugin's name in its marketplace: untrusted text.
    pub plugin: String,
    /// The repository its marketplace was added from (`github.com/acme/tools`).
    pub repository: String,
    pub harnesses: Vec<HarnessId>,
    /// How many different skills it provides.
    pub skills: usize,
    /// The id each harness knows it by (`release-tools@acme`), which its own uninstall command
    /// takes. Untrusted text.
    pub ids: Vec<(HarnessId, String)>,
    /// Claude Code's installed copy of it (`~/.claude/plugins/cache/<marketplace>/<plugin>/
    /// <version>`), which it can be installed from when its marketplace no longer lists it.
    pub claude_folder: Option<PathBuf>,
}

/// The plugins behind `inventory`'s skills, sorted by name.
///
/// Only a user-scope plugin from a repository the harness records counts: a Project's settings
/// may come from a cloned repository, and Kitling can fetch nothing it cannot name.
#[must_use]
pub fn installed_plugins(inventory: &PluginInventory) -> Vec<InstalledPlugin> {
    type Found<'a> = (
        BTreeSet<HarnessId>,
        BTreeSet<Option<&'a str>>,
        BTreeSet<(HarnessId, String)>,
        Option<&'a PathBuf>,
    );
    let mut plugins: std::collections::BTreeMap<(&str, &str), Found<'_>> =
        std::collections::BTreeMap::new();
    for skill in inventory.skills() {
        let Some(repository) = skill
            .marketplace_repository
            .as_deref()
            .filter(|_| skill.user)
        else {
            continue;
        };
        let (harnesses, paths, ids, claude_folder) = plugins
            .entry((skill.plugin.as_str(), repository))
            .or_default();
        harnesses.insert(skill.harness);
        paths.insert(skill.path.as_deref());
        ids.insert((
            skill.harness,
            format!("{}@{}", skill.plugin, skill.marketplace),
        ));
        if skill.harness == HarnessId::ClaudeCode {
            *claude_folder = claude_folder.or(skill.folder.as_ref());
        }
    }
    plugins
        .into_iter()
        .map(
            |((plugin, repository), (harnesses, paths, ids, claude_folder))| InstalledPlugin {
                plugin: plugin.to_owned(),
                repository: repository.to_owned(),
                harnesses: harnesses.into_iter().collect(),
                skills: paths.len(),
                ids: ids.into_iter().collect(),
                claude_folder: claude_folder.cloned(),
            },
        )
        .collect()
}

/// The Resource's upstream source when it is a marketplace plugin: the catalog repository's
/// identity, the plugin's name, and the member's folder in the plugin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamPlugin {
    pub repository: String,
    pub plugin: String,
    pub member_path: Option<String>,
}

impl UpstreamPlugin {
    fn is(&self, skill: &PluginSkill) -> bool {
        skill.plugin == self.plugin
            && skill.marketplace_repository.as_deref() == Some(self.repository.as_str())
            && self.member_path == skill.path
    }
}

/// What plugins decide for one Resource's Targets.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PluginTargets {
    /// Targets an enabled plugin provides; automatic delivery skips them.
    pub provided: Vec<PluginProvidedTarget>,
    /// Targets whose delivery waits for the first plugin observation.
    pub deferred: Vec<String>,
}

/// Which of `targets` an enabled plugin already provides this Resource to.
///
/// `plugin_harnesses` are the harnesses that can load plugins (a `[plugins]` spec). Only a
/// Skill is ever provided. A user Target matches a skill the user enabled whose bytes are the
/// Resource's canonical bytes (`digest`), or that is the very member of the plugin the Resource
/// follows (`upstream`). A project Target matches only a skill that Project enables with the
/// same bytes. A name alone never matches: plugin skills are namespaced (`plugin:skill`).
#[must_use]
pub fn plugin_targets(
    inventory: &PluginInventory,
    plugin_harnesses: &[HarnessId],
    kind: ResourceKind,
    digest: &BundleDigest,
    upstream: Option<&UpstreamPlugin>,
    targets: &[HarnessTarget],
    projects: &[Project],
) -> PluginTargets {
    if kind != ResourceKind::Skill {
        return PluginTargets::default();
    }
    let skills = match inventory {
        PluginInventory::NotObserved => {
            return PluginTargets {
                provided: Vec::new(),
                deferred: targets
                    .iter()
                    .filter(|target| plugin_harnesses.contains(&target.harness))
                    .map(|target| target.id.to_string())
                    .collect(),
            };
        }
        PluginInventory::Observed(skills) => skills,
    };
    let provided = targets
        .iter()
        .filter_map(|target| {
            let project_path = match target.scope {
                Scope::User => None,
                Scope::Project => Some(PathBuf::from(
                    &projects
                        .iter()
                        .find(|project| Some(project.id.as_str()) == target.project_id.as_deref())?
                        .path,
                )),
            };
            let provides = |skill: &PluginSkill| {
                project_path.as_ref().map_or_else(
                    || provides_at_user_scope(skill, digest, upstream),
                    |path| skill.projects.contains(path) && skill.digest == *digest,
                )
            };
            let skill = skills
                .iter()
                .find(|skill| skill.harness == target.harness && provides(skill))?;
            Some(PluginProvidedTarget {
                target_id: target.id.to_string(),
                plugin: domain::trust::visible_text(&skill.plugin),
                marketplace_repository: skill
                    .marketplace_repository
                    .as_deref()
                    .map(domain::trust::visible_text),
            })
        })
        .collect();
    PluginTargets {
        provided,
        deferred: Vec::new(),
    }
}

/// Whether `skill` provides a Resource with `digest` (following `upstream`) to its harness's
/// user Target: the rule [`plugin_targets`] applies to a user Target.
fn provides_at_user_scope(
    skill: &PluginSkill,
    digest: &BundleDigest,
    upstream: Option<&UpstreamPlugin>,
) -> bool {
    skill.user && (skill.digest == *digest || upstream.is_some_and(|upstream| upstream.is(skill)))
}

/// The harnesses whose enabled plugin provides a Resource to the user Target.
///
/// It is the rule [`plugin_targets`] applies, without naming Targets: what a Library list row
/// shows. None before the first observation, and none for anything but a Skill.
#[must_use]
pub fn user_plugin_harnesses(
    inventory: &PluginInventory,
    kind: ResourceKind,
    digest: &BundleDigest,
    upstream: Option<&UpstreamPlugin>,
) -> Vec<HarnessId> {
    if kind != ResourceKind::Skill {
        return Vec::new();
    }
    let mut harnesses = inventory
        .skills()
        .iter()
        .filter(|skill| provides_at_user_scope(skill, digest, upstream))
        .map(|skill| skill.harness)
        .collect::<Vec<_>>();
    harnesses.sort();
    harnesses.dedup();
    harnesses
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::identifiers::TargetId;
    use domain::installation::ResourceInstallRoots;

    fn target(harness: HarnessId) -> HarnessTarget {
        HarnessTarget {
            id: TargetId::try_new(format!("{}-user", harness.wire_value()))
                .unwrap_or_else(|error| panic!("{error}")),
            harness,
            scope: Scope::User,
            label: "Target".to_owned(),
            root_path: "/nowhere".to_owned(),
            install_roots: ResourceInstallRoots::default(),
            project_id: None,
            available: true,
        }
    }

    fn digest() -> BundleDigest {
        BundleDigest::try_new(format!("sha256:{}", "a".repeat(64)))
            .unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn before_the_first_observation_a_plugin_harness_skill_target_waits() {
        let targets = [target(HarnessId::ClaudeCode), target(HarnessId::Cursor)];
        let decided = plugin_targets(
            &PluginInventory::NotObserved,
            &[HarnessId::ClaudeCode, HarnessId::Codex],
            ResourceKind::Skill,
            &digest(),
            None,
            &targets,
            &[],
        );
        assert!(decided.provided.is_empty());
        assert_eq!(decided.deferred, ["claude-code-user"]);

        // Observed with no plugins, nothing waits; other kinds never wait.
        assert_eq!(
            plugin_targets(
                &PluginInventory::Observed(Vec::new()),
                &[HarnessId::ClaudeCode],
                ResourceKind::Skill,
                &digest(),
                None,
                &targets,
                &[],
            ),
            PluginTargets::default()
        );
        assert_eq!(
            plugin_targets(
                &PluginInventory::NotObserved,
                &[HarnessId::ClaudeCode],
                ResourceKind::Agent,
                &digest(),
                None,
                &targets,
                &[],
            ),
            PluginTargets::default()
        );
    }

    fn installed(
        harness: HarnessId,
        plugin: &str,
        repository: Option<&str>,
        path: &str,
        user: bool,
    ) -> PluginSkill {
        PluginSkill {
            harness,
            plugin: plugin.to_owned(),
            marketplace_repository: repository.map(str::to_owned),
            marketplace: "acme".to_owned(),
            path: Some(path.to_owned()),
            digest: BundleDigest::try_new(format!("sha256:{}", "a".repeat(64)))
                .unwrap_or_else(|error| panic!("{error}")),
            user,
            projects: BTreeSet::new(),
            folder: Some(PathBuf::from(format!("/cache/{harness:?}/{plugin}"))),
        }
    }

    /// One plugin in two harnesses is one row with its distinct skills; a Project's plugin and
    /// one whose repository is unknown are left out.
    #[test]
    fn installed_plugins_group_by_plugin_and_repository() {
        let repo = Some("github.com/acme/tools");
        let inventory = PluginInventory::Observed(vec![
            installed(HarnessId::ClaudeCode, "tools", repo, "skills/a", true),
            installed(HarnessId::ClaudeCode, "tools", repo, "skills/b", true),
            installed(HarnessId::Codex, "tools", repo, "skills/a", true),
            installed(HarnessId::ClaudeCode, "cloned", repo, "skills/c", false),
            installed(HarnessId::ClaudeCode, "local", None, "skills/d", true),
        ]);
        assert_eq!(
            installed_plugins(&inventory),
            [InstalledPlugin {
                plugin: "tools".into(),
                repository: "github.com/acme/tools".into(),
                harnesses: vec![HarnessId::ClaudeCode, HarnessId::Codex],
                skills: 2,
                ids: vec![
                    (HarnessId::ClaudeCode, "tools@acme".into()),
                    (HarnessId::Codex, "tools@acme".into()),
                ],
                claude_folder: Some(PathBuf::from("/cache/ClaudeCode/tools")),
            }]
        );
        assert!(installed_plugins(&PluginInventory::NotObserved).is_empty());
    }
}
