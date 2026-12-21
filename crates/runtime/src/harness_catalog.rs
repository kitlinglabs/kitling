//! The Harness catalog read model, filled from the live Harness registry, custom specs
//! included. Callers outside the core read Harness names and capabilities here, never from the
//! `harnesses` adapter.

use domain::harness::HarnessId;
use domain::resource::ResourceKind;
use engine::harness_catalog::{HarnessCatalog, HarnessCatalogEntry, RejectedHarnessSpec};
use harnesses::spec::{SpecError, registry::HarnessRegistry};

#[must_use]
pub fn current() -> HarnessCatalog {
    let registry = HarnessRegistry::current();
    HarnessCatalog {
        harnesses: registry
            .harnesses()
            .zip(registry.specs())
            .map(|(harness, spec)| HarnessCatalogEntry {
                harness,
                display_name: display_name(harness),
                install_url: install_url(harness),
                kinds: spec.kinds.clone(),
                shared_skill_folder: harnesses::inventory::shared_skill_folder(harness),
            })
            .collect(),
        rejected: registry.rejected().iter().map(rejected).collect(),
    }
}

#[must_use]
pub fn display_name(harness: HarnessId) -> &'static str {
    harnesses::spec::display_name(harness)
}

#[must_use]
pub fn install_url(harness: HarnessId) -> Option<&'static str> {
    harnesses::spec::install_url(harness)
}

/// The name the user's own Skill `slug` is delivered under in `harness` at user scope.
///
/// `prefix` is Kitling's prefix: `kitling-review`, or `review` in Kitling's own plugin (Claude
/// Code shows the prefix as the plugin's name).
#[must_use]
pub fn own_skill_name(harness: HarnessId, slug: &str, prefix: &str) -> String {
    if harnesses::spec::spec(harness).installs_into_plugin(
        domain::resource::Scope::User,
        domain::resource::ResourceKind::Skill,
    ) {
        slug.to_owned()
    } else {
        engine::plugin_name::named(prefix, slug)
    }
}

/// The name Kitling delivers `resource` under at `target`.
#[must_use]
pub fn delivered_name(
    resource: &domain::resource::Resource,
    target: &domain::installation::HarnessTarget,
) -> String {
    harnesses::delivered_name::delivered_name(resource, target)
}

/// The harnesses that read `harness`'s Skills folder at `scope` without writing it: Pi, Amp and
/// others read Codex's `~/.agents/skills`.
#[must_use]
pub fn skill_folder_readers(harness: HarnessId, scope: domain::resource::Scope) -> Vec<HarnessId> {
    harnesses::inventory::skill_folder_readers(harness, scope)
}

/// Whether `harness` runs what plugins hold under the plugin's name (`/kitling:review`,
/// `/cloudflare:agents-sdk`): a harness Kitling delivers into its own plugin.
#[must_use]
pub fn namespaces_by_plugin(harness: HarnessId) -> bool {
    installs_into_plugin(
        harness,
        domain::resource::Scope::User,
        domain::resource::ResourceKind::Skill,
    )
}

/// Whether Kitling delivers a `kind` at `scope` in `harness` into its own plugin (Claude Code
/// at user scope), which the prefix names.
#[must_use]
pub fn installs_into_plugin(
    harness: HarnessId,
    scope: domain::resource::Scope,
    kind: domain::resource::ResourceKind,
) -> bool {
    harnesses::spec::spec(harness).installs_into_plugin(scope, kind)
}

/// What a person types in `harness` to run the user's own Skill `slug` as Kitling delivers it
/// ([`own_skill_name`]); `None` when its model alone chooses Skills.
#[must_use]
pub fn own_skill_command(harness: HarnessId, slug: &str, prefix: &str) -> Option<String> {
    skill_command(harness, &own_skill_name(harness, slug, prefix), prefix)
}

/// What a person types in `harness` to run the delivered Skill `slug` by hand, `plugin` being
/// Kitling's plugin name; `None` when its model alone chooses Skills.
#[must_use]
pub fn skill_command(harness: HarnessId, slug: &str, plugin: &str) -> Option<String> {
    harnesses::spec::skill_command(harness, slug, plugin)
}

