//! Suggested Projects: repositories the user recently ran agents in that are not Projects yet,
//! offered so one can be added in a click.
//!
//! The evidence is the agents' own session history
//! ([`harnesses::session_folders::recent_session_folders`]), never a scan of the disk, and a
//! suggestion is only ever offered: nothing is added on its own. Nothing read here leaves the
//! machine.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use harnesses::inventory::HarnessEnvironment;
use harnesses::session_folders::{
    DEFAULT_SESSION_WINDOW, SessionFolderLimits, recent_session_folders,
};

/// Most suggestions offered at once: a few is a hint, more would be a list to work through.
pub const MAX_SUGGESTIONS: usize = 3;

/// One repository offered as a Project.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectSuggestion {
    /// The repository's main checkout, canonical.
    pub path: PathBuf,
    /// The folder's name, as the Project would be named.
    pub name: String,
    /// When an agent last ran a session there.
    pub last_used: SystemTime,
}

/// A folder from the history, mapped to the repository it belongs to and made canonical.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SuggestionCandidate {
    pub root: PathBuf,
    pub last_used: SystemTime,
}

/// What the suggestions leave out, every path canonical.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SuggestionExclusions {
    /// The home folder: running an agent there says nothing about a repository.
    pub home: Option<PathBuf>,
    /// The Projects already in the Library.
    pub projects: Vec<PathBuf>,
    /// The folders the user asked not to be suggested again.
    pub dismissed: Vec<PathBuf>,
    /// Scratch locations (temporary and app-data folders): agents work in throwaway clones and
    /// test repositories there, never in a Project, so nothing under them is suggested.
    pub ignored: Vec<PathBuf>,
}

/// The suggestions among `candidates`: newest first, each once, at most [`MAX_SUGGESTIONS`].
///
/// A candidate is left out when it is the home folder or holds it, when a Project covers it or
/// lies inside it (a Project inside a repository already brings the repository's agents in),
/// when it was dismissed, or when it lies in a scratch location.
#[must_use]
pub fn suggest(
    mut candidates: Vec<SuggestionCandidate>,
    exclusions: &SuggestionExclusions,
) -> Vec<ProjectSuggestion> {
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.last_used));
    let mut suggestions = Vec::<ProjectSuggestion>::new();
    for candidate in candidates {
        let root = candidate.root;
        let excluded = exclusions
            .home
            .as_deref()
            .is_some_and(|home| home.starts_with(&root))
            || exclusions
                .projects
                .iter()
                .any(|project| root.starts_with(project) || project.starts_with(&root))
            || exclusions.dismissed.contains(&root)
            || exclusions
                .ignored
                .iter()
                .any(|ignored| root.starts_with(ignored))
            || suggestions.iter().any(|seen| seen.path == root);
        if excluded {
            continue;
        }
        let name = root.file_name().map_or_else(
            || root.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        suggestions.push(ProjectSuggestion {
            path: root,
            name,
            last_used: candidate.last_used,
        });
        if suggestions.len() == MAX_SUGGESTIONS {
            break;
        }
    }
    suggestions
}

/// The repositories agents ran in during the window before `now` that `projects` and
/// `dismissed` leave to suggest. Reads session history and `.git` folders, so run it off the
/// foreground.
#[must_use]
pub fn project_suggestions(
    environment: &HarnessEnvironment,
    projects: &[PathBuf],
    dismissed: &[PathBuf],
    now: SystemTime,
) -> Vec<ProjectSuggestion> {
    project_suggestions_ignoring(
        environment,
        projects,
        dismissed,
        now,
        &scratch_locations(environment),
    )
}

/// The temporary and app-data folders agents use for scratch work on this machine, canonical:
/// the system temporary folders and the home folder's `Library`. A location holding the home
/// folder itself is left out (a sandbox's or test's home lives in a temporary folder), so
/// that home's own repositories can still be suggested.
fn scratch_locations(environment: &HarnessEnvironment) -> Vec<PathBuf> {
    let mut locations = vec![
        std::env::temp_dir(),
        PathBuf::from("/tmp"),
        PathBuf::from("/private/tmp"),
        PathBuf::from("/var/folders"),
        PathBuf::from("/private/var/folders"),
    ];
    let home = environment.home_dir().map(canonical_or_given);
    locations.extend(home.as_ref().map(|home| home.join("Library")));
    let mut locations = locations
        .iter()
        .map(|location| canonical_or_given(location))
        .filter(|location| !home.as_ref().is_some_and(|home| home.starts_with(location)))
        .collect::<Vec<_>>();
    locations.sort();
    locations.dedup();
    locations
}

