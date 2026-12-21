//! Finishing Setup moves the folders from before Kitling whose delivered name differs to the
//! Trash and removes links to them and broken links; a folder put back from the Trash stays.

use super::*;
use engine::operation::Actor;
use engine::read_models::{OldFolders, TakenCopyReason};
use std::error::Error;

const SKILL: &str = "---\nname: agents-sdk\ndescription: Builds agents\n---\n\n# Agents\n";

struct OldFolderFixture {
    library: tempfile::TempDir,
    home: tempfile::TempDir,
    coordinator: LibraryCoordinator<SqliteLibraryBackend>,
}

impl OldFolderFixture {
    /// `~/.agents/skills/agents-sdk` as `npx skills` leaves it, Pi's link to it, and a link in
    /// Pi's folder that is already broken; adopted as Setup adopts them.
    fn adopted() -> Result<Self, Box<dyn Error>> {
        let library = tempdir()?;
        let home = tempdir()?;
        for root in [".codex", ".agents/skills", ".pi/agent/skills"] {
            fs::create_dir_all(home.path().join(root))?;
        }
        let fixture = Self {
            coordinator: Self::coordinator(library.path(), home.path())?,
            library,
            home,
        };
        let folder = fixture.folder();
        fs::create_dir_all(&folder)?;
        fs::write(folder.join("SKILL.md"), SKILL)?;
        std::os::unix::fs::symlink(&folder, fixture.pi_link())?;
        std::os::unix::fs::symlink(fixture.home.path().join("dev/gone"), fixture.broken_link())?;
        fixture.observe()?;
        Ok(fixture)
    }

    fn coordinator(
        library: &Path,
        home: &Path,
    ) -> Result<LibraryCoordinator<SqliteLibraryBackend>, Box<dyn Error>> {
        Ok(test_coordinator(SqliteLibraryBackend::new(
            library,
            installed_home_environment(&home.canonicalize()?),
        )))
    }

    fn home(&self) -> PathBuf {
        self.home.path().canonicalize().unwrap_or_default()
    }

    fn folder(&self) -> PathBuf {
        self.home().join(".agents/skills/agents-sdk")
    }

    fn pi_link(&self) -> PathBuf {
        self.home().join(".pi/agent/skills/agents-sdk")
    }

    fn broken_link(&self) -> PathBuf {
        self.home().join(".pi/agent/skills/gone")
    }

    fn trashed(&self) -> Vec<String> {
        fs::read_dir(self.home().join(".Trash")).map_or_else(
            |_| Vec::new(),
            |entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            },
        )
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

    fn move_old_folders(&self) -> Result<OldFolders, Box<dyn Error>> {
        let command = LibraryCommand::MoveOldFolders {
            generation: self.coordinator.current_generation()?,
        };
        match self.coordinator.execute_as(command, Actor::app())? {
            CommandResult::OldFolders { folders } => Ok(folders),
            other => Err(format!("unexpected {other:?}").into()),
        }
    }

    fn resource(&self, slug: &str) -> Result<domain::resource::Resource, Box<dyn Error>> {
        load_test_snapshot(self.library.path())?
            .resources
            .into_iter()
            .find(|resource| resource.slug == slug)
            .ok_or_else(|| format!("no Resource {slug}").into())
    }

    fn deliver_to_codex(&self) -> Result<(), Box<dyn Error>> {
        let id =
            storage::test_support::test_id::<ResourceId>(self.resource("agents-sdk")?.id.clone());
        let coordinator = &self.coordinator;
        let resource_id = &id;
        let mut snapshot = load_test_snapshot(self.library.path())?;
        apply_harness_inventory(&mut snapshot, &installed_home_environment(self.home()));
        let target = user_target(&snapshot.targets, HarnessId::Codex)?;
        let CommandResult::TargetInstallPlan { plan, .. } =
            coordinator.execute(LibraryCommand::PrepareInstallPlan {
                generation: coordinator.current_generation()?,
                resource_id: resource_id.clone(),
                target_id: target.id.to_string(),
                expected_target_root: target
                    .install_root(ResourceKind::Skill)
                    .to_string_lossy()
                    .into_owned(),
                precondition: current_precondition(coordinator, resource_id)?,
                targets: None,
            })?
        else {
            return Err("no plan".into());
        };
        coordinator.mutate(LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
        })?;
        Ok(())
    }

    fn reasons(&self) -> Result<Vec<TakenCopyReason>, Box<dyn Error>> {
        let id =
            storage::test_support::test_id::<ResourceId>(self.resource("agents-sdk")?.id.clone());
        Ok(self
            .coordinator
            .review(&id)?
            .taken_copies
            .into_iter()
            .map(|copy| copy.reason)
            .collect())
    }
}

