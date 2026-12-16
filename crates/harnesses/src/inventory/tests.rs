use std::fs;

use domain::{
    library::PortablePackageVersion,
    resource::{
        NativeSourceRef, RepresentationFormat, Resource, ResourceFields, ResourceKind,
        ResourceOrigin,
    },
};
use tempfile::TempDir;

use super::*;
use crate::test_fixtures::{TestResult, resource_fields};

fn snapshot(home: &Path, project: &Path) -> LibrarySnapshot {
    LibrarySnapshot {
        schema_version: PortablePackageVersion,
        resources: vec![match Resource::try_from_fields(ResourceFields {
            id: crate::test_id("review"),
            name: "Review".into(),
            description: "Review changes".into(),
            version: "1.0.0".into(),
            author: "You".into(),
            created_at: "2026-08-09T00:00:00.000Z".into(),
            updated_at: "2026-08-09T00:00:00.000Z".into(),
            origin: ResourceOrigin::AdoptedFromHarness,
            sources: vec![
                NativeSourceRef {
                    id: "claude-review".into(),
                    harness: HarnessId::ClaudeCode,
                    scope: Scope::User,
                    project_id: None,
                    logical_path: home.join(".claude/skills/review").display().to_string(),
                    real_path: home.join(".claude/skills/review").display().to_string(),
                    format: RepresentationFormat::AgentSkill,
                    adopted_digest: "digest".into(),
                    delivered_bundle_digest: None,
                    status: SourceStatus::InSync,
                    ownership: domain::resource::SourceOwnership::Uncommitted,
                    approved_digest: None,
                    observed_digest: None,
                },
                NativeSourceRef {
                    id: "codex-review".into(),
                    harness: HarnessId::Codex,
                    scope: Scope::User,
                    project_id: None,
                    logical_path: home.join(".codex/skills/review").display().to_string(),
                    real_path: home.join(".codex/skills/review").display().to_string(),
                    format: RepresentationFormat::AgentSkill,
                    adopted_digest: "digest".into(),
                    delivered_bundle_digest: None,
                    status: SourceStatus::Missing,
                    ownership: domain::resource::SourceOwnership::Uncommitted,
                    approved_digest: None,
                    observed_digest: None,
                },
            ],
            ..resource_fields(ResourceKind::Skill, "review", "SKILL.md", "# Review")
        }) {
            Ok(resource) => resource,
            Err(error) => {
                panic!("test Resource fields must satisfy domain invariants: {error}")
            }
        }],
        projects: vec![Project {
            id: "project-1".into(),
            name: "Example".into(),
            path: project.display().to_string(),
            resource_ids: Vec::new(),
        }],
        targets: Vec::new(),
        installation_receipts: Vec::new(),
        history: Vec::new(),
        harnesses: Vec::new(),
        ignored_source_paths: None,
    }
}

