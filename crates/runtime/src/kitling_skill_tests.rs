use super::{
    KitlingSkillState, NAME, NAME_TAKEN, SKILL_MD, classify, classify_against, description, marker,
    plan_disable, read,
};
use crate::library::LibraryRuntime;
use crate::test_support::{TestLibrary, TestResult, claude_code_only, test_library};
use domain::inputs::CreateResourceInput;
use domain::resource::{InvocationPolicy, ResourceKind};
use engine::commands::LibraryCommand;
use engine::mutations::LibraryMutation;
use std::path::PathBuf;
use tempfile::TempDir;

#[test]
fn the_shipped_skill_carries_its_marker_name_and_description() {
    assert_eq!(marker(SKILL_MD), Some("1"));
    assert!(SKILL_MD.starts_with(&format!("---\nname: {NAME}\n")));
    assert!(description(SKILL_MD).starts_with("Use when the user wants to save, find"));
    assert!(!description(SKILL_MD).contains('\n'));
}

#[test]
fn the_marker_is_read_only_from_frontmatter_metadata() {
    let marked = "---\nname: kitling\nmetadata:\n  kitling-skill: \"2\"\n---\n# Body\n";
    assert_eq!(marker(marked), Some("2"));
    let unquoted = "---\nname: kitling\nmetadata:\n  other: x\n  kitling-skill: 3\n---\n";
    assert_eq!(marker(unquoted), Some("3"));
    for unmarked in [
        "---\nname: kitling\n---\nmetadata:\n  kitling-skill: \"1\"\n",
        "---\nname: kitling\nkitling-skill: \"1\"\n---\n",
        "---\nname: kitling\nmetadata:\n  kitling-skill: \"\"\n---\n",
        "# kitling\n",
    ] {
        assert_eq!(marker(unmarked), None, "{unmarked:?}");
    }
}

#[test]
fn the_skill_named_kitling_is_classified_by_its_marker_and_text() {
    assert_eq!(classify(None), KitlingSkillState::Off);
    assert_eq!(classify(Some(SKILL_MD)), KitlingSkillState::Current);
    let edited = SKILL_MD.replace("## Rules", "## My rules");
    assert_eq!(classify(Some(&edited)), KitlingSkillState::Edited);
    assert_eq!(
        classify(Some("---\nname: kitling\n---\n# Mine\n")),
        KitlingSkillState::NameTaken
    );
    let old = "---\nname: kitling\nmetadata:\n  kitling-skill: \"1\"\n---\n# Old\n";
    assert_eq!(
        classify_against(Some(old), SKILL_MD, &[old]),
        KitlingSkillState::Outdated
    );
    assert_eq!(
        classify_against(Some(SKILL_MD), SKILL_MD, &[old]),
        KitlingSkillState::Current
    );
    assert!(KitlingSkillState::Outdated.is_on());
    assert!(KitlingSkillState::Edited.is_on());
    assert!(!KitlingSkillState::NameTaken.is_on());
    assert!(!KitlingSkillState::Off.is_on());
}

struct Fixture {
    _root: TempDir,
    home: PathBuf,
    runtime: LibraryRuntime,
}

fn fixture() -> TestResult<Fixture> {
    let (TestLibrary { folder, home, .. }, runtime) =
        test_library(claude_code_only(), &[".claude"])?;
    Ok(Fixture {
        _root: folder,
        home,
        runtime,
    })
}

impl Fixture {
    fn state(&self) -> Result<KitlingSkillState, String> {
        Ok(read(&self.runtime)?.state)
    }

    fn apply(&self, mutation: LibraryMutation) -> TestResult {
        self.runtime.request_plugin_observation();
        let generation = self.runtime.coordinator().current_generation()?;
        self.runtime.execute(LibraryCommand::Mutate {
            generation,
            mutation,
        })?;
        Ok(())
    }

    fn enable(&self) -> TestResult {
        if let Some(create) = read(&self.runtime)?.enable()? {
            self.apply(create)?;
        }
        Ok(())
    }

    fn disable(&self) -> TestResult {
        if let Some(delete) = plan_disable(&self.runtime, &read(&self.runtime)?)? {
            self.apply(delete)?;
        }
        Ok(())
    }

    fn delivered(&self) -> PathBuf {
        self.home
            .join(".claude/skills/kitling/skills/kitling/SKILL.md")
    }
}

#[test]
fn turning_it_on_creates_and_delivers_the_marked_skill_and_off_removes_it() -> TestResult {
    let fixture = fixture()?;
    assert_eq!(fixture.state()?, KitlingSkillState::Off);

    fixture.enable()?;
    let status = read(&fixture.runtime)?;
    assert_eq!(status.state, KitlingSkillState::Current);
    let detail = status.detail.as_ref().ok_or("the skill")?;
    assert_eq!(detail.resource.entrypoint_content, SKILL_MD);
    assert_eq!(detail.resource.description, description(SKILL_MD));
    let delivered = std::fs::read_to_string(fixture.delivered())?;
    assert_eq!(
        marker(&delivered),
        Some("1"),
        "the marker reaches the harness: `metadata` is not a capability field"
    );
    assert_eq!(status.enable()?, None, "turning it on again plans nothing");
    assert_eq!(
        status.bring_up_to_date(),
        None,
        "a current copy needs no update"
    );

    fixture.disable()?;
    assert_eq!(fixture.state()?, KitlingSkillState::Off);
    assert!(!fixture.delivered().exists());
    assert_eq!(
        plan_disable(&fixture.runtime, &read(&fixture.runtime)?)?,
        None
    );
    Ok(())
}

#[test]
fn the_persons_own_kitling_skill_is_never_replaced_or_deleted() -> TestResult {
    let fixture = fixture()?;
    let own = "---\nname: kitling\ndescription: Mine\n---\n# My notes\n";
    fixture.apply(LibraryMutation::CreateResource {
        input: CreateResourceInput {
            name: NAME.to_owned(),
            description: "Mine".to_owned(),
            kind: ResourceKind::Skill,
            content: own.to_owned(),
            tags: Vec::new(),
            invocation_policy: InvocationPolicy::default(),
        },
        project_id: None,
        idempotency_key: None,
    })?;

    let status = read(&fixture.runtime)?;
    assert_eq!(status.state, KitlingSkillState::NameTaken);
    assert_eq!(status.enable(), Err(NAME_TAKEN.to_owned()));
    assert_eq!(plan_disable(&fixture.runtime, &status)?, None);
    assert_eq!(status.bring_up_to_date(), None);
    let detail = read(&fixture.runtime)?.detail.ok_or("the skill")?;
    assert_eq!(detail.resource.entrypoint_content, own);
    Ok(())
}
