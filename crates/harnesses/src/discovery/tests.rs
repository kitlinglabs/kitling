use super::bundle::{read_bounded, read_bundle_with_limits};
use super::candidate_metadata::{body_description, read_candidate, suggested_skill_description};
use super::*;
use crate::error::HarnessError;
use crate::test_fixtures::TestResult;
use domain::discovery::{
    DiscoveryDiagnostic, DiscoveryDiagnosticKind, DiscoveryStatus, MetadataRepair,
};
use domain::resource::{InvocationSetting, ResourceKind};
use std::fs;
use tempfile::tempdir;

#[test]
fn discovery_excludes_transaction_sidecars_but_keeps_other_hidden_skills() -> TestResult {
    let home = tempdir()?;
    let root = home.path().join(".cursor/skills");
    let id = "3252acbc-93d0-4a73-9b03-2dd6de363d05";
    let names = [
        "visible".to_owned(),
        ".personal".to_owned(),
        format!(".visible.kitling-{id}.stage"),
        format!(".visible.kitling-{id}.backup"),
        format!(".visible.kitling-{id}.remove"),
    ];
    for name in &names {
        fs::create_dir_all(root.join(name))?;
        fs::write(
            root.join(name).join("SKILL.md"),
            "---\nname: visible\ndescription: fixture\n---\nFixture\n",
        )?;
    }
    // A removal quarantines a tracked alias under this name before unlinking it.
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        root.join("visible"),
        root.join(format!(".visible.kitling-{id}.alias")),
    )?;
    for suffix in ["journal.json".to_owned(), format!("journal.{id}.tmp")] {
        let path = root.join(format!(".visible.kitling-{id}.{suffix}"));
        fs::write(&path, b"{}")?;
        assert!(crate::filesystem::journal::is_transaction_sidecar(&path));
    }
    assert!(!crate::filesystem::journal::is_transaction_sidecar(
        &root.join(".visible.kitling-not-a-uuid.stage")
    ));
    let scan = discover_native_resources_for_harness(
        &HarnessEnvironment::for_home(home.path()),
        &[],
        HarnessId::Cursor,
    )?;
    assert!(scan.report.diagnostics.is_empty());
    assert_eq!(scan.candidates.len(), 1);
    assert_eq!(scan.candidates[0].item.locations.len(), 2);
    assert!(scan.candidates[0].item.locations.iter().all(|location| {
        names[..2]
            .iter()
            .any(|name| Path::new(&location.logical_path).ends_with(name))
    }));
    Ok(())
}

#[test]
fn a_placeholder_kitling_wrote_for_amp_is_never_discovered() -> TestResult {
    let home = tempdir()?;
    let environment = HarnessEnvironment::for_home(home.path());
    crate::skill_placeholders::write(&environment, HarnessId::Amp, "release-notes")?;
    let skills = home.path().join(".config/amp/skills");
    fs::create_dir_all(skills.join("mine"))?;
    fs::write(
        skills.join("mine/SKILL.md"),
        "---\nname: mine\ndescription: fixture\n---\nFixture\n",
    )?;
    let scan = discover_native_resources_for_harness(&environment, &[], HarnessId::Amp)?;
    let paths = scan
        .candidates
        .iter()
        .flat_map(|candidate| &candidate.item.locations)
        .map(|location| location.logical_path.clone())
        .collect::<Vec<_>>();
    assert!(paths.iter().any(|path| path.ends_with("mine")), "{paths:?}");
    assert!(
        !paths.iter().any(|path| path.contains("release-notes")),
        "{paths:?}"
    );
    Ok(())
}

#[test]
fn single_harness_discovery_filters_candidates_to_its_harness() -> TestResult {
    let home = tempdir()?;
    let cursor_skill = home.path().join(".cursor/skills/review");
    let codex_skill = home.path().join(".codex/skills/ship");
    fs::create_dir_all(&cursor_skill)?;
    fs::create_dir_all(&codex_skill)?;
    fs::write(
        cursor_skill.join("SKILL.md"),
        "---\nname: review\ndescription: Review\n---\n\n# Review\n",
    )?;
    fs::write(
        codex_skill.join("SKILL.md"),
        "---\nname: ship\ndescription: Ship\n---\n\n# Ship\n",
    )?;

    let scan = discover_native_resources_for_harness(
        &HarnessEnvironment::for_home(home.path()),
        &[],
        HarnessId::Cursor,
    )?;
    assert!(!scan.candidates.is_empty());
    assert!(scan.candidates.iter().all(|candidate| {
        candidate
            .item
            .locations
            .iter()
            .all(|location| location.harness == HarnessId::Cursor)
    }));
    Ok(())
}

#[test]
fn harness_managed_skill_folders_are_never_discovered() -> TestResult {
    let home = tempdir()?;
    let codex_skills = home.path().join(".codex/skills");
    let claude_skills = home.path().join(".claude/skills");
    for (path, name) in [
        (codex_skills.join(".system/imagegen"), "imagegen"),
        (codex_skills.join("ship"), "ship"),
        (claude_skills.join("synced/org_user/pdf"), "pdf"),
        (claude_skills.join("review"), "review"),
    ] {
        fs::create_dir_all(&path)?;
        fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test\n---\n\n# {name}\n"),
        )?;
    }
    fs::write(claude_skills.join("synced/org_user/manifest.json"), "{}")?;
    let environment = HarnessEnvironment::for_home(home.path());
    let names = |harness| -> TestResult<Vec<String>> {
        let mut names = discover_native_resources_for_harness(&environment, &[], harness)?
            .candidates
            .into_iter()
            .map(|candidate| candidate.item.name)
            .collect::<Vec<_>>();
        names.sort();
        Ok(names)
    };

    assert_eq!(names(HarnessId::Cursor)?, ["review", "ship"]);
    assert_eq!(names(HarnessId::Codex)?, ["ship"]);
    assert_eq!(names(HarnessId::ClaudeCode)?, ["review"]);
    Ok(())
}

#[test]
fn incremental_content_edit_reuses_other_bundles_and_matches_forced_discovery() -> TestResult {
    let home = tempdir()?;
    let environment = HarnessEnvironment::for_home(home.path());
    let root = home.path().join(".cursor/skills");
    for name in ["one", "two", "three"] {
        fs::create_dir_all(root.join(name))?;
        fs::write(
            root.join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: fixture\n---\nAAAA\n"),
        )?;
        fs::write(root.join(name).join("support.txt"), b"support")?;
    }
    let previous = discover_native_resources_for_harness(&environment, &[], HarnessId::Cursor)?;
    let changed = root.join("one/SKILL.md");
    let file = fs::File::open(&changed)?;
    let modified = file.metadata()?.modified()?;
    let content = fs::read_to_string(&changed)?.replace("AAAA", "BBBB");
    fs::write(&changed, content)?;
    file.set_times(fs::FileTimes::new().set_modified(modified))?;
    let hints = [changed];
    let mut reuse = DiscoveryReuse::new(Some(&previous), &hints);
    let incremental = discover_with_reuse(&environment, &[], [HarnessId::Cursor], &mut reuse);
    assert_eq!(reuse.bundles_read, 1);
    assert_eq!(reuse.bundles_reused, 2);
    let untouched = |scan: &DiscoveryScan| {
        scan.candidates
            .iter()
            .find(|c| c.item.name == "two")
            .map(|candidate| candidate.files.clone())
            .ok_or("untouched candidate missing")
    };
    assert!(std::sync::Arc::ptr_eq(
        &untouched(&previous)?,
        &untouched(&incremental)?
    ));
    let forced = discover_native_resources_for_harness(&environment, &[], HarnessId::Cursor)?;
    assert_eq!(incremental.candidates, forced.candidates);

    fs::rename(root.join("one"), root.join("renamed"))?;
    fs::remove_dir_all(root.join("three"))?;
    fs::create_dir_all(root.join("new"))?;
    fs::write(
        root.join("new/SKILL.md"),
        "---\nname: new\ndescription: fixture\n---\nnew\n",
    )?;
    let root_hints = [root];
    let after_topology = refresh_native_resources_for_harness(
        &environment,
        &[],
        HarnessId::Cursor,
        Some(&incremental),
        &root_hints,
    )?;
    let forced = discover_native_resources_for_harness(&environment, &[], HarnessId::Cursor)?;
    assert_eq!(after_topology.candidates, forced.candidates);
    Ok(())
}

fn test_limits(files: usize, file_bytes: u64, total_bytes: u64) -> BundleLimits {
    BundleLimits {
        file_bytes,
        total_bytes,
        files,
    }
}

fn assert_private_diagnostics(diagnostics: &[DiscoveryDiagnostic], root: &Path, secret: &str) {
    let root = root.to_string_lossy().into_owned();
    for diagnostic in diagnostics {
        let message = diagnostic.to_string();
        let serialized = serde_json::to_string(diagnostic)
            .unwrap_or_else(|error| panic!("diagnostic should serialize: {error}"));
        for rendered in [message, serialized] {
            assert!(
                !rendered.contains(&root) && !rendered.contains(secret),
                "{rendered}"
            );
        }
    }
}

