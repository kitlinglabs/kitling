use std::path::Path;

use domain::harness::HarnessId;
use domain::installation::HarnessTarget;
use domain::library::Project;
use domain::resource::{RepresentationFormat, Resource, ResourceKind, Scope};

use crate::catalog::{TargetArtifact, render};
use crate::error::HarnessError;
use crate::inventory::{HarnessEnvironment, discover_targets};
use crate::test_fixtures::{TestResult, bundle, resource_fields};

/// The configuration folders of every built-in harness, so each has its user Targets.
const CONFIG_FOLDERS: &[&str] = &[
    ".claude",
    ".codex",
    ".cursor",
    ".pi/agent",
    ".omp/agent",
    ".config/amp",
    ".config/opencode",
    ".copilot",
    ".gemini",
    ".gemini/antigravity",
    ".cline",
    ".kiro",
    ".deepseek",
    ".agents/skills",
];

struct Fixture {
    home: tempfile::TempDir,
    targets: Vec<HarnessTarget>,
}

fn fixture(prefix: &str) -> TestResult<Fixture> {
    let home = tempfile::tempdir()?;
    for folder in CONFIG_FOLDERS {
        std::fs::create_dir_all(home.path().join(folder))?;
    }
    let project = home.path().join("app");
    std::fs::create_dir_all(&project)?;
    let environment =
        HarnessEnvironment::for_home(home.path()).with_plugin_name(Some(prefix.to_owned()));
    let projects = [Project {
        id: "project-1".to_owned(),
        name: "app".to_owned(),
        path: project.to_string_lossy().into_owned(),
        resource_ids: Vec::new(),
    }];
    let targets = discover_targets(&projects, &environment);
    Ok(Fixture { home, targets })
}

impl Fixture {
    fn user(&self, harness: HarnessId) -> TestResult<&HarnessTarget> {
        self.targets
            .iter()
            .find(|target| target.harness == harness && target.scope == Scope::User)
            .ok_or_else(|| format!("no user Target for {harness:?}").into())
    }

    fn taking(&self, kind: ResourceKind, scope: Scope) -> Vec<&HarnessTarget> {
        self.targets
            .iter()
            .filter(|target| {
                target.scope == scope
                    && target.supports_kind(kind)
                    && crate::spec::spec(target.harness).supports_kind(kind)
            })
            .collect()
    }
}

fn item(kind: ResourceKind, slug: &str) -> TestResult<Resource> {
    let content = format!("---\nname: {slug}\ndescription: Reviews a change.\n---\n\nReview it.\n");
    let entrypoint = if kind == ResourceKind::Skill {
        "SKILL.md".to_owned()
    } else {
        format!("{slug}.md")
    };
    let mut fields = resource_fields(kind, slug, &entrypoint, &content);
    if kind != ResourceKind::Skill {
        fields.format = RepresentationFormat::PortableMarkdown;
    }
    Ok(Resource::try_from_fields(fields)?)
}

fn rendered(resource: &Resource, target: &HarnessTarget) -> TestResult<TargetArtifact> {
    Ok(render(resource, &bundle(resource, &[]), target)?)
}

/// The name the artifact is written under: a folder's name, or a file's name without its
/// extension.
fn written_name(artifact: &TargetArtifact) -> String {
    let path = Path::new(&artifact.artifact_relative_path);
    let name = if artifact.directory {
        path.file_name()
    } else {
        path.file_stem()
    };
    name.map_or_default(|name| name.to_string_lossy().into_owned())
}

fn entrypoint_text(artifact: &TargetArtifact) -> String {
    artifact
        .files
        .iter()
        .find(|file| file.target_relative_path == artifact.primary_relative_path)
        .map_or_default(|file| String::from_utf8_lossy(&file.content).into_owned())
}

fn written_path(artifact: &TargetArtifact) -> std::path::PathBuf {
    Path::new(&artifact.root_path).join(&artifact.artifact_relative_path)
}

#[test]
fn an_own_skill_is_prefixed_everywhere_but_in_kitlings_own_plugin() -> TestResult {
    let fixture = fixture("kitling")?;
    let review = item(ResourceKind::Skill, "review")?;
    let home = fixture.home.path();

    let claude = rendered(&review, fixture.user(HarnessId::ClaudeCode)?)?;
    assert_eq!(
        written_path(&claude),
        home.join(".claude/skills/kitling/skills/review"),
        "Claude Code shows /kitling:review"
    );
    assert!(entrypoint_text(&claude).contains("\nname: review\n"));

    let codex = rendered(&review, fixture.user(HarnessId::Codex)?)?;
    assert_eq!(
        written_path(&codex),
        home.join(".agents/skills/kitling-review")
    );
    assert!(entrypoint_text(&codex).starts_with("---\nname: kitling-review\n"));

    let others = fixture
        .taking(ResourceKind::Skill, Scope::User)
        .into_iter()
        .filter(|target| target.harness != HarnessId::ClaudeCode)
        .collect::<Vec<_>>();
    assert!(
        others.len() >= 5,
        "every other harness takes skills: {others:?}"
    );
    for target in others {
        let artifact = rendered(&review, target)?;
        assert_eq!(
            written_name(&artifact),
            "kitling-review",
            "{:?} folder",
            target.harness
        );
        assert!(
            entrypoint_text(&artifact).contains("name: kitling-review\n"),
            "{:?} frontmatter: {}",
            target.harness,
            entrypoint_text(&artifact)
        );
    }
    Ok(())
}