#[test]
fn inventory_finds_default_user_and_project_harnesses() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let project = fixture.path().join("project");
    for path in [
        home.join(".claude"),
        home.join(".codex"),
        home.join(".cursor"),
        home.join(".config/opencode"),
        home.join(".dsh"),
        home.join(".pi/agent"),
        home.join(".omp/agent"),
        home.join(".gemini/config"),
        project.join(".claude"),
    ] {
        fs::create_dir_all(path)?;
    }
    let environment = HarnessEnvironment::for_home(&home);
    let mut snapshot = snapshot(&home, &project);

    apply_harness_inventory(&mut snapshot, &environment);

    // Every harness has a user Target and one in the Project, but Amp, which has no Project
    // folder of its own.
    assert_eq!(snapshot.targets.len(), 2 * HarnessId::BUILT_IN.len() - 1);
    assert_eq!(snapshot.harnesses.len(), HarnessId::BUILT_IN.len());
    // Every full harness's folder exists (and ~/.gemini/config creates ~/.gemini, Gemini's
    // parent folder, without making Gemini count as installed); the other skills-only ones do not.
    assert!(snapshot.harnesses.iter().all(|summary| {
        summary.available
            == (!summary.harness.is_skills_only() || summary.harness == HarnessId::Gemini)
    }));
    assert!(!environment.is_installed(HarnessId::Gemini));
    let Some(claude) = snapshot
        .harnesses
        .iter()
        .find(|summary| summary.harness == HarnessId::ClaudeCode)
    else {
        panic!("missing Claude summary");
    };
    assert_eq!(claude.discovered_count, 1);
    let Some(codex) = snapshot
        .harnesses
        .iter()
        .find(|summary| summary.harness == HarnessId::Codex)
    else {
        panic!("missing Codex summary");
    };
    assert_eq!(codex.discovered_count, 0);
    assert_eq!(
        (codex.attention_count, codex.status),
        (0, HarnessSummaryStatus::Ready),
        "a missing copy settles on its own"
    );
    let claude_target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::User)
        .ok_or("missing Claude user target")?;
    let claude_source = snapshot.resources[0]
        .sources
        .iter()
        .find(|source| source.harness == HarnessId::ClaudeCode)
        .ok_or("missing Claude source")?;
    assert!(target_is_active(claude_target));
    // Claude Code installs into Kitling's plugin, so the user's own `skills/<name>` folder is
    // never Kitling's install surface.
    assert!(!source_matches_primary_target(
        claude_source,
        claude_target,
        ResourceKind::Skill
    ));
    // Nor does it stand in for Kitling's copy at the Target: only the plugin's copy counts.
    assert!(!crate::inventory::source_matches_target(
        &environment,
        claude_source,
        claude_target,
        ResourceKind::Skill
    ));
    assert_eq!(
        environment
            .configuration_root(HarnessId::Codex)
            .map(Path::to_path_buf),
        Some(home.join(".codex"))
    );
    assert_eq!(
        environment.user_discovery_roots(HarnessId::Codex),
        vec![home.join(".codex")]
    );
    Ok(())
}

#[test]
fn inventory_keeps_all_harness_rows_when_config_is_absent() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let project = fixture.path().join("project");
    fs::create_dir_all(&home)?;
    fs::create_dir_all(&project)?;
    let environment = HarnessEnvironment::for_home(&home);
    let mut snapshot = snapshot(&home, &project);

    apply_harness_inventory(&mut snapshot, &environment);

    assert_eq!(snapshot.harnesses.len(), HarnessId::BUILT_IN.len());
    assert!(
        snapshot
            .harnesses
            .iter()
            .all(|summary| summary.status == HarnessSummaryStatus::Unavailable)
    );
    assert_eq!(
        snapshot
            .targets
            .iter()
            .filter(|target| target.scope == Scope::User)
            .count(),
        HarnessId::BUILT_IN.len()
    );
    Ok(())
}

#[test]
fn generic_project_instructions_do_not_activate_deepseek() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let project = fixture.path().join("project");
    fs::create_dir_all(&home)?;
    fs::create_dir_all(&project)?;
    fs::write(project.join("AGENTS.md"), "# Shared instructions\n")?;
    fs::write(project.join("CLAUDE.md"), "# Claude instructions\n")?;
    let environment = HarnessEnvironment::for_home(&home);
    let mut snapshot = snapshot(&home, &project);

    apply_harness_inventory(&mut snapshot, &environment);

    assert!(!spec(HarnessId::DeepSeek).project_configuration_exists(&project));
    assert!(
        snapshot
            .targets
            .iter()
            .filter(|target| {
                target.harness == HarnessId::DeepSeek && target.scope == Scope::Project
            })
            .all(|target| !target.available)
    );
    assert!(
        snapshot
            .harnesses
            .iter()
            .any(|summary| { summary.harness == HarnessId::DeepSeek && !summary.available })
    );
    Ok(())
}

#[test]
fn project_targets_activate_only_for_configured_harnesses_and_supported_kinds() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let project = fixture.path().join("project");
    fs::create_dir_all(&home)?;
    fs::create_dir_all(project.join(".claude"))?;
    fs::create_dir_all(project.join(".dsh"))?;
    let environment = HarnessEnvironment::for_home(&home);
    let mut snapshot = snapshot(&home, &project);

    apply_harness_inventory(&mut snapshot, &environment);

    for (harness, expected) in [
        (HarnessId::ClaudeCode, true),
        (HarnessId::Codex, false),
        (HarnessId::Cursor, false),
        (HarnessId::OpenCode, false),
        (HarnessId::DeepSeek, true),
    ] {
        let target = snapshot
            .targets
            .iter()
            .find(|target| target.harness == harness && target.scope == Scope::Project)
            .ok_or_else(|| format!("missing {harness:?} project target"))?;
        assert_eq!(target.available, expected, "{harness:?} availability");
    }
    let deepseek = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::DeepSeek && target.scope == Scope::Project)
        .ok_or("missing DeepSeek project target")?;
    assert!(!deepseek.supports_kind(ResourceKind::Agent));
    assert!(deepseek.supports_kind(ResourceKind::Skill));
    Ok(())
}