/// The harnesses Settings › Agents offers to connect to `kitling mcp`, in registry order: those
/// whose spec has an `mcp_client`.
#[must_use]
pub fn mcp_clients() -> Vec<HarnessId> {
    harnesses()
        .into_iter()
        .filter(|harness| harnesses::spec::spec(*harness).mcp_client.is_some())
        .collect()
}

/// Whether Kitling connects `harness` by editing its MCP settings file, which the person can also
/// open and paste into, rather than by running the harness's own command.
#[must_use]
pub fn mcp_uses_settings_file(harness: HarnessId) -> bool {
    harnesses::spec::spec(harness)
        .mcp_client
        .as_ref()
        .is_some_and(|client| client.connect.is_none())
}

/// What a person types in `harness` to run the Kitling MCP prompt `prompt`; `None` when it has
/// no one way to run MCP prompts.
#[must_use]
pub fn mcp_prompt_command(harness: HarnessId, prompt: &str) -> Option<String> {
    harnesses::spec::spec(harness)
        .mcp_client
        .as_ref()
        .and_then(|client| client.prompt_command.as_deref())
        .map(|template| template.replace(harnesses::spec::mcp_client::PROMPT, prompt))
}

/// What a person runs in Terminal, or pastes into the settings file, to connect `harness` to
/// `kitling mcp` by hand.
#[must_use]
pub fn mcp_setup_snippet(harness: HarnessId) -> Option<String> {
    harnesses::spec::spec(harness)
        .mcp_client
        .as_ref()
        .map(|client| client.setup_snippet(harness.wire_value()))
}

/// Where `harness`'s MCP settings file is by default, as a person reads it.
#[must_use]
pub fn mcp_default_settings_path(harness: HarnessId) -> Option<String> {
    harnesses::spec::mcp_client::default_settings_path(harnesses::spec::spec(harness))
}

/// A package a harness needs before it runs MCP servers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct McpExtension {
    pub package: &'static str,
    pub install_command: &'static str,
}

#[must_use]
pub fn mcp_extension(harness: HarnessId) -> Option<McpExtension> {
    let extension = harnesses::spec::spec(harness)
        .mcp_client
        .as_ref()?
        .extension
        .as_ref()?;
    Some(McpExtension {
        package: &extension.package,
        install_command: &extension.install,
    })
}

#[must_use]
pub fn harnesses() -> Vec<HarnessId> {
    harnesses::inventory::supported_harnesses()
}

#[must_use]
pub fn supports_kind(harness: HarnessId, kind: ResourceKind) -> bool {
    harnesses::adapter::supports_resource_kind(harness, kind)
}

#[must_use]
pub fn supports_usage(harness: HarnessId) -> bool {
    !harnesses::spec::spec(harness).usage.is_empty()
}

/// Whether `harness` leaves a Resource of `kind` the model may not invoke on its own out of the
/// list it gives the model at session start, so "only when I ask" saves its listing there.
#[must_use]
pub fn hides_without_automatic_invocation(harness: HarnessId, kind: ResourceKind) -> bool {
    harnesses::spec::spec(harness).can_deny_model_invocation(kind)
}

fn rejected(error: &SpecError) -> RejectedHarnessSpec {
    match error {
        SpecError::Io { path, .. } => RejectedHarnessSpec::Unreadable { path: path.clone() },
        SpecError::Parse { origin, message } => RejectedHarnessSpec::Parse {
            origin: origin.clone(),
            message: message.clone(),
        },
        SpecError::Invalid { id, message } => RejectedHarnessSpec::Invalid {
            id: id.clone(),
            message: message.clone(),
        },
        SpecError::DuplicateId(id) => RejectedHarnessSpec::DuplicateId(id.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_lists_every_built_in_harness_with_its_name_and_kinds() {
        let catalog = current();
        assert_eq!(
            catalog
                .ids()
                .take(HarnessId::BUILT_IN.len())
                .collect::<Vec<_>>(),
            HarnessId::BUILT_IN
        );
        for entry in &catalog.harnesses {
            assert_eq!(entry.display_name, display_name(entry.harness));
            for kind in &entry.kinds {
                assert!(supports_kind(entry.harness, *kind));
            }
        }
    }
}