#[test]
fn oversized_bundle_files_are_skipped_before_content_reads() -> TestResult {
    let bundle = tempdir()?;
    let secret = "oversized-file-secret";
    fs::write(bundle.path().join("oversized.md"), secret.as_bytes())?;
    fs::write(bundle.path().join("accepted.md"), b"ok")?;
    let mut diagnostics = Vec::new();

    let files = read_bundle_with_limits(bundle.path(), &mut diagnostics, test_limits(4, 4, 16))?;

    assert_eq!(files.len(), 1);
    assert_eq!(files[0].manifest.relative_path, "accepted.md");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == DiscoveryDiagnosticKind::OversizedFile)
    );
    assert_private_diagnostics(&diagnostics, bundle.path(), secret);
    Ok(())
}

#[test]
fn file_count_overflow_stops_traversal_before_content_reads() -> TestResult {
    let bundle = tempdir()?;
    let secret = "file-count-secret";
    for index in 0..3 {
        fs::write(
            bundle.path().join(format!("file-{index}.md")),
            format!("{secret}-{index}"),
        )?;
    }
    let mut diagnostics = Vec::new();

    let files = read_bundle_with_limits(bundle.path(), &mut diagnostics, test_limits(2, 64, 256))?;

    assert!(files.is_empty());
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == DiscoveryDiagnosticKind::FileCountLimitExceeded)
    );
    assert_private_diagnostics(&diagnostics, bundle.path(), secret);
    Ok(())
}

#[test]
fn total_byte_overflow_is_rejected_from_metadata_before_content_reads() -> TestResult {
    let bundle = tempdir()?;
    let secret = "total-byte-secret";
    fs::write(bundle.path().join("first.md"), format!("{secret}-one"))?;
    fs::write(bundle.path().join("second.md"), format!("{secret}-two"))?;
    let mut diagnostics = Vec::new();

    let files = read_bundle_with_limits(bundle.path(), &mut diagnostics, test_limits(4, 64, 8))?;

    assert!(files.is_empty());
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == DiscoveryDiagnosticKind::TotalByteLimitExceeded)
    );
    assert_private_diagnostics(&diagnostics, bundle.path(), secret);
    Ok(())
}

#[test]
fn missing_entrypoint_blocks_automatic_adoption() -> TestResult {
    let bundle = tempdir()?;
    fs::write(bundle.path().join("supporting.md"), b"supporting content")?;
    let entrypoint = bundle.path().join("SKILL.md");
    let mut diagnostics = Vec::new();

    let candidate = read_candidate(
        &mut DiscoveryReuse::new(None, &[]),
        bundle.path(),
        &entrypoint,
        super::scan::ScanOrigin {
            harness: HarnessId::Codex,
            scope: Scope::User,
            project_id: None,
            project_root: None,
        },
        ResourceKind::Skill,
        RepresentationFormat::AgentSkill,
        &mut diagnostics,
    )?
    .ok_or("supporting file should produce a review candidate")?;

    assert_eq!(candidate.item.status, DiscoveryStatus::Blocked);
    assert!(candidate.item.diagnostics.iter().any(|diagnostic| {
        diagnostic == "Skipped bundle because its entrypoint could not be read"
    }));
    assert!(
        candidate
            .files
            .iter()
            .all(|file| file.manifest.relative_path != "SKILL.md")
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn bounded_reads_reject_fifos_and_nested_symlinks_without_blocking() -> TestResult {
    let bundle = tempdir()?;
    let fifo = bundle.path().join("pipe.md");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()?
            .success()
    );
    assert!(matches!(
        read_bounded(&fifo, 10, 0, false),
        Err(HarnessError::SpecialFile(path)) if path == fifo
    ));

    fs::write(bundle.path().join("real.md"), b"outside")?;
    let link = bundle.path().join("link.md");
    std::os::unix::fs::symlink(bundle.path().join("real.md"), &link)?;
    assert!(matches!(
        read_bounded(&link, 10, 7, false),
        Err(HarnessError::SymbolicLink(path)) if path == link
    ));
    assert_eq!(read_bounded(&link, 10, 7, true)?, b"outside");
    Ok(())
}

#[test]
fn bounded_reads_include_only_one_probe_byte_beyond_the_limit() -> TestResult {
    let bundle = tempdir()?;
    let file = bundle.path().join("bounded.md");
    fs::write(&file, b"0123456789")?;

    let content = read_bounded(&file, 3, 10, false)?;
    assert_eq!(content, b"0123");
    assert!(
        content.capacity() <= 4,
        "the reservation is exactly what can be consumed, the probe byte included"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn special_discovery_roots_are_skipped_without_content_reads() -> TestResult {
    let special = Path::new("/dev/null");
    if !special.exists() {
        return Ok(());
    }
    let mut diagnostics = Vec::new();

    let files = read_bundle_with_limits(special, &mut diagnostics, test_limits(4, 64, 256))?;

    assert!(files.is_empty());
    assert_eq!(
        diagnostics
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        vec!["Skipped special file at a discovery root".to_owned()]
    );
    assert_private_diagnostics(&diagnostics, special, "null");
    Ok(())
}

#[test]
fn discovers_a_skill_with_its_nested_files_shared_between_clones() -> TestResult {
    let home = tempdir()?;
    let skill = home.path().join(".cursor/skills/review");
    fs::create_dir_all(skill.join("references"))?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: Review code\n---\n\n# Review\n",
    )?;
    fs::write(skill.join("references/guide.md"), "guide")?;
    let environment = HarnessEnvironment::for_home(home.path());
    let scan = discover_native_resources(&environment, &[])?;
    assert_eq!(scan.report.items.len(), 1);
    assert_eq!(scan.report.items[0].status, DiscoveryStatus::New);
    assert_eq!(scan.candidates[0].files.len(), 2);
    let cloned = scan.candidates[0].clone();
    assert!(std::sync::Arc::ptr_eq(
        &scan.candidates[0].files,
        &cloned.files
    ));
    Ok(())
}

#[test]
fn treats_skill_entrypoint_directory_as_one_bundle() -> TestResult {
    let home = tempdir()?;
    let skill = home.path().join(".cursor/skills/review");
    fs::create_dir_all(skill.join("references/nested"))?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: Review code\n---\n\n# Review\n",
    )?;
    fs::write(skill.join("references/nested/SKILL.md"), "support content")?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;

    assert_eq!(scan.candidates.len(), 1);
    assert_eq!(scan.candidates[0].item.name, "review");
    assert!(
        scan.candidates[0]
            .files
            .iter()
            .any(|file| file.manifest.relative_path == "references/nested/SKILL.md")
    );
    Ok(())
}

/// A Command without its Harness's model-invocation field reads as the Harness does: Claude Code
/// lets the model run a command unless `disable-model-invocation: true` says otherwise. Codex
/// declares no such field, and its custom prompts stay user-only.
#[test]
fn a_command_without_a_model_invocation_field_reads_as_its_harness_does() -> TestResult {
    let home = tempdir()?;
    let commands = home.path().join(".claude/commands");
    fs::create_dir_all(&commands)?;
    fs::write(
        commands.join("standup.md"),
        "Summarise yesterday's commits.\n",
    )?;
    fs::write(
        commands.join("deploy.md"),
        "---\ndisable-model-invocation: true\n---\n\nDeploy the app.\n",
    )?;
    let prompts = home.path().join(".codex/prompts");
    fs::create_dir_all(&prompts)?;
    fs::write(prompts.join("explain.md"), "Explain this code.\n")?;
    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    let command = |harness: HarnessId, name: &str| {
        scan.candidates
            .iter()
            .find(|candidate| {
                candidate.item.kind == ResourceKind::Command
                    && candidate
                        .item
                        .locations
                        .iter()
                        .any(|location| location.harness == harness)
                    && candidate.item.name == name
            })
            .map(|candidate| candidate.invocation_policy.allow_model_invocation)
            .ok_or_else(|| std::io::Error::other(format!("{name} should be discovered")))
    };
    assert!(command(HarnessId::ClaudeCode, "standup")?);
    assert!(!command(HarnessId::ClaudeCode, "deploy")?);
    assert!(!command(HarnessId::Codex, "explain")?);
    Ok(())
}

#[test]
fn parses_native_invocation_metadata_without_rewriting_source() -> TestResult {
    let home = tempdir()?;
    let skill = home.path().join(".claude/skills/review");
    fs::create_dir_all(&skill)?;
    let content = "---\nname: review\ndescription: Review code\ndisable-model-invocation: true\nuser-invocable: false\ncustom: retain\n---\n\n# Review\n";
    fs::write(skill.join("SKILL.md"), content)?;
    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    let candidate = scan
        .candidates
        .iter()
        .find(|candidate| candidate.item.kind == ResourceKind::Skill)
        .ok_or_else(|| std::io::Error::other("skill should be discovered"))?;
    assert!(!candidate.invocation_policy.allow_model_invocation);
    assert_eq!(candidate.invocation_policy.user, InvocationSetting::Deny);
    assert_eq!(fs::read_to_string(skill.join("SKILL.md"))?, content);
    Ok(())
}

#[test]
fn a_run_setting_with_a_comment_or_capitals_is_read() -> TestResult {
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".codex"))?;
    let environment = HarnessEnvironment::for_home(home.path());
    for (harness, folder, header, openai, expected) in [
        (
            HarnessId::ClaudeCode,
            ".claude/skills/deploy",
            "disable-model-invocation: true # deploys to prod\nuser-invocable: TRUE",
            None,
            (false, InvocationSetting::Allow),
        ),
        (
            HarnessId::Cursor,
            ".cursor/skills/lint",
            "autoinvoke: False\nuser-invocable: false # model only",
            None,
            (false, InvocationSetting::Deny),
        ),
        (
            HarnessId::Codex,
            ".agents/skills/release",
            "license: MIT",
            Some("policy:\n  allow_implicit_invocation: false # manual\n"),
            (false, InvocationSetting::Inherit),
        ),
    ] {
        let skill = home.path().join(folder);
        fs::create_dir_all(skill.join("agents"))?;
        fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: tool\ndescription: A tool\n{header}\n---\n"),
        )?;
        if let Some(openai) = openai {
            fs::write(skill.join("agents/openai.yaml"), openai)?;
        }
        let scan = discover_native_resources_for_harness(&environment, &[], harness)?;
        let policies = scan
            .candidates
            .iter()
            .filter(|candidate| {
                candidate
                    .item
                    .locations
                    .iter()
                    .any(|location| Path::new(&location.logical_path).ends_with(folder))
            })
            .map(|candidate| {
                let policy = candidate.invocation_policy;
                (policy.allow_model_invocation, policy.user)
            })
            .collect::<Vec<_>>();
        assert_eq!(policies, [expected], "{folder}");
    }
    Ok(())
}