#[test]
fn globally_configured_harness_activates_a_clean_project_target() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let project = fixture.path().join("project");
    fs::create_dir_all(home.join(".claude"))?;
    fs::create_dir_all(&project)?;
    let environment = HarnessEnvironment::for_home(&home);
    let mut snapshot = snapshot(&home, &project);

    apply_harness_inventory(&mut snapshot, &environment);

    let target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::ClaudeCode && target.scope == Scope::Project)
        .ok_or("missing Claude project target")?;
    assert!(target.available);
    Ok(())
}

#[test]
fn shared_agents_are_cursor_discovery_compatibility_without_activation() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let project = fixture.path().join("project");
    fs::create_dir_all(home.join(".agents/skills/shared"))?;
    fs::create_dir_all(&project)?;
    let environment = HarnessEnvironment::for_home(&home);
    let mut snapshot = snapshot(&home, &project);

    apply_harness_inventory(&mut snapshot, &environment);

    for harness in HarnessId::BUILT_IN {
        let roots = environment.user_discovery_roots(harness);
        if harness == HarnessId::Cursor {
            assert!(roots.contains(&home.join(".agents")), "{roots:?}");
        } else {
            assert!(roots.is_empty(), "{harness:?}: {roots:?}");
        }
    }
    assert!(snapshot.harnesses.iter().all(|summary| !summary.available));
    assert!(
        snapshot
            .targets
            .iter()
            .filter(|target| target.scope == Scope::User)
            .all(|target| !target.available)
    );
    Ok(())
}

