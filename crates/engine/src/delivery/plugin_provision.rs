//! Harness plugins (sources plan, Phase 8): which Targets an enabled plugin already provides a
//! Resource to, decided from the plugin inventory the harnesses crate last observed.
//!
//! The inventory has three states, so a Target is never delivered to on a guess: before the
//! first observation completes, the Targets of a harness that loads the Resource's kind from
//! plugins wait ([`PluginTargets::deferred`]); after it, a Target is provided only by a plugin
//! member (a skill, agent, or command) the observation found.

use crate::read_models::PluginProvidedTarget;
use domain::{
    harness::HarnessId,
    identifiers::BundleDigest,
    installation::HarnessTarget,
    library::Project,
    resource::{ResourceKind, Scope},
    upstream::CommitId,
};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// One skill, agent, or command an installed plugin provides, and where the plugin is enabled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PluginMember {
    pub harness: HarnessId,
    /// The plugin's name in its marketplace (the install and enable key): untrusted text.
    pub plugin: String,
    /// The repository the marketplace was added from (`github.com/acme/tools`), when the
    /// harness records it.
    pub marketplace_repository: Option<String>,
    /// The marketplace's name in the harness, the part after `@` in the plugin's id
    /// (`release-tools@acme`): untrusted text.
    pub marketplace: String,
    pub kind: ResourceKind,
    /// The member's path in the plugin: a skill's folder (`skills/release-notes`), an agent's
    /// or command's file (`agents/reviewer.md`), or `None` for a plugin that is one root skill.
    /// The same member path a marketplace source records.
    pub path: Option<String>,
    /// The bundle digest of the member's files, as an install of that member computes it.
    pub digest: BundleDigest,
    /// Loaded at user scope: a user-scope install the user enabled, which no managed setting
    /// and no trusted Project's settings turn off.
    pub user: bool,
    /// The Projects (by path) whose own settings enable it, with an install that covers them.
    pub projects: BTreeSet<PathBuf>,
    /// The plugin's installed folder (Claude Code's `installPath` below its plugin cache), when
    /// the install is one folder; `None` for an install of several cached versions (Codex).
    pub folder: Option<PathBuf>,
    /// The commit of the plugin's repository the harness installed (Claude Code's
    /// `gitCommitSha`), when it records a valid one.
    pub commit: Option<CommitId>,
    /// The plugin version the harness records (untrusted text), when it records one.
    pub version: Option<String>,
    /// The harness's local clone of the plugin's marketplace (Claude Code's `installLocation`),
    /// only when it lies below the harness's marketplace folder through real folders.
    pub marketplace_clone: Option<PathBuf>,
}

/// A plugin a harness has installed but loads nowhere: no install of it is enabled at user
/// scope or in a trusted Project, or managed settings turn it off.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DisabledPlugin {
    pub harness: HarnessId,
    /// The plugin's name in its marketplace: untrusted text.
    pub plugin: String,
    /// The marketplace's name in the harness: untrusted text.
    pub marketplace: String,
    /// The repository the marketplace was added from, when the harness records it.
    pub marketplace_repository: Option<String>,
}

/// What one completed observation found.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ObservedPlugins {
    /// The members enabled plugins provide.
    pub members: Vec<PluginMember>,
    /// The installed plugins that are not loaded anywhere, sorted.
    pub disabled: Vec<DisabledPlugin>,
    /// The harnesses whose plugin records this observation read, sorted. A plugin of any other
    /// harness is unknown, never gone: its records could not be read.
    pub read: Vec<HarnessId>,
    /// Each plugin installed and enabled at user scope (managed settings turning it off by
    /// none), by harness and the id it is known by there (`release-tools@acme`), whether or not
    /// it provides a member, sorted. Untrusted text.
    pub user_enabled: Vec<(HarnessId, String)>,
}

/// What enabled plugins provide.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum PluginInventory {
    /// No observation has completed yet: nothing is known about plugins.
    #[default]
    NotObserved,
    /// What the last completed observation found (possibly nothing).
    Observed(ObservedPlugins),
}

