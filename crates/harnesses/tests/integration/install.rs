//! Tracked install workflows: render, preview, apply, drift, and the safety checks before writing.

use crate::common;

use crate::common::{files, resource, target};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(unix)]
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use domain::{
    harness::HarnessId,
    installation::{InstallationReceipt, InstallationStatus},
    resource::{
        NativeSourceRef, RepresentationFormat, Resource, ResourceKind, Scope, SourceStatus,
    },
};
use engine::{
    canonical_bundle::{CanonicalBundle, CanonicalBundleFile},
    ports::HarnessTargetGateway,
    target_application::{TargetPresence, TargetRepresentation},
};
use harnesses::{
    adapter::observe_runtime_catalog,
    capability::NativeHarnessTargetGateway,
    catalog::render,
    error::HarnessError,
    inventory::HarnessEnvironment,
    runtime::{
        HarnessRuntimeEvidence, RuntimeCapabilitiesEvidence, RuntimeProbeLimits,
        RuntimeVersionEvidence,
    },
    workflow::{
        TargetObservation, apply_install, inspect_install_plan, inspect_installation, plan_install,
    },
};
use tempfile::TempDir;

/// Asserts `result` refused to reach through a link that leads out of the Project.
#[track_caller]
fn escapes_the_project<T: std::fmt::Debug>(result: &Result<T, HarnessError>) {
    assert!(
        matches!(result, Err(HarnessError::PathEscapesRoot { .. })),
        "{result:?}"
    );
}

fn compiles_previews_applies_and_reports_drift(
    harness: HarnessId,
) -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), harness)?;
    let slug = format!("{}-workflow", harness.wire_value());
    let resource = resource(ResourceKind::Skill, &slug, "# Harness Workflow\n");
    let files = files(&resource, false);

    let compiled = render(&resource, &files, &target)?;
    assert!(
        compiled.directory,
        "{harness:?} skill must compile as a bundle"
    );
    let expected_file_count = if harness == HarnessId::Codex { 2 } else { 1 };
    assert_eq!(
        compiled.files.len(),
        expected_file_count,
        "{harness:?} compile fixture"
    );
    assert_eq!(compiled.primary_relative_path, "SKILL.md");

    let preview = plan_install(&resource, &files, &target, None)?;
    assert_eq!(preview.harness, harness);
    assert_eq!(
        preview.changes.len(),
        expected_file_count,
        "{harness:?} preview fixture"
    );
    assert_eq!(
        inspect_install_plan(&resource, &files, &target, &preview)?,
        TargetObservation::Missing,
        "{harness:?} preview must remain read-only"
    );

    let installed = apply_install(
        &resource,
        &files,
        &target,
        &preview,
        None,
        "2026-08-12T00:00:00.000Z",
    )?;
    assert_eq!(
        inspect_installation(&target, &installed)?,
        TargetObservation::InSync,
        "{harness:?} apply fixture"
    );

    let entrypoint = PathBuf::from(&installed.absolute_path);
    fs::write(&entrypoint, "native drift must survive")?;
    assert_eq!(
        inspect_installation(&target, &installed)?,
        TargetObservation::Modified,
        "{harness:?} drift fixture"
    );
    let error = apply_install(
        &resource,
        &files,
        &target,
        &preview,
        None,
        "2026-08-12T00:01:00.000Z",
    )
    .err()
    .ok_or("expected drift to invalidate the reviewed preview")?;
    assert!(matches!(error, HarnessError::TargetChanged(_)));
    assert_eq!(fs::read_to_string(entrypoint)?, "native drift must survive");
    Ok(())
}

macro_rules! in_every_harness {
    ($($name:ident: $harness:ident,)+) => {
        mod every_harness_compiles_previews_applies_and_reports_drift {
            use domain::harness::HarnessId;

            $(
                #[test]
                fn $name() -> Result<(), Box<dyn std::error::Error>> {
                    super::compiles_previews_applies_and_reports_drift(HarnessId::$harness)
                }
            )+

            #[test]
            fn every_built_in_harness_is_listed() {
                assert_eq!([$(HarnessId::$harness),+], HarnessId::BUILT_IN);
            }
        }
    };
}

in_every_harness! {
    claude_code: ClaudeCode,
    codex: Codex,
    cursor: Cursor,
    opencode: OpenCode,
    deepseek: DeepSeek,
    pi: Pi,
    antigravity: Antigravity,
    omp: Omp,
    gemini: Gemini,
    copilot: Copilot,
    cline: Cline,
    kiro: Kiro,
    amp: Amp,
}

#[test]
fn codex_and_pi_deliver_skills_to_separate_folders() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let resource = resource(ResourceKind::Skill, "shared-review", "# Shared review\n");
    let files = files(&resource, false);
    let home = temporary
        .path()
        .to_str()
        .ok_or("temporary root is not UTF-8")?
        .to_owned();

    let mut installed = Vec::new();
    for harness in [HarnessId::Codex, HarnessId::Pi] {
        let mut target = target(temporary.path(), harness)?;
        // As inventory resolves Codex's `install = { skill = "home" }`; Pi installs below its root.
        if harness == HarnessId::Codex {
            target.install_roots.skill = Some(home.clone());
        }
        let preview = plan_install(&resource, &files, &target, None)?;
        let receipt = apply_install(
            &resource,
            &files,
            &target,
            &preview,
            None,
            "2026-11-20T00:00:00.000Z",
        )?;
        installed.push((target, receipt));
    }
    for (target, receipt) in &installed {
        assert_eq!(
            inspect_installation(target, receipt)?,
            TargetObservation::InSync,
            "{:?} after both deliveries",
            target.harness
        );
    }
    assert!(
        PathBuf::from(&installed[0].1.absolute_path)
            .starts_with(temporary.path().join(".agents/skills/shared-review"))
    );
    assert_eq!(
        PathBuf::from(&installed[1].1.absolute_path),
        temporary
            .path()
            .join(".pi/agent/skills/shared-review/SKILL.md")
    );
    Ok(())
}