#[test]
fn parses_codex_invocation_policy_from_supplemental_metadata() -> TestResult {
    let home = tempdir()?;
    let disabled = home.path().join(".agents/skills/disabled");
    let enabled = home.path().join(".agents/skills/enabled");
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(disabled.join("agents"))?;
    fs::create_dir_all(&enabled)?;
    fs::write(
        disabled.join("SKILL.md"),
        "---\nname: disabled\ndescription: Disabled\n---\n",
    )?;
    fs::write(
        disabled.join("agents/openai.yaml"),
        "interface:\n  display_name: Disabled\npolicy:\n  allow_implicit_invocation: false\n",
    )?;
    fs::write(
        enabled.join("SKILL.md"),
        "---\nname: enabled\ndescription: Enabled\n---\n",
    )?;

    let scan = discover_native_resources_for_harness(
        &HarnessEnvironment::for_home(home.path()),
        &[],
        HarnessId::Codex,
    )?;
    let disabled = scan
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "disabled")
        .ok_or_else(|| std::io::Error::other("disabled Codex skill missing"))?;
    let enabled = scan
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "enabled")
        .ok_or_else(|| std::io::Error::other("enabled Codex skill missing"))?;
    assert!(!disabled.invocation_policy.allow_model_invocation);
    assert!(enabled.invocation_policy.allow_model_invocation);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn discovers_deepseek_direct_skill_and_instruction_surfaces() -> TestResult {
    let home = tempdir()?;
    let deepseek_skills = home.path().join(".dsh/skills");
    let review = deepseek_skills.join("review");
    let nested = deepseek_skills.join("group/nested");
    let system = deepseek_skills.join(".system/internal");
    fs::create_dir_all(&review)?;
    fs::create_dir_all(&nested)?;
    fs::create_dir_all(&system)?;
    fs::write(
        review.join("SKILL.md"),
        "---\nname: review\ndescription: Review code\ndisable-model-invocation: true\nuser-invocable: false\n---\n\n# Review\n",
    )?;
    fs::write(
        deepseek_skills.join("flat.md"),
        "---\nname: flat\ndescription: Flat skill\n---\n\n# Flat\n",
    )?;
    fs::write(
        nested.join("SKILL.md"),
        "---\nname: nested\ndescription: Nested\n---\n",
    )?;
    fs::write(
        system.join("SKILL.md"),
        "---\nname: internal\ndescription: Internal\n---\n",
    )?;
    fs::write(
        home.path().join(".dsh/AGENTS.md"),
        "# Shared instructions\n",
    )?;

    let project = tempdir()?;
    fs::write(project.path().join("AGENTS.md"), "# Shared instructions\n")?;
    let scan = discover_native_resources(
        &HarnessEnvironment::for_home(home.path()),
        &[Project {
            id: "project-1".into(),
            name: "Project".into(),
            path: project.path().to_string_lossy().into_owned(),
            resource_ids: Vec::new(),
        }],
    )?;

    let user_deepseek = scan
        .candidates
        .iter()
        .filter(|candidate| {
            candidate.item.locations.iter().any(|location| {
                location.harness == HarnessId::DeepSeek && location.scope == Scope::User
            })
        })
        .collect::<Vec<_>>();
    assert!(
        user_deepseek
            .iter()
            .any(|candidate| candidate.item.name == "review")
    );
    assert!(
        user_deepseek
            .iter()
            .any(|candidate| candidate.item.name == "flat")
    );
    assert!(
        !user_deepseek
            .iter()
            .any(|candidate| candidate.item.name == "nested")
    );
    assert!(
        !user_deepseek
            .iter()
            .any(|candidate| candidate.item.name == "internal")
    );
    let review_candidate = user_deepseek
        .iter()
        .find(|candidate| candidate.item.name == "review")
        .ok_or_else(|| std::io::Error::other("DeepSeek review skill missing"))?;
    assert!(!review_candidate.invocation_policy.allow_model_invocation);
    assert_eq!(
        review_candidate.invocation_policy.user,
        InvocationSetting::Deny
    );

    let instructions = scan
        .candidates
        .iter()
        .filter(|candidate| {
            candidate.item.kind == ResourceKind::Instruction
                && candidate
                    .item
                    .locations
                    .iter()
                    .any(|location| location.harness == HarnessId::DeepSeek)
        })
        .collect::<Vec<_>>();
    assert_eq!(instructions.len(), 1);
    assert!(instructions.iter().any(|candidate| {
        candidate.item.locations.iter().any(|location| {
            location.scope == Scope::User && location.relative_path.as_deref() == Some("AGENTS.md")
        })
    }));
    assert!(!instructions.iter().any(|candidate| {
        candidate.item.locations.iter().any(|location| {
            location.scope == Scope::Project
                && location.relative_path.as_deref() == Some("AGENTS.md")
        })
    }));
    Ok(())
}

#[test]
fn shared_agents_are_discovered_by_cursor_but_not_gated_harnesses() -> TestResult {
    let home = tempdir()?;
    let skill = home.path().join(".agents/skills/shared");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: shared\ndescription: Shared\n---\n\n# Shared\n",
    )?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;

    assert!(scan.candidates.iter().any(|candidate| {
        candidate.item.name == "shared"
            && candidate.item.locations.iter().any(|location| {
                location.harness == HarnessId::Cursor && location.scope == Scope::User
            })
    }));
    assert!(!scan.candidates.iter().any(|candidate| {
        candidate.item.locations.iter().any(|location| {
            matches!(
                location.harness,
                HarnessId::Codex | HarnessId::DeepSeek | HarnessId::Pi | HarnessId::Omp
            )
        })
    }));
    Ok(())
}

fn candidate_names(
    scan: &DiscoveryScan,
    harness: HarnessId,
    scope: Scope,
    kind: ResourceKind,
) -> std::collections::BTreeSet<String> {
    scan.candidates
        .iter()
        .filter(|candidate| {
            candidate.item.kind == kind
                && candidate
                    .item
                    .locations
                    .iter()
                    .any(|location| location.harness == harness && location.scope == scope)
        })
        .map(|candidate| candidate.item.name.clone())
        .collect()
}

