//! The head of a Project's page: which Project it is, what the list below it holds, and what the
//! Project asks of the user (its folder gone or not readable, changes waiting in git, or its files
//! not yet copied to the other agents).
//!
//! A Project is a page, not a mode: the list under this header holds only what the repository
//! adds, so the header says once that everything in All resources works there too.

use crate::actions::{RefreshStatus, RemoveSelectedProject, ReviewProjectTrust};
use crate::shell::project_menu::{
    REMOVE_PROJECT_MENU_LABEL, SelectedProjectMenu, change_line, changes_to_commit_label,
    project_page_menu, workspace_path_label,
};
use desktop_ui::primitives::button::{ButtonRole, button as app_button, icon_button};
use engine::read_models::{ProjectFolder, ProjectSummary};
use gpui::{AnyElement, App, Role, SharedString, Window, div, prelude::*};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, StyledExt as _, h_flex, menu::DropdownMenu as _, v_flex,
};

/// What a Project's page lists, said once under its name.
pub(crate) const PROJECT_PAGE_LEAD: &str =
    "Only what this project adds. Everything in All resources works here too.";
/// The banner over a Project whose files have not reached the user's other agents. What copying
/// does is said once, in the sheet its button opens.
pub(crate) const PROJECT_NOT_COPIED_TITLE: &str =
    "Your other AI harnesses don't have these files yet";
/// Opens the review of what would be copied.
pub(crate) const PROJECT_REVIEW_AND_COPY: &str = "Review and copy";
/// The banner over a Project whose folder is gone.
pub(crate) const PROJECT_MISSING_TITLE: &str = "Folder not found";
pub(crate) const PROJECT_MISSING_BODY: &str =
    "If the project moved, remove it here and add its new folder.";
/// The banner over a Project whose folder is there but Kitling may not read, which on macOS
/// is the Files and Folders privacy setting (`~/Documents`, `~/Desktop`).
pub(crate) const PROJECT_UNREADABLE_TITLE: &str = "Can’t read folder";
pub(crate) const PROJECT_UNREADABLE_BODY: &str =
    "Allow Kitling in System Settings › Privacy & Security › Files and Folders, then check again.";
pub(crate) const PROJECT_OPEN_PRIVACY_SETTINGS: &str = "Open Privacy settings";
pub(crate) const PROJECT_CHECK_AGAIN: &str = "Check again";
/// System Settings' Files and Folders privacy pane.
const PRIVACY_FILES_AND_FOLDERS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";
/// Reveals the Project's folder, where the person commits the waiting changes.
pub(crate) const PROJECT_SHOW_IN_FINDER: &str = "Show in Finder";
/// Most waiting changes the banner names before "and N more".
const MAX_NAMED_CHANGES: usize = 3;
/// The More button's accessible name.
pub(crate) const PROJECT_MORE_ACTIONS: &str = "More project actions";

/// The banner a Project's page shows, if any. A missing or unreadable folder comes first:
/// nothing can be committed or copied from a folder Kitling cannot read. Changes waiting in git
/// come before copying, since they are the person's own work to finish.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProjectBanner {
    MissingFolder,
    /// The folder is still there, so the banner offers access, not removal (which stays in
    /// the More menu).
    UnreadableFolder,
    ChangesToCommit,
    NotCopied,
}

impl ProjectBanner {
    pub(crate) const fn of(project: &ProjectSummary) -> Option<Self> {
        if matches!(project.folder, ProjectFolder::Missing) {
            Some(Self::MissingFolder)
        } else if matches!(project.folder, ProjectFolder::Unreadable) {
            Some(Self::UnreadableFolder)
        } else if !project.changes_to_commit.is_empty() {
            Some(Self::ChangesToCommit)
        } else if project.needs_trust {
            Some(Self::NotCopied)
        } else {
            None
        }
    }
}

