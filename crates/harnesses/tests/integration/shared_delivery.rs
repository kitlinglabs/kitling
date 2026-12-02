#![cfg(unix)]

use crate::common;

use crate::common::{files, journal_fingerprints, native_root_name, target, test_id};

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use domain::{
    harness::HarnessId,
    installation::HarnessTarget,
    resource::{
        NativeSourceRef, RepresentationFormat, Resource, ResourceFile, ResourceKind, Scope,
        SourceStatus,
    },
};
use engine::{canonical_bundle::CanonicalBundle, ports::HarnessTargetGateway};
use harnesses::{
    capability::NativeHarnessTargetGateway,
    catalog::render,
    error::HarnessError,
    fingerprint::{bundle_fingerprint, sha256},
    inventory::HarnessEnvironment,
};
use tempfile::TempDir;

const SKILL_CONTENT: &str = "# Shared skill\n\nUse the shared source.\n";
const OLD_CONTENT: &str = "# Previous shared skill\n";

#[test]
fn shared_claude_codex_policy_has_one_stable_bundle() -> Result<(), Box<dyn std::error::Error>> {
    for first in [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor] {
        let home = TempDir::new()?;
        let mut harnesses = [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor];
        if first == HarnessId::Codex {
            harnesses.reverse();
        }
        let (_, mut resource, bundle, shared) = shared_layout(home.path(), &harnesses)?;
        resource.update_invocation_policy(domain::resource::InvocationPolicy {
            allow_model_invocation: false,
            user: domain::resource::InvocationSetting::Inherit,
        })?;
        let initiating_target = target(home.path(), first)?;
        let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(home.path()));
        let plan = gateway.render(&resource, &bundle, &initiating_target, None)?;
        let receipt = gateway.apply(
            &resource,
            &bundle,
            &initiating_target,
            &plan,
            None,
            "2026-09-05T00:00:00Z",
        )?;
        assert!(
            fs::read_to_string(shared.join("SKILL.md"))?.contains("disable-model-invocation: true")
        );
        assert!(
            fs::read_to_string(shared.join("agents/openai.yaml"))?
                .contains("allow_implicit_invocation: false")
        );
        for harness in [HarnessId::ClaudeCode, HarnessId::Codex, HarnessId::Cursor] {
            let target = target(home.path(), harness)?;
            assert_eq!(
                gateway.render(&resource, &bundle, &target, None)?.changes,
                [] as [domain::installation::FileChange; 0]
            );
        }
        resource.update_invocation_policy(domain::resource::InvocationPolicy {
            allow_model_invocation: true,
            user: domain::resource::InvocationSetting::Inherit,
        })?;
        let plan = gateway.render(&resource, &bundle, &initiating_target, Some(&receipt))?;
        gateway.apply(
            &resource,
            &bundle,
            &initiating_target,
            &plan,
            Some(&receipt),
            "2026-09-05T00:01:00Z",
        )?;
        assert!(!fs::read_to_string(shared.join("SKILL.md"))?.contains("disable-model-invocation"));
        assert!(!shared.join("agents/openai.yaml").exists());
        fs::write(shared.join("SKILL.md"), "external edit")?;
        assert!(
            gateway
                .render(&resource, &bundle, &initiating_target, None)
                .is_err()
        );
        assert_eq!(
            fs::read_to_string(shared.join("SKILL.md"))?,
            "external edit"
        );
    }
    Ok(())
}

