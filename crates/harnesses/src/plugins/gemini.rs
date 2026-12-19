//! Gemini CLI's extensions (checked 2026-12-07 against gemini-cli `main`:
//! `packages/cli/src/config/extension-manager.ts`, `extensions/extensionEnablement.ts`,
//! `packages/core/src/skills/skillManager.ts`).
//!
//! An extension is a folder in `~/.gemini/extensions/<name>/` with a `gemini-extension.json`
//! (its `name`), and its skills in `skills/<skill>/SKILL.md`. A folder ending `.lock` is an
//! install in progress. A linked extension (`.gemini-extension-install.json` `type: "link"`)
//! loads from its source folder outside the extensions folder, which Kitling never reads, so it
//! provides nothing.
//!
//! Extensions are on by default. `extensions/extension-enablement.json` holds, per extension
//! name, `overrides`: folder rules (`/path/*`, `!/path/*` to turn it off), the last rule matching
//! the folder Gemini runs in winning. Kitling counts an extension as loaded at user scope only
//! when it is on in the home folder and in every trusted Project, so a folder that turns it off
//! never makes a Target provided.
//!
//! One skill is turned off by name in the user's `settings.json`, `skills.disabled` (bare skill
//! names, compared without case). Gemini gives extensions no install record Kitling can follow
//! (no marketplace, no commit), so they are never brought into the Library.

use super::{
    HarnessPlugins, InstallScope, MAX_PLUGINS, MAX_SKILL_RULES, PluginId, PluginRecords,
    RecordedInstall, SkillRule, SkillRules, read_record, real_subfolders,
};
use domain::library::Project;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

const EXTENSION_CONFIG: &str = "gemini-extension.json";
const INSTALL_METADATA: &str = ".gemini-extension-install.json";
const ENABLEMENT: &str = "extension-enablement.json";
const INSTALL_LOCK_SUFFIX: &str = ".lock";
/// The marketplace part Kitling gives every extension's id: Gemini has none.
pub(super) const MARKETPLACE: &str = "gemini-extensions";

#[expect(
    clippy::unnecessary_wraps,
    reason = "the reader signature is shared with readers whose format can be unreadable"
)]
pub(super) fn read(plugins: &HarnessPlugins, projects: &[Project]) -> Option<PluginRecords> {
    let enablement = read_record(&plugins.cache.join(ENABLEMENT))
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    let home = plugins.root.parent();
    let mut installs = Vec::new();
    let mut user = BTreeMap::new();
    for folder in real_subfolders(&plugins.cache, MAX_PLUGINS) {
        let Some(folder_name) = folder.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if folder_name.ends_with(INSTALL_LOCK_SUFFIX) || linked(&folder) {
            continue;
        }
        let name = extension_name(&folder).unwrap_or_else(|| folder_name.to_owned());
        let id = PluginId {
            name: name.clone(),
            marketplace: MARKETPLACE.to_owned(),
        };
        let rules = overrides(enablement.as_ref(), &name);
        let on = home
            .into_iter()
            .chain(projects.iter().map(|project| Path::new(&project.path)))
            .all(|path| enabled_in(&rules, path));
        user.insert(id.clone(), on);
        installs.push(RecordedInstall {
            id,
            scope: InstallScope::User,
            install_paths: vec![folder],
            commit: None,
            version: None,
            owner: None,
            unconfirmed_cache: None,
        });
    }
    let disabled = read_record(&plugins.path(&plugins.spec.user_settings))
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map_or_default(|settings| disabled_skills(&settings));
    Some(PluginRecords {
        installs,
        user,
        skill_rules: Some(SkillRules {
            rules: disabled,
            namespaced: false,
        }),
        ..PluginRecords::default()
    })
}

fn linked(folder: &Path) -> bool {
    read_record(&folder.join(INSTALL_METADATA))
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|metadata| metadata.get("type").and_then(Value::as_str) == Some("link"))
}

fn extension_name(folder: &Path) -> Option<String> {
    let bytes = read_record(&folder.join(EXTENSION_CONFIG)).ok().flatten()?;
    let config = serde_json::from_slice::<Value>(&bytes).ok()?;
    config
        .get("name")?
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

fn overrides(enablement: Option<&Value>, name: &str) -> Vec<String> {
    enablement
        .and_then(|enablement| enablement.get(name))
        .and_then(|extension| extension.get("overrides"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(MAX_SKILL_RULES)
        .map(str::to_owned)
        .collect()
}

/// Whether an extension with these `overrides` is on when Gemini runs in `folder`: on unless
/// the last rule matching the folder turns it off.
fn enabled_in(overrides: &[String], folder: &Path) -> bool {
    let mut path = folder.to_string_lossy().replace('\\', "/");
    if !path.starts_with('/') {
        path.insert(0, '/');
    }
    if !path.ends_with('/') {
        path.push('/');
    }
    let mut enabled = true;
    for rule in overrides {
        let (disable, pattern) = rule
            .strip_prefix('!')
            .map_or((false, rule.as_str()), |pattern| (true, pattern));
        if glob_matches(pattern, &path) {
            enabled = !disable;
        }
    }
    enabled
}

/// Gemini's folder rule match: the whole of `text`, where `*` matches anything and a `/` just
/// before a `*` may be left out with it (its regex is `(/?)\*` → `($1.*)?`).
fn glob_matches(pattern: &str, text: &str) -> bool {
    let Some(star) = pattern.find('*') else {
        return pattern == text;
    };
    let (literal, rest) = (&pattern[..star], &pattern[star + 1..]);
    let (required, slash) = literal
        .strip_suffix('/')
        .map_or((literal, false), |required| (required, true));
    let Some(after) = text.strip_prefix(required) else {
        return false;
    };
    if glob_matches(rest, after) {
        return true;
    }
    let group = if slash {
        after.strip_prefix('/')
    } else {
        Some(after)
    };
    group.is_some_and(|group| {
        group
            .char_indices()
            .map(|(index, _)| index)
            .chain([group.len()])
            .any(|index| glob_matches(rest, &group[index..]))
    })
}

fn disabled_skills(settings: &Value) -> Vec<SkillRule> {
    settings
        .pointer("/skills/disabled")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_rules_match_as_gemini_does() {
        let home = Path::new("/Users/ada");
        let rules = |rules: &[&str]| {
            rules
                .iter()
                .map(|rule| (*rule).to_owned())
                .collect::<Vec<_>>()
        };
        assert!(enabled_in(&[], home), "on by default");
        assert!(!enabled_in(&rules(&["!/Users/ada/*"]), home));
        assert!(
            !enabled_in(&rules(&["!/Users/ada/*"]), Path::new("/Users/ada/work/app")),
            "a rule with * covers the folders below"
        );
        assert!(
            enabled_in(&rules(&["!/Users/ada/work/"]), home),
            "another folder's rule"
        );
        assert!(
            enabled_in(&rules(&["!/Users/*", "/Users/ada/*"]), home),
            "the last matching rule wins"
        );
        assert!(
            !enabled_in(&rules(&["!/Users/ada/"]), home),
            "the folder itself"
        );
    }
}