/// [`project_suggestions`], leaving out everything under `ignored` instead of this machine's
/// scratch locations.
fn project_suggestions_ignoring(
    environment: &HarnessEnvironment,
    projects: &[PathBuf],
    dismissed: &[PathBuf],
    now: SystemTime,
    ignored: &[PathBuf],
) -> Vec<ProjectSuggestion> {
    let since = now
        .checked_sub(DEFAULT_SESSION_WINDOW)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let candidates = recent_session_folders(environment, since, SessionFolderLimits::default())
        .into_iter()
        .filter_map(|folder| {
            Some(SuggestionCandidate {
                root: resolve(&folder.path)?,
                last_used: folder.last_used,
            })
        })
        .collect();
    let exclusions = SuggestionExclusions {
        home: environment.home_dir().map(canonical_or_given),
        projects: projects
            .iter()
            .map(|path| canonical_or_given(path))
            .collect(),
        dismissed: dismissed
            .iter()
            .map(|path| canonical_or_given(path))
            .collect(),
        ignored: ignored.to_vec(),
    };
    suggest(candidates, &exclusions)
}

/// The canonical main checkout of the repository holding `folder`. A worktree resolves to the
/// repository it belongs to, so it is never suggested as a Project of its own. `None` outside
/// any repository (a scratch or temporary folder is no Project) or when the folder is gone.
fn resolve(folder: &Path) -> Option<PathBuf> {
    let folder = std::fs::canonicalize(folder)
        .ok()
        .filter(|folder| folder.is_dir())?;
    harnesses::project_exclude::main_checkout(&folder)
        .and_then(|root| std::fs::canonicalize(root).ok())
}

