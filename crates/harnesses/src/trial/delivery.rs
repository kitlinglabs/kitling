//! Delivers one Revision into a trial's temporary home (docs/evals-plan.md, One trial).
//!
//! The trial uses the normal delivery code: the harness's user Target below the trial home, the
//! same render and transactional apply as a real install, and Kitling's plugin folder where the
//! spec has one. So a trial tests Kitling's per-harness translation too, and the Library head
//! never moves.

use std::path::{Path, PathBuf};

use domain::harness::HarnessId;
use domain::identifiers::TargetId;
use domain::installation::HarnessTarget;
use domain::resource::{Resource, ResourceKind, Scope};
use engine::canonical_bundle::CanonicalBundle;
use engine::ports::HarnessTargetGateway as _;

use super::Env;
use super::events::SkillUnderTest;
use crate::capability::NativeHarnessTargetGateway;
use crate::error::{HarnessError, Result};
use crate::inventory::HarnessEnvironment;
use crate::spec::PRIMARY_ROOT;
use crate::spec::registry::HarnessRegistry;
use crate::spec::resolve::resolve_root;

/// The install time a trial's delivery records: the trial home is deleted with the trial, so
/// no real time is kept.
const TRIAL_INSTALLED_AT: &str = "1970-01-01T00:00:00.000Z";

/// Where a skill landed in a trial home.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrialDelivery {
    /// The delivered skill folder.
    pub skill: SkillUnderTest,
    /// Kitling's plugin folder in the trial home, for a harness that loads skills from one.
    pub plugin_folder: Option<PathBuf>,
}

/// The harness's user configuration root below `home` (`<home>/.claude`, `<home>/.codex`).
///
/// # Errors
///
/// Returns an error when the spec's primary root doesn't resolve below `home`.
pub fn configuration_root(home: &Path, harness: HarnessId) -> Result<PathBuf> {
    let environment = HarnessEnvironment::for_home(home);
    let spec = crate::spec::spec(harness);
    spec.configuration_root(&environment)
        .map(Path::to_path_buf)
        .ok_or_else(|| HarnessError::TargetShape(home.to_path_buf()))
}

/// The user's own configuration root for `harness`, resolved from `env`.
///
/// `env` is the app's environment, read as [`HarnessEnvironment::from_current_process`] reads
/// it: below `KITLING_HARNESS_HOME` when that is set, else from the root's variable or `HOME`.
#[must_use]
pub fn user_configuration_root(harness: HarnessId, env: Env<'_>) -> Option<PathBuf> {
    let path = |name: &str| {
        env(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let root = crate::spec::spec(harness).roots.get(PRIMARY_ROOT)?;
    let resolved = path("KITLING_HARNESS_HOME").map_or_else(
        || resolve_root(root, path("HOME").as_deref(), Some(&path)),
        |home| resolve_root(root, Some(&home), None),
    );
    resolved.map(|root| root.path)
}

/// Delivers `resource` (a Skill) with `bundle` into `home` for `harness`.
///
/// # Errors
///
/// Returns an error when the harness doesn't take Skills, has no user Target, or the render or
/// apply fails.
pub fn deliver_skill(
    home: &Path,
    harness: HarnessId,
    resource: &Resource,
    bundle: &CanonicalBundle,
) -> Result<TrialDelivery> {
    let unsupported = || HarnessError::UnsupportedResourceKind {
        harness: harness.wire_value().to_owned(),
        kind: resource.kind.wire_value().to_owned(),
    };
    if resource.kind != ResourceKind::Skill {
        return Err(unsupported());
    }
    let environment = HarnessEnvironment::for_home(home);
    let spec = HarnessRegistry::current()
        .spec(harness)
        .filter(|spec| spec.supports_kind(ResourceKind::Skill))
        .ok_or_else(unsupported)?;
    let configuration = spec
        .configuration_root(&environment)
        .map(Path::to_path_buf)
        .ok_or_else(|| HarnessError::TargetShape(home.to_path_buf()))?;
    std::fs::create_dir_all(&configuration).map_err(|source| HarnessError::Io {
        path: configuration.clone(),
        source,
    })?;
    let user = spec
        .user_targets(&environment)
        .into_iter()
        .next()
        .ok_or_else(|| HarnessError::TargetShape(configuration.clone()))?;
    let id = TargetId::for_harness(spec.wire_id(), Scope::User, &user.identity)
        .map_err(|_| HarnessError::TargetShape(configuration.clone()))?;
    let target = HarnessTarget {
        id,
        harness,
        scope: Scope::User,
        label: "Eval trial".to_owned(),
        root_path: user.root_path.to_string_lossy().into_owned(),
        install_roots: user.install_roots,
        project_id: None,
        available: true,
    };
    crate::kitling_plugin::ensure(&environment, &target, ResourceKind::Skill)?;
    let gateway = NativeHarnessTargetGateway::new(environment.clone());
    let plan = gateway.render(resource, bundle, &target, None)?;
    gateway.apply(resource, bundle, &target, &plan, None, TRIAL_INSTALLED_AT)?;
    let folder = target
        .install_root(ResourceKind::Skill)
        .join(spec.skill_path(Scope::User, &resource.slug));
    let plugin_folder = spec
        .installs_into_plugin(Scope::User, ResourceKind::Skill)
        .then(|| spec.plugin_folder(&environment))
        .flatten();
    Ok(TrialDelivery {
        skill: SkillUnderTest {
            name: resource.slug.as_str().to_owned(),
            folder,
        },
        plugin_folder,
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn the_users_configuration_root_comes_from_the_given_environment() {
        let env = |name: &str| -> Option<OsString> {
            match name {
                "HOME" => Some("/Users/me".into()),
                "CODEX_HOME" => Some("/custom/codex".into()),
                _ => None,
            }
        };
        assert_eq!(
            user_configuration_root(HarnessId::Codex, &env),
            Some(PathBuf::from("/custom/codex"))
        );
        assert_eq!(
            user_configuration_root(HarnessId::ClaudeCode, &env),
            Some(PathBuf::from("/Users/me/.claude"))
        );
        let isolated = |name: &str| -> Option<OsString> {
            match name {
                "KITLING_HARNESS_HOME" => Some("/fixture".into()),
                "CODEX_HOME" => Some("/custom/codex".into()),
                _ => None,
            }
        };
        assert_eq!(
            user_configuration_root(HarnessId::Codex, &isolated),
            Some(PathBuf::from("/fixture/.codex"))
        );
        assert_eq!(user_configuration_root(HarnessId::Codex, &|_| None), None);
    }
}