#[cfg(unix)]
#[test]
fn the_old_folder_goes_to_the_trash_with_its_link_and_kitlings_prefixed_copy_takes_over()
-> Result<(), Box<dyn Error>> {
    let fixture = OldFolderFixture::adopted()?;
    assert!(
        !fixture.resource("agents-sdk")?.sources.is_empty(),
        "Setup adopted the folder"
    );

    let folders = fixture.move_old_folders()?;

    assert_eq!(
        folders,
        OldFolders {
            trashed: vec![
                fixture
                    .home()
                    .join(".Trash/agents-sdk")
                    .display()
                    .to_string()
            ],
            failed: 0,
            failed_links: 0,
        }
    );
    assert!(!fixture.folder().exists());
    assert_eq!(fixture.trashed(), ["agents-sdk"]);
    assert!(
        matches!(fs::symlink_metadata(fixture.pi_link()), Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "Pi's link is removed"
    );
    assert!(
        matches!(fs::symlink_metadata(fixture.broken_link()), Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "a broken link is removed"
    );
    fixture.deliver_to_codex()?;
    let prefixed = fs::read_to_string(
        fixture
            .home()
            .join(".agents/skills/kitling-agents-sdk/SKILL.md"),
    )?;
    assert!(
        prefixed.contains("name: kitling-agents-sdk\n"),
        "{prefixed}"
    );
    fixture.observe()?;
    assert_eq!(
        load_test_snapshot(fixture.library.path())?.resources.len(),
        1,
        "Kitling's copy is not adopted back"
    );
    assert_eq!(fixture.reasons()?, [], "no Not synced line");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_move_stays_shows_a_line_and_try_again_moves_it()
-> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::PermissionsExt as _;
    let fixture = OldFolderFixture::adopted()?;
    let notes = fixture.home().join(".pi/agent/skills/notes");
    fs::create_dir_all(&notes)?;
    fs::write(
        notes.join("SKILL.md"),
        "---\nname: notes\ndescription: Takes notes\n---\n\n# Notes\n",
    )?;
    // A link elsewhere to the folder that will not move.
    let notes_link = fixture.home().join(".agents/skills/notes");
    std::os::unix::fs::symlink(&notes, &notes_link)?;
    fixture.observe()?;
    let pi_skills = fixture.home().join(".pi/agent/skills");
    fs::set_permissions(&pi_skills, fs::Permissions::from_mode(0o555))?;

    let folders = fixture.move_old_folders();
    fs::set_permissions(&pi_skills, fs::Permissions::from_mode(0o755))?;
    let folders = folders?;

    assert_eq!(
        (folders.trashed.len(), folders.failed, folders.failed_links),
        (1, 1, 2),
        "Pi's link to the moved folder and the link already broken are counted: {folders:?}"
    );
    assert!(!fixture.folder().exists(), "the other folder moved");
    assert!(notes.join("SKILL.md").is_file(), "the locked one stays");
    assert!(
        notes_link.join("SKILL.md").is_file(),
        "a link to the folder that stays still works, so it stays"
    );
    let id = storage::test_support::test_id::<ResourceId>(fixture.resource("notes")?.id.clone());
    let lines = fixture
        .coordinator
        .review(&id)?
        .taken_copies
        .into_iter()
        .map(|copy| (copy.path, copy.reason))
        .collect::<Vec<_>>();
    assert_eq!(
        lines,
        [(
            notes.display().to_string(),
            TakenCopyReason::CouldntMove {
                path: "~/.pi/agent/skills/notes".to_owned()
            }
        )]
    );

    let again = fixture.move_old_folders()?;

    assert_eq!(
        (again.trashed.len(), again.failed, again.failed_links),
        (2, 0, 0)
    );
    assert!(!notes.exists());
    for link in [fixture.pi_link(), fixture.broken_link(), notes_link] {
        assert_eq!(
            fs::symlink_metadata(&link)
                .map_err(|error| error.kind())
                .err(),
            Some(std::io::ErrorKind::NotFound),
            "Try again removes {}",
            link.display()
        );
    }
    assert_eq!(fixture.coordinator.review(&id)?.taken_copies, []);
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_folder_put_back_from_the_trash_serves_the_harnesses_that_read_it_and_never_moves_again()
-> Result<(), Box<dyn Error>> {
    let fixture = OldFolderFixture::adopted()?;
    let folders = fixture.move_old_folders()?;
    fixture.deliver_to_codex()?;
    let [trashed] = folders.trashed.as_slice() else {
        return Err(format!("{folders:?}").into());
    };

    // Finder's Put Back, and the next scan.
    fs::rename(trashed, fixture.folder())?;
    fixture.observe()?;

    let id =
        storage::test_support::test_id::<ResourceId>(fixture.resource("agents-sdk")?.id.clone());
    let detail = fixture.coordinator.review(&id)?;
    assert_eq!(detail.taken_copies, [], "no Not synced line");
    let codex = user_target(&detail.targets, HarnessId::Codex)?
        .id
        .to_string();
    assert!(
        detail.own_copy_targets.contains(&codex),
        "the folder serves Codex, so Kitling's copy steps aside there: {:?}",
        detail.own_copy_targets
    );

    let again = fixture.move_old_folders()?;

    assert_eq!(
        fs::read_to_string(fixture.folder().join("SKILL.md"))?,
        SKILL,
        "Try again leaves it where it was put back"
    );
    assert_eq!(fixture.trashed(), [] as [String; 0]);
    assert_eq!(again.trashed, [] as [String; 0]);
    assert_eq!(fixture.reasons()?, []);
    Ok(())
}