impl PluginInventory {
    /// The observed members; none before the first observation.
    #[must_use]
    pub fn members(&self) -> &[PluginMember] {
        match self {
            Self::NotObserved => &[],
            Self::Observed(observed) => &observed.members,
        }
    }

    /// The observed installed plugins that load nowhere; none before the first observation.
    #[must_use]
    pub fn disabled(&self) -> &[DisabledPlugin] {
        match self {
            Self::NotObserved => &[],
            Self::Observed(observed) => &observed.disabled,
        }
    }

    /// Whether some observed plugin provides a member of `kind`, so a Resource of that kind is
    /// worth checking against the inventory.
    #[must_use]
    pub fn provides(&self, kind: ResourceKind) -> bool {
        self.members().iter().any(|member| member.kind == kind)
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
    /// How many different skills, agents, and commands it provides.
    pub members: usize,
    /// The id each harness knows it by (`release-tools@acme`), which its own uninstall command
    /// takes. Untrusted text.
    pub ids: Vec<(HarnessId, String)>,
    /// Claude Code's installed copy of it (`~/.claude/plugins/cache/<marketplace>/<plugin>/
    /// <version>`), which it can be installed from when its marketplace no longer lists it.
    pub claude_folder: Option<PathBuf>,
}

/// The plugins behind `inventory`'s members, sorted by name.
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
    for member in inventory.members() {
        let Some(repository) = member
            .marketplace_repository
            .as_deref()
            .filter(|_| member.user)
        else {
            continue;
        };
        let (harnesses, paths, ids, claude_folder) = plugins
            .entry((member.plugin.as_str(), repository))
            .or_default();
        harnesses.insert(member.harness);
        paths.insert(member.path.as_deref());
        ids.insert((
            member.harness,
            format!("{}@{}", member.plugin, member.marketplace),
        ));
        if member.harness == HarnessId::ClaudeCode {
            *claude_folder = claude_folder.or(member.folder.as_ref());
        }
    }
    plugins
        .into_iter()
        .map(
            |((plugin, repository), (harnesses, paths, ids, claude_folder))| InstalledPlugin {
                plugin: plugin.to_owned(),
                repository: repository.to_owned(),
                harnesses: harnesses.into_iter().collect(),
                members: paths.len(),
                ids: ids.into_iter().collect(),
                claude_folder: claude_folder.cloned(),
            },
        )
        .collect()
}

/// A plugin a harness has installed that Kitling may bring into the Library on its own.
///
/// It is read from the harness's own files (auto-adoption): the commit it installed, its
/// installed folder, and the harness's clone of its marketplace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdoptionCandidate {
    pub harness: HarnessId,
    /// The plugin's name in its marketplace: untrusted text.
    pub plugin: String,
    /// The marketplace's name in the harness: untrusted text.
    pub marketplace: String,
    /// The repository the marketplace was added from (`github.com/acme/tools`).
    pub repository: String,
    pub commit: CommitId,
    pub folder: PathBuf,
    pub marketplace_clone: PathBuf,
}

impl AdoptionCandidate {
    /// The id the harness knows the plugin by (`release-tools@acme`): untrusted text.
    #[must_use]
    pub fn id(&self) -> String {
        format!("{}@{}", self.plugin, self.marketplace)
    }
}

/// A plugin a harness loads at user scope, providing at least one member.
///
/// At user scope is [`PluginMember::user`]: enabled there, and turned off by no managed setting
/// or trusted Project; a Project or local install never counts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserPlugin {
    pub harness: HarnessId,
    /// The plugin's name in its marketplace: untrusted text.
    pub plugin: String,
    /// The marketplace's name in the harness: untrusted text.
    pub marketplace: String,
    /// The repository the marketplace was added from, when it is a git repository.
    pub repository: Option<String>,
    pub commit: Option<CommitId>,
    pub folder: Option<PathBuf>,
    pub marketplace_clone: Option<PathBuf>,
}