/// A Skill both Codex and Pi discovered in `~/.agents/skills` is delivered there once, rendered
/// for both: Pi's `disable-model-invocation` and Codex's `agents/openai.yaml` together, so
/// delivering through either harness leaves the other in sync.
#[test]
fn a_skill_codex_and_pi_share_in_agents_has_one_bundle_for_both()
-> Result<(), Box<dyn std::error::Error>> {
    for first in [HarnessId::Pi, HarnessId::Codex] {
        let temporary = TempDir::new()?;
        let home = fs::canonicalize(temporary.path())?;
        let shared = home.join(".agents/skills/shared-skill");
        fs::create_dir_all(&shared)?;
        fs::write(shared.join("SKILL.md"), OLD_CONTENT)?;
        // Both harnesses are configured, so both discover `~/.agents`.
        let initiating_target = target(&home, first)?;
        for harness in [HarnessId::Codex, HarnessId::Pi] {
            target(&home, harness)?;
        }
        let mut resource = resource(vec![
            source("codex-source", HarnessId::Codex, &shared, &shared),
            source("pi-source", HarnessId::Pi, &shared, &shared),
        ]);
        resource.update_invocation_policy(domain::resource::InvocationPolicy {
            allow_model_invocation: false,
            user: domain::resource::InvocationSetting::Inherit,
        })?;
        let bundle = bundle();
        let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(&home));
        let plan = gateway.render(&resource, &bundle, &initiating_target, None)?;
        assert!(
            plan.shared_source.is_some(),
            "{first:?} must deliver to the shared source"
        );
        gateway.apply(
            &resource,
            &bundle,
            &initiating_target,
            &plan,
            None,
            "2026-11-20T00:00:00Z",
        )?;
        assert!(
            fs::read_to_string(shared.join("SKILL.md"))?.contains("disable-model-invocation: true")
        );
        assert!(
            fs::read_to_string(shared.join("agents/openai.yaml"))?
                .contains("allow_implicit_invocation: false")
        );
        for harness in [HarnessId::Codex, HarnessId::Pi] {
            let target = target(&home, harness)?;
            assert!(
                gateway
                    .render(&resource, &bundle, &target, None)?
                    .changes
                    .is_empty(),
                "{harness:?} after delivering through {first:?}"
            );
        }
        assert!(!home.join(".pi/agent/skills/shared-skill").exists());
    }
    Ok(())
}

fn bundle() -> CanonicalBundle {
    files(&resource(Vec::new()), false)
}

fn resource(sources: Vec<NativeSourceRef>) -> Resource {
    let mut fields =
        common::resource(ResourceKind::Skill, "shared-skill", SKILL_CONTENT).into_fields();
    fields.sources = sources;
    Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("shared fixture Resource must be valid: {error}"))
}

fn source(id: &str, harness: HarnessId, logical: &Path, physical: &Path) -> NativeSourceRef {
    let baseline = ResourceFile {
        relative_path: "SKILL.md".to_owned(),
        digest: sha256(OLD_CONTENT),
        size: OLD_CONTENT.len() as u64,
        media_type: "text/markdown".to_owned(),
        executable: false,
    };
    NativeSourceRef {
        id: id.to_owned(),
        harness,
        scope: Scope::User,
        project_id: None,
        logical_path: logical.to_string_lossy().into_owned(),
        real_path: physical.to_string_lossy().into_owned(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: bundle_fingerprint(&[baseline]),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    }
}

fn shared_layout(
    home: &Path,
    source_harnesses: &[HarnessId],
) -> Result<(HarnessTarget, Resource, CanonicalBundle, PathBuf), Box<dyn std::error::Error>> {
    let target = target(home, HarnessId::Cursor)?;
    let shared = home.join(".agents/skills/shared-skill");
    fs::create_dir_all(&shared)?;
    fs::write(shared.join("SKILL.md"), OLD_CONTENT)?;

    let mut sources = Vec::new();
    for harness in source_harnesses {
        let alias = home
            .join(native_root_name(*harness))
            .join("skills/shared-skill");
        fs::create_dir_all(alias.parent().ok_or("alias parent missing")?)?;
        symlink("../../.agents/skills/shared-skill", &alias)?;
        sources.push(source(
            &format!("{harness:?}-source"),
            *harness,
            &alias,
            &shared,
        ));
    }
    Ok((target, resource(sources), bundle(), shared))
}

#[test]
fn existing_managed_installation_is_not_rebound_to_a_separate_shared_source()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let target = target(home.path(), HarnessId::Cursor)?;
    let mut resource = resource(Vec::new());
    let bundle = bundle();
    let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(home.path()));
    let plan = gateway.render(&resource, &bundle, &target, None)?;
    let receipt = gateway.apply(
        &resource,
        &bundle,
        &target,
        &plan,
        None,
        "2026-09-05T00:00:00Z",
    )?;
    let shared = home.path().join(".agents/skills/shared-skill");
    fs::create_dir_all(&shared)?;
    fs::write(shared.join("SKILL.md"), OLD_CONTENT)?;
    for harness in [HarnessId::Codex, HarnessId::Cursor] {
        resource.add_source(source(&format!("{harness:?}"), harness, &shared, &shared))?;
    }
    let plan = gateway.render(&resource, &bundle, &target, Some(&receipt))?;
    assert!(plan.shared_source.is_none());
    assert_eq!(plan.changes, [] as [domain::installation::FileChange; 0]);
    assert_eq!(fs::read(shared.join("SKILL.md"))?, OLD_CONTENT.as_bytes());
    let mut wrong_receipt = receipt.clone();
    wrong_receipt.harness = HarnessId::ClaudeCode;
    assert!(matches!(
        gateway.render(&resource, &bundle, &target, Some(&wrong_receipt)),
        Err(HarnessError::ReceiptTargetMismatch)
    ));
    wrong_receipt = receipt.clone();
    wrong_receipt.scope = Scope::Project;
    assert!(matches!(
        gateway.render(&resource, &bundle, &target, Some(&wrong_receipt)),
        Err(HarnessError::ReceiptTargetMismatch)
    ));
    wrong_receipt = receipt;
    wrong_receipt.resource_id = test_id("another-resource");
    assert!(matches!(
        gateway.render(&resource, &bundle, &target, Some(&wrong_receipt)),
        Err(HarnessError::ReceiptTargetMismatch)
    ));
    Ok(())
}