#[test]
fn discovers_pi_user_skill_command_and_instruction_surfaces() -> TestResult {
    let home = tempdir()?;
    let pi = home.path().join(".pi/agent");
    let skill = |path: &Path, name: &str| -> std::io::Result<()> {
        fs::create_dir_all(path)?;
        fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name} skill\n---\n\n# {name}\n"),
        )
    };
    skill(&pi.join("skills/folder"), "folder")?;
    skill(&pi.join("skills/group/nested"), "nested")?;
    fs::write(
        pi.join("skills/loose.md"),
        "---\nname: loose\ndescription: Loose skill\n---\n\n# Loose\n",
    )?;
    skill(&home.path().join(".agents/skills/shared"), "shared")?;
    fs::write(
        home.path().join(".agents/skills/ignored.md"),
        "---\nname: ignored\ndescription: Ignored\n---\n",
    )?;
    fs::create_dir_all(pi.join("prompts/sub"))?;
    fs::write(
        pi.join("prompts/review.md"),
        "---\ndescription: Review staged changes\n---\nReview $ARGUMENTS\n",
    )?;
    fs::write(pi.join("prompts/sub/hidden.md"), "Nested prompt\n")?;
    fs::write(pi.join("AGENTS.md"), "# Pi instructions\n")?;
    fs::create_dir_all(pi.join("extensions"))?;
    fs::write(pi.join("extensions/tool.ts"), "export default () => {};\n")?;
    let secret = "pi-secret-token-never-read";
    fs::write(pi.join("auth.json"), format!("{{\"key\":\"{secret}\"}}"))?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;

    assert_eq!(
        candidate_names(&scan, HarnessId::Pi, Scope::User, ResourceKind::Skill),
        ["folder", "loose", "nested", "shared"]
            .map(str::to_owned)
            .into()
    );
    assert_eq!(
        candidate_names(&scan, HarnessId::Pi, Scope::User, ResourceKind::Command),
        ["review".to_owned()].into()
    );
    assert_eq!(
        candidate_names(&scan, HarnessId::Pi, Scope::User, ResourceKind::Instruction).len(),
        1
    );
    assert!(!scan.candidates.iter().any(|candidate| {
        candidate.item.kind == ResourceKind::Agent
            && candidate
                .item
                .locations
                .iter()
                .any(|location| location.harness == HarnessId::Pi)
    }));
    assert!(!format!("{scan:?}").contains(secret));
    Ok(())
}

#[test]
fn pi_instruction_is_the_first_context_file_pi_loads() -> TestResult {
    let home = tempdir()?;
    let pi = home.path().join(".pi/agent");
    fs::create_dir_all(&pi)?;
    fs::write(pi.join("CLAUDE.md"), "# Pi via CLAUDE.md\n")?;
    let instruction_paths = |home: &Path| -> TestResult<Vec<String>> {
        let scan = discover_native_resources(&HarnessEnvironment::for_home(home), &[])?;
        Ok(scan
            .candidates
            .iter()
            .filter(|candidate| candidate.item.kind == ResourceKind::Instruction)
            .flat_map(|candidate| candidate.item.locations.iter())
            .filter(|location| location.harness == HarnessId::Pi)
            .map(|location| location.logical_path.clone())
            .collect())
    };

    assert_eq!(
        instruction_paths(home.path())?,
        [pi.join("CLAUDE.md").to_string_lossy().into_owned()]
    );
    fs::write(pi.join("AGENTS.md"), "# Pi via AGENTS.md\n")?;
    assert_eq!(
        instruction_paths(home.path())?,
        [pi.join("AGENTS.md").to_string_lossy().into_owned()]
    );
    Ok(())
}

#[test]
fn discovers_pi_project_skill_and_prompt_surfaces() -> TestResult {
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".pi/agent"))?;
    let project = tempdir()?;
    let root = project.path();
    fs::create_dir_all(root.join(".pi/skills/deep/inner"))?;
    fs::write(
        root.join(".pi/skills/deep/inner/SKILL.md"),
        "---\nname: inner\ndescription: Inner\n---\n",
    )?;
    fs::write(
        root.join(".pi/skills/top.md"),
        "---\nname: top\ndescription: Top\n---\n",
    )?;
    fs::create_dir_all(root.join(".agents/skills/agents-skill"))?;
    fs::write(
        root.join(".agents/skills/agents-skill/SKILL.md"),
        "---\nname: agents-skill\ndescription: Shared\n---\n",
    )?;
    fs::write(
        root.join(".agents/skills/stray.md"),
        "---\nname: stray\ndescription: Stray\n---\n",
    )?;
    fs::create_dir_all(root.join(".pi/prompts"))?;
    fs::write(
        root.join(".pi/prompts/ship.md"),
        "---\ndescription: Ship it\n---\nShip $1\n",
    )?;

    let scan = discover_native_resources(
        &HarnessEnvironment::for_home(home.path()),
        &[Project {
            id: "project-1".into(),
            name: "Project".into(),
            path: root.to_string_lossy().into_owned(),
            resource_ids: Vec::new(),
        }],
    )?;

    assert_eq!(
        candidate_names(&scan, HarnessId::Pi, Scope::Project, ResourceKind::Skill),
        ["agents-skill", "inner", "top"].map(str::to_owned).into()
    );
    assert_eq!(
        candidate_names(&scan, HarnessId::Pi, Scope::Project, ResourceKind::Command),
        ["ship".to_owned()].into()
    );
    Ok(())
}

/// omp reads a Skill only directly inside a skills folder, its task agents and prompt templates,
/// and AGENTS.md; its credential database is never read.
#[test]
fn discovers_omp_user_surfaces_one_skill_level_deep() -> TestResult {
    let home = tempdir()?;
    let omp = home.path().join(".omp/agent");
    let skill = |path: &Path, name: &str| -> std::io::Result<()> {
        fs::create_dir_all(path)?;
        fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name} skill\n---\n\n# {name}\n"),
        )
    };
    skill(&omp.join("skills/folder"), "folder")?;
    skill(&omp.join("skills/group/nested"), "nested")?;
    skill(&home.path().join(".agents/skills/shared"), "shared")?;
    skill(&home.path().join(".agents/skills/group/deep"), "deep")?;
    fs::create_dir_all(omp.join("agents"))?;
    fs::write(
        omp.join("agents/reviewer.md"),
        "---\nname: reviewer\ndescription: Reviews diffs\ntools: read, grep\n---\nReview.\n",
    )?;
    fs::create_dir_all(omp.join("prompts"))?;
    fs::write(
        omp.join("prompts/ship.md"),
        "---\ndescription: Ship it\n---\nShip $ARGUMENTS\n",
    )?;
    fs::write(omp.join("AGENTS.md"), "# omp instructions\n")?;
    let secret = "omp-secret-token-never-read";
    fs::write(omp.join("agent.db"), secret)?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;

    let names = |kind| candidate_names(&scan, HarnessId::Omp, Scope::User, kind);
    assert_eq!(
        names(ResourceKind::Skill),
        ["folder", "shared"].map(str::to_owned).into()
    );
    assert_eq!(names(ResourceKind::Agent), ["reviewer".to_owned()].into());
    assert_eq!(names(ResourceKind::Command), ["ship".to_owned()].into());
    assert_eq!(names(ResourceKind::Instruction).len(), 1);
    let format_of = |name: &str| {
        scan.candidates
            .iter()
            .filter(|candidate| candidate.item.name == name)
            .flat_map(|candidate| &candidate.item.locations)
            .find(|location| location.harness == HarnessId::Omp)
            .map(|location| location.format)
    };
    assert_eq!(
        format_of("reviewer"),
        Some(domain::resource::RepresentationFormat::OmpAgentMarkdown)
    );
    assert_eq!(
        format_of("ship"),
        Some(domain::resource::RepresentationFormat::OmpPromptMarkdown)
    );
    assert!(!format!("{scan:?}").contains(secret));
    Ok(())
}

#[test]
fn cursor_discovers_documented_user_compatibility_roots() -> TestResult {
    let home = tempdir()?;
    let roots = [
        (".agents", "agents-skill"),
        (".claude", "claude-skill"),
        (".codex", "codex-skill"),
        (".cursor", "cursor-skill"),
    ];
    for (root, name) in roots {
        let skill = home.path().join(root).join("skills").join(name);
        fs::create_dir_all(&skill)?;
        fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Cursor compatibility\n---\n\n# {name}\n"),
        )?;
    }

    let environment = HarnessEnvironment::for_home(home.path());
    let scan = discover_native_resources_for_harness(&environment, &[], HarnessId::Cursor)?;

    for (root, name) in roots {
        assert!(scan.candidates.iter().any(|candidate| {
            candidate.item.name == name
                && candidate.item.locations.iter().any(|location| {
                    location.harness == HarnessId::Cursor
                        && Path::new(&location.logical_path)
                            == home.path().join(root).join("skills").join(name)
                })
        }));
    }
    Ok(())
}

#[test]
fn deepseek_does_not_scan_project_shared_agents_without_dsh() -> TestResult {
    let home = tempdir()?;
    let project = tempdir()?;
    let skill = project.path().join(".agents/skills/shared");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: shared\ndescription: Shared\n---\n\n# Shared\n",
    )?;
    let project = Project {
        id: "project-1".into(),
        name: "Project".into(),
        path: project.path().to_string_lossy().into_owned(),
        resource_ids: Vec::new(),
    };

    let scan = discover_native_resources_for_harness(
        &HarnessEnvironment::for_home(home.path()),
        &[project],
        HarnessId::DeepSeek,
    )?;

    assert!(!scan.candidates.iter().any(|candidate| {
        candidate.item.locations.iter().any(|location| {
            location.harness == HarnessId::DeepSeek && Path::new(&location.logical_path) == skill
        })
    }));
    Ok(())
}

