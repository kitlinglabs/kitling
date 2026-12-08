//! Plugins of harnesses whose plugin skills Kitling can't read yet, only counted, so Settings ›
//! Harnesses can say so under the harness while it has some.
//!
//! Checked 2026-12-07 against each harness's command line in a throwaway home:
//! - Pi (0.78.1): `pi install` lists each package in `packages` in its `settings.json`; a package
//!   may add skills.
//! - Kiro (3.8.2): `kiro-cli powers install` keeps each power in `powers/installed/<name>/`.
//! - Cline (3.0.76): `cline plugin install` keeps each plugin in
//!   `plugins/_installed/<kind>/<slug>-<hash>/`.

use crate::inventory::HarnessEnvironment;
use domain::harness::HarnessId;
use std::path::{Path, PathBuf};

use super::{MAX_PLUGINS, is_real_folder, read_record, real_subfolders};

/// Where `harness` keeps the plugins Kitling only counts: Pi's settings file, Kiro's installed
/// powers, or Cline's installed plugins. `None` for any other harness.
fn location(environment: &HarnessEnvironment, harness: HarnessId) -> Option<PathBuf> {
    let config = environment.root(&crate::spec::spec(harness).id, "config")?;
    match harness {
        HarnessId::Pi => Some(config.join("settings.json")),
        HarnessId::Kiro => Some(config.join("powers/installed")),
        HarnessId::Cline => Some(config.join("plugins/_installed")),
        _ => None,
    }
}

/// How many plugins `harness` has whose skills Kitling can't read: `None` for a harness whose
/// plugins Kitling reads, or has none of.
pub(super) fn count(environment: &HarnessEnvironment, harness: HarnessId) -> Option<usize> {
    let location = location(environment, harness)?;
    let count = match harness {
        HarnessId::Pi => pi_packages(&location),
        HarnessId::Kiro => real_subfolders(&location, MAX_PLUGINS).len(),
        HarnessId::Cline => real_subfolders(&location, MAX_PLUGINS)
            .iter()
            .map(|kind| real_subfolders(kind, MAX_PLUGINS).len())
            .sum(),
        _ => 0,
    };
    (count > 0).then_some(count)
}

fn pi_packages(settings: &Path) -> usize {
    read_record(settings)
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|settings| Some(settings.get("packages")?.as_array()?.len()))
        .unwrap_or_default()
}

/// The paths to watch for `harness`'s counted plugins.
pub(super) fn watched_paths(environment: &HarnessEnvironment, harness: HarnessId) -> Vec<PathBuf> {
    location(environment, harness).into_iter().collect()
}

/// The paths whose stamps change when one of `harness`'s counted plugins comes or goes: a
/// folder's stamp leaves out its entries, so each plugin's folder is listed.
pub(super) fn stamped_paths(environment: &HarnessEnvironment, harness: HarnessId) -> Vec<PathBuf> {
    let Some(location) = location(environment, harness) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    if harness != HarnessId::Pi && is_real_folder(&location) {
        for folder in real_subfolders(&location, MAX_PLUGINS) {
            if harness == HarnessId::Cline {
                paths.extend(real_subfolders(&folder, MAX_PLUGINS));
            }
            paths.push(folder);
        }
    }
    paths.push(location);
    paths
}