impl UserPlugin {
    /// The id the harness knows the plugin by (`release-tools@acme`): untrusted text.
    #[must_use]
    pub fn id(&self) -> String {
        format!("{}@{}", self.plugin, self.marketplace)
    }

    /// The plugin as one Kitling brings in from the harness's own files alone: when its
    /// marketplace is a git repository and the harness records the commit it installed, one
    /// installed folder, and its clone of the marketplace.
    #[must_use]
    pub fn local(&self) -> Option<AdoptionCandidate> {
        Some(AdoptionCandidate {
            harness: self.harness,
            plugin: self.plugin.clone(),
            marketplace: self.marketplace.clone(),
            repository: self.repository.clone()?,
            commit: self.commit.clone()?,
            folder: self.folder.clone()?,
            marketplace_clone: self.marketplace_clone.clone()?,
        })
    }
}

/// The plugins `inventory`'s members come from that are loaded at user scope, by harness and
/// plugin id.
#[must_use]
pub fn user_plugins(inventory: &PluginInventory) -> Vec<UserPlugin> {
    let mut plugins = std::collections::BTreeMap::new();
    for member in inventory.members().iter().filter(|member| member.user) {
        plugins
            .entry((
                member.harness,
                member.plugin.as_str(),
                member.marketplace.as_str(),
            ))
            .or_insert_with(|| UserPlugin {
                harness: member.harness,
                plugin: member.plugin.clone(),
                marketplace: member.marketplace.clone(),
                repository: member.marketplace_repository.clone(),
                commit: member.commit.clone(),
                folder: member.folder.clone(),
                marketplace_clone: member.marketplace_clone.clone(),
            });
    }
    plugins.into_values().collect()
}

/// The plugins of `inventory` Kitling may bring in on its own from the harness's files.
///
/// They are by harness and plugin id ([`UserPlugin::local`]). Whether the Library already
/// follows or declined one is the caller's to check.
#[must_use]
pub fn adoption_candidates(inventory: &PluginInventory) -> Vec<AdoptionCandidate> {
    user_plugins(inventory)
        .iter()
        .filter_map(UserPlugin::local)
        .collect()
}

/// What one plugin adoption run did.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PluginAdoptionPass {
    /// Plugins brought in as new sources.
    pub adopted: usize,
    /// Sources brought in earlier that took the update their harness installed.
    pub updated: usize,
    /// Whether candidates were left for another run.
    pub remaining: bool,
}

/// Why a plugin a harness loads at user scope is not brought into the Library.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnfollowableReason {
    /// Its marketplace is not a git repository (a folder, a URL, a package, or one the harness
    /// bundles): there is nothing Kitling could follow it from.
    NoRepository,
    /// Its marketplace is a git repository, but the harness records no commit Kitling can read
    /// it at, and automatic checks are off, so no check brings it in.
    NoCommit,
}

/// A plugin a harness loads at user scope that Kitling does not bring in, and why.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnfollowablePlugin {
    /// The plugin's name in its marketplace: untrusted text.
    pub plugin: String,
    /// The marketplace's name in the harness: untrusted text.
    pub marketplace: String,
    pub reason: UnfollowableReason,
}

/// What Kitling did with the plugins one harness loads at user scope.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HarnessPluginSummary {
    /// Plugins the Library follows (brought in, or followed before), which the harness still
    /// loads.
    pub in_library: usize,
    /// Plugins Kitling does not bring in, by plugin id.
    pub unfollowable: Vec<UnfollowablePlugin>,
}

/// A plugin whose harness records no commit Kitling can read it at, which an update check
/// brings in from its marketplace instead (with automatic checks on).
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct AwaitingPlugin {
    /// The repository its marketplace was added from (`github.com/acme/tools`).
    pub repository: String,
    /// The plugin's name in that marketplace: untrusted text.
    pub plugin: String,
}