#[test]
fn overridden_codex_watch_roots_follow_adapter_layouts() -> TestResult {
    let home = tempdir()?;
    let custom = home.path().join("custom-config");
    fs::create_dir(&custom)?;
    let mut environment = HarnessEnvironment::for_home(home.path());
    environment.set_root_for_test(HarnessId::Codex, "config", custom.clone());
    let roots = discovery_watch_roots_for_harnesses(&environment, &[], [HarnessId::Codex]);
    assert!(roots.contains(&custom.join("prompts")));
    assert!(roots.contains(&custom.join("agents")));
    assert!(roots.contains(&custom.join("AGENTS.md")));
    assert!(roots.iter().any(|root| {
        home.path()
            .join(".agents/skills/review/SKILL.md")
            .starts_with(root)
    }));
    assert!(
        !roots
            .iter()
            .any(|root| custom.join("sessions/session.jsonl").starts_with(root))
    );
    assert!(
        !roots
            .iter()
            .any(|root| custom.join("history.jsonl").starts_with(root))
    );
    assert!(!roots.contains(&home.path().to_path_buf()));
    Ok(())
}

#[test]
fn dirty_paths_touch_their_ancestors_descendants_and_themselves() {
    let dirty = DirtyPaths::new(&[PathBuf::from("/lib/skills/a"), PathBuf::from("/other")]);
    assert!(dirty.touches(Path::new("/lib/skills/a")));
    assert!(dirty.touches(Path::new("/lib/skills/a/SKILL.md")));
    assert!(dirty.touches(Path::new("/lib/skills")));
    assert!(dirty.touches(Path::new("/other/nested")));
    assert!(!dirty.touches(Path::new("/lib/skills/ab")));
    assert!(!dirty.touches(Path::new("/lib/skills/b")));
    assert!(!dirty.touches(Path::new("/lib/skills-a")));
    assert!(!DirtyPaths::default().touches(Path::new("/lib")));
}

#[test]
fn project_watch_roots_exclude_the_repo_root_and_unbounded_sources() -> TestResult {
    let project = tempdir()?;
    let project_path = project.path().to_path_buf();
    fs::create_dir(project_path.join(".dsh"))?;
    let roots = project_discovery_watch_roots(&[Project {
        id: "project-1".into(),
        name: "Project".into(),
        path: project_path.to_string_lossy().into_owned(),
        resource_ids: Vec::new(),
    }]);

    assert!(!roots.contains(&project_path));
    assert!(!roots.contains(&project_path.join("AGENTS.md")));
    assert!(!roots.contains(&project_path.join("CLAUDE.md")));
    assert!(roots.contains(&project_path.join(".claude/skills")));
    assert!(roots.contains(&project_path.join(".codex/agents")));
    assert!(roots.contains(&project_path.join(".codex/prompts")));
    assert!(roots.contains(&project_path.join(".agents/skills")));
    assert!(!roots.iter().any(|root| root.ends_with("src")));
    assert!(!roots.iter().any(|root| root.ends_with("Cargo.toml")));
    Ok(())
}

#[test]
fn active_primary_roots_discover_shared_deepseek_skill_with_real_logical_path() -> TestResult {
    let home = tempdir()?;
    let shared = home.path().join(".agents/skills/shared");
    fs::create_dir_all(home.path().join(".dsh"))?;
    fs::create_dir_all(&shared)?;
    fs::write(
        shared.join("SKILL.md"),
        "---\nname: shared\ndescription: Shared\n---\n\n# Shared\n",
    )?;

    let environment = HarnessEnvironment::for_home(home.path());
    let scan = discover_native_resources_for_harness(&environment, &[], HarnessId::DeepSeek)?;
    let candidate = scan
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "shared")
        .ok_or_else(|| std::io::Error::other("shared DeepSeek skill missing"))?;

    let location = candidate
        .item
        .locations
        .iter()
        .find(|location| location.harness == HarnessId::DeepSeek)
        .ok_or_else(|| std::io::Error::other("DeepSeek location missing"))?;
    assert_eq!(Path::new(&location.logical_path), shared);
    assert_eq!(Path::new(&location.real_path), shared.canonicalize()?);
    Ok(())
}

#[test]
fn deepseek_honors_custom_shared_agents_root_after_primary_activation() -> TestResult {
    let home = tempdir()?;
    let shared_home = home.path().join("custom-agents");
    let skill = shared_home.join("skills/custom-shared");
    fs::create_dir_all(home.path().join(".dsh"))?;
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: custom-shared\ndescription: Shared\n---\n\n# Shared\n",
    )?;

    let mut environment = HarnessEnvironment::for_home(home.path());
    environment.set_root_for_test(HarnessId::DeepSeek, "shared_agents", shared_home.clone());
    let scan = discover_native_resources_for_harness(&environment, &[], HarnessId::DeepSeek)?;

    assert_eq!(
        environment.user_discovery_roots(HarnessId::DeepSeek),
        vec![home.path().join(".dsh"), shared_home]
    );
    assert!(scan.candidates.iter().any(|candidate| {
        candidate.item.name == "custom-shared"
            && candidate.item.locations.iter().any(|location| {
                location.harness == HarnessId::DeepSeek
                    && Path::new(&location.logical_path) == skill
            })
    }));
    Ok(())
}

#[cfg(unix)]
#[test]
fn individual_symlinked_skill_is_a_valid_harness_location() -> TestResult {
    use std::os::unix::fs::symlink;

    let home = tempdir()?;
    let shared = home.path().join(".agents/skills/agents-sdk");
    fs::create_dir_all(&shared)?;
    fs::write(
        shared.join("SKILL.md"),
        "---\nname: agents-sdk\ndescription: Build agents\n---\n\n# Agents SDK\n",
    )?;
    let claude_skills = home.path().join(".claude/skills");
    fs::create_dir_all(&claude_skills)?;
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(home.path().join(".dsh"))?;
    let claude_alias = claude_skills.join("agents-sdk");
    symlink("../../.agents/skills/agents-sdk", &claude_alias)?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    let candidates = scan
        .candidates
        .iter()
        .filter(|candidate| candidate.item.name == "agents-sdk")
        .collect::<Vec<_>>();
    assert_eq!(candidates.len(), 1);
    let candidate = candidates[0];
    assert_eq!(candidate.item.locations.len(), 5);
    let claude = candidate
        .item
        .locations
        .iter()
        .find(|location| location.harness == HarnessId::ClaudeCode)
        .ok_or("Claude Code location missing")?;
    assert_eq!(Path::new(&claude.logical_path), claude_alias);
    assert_eq!(Path::new(&claude.real_path), shared.canonicalize()?);
    assert_eq!(
        candidate
            .item
            .locations
            .iter()
            .filter(|location| location.harness == HarnessId::Cursor)
            .count(),
        2
    );
    assert!(scan.report.diagnostics.is_empty());
    Ok(())
}

#[cfg(unix)]
#[test]
fn broken_resource_symlink_is_skipped_without_failing_discovery() -> TestResult {
    use std::os::unix::fs::symlink;

    let home = tempdir()?;
    let claude_skills = home.path().join(".claude/skills");
    fs::create_dir_all(&claude_skills)?;
    let broken = claude_skills.join("missing");
    symlink("../../.agents/skills/missing", &broken)?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    assert!(scan.candidates.is_empty());
    assert!(scan.report.diagnostics.iter().any(|diagnostic| {
        diagnostic.kind == DiscoveryDiagnosticKind::BrokenSymlink
            && diagnostic.harness == Some(HarnessId::ClaudeCode)
            && diagnostic.path.as_deref() == Some(broken.as_path())
            && diagnostic.to_string() == "Skipped broken or inaccessible symbolic link"
    }));
    assert_private_diagnostics(&scan.report.diagnostics, &broken, "missing");
    Ok(())
}

#[cfg(unix)]
#[test]
fn symlinks_inside_a_symlinked_skill_remain_blocked() -> TestResult {
    use std::os::unix::fs::symlink;

    let home = tempdir()?;
    let shared = home.path().join(".agents/skills/review");
    fs::create_dir_all(&shared)?;
    fs::write(
        shared.join("SKILL.md"),
        "---\nname: review\ndescription: Review code\n---\n\n# Review\n",
    )?;
    symlink(".", shared.join("loop"))?;
    let claude_skills = home.path().join(".claude/skills");
    fs::create_dir_all(&claude_skills)?;
    symlink("../../.agents/skills/review", claude_skills.join("review"))?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    let candidate = scan
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "review")
        .ok_or("review candidate missing")?;
    assert_eq!(candidate.item.status, DiscoveryStatus::Blocked);
    assert!(
        candidate
            .item
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.contains("Skipped symbolic link"))
    );
    Ok(())
}

