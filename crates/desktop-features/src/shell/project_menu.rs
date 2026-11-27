//! What the sidebar and a Project's page say about Projects: their labels, what a Project asks
//! of the user, and the page's More menu.

use crate::actions::{OfferTeamPlugins, RemoveSelectedProject};
use desktop_app::workspace_selection::WorkspaceSelection;
use gpui::px;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use std::path::{Path, PathBuf};

/// Adds a Project; the sidebar, the Contexts picker, and ⌘O share it.
pub(crate) const ADD_PROJECT_LABEL: &str = "Add project…";
pub(crate) const REMOVE_PROJECT_MENU_LABEL: &str = "Remove project";
pub(crate) const TEAM_PLUGINS_MENU_LABEL: &str = "Your team's plugins";
// Fits a Project page's path line beside the details, so the compacted path keeps its project
// end visible instead of being cut by the line's ellipsis.
const WORKSPACE_PATH_MAX_CHARS: usize = 48;

pub(crate) fn workspace_path_label(path: &str) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    workspace_path_label_with_home(Path::new(path), home.as_deref())
}

pub(crate) fn workspace_path_label_with_home(path: &Path, home: Option<&Path>) -> String {
    let path = home
        .and_then(|home| path.strip_prefix(home).ok())
        .map_or_else(
            || path.display().to_string(),
            |relative| {
                if relative.as_os_str().is_empty() {
                    "~".to_owned()
                } else {
                    format!("~/{}", relative.display())
                }
            },
        );
    compact_workspace_path(&path, WORKSPACE_PATH_MAX_CHARS)
}

fn compact_workspace_path(path: &str, max_chars: usize) -> String {
    if path.chars().count() <= max_chars {
        return path.to_owned();
    }

    let marker = if path.starts_with("~/") {
        "~/…/"
    } else if path.starts_with('/') {
        "/…/"
    } else {
        "…/"
    };
    let available = max_chars.saturating_sub(marker.chars().count());
    if available == 0 {
        return marker.chars().take(max_chars).collect();
    }

    let mut tail = Vec::new();
    let mut tail_chars = 0;
    for component in path
        .split('/')
        .rev()
        .filter(|component| !component.is_empty() && *component != "~")
    {
        let separator = usize::from(!tail.is_empty());
        let component_chars = component.chars().count();
        if tail_chars + separator + component_chars > available {
            break;
        }
        tail.push(component);
        tail_chars += separator + component_chars;
    }

    if tail.is_empty() {
        let component = path
            .rsplit('/')
            .find(|component| !component.is_empty())
            .unwrap_or(path);
        let suffix = component
            .chars()
            .rev()
            .take(available)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>();
        return format!("{marker}{suffix}");
    }

    tail.reverse();
    format!("{marker}{}", tail.join("/"))
}

/// What the project menu offers for the selected Project.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SelectedProjectMenu {
    /// A Project is selected, so it can be removed.
    pub(crate) can_remove: bool,
    /// A trusted Project is selected, whose committed plugin settings can be offered.
    pub(crate) offers_team_plugins: bool,
}

/// The Project page's More menu: the team's plugins for a trusted Project, then Remove.
pub(crate) fn project_page_menu(menu: PopupMenu, selected: SelectedProjectMenu) -> PopupMenu {
    let mut menu = menu.min_w(px(220.));
    // A trusted Project's committed plugin settings, offered to the user's other agents.
    if selected.offers_team_plugins {
        menu = menu
            .item(PopupMenuItem::new(TEAM_PLUGINS_MENU_LABEL).action(Box::new(OfferTeamPlugins)));
    }
    // Any selected Project can be removed; the action asks first.
    if selected.can_remove {
        menu = menu.item(
            PopupMenuItem::new(REMOVE_PROJECT_MENU_LABEL).action(Box::new(RemoveSelectedProject)),
        );
    }
    menu
}

/// What a Project asks of the user, for its sidebar item's dot and accessible name: its folder
/// is gone, changes wait in git, or its files have not reached the user's other AI harnesses yet.
pub(crate) fn project_attention(project: &engine::read_models::ProjectSummary) -> Option<String> {
    if matches!(project.folder, engine::read_models::ProjectFolder::Missing) {
        Some("folder not found".to_owned())
    } else if matches!(
        project.folder,
        engine::read_models::ProjectFolder::Unreadable
    ) {
        Some("can’t read folder".to_owned())
    } else if !project.changes_to_commit.is_empty() {
        Some(changes_to_commit_label(project.changes_to_commit.len()))
    } else if project.needs_trust {
        Some("not copied to your other AI harnesses yet".to_owned())
    } else {
        None
    }
}

/// "1 change to commit", "3 changes to commit".
pub(crate) fn changes_to_commit_label(count: usize) -> String {
    if count == 1 {
        "1 change to commit".to_owned()
    } else {
        format!("{count} changes to commit")
    }
}

/// What a waiting change is, by the skill or file it touched: "deploy deleted".
pub(crate) fn change_line(change: &domain::library::ProjectChange) -> String {
    let path = std::path::Path::new(&change.path);
    // A skill is named by its folder (`…/skills/deploy/SKILL.md`), anything else by its file.
    let components = path
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let name = components
        .iter()
        .position(|component| component == "skills")
        .and_then(|index| components.get(index + 1))
        .cloned()
        .or_else(|| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| change.path.clone());
    let verb = match change.kind {
        domain::library::ProjectChangeKind::Changed => "changed",
        domain::library::ProjectChangeKind::Deleted => "deleted",
    };
    format!("{} {verb}", domain::trust::visible_text(&name))
}