#[test]
fn pi_commands_install_as_native_prompt_templates() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Pi)?;
    let resource = resource(
        ResourceKind::Command,
        "ship-it",
        "Ship $1 with notes: $ARGUMENTS\n",
    );
    let files = files(&resource, false);
    let preview = plan_install(&resource, &files, &target, None)?;
    let receipt = apply_install(
        &resource,
        &files,
        &target,
        &preview,
        None,
        "2026-11-20T00:00:00.000Z",
    )?;
    let written = PathBuf::from(&receipt.absolute_path);
    assert_eq!(
        written,
        temporary.path().join(".pi/agent/prompts/ship-it.md")
    );
    let content = fs::read_to_string(written)?;
    assert!(content.starts_with("---\ndescription: "), "{content}");
    assert!(
        content.contains("Ship $1 with notes: $ARGUMENTS"),
        "{content}"
    );
    Ok(())
}

#[test]
fn large_skill_bundle_can_be_previewed_applied_and_inspected()
-> Result<(), Box<dyn std::error::Error>> {
    const FILE_COUNT: usize = 322;
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::ClaudeCode)?;
    let resource = resource(ResourceKind::Skill, "large-skill", "# Large skill\n");
    let mut bundle_files = vec![CanonicalBundleFile {
        relative_path: resource.entrypoint_path.clone(),
        content: resource.entrypoint_content.as_bytes().to_vec(),
        executable: false,
        media_type: "text/markdown".to_owned(),
    }];
    bundle_files.extend((1..FILE_COUNT).map(|index| CanonicalBundleFile {
        relative_path: format!("support/{index:03}.md"),
        content: format!("support file {index}\n").into_bytes(),
        executable: false,
        media_type: "text/markdown".to_owned(),
    }));
    let bundle = CanonicalBundle::from_verified_files(bundle_files)?;
    let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(temporary.path()));

    let preview = gateway.render_preview(&resource, &bundle, &target, None)?;
    assert_eq!(preview.files.len(), FILE_COUNT);
    let plan = gateway.render(&resource, &bundle, &target, None)?;
    assert_eq!(plan.changes.len(), FILE_COUNT);

    let installed = gateway.apply(
        &resource,
        &bundle,
        &target,
        &plan,
        None,
        "2026-08-12T00:00:00.000Z",
    )?;
    assert_eq!(
        gateway.inspect(&resource, &target, Some(&installed))?,
        InstallationStatus::InSync
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn gateway_reads_a_linked_target_as_present_without_relaxing_install_safety()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::ClaudeCode)?;
    let resource = resource(ResourceKind::Skill, "shared-agents", "# Shared Agents\n");
    let bundle = files(&resource, false);
    let rendered = render(&resource, &bundle, &target)?;
    let artifact = PathBuf::from(&rendered.root_path).join(&rendered.artifact_relative_path);
    let shared = temporary.path().join("shared/agents.md");
    fs::create_dir_all(&shared)?;
    fs::write(shared.join("SKILL.md"), "# Shared Agents from agents.md\n")?;
    fs::create_dir_all(artifact.parent().ok_or("linked artifact parent missing")?)?;
    symlink(&shared, &artifact)?;

    let source = NativeSourceRef {
        id: "claude-shared-agents".to_owned(),
        harness: HarnessId::ClaudeCode,
        scope: Scope::User,
        project_id: None,
        logical_path: artifact.to_string_lossy().into_owned(),
        real_path: shared.to_string_lossy().into_owned(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: "shared".to_owned(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    };
    let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(temporary.path()));
    let planned = gateway.render_preview(&resource, &bundle, &target, None)?;
    let preview = gateway.read_target_preview(&resource, &target, planned, Some(&source))?;

    assert_eq!(preview.presence, TargetPresence::Present);
    assert_eq!(preview.representation, TargetRepresentation::Symlink);
    assert_eq!(preview.files.len(), 1);
    assert_eq!(preview.files[0].target_relative_path, "SKILL.md");
    assert_eq!(
        preview.files[0].content,
        b"# Shared Agents from agents.md\n"
    );
    assert!(matches!(
        plan_install(&resource, &bundle, &target, None),
        Err(HarnessError::SymbolicLink(path)) if path == artifact
    ));
    Ok(())
}