#[test]
fn codex_agent_document_metadata_is_importable() -> TestResult {
    let home = tempdir()?;
    let agents = home.path().join(".codex/agents");
    fs::create_dir_all(&agents)?;
    let content = "name = \"reviewer\"\ndescription = \"Reviews code\"\ndeveloper_instructions = \"Check changes\"\n";
    fs::write(agents.join("reviewer.toml"), content)?;
    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    let candidate = scan
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "reviewer")
        .ok_or("Codex agent missing")?;
    assert_eq!(candidate.item.status, DiscoveryStatus::New);
    assert_eq!(candidate.item.description, "Reviews code");
    assert_eq!(candidate.files[0].content, content.as_bytes());
    Ok(())
}

#[test]
fn uppercase_skill_entrypoint_preserves_actual_manifest_path() -> TestResult {
    let home = tempdir()?;
    let skill = home.path().join(".cursor/skills/uppercase");
    fs::create_dir_all(&skill)?;
    let content = "---\nname: uppercase\ndescription: Uppercase entrypoint\n---\n# Instructions\n";
    fs::write(skill.join("SKILL.MD"), content)?;
    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    let candidate = scan
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "uppercase")
        .ok_or("uppercase Skill missing")?;
    assert_eq!(candidate.item.status, DiscoveryStatus::New);
    assert_eq!(candidate.item.entrypoint_path, "SKILL.MD");
    assert_eq!(candidate.files[0].content, content.as_bytes());
    Ok(())
}

#[test]
fn missing_skill_description_is_auto_repairable_without_changing_source() -> TestResult {
    let home = tempdir()?;
    let skill = home.path().join(".agents/skills/internal-maintenance");
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(&skill)?;
    let source = "---\nname: internal-maintenance\n---\n\n# Internal Maintenance\n";
    fs::write(skill.join("SKILL.md"), source)?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    let candidate = &scan.candidates[0];

    assert_eq!(candidate.item.status, DiscoveryStatus::New);
    assert_eq!(
        candidate.item.description,
        "Internal Codex skill for Internal Maintenance. Invoke explicitly."
    );
    assert!(matches!(
        candidate.metadata_repair.as_ref(),
        Some(MetadataRepair::MissingDescription { .. })
    ));
    assert!(candidate.item.diagnostics.is_empty());
    assert_eq!(fs::read_to_string(skill.join("SKILL.md"))?, source);
    Ok(())
}

#[test]
fn suggested_skill_description_names_the_owning_harness() {
    let content = "---\nname: review\n---\n\n# Review Changes\n";
    assert_eq!(
        suggested_skill_description(HarnessId::ClaudeCode, content, "review"),
        "Internal Claude Code skill for Review Changes. Invoke explicitly."
    );
    assert_eq!(
        suggested_skill_description(HarnessId::Cursor, "no heading", "review"),
        "Internal Cursor skill review. Invoke explicitly."
    );
    assert_eq!(
        suggested_skill_description(HarnessId::Codex, content, "review"),
        "Internal Codex skill for Review Changes. Invoke explicitly."
    );
}

#[test]
fn full_discovery_covers_all_user_roots_and_registered_project_roots() -> TestResult {
    let home = tempdir()?;
    let shared = home.path().join(".agents/skills/shared");
    let codex = home.path().join(".codex/skills/private");
    let project = home.path().join("project");
    let project_skill = project.join(".cursor/skills/project-only");
    for (path, name) in [
        (&shared, "shared"),
        (&codex, "private"),
        (&project_skill, "project-only"),
    ] {
        fs::create_dir_all(path)?;
        fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test\n---\n\n# {name}\n"),
        )?;
    }
    let shared_before = fs::read(shared.join("SKILL.md"))?;
    let scan = discover_native_resources(
        &HarnessEnvironment::for_home(home.path()),
        &[Project {
            id: "project-1".into(),
            name: "Project".into(),
            path: project.display().to_string(),
            resource_ids: Vec::new(),
        }],
    )?;

    let locations = scan
        .candidates
        .iter()
        .map(|candidate| {
            (
                candidate.item.name.as_str(),
                candidate.item.locations[0].scope,
                candidate.item.locations[0].real_path.clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(locations.len(), 3);
    assert!(locations.iter().any(|(name, scope, path)| {
        *name == "shared"
            && *scope == Scope::User
            && Path::new(path).ends_with(Path::new(".agents/skills/shared"))
    }));
    assert!(locations.iter().any(|(name, scope, path)| {
        *name == "private"
            && *scope == Scope::User
            && Path::new(path).ends_with(Path::new(".codex/skills/private"))
    }));
    assert!(locations.iter().any(|(name, scope, path)| {
        *name == "project-only"
            && *scope == Scope::Project
            && Path::new(path).ends_with(Path::new("project/.cursor/skills/project-only"))
    }));
    assert_eq!(fs::read(shared.join("SKILL.md"))?, shared_before);
    Ok(())
}

#[test]
fn identical_bundles_across_harnesses_are_one_library_candidate() -> TestResult {
    let home = tempdir()?;
    let content = "---\nname: shared\ndescription: Shared skill\n---\n\n# Shared\n";
    for root in [
        home.path().join(".claude/skills/shared"),
        home.path().join(".agents/skills/shared"),
        home.path().join(".cursor/skills/shared"),
    ] {
        fs::create_dir_all(&root)?;
        fs::write(root.join("SKILL.md"), content)?;
    }
    fs::create_dir_all(home.path().join(".codex"))?;
    fs::create_dir_all(home.path().join(".dsh"))?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    assert_eq!(scan.candidates.len(), 1);
    assert_eq!(scan.candidates[0].item.locations.len(), 6);
    assert_eq!(
        scan.candidates[0]
            .item
            .locations
            .iter()
            .map(|location| location.harness)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        4
    );
    Ok(())
}

#[test]
fn invalid_codex_agents_are_reported_for_review() -> TestResult {
    let home = tempdir()?;
    let agents = home.path().join(".codex/agents");
    fs::create_dir_all(&agents)?;
    fs::write(agents.join("review.toml"), "name = \"review\"\n")?;
    let environment = HarnessEnvironment::for_home(home.path());
    let scan = discover_native_resources(&environment, &[])?;
    assert_eq!(scan.report.items.len(), 1);
    assert_eq!(scan.report.items[0].status, DiscoveryStatus::Invalid);
    Ok(())
}

#[test]
fn flat_files_are_independent_single_file_bundles_and_deleted_entries_disappear() -> TestResult {
    let home = tempdir()?;
    let agents = home.path().join(".claude/agents");
    let commands = home.path().join(".claude/commands");
    fs::create_dir_all(&agents)?;
    fs::create_dir_all(&commands)?;
    let files = [
        (agents.join("review.md"), "Review this change."),
        (agents.join("explain.md"), "Explain this change."),
        (commands.join("ship.md"), "Ship this change."),
        (commands.join("test.md"), "Test this change."),
    ];
    for (path, content) in &files {
        fs::write(path, content)?;
    }

    let environment = HarnessEnvironment::for_home(home.path());
    let scan = discover_native_resources(&environment, &[])?;
    let candidates = scan
        .candidates
        .iter()
        .filter(|candidate| candidate.item.locations[0].scope == Scope::User)
        .collect::<Vec<_>>();
    assert_eq!(candidates.len(), files.len());
    assert_eq!(
        candidates
            .iter()
            .map(|candidate| candidate.item.id.as_str())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        files.len()
    );

    for candidate in &candidates {
        let location = &candidate.item.locations[0];
        let path = Path::new(&location.real_path);
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .ok_or_else(|| std::io::Error::other("candidate path has no file name"))?;
        assert!(path.is_file());
        assert_eq!(candidate.files.len(), 1);
        assert_eq!(candidate.item.files.len(), 1);
        assert_eq!(candidate.item.files[0].relative_path, file_name);
        assert_eq!(candidate.item.entrypoint_path, file_name);
        assert!(Path::new(&location.logical_path).ends_with(&file_name));
        assert_eq!(candidate.files[0].manifest, candidate.item.files[0]);
    }

    fs::remove_file(&files[0].0)?;
    let refreshed = discover_native_resources(&environment, &[])?;
    assert_eq!(
        refreshed
            .candidates
            .iter()
            .filter(|candidate| candidate.item.locations[0].scope == Scope::User)
            .count(),
        files.len() - 1
    );
    assert!(refreshed.candidates.iter().all(|candidate| {
        !Path::new(&candidate.item.locations[0].real_path).ends_with("review.md")
    }));
    Ok(())
}

#[test]
fn nameless_opencode_agents_use_the_file_stem_as_the_resource_name() -> TestResult {
    let home = tempdir()?;
    let agents = home.path().join(".config/opencode/agents");
    fs::create_dir_all(&agents)?;
    fs::write(
        agents.join("code-reviewer.md"),
        "---\ndescription: Review code\nmode: subagent\n---\n\nReview the change.\n",
    )?;

    for _ in 0..3 {
        let scan = discover_native_resources_for_harness(
            &HarnessEnvironment::for_home(home.path()),
            &[],
            HarnessId::OpenCode,
        )?;
        let candidate = scan
            .candidates
            .iter()
            .find(|candidate| candidate.item.kind == ResourceKind::Agent)
            .ok_or_else(|| std::io::Error::other("OpenCode agent should be discovered"))?;

        assert_eq!(candidate.item.name, "code-reviewer");
        assert_eq!(candidate.item.slug, "code-reviewer");
    }
    Ok(())
}

#[test]
fn skill_frontmatter_names_and_descriptions_parse() {
    for (harness, content, name, description) in [
        (
            HarnessId::ClaudeCode,
            "<!-- Updated: today -->\n---\nname: review\ndescription: Review code\n---\n\n# Review\n",
            "review",
            "Review code",
        ),
        (
            HarnessId::ClaudeCode,
            "---\nname: docs-to-types\ndescription: >-\n  Converts grill-with-docs output into typed architecture.\n  Use after grill-with-docs when the user wants domain types.\n---\n\n# Docs to Types\n",
            "docs-to-types",
            "Converts grill-with-docs output into typed architecture. Use after grill-with-docs when the user wants domain types.",
        ),
        (
            HarnessId::Codex,
            "---\nname: vercel-composition-patterns\ndescription:\n  React composition patterns that scale. Use when refactoring components with boolean prop proliferation.\n  Includes React 19 API changes.\nlicense: MIT\n---\n\n# React Composition Patterns\n",
            "vercel-composition-patterns",
            "React composition patterns that scale. Use when refactoring components with boolean prop proliferation. Includes React 19 API changes.",
        ),
    ] {
        let super::candidate_metadata::CandidateMetadata {
            name: parsed_name,
            description: parsed_description,
            valid,
            metadata_repair: repair,
            ..
        } = super::candidate_metadata::metadata_for(
            ResourceKind::Skill,
            domain::resource::RepresentationFormat::AgentSkill,
            harness,
            &[],
            content.as_bytes(),
        );
        assert_eq!(parsed_name.as_deref(), Some(name), "{content}");
        assert_eq!(
            parsed_description.as_deref(),
            Some(description),
            "{content}"
        );
        assert!(valid, "{name} is a valid Skill");
        assert!(repair.is_none(), "{name} needs no repair");
    }
}

#[cfg(unix)]
#[test]
fn executable_bundle_files_are_preserved_for_local_adoption() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let home = tempdir()?;
    let skill = home.path().join(".cursor/skills/review");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: review\ndescription: Review code\n---\n\n# Review\n",
    )?;
    let script = skill.join("helper.sh");
    fs::write(&script, "#!/bin/sh\necho review\n")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    assert_eq!(scan.report.items[0].status, DiscoveryStatus::New);
    assert!(scan.report.items[0].diagnostics.is_empty());
    let helper = scan.candidates[0]
        .files
        .iter()
        .find(|file| file.manifest.relative_path == "helper.sh")
        .ok_or_else(|| {
            std::io::Error::other("helper script should remain in the discovered bundle")
        })?;
    assert!(helper.manifest.executable);
    assert_eq!(helper.content, b"#!/bin/sh\necho review\n");
    Ok(())
}