#[test]
fn shared_gateway_updates_one_physical_source_and_preserves_alias()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let (target, resource, bundle, shared) = shared_layout(home.path(), &[HarnessId::Cursor])?;
    let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(home.path()));

    let plan = gateway.render(&resource, &bundle, &target, None)?;
    assert!(
        plan.shared_source.is_some(),
        "linked source should use shared delivery"
    );
    assert!(
        !plan.changes.is_empty(),
        "old baseline should require an update"
    );
    let receipt = gateway.apply(
        &resource,
        &bundle,
        &target,
        &plan,
        None,
        "2026-09-05T00:00:00Z",
    )?;

    let expected = render(&resource, &bundle, &target)?;
    assert_eq!(
        fs::read(shared.join("SKILL.md"))?,
        expected.files[0].content
    );
    let alias = home.path().join(".cursor/skills/shared-skill");
    assert!(fs::symlink_metadata(&alias)?.file_type().is_symlink());

    // An existing receipt for the shared physical source must keep shared delivery.
    let alias_plan = gateway.render(&resource, &bundle, &target, Some(&receipt))?;
    assert!(alias_plan.shared_source.is_some());
    assert_eq!(
        alias_plan.changes,
        [] as [domain::installation::FileChange; 0]
    );

    let no_op = gateway.render(&resource, &bundle, &target, None)?;
    assert!(
        no_op.changes.is_empty(),
        "matching shared bytes should clear the plan"
    );
    Ok(())
}

#[test]
fn shared_gateway_rejects_external_edit_after_review() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let (target, resource, bundle, shared) = shared_layout(home.path(), &[HarnessId::Cursor])?;
    let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(home.path()));
    let plan = gateway.render(&resource, &bundle, &target, None)?;

    let external = b"# External edit\n";
    fs::write(shared.join("SKILL.md"), external)?;
    let error = gateway
        .apply(
            &resource,
            &bundle,
            &target,
            &plan,
            None,
            "2026-09-05T00:00:00Z",
        )
        .err()
        .ok_or("external bytes must invalidate the reviewed plan")?;
    assert!(matches!(error, HarnessError::SourceChanged(_)));
    assert_eq!(fs::read(shared.join("SKILL.md"))?, external);
    Ok(())
}

#[test]
fn shared_gateway_rejects_broken_or_retargeted_alias_without_writing()
-> Result<(), Box<dyn std::error::Error>> {
    for retarget in [
        PathBuf::from("../../.agents/skills/missing-skill"),
        PathBuf::from("../../.agents/skills/other-skill"),
    ] {
        let home = TempDir::new()?;
        let (target, resource, bundle, shared) = shared_layout(home.path(), &[HarnessId::Cursor])?;
        let alias = home.path().join(".cursor/skills/shared-skill");
        fs::remove_file(&alias)?;
        if retarget.ends_with("other-skill") {
            fs::create_dir_all(home.path().join(".agents/skills/other-skill"))?;
        }
        symlink(&retarget, &alias)?;
        let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(home.path()));
        assert!(gateway.render(&resource, &bundle, &target, None).is_err());
        assert_eq!(fs::read(shared.join("SKILL.md"))?, OLD_CONTENT.as_bytes());
    }
    Ok(())
}