#[cfg(unix)]
#[test]
fn gateway_previews_linked_targets_for_every_harness() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::symlink;

    for harness in HarnessId::BUILT_IN {
        let temporary = TempDir::new()?;
        let target = target(temporary.path(), harness)?;
        let slug = format!("{}-shared", harness.wire_value());
        let resource = resource(ResourceKind::Skill, &slug, "# Shared Agents\n");
        let bundle = files(&resource, false);
        let rendered = render(&resource, &bundle, &target)?;
        let artifact = PathBuf::from(&rendered.root_path).join(&rendered.artifact_relative_path);
        let shared = temporary.path().join("shared/agents");
        fs::create_dir_all(&shared)?;
        fs::write(
            shared.join("SKILL.md"),
            format!("# {harness:?} Shared Agents\n"),
        )?;
        fs::create_dir_all(artifact.parent().ok_or("linked artifact parent missing")?)?;
        symlink(&shared, &artifact)?;

        let source = NativeSourceRef {
            id: format!("{harness:?}-shared-agents"),
            harness,
            scope: Scope::User,
            project_id: None,
            logical_path: artifact.to_string_lossy().into_owned(),
            real_path: shared.to_string_lossy().into_owned(),
            format: RepresentationFormat::AgentSkill,
            adopted_digest: "shared".to_owned(),
            delivered_bundle_digest: None,
            status: SourceStatus::InSync,
            ownership: domain::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        };
        let gateway =
            NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(temporary.path()));
        let rendered_preview = gateway.render_preview(&resource, &bundle, &target, None)?;
        assert_eq!(
            rendered_preview.artifact_relative_path, rendered.artifact_relative_path,
            "{harness:?} preview must render the linked artifact path"
        );
        let preview =
            gateway.read_target_preview(&resource, &target, rendered_preview, Some(&source))?;

        assert_eq!(
            preview.presence,
            TargetPresence::Present,
            "{harness:?} presence"
        );
        assert_eq!(
            preview.representation,
            TargetRepresentation::Symlink,
            "{harness:?} representation"
        );
        assert_eq!(preview.files.len(), 1, "{harness:?} file count");
        assert_eq!(
            preview.files[0].content,
            format!("# {harness:?} Shared Agents\n").into_bytes(),
            "{harness:?} observed bytes"
        );
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn gateway_previews_a_shared_agents_source_for_cursor_without_a_cursor_copy()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Cursor)?;
    let resource = resource(ResourceKind::Skill, "shared-agents", "# Shared Agents\n");
    let bundle = files(&resource, false);
    let shared = temporary.path().join("shared/agents");
    fs::create_dir_all(&shared)?;
    fs::write(shared.join("SKILL.md"), b"# Shared Agents\n")?;
    let logical = temporary.path().join(".agents/skills/shared-agents");
    fs::create_dir_all(logical.parent().ok_or("shared source parent missing")?)?;
    symlink(&shared, &logical)?;
    let source = NativeSourceRef {
        id: "codex-shared-agents".into(),
        harness: HarnessId::Codex,
        scope: Scope::User,
        project_id: None,
        logical_path: logical.to_string_lossy().into_owned(),
        real_path: shared.canonicalize()?.to_string_lossy().into_owned(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: "shared".into(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    };
    let gateway = NativeHarnessTargetGateway::new(HarnessEnvironment::for_home(temporary.path()));

    let planned = gateway.render_preview(&resource, &bundle, &target, None)?;
    let preview = gateway.read_target_preview(&resource, &target, planned, Some(&source))?;

    assert_eq!(preview.presence, TargetPresence::Present);
    assert_eq!(preview.representation, TargetRepresentation::Symlink);
    assert_eq!(preview.files.len(), 1);
    assert_eq!(preview.files[0].content, b"# Shared Agents\n");
    Ok(())
}

#[test]
fn every_harness_observes_only_its_bounded_runtime_descriptor()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let environment = HarnessEnvironment::for_home(temporary.path());

    for (index, harness) in HarnessId::BUILT_IN.into_iter().enumerate() {
        let root = environment
            .configuration_root(harness)
            .ok_or("runtime configuration root missing")?;
        fs::create_dir_all(root)?;
        let bytes = serde_json::to_vec(&serde_json::json!({
            "version": format!("1.0.{index}"),
            "capabilities": ["skills", harness.wire_value()],
            "futureUnverifiedField": {"mustRemainInert": true}
        }))?;
        fs::write(root.join("version.json"), &bytes)?;
        fs::write(
            root.join("ignored.json"),
            br#"{"version":"must-not-be-observed","capabilities":["execute"]}"#,
        )?;

        let evidence =
            observe_runtime_catalog(harness, &environment, RuntimeProbeLimits::default());
        // None of these ships a documented, inert version descriptor.
        if matches!(
            harness,
            HarnessId::DeepSeek | HarnessId::Pi | HarnessId::Antigravity | HarnessId::Omp
        ) || harness.is_skills_only()
        {
            assert_eq!(evidence, HarnessRuntimeEvidence::NotProbed);
            continue;
        }
        let HarnessRuntimeEvidence::Probed(report) = evidence else {
            return Err(format!("{harness:?} did not publish descriptor evidence").into());
        };
        assert_eq!(report.probes.len(), 1);
        assert_eq!(
            report.probes[0].source.relative_path,
            Path::new("version.json")
        );
        assert!(matches!(
            report.version,
            RuntimeVersionEvidence::Observed { .. }
        ));
        assert!(matches!(
            report.capabilities,
            RuntimeCapabilitiesEvidence::Observed(ref values) if values.len() == 2
        ));
        assert_eq!(fs::read(root.join("version.json"))?, bytes);
    }
    Ok(())
}

#[test]
fn verified_current_installation_is_a_noop_but_missing_receipts_and_edits_are_not()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Cursor)?;
    let resource = resource(ResourceKind::Skill, "noop-install", "# Noop\n");
    let bundle = files(&resource, true);
    let plan = plan_install(&resource, &bundle, &target, None)?;
    let installed = apply_install(
        &resource,
        &bundle,
        &target,
        &plan,
        None,
        "2026-09-05T00:00:00Z",
    )?;
    let noop = plan_install(&resource, &bundle, &target, Some(&installed))?;
    assert_eq!(noop.changes, [] as [domain::installation::FileChange; 0]);
    assert_eq!(
        apply_install(
            &resource,
            &bundle,
            &target,
            &noop,
            Some(&installed),
            "later"
        )?,
        installed
    );
    assert_ne!(
        plan_install(&resource, &bundle, &target, None)?.changes,
        [] as [domain::installation::FileChange; 0]
    );
    let path = PathBuf::from(&installed.artifact_root).join("SKILL.md");
    let file = fs::File::open(&path)?;
    let modified = file.metadata()?.modified()?;
    let mut content = fs::read(&path)?;
    let last = content.last_mut().ok_or("empty fixture")?;
    *last = b'!';
    fs::write(&path, content)?;
    file.set_times(fs::FileTimes::new().set_modified(modified))?;
    assert!(matches!(
        apply_install(
            &resource,
            &bundle,
            &target,
            &noop,
            Some(&installed),
            "later"
        ),
        Err(HarnessError::TargetChanged(_))
    ));
    assert_ne!(
        plan_install(&resource, &bundle, &target, Some(&installed))?.changes,
        [] as [domain::installation::FileChange; 0]
    );
    Ok(())
}

#[test]
fn stale_target_precondition_preserves_changed_bytes() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Cursor)?;
    let resource = resource(ResourceKind::Skill, "stale-plan", "# Stale Plan\n");
    let files = files(&resource, false);
    let plan = plan_install(&resource, &files, &target, None)?;
    let destination = temporary.path().join(".cursor/skills/stale-plan");
    fs::create_dir_all(&destination)?;
    let local = destination.join("local.md");
    fs::write(&local, "preserve me")?;
    let error = apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-08-08T00:00:00.000Z",
    )
    .err()
    .ok_or("expected stale target failure")?;
    assert!(matches!(error, HarnessError::TargetChanged(_)));
    assert_eq!(fs::read_to_string(local)?, "preserve me");
    Ok(())
}

