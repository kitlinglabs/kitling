//! The rule for the name of Kitling's own plugin in each harness.

pub const MAX_PLUGIN_NAME: usize = 40;

/// Kitling's prefix, and its plugin's name, unless the user chooses another.
pub const DEFAULT_PREFIX: &str = "kitling";

/// Whether `name` can name Kitling's plugin.
///
/// A lowercase ASCII letter, then lowercase letters, digits, or single `-` between them, at most
/// [`MAX_PLUGIN_NAME`] characters. It becomes a folder name and the namespace the model sees
/// (`moonpay:review`).
#[must_use]
pub fn valid_plugin_name(name: &str) -> bool {
    name.len() <= MAX_PLUGIN_NAME
        && name.starts_with(|character: char| character.is_ascii_lowercase())
        && !name.ends_with('-')
        && !name.contains("--")
        && name.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        })
}

/// `<namespace>-<slug>`, or the slug alone when it already is the namespace (Kitling's own
/// `kitling` skill stays `kitling`).
#[must_use]
pub fn named(namespace: &str, slug: &str) -> String {
    if slug == namespace {
        slug.to_owned()
    } else {
        format!("{namespace}-{slug}")
    }
}

/// A plugin member's delivered name at every user Target: `<plugin>-<slug>`.
///
/// `None` for an item of the user's own, or a plugin whose name is not a plain name.
#[must_use]
pub fn plugin_item_name(resource: &domain::resource::Resource) -> Option<String> {
    member_name(resource.plugin(), resource.slug.as_str())
}

/// [`plugin_item_name`] from the member's `plugin` and `slug` alone, as a list row has them.
#[must_use]
pub fn member_name(plugin: Option<&str>, slug: &str) -> Option<String> {
    plugin
        .filter(|plugin| valid_plugin_name(plugin))
        .map(|plugin| named(plugin, slug))
}

/// Whether a copy named `name` can be Kitling's delivery of `resource` whatever the prefix: its
/// slug, or its plugin item name.
#[must_use]
pub fn answers_to(resource: &domain::resource::Resource, name: &str) -> bool {
    resource.slug.as_str() == name || plugin_item_name(resource).is_some_and(|named| named == name)
}

/// Why a plugin name cannot be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PluginNameProblem {
    NotPlain,
    Taken,
    /// A plugin Claude Code has installed, or a skills-folder plugin, already has the name: its
    /// skills would show beside Kitling's under one namespace.
    Plugin,
}