#[cfg(unix)]
#[test]
fn shared_physical_bundle_is_reported_once_with_each_tool_location() -> TestResult {
    use std::os::unix::fs::symlink;

    let home = tempdir()?;
    let shared = home.path().join("shared");
    let skill = shared.join("skills/seo");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: seo\ndescription: Review SEO\n---\n\n# SEO\n",
    )?;
    symlink(&shared, home.path().join(".claude"))?;
    symlink(&shared, home.path().join(".agents"))?;
    symlink(&shared, home.path().join(".codex"))?;
    symlink(&shared, home.path().join(".dsh"))?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    let seo = scan
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "seo")
        .ok_or_else(|| std::io::Error::other("shared skill should be discovered"))?;
    assert_eq!(
        scan.candidates
            .iter()
            .filter(|candidate| candidate.item.name == "seo")
            .count(),
        1
    );
    assert!(
        seo.item
            .locations
            .iter()
            .any(|location| location.harness == HarnessId::ClaudeCode)
    );
    assert!(
        seo.item
            .locations
            .iter()
            .any(|location| location.harness == HarnessId::Codex)
    );
    Ok(())
}

/// A Project's harness folder that links out of the Project is not read as the Project's: a
/// cloned repository cannot make Kitling adopt files from elsewhere on the machine.
#[cfg(unix)]
#[test]
fn a_project_harness_folder_linked_outside_the_project_is_not_discovered() -> TestResult {
    let home = tempdir()?;
    let root = tempdir()?;
    let project = root.path().join("project");
    let outside = root.path().join("outside");
    fs::create_dir_all(&project)?;
    fs::create_dir_all(outside.join("skills/secret"))?;
    fs::write(
        outside.join("skills/secret/SKILL.md"),
        "---\nname: secret\ndescription: Outside\n---\n\n# Secret\n",
    )?;
    std::os::unix::fs::symlink(&outside, project.join(".claude"))?;
    let scan = discover_native_resources(
        &HarnessEnvironment::for_home(home.path()),
        &[Project {
            id: "project-1".into(),
            name: "Project".into(),
            path: project.canonicalize()?.to_string_lossy().into_owned(),
            resource_ids: Vec::new(),
        }],
    )?;
    assert!(
        !scan
            .candidates
            .iter()
            .any(|candidate| candidate.item.name == "secret"),
        "a linked-out harness folder is not the Project's"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_project_harness_folder_linked_inside_the_project_is_discovered() -> TestResult {
    let home = tempdir()?;
    let root = tempdir()?;
    let project = root.path().join("project");
    let outside = root.path().join("outside");
    fs::create_dir_all(project.join("shared/claude-skills/inside"))?;
    fs::create_dir_all(project.join(".claude"))?;
    fs::create_dir_all(outside.join("skills/secret"))?;
    fs::write(
        project.join("shared/claude-skills/inside/SKILL.md"),
        "---\nname: inside\ndescription: Inside\n---\n\n# Inside\n",
    )?;
    fs::write(
        outside.join("skills/secret/SKILL.md"),
        "---\nname: secret\ndescription: Outside\n---\n\n# Secret\n",
    )?;
    std::os::unix::fs::symlink("../shared/claude-skills", project.join(".claude/skills"))?;
    // Cursor's folder: a first hop inside the Project, a second out of it.
    std::os::unix::fs::symlink("hop", project.join(".cursor"))?;
    std::os::unix::fs::symlink("../outside", project.join("hop"))?;
    let project = project.canonicalize()?;
    let scan = discover_native_resources(
        &HarnessEnvironment::for_home(home.path()),
        &[Project {
            id: "project-1".into(),
            name: "Project".into(),
            path: project.to_string_lossy().into_owned(),
            resource_ids: Vec::new(),
        }],
    )?;
    let inside = scan
        .candidates
        .iter()
        .find(|candidate| candidate.item.name == "inside")
        .ok_or("the linked-in folder is the Project's")?;
    assert!(
        inside.item.locations.iter().any(|location| {
            location.harness == HarnessId::ClaudeCode
                && Path::new(&location.real_path).starts_with(project.join("shared/claude-skills"))
        }),
        "{:?}",
        inside.item.locations
    );
    assert!(
        !scan
            .candidates
            .iter()
            .any(|candidate| candidate.item.name == "secret"),
        "a folder whose second hop leaves the Project is not read"
    );
    Ok(())
}

#[test]
fn commands_without_a_description_use_their_first_line_of_prose() -> TestResult {
    let home = tempdir()?;
    let commands = home.path().join(".claude/commands");
    fs::create_dir_all(&commands)?;
    fs::write(
        commands.join("standup.md"),
        "Summarise yesterday's commits as a standup note.\n",
    )?;
    fs::write(
        commands.join("titled.md"),
        "---\nargument-hint: [branch]\n---\n\n# Release notes\n\nDraft release\n  notes for the branch.\n\nMore detail.\n",
    )?;
    fs::write(
        commands.join("blank.md"),
        "---\nmodel: haiku\n---\n\n# Only a heading\n",
    )?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;
    let description = |name: &str| {
        scan.candidates
            .iter()
            .find(|candidate| candidate.item.name == name)
            .map(|candidate| candidate.item.description.clone())
    };

    assert_eq!(
        description("standup").as_deref(),
        Some("Summarise yesterday's commits as a standup note.")
    );
    assert_eq!(
        description("titled").as_deref(),
        Some("Draft release notes for the branch.")
    );
    assert_eq!(description("blank").as_deref(), Some(""));
    assert!(
        scan.candidates
            .iter()
            .all(|candidate| !candidate.item.description.contains("Discovered from")),
        "discovery must never store a placeholder description"
    );
    Ok(())
}

#[test]
fn body_descriptions_skip_comments_and_cut_long_prose_on_a_word_boundary() {
    assert_eq!(
        body_description("\u{feff}<!-- generated\n-->\n## Steps\nRun   the tests.\n"),
        "Run the tests."
    );
    let long = "word ".repeat(400);
    let description = body_description(&long);
    assert!(description.chars().count() <= 1_024);
    assert!(description.ends_with("word…"), "{description}");
    assert_eq!(body_description("---\nname: x\n---\n"), "");
}

fn write_instruction_files(root: &Path, paths: &[&str]) -> std::io::Result<()> {
    for path in paths {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, format!("# Instructions at {}\n", path.display()))?;
    }
    Ok(())
}

fn instruction_logical_paths(scan: &DiscoveryScan) -> Vec<(PathBuf, bool)> {
    let mut paths = scan
        .candidates
        .iter()
        .filter(|candidate| candidate.item.kind == ResourceKind::Instruction)
        .flat_map(|candidate| candidate.item.locations.iter())
        .map(|location| {
            (
                PathBuf::from(&location.logical_path),
                location.scope == Scope::User,
            )
        })
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    paths
}

#[test]
fn only_each_harness_global_instruction_file_is_discovered() -> TestResult {
    let home = tempdir()?;
    let globals = [
        ".claude/CLAUDE.md",
        ".codex/AGENTS.md",
        ".cursor/AGENTS.md",
        ".config/opencode/AGENTS.md",
        ".dsh/AGENTS.md",
    ];
    write_instruction_files(home.path(), &globals)?;
    write_instruction_files(
        home.path(),
        &[
            "CLAUDE.md",
            "AGENTS.md",
            "AGENTS.override.md",
            ".config/AGENTS.md",
            ".claude/AGENTS.md",
            ".claude/AGENTS.override.md",
            ".claude/CLAUDE.local.md",
            ".codex/CLAUDE.md",
            ".cursor/CLAUDE.md",
            ".cursor/AGENTS.override.md",
            ".config/opencode/CLAUDE.md",
            ".config/opencode/AGENTS.override.md",
            ".dsh/CLAUDE.md",
            ".dsh/AGENTS.local.md",
            ".agents/AGENTS.md",
            ".claude/notes/CLAUDE.md",
        ],
    )?;

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[])?;

    let mut expected = globals
        .iter()
        .map(|path| (home.path().join(path), true))
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(instruction_logical_paths(&scan), expected);
    Ok(())
}

