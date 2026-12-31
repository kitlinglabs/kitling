//! The changes left to commit in each Project, as git last said.
//!
//! Asking git takes a process per Project, and up to its deadline on a stalled disk, so a host
//! that keeps statuses on screen keeps the answers here ([`ProjectChanges::keep`]) and asks again
//! off the lanes ([`ProjectChanges::read_again`]) when a Project can have changed. Any other host
//! answers once and exits, so each status asks git itself.

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use domain::library::ProjectChange;
use engine::read_models::{ProjectFolder, ProjectSummary};
use harnesses::inventory::supported_harnesses;

/// What git last said, by Project path; `None` until a host keeps the answers.
type Kept = Option<HashMap<String, Vec<ProjectChange>>>;

#[derive(Clone, Debug, Default)]
pub struct ProjectChanges {
    kept: Arc<Mutex<Kept>>,
}

impl ProjectChanges {
    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From now on a status never asks git: the caller does, with [`Self::read_again`].
    pub fn keep(&self) {
        self.lock().get_or_insert_default();
    }

    pub(crate) fn of(&self, project: &ProjectSummary) -> Option<Vec<ProjectChange>> {
        match project.folder {
            ProjectFolder::Present => {}
            // Git was not asked, and is once the folder opens.
            ProjectFolder::Waiting => return None,
            ProjectFolder::Missing | ProjectFolder::Unreadable => return Some(Vec::new()),
        }
        if let Some(kept) = &*self.lock() {
            return kept.get(&project.path).cloned();
        }
        Some(ask_git(&project.path))
    }

    /// Asks git again for the Project at `path`; whether it said something else than before. Run
    /// it off the foreground and off the lanes.
    #[must_use]
    pub fn read_again(&self, path: &str) -> bool {
        let changes = ask_git(path);
        let before = self
            .lock()
            .get_or_insert_default()
            .insert(path.to_owned(), changes.clone());
        before.as_ref() != Some(&changes)
    }

    /// Forgets every other Project, so one added again is read again.
    pub fn retain(&self, paths: &[&str]) {
        if let Some(kept) = &mut *self.lock() {
            kept.retain(|path, _| paths.contains(&path.as_str()));
        }
    }
}

fn ask_git(path: &str) -> Vec<ProjectChange> {
    let catalog = [domain::library::Project {
        id: String::new(),
        name: String::new(),
        path: path.to_owned(),
        resource_ids: Vec::new(),
    }];
    let folders = harnesses::discovery::project_discovery_watch_roots_for_harnesses(
        &catalog,
        supported_harnesses(),
    );
    harnesses::project_ownership::changes_to_commit(Path::new(path), &folders)
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::library::ProjectChangeKind;
    use engine::read_models::ProjectFolder;

    #[test]
    fn kept_answers_change_only_when_git_is_asked_again() -> Result<(), Box<dyn std::error::Error>>
    {
        let folder = tempfile::tempdir()?;
        let skill = folder.path().join(".claude/skills/deploy/SKILL.md");
        std::fs::create_dir_all(skill.parent().ok_or("skill folder")?)?;
        std::fs::write(&skill, "# Deploy")?;
        for args in [
            &["init", "-q"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
            ],
        ] {
            let mut git = std::process::Command::new("git");
            git.current_dir(folder.path()).args(args);
            if args[0] == "-c" {
                git.args(["-c", "commit.gpgsign=false", "commit", "-q", "-m", "skill"]);
            }
            assert!(git.status()?.success(), "git {args:?}");
        }
        std::fs::write(&skill, "# Deploy, edited")?;
        let path = folder.path().to_string_lossy().into_owned();
        let project = |folder| ProjectSummary {
            id: "project".into(),
            name: "comfy-app".into(),
            path: path.clone(),
            folder,
            needs_trust: false,
            trusted: true,
            changes_to_commit: None,
        };
        let present = project(ProjectFolder::Present);
        let edited = vec![ProjectChange {
            path: ".claude/skills/deploy/SKILL.md".into(),
            kind: ProjectChangeKind::Changed,
        }];

        let changes = ProjectChanges::default();
        assert_eq!(
            changes.of(&present),
            Some(edited.clone()),
            "a one-shot host"
        );

        changes.keep();
        assert_eq!(changes.of(&present), None, "a status never asks git");
        assert_eq!(
            changes.of(&project(ProjectFolder::Missing)),
            Some(Vec::new())
        );
        assert!(changes.read_again(&path));
        assert!(!changes.read_again(&path), "git said the same");
        std::fs::write(&skill, "# Deploy")?;
        assert_eq!(changes.of(&present), Some(edited));
        assert!(changes.read_again(&path));
        assert_eq!(changes.of(&present), Some(Vec::new()));

        changes.retain(&[]);
        assert_eq!(changes.of(&present), None);
        Ok(())
    }
}