/// `path` made canonical, or as given when it cannot be (a Project whose folder moved still
/// covers its old path).
fn canonical_or_given(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn candidate(root: &str, seconds: u64) -> SuggestionCandidate {
        SuggestionCandidate {
            root: PathBuf::from(root),
            last_used: at(seconds),
        }
    }

    fn suggested(
        candidates: Vec<SuggestionCandidate>,
        exclusions: &SuggestionExclusions,
    ) -> Vec<String> {
        suggest(candidates, exclusions)
            .into_iter()
            .map(|suggestion| suggestion.path.display().to_string())
            .collect()
    }

    #[test]
    fn newest_first_each_once_and_at_most_three() {
        let candidates = vec![
            candidate("/work/a", 10),
            candidate("/work/b", 50),
            candidate("/work/a", 40),
            candidate("/work/c", 30),
            candidate("/work/d", 20),
        ];
        assert_eq!(
            suggested(candidates, &SuggestionExclusions::default()),
            ["/work/b", "/work/a", "/work/c"]
        );
    }

    #[test]
    fn a_suggestion_is_named_by_its_folder_and_keeps_its_newest_use() {
        let suggestions = suggest(
            vec![
                candidate("/work/comfy-app", 5),
                candidate("/work/comfy-app", 9),
            ],
            &SuggestionExclusions::default(),
        );
        assert_eq!(
            suggestions,
            vec![ProjectSuggestion {
                path: PathBuf::from("/work/comfy-app"),
                name: "comfy-app".to_owned(),
                last_used: at(9),
            }]
        );
    }

    #[test]
    fn the_home_folder_projects_and_dismissed_folders_are_left_out() {
        let exclusions = SuggestionExclusions {
            home: Some(PathBuf::from("/Users/me")),
            projects: vec![
                PathBuf::from("/Users/me/work/mono/app"),
                PathBuf::from("/Users/me/work/site"),
            ],
            dismissed: vec![PathBuf::from("/Users/me/work/old")],
            ignored: Vec::new(),
        };
        let cases = [
            ("/Users/me", false, "the home folder itself"),
            ("/Users", false, "a folder holding the home folder"),
            (
                "/Users/me/work/mono",
                false,
                "a repository holding a Project",
            ),
            ("/Users/me/work/site", false, "a Project"),
            (
                "/Users/me/work/site/docs",
                false,
                "a folder inside a Project",
            ),
            ("/Users/me/work/old", false, "a dismissed folder"),
            ("/Users/me/work/old-api", true, "a sibling sharing a prefix"),
        ];
        for (root, offered, why) in cases {
            let suggestions = suggested(vec![candidate(root, 1)], &exclusions);
            assert_eq!(!suggestions.is_empty(), offered, "{why}: {root}");
        }
    }

    /// A folder is suggested as its repository; a folder outside any repository, or one that
    /// no longer exists, not at all.
    #[test]
    fn folders_resolve_to_their_repository() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let repository = root.path().join("comfy-app");
        std::fs::create_dir_all(repository.join(".git/objects"))?;
        std::fs::write(repository.join(".git/HEAD"), "ref: refs/heads/main\n")?;
        std::fs::create_dir_all(repository.join("packages/web"))?;
        let loose = root.path().join("notes");
        std::fs::create_dir_all(&loose)?;
        assert_eq!(
            resolve(&repository.join("packages/web")),
            Some(std::fs::canonicalize(&repository)?)
        );
        // A scratch or temporary folder in no repository is never a Project to suggest.
        assert_eq!(resolve(&loose), None);
        assert_eq!(resolve(&root.path().join("gone")), None);
        Ok(())
    }

    /// Temporary and app-data folders hold agents' scratch work, repositories included
    /// (throwaway clones, test fixtures): nothing under them is suggested.
    #[test]
    fn nothing_under_a_scratch_location_is_suggested() {
        let exclusions = SuggestionExclusions {
            ignored: vec![
                PathBuf::from("/private/tmp"),
                PathBuf::from("/Users/me/Library"),
            ],
            ..SuggestionExclusions::default()
        };
        let cases = [
            ("/private/tmp", false),
            ("/private/tmp/claude-501/scratch/repo", false),
            (
                "/Users/me/Library/Application Support/Claude/scratch-workspaces/a/scratch-2026-11-14",
                false,
            ),
            ("/Users/me/work/api", true),
        ];
        for (root, offered) in cases {
            let suggestions = suggested(vec![candidate(root, 1)], &exclusions);
            assert_eq!(!suggestions.is_empty(), offered, "{root}");
        }
    }

    /// A home inside a temporary folder (a sandbox's or a test's) keeps that folder suggestible;
    /// a real home leaves every temporary folder and its own `Library` out.
    #[test]
    fn scratch_locations_never_hold_the_home_folder() -> Result<(), Box<dyn std::error::Error>> {
        let sandbox = tempfile::tempdir()?;
        let inside = scratch_locations(&HarnessEnvironment::for_home(sandbox.path()));
        let home = std::fs::canonicalize(sandbox.path())?;
        assert!(
            inside.iter().all(|location| !home.starts_with(location)),
            "{inside:?}"
        );
        assert!(inside.contains(&home.join("Library")));
        let real = scratch_locations(&HarnessEnvironment::for_home("/Users/me"));
        assert!(real.contains(&canonical_or_given(Path::new("/private/tmp"))));
        assert!(real.contains(&PathBuf::from("/Users/me/Library")));
        Ok(())
    }

    /// End to end over a scratch home: a Claude Code session in a repository's subfolder is
    /// suggested as the repository until it is added or dismissed.
    #[test]
    fn a_session_in_a_repository_is_suggested_until_added_or_dismissed()
    -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let repository = home.path().join("comfy-app");
        std::fs::create_dir_all(repository.join(".git/objects"))?;
        std::fs::write(repository.join(".git/HEAD"), "ref: refs/heads/main\n")?;
        std::fs::create_dir_all(repository.join("src"))?;
        let sessions = home.path().join(".claude/projects/-comfy-app-src");
        std::fs::create_dir_all(&sessions)?;
        std::fs::write(
            sessions.join("s.jsonl"),
            serde_json::json!({"type": "user", "cwd": repository.join("src")}).to_string(),
        )?;
        let environment = HarnessEnvironment::for_home(home.path());
        let now = SystemTime::now() + Duration::from_secs(60);
        let canonical = std::fs::canonicalize(&repository)?;
        let offered = project_suggestions_ignoring(&environment, &[], &[], now, &[]);
        assert_eq!(
            offered
                .iter()
                .map(|s| (&s.path, s.name.as_str()))
                .collect::<Vec<_>>(),
            [(&canonical, "comfy-app")]
        );
        assert_eq!(
            project_suggestions_ignoring(
                &environment,
                std::slice::from_ref(&repository),
                &[],
                now,
                &[]
            ),
            Vec::new()
        );
        assert_eq!(
            project_suggestions_ignoring(
                &environment,
                &[],
                std::slice::from_ref(&canonical),
                now,
                &[]
            ),
            Vec::new()
        );
        Ok(())
    }
}
