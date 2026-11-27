//! `~/.agents/skills` is Codex's user install folder and is also read by Cursor, `DeepSeek` and Pi
//! (docs/library-clarity-plan.md, Phase 0 items 1 and 2).

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};

use domain::{
    harness::HarnessId,
    installation::{HarnessTarget, InstallationReceipt, InstallationStatus},
    resource::{InvocationPolicy, InvocationSetting, ResourceKind, Scope},
};
use engine::ports::HarnessTargetGateway;
use harnesses::{
    capability::NativeHarnessTargetGateway,
    discovery::discover_native_resources_for_harness,
    inventory::{HarnessEnvironment, discover_targets},
};
use tempfile::TempDir;

use crate::common::{files, resource};

const SLUG: &str = "careful-review";

/// A canonical home holding each harness's native root.
fn home_with(roots: &[&str]) -> Result<(TempDir, PathBuf), Box<dyn std::error::Error>> {
    let temporary = TempDir::new()?;
    let home = fs::canonicalize(temporary.path())?;
    for root in roots {
        fs::create_dir_all(home.join(root))?;
    }
    Ok((temporary, home))
}

fn user_target(
    targets: &[HarnessTarget],
    harness: HarnessId,
    identity_suffix: &str,
) -> Result<HarnessTarget, String> {
    targets
        .iter()
        .find(|target| {
            target.harness == harness
                && target.scope == Scope::User
                && target.id.as_str().ends_with(identity_suffix)
        })
        .cloned()
        .ok_or_else(|| format!("no {harness:?} user Target ending {identity_suffix}"))
}

fn denied_skill() -> Result<domain::resource::Resource, Box<dyn std::error::Error>> {
    let mut skill = resource(
        ResourceKind::Skill,
        SLUG,
        "# Careful review\n\nGo slowly.\n",
    );
    skill.update_invocation_policy(InvocationPolicy {
        allow_model_invocation: false,
        user: InvocationSetting::Inherit,
    })?;
    Ok(skill)
}

/// Phase 0 item 1: a Skill the user set to "don't use on its own" and delivered to Codex lands
/// in `~/.agents/skills/<slug>`. Codex (from `agents/openai.yaml`) and every other harness that
/// reads that folder (from `SKILL.md`) see it as model-invocation denied.
#[test]
fn a_codex_skill_denying_model_invocation_is_denied_for_every_agents_reader()
-> Result<(), Box<dyn std::error::Error>> {
    let (_temporary, home) = home_with(&[".codex", ".agents", ".cursor", ".dsh", ".pi/agent"])?;
    let environment = HarnessEnvironment::for_home(&home);
    let codex = user_target(
        &discover_targets(&[], &environment),
        HarnessId::Codex,
        ":user",
    )?;
    assert!(codex.available);
    let skill = denied_skill()?;
    let bundle = files(&skill, false);
    let gateway = NativeHarnessTargetGateway::new(environment.clone());
    let plan = gateway.render(&skill, &bundle, &codex, None)?;
    gateway.apply(&skill, &bundle, &codex, &plan, None, "2026-11-24T00:00:00Z")?;
    let shared = home.join(".agents/skills").join(SLUG);
    assert!(
        fs::read_to_string(shared.join("SKILL.md"))?.contains("disable-model-invocation: true")
    );
    assert!(
        fs::read_to_string(shared.join("agents/openai.yaml"))?
            .contains("allow_implicit_invocation: false")
    );

    let mut read_as_allowed = Vec::new();
    for reader in [
        HarnessId::Codex,
        HarnessId::Cursor,
        HarnessId::DeepSeek,
        HarnessId::Pi,
    ] {
        let scan = discover_native_resources_for_harness(&environment, &[], reader)?;
        let candidate = scan
            .candidates
            .iter()
            .find(|candidate| {
                candidate.item.locations.iter().any(|location| {
                    location.harness == reader
                        && Path::new(&location.real_path).starts_with(&shared)
                })
            })
            .ok_or_else(|| format!("{reader:?} did not discover {}", shared.display()))?;
        if candidate.invocation_policy.allow_model_invocation {
            read_as_allowed.push(reader);
        }
    }
    assert_eq!(
        read_as_allowed,
        Vec::<HarnessId>::new(),
        "these harnesses read Codex's copy as model-invocable"
    );
    Ok(())
}