/// The waiting changes by name, "deploy deleted · review changed", then "and N more".
pub(crate) fn changes_body(project: &ProjectSummary) -> String {
    let mut lines = project
        .changes_to_commit
        .iter()
        .take(MAX_NAMED_CHANGES)
        .map(change_line)
        .collect::<Vec<_>>();
    let more = project
        .changes_to_commit
        .len()
        .saturating_sub(MAX_NAMED_CHANGES);
    if more > 0 {
        lines.push(format!("and {more} more"));
    }
    lines.join(" · ")
}

/// The page head for `project`, with its More menu offering what `menu` allows.
pub(crate) fn render_project_page_header(
    project: &ProjectSummary,
    menu: SelectedProjectMenu,
    cx: &App,
) -> AnyElement {
    let name = SharedString::from(project.name.clone());
    let path = SharedString::from(workspace_path_label(&project.path));
    let full_path = SharedString::from(project.path.clone());
    let title = h_flex()
        .gap_2()
        .min_w_0()
        .child(
            Icon::new(IconName::FolderClosed)
                .flex_shrink_0()
                .text_color(cx.theme().muted_foreground),
        )
        .child(
            div()
                .id("project-page-title")
                .test_support()
                .role(Role::Heading)
                .aria_level(1)
                .aria_label(name.clone())
                .min_w_0()
                .truncate()
                .text_lg()
                .font_semibold()
                .child(name),
        );
    let more = icon_button(
        "project-page-more",
        PROJECT_MORE_ACTIONS,
        Icon::new(IconName::Ellipsis),
        cx,
    )
    .dropdown_menu(move |popup, _: &mut Window, _| project_page_menu(popup, menu));
    v_flex()
        .id("project-page-header")
        .test_support()
        .role(Role::Group)
        .aria_label(format!("Project {}", project.name))
        .w_full()
        .gap_1()
        .px_4()
        .pt_3()
        .pb_3()
        .border_b_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .child(
            h_flex()
                .w_full()
                .justify_between()
                .gap_2()
                .child(title)
                .child(more),
        )
        .child(
            div()
                .id("project-page-path")
                .test_support()
                .role(Role::Label)
                .aria_label(full_path.clone())
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(full_path.clone()).build(window, cx)
                })
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(path),
        )
        // The lead holds only while the folder can be read; the banner says why it can't.
        .when(project.folder.is_present(), |this| {
            this.child(
                div()
                    .id("project-page-lead")
                    .test_support()
                    .role(Role::Label)
                    .aria_label(PROJECT_PAGE_LEAD)
                    .pt_1()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(PROJECT_PAGE_LEAD),
            )
        })
        .when_some(ProjectBanner::of(project), |this, banner| {
            this.child(render_banner(banner, project, cx))
        })
        .into_any_element()
}

