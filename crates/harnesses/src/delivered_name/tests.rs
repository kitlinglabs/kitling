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

fn fixture() -> TestResult<Fixture> {
    let home = tempfile::tempdir()?;
    for folder in CONFIG_FOLDERS {
        std::fs::create_dir_all(home.path().join(folder))?;
    }
    let project = home.path().join("app");
    std::fs::create_dir_all(&project)?;
    let environment = HarnessEnvironment::for_home(home.path());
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
fn an_own_item_keeps_its_name_in_every_harness() -> TestResult {
    let fixture = fixture()?;
    let home = fixture.home.path();
    for (kind, at_least) in [
        (ResourceKind::Skill, 5),
        (ResourceKind::Agent, 2),
        (ResourceKind::Command, 2),
    ] {
        let review = item(kind, "review")?;
        let targets = fixture.taking(kind, Scope::User);
        assert!(targets.len() >= at_least, "{kind:?}: {targets:?}");
        for target in targets {
            let artifact = rendered(&review, target)?;
            assert_eq!(
                written_name(&artifact),
                "review",
                "{kind:?} {:?}",
                target.harness
            );
            assert_eq!(
                crate::catalog::delivery_path(&review, target),
                Some(written_path(&artifact)),
                "{kind:?} {:?}: the path is known without rendering",
                target.harness
            );
            let text = entrypoint_text(&artifact);
            assert!(
                !text.contains("name:")
                    || text.contains("name: review\n")
                    || text.contains("name = \"review\""),
                "{kind:?} {:?} frontmatter: {text}",
                target.harness
            );
        }
    }
    let claude = fixture.user(HarnessId::ClaudeCode)?;
    let written = |kind| -> TestResult<std::path::PathBuf> {
        Ok(written_path(&rendered(&item(kind, "review")?, claude)?))
    };
    assert_eq!(
        written(ResourceKind::Skill)?,
        home.join(".claude/skills/review")
    );
    assert_eq!(
        written(ResourceKind::Agent)?,
        home.join(".claude/agents/review.md")
    );
    assert_eq!(
        written(ResourceKind::Command)?,
        home.join(".claude/skills/review")
    );
    Ok(())
}

#[test]
fn a_plugin_item_is_named_for_its_plugin_in_every_user_target() -> TestResult {
    let fixture = fixture()?;
    let own = item(ResourceKind::Skill, "review")?;
    let moonpay = item(ResourceKind::Skill, "review")?.with_plugin(Some("moonpay".to_owned()));
    for target in fixture.taking(ResourceKind::Skill, Scope::User) {
        assert_eq!(written_name(&rendered(&own, target)?), "review");
        let artifact = rendered(&moonpay, target)?;
        assert_eq!(
            written_name(&artifact),
            "moonpay-review",
            "{:?}",
            target.harness
        );
        assert!(entrypoint_text(&artifact).contains("name: moonpay-review\n"));
    }
    Ok(())
}

#[test]
fn project_items_keep_their_slug() -> TestResult {
    let fixture = fixture()?;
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
        }
    }
    Ok(())
}

#[test]
fn a_plugin_skill_named_like_its_plugin_is_not_doubled() -> TestResult {
    let fixture = fixture()?;
    let deploy = item(ResourceKind::Skill, "deploy")?.with_plugin(Some("deploy".to_owned()));
    let codex = rendered(&deploy, fixture.user(HarnessId::Codex)?)?;
    assert_eq!(written_name(&codex), "deploy");
    Ok(())
}

#[test]
fn a_delivered_name_over_64_characters_is_refused_not_cut() -> TestResult {
    let fixture = fixture()?;
    let slug = format!("review-{}", "a".repeat(52));
    assert_eq!(slug.len(), 59);
    let codex = fixture.user(HarnessId::Codex)?;
    let own = item(ResourceKind::Skill, &slug)?;
    assert_eq!(written_name(&rendered(&own, codex)?), slug);
    let long = own.with_plugin(Some("moonpay".to_owned()));
    match render(&long, &bundle(&long, &[]), codex) {
        Err(HarnessError::DeliveredNameTooLong { name }) => {
            assert_eq!(name, format!("moonpay-{slug}"));
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    Ok(())
}

#[test]
fn an_item_installed_beside_another_of_its_name_says_the_longer_one() -> TestResult {
    let fixture = fixture()?;
    let mut fields = item(ResourceKind::Skill, "review")?.into_fields();
    fields.slug = domain::identifiers::ResourceSlug::try_new("acme-review")?;
    let newcomer = Resource::try_from_fields(fields)?;
    for target in fixture.taking(ResourceKind::Skill, Scope::User) {
        let artifact = rendered(&newcomer, target)?;
        assert_eq!(
            written_name(&artifact),
            "acme-review",
            "{:?}",
            target.harness
        );
        assert!(entrypoint_text(&artifact).contains("name: acme-review\n"));
    }
    Ok(())
}