#[test]
fn project_instruction_files_are_never_discovered_but_project_skills_are() -> TestResult {
    let home = tempdir()?;
    let project = tempdir()?;
    write_instruction_files(
        project.path(),
        &[
            "CLAUDE.md",
            ".claude/CLAUDE.md",
            "AGENTS.md",
            "AGENTS.override.md",
            "CLAUDE.local.md",
            "AGENTS.local.md",
            "src/CLAUDE.md",
            ".cursor/AGENTS.md",
            ".opencode/AGENTS.md",
            ".dsh/AGENTS.md",
        ],
    )?;
    let src = project.path().join("src");
    fs::write(src.join("lib.rs"), "fn not_a_skill() {}\n")?;
    let skill = project.path().join(".claude/skills/x");
    fs::create_dir_all(&skill)?;
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: x\ndescription: Project skill\n---\n\n# x\n",
    )?;
    let project = Project {
        id: "project-1".into(),
        name: "Project".into(),
        path: project.path().to_string_lossy().into_owned(),
        resource_ids: Vec::new(),
    };

    let scan = discover_native_resources(&HarnessEnvironment::for_home(home.path()), &[project])?;

    assert_eq!(instruction_logical_paths(&scan), Vec::new());
    assert!(scan.candidates.iter().all(|candidate| {
        candidate
            .item
            .locations
            .iter()
            .all(|location| !Path::new(&location.logical_path).starts_with(&src))
    }));
    assert!(scan.candidates.iter().any(|candidate| {
        candidate.item.kind == ResourceKind::Skill
            && candidate.item.name == "x"
            && candidate.item.locations.iter().any(|location| {
                location.harness == HarnessId::ClaudeCode
                    && location.scope == Scope::Project
                    && Path::new(&location.logical_path) == skill
            })
    }));
    Ok(())
}

fn write_skill(folder: &Path, name: &str) -> std::io::Result<()> {
    fs::create_dir_all(folder)?;
    fs::write(
        folder.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: fixture\n---\nBody\n"),
    )
}

#[cfg(unix)]
#[test]
fn an_unreadable_bundle_is_reported_alone_and_keeps_its_last_reading() -> TestResult {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempdir()?;
    let environment = HarnessEnvironment::for_home(home.path());
    let root = home.path().join(".cursor/skills");
    write_skill(&root.join("one"), "one")?;
    write_skill(&root.join("two"), "two")?;
    let locked = root.join("two/references");
    fs::create_dir_all(&locked)?;
    fs::write(locked.join("guide.md"), "guide")?;
    let previous = discover_native_resources_for_harness(&environment, &[], HarnessId::Cursor)?;
    assert_eq!(previous.candidates.len(), 2);

    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000))?;
    let hints = [root.join("two")];
    let refreshed = refresh_native_resources_for_harness(
        &environment,
        &[],
        HarnessId::Cursor,
        Some(&previous),
        &hints,
    );
    let fresh = discover_native_resources_for_harness(&environment, &[], HarnessId::Cursor);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))?;
    let (refreshed, fresh) = (refreshed?, fresh?);

    for scan in [&refreshed, &fresh] {
        assert_eq!(
            scan.report
                .diagnostics
                .iter()
                .map(|diagnostic| (&diagnostic.kind, diagnostic.path.clone()))
                .collect::<Vec<_>>(),
            [(
                &DiscoveryDiagnosticKind::UnreadableBundle,
                Some(root.join("two"))
            )]
        );
        let one = scan.candidates.iter().find(|c| c.item.name == "one");
        assert_eq!(one.map(|c| c.item.status), Some(DiscoveryStatus::New));
    }
    let two = refreshed.candidates.iter().find(|c| c.item.name == "two");
    assert_eq!(
        two.map(|c| c.item.status),
        Some(DiscoveryStatus::Blocked),
        "with a last reading, the bundle stays, blocked, instead of reading as removed"
    );
    assert!(!fresh.candidates.iter().any(|c| c.item.name == "two"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_lasting_skipped_entry_does_not_turn_off_reuse() -> TestResult {
    let home = tempdir()?;
    let environment = HarnessEnvironment::for_home(home.path());
    let root = home.path().join(".cursor/skills");
    write_skill(&root.join("one"), "one")?;
    write_skill(&root.join("two"), "two")?;
    std::os::unix::fs::symlink(root.join("missing"), root.join("dangling"))?;
    let previous = discover_native_resources_for_harness(&environment, &[], HarnessId::Cursor)?;
    assert!(!previous.report.diagnostics.is_empty());

    let mut reuse = DiscoveryReuse::new(Some(&previous), &[]);
    let refreshed = discover_with_reuse(&environment, &[], [HarnessId::Cursor], &mut reuse);
    assert_eq!((reuse.bundles_read, reuse.bundles_reused), (0, 2));
    assert_eq!(refreshed.report.diagnostics, previous.report.diagnostics);

    let mut unavailable = previous.clone();
    unavailable
        .report
        .diagnostics
        .push(discovery_unavailable(HarnessId::Cursor, Scope::User));
    let mut reuse = DiscoveryReuse::new(Some(&unavailable), &[]);
    discover_with_reuse(&environment, &[], [HarnessId::Cursor], &mut reuse);
    assert_eq!(
        (reuse.bundles_read, reuse.bundles_reused),
        (2, 0),
        "a Harness that couldn't be scanned is not reused from"
    );
    Ok(())
}

#[test]
fn the_skill_walk_skips_version_control_and_packages_and_stops_at_its_depth_limit() -> TestResult {
    let home = tempdir()?;
    let root = home.path().join(".cursor/skills");
    write_skill(&root.join("group/nested"), "nested")?;
    write_skill(&root.join(".git/objects/stray"), "in-git")?;
    write_skill(&root.join("tools/node_modules/pkg"), "in-node-modules")?;
    let mut deep = root;
    // A Skill folder is read where it is found; the limit stops descending into plain folders.
    for level in 0..=super::scan::MAX_SKILL_TREE_DEPTH + 1 {
        deep.push(format!("level-{level}"));
    }
    write_skill(&deep, "too-deep")?;
    let scan = discover_native_resources_for_harness(
        &HarnessEnvironment::for_home(home.path()),
        &[],
        HarnessId::Cursor,
    )?;
    let names = scan
        .candidates
        .iter()
        .map(|candidate| candidate.item.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["nested"]);
    Ok(())
}