/// The banner: what is the matter in words, then the one action that answers it.
fn render_banner(banner: ProjectBanner, project: &ProjectSummary, cx: &App) -> AnyElement {
    let (title, body, action): (String, Option<String>, AnyElement) = match banner {
        ProjectBanner::ChangesToCommit => {
            let folder = std::path::PathBuf::from(&project.path);
            (
                changes_to_commit_label(project.changes_to_commit.len()),
                Some(changes_body(project)),
                app_button("project-show-in-finder", ButtonRole::Neutral)
                    .label(PROJECT_SHOW_IN_FINDER)
                    .on_click(move |_, _, cx| cx.reveal_path(&folder))
                    .into_any_element(),
            )
        }
        ProjectBanner::NotCopied => (
            PROJECT_NOT_COPIED_TITLE.to_owned(),
            None,
            app_button("project-review-and-copy", ButtonRole::Primary)
                .label(PROJECT_REVIEW_AND_COPY)
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(ReviewProjectTrust), cx);
                })
                .into_any_element(),
        ),
        ProjectBanner::MissingFolder => (
            PROJECT_MISSING_TITLE.to_owned(),
            Some(PROJECT_MISSING_BODY.to_owned()),
            app_button("project-remove-missing", ButtonRole::Neutral)
                .label(REMOVE_PROJECT_MENU_LABEL)
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(RemoveSelectedProject), cx);
                })
                .into_any_element(),
        ),
        ProjectBanner::UnreadableFolder => (
            PROJECT_UNREADABLE_TITLE.to_owned(),
            Some(PROJECT_UNREADABLE_BODY.to_owned()),
            h_flex()
                .gap_2()
                .child(
                    app_button("project-open-privacy-settings", ButtonRole::Primary)
                        .label(PROJECT_OPEN_PRIVACY_SETTINGS)
                        .on_click(|_, _, cx| cx.open_url(PRIVACY_FILES_AND_FOLDERS_URL)),
                )
                .child(
                    app_button("project-check-again", ButtonRole::Neutral)
                        .label(PROJECT_CHECK_AGAIN)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(RefreshStatus), cx);
                        }),
                )
                .into_any_element(),
        ),
    };
    h_flex()
        .id("project-page-banner")
        .test_support()
        .role(Role::Status)
        .aria_label(
            body.as_ref()
                .map_or_else(|| title.clone(), |body| format!("{title}. {body}")),
        )
        .mt_2()
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .py_2()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(div().text_sm().font_medium().child(title))
                .when_some(body, |this, body| {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(body),
                    )
                }),
        )
        .child(div().flex_none().child(action))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> ProjectSummary {
        ProjectSummary {
            id: "project".into(),
            name: "comfy-app".into(),
            path: "/comfy-app".into(),
            folder: ProjectFolder::Present,
            needs_trust: false,
            trusted: true,
            changes_to_commit: Vec::new(),
        }
    }

    #[test]
    fn a_settled_project_shows_no_banner() {
        assert_eq!(ProjectBanner::of(&project()), None);
    }

    #[test]
    fn files_not_yet_copied_ask_for_a_review() {
        let project = ProjectSummary {
            needs_trust: true,
            trusted: false,
            ..project()
        };
        assert_eq!(ProjectBanner::of(&project), Some(ProjectBanner::NotCopied));
    }

    #[test]
    fn changes_to_commit_come_before_copying_and_are_named() {
        use domain::library::{ProjectChange, ProjectChangeKind};
        let change = |path: &str, kind| ProjectChange {
            path: path.into(),
            kind,
        };
        let project = ProjectSummary {
            needs_trust: true,
            changes_to_commit: vec![
                change(".claude/skills/deploy/SKILL.md", ProjectChangeKind::Deleted),
                change(".claude/skills/a/SKILL.md", ProjectChangeKind::Changed),
                change(".claude/skills/b/SKILL.md", ProjectChangeKind::Changed),
                change(".claude/skills/c/SKILL.md", ProjectChangeKind::Changed),
            ],
            ..project()
        };
        assert_eq!(
            ProjectBanner::of(&project),
            Some(ProjectBanner::ChangesToCommit)
        );
        assert_eq!(
            changes_body(&project),
            "deploy deleted · a changed · b changed · and 1 more"
        );
    }

    #[test]
    fn a_missing_folder_comes_before_copying() {
        let project = ProjectSummary {
            folder: ProjectFolder::Missing,
            needs_trust: true,
            ..project()
        };
        assert_eq!(
            ProjectBanner::of(&project),
            Some(ProjectBanner::MissingFolder)
        );
    }

    #[test]
    fn an_unreadable_folder_asks_for_access_before_anything_else() {
        let project = ProjectSummary {
            folder: ProjectFolder::Unreadable,
            needs_trust: true,
            changes_to_commit: vec![domain::library::ProjectChange {
                path: ".claude/skills/deploy/SKILL.md".into(),
                kind: domain::library::ProjectChangeKind::Deleted,
            }],
            ..project()
        };
        assert_eq!(
            ProjectBanner::of(&project),
            Some(ProjectBanner::UnreadableFolder)
        );
        assert_eq!(PROJECT_UNREADABLE_TITLE, "Can’t read folder");
        assert_eq!(
            PROJECT_UNREADABLE_BODY,
            "Allow Kitling in System Settings › Privacy & Security › Files and Folders, then check again."
        );
    }
}
