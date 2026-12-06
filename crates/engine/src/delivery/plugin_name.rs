//! The rule for the name of Kitling's own plugin in each harness.

pub const MAX_PLUGIN_NAME: usize = 40;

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

/// Why a plugin name cannot be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PluginNameProblem {
    NotPlain,
    Taken,
}
