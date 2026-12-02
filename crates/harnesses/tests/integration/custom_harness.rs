//! End to end: a user-defined Harness spec is loaded, discovered, rendered, and installed.
//!
//! This test installs the process-wide Harness registry, so it lives in its own test binary.

use crate::common::{files, resource};

use std::fs;
use std::path::Path;

use domain::portable_package::PortablePackageV5;
use domain::{
    harness::HarnessId,
    resource::{ResourceKind, Scope},
};
use harnesses::spec::registry::HarnessRegistry;
use harnesses::{
    catalog::render,
    inventory::{HarnessEnvironment, apply_harness_inventory},
    workflow::{TargetObservation, apply_install, inspect_installation, plan_install},
};
use tempfile::TempDir;

/// A complete user spec: one skill surface below `~/.acme`.
const ACME_SPEC: &str = r#"
id = "custom:acme"
name = "Acme Agent"
kinds = ["skill"]

[roots.config]
default = ["~/.acme"]

[user]
discover = [{ root = "config" }]
watch = [{ root = "config" }]
default_layout = "native"

[[user.targets]]
identity = "user"
root = "config"

[project]
config_dirs = [".acme"]
removal_roots = [".acme"]
layouts = [{ layout = "native", prefix = ".acme" }]

[layouts.native]
skills = "skills"

[skill]
paths = { user = "skills/{slug}", project = ".acme/skills/{slug}" }
"#;

fn install_registry(spec_dir: &Path) -> &'static HarnessRegistry {
    fs::write(spec_dir.join("acme.toml"), ACME_SPEC)
        .unwrap_or_else(|error| panic!("write spec: {error}"));
    fs::write(spec_dir.join("broken.toml"), "id = [")
        .unwrap_or_else(|error| panic!("write broken spec: {error}"));
    HarnessRegistry::load(spec_dir).install()
}

#[test]
fn a_custom_spec_is_discovered_rendered_and_installed_into_a_home()
-> Result<(), Box<dyn std::error::Error>> {
    let spec_dir = TempDir::new()?;
    let registry = install_registry(spec_dir.path());
    let acme = HarnessId::user_defined("custom:acme")?;
    assert!(registry.harnesses().any(|harness| harness == acme));
    assert_eq!(registry.rejected().len(), 1, "the broken file is reported");
    assert!(harnesses::inventory::supported_harnesses().contains(&acme));
    assert_eq!(harnesses::spec::display_name(acme), "Acme Agent");

    let home = TempDir::new()?;
    fs::create_dir_all(home.path().join(".acme"))?;
    let environment = HarnessEnvironment::for_home(home.path());
    assert_eq!(
        environment.configuration_root(acme),
        Some(home.path().join(".acme").as_path())
    );

    let mut snapshot = PortablePackageV5::default().into_library_snapshot();
    apply_harness_inventory(&mut snapshot, &environment);
    let target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == acme && target.scope == Scope::User)
        .ok_or("the custom Harness target was not discovered")?
        .clone();
    assert!(target.available);
    assert!(target.id.as_str().starts_with("custom:acme:user"));
    assert!(
        snapshot
            .harnesses
            .iter()
            .any(|summary| summary.harness == acme && summary.name == "Acme Agent")
    );

    let resource = resource(
        ResourceKind::Skill,
        "acme-review",
        "# Acme Review\n\nCheck every change.\n",
    );
    let files = files(&resource, false);
    let rendered = render(&resource, &files, &target)?;
    assert!(rendered.directory);
    assert_eq!(rendered.primary_relative_path, "SKILL.md");

    let plan = plan_install(&resource, &files, &target, None)?;
    assert_eq!(plan.harness, acme);
    let receipt = apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-09-26T00:00:00.000Z",
    )?;
    let installed = home.path().join(".acme/skills/acme-review/SKILL.md");
    assert!(fs::read_to_string(&installed)?.contains("Check every change."));
    assert_eq!(
        inspect_installation(&target, &receipt)?,
        TargetObservation::InSync
    );
    Ok(())
}

#[test]
fn an_unknown_harness_in_a_portable_package_decodes_and_round_trips()
-> Result<(), Box<dyn std::error::Error>> {
    let package = serde_json::json!({
        "schemaVersion": 5,
        "resources": [],
        "projects": [],
        "targets": [],
        "installations": [],
        "history": [],
        "harnesses": []
    });
    domain::portable_package::PortablePackageV5::decode(package)?;

    let unknown: HarnessId = serde_json::from_str("\"future-harness\"")?;
    assert!(!unknown.is_built_in());
    assert_eq!(harnesses::spec::display_name(unknown), "future-harness");
    assert_eq!(
        harnesses::spec::spec(unknown).kinds,
        [] as [domain::resource::ResourceKind; 0]
    );
    assert_eq!(serde_json::to_string(&unknown)?, "\"future-harness\"");
    Ok(())
}