#[test]
fn changed_render_after_preview_is_rejected_before_writing()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Codex)?;
    let resource = resource(ResourceKind::Agent, "reviewer", "Review carefully.");
    let original = files(&resource, false);
    let plan = plan_install(&resource, &original, &target, None)?;
    let mut changed_resource = resource;
    assert!(
        changed_resource
            .hydrate_entrypoint_content("Different instructions.".to_owned())
            .is_ok()
    );
    let changed = files(&changed_resource, false);
    let error = apply_install(
        &changed_resource,
        &changed,
        &target,
        &plan,
        None,
        "2026-08-08T00:00:00.000Z",
    )
    .err()
    .ok_or("expected changed render failure")?;
    assert!(matches!(error, HarnessError::RenderedResourceChanged));
    assert!(
        !temporary
            .path()
            .join(".codex/agents/reviewer.toml")
            .exists()
    );
    Ok(())
}

#[test]
fn unsafe_relative_paths_cannot_escape_the_target_root() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    // A traversal slug is unrepresentable, so no Resource can carry it to a renderer.
    let slug = domain::identifiers::ResourceSlug::try_new("../escape");
    assert!(
        matches!(&slug, Err(error) if error.field == "slug"),
        "{slug:?}"
    );
    assert!(!temporary.path().join("escape").exists());
    Ok(())
}

#[test]
fn unavailable_targets_are_rejected_before_rendering() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let mut target = target(temporary.path(), HarnessId::Cursor)?;
    fs::remove_dir(temporary.path().join(".cursor"))?;
    target.available = false;
    let resource = resource(ResourceKind::Skill, "unavailable", "# Unavailable\n");
    let files = files(&resource, false);
    let error = plan_install(&resource, &files, &target, None)
        .err()
        .ok_or("expected unavailable-target failure")?;
    assert!(matches!(error, HarnessError::TargetUnavailable(_)));
    assert!(fs::read_dir(temporary.path())?.next().is_none());
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlinks_in_ancestors_or_artifacts_are_rejected_without_touching_targets()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let external = TempDir::new()?;
    symlink(external.path(), temporary.path().join(".cursor"))?;
    let target = target(temporary.path(), HarnessId::Cursor)?;
    let resource = resource(ResourceKind::Skill, "linked", "# Linked\n");
    let files = files(&resource, false);
    let error = plan_install(&resource, &files, &target, None)
        .err()
        .ok_or("expected symlink failure")?;
    assert!(matches!(error, HarnessError::SymbolicLink(_)));
    assert!(!external.path().join("skills/linked").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn replacing_the_reviewed_root_with_a_symlink_fails_before_apply()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let external = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::Cursor)?;
    let resource = resource(ResourceKind::Skill, "root-replaced", "# Root Replaced\n");
    let files = files(&resource, false);
    let plan = plan_install(&resource, &files, &target, None)?;

    fs::remove_dir(temporary.path().join(".cursor"))?;
    symlink(external.path(), temporary.path().join(".cursor"))?;
    let error = apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-08-12T00:00:00.000Z",
    )
    .err()
    .ok_or("expected the replaced root to be refused")?;
    assert!(matches!(error, HarnessError::SymbolicLink(_)));
    assert!(!external.path().join("skills/root-replaced").exists());
    Ok(())
}

#[test]
fn competing_transaction_sidecars_block_apply_without_touching_the_target()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let target = target(temporary.path(), HarnessId::OpenCode)?;
    let resource = resource(ResourceKind::Skill, "contended", "# Contended\n");
    let files = files(&resource, false);
    let plan = plan_install(&resource, &files, &target, None)?;
    let rendered = render(&resource, &files, &target)?;
    let artifact = PathBuf::from(&rendered.root_path).join(&rendered.artifact_relative_path);
    let parent = artifact.parent().ok_or("transaction parent missing")?;
    fs::create_dir_all(parent)?;
    for suffix in ["000000000201", "000000000202"] {
        fs::write(
            parent.join(format!(
                ".contended.kitling-00000000-0000-4000-8000-{suffix}.journal.json"
            )),
            b"{}",
        )?;
    }

    let error = apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-08-12T00:00:00.000Z",
    )
    .err()
    .ok_or("expected competing transaction sidecars to block apply")?;
    assert!(matches!(error, HarnessError::TransactionSidecarExists(_)));
    assert!(!artifact.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn special_files_are_rejected_and_preserved() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let artifact = temporary.path().join(".cursor/skills/special");
    fs::create_dir_all(&artifact)?;
    let socket = artifact.join("agent.sock");
    let listener = UnixListener::bind(&socket)?;
    let target = target(temporary.path(), HarnessId::Cursor)?;
    let resource = resource(ResourceKind::Skill, "special", "# Special\n");
    let files = files(&resource, false);
    let error = plan_install(&resource, &files, &target, None)
        .err()
        .ok_or("expected special-file failure")?;
    assert!(matches!(error, HarnessError::SpecialFile(_)));
    assert!(socket.exists());
    drop(listener);
    Ok(())
}

