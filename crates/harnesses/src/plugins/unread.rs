//! Plugins of harnesses whose plugin skills Kitling can't read yet, only counted, so Settings ›
//! Harnesses can say so under the harness while it has some. A spec's `unread_plugins` says where
//! they are and how they are counted.

use crate::inventory::HarnessEnvironment;
use crate::spec::{UnreadPluginsCount, UnreadPluginsSpec, spec};
use domain::harness::HarnessId;
use std::path::{Path, PathBuf};

use super::{MAX_PLUGINS, is_real_folder, read_record, real_subfolders};

/// Where `harness` keeps the plugins Kitling only counts, and how they are counted. `None` for a
/// harness without any.
fn location(
    environment: &HarnessEnvironment,
    harness: HarnessId,
) -> Option<(PathBuf, UnreadPluginsCount)> {
    let spec = spec(harness);
    let UnreadPluginsSpec { path, count } = spec.unread_plugins.as_ref()?;
    let config = environment.root(&spec.id, "config")?;
    Some((config.join(path), *count))
}

/// How many plugins `harness` has whose skills Kitling can't read: `None` for a harness whose
/// plugins Kitling reads, or has none of.
pub(super) fn count(environment: &HarnessEnvironment, harness: HarnessId) -> Option<usize> {
    let (location, count) = location(environment, harness)?;
    let count = match count {
        UnreadPluginsCount::SettingsPackages => settings_packages(&location),
        UnreadPluginsCount::Folders => real_subfolders(&location, MAX_PLUGINS).len(),
        UnreadPluginsCount::FoldersOfFolders => real_subfolders(&location, MAX_PLUGINS)
            .iter()
            .map(|kind| real_subfolders(kind, MAX_PLUGINS).len())
            .sum(),
    };
    (count > 0).then_some(count)
}

fn settings_packages(settings: &Path) -> usize {
    read_record(settings)
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|settings| Some(settings.get("packages")?.as_array()?.len()))
        .unwrap_or_default()
}

/// The paths to watch for `harness`'s counted plugins.
pub(super) fn watched_paths(environment: &HarnessEnvironment, harness: HarnessId) -> Vec<PathBuf> {
    location(environment, harness)
        .map(|(location, _)| location)
        .into_iter()
        .collect()
}

/// The paths whose stamps change when one of `harness`'s counted plugins comes or goes: a
/// folder's stamp leaves out its entries, so each plugin's folder is listed.
pub(super) fn stamped_paths(environment: &HarnessEnvironment, harness: HarnessId) -> Vec<PathBuf> {
    let Some((location, count)) = location(environment, harness) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    match count {
        UnreadPluginsCount::SettingsPackages => {}
        UnreadPluginsCount::Folders | UnreadPluginsCount::FoldersOfFolders => {
            if is_real_folder(&location) {
                for folder in real_subfolders(&location, MAX_PLUGINS) {
                    if count == UnreadPluginsCount::FoldersOfFolders {
                        paths.extend(real_subfolders(&folder, MAX_PLUGINS));
                    }
                    paths.push(folder);
                }
            }
        }
    }
    paths.push(location);
    paths
}