#[test]
fn shared_gateway_recovers_a_quarantined_source_with_broken_aliases()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let (target, resource, bundle, shared) = shared_layout(home.path(), &[HarnessId::Cursor])?;
    let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(home.path()));
    let plan = gateway.render(&resource, &bundle, &target, None)?;
    let parent = shared.parent().ok_or("missing shared parent")?;
    let stage_name = ".shared-skill.kitling-00000000-0000-4000-8000-000000000120.stage";
    let backup_name = ".shared-skill.kitling-00000000-0000-4000-8000-000000000120.backup";
    let journal =
        parent.join(".shared-skill.kitling-00000000-0000-4000-8000-000000000120.journal.json");
    fs::create_dir(parent.join(stage_name))?;
    fs::write(parent.join(stage_name).join("SKILL.md"), "staged bytes")?;
    let fingerprints = journal_fingerprints(parent, &shared, &parent.join(stage_name), &shared)?;
    fs::rename(&shared, parent.join(backup_name))?;
    fs::write(
        &journal,
        serde_json::to_vec(&serde_json::json!({
            "artifactName": "shared-skill", "stageName": stage_name, "backupName": backup_name,
            "hadCurrent": true, "directory": true, "phase": "staged",
            "fingerprints": fingerprints
        }))?,
    )?;
    assert!(
        gateway
            .inspect_install_recovery(&resource, &bundle, &target, &plan)
            .is_ok()
    );
    assert_eq!(
        gateway.recover_install_transactions(&resource, &bundle, &target)?,
        1
    );
    assert_eq!(fs::read_to_string(shared.join("SKILL.md"))?, OLD_CONTENT);
    assert!(home.path().join(".cursor/skills/shared-skill").is_symlink());
    assert!(!journal.exists());
    Ok(())
}

/// A Project's shared Skill folder is checked before anything is written: a plan made while
/// it was inside the Project is refused once `.agents` links out, and the files it now leads
/// to are left as they were.
#[test]
fn a_project_shared_folder_that_links_out_is_refused_before_writing()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let home = temporary.path().join("home");
    let project = temporary.path().join("project");
    fs::create_dir_all(&home)?;
    fs::create_dir_all(&project)?;
    let project = project.canonicalize()?;
    let shared = project.join(".agents/skills/shared-skill");
    fs::create_dir_all(&shared)?;
    fs::write(shared.join("SKILL.md"), OLD_CONTENT)?;
    let alias = project.join(".cursor/skills/shared-skill");
    fs::create_dir_all(alias.parent().ok_or("alias parent")?)?;
    symlink("../../.agents/skills/shared-skill", &alias)?;
    let mut cursor = source("cursor-source", HarnessId::Cursor, &alias, &shared);
    cursor.scope = Scope::Project;
    cursor.project_id = Some("project-1".to_owned());
    let resource = resource(vec![cursor]);
    let bundle = bundle();
    let root = project.to_string_lossy().into_owned();
    let target = HarnessTarget {
        id: test_id("cursor:project:project-1"),
        harness: HarnessId::Cursor,
        scope: Scope::Project,
        label: "Project · Cursor".to_owned(),
        root_path: root.clone(),
        install_roots: domain::installation::ResourceInstallRoots {
            skill: Some(root),
            ..domain::installation::ResourceInstallRoots::default()
        },
        project_id: Some("project-1".to_owned()),
        available: true,
    };
    let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(&home));
    let plan = gateway.render(&resource, &bundle, &target, None)?;
    assert!(plan.shared_source.is_some(), "the shared folder is used");

    let outside = temporary.path().join("outside");
    fs::rename(project.join(".agents"), &outside)?;
    symlink(&outside, project.join(".agents"))?;
    assert!(
        gateway
            .apply(
                &resource,
                &bundle,
                &target,
                &plan,
                None,
                "2026-11-06T00:00:00Z"
            )
            .is_err()
    );
    assert_eq!(
        fs::read(outside.join("skills/shared-skill/SKILL.md"))?,
        OLD_CONTENT.as_bytes(),
        "nothing outside the Project was written"
    );
    Ok(())
}