/// A committed `.claude -> elsewhere` link in a cloned Project must never carry delivery out of
/// the Project: Project Targets are confined to the Project root, so the link is refused and
/// nothing is written where it points.
#[cfg(unix)]
#[test]
fn a_project_whose_harness_folder_is_a_link_outside_it_receives_nothing()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let project = temporary.path().join("project");
    let outside = temporary.path().join("outside");
    fs::create_dir_all(&project)?;
    fs::create_dir_all(outside.join("skills"))?;
    symlink(&outside, project.join(".claude"))?;
    let project = project.canonicalize()?;
    let skills = project.join(".claude/skills");
    let target = domain::installation::HarnessTarget {
        id: common::test_id("claude-code:project:project-1"),
        harness: HarnessId::ClaudeCode,
        scope: Scope::Project,
        label: "Claude Code in Project".to_owned(),
        root_path: project.to_string_lossy().into_owned(),
        install_roots: domain::installation::ResourceInstallRoots {
            skill: Some(skills.to_string_lossy().into_owned()),
            ..domain::installation::ResourceInstallRoots::default()
        },
        project_id: Some("project-1".to_owned()),
        available: true,
    };
    let resource = resource(ResourceKind::Skill, "linked-out", "# Linked out\n");
    let files = files(&resource, false);

    let planned = plan_install(&resource, &files, &target, None);
    escapes_the_project(&planned);
    // Even a plan made before the link appeared is refused at apply.
    fs::remove_file(project.join(".claude"))?;
    fs::create_dir_all(&skills)?;
    let plan = plan_install(&resource, &files, &target, None)?;
    fs::remove_dir_all(project.join(".claude"))?;
    symlink(&outside, project.join(".claude"))?;
    let applied = apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-11-06T00:00:00Z",
    );
    escapes_the_project(&applied);
    assert_eq!(
        fs::read_dir(outside.join("skills"))?.count(),
        0,
        "nothing was written outside the Project"
    );
    Ok(())
}

#[cfg(unix)]
fn project_target(project: &Path, harness: HarnessId) -> domain::installation::HarnessTarget {
    let root = project.to_string_lossy().into_owned();
    domain::installation::HarnessTarget {
        id: common::test_id(format!("{}:project:project-1", harness.wire_value())),
        harness,
        scope: Scope::Project,
        label: "Project".to_owned(),
        root_path: root.clone(),
        install_roots: domain::installation::ResourceInstallRoots {
            skill: Some(root),
            ..domain::installation::ResourceInstallRoots::default()
        },
        project_id: Some("project-1".to_owned()),
        available: true,
    }
}

#[cfg(unix)]
#[test]
fn a_link_that_stays_inside_the_project_is_delivered_through()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let project = temporary.path().join("project");
    fs::create_dir_all(project.join("shared/claude-skills"))?;
    fs::create_dir_all(project.join(".claude"))?;
    symlink("../shared/claude-skills", project.join(".claude/skills"))?;
    let project = project.canonicalize()?;
    let target = project_target(&project, HarnessId::ClaudeCode);
    let resource = resource(ResourceKind::Skill, "linked-in", "# Linked in\n");
    let files = files(&resource, false);

    let plan = plan_install(&resource, &files, &target, None)?;
    let installed = apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-11-06T00:00:00Z",
    )?;
    let physical = project.join("shared/claude-skills/linked-in");
    assert_eq!(Path::new(&installed.artifact_root), physical);
    assert!(physical.join("SKILL.md").is_file());
    assert_eq!(
        inspect_installation(&target, &installed)?,
        TargetObservation::InSync
    );
    harnesses::workflow::remove_installation(&target, &installed)?;
    assert!(!physical.exists());
    assert!(
        fs::symlink_metadata(project.join(".claude/skills"))?
            .file_type()
            .is_symlink(),
        "the Project's own link is left alone"
    );
    Ok(())
}

#[cfg(unix)]
fn link_out(project: &Path, outside: &Path, how: &str) -> std::io::Result<()> {
    match how {
        "absolute" => symlink(outside, project.join(".claude")),
        "parent" => symlink("../outside", project.join(".claude")),
        _ => {
            symlink("hop", project.join(".claude"))?;
            symlink("../outside", project.join("hop"))
        }
    }
}

#[cfg(unix)]
#[test]
fn a_link_that_leaves_the_project_is_refused_for_delivery_inspection_and_removal()
-> Result<(), Box<dyn std::error::Error>> {
    for how in ["absolute", "parent", "two hops"] {
        let temporary = TempDir::new()?;
        let project = temporary.path().join("project");
        let outside = temporary.path().join("outside");
        fs::create_dir_all(&project)?;
        fs::create_dir_all(outside.join("skills/leaving"))?;
        fs::write(outside.join("skills/leaving/SKILL.md"), "# Leaving\n")?;
        let project = project.canonicalize()?;
        let target = project_target(&project, HarnessId::ClaudeCode);
        let resource = resource(ResourceKind::Skill, "leaving", "# Leaving\n");
        let files = files(&resource, false);

        link_out(&project, &outside, how)?;
        escapes_the_project(&plan_install(&resource, &files, &target, None));

        fs::remove_file(project.join(".claude"))?;
        let _ = fs::remove_file(project.join("hop"));
        let plan = plan_install(&resource, &files, &target, None)?;
        let installed = apply_install(
            &resource,
            &files,
            &target,
            &plan,
            None,
            "2026-11-06T00:00:00Z",
        )?;
        fs::remove_dir_all(project.join(".claude"))?;
        link_out(&project, &outside, how)?;
        escapes_the_project(&inspect_installation(&target, &installed));
        escapes_the_project(&harnesses::workflow::remove_installation(
            &target, &installed,
        ));
        assert!(
            outside.join("skills/leaving/SKILL.md").is_file(),
            "{how}: nothing outside the Project is removed"
        );
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_link_swapped_in_after_planning_is_refused_at_write_time()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let project = temporary.path().join("project");
    fs::create_dir_all(project.join(".claude/skills"))?;
    fs::create_dir_all(project.join("shared"))?;
    let project = project.canonicalize()?;
    let target = project_target(&project, HarnessId::ClaudeCode);
    let resource = resource(ResourceKind::Skill, "swapped", "# Swapped\n");
    let files = files(&resource, false);
    let plan = plan_install(&resource, &files, &target, None)?;
    fs::remove_dir_all(project.join(".claude/skills"))?;
    symlink("../shared", project.join(".claude/skills"))?;
    let applied = apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-11-06T00:00:00Z",
    );
    assert!(
        matches!(applied, Err(HarnessError::RenderedResourceChanged)),
        "{applied:?}"
    );
    assert_eq!(fs::read_dir(project.join("shared"))?.count(), 0);
    Ok(())
}