#[test]
fn shared_agents_source_remains_compatible_without_activating_cursor_target() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let project = fixture.path().join("project");
    let source_path = home.join(".agents/skills/m09-domain");
    fs::create_dir_all(&source_path)?;
    fs::create_dir_all(&project)?;
    let environment = HarnessEnvironment::for_home(&home);
    let mut snapshot = snapshot(&home, &project);
    apply_harness_inventory(&mut snapshot, &environment);
    let target = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::Cursor && target.scope == Scope::User)
        .ok_or("Cursor user target missing")?;
    let source = NativeSourceRef {
        id: "codex-shared-m09-domain".into(),
        harness: HarnessId::Codex,
        scope: Scope::User,
        project_id: None,
        logical_path: source_path.display().to_string(),
        real_path: source_path.display().to_string(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: "digest".into(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    };

    assert!(!target.available);
    assert!(!target_is_active(target));
    assert!(
        target_discovery_roots(&environment, target, ResourceKind::Skill)
            .contains(&home.join(".agents/skills"))
    );
    assert!(!source_matches_primary_target(
        &source,
        target,
        ResourceKind::Skill
    ));
    assert!(!source_matches_target(
        &environment,
        &source,
        target,
        ResourceKind::Skill
    ));
    Ok(())
}

/// A copy inside a folder a harness manages itself (Claude's `skills/synced`, also read by
/// Cursor through `~/.claude`) is never removable and never a delivery destination, whichever
/// harness's source names it, as spelled or through a link into it.
#[test]
fn harness_managed_copies_have_no_removal_roots_and_take_no_delivery() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let project = fixture.path().join("project");
    let synced = home.join(".claude/skills/synced/org_user/pdf");
    let link = home.join(".cursor/skills/pdf");
    fs::create_dir_all(&synced)?;
    fs::create_dir_all(link.parent().ok_or("no parent")?)?;
    fs::create_dir_all(&project)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&synced, &link)?;
    let environment = HarnessEnvironment::for_home(&home);
    let mut snapshot = snapshot(&home, &project);
    apply_harness_inventory(&mut snapshot, &environment);
    let source = |harness: HarnessId, logical: &Path| NativeSourceRef {
        id: format!("{}-pdf", harness.wire_value()),
        harness,
        scope: Scope::User,
        project_id: None,
        logical_path: logical.display().to_string(),
        real_path: fs::canonicalize(logical)
            .unwrap_or_else(|_| logical.to_path_buf())
            .display()
            .to_string(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: "digest".into(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: domain::resource::SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    };
    let mut sources = vec![
        source(HarnessId::ClaudeCode, &synced),
        source(HarnessId::Cursor, &synced),
    ];
    if cfg!(unix) {
        sources.push(source(HarnessId::Cursor, &link));
    }
    for source in &sources {
        assert!(environment.is_harness_managed_source(source), "{source:?}");
        assert_eq!(
            native_source_removal_roots(&environment, &snapshot.projects, source),
            Vec::<PathBuf>::new(),
            "{source:?}"
        );
        for target in &snapshot.targets {
            assert!(
                !source_matches_target(&environment, source, target, ResourceKind::Skill),
                "{source:?} delivers into {}",
                target.id
            );
        }
    }
    let own = source(HarnessId::ClaudeCode, &home.join(".claude/skills/review"));
    assert!(!environment.is_harness_managed_source(&own));
    assert!(!native_source_removal_roots(&environment, &snapshot.projects, &own).is_empty());
    Ok(())
}

#[test]
fn deepseek_active_primary_and_shared_roots_have_distinct_targets() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let project = fixture.path().join("project");
    fs::create_dir_all(home.join(".dsh"))?;
    fs::create_dir_all(home.join(".agents"))?;
    fs::create_dir_all(&project)?;
    let environment = HarnessEnvironment::for_home(&home);
    let mut snapshot = snapshot(&home, &project);

    apply_harness_inventory(&mut snapshot, &environment);

    assert_eq!(
        environment.user_discovery_roots(HarnessId::DeepSeek),
        vec![home.join(".dsh"), home.join(".agents")]
    );
    let deepseek_targets = snapshot
        .targets
        .iter()
        .filter(|target| target.harness == HarnessId::DeepSeek && target.scope == Scope::User)
        .collect::<Vec<_>>();
    assert_eq!(deepseek_targets.len(), 2);
    assert!(deepseek_targets.iter().all(|target| target.available));
    assert!(
        deepseek_targets
            .iter()
            .any(|target| target.id == "deepseek:user:user"
                && target.install_root(ResourceKind::Skill) == home.join(".dsh"))
    );
    assert!(
        deepseek_targets
            .iter()
            .any(|target| target.id == "deepseek:user:shared-agents"
                && target.install_root(ResourceKind::Skill) == home.join(".agents"))
    );
    Ok(())
}

#[test]
fn inventory_keeps_custom_config_roots_and_codex_shared_skills_separate() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let claude = fixture.path().join("custom-claude");
    let codex = fixture.path().join("custom-codex");
    let cursor = fixture.path().join("custom-cursor");
    let opencode = fixture.path().join("custom-opencode");
    let project = fixture.path().join("project");
    for path in [&home, &claude, &codex, &cursor, &opencode, &project] {
        fs::create_dir_all(path)?;
    }
    fs::create_dir_all(home.join(".agents"))?;
    let mut environment = HarnessEnvironment::for_home(&home);
    environment.set_root_for_test(HarnessId::ClaudeCode, "config", claude.clone());
    environment.set_root_for_test(HarnessId::Codex, "config", codex.clone());
    environment.set_root_for_test(HarnessId::Cursor, "config", cursor);
    environment.set_root_for_test(HarnessId::OpenCode, "config", opencode.clone());
    environment.set_root_for_test(HarnessId::OpenCode, "default_config", opencode);
    let mut snapshot = snapshot(&home, &project);

    apply_harness_inventory(&mut snapshot, &environment);

    let user_target = |harness| {
        snapshot
            .targets
            .iter()
            .find(|target| target.harness == harness && target.scope == Scope::User)
            .ok_or_else(|| std::io::Error::other(format!("missing {harness:?} user target")))
    };
    let claude_target = user_target(HarnessId::ClaudeCode)?;
    assert_eq!(claude_target.root_path, claude.display().to_string());
    let claude_plugin = claude.join("skills/kitling");
    assert_eq!(
        claude_target.install_root(ResourceKind::Skill),
        claude_plugin
    );
    assert_eq!(
        claude_target.install_root(ResourceKind::Agent),
        claude_plugin
    );
    assert_eq!(
        claude_target.install_root(ResourceKind::Instruction),
        claude
    );

    let codex_target = user_target(HarnessId::Codex)?;
    assert_eq!(codex_target.root_path, codex.display().to_string());
    assert_eq!(codex_target.install_root(ResourceKind::Skill), home);
    assert_eq!(codex_target.install_root(ResourceKind::Agent), codex);
    assert!(
        !codex_target.supports_kind(ResourceKind::Command),
        "deprecated ~/.codex/prompts is not a delivery target"
    );
    assert!(codex_target.install_roots.command.is_none());
    assert!(codex_target.available);
    Ok(())
}