/// The plugins the harnesses load at user scope, as the Library sees them: what each harness's
/// plugins came to, and the plugins the next update check brings in.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HarnessPluginsReport {
    /// One summary per harness that loads a plugin at user scope, by harness.
    pub harnesses: Vec<(HarnessId, HarnessPluginSummary)>,
    /// Plugins not yet followed or declined that only a check can bring in, sorted; none with
    /// automatic checks off.
    pub awaiting_check: Vec<AwaitingPlugin>,
}

impl HarnessPluginsReport {
    /// How many plugins `harness` loads that Kitling does not bring in.
    #[must_use]
    pub fn unfollowable(&self, harness: HarnessId) -> usize {
        self.harnesses
            .iter()
            .find(|(id, _)| *id == harness)
            .map_or(0, |(_, summary)| summary.unfollowable.len())
    }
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
    fn is(&self, member: &PluginMember) -> bool {
        member.plugin == self.plugin
            && member.marketplace_repository.as_deref() == Some(self.repository.as_str())
            && self.member_path == member.path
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
/// `plugin_harnesses` are the harnesses that load members of `kind` from plugins (their
/// `[plugins]` spec lists the kind); before the first observation their Targets wait. Only a
/// member of the Resource's own kind is ever matched. A user Target matches a member the user
/// enabled whose bytes are the Resource's canonical bytes (`digest`), or that is the very member
/// of the plugin the Resource follows (`upstream`). A project Target matches only a member that
/// Project enables with the same bytes. A name alone never matches: plugin members are
/// namespaced (`plugin:skill`).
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
    let members = match inventory {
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
        PluginInventory::Observed(observed) => &observed.members,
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
            let provides = |member: &PluginMember| {
                member.kind == kind
                    && project_path.as_ref().map_or_else(
                        || provides_at_user_scope(member, digest, upstream),
                        |path| member.projects.contains(path) && member.digest == *digest,
                    )
            };
            let member = members
                .iter()
                .find(|member| member.harness == target.harness && provides(member))?;
            Some(PluginProvidedTarget {
                target_id: target.id.to_string(),
                plugin: domain::trust::visible_text(&member.plugin),
                marketplace_repository: member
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

/// Whether `member` provides a Resource with `digest` (following `upstream`) to its harness's
/// user Target: the rule [`plugin_targets`] applies to a user Target.
fn provides_at_user_scope(
    member: &PluginMember,
    digest: &BundleDigest,
    upstream: Option<&UpstreamPlugin>,
) -> bool {
    member.user
        && (member.digest == *digest || upstream.is_some_and(|upstream| upstream.is(member)))
}

/// The harnesses whose enabled plugin provides a Resource of `kind` to the user Target.
///
/// It is the rule [`plugin_targets`] applies, without naming Targets: what a Library list row
/// shows. None before the first observation.
#[must_use]
pub fn user_plugin_harnesses(
    inventory: &PluginInventory,
    kind: ResourceKind,
    digest: &BundleDigest,
    upstream: Option<&UpstreamPlugin>,
) -> Vec<HarnessId> {
    let mut harnesses = inventory
        .members()
        .iter()
        .filter(|member| member.kind == kind && provides_at_user_scope(member, digest, upstream))
        .map(|member| member.harness)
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

        // Observed with no plugins, nothing waits.
        assert_eq!(
            plugin_targets(
                &PluginInventory::Observed(ObservedPlugins::default()),
                &[HarnessId::ClaudeCode],
                ResourceKind::Skill,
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
    ) -> PluginMember {
        PluginMember {
            harness,
            plugin: plugin.to_owned(),
            marketplace_repository: repository.map(str::to_owned),
            marketplace: "acme".to_owned(),
            kind: if path.starts_with("agents/") {
                ResourceKind::Agent
            } else {
                ResourceKind::Skill
            },
            path: Some(path.to_owned()),
            digest: digest(),
            user,
            projects: BTreeSet::new(),
            folder: Some(PathBuf::from(format!("/cache/{harness:?}/{plugin}"))),
            commit: None,
            version: None,
            marketplace_clone: None,
        }
    }

    fn observed(members: Vec<PluginMember>) -> PluginInventory {
        PluginInventory::Observed(ObservedPlugins {
            members,
            ..ObservedPlugins::default()
        })
    }

    /// One plugin in two harnesses is one row with its distinct members of every kind; a
    /// Project's plugin and one whose repository is unknown are left out.
    #[test]
    fn installed_plugins_group_by_plugin_and_repository() {
        let repo = Some("github.com/acme/tools");
        let inventory = observed(vec![
            installed(HarnessId::ClaudeCode, "tools", repo, "skills/a", true),
            installed(HarnessId::ClaudeCode, "tools", repo, "agents/b.md", true),
            installed(HarnessId::Codex, "tools", repo, "skills/a", true),
            installed(
                HarnessId::ClaudeCode,
                "reviewers",
                repo,
                "agents/r.md",
                true,
            ),
            installed(HarnessId::ClaudeCode, "cloned", repo, "skills/c", false),
            installed(HarnessId::ClaudeCode, "local", None, "skills/d", true),
        ]);
        assert_eq!(
            installed_plugins(&inventory),
            [
                InstalledPlugin {
                    plugin: "reviewers".into(),
                    repository: "github.com/acme/tools".into(),
                    harnesses: vec![HarnessId::ClaudeCode],
                    members: 1,
                    ids: vec![(HarnessId::ClaudeCode, "reviewers@acme".into())],
                    claude_folder: Some(PathBuf::from("/cache/ClaudeCode/reviewers")),
                },
                InstalledPlugin {
                    plugin: "tools".into(),
                    repository: "github.com/acme/tools".into(),
                    harnesses: vec![HarnessId::ClaudeCode, HarnessId::Codex],
                    members: 2,
                    ids: vec![
                        (HarnessId::ClaudeCode, "tools@acme".into()),
                        (HarnessId::Codex, "tools@acme".into()),
                    ],
                    claude_folder: Some(PathBuf::from("/cache/ClaudeCode/tools")),
                },
            ]
        );
        assert!(installed_plugins(&PluginInventory::NotObserved).is_empty());
    }

    /// A plugin's agent provides an Agent with its bytes, or the Agent that follows it, and
    /// never a Resource of another kind with the same bytes.
    #[test]
    fn a_member_provides_only_a_resource_of_its_own_kind() {
        let repo = Some("github.com/acme/tools");
        let inventory = observed(vec![installed(
            HarnessId::ClaudeCode,
            "tools",
            repo,
            "agents/reviewer.md",
            true,
        )]);
        let targets = [target(HarnessId::ClaudeCode), target(HarnessId::Codex)];
        let decide = |kind, digest: &BundleDigest, upstream: Option<&UpstreamPlugin>| {
            plugin_targets(
                &inventory,
                &[HarnessId::ClaudeCode],
                kind,
                digest,
                upstream,
                &targets,
                &[],
            )
            .provided
            .into_iter()
            .map(|provided| provided.target_id)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            decide(ResourceKind::Agent, &digest(), None),
            ["claude-code-user"]
        );
        assert!(decide(ResourceKind::Skill, &digest(), None).is_empty());
        assert!(decide(ResourceKind::Command, &digest(), None).is_empty());
        let other = BundleDigest::try_new(format!("sha256:{}", "b".repeat(64)))
            .unwrap_or_else(|error| panic!("{error}"));
        let follows = UpstreamPlugin {
            repository: "github.com/acme/tools".into(),
            plugin: "tools".into(),
            member_path: Some("agents/reviewer.md".into()),
        };
        assert_eq!(
            decide(ResourceKind::Agent, &other, Some(&follows)),
            ["claude-code-user"],
            "an edited Agent that follows the plugin's agent"
        );
        assert!(decide(ResourceKind::Agent, &other, None).is_empty());
        assert_eq!(
            user_plugin_harnesses(&inventory, ResourceKind::Agent, &digest(), None),
            [HarnessId::ClaudeCode]
        );
        assert!(user_plugin_harnesses(&inventory, ResourceKind::Skill, &digest(), None).is_empty());
    }
}