#[test]
fn a_plugin_skill_is_named_for_its_plugin_in_every_user_target() -> TestResult {
    for prefix in ["kitling", "af"] {
        let fixture = fixture(prefix)?;
        let wrangler =
            item(ResourceKind::Skill, "wrangler")?.with_plugin(Some("cloudflare".to_owned()));

        let claude = rendered(&wrangler, fixture.user(HarnessId::ClaudeCode)?)?;
        assert_eq!(
            written_path(&claude),
            fixture.home.path().join(format!(
                ".claude/skills/{prefix}/skills/cloudflare-wrangler"
            )),
            "Claude Code without the cloudflare plugin shows /{prefix}:cloudflare-wrangler"
        );
        for target in fixture.taking(ResourceKind::Skill, Scope::User) {
            let artifact = rendered(&wrangler, target)?;
            assert_eq!(
                written_name(&artifact),
                "cloudflare-wrangler",
                "{:?}, prefix {prefix}",
                target.harness
            );
            assert!(entrypoint_text(&artifact).contains("name: cloudflare-wrangler\n"));
        }
    }
    Ok(())
}

#[test]
fn project_items_keep_their_slug() -> TestResult {
    let fixture = fixture("kitling")?;
    for kind in [
        ResourceKind::Skill,
        ResourceKind::Agent,
        ResourceKind::Command,
    ] {
        let deploy = item(kind, "deploy")?.with_plugin(Some("cloudflare".to_owned()));
        let targets = fixture.taking(kind, Scope::Project);
        assert!(!targets.is_empty(), "{kind:?} has Project Targets");
        for target in targets {
            let artifact = rendered(&deploy, target)?;
            assert_eq!(
                written_name(&artifact),
                "deploy",
                "{kind:?} {:?}",
                target.harness
            );
            assert!(!entrypoint_text(&artifact).contains("kitling-deploy"));
        }
    }
    Ok(())
}

#[test]
fn agents_and_commands_follow_the_same_names() -> TestResult {
    let fixture = fixture("kitling")?;
    let home = fixture.home.path();
    for kind in [ResourceKind::Agent, ResourceKind::Command] {
        let review = item(kind, "review")?;
        let targets = fixture.taking(kind, Scope::User);
        assert!(targets.len() >= 2, "{kind:?} has user Targets: {targets:?}");
        for target in targets {
            let artifact = rendered(&review, target)?;
            let expected = if target.harness == HarnessId::ClaudeCode {
                "review"
            } else {
                "kitling-review"
            };
            assert_eq!(
                written_name(&artifact),
                expected,
                "{kind:?} {:?}",
                target.harness
            );
            if entrypoint_text(&artifact).contains("name:") {
                assert!(
                    entrypoint_text(&artifact).contains(&format!("name: {expected}")),
                    "{kind:?} {:?}: {}",
                    target.harness,
                    entrypoint_text(&artifact)
                );
            }
        }
    }
    let agent = rendered(
        &item(ResourceKind::Agent, "review")?,
        fixture.user(HarnessId::ClaudeCode)?,
    )?;
    assert_eq!(
        written_path(&agent),
        home.join(".claude/skills/kitling/agents/review.md"),
        "Claude Code shows the agent as kitling:review"
    );
    Ok(())
}

#[test]
fn kitlings_own_skill_named_like_the_prefix_is_not_doubled() -> TestResult {
    let fixture = fixture("kitling")?;
    let kitling = item(ResourceKind::Skill, "kitling")?;
    let codex = rendered(&kitling, fixture.user(HarnessId::Codex)?)?;
    assert_eq!(written_name(&codex), "kitling");
    Ok(())
}

#[test]
fn a_delivered_name_over_64_characters_is_refused_not_cut() -> TestResult {
    let fixture = fixture("kitling")?;
    let slug = format!("review-{}", "a".repeat(52));
    assert_eq!(slug.len(), 59);
    let long = item(ResourceKind::Skill, &slug)?;
    let codex = fixture.user(HarnessId::Codex)?;
    match render(&long, &bundle(&long, &[]), codex) {
        Err(HarnessError::DeliveredNameTooLong { name }) => {
            assert_eq!(name, format!("kitling-{slug}"));
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(
        written_name(&rendered(&long, fixture.user(HarnessId::ClaudeCode)?)?),
        slug,
        "Kitling's plugin needs no prefix, so the name fits there"
    );
    Ok(())
}