/// omp honours Pi's `PI_CODING_AGENT_DIR`: with it set both resolve one folder, and Pi's Target
/// (first in built-in order) writes the Skills, prompts and AGENTS.md there while omp's keeps
/// only its Agents, so no path has two writers.
#[test]
fn pi_and_omp_sharing_one_agent_folder_never_both_write_a_path() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let shared = fixture.path().join("agent");
    let project = fixture.path().join("project");
    for path in [&home, &shared, &project] {
        fs::create_dir_all(path)?;
    }
    let mut environment = HarnessEnvironment::for_home(&home);
    environment.set_root_for_test(HarnessId::Pi, "config", shared.clone());
    environment.set_root_for_test(HarnessId::Omp, "config", shared.clone());
    let mut snapshot = snapshot(&home, &project);

    apply_harness_inventory(&mut snapshot, &environment);

    let user_target = |harness| {
        snapshot
            .targets
            .iter()
            .find(|target| target.harness == harness && target.scope == Scope::User)
            .ok_or_else(|| std::io::Error::other(format!("missing {harness:?} user target")))
    };
    let pi = user_target(HarnessId::Pi)?;
    let omp = user_target(HarnessId::Omp)?;
    assert!(pi.available && omp.available);
    for kind in [
        ResourceKind::Skill,
        ResourceKind::Command,
        ResourceKind::Instruction,
    ] {
        assert!(pi.supports_kind(kind), "{kind:?}");
        assert!(!omp.supports_kind(kind), "{kind:?}");
    }
    assert_eq!(omp.install_root(ResourceKind::Agent), shared);
    Ok(())
}

#[test]
#[should_panic(expected = "tests must use")]
fn unit_tests_cannot_resolve_the_process_home() {
    let _ = HarnessEnvironment::from_current_process();
}

#[test]
fn codexs_skills_folder_is_shared_with_its_declared_readers() {
    let shared = shared_skill_folder(HarnessId::Codex);
    assert_eq!(
        shared,
        Some(engine::harness_catalog::SharedSkillFolder {
            folder: "~/.agents/skills".to_owned(),
            readers: vec![
                HarnessId::Cursor,
                HarnessId::DeepSeek,
                HarnessId::Pi,
                HarnessId::Omp,
                HarnessId::Gemini,
                HarnessId::Copilot,
                HarnessId::Amp,
            ],
        })
    );
    assert_eq!(shared_skill_folder(HarnessId::Pi), None);
    assert_eq!(shared_skill_folder(HarnessId::Gemini), None);
}

#[test]
fn skills_only_harnesses_take_skills_and_only_their_own_project_folders() -> TestResult {
    let fixture = TempDir::new()?;
    let home = fixture.path().join("home");
    let project = fixture.path().join("project");
    for path in [
        home.join(".gemini"),
        home.join(".config/amp"),
        project.clone(),
    ] {
        fs::create_dir_all(path)?;
    }
    let environment = HarnessEnvironment::for_home(&home);
    let snapshot = snapshot(&home, &project);
    let targets = crate::inventory::discover_targets(&snapshot.projects, &environment);
    let target = |harness, scope| {
        targets
            .iter()
            .find(|target| target.harness == harness && target.scope == scope)
            .ok_or_else(|| format!("{harness:?} {scope:?} target"))
    };
    let gemini = target(HarnessId::Gemini, Scope::User)?;
    assert!(gemini.available);
    assert_eq!(
        gemini.install_roots.skill.as_deref(),
        Some(home.join(".gemini").to_string_lossy().as_ref())
    );
    for kind in [
        ResourceKind::Agent,
        ResourceKind::Command,
        ResourceKind::Instruction,
    ] {
        assert!(!crate::spec::spec(HarnessId::Gemini).supports_kind(kind));
    }
    assert!(target(HarnessId::Gemini, Scope::Project)?.available);
    assert!(target(HarnessId::Amp, Scope::User)?.available);
    assert_eq!(
        target(HarnessId::Amp, Scope::Project).err().as_deref(),
        Some("Amp Project target"),
        "Amp has no Project target"
    );
    Ok(())
}

