//! Links a person put in a harness's skills folder: each reads as delivered, broken, or a
//! folder Kitling does not write through, with a plain reason.

use super::*;
use engine::read_models::{ResourceDetail, TakenCopyReason};
use std::error::Error;

const SKILL: &str = "---\nname: code-review\ndescription: Reviews code\n---\n\n# Review\n";

struct LinkFixture {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    environment: HarnessEnvironment,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
}

impl LinkFixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let library = tempdir()?;
        let home = tempdir()?;
        for root in [".codex", ".agents/skills", ".pi/agent/skills"] {
            fs::create_dir_all(home.path().join(root))?;
        }
        ResourceAuthoring::default().create_resource(
            library.path(),
            CreateResourceInput {
                description: "Reviews code".to_owned(),
                ..skill_input("code-review", SKILL)
            },
        )?;
        let environment = installed_home_environment(home.path());
        let coordinator = test_coordinator(SqliteLibraryBackend::new(
            library.path(),
            environment.clone(),
        ));
        Ok(Self {
            library,
            home,
            environment,
            coordinator,
        })
    }

    fn resource_id(&self) -> Result<ResourceId, Box<dyn Error>> {
        let snapshot = load_test_snapshot(self.library.path())?;
        Ok(storage::test_support::test_id::<ResourceId>(
            snapshot.resources[0].id.clone(),
        ))
    }

    fn target(&self, harness: HarnessId) -> Result<HarnessTarget, Box<dyn Error>> {
        let mut snapshot = load_test_snapshot(self.library.path())?;
        apply_harness_inventory(&mut snapshot, &self.environment);
        user_target(&snapshot.targets, harness)
    }

    fn deliver(&self, harness: HarnessId) -> Result<(), Box<dyn Error>> {
        let resource_id = self.resource_id()?;
        let target = self.target(harness)?;
        let CommandResult::TargetInstallPlan { plan, .. } =
            self.coordinator
                .execute(LibraryCommand::PrepareInstallPlan {
                    generation: self.coordinator.current_generation()?,
                    resource_id: resource_id.clone(),
                    target_id: target.id.to_string(),
                    expected_target_root: target
                        .install_root(ResourceKind::Skill)
                        .to_string_lossy()
                        .into_owned(),
                    precondition: current_precondition(&self.coordinator, &resource_id)?,
                    targets: None,
                })?
        else {
            return Err("no plan".into());
        };
        self.coordinator.mutate(LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
        })?;
        Ok(())
    }

    fn observe(&self) -> Result<(), Box<dyn Error>> {
        let (_, result) = self.coordinator.observe_sources()?;
        self.coordinator
            .mutate(LibraryMutation::AdoptNativeResources {
                candidates: result
                    .candidates
                    .into_iter()
                    .map(|candidate| candidate.candidate)
                    .collect(),
            })?;
        Ok(())
    }

    fn detail(&self) -> Result<ResourceDetail, Box<dyn Error>> {
        self.coordinator.review(&self.resource_id()?)
    }

    fn pi_link(&self) -> PathBuf {
        self.home
            .path()
            .join(".pi/agent/skills/kitling-code-review")
    }

    fn link_pi_to(&self, destination: &Path) -> Result<(), Box<dyn Error>> {
        std::os::unix::fs::symlink(destination, self.pi_link())?;
        Ok(())
    }

    fn reasons(&self) -> Result<Vec<TakenCopyReason>, Box<dyn Error>> {
        Ok(self
            .detail()?
            .taken_copies
            .into_iter()
            .map(|copy| copy.reason)
            .collect())
    }
}