/// Phase 0 item 2: with Codex and `DeepSeek` both set up, no two active user Targets may resolve
/// one Skill to the same install folder.
#[test]
fn no_two_active_user_targets_share_a_skill_install_folder()
-> Result<(), Box<dyn std::error::Error>> {
    let (_temporary, home) = home_with(&[".codex", ".dsh", ".agents"])?;
    let environment = HarnessEnvironment::for_home(&home);
    let skill = resource(ResourceKind::Skill, SLUG, "# Careful review\n");
    let bundle = files(&skill, false);
    let gateway = NativeHarnessTargetGateway::new(environment.clone());

    let mut folders: Vec<(PathBuf, String)> = Vec::new();
    let mut shared = Vec::new();
    for target in discover_targets(&[], &environment)
        .into_iter()
        .filter(|target| {
            target.scope == Scope::User
                && target.available
                && target.supports_kind(ResourceKind::Skill)
        })
    {
        let plan = gateway.render(&skill, &bundle, &target, None)?;
        let entrypoint = plan
            .changes
            .iter()
            .map(|change| PathBuf::from(&change.path))
            .find(|path| path.ends_with("SKILL.md"))
            .ok_or_else(|| format!("{} renders no SKILL.md", target.id.as_str()))?;
        let folder = entrypoint
            .parent()
            .ok_or("SKILL.md has no folder")?
            .to_path_buf();
        if let Some((_, other)) = folders.iter().find(|(seen, _)| *seen == folder) {
            shared.push(format!(
                "{} and {} -> {}",
                other,
                target.id.as_str(),
                folder.display()
            ));
        }
        folders.push((folder, target.id.as_str().to_owned()));
    }
    assert_eq!(shared, Vec::<String>::new(), "Targets sharing a folder");
    Ok(())
}

/// Phase 0 item 2: with Codex and `DeepSeek` both set up, Codex alone writes
/// `~/.agents/skills/<slug>`. `DeepSeek`'s Shared Agents Target steps aside (`DeepSeek` still reads
/// Codex's copy); delivering to Codex's and `DeepSeek`'s own Target leaves both `InSync`, and
/// rendering again changes nothing.
///
/// Phase 0 expected the Shared Agents Target to stay a second writer whose delivery converged;
/// Phase 1 chose one writer per folder instead, so this asserts that design.
#[test]
fn codex_and_deepseek_both_read_in_sync_after_delivery() -> Result<(), Box<dyn std::error::Error>> {
    let (_temporary, home) = home_with(&[".codex", ".dsh", ".agents"])?;
    let environment = HarnessEnvironment::for_home(&home);
    let targets = discover_targets(&[], &environment);
    let shared_agents = user_target(&targets, HarnessId::DeepSeek, ":shared-agents")?;
    assert!(!shared_agents.available, "{shared_agents:#?}");
    let codex = user_target(&targets, HarnessId::Codex, ":user")?;
    let deepseek = user_target(&targets, HarnessId::DeepSeek, ":user")?;
    assert!(codex.available && deepseek.available, "{targets:#?}");
    let skill = denied_skill()?;
    let bundle = files(&skill, false);
    let gateway = NativeHarnessTargetGateway::new(environment);

    let mut receipts: Vec<(HarnessTarget, InstallationReceipt)> = Vec::new();
    for target in [codex, deepseek] {
        let plan = gateway.render(&skill, &bundle, &target, None)?;
        let receipt = gateway
            .apply(
                &skill,
                &bundle,
                &target,
                &plan,
                None,
                "2026-11-24T00:00:00Z",
            )
            .map_err(|error| format!("{} apply: {error:?}", target.id.as_str()))?;
        receipts.push((target, receipt));
    }
    assert_eq!(
        receipts
            .iter()
            .map(|(_, receipt)| PathBuf::from(&receipt.artifact_root))
            .collect::<Vec<_>>(),
        vec![
            home.join(".agents/skills").join(SLUG),
            home.join(".dsh/skills").join(SLUG)
        ]
    );
    for (target, receipt) in &receipts {
        assert_eq!(
            gateway.inspect(&skill, target, Some(receipt))?,
            InstallationStatus::InSync,
            "{}",
            target.id.as_str()
        );
        let again = gateway.render(&skill, &bundle, target, Some(receipt))?;
        assert_eq!(again.changes, Vec::new(), "{}", target.id.as_str());
    }
    Ok(())
}

/// A Skill that allows model invocation renders for Codex exactly as before: readers add no
/// frontmatter and no `agents/openai.yaml` is created.
#[test]
fn an_allowed_codex_skill_renders_without_reader_fields() -> Result<(), Box<dyn std::error::Error>>
{
    let (_temporary, home) = home_with(&[".codex", ".agents", ".cursor", ".dsh", ".pi/agent"])?;
    let environment = HarnessEnvironment::for_home(&home);
    let codex = user_target(
        &discover_targets(&[], &environment),
        HarnessId::Codex,
        ":user",
    )?;
    let content = "---\nname: careful-review\ndescription: Go slowly.\n---\n# Careful review\n";
    let mut skill = resource(ResourceKind::Skill, SLUG, content);
    skill.update_invocation_policy(InvocationPolicy {
        allow_model_invocation: true,
        user: InvocationSetting::Inherit,
    })?;
    let bundle = files(&skill, false);
    let gateway = NativeHarnessTargetGateway::new(environment);
    let plan = gateway.render(&skill, &bundle, &codex, None)?;
    gateway.apply(&skill, &bundle, &codex, &plan, None, "2026-11-24T00:00:00Z")?;
    let shared = home.join(".agents/skills").join(SLUG);
    assert_eq!(fs::read_to_string(shared.join("SKILL.md"))?, content);
    assert!(!shared.join("agents").exists());
    Ok(())
}