/// Two Targets never deliver into one folder: a link into another harness's folder of the
/// Project is refused (that harness still delivers there), as is a folder inside `.git`, a
/// Project root that is itself a link, and an ancestor that is not a folder.
#[cfg(unix)]
#[test]
fn a_link_into_another_harness_or_git_or_a_linked_project_root_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let project = temporary.path().join("project");
    fs::create_dir_all(project.join(".agents/skills"))?;
    fs::create_dir_all(project.join(".claude"))?;
    fs::create_dir_all(project.join(".git/hooks"))?;
    symlink("../.agents/skills", project.join(".claude/skills"))?;
    let project = project.canonicalize()?;
    let resource = resource(ResourceKind::Skill, "shared-folder", "# Shared\n");
    let files = files(&resource, false);
    let claude = project_target(&project, HarnessId::ClaudeCode);
    let refused = plan_install(&resource, &files, &claude, None);
    assert!(
        matches!(refused, Err(HarnessError::SharedTargetFolder(_))),
        "{refused:?}"
    );
    plan_install(
        &resource,
        &files,
        &project_target(&project, HarnessId::Codex),
        None,
    )?;

    fs::remove_file(project.join(".claude/skills"))?;
    symlink("../.git/hooks", project.join(".claude/skills"))?;
    escapes_the_project(&plan_install(&resource, &files, &claude, None));

    fs::remove_file(project.join(".claude/skills"))?;
    fs::write(project.join(".claude/skills"), "not a folder")?;
    let planned = plan_install(&resource, &files, &claude, None);
    assert!(
        matches!(&planned, Err(HarnessError::NonDirectoryAncestor(path)) if path.ends_with(".claude/skills")),
        "{planned:?}"
    );

    let linked_root = temporary.path().join("linked-project");
    symlink(&project, &linked_root)?;
    let planned = plan_install(
        &resource,
        &files,
        &project_target(&linked_root, HarnessId::Codex),
        None,
    );
    assert!(
        matches!(&planned, Err(HarnessError::SymbolicLink(path)) if *path == linked_root),
        "{planned:?}"
    );
    Ok(())
}

/// A shared folder must be one Target's own real folder of the Project: two harness folders
/// linked to each other, or both to a third folder, have no owner, and neither Target is
/// delivered there.
#[cfg(unix)]
#[test]
fn two_way_or_third_folder_links_share_no_folder() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let project = temporary.path().join("project");
    fs::create_dir_all(project.join(".agents"))?;
    fs::create_dir_all(project.join(".claude"))?;
    fs::create_dir_all(project.join("shared"))?;
    let project = project.canonicalize()?;
    let resource = resource(ResourceKind::Skill, "two-way", "# Two way\n");
    let files = files(&resource, false);
    let claude = project_target(&project, HarnessId::ClaudeCode);
    let codex = project_target(&project, HarnessId::Codex);

    symlink("../.agents/skills", project.join(".claude/skills"))?;
    symlink("../.claude/skills", project.join(".agents/skills"))?;
    for target in [&claude, &codex] {
        // A two-way link is refused.
        let owner = harnesses::linked_delivery::project_folder_owner(target, ResourceKind::Skill);
        assert!(
            matches!(&owner, Err(HarnessError::TooManyLinks(_))),
            "{}: {owner:?}",
            target.label
        );
        let planned = plan_install(&resource, &files, target, None);
        assert!(
            matches!(&planned, Err(HarnessError::TooManyLinks(_))),
            "{}: {planned:?}",
            target.label
        );
    }

    fs::remove_file(project.join(".claude/skills"))?;
    fs::remove_file(project.join(".agents/skills"))?;
    symlink("../shared", project.join(".claude/skills"))?;
    symlink("../shared", project.join(".agents/skills"))?;
    for target in [&claude, &codex] {
        assert_eq!(
            harnesses::linked_delivery::project_folder_owner(target, ResourceKind::Skill)?,
            None,
            "a third folder belongs to neither"
        );
        assert!(matches!(
            plan_install(&resource, &files, target, None),
            Err(HarnessError::SharedTargetFolder(_))
        ));
    }
    assert_eq!(fs::read_dir(project.join("shared"))?.count(), 0);

    fs::remove_file(project.join(".agents/skills"))?;
    fs::create_dir_all(project.join(".agents/skills"))?;
    fs::remove_file(project.join(".claude/skills"))?;
    symlink("../.agents/skills", project.join(".claude/skills"))?;
    assert_eq!(
        harnesses::linked_delivery::project_folder_owner(&claude, ResourceKind::Skill)?,
        Some(HarnessId::Codex),
        "Codex's own folder, linked from Claude Code's, is Codex's"
    );
    assert_eq!(
        harnesses::linked_delivery::project_folder_owner(&codex, ResourceKind::Skill)?,
        None
    );
    Ok(())
}

/// Claude Code's user Target as an earlier Kitling saw it, delivering into its plugin folder
/// `skills/<name>`, with the manifest it wrote there.
fn former_plugin_target(
    home: &Path,
    name: &str,
) -> Result<domain::installation::HarnessTarget, Box<dyn std::error::Error>> {
    let mut plugin = target(home, HarnessId::ClaudeCode)?;
    let folder = Path::new(&plugin.root_path).join("skills").join(name);
    fs::create_dir_all(folder.join(".claude-plugin"))?;
    fs::write(
        folder.join(".claude-plugin/plugin.json"),
        format!(
            "{{\n  \"name\": \"{name}\",\n  \"version\": \"1.0.0\",\n  \"description\": \"Your Kitling library. Kitling writes this folder; edit its skills in Kitling.\"\n}}\n"
        ),
    )?;
    plugin.install_roots.skill = Some(folder.to_string_lossy().into_owned());
    Ok(plugin)
}