/// The selected Project's summary in the Library status, if a Project is selected.
pub(crate) fn selected_project_summary<'a>(
    selection: &WorkspaceSelection,
    status: Option<&'a engine::read_models::LibraryStatusReadModel>,
) -> Option<&'a engine::read_models::ProjectSummary> {
    let selected = selection.project_id()?;
    status?
        .projects
        .iter()
        .find(|project| project.id == selected)
}

/// What the project menu offers for the selected Project, from the Library status.
pub(crate) fn selected_project_menu(
    selection: &WorkspaceSelection,
    status: Option<&engine::read_models::LibraryStatusReadModel>,
) -> SelectedProjectMenu {
    let summary = selected_project_summary(selection, status);
    SelectedProjectMenu {
        can_remove: summary.is_some(),
        offers_team_plugins: summary.is_some_and(|project| project.trusted),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remove_project_is_offered_only_while_a_project_is_selected() {
        let mut status = engine::read_models::LibraryStatusReadModel::empty(
            engine::ids::LibraryId::from_u128(1),
        );
        status.projects = vec![engine::read_models::ProjectSummary {
            id: "project".into(),
            name: "comfy-app".into(),
            path: "/comfy-app".into(),
            folder: engine::read_models::ProjectFolder::Present,
            needs_trust: false,
            trusted: true,
            changes_to_commit: Vec::new(),
        }];
        let selected = WorkspaceSelection::Project("project".into());
        assert!(selected_project_menu(&selected, Some(&status)).can_remove);
        assert!(!selected_project_menu(&WorkspaceSelection::GlobalVault, Some(&status)).can_remove);
    }

    #[test]
    fn a_change_is_named_by_its_skill_or_file() {
        use domain::library::{ProjectChange, ProjectChangeKind};
        assert_eq!(
            change_line(&ProjectChange {
                path: ".claude/skills/deploy/SKILL.md".into(),
                kind: ProjectChangeKind::Deleted,
            }),
            "deploy deleted"
        );
        assert_eq!(
            change_line(&ProjectChange {
                path: ".claude/agents/reviewer.md".into(),
                kind: ProjectChangeKind::Changed,
            }),
            "reviewer changed"
        );
        assert_eq!(changes_to_commit_label(1), "1 change to commit");
        assert_eq!(changes_to_commit_label(3), "3 changes to commit");
    }

    #[test]
    fn a_project_asks_for_its_missing_folder_before_its_copies() {
        let mut project = engine::read_models::ProjectSummary {
            id: "project".into(),
            name: "comfy-app".into(),
            path: "/comfy-app".into(),
            folder: engine::read_models::ProjectFolder::Present,
            needs_trust: false,
            trusted: true,
            changes_to_commit: Vec::new(),
        };
        assert_eq!(project_attention(&project), None);
        project.needs_trust = true;
        assert_eq!(
            project_attention(&project).as_deref(),
            Some("not copied to your other AI harnesses yet")
        );
        project.changes_to_commit = vec![domain::library::ProjectChange {
            path: ".claude/skills/deploy/SKILL.md".into(),
            kind: domain::library::ProjectChangeKind::Deleted,
        }];
        assert_eq!(
            project_attention(&project).as_deref(),
            Some("1 change to commit")
        );
        project.folder = engine::read_models::ProjectFolder::Unreadable;
        assert_eq!(
            project_attention(&project).as_deref(),
            Some("can’t read folder")
        );
        project.folder = engine::read_models::ProjectFolder::Missing;
        assert_eq!(
            project_attention(&project).as_deref(),
            Some("folder not found")
        );
    }

    #[test]
    fn team_plugins_are_offered_only_for_a_selected_trusted_project() {
        let mut status = engine::read_models::LibraryStatusReadModel::empty(
            engine::ids::LibraryId::from_u128(1),
        );
        status.projects = vec![engine::read_models::ProjectSummary {
            id: "project".into(),
            name: "comfy-app".into(),
            path: "/comfy-app".into(),
            folder: engine::read_models::ProjectFolder::Present,
            needs_trust: false,
            trusted: true,
            changes_to_commit: Vec::new(),
        }];
        let selected = WorkspaceSelection::Project("project".into());
        assert!(selected_project_menu(&selected, Some(&status)).offers_team_plugins);
        assert!(
            !selected_project_menu(&WorkspaceSelection::GlobalVault, Some(&status))
                .offers_team_plugins
        );
        status.projects[0].trusted = false;
        assert!(
            !selected_project_menu(&selected, Some(&status)).offers_team_plugins,
            "a Project's committed settings are read only once it is trusted"
        );
    }

    #[test]
    fn workspace_path_uses_home_abbreviation_when_the_path_fits() {
        assert_eq!(
            workspace_path_label_with_home(
                Path::new("/Users/kitling/Documents/git/comfyai"),
                Some(Path::new("/Users/kitling")),
            ),
            "~/Documents/git/comfyai"
        );
        assert_eq!(
            workspace_path_label_with_home(
                Path::new("/Users/kitling"),
                Some(Path::new("/Users/kitling")),
            ),
            "~"
        );
    }

    #[test]
    fn workspace_path_preserves_the_project_end_when_space_is_limited() {
        let label = workspace_path_label_with_home(
            Path::new(
                "/Users/kitling/Library/Application Support/Company/Clients/VeryLongOrgName/important-project",
            ),
            Some(Path::new("/Users/kitling")),
        );

        assert!(label.starts_with("~/…/"));
        assert!(label.ends_with("important-project"));
        assert!(label.chars().count() <= WORKSPACE_PATH_MAX_CHARS);
    }
}