#[cfg(unix)]
#[test]
fn a_link_to_a_copy_kitling_keeps_in_sync_counts_as_delivered() -> Result<(), Box<dyn Error>> {
    let fixture = LinkFixture::new()?;
    fixture.observe()?;
    fixture.deliver(HarnessId::Codex)?;
    let codex_copy = fixture
        .home
        .path()
        .join(".agents/skills/kitling-code-review");
    assert!(codex_copy.join("SKILL.md").is_file());
    fixture.link_pi_to(&codex_copy)?;
    fixture.observe()?;

    assert_eq!(fixture.reasons()?, [], "no Not synced line");
    let detail = fixture.detail()?;
    assert!(
        detail.linked_target_ids.iter().any(|id| {
            detail
                .targets
                .iter()
                .any(|target| target.id.as_str() == id.as_str() && target.harness == HarnessId::Pi)
        }),
        "Pi reads Kitling's Codex copy through the link: {:?}",
        detail.linked_target_ids
    );
    assert_eq!(
        load_test_snapshot(fixture.library.path())?.resources.len(),
        1,
        "the link is not a second Resource"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_broken_link_says_so_and_remove_link_takes_only_the_link() -> Result<(), Box<dyn Error>> {
    let fixture = LinkFixture::new()?;
    let gone = fixture.home.path().join("dev/skills/gone");
    fixture.link_pi_to(&gone)?;
    fixture.observe()?;

    let reasons = fixture.reasons()?;
    let [TakenCopyReason::BrokenLink { link, points_to }] = reasons.as_slice() else {
        return Err(format!("expected one broken link, got {reasons:?}").into());
    };
    assert_eq!(link, "~/.pi/agent/skills/kitling-code-review");
    assert_eq!(points_to, "~/dev/skills/gone");

    let outside = fixture.home.path().join("dev/skills/kept");
    fs::create_dir_all(&outside)?;
    fixture.coordinator.mutate(LibraryMutation::RemoveLink {
        resource_id: fixture.resource_id()?,
        target_id: fixture.target(HarnessId::Pi)?.id.to_string(),
        points_to: points_to.clone(),
    })?;
    assert!(
        matches!(fs::symlink_metadata(fixture.pi_link()), Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "the link is gone"
    );
    assert!(outside.is_dir(), "nothing else is touched");
    assert_eq!(fixture.reasons()?, []);
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_link_pointed_elsewhere_since_it_was_shown_is_not_removed() -> Result<(), Box<dyn Error>> {
    let fixture = LinkFixture::new()?;
    fixture.link_pi_to(&fixture.home.path().join("dev/skills/gone"))?;
    fixture.observe()?;
    fs::remove_file(fixture.pi_link())?;
    fixture.link_pi_to(&fixture.home.path().join("dev/skills/other"))?;
    let refused = fixture
        .coordinator
        .mutate(LibraryMutation::RemoveLink {
            resource_id: fixture.resource_id()?,
            target_id: fixture.target(HarnessId::Pi)?.id.to_string(),
            points_to: "~/dev/skills/gone".to_owned(),
        })
        .err()
        .map_or_default(|error| error.to_string());
    assert!(
        refused.contains("the link points somewhere else now"),
        "{refused}"
    );
    assert!(
        fs::symlink_metadata(fixture.pi_link())?
            .file_type()
            .is_symlink()
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_link_to_a_folder_outside_harness_folders_is_named_with_its_path() -> Result<(), Box<dyn Error>>
{
    let fixture = LinkFixture::new()?;
    let elsewhere = fixture.home.path().join("dev/skills/review");
    fs::create_dir_all(&elsewhere)?;
    fs::write(
        elsewhere.join("SKILL.md"),
        "---\nname: code-review\ndescription: Mine\n---\n\n# Mine\n",
    )?;
    fixture.link_pi_to(&elsewhere)?;
    fixture.observe()?;

    let reasons = fixture.reasons()?;
    assert!(
        reasons.iter().any(|reason| matches!(
            reason,
            TakenCopyReason::LinkOutside { points_to } if points_to == "~/dev/skills/review"
        )),
        "{reasons:?}"
    );
    for reason in &reasons {
        if let TakenCopyReason::CouldntUpdate(why) = reason {
            assert!(
                !why.contains("Target application failed")
                    && !why.contains("Harness Target work failed"),
                "{why}"
            );
        }
    }
    Ok(())
}