/// `slug` as an earlier Kitling delivered it into its plugin folder.
fn former_copy(
    home: &Path,
    slug: &str,
) -> Result<(Resource, InstallationReceipt), Box<dyn std::error::Error>> {
    let former = former_plugin_target(home, "kitling")?;
    let resource = resource(ResourceKind::Skill, slug, "# Review\n");
    let bundle = files(&resource, false);
    let plan = plan_install(&resource, &bundle, &former, None)?;
    let receipt = apply_install(&resource, &bundle, &former, &plan, None, "before")?;
    assert!(Path::new(&receipt.artifact_root).ends_with(format!("skills/kitling/skills/{slug}")));
    Ok((resource, receipt))
}

#[test]
fn leaving_the_plugin_folder_removes_the_copy_and_retires_the_folder()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let (resource, old) = former_copy(temporary.path(), "pr-review")?;
    let bundle = files(&resource, false);
    let claude = target(temporary.path(), HarnessId::ClaudeCode)?;

    let plan = plan_install(&resource, &bundle, &claude, Some(&old))?;
    let moved = apply_install(&resource, &bundle, &claude, &plan, Some(&old), "after")?;

    let skills = temporary.path().join(".claude/skills");
    assert_eq!(moved.id, old.id, "the same delivery, elsewhere");
    assert_eq!(Path::new(&moved.artifact_root), skills.join("pr-review"));
    assert!(skills.join("pr-review/SKILL.md").is_file());
    assert!(
        !skills.join("kitling").exists(),
        "nothing but Kitling's manifest was left, so the folder went"
    );
    Ok(())
}

#[test]
fn an_edited_copy_in_the_plugin_folder_is_never_left_behind_by_a_move()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let (resource, old) = former_copy(temporary.path(), "pr-review")?;
    let bundle = files(&resource, false);
    let claude = target(temporary.path(), HarnessId::ClaudeCode)?;
    let copy = Path::new(&old.artifact_root).join("SKILL.md");
    let planned_before = plan_install(&resource, &bundle, &claude, Some(&old))?;
    fs::write(&copy, "# Review, my way\n")?;

    assert!(matches!(
        plan_install(&resource, &bundle, &claude, Some(&old)),
        Err(HarnessError::FormerCopyEdited(path)) if path == Path::new(&old.artifact_root)
    ));
    assert!(!temporary.path().join(".claude/skills/pr-review").exists());

    // Edited after the move was planned: the new copy stands, and the edit stays too.
    apply_install(
        &resource,
        &bundle,
        &claude,
        &planned_before,
        Some(&old),
        "after",
    )?;
    assert_eq!(fs::read_to_string(&copy)?, "# Review, my way\n");
    Ok(())
}

/// Kitling's own `kitling` skill goes where its former plugin folder is: it waits for the other
/// items to leave, then takes the folder's place in one swap.
#[test]
fn a_skill_named_like_the_plugin_folder_takes_its_place_once_it_is_empty()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let (review, old_review) = former_copy(temporary.path(), "pr-review")?;
    let (kitling, old_kitling) = former_copy(temporary.path(), "kitling")?;
    let claude = target(temporary.path(), HarnessId::ClaudeCode)?;
    let skills = temporary.path().join(".claude/skills");

    assert!(matches!(
        plan_install(&kitling, &files(&kitling, false), &claude, Some(&old_kitling)),
        Err(HarnessError::FormerFolderInTheWay(folder)) if folder == skills.join("kitling")
    ));

    let bundle = files(&review, false);
    let plan = plan_install(&review, &bundle, &claude, Some(&old_review))?;
    apply_install(&review, &bundle, &claude, &plan, Some(&old_review), "after")?;
    assert!(
        Path::new(&old_kitling.artifact_root)
            .join("SKILL.md")
            .is_file()
    );

    let bundle = files(&kitling, false);
    let plan = plan_install(&kitling, &bundle, &claude, Some(&old_kitling))?;
    apply_install(
        &kitling,
        &bundle,
        &claude,
        &plan,
        Some(&old_kitling),
        "after",
    )?;
    let left = fs::read_dir(skills.join("kitling"))?
        .map(|entry| Ok(entry?.file_name().into_string().unwrap_or_default()))
        .collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(left, ["SKILL.md"], "a plain skill folder now");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_project_copy_stays_out_of_git_for_this_clone_only() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let project = temporary.path().join("project");
    fs::create_dir_all(project.join(".git/info"))?;
    fs::create_dir_all(project.join(".git/objects"))?;
    fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n")?;
    fs::create_dir_all(project.join(".cursor"))?;
    fs::write(project.join(".git/info/exclude"), "*.log\n")?;
    let project = project.canonicalize()?;
    let target = project_target(&project, HarnessId::Cursor);
    let resource = resource(ResourceKind::Skill, "deploy-notes", "# Deploy notes\n");
    let files = files(&resource, false);

    let plan = plan_install(&resource, &files, &target, None)?;
    let installed = apply_install(&resource, &files, &target, &plan, None, "now")?;
    let exclude = fs::read_to_string(project.join(".git/info/exclude"))?;
    assert!(exclude.starts_with("*.log\n"), "{exclude}");
    assert!(
        exclude.contains("/.cursor/skills/deploy-notes/"),
        "{exclude}"
    );

    harnesses::workflow::remove_installation(&target, &installed)?;
    assert_eq!(
        fs::read_to_string(project.join(".git/info/exclude"))?,
        "*.log\n"
    );
    Ok(())
}

#[test]
fn eval_cases_are_never_delivered() -> Result<(), Box<dyn std::error::Error>> {
    for harness in HarnessId::BUILT_IN {
        let temporary = TempDir::new()?;
        let target = target(temporary.path(), harness)?;
        let resource = resource(ResourceKind::Skill, "haiku", "# Haiku\n");
        let plain = files(&resource, false);
        let mut with_cases = plain.files().to_vec();
        for (path, content) in [
            ("evals/asks/prompt.md", "Write a haiku.\n"),
            (
                "evals/asks/graders/loads.md",
                "---\ntype: tool_used\ntool: Skill\n---\n",
            ),
        ] {
            with_cases.push(CanonicalBundleFile {
                relative_path: path.to_owned(),
                content: content.as_bytes().to_vec(),
                executable: false,
                media_type: "text/markdown".to_owned(),
            });
        }
        let with_cases = CanonicalBundle::from_verified_files(with_cases)?;

        let expected = render(&resource, &plain, &target)?;
        let delivered = render(&resource, &with_cases, &target)?;
        assert_eq!(delivered.files, expected.files, "{harness:?}");
    }
    Ok(())
}