#[test]
fn a_skill_folder_belongs_to_the_first_harness_that_reads_or_writes_it() {
    let home = Path::new("/home/person");
    let environment = HarnessEnvironment::for_home(home);
    for (folder, owner) in [
        (".agents/skills", Some(HarnessId::Codex)),
        (".agents/skills/deploy", Some(HarnessId::Codex)),
        (".claude/skills", Some(HarnessId::ClaudeCode)),
        (".gemini/skills", Some(HarnessId::Gemini)),
        (".kiro/skills", Some(HarnessId::Kiro)),
        (".config/amp/skills", Some(HarnessId::Amp)),
        (".hermes/skills", None),
    ] {
        assert_eq!(
            skill_folder_owner(&environment, &home.join(folder), None),
            owner,
            "{folder}"
        );
    }
    assert_eq!(
        skill_folder_owner(
            &environment,
            &home.join(".gemini/skills"),
            Some(HarnessId::Gemini)
        ),
        None
    );
}

#[cfg(unix)]
#[test]
fn a_command_only_a_node_version_manager_installed_detects_its_harness() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;

    for folder in [
        ".nvm/versions/node/v22.1.0/bin",
        ".local/share/fnm/node-versions/v22.1.0/installation/bin",
        "Library/Application Support/fnm/node-versions/v22.1.0/installation/bin",
        "Library/pnpm",
        ".local/share/pnpm",
        "n/bin",
    ] {
        let home = TempDir::new()?;
        let environment = HarnessEnvironment::for_home(home.path());
        assert!(!environment.is_installed(HarnessId::ClaudeCode), "{folder}");

        let command = home.path().join(folder).join("claude");
        fs::create_dir_all(home.path().join(folder))?;
        fs::write(&command, "#!/bin/sh\n")?;
        fs::set_permissions(&command, fs::Permissions::from_mode(0o755))?;

        assert!(environment.is_installed(HarnessId::ClaudeCode), "{folder}");
        assert!(
            environment
                .detection_watch_roots()
                .contains(&DetectionWatchRoot::presence(command)),
            "{folder} is watched"
        );
    }
    Ok(())
}

/// Claude Code's `.claude.json` sits in the home folder beside `~/.claude`, and inside
/// `CLAUDE_CONFIG_DIR` once that names the root.
#[test]
fn claudes_mcp_settings_move_into_the_folder_its_variable_names() {
    let registry = HarnessRegistry::current();
    let home = PathBuf::from("/home/person");
    let default = HarnessEnvironment::resolve_with(registry, Some(home.clone()), Some(&|_| None));
    assert_eq!(
        default.mcp_settings_path(HarnessId::ClaudeCode),
        Some(home.join(".claude.json"))
    );
    let moved = HarnessEnvironment::resolve_with(
        registry,
        Some(home),
        Some(&|name| (name == "CLAUDE_CONFIG_DIR").then(|| PathBuf::from("/elsewhere/claude"))),
    );
    assert_eq!(
        moved.mcp_settings_path(HarnessId::ClaudeCode),
        Some(PathBuf::from("/elsewhere/claude/.claude.json"))
    );
}

/// A harness that reads several files uses the first that exists, and a new setup creates the
/// one its spec names.
#[test]
fn mcp_settings_are_the_first_existing_candidate_else_the_new_file() -> TestResult {
    let home = TempDir::new()?;
    let environment = HarnessEnvironment::for_home(home.path());
    let folder = home.path().join(".config/opencode");
    let path = || environment.mcp_settings_path(HarnessId::OpenCode);
    assert_eq!(path(), Some(folder.join("opencode.json")));
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("config.json"), "{}")?;
    assert_eq!(path(), Some(folder.join("config.json")));
    fs::write(folder.join("opencode.jsonc"), "{}")?;
    assert_eq!(path(), Some(folder.join("opencode.jsonc")));
    assert_eq!(environment.mcp_settings_path(HarnessId::Omp), None);
    Ok(())
}