#[test]
fn trial_delivery_lands_in_the_trial_home() -> Result<(), Box<dyn std::error::Error>> {
    for (harness, folder, plugin) in [
        (
            HarnessId::ClaudeCode,
            ".claude/skills/kitling/skills/haiku",
            Some(".claude/skills/kitling"),
        ),
        (HarnessId::Codex, ".agents/skills/haiku", None),
    ] {
        let temporary = TempDir::new()?;
        let resource = resource(ResourceKind::Skill, "haiku", "# Haiku\n");
        let mut bundle = files(&resource, false).files().to_vec();
        bundle.push(CanonicalBundleFile {
            relative_path: "evals/a/prompt.md".to_owned(),
            content: b"Write a haiku.\n".to_vec(),
            executable: false,
            media_type: "text/markdown".to_owned(),
        });
        let bundle = CanonicalBundle::from_verified_files(bundle)?;
        let delivered = harnesses::trial::delivery::deliver_skill(
            temporary.path(),
            harness,
            &resource,
            &bundle,
        )?;
        assert_eq!(
            delivered.skill.folder,
            temporary.path().join(folder),
            "{harness:?}"
        );
        assert!(
            delivered.skill.folder.join("SKILL.md").is_file(),
            "{harness:?}"
        );
        assert!(
            !delivered.skill.folder.join("evals").exists(),
            "{harness:?}"
        );
        assert_eq!(
            delivered.plugin_folder,
            plugin.map(|plugin| temporary.path().join(plugin)),
            "{harness:?}"
        );
        if let Some(plugin) = delivered.plugin_folder {
            assert!(plugin.join(".claude-plugin/plugin.json").is_file());
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_skill_the_repository_tracks_is_never_written_over() -> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let project = temporary.path().join("project");
    let folder = project.join(".claude/skills/team-deploy");
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("SKILL.md"), "# Committed by the team\n")?;
    let project = project.canonicalize()?;
    let folder = project.join(".claude/skills/team-deploy");
    let target = project_target(&project, HarnessId::ClaudeCode);
    let with_source = |ownership| -> Result<_, Box<dyn std::error::Error>> {
        let mut resource = resource(ResourceKind::Skill, "team-deploy", "# Edited in Kitling\n");
        resource.add_source(NativeSourceRef {
            id: "claude-team-deploy".to_owned(),
            harness: HarnessId::ClaudeCode,
            scope: Scope::Project,
            project_id: Some("project-1".to_owned()),
            logical_path: folder.to_string_lossy().into_owned(),
            real_path: folder.to_string_lossy().into_owned(),
            format: RepresentationFormat::AgentSkill,
            adopted_digest: "committed".to_owned(),
            delivered_bundle_digest: None,
            status: SourceStatus::InSync,
            ownership,
            approved_digest: None,
            observed_digest: None,
        })?;
        Ok(resource)
    };
    let team = with_source(domain::resource::SourceOwnership::Committed)?;
    let personal = with_source(domain::resource::SourceOwnership::Uncommitted)?;
    let files = files(&team, false);

    assert!(matches!(
        plan_install(&team, &files, &target, None),
        Err(HarnessError::CommittedFile { path }) if path == folder
    ));
    let plan = plan_install(&personal, &files, &target, None)?;
    assert!(matches!(
        apply_install(&team, &files, &target, &plan, None, "2026-11-22T00:00:00Z"),
        Err(HarnessError::CommittedFile { path }) if path == folder
    ));
    assert_eq!(
        fs::read_to_string(folder.join("SKILL.md"))?,
        "# Committed by the team\n"
    );

    apply_install(
        &personal,
        &files,
        &target,
        &plan,
        None,
        "2026-11-22T00:00:00Z",
    )?;
    assert!(fs::read_to_string(folder.join("SKILL.md"))?.ends_with("# Edited in Kitling\n"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_committed_skill_adopted_at_current_digest_is_never_rewritten_for_formatting()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let project = temporary.path().join("project");
    let folder = project.join(".claude/skills/team-deploy");
    fs::create_dir_all(&folder)?;
    let original = "# Committed without frontmatter\n";
    fs::write(folder.join("SKILL.md"), original)?;
    let project = project.canonicalize()?;
    let folder = project.join(".claude/skills/team-deploy");
    let target = project_target(&project, HarnessId::ClaudeCode);
    let mut resource = resource(ResourceKind::Skill, "team-deploy", original);
    let adopted_digest = resource.bundle_digest.to_string();
    resource.add_source(NativeSourceRef {
        id: "claude-team-deploy".to_owned(),
        harness: HarnessId::ClaudeCode,
        scope: Scope::Project,
        project_id: Some("project-1".to_owned()),
        logical_path: folder.to_string_lossy().into_owned(),
        real_path: folder.to_string_lossy().into_owned(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest,
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Committed,
        approved_digest: None,
        observed_digest: None,
    })?;
    let files = files(&resource, false);

    // Rendering would synthesize YAML frontmatter, which would dirty a committed git file even
    // though bundle_digest == adopted_digest and the person never saved an edit in Kitling.
    assert!(matches!(
        plan_install(&resource, &files, &target, None),
        Err(HarnessError::CommittedFile { path }) if path == folder
    ));
    assert_eq!(fs::read_to_string(folder.join("SKILL.md"))?, original);

    // Once the person saves the resource in Kitling (`approve_committed_sources`), writing is
    // allowed and updates the committed file in place.
    resource.approve_committed_sources();
    let plan = plan_install(&resource, &files, &target, None)?;
    apply_install(
        &resource,
        &files,
        &target,
        &plan,
        None,
        "2026-12-10T00:00:00Z",
    )?;
    assert!(fs::read_to_string(folder.join("SKILL.md"))?.starts_with("---\nname: team-deploy\n"));
    Ok(())
}
