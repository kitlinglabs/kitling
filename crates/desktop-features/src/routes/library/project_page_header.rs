//! The head of a Project's page: which Project it is, what the list below it holds, and what the
//! Project asks of the user (its folder gone or not readable, changes waiting in git, or its files
//! not yet synced to the other harnesses).
//!
//! A Project is a page, not a mode: the list under this header holds only what the repository
//! adds, so the header says once that everything in the Library works there too. A Project that
//! adds several kinds has a tab for each; one that adds a single kind says how many instead.

use crate::actions::{
    DismissTeamPlugins, OfferTeamPlugins, RefreshStatus, RemoveSelectedProject, ReviewProjectTrust,
};
use crate::features::menu::more_actions_button;
use crate::features::page_header::PageHeader;
use crate::routes::discover::discover_presenters::{PluginOffer, harness_names};
use crate::routes::library::library_presenters::kind_count_label;
use crate::routes::library::library_projection::KindFilter;
use crate::shell::project_menu::{
    REMOVE_PROJECT_MENU_LABEL, SelectedProjectMenu, change_line, changes_to_commit_label,
    project_page_menu, workspace_path_label,
};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::notice::Notice;
use desktop_ui::primitives::status::muted_line;
use engine::queries::{ResourceOffFilter, ResourceScope};
use engine::read_models::{ProjectFolder, ProjectSummary, ResourcePage};
use gpui::{AnyElement, App, Role, SharedString, Window, div, prelude::*};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, h_flex,
    menu::DropdownMenu as _,
    tab::{Tab, TabBar},
};

pub(crate) const PROJECT_PAGE_LEAD: &str =
    "Only what this project adds. Everything in your Library works here too.";
/// The kinds a Project can add, in tab order, which is also a page's `kind_counts` order.
const PROJECT_KINDS: [(&str, KindFilter); 4] = [
    ("Skills", KindFilter::Skill),
    ("Agents", KindFilter::Agent),
    ("Commands", KindFilter::Command),
    ("Instructions", KindFilter::Instruction),
];
pub(crate) const PROJECT_NOT_SYNCED_TITLE: &str = "Review files before syncing";
pub(crate) const PROJECT_NOT_SYNCED_BODY: &str = "Review this project’s files to sync them to your other AI harnesses. Committed files stay untouched.";
pub(crate) const PROJECT_REVIEW_AND_SYNC: &str = "Review and sync";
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
const PRIVACY_FILES_AND_FOLDERS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";
pub(crate) const PROJECT_SHOW_IN_FINDER: &str = "Show in Finder";
const MAX_NAMED_CHANGES: usize = 3;
pub(crate) const PROJECT_MORE_ACTIONS: &str = "More project actions";

/// The banner a Project's page shows, if any. A missing or unreadable folder comes first:
/// nothing can be committed or synced from a folder Kitling cannot read. Changes waiting in git
/// come before syncing, since they are the person's own work to finish.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProjectBanner {
    MissingFolder,
    UnreadableFolder,
    ChangesToCommit,
    NotSynced,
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
            Some(Self::NotSynced)
        } else {
            None
        }
    }
}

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
    lines.join(", ")
}

/// What a Project adds, by kind: its tabs. It outlives the page it was read from, so the tabs
/// hold still while the next one loads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectKinds {
    project_id: String,
    /// The kinds the Project has, whether or not the search or a filter matches any.
    present: [bool; 4],
    counts: [usize; 4],
}

impl ProjectKinds {
    /// The kinds after `page`, or `None` when it isn't a Project's page.
    pub(crate) fn read(before: Option<&Self>, page: &ResourcePage) -> Option<Self> {
        let (ResourceScope::Project(project_id) | ResourceScope::ProjectOnly(project_id)) =
            &page.scope
        else {
            return None;
        };
        let narrowed = !page.query.is_empty()
            || page.harness.is_some()
            || page.tag.is_some()
            || page.source.is_some()
            || page.off_filter == ResourceOffFilter::OnlyOff;
        // A search that matches no agent leaves the Agents tab where it was, at 0.
        let kept = before
            .filter(|kinds| narrowed && kinds.project_id == *project_id)
            .map_or([false; 4], |kinds| kinds.present);
        Some(Self {
            project_id: project_id.clone(),
            present: std::array::from_fn(|index| kept[index] || page.kind_counts[index] > 0),
            counts: page.kind_counts,
        })
    }

    pub(crate) fn is_of(&self, project_id: &str) -> bool {
        self.project_id == project_id
    }

    /// Whether the Project adds more than one kind, so its list can be narrowed to one.
    pub(crate) fn mixed(&self) -> bool {
        self.present.iter().filter(|present| **present).count() > 1
    }

    /// All, then each kind the Project has, with how many the list would show. None when there
    /// is nothing to switch between. `selected` always has its tab: it is the way back once the
    /// last of its kind is gone.
    pub(crate) fn tabs(&self, selected: KindFilter) -> Vec<(&'static str, KindFilter, usize)> {
        let kinds = PROJECT_KINDS
            .into_iter()
            .zip(self.present.into_iter().zip(self.counts))
            .filter(|((_, kind), (present, _))| *present || *kind == selected)
            .map(|((label, kind), (_, count))| (label, kind, count))
            .collect::<Vec<_>>();
        if kinds.len() < 2 {
            return Vec::new();
        }
        std::iter::once(("All", KindFilter::All, self.counts.iter().sum()))
            .chain(kinds)
            .collect()
    }

    /// "8 skills", for the Project whose one kind needs no tabs.
    pub(crate) fn single_kind_label(&self) -> Option<String> {
        if self.mixed() {
            return None;
        }
        let index = self.present.iter().position(|present| *present)?;
        Some(kind_count_label(PROJECT_KINDS[index].1, self.counts[index]))
    }
}

/// The segmented control under the header, as wide as its tabs. `None` when the Project has one
/// kind, or none.
pub(crate) fn project_tabs(
    kinds: &ProjectKinds,
    selected: KindFilter,
    on_select: impl Fn(KindFilter, &mut Window, &mut App) + 'static,
) -> Option<TabBar> {
    let tabs = kinds.tabs(selected);
    if tabs.is_empty() {
        return None;
    }
    let filters = tabs.iter().map(|(_, kind, _)| *kind).collect::<Vec<_>>();
    Some(
        TabBar::new("project-kind-tabs")
            .segmented()
            .small()
            .when_some(
                filters.iter().position(|kind| *kind == selected),
                TabBar::selected_index,
            )
            .children(tabs.into_iter().map(|(label, _, count)| {
                Tab::new()
                    .label(format!("{label} {count}"))
                    .aria_label(format!("{label}, {count}"))
            }))
            .on_click(move |index: &usize, window, cx| {
                if let Some(kind) = filters.get(*index) {
                    on_select(*kind, window, cx);
                }
            }),
    )
}

pub(crate) fn render_project_page_header(
    project: &ProjectSummary,
    menu: SelectedProjectMenu,
    count: Option<String>,
    tabs: Option<TabBar>,
    team_plugins: &[PluginOffer],
    cx: &App,
) -> AnyElement {
    let name = SharedString::from(project.name.clone());
    let path = SharedString::from(workspace_path_label(&project.path));
    let full_path = SharedString::from(project.path.clone());
    let more = more_actions_button("project-page-more", PROJECT_MORE_ACTIONS, cx)
        .dropdown_menu(move |popup, _: &mut Window, _| project_page_menu(popup, menu));
    let project_banner = ProjectBanner::of(project);
    PageHeader::new(
        "project-page-header",
        format!("Project {}", project.name),
        "project-page-title",
        name,
        Icon::new(IconName::FolderClosed),
    )
    // Its dots, not its button's padding, end at the gutter.
    .action(div().mr_neg_2().child(more))
    .when_some(count, PageHeader::count)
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
        this.child(muted_line("project-page-lead", PROJECT_PAGE_LEAD, cx).pt_1())
    })
    .when_some(project_banner, |this, banner| {
        this.child(render_banner(banner, project))
    })
    .when(
        project_banner.is_none() && !team_plugins.is_empty(),
        |this| this.child(render_team_plugins_banner(project, team_plugins)),
    )
    // In a row, the tabs are as wide as their labels.
    .when_some(tabs, |this, tabs| this.child(h_flex().pt_2().child(tabs)))
    .into_any_element()
}

fn render_banner(banner: ProjectBanner, project: &ProjectSummary) -> AnyElement {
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
        ProjectBanner::NotSynced => (
            PROJECT_NOT_SYNCED_TITLE.to_owned(),
            Some(PROJECT_NOT_SYNCED_BODY.to_owned()),
            app_button("project-review-and-sync", ButtonRole::Primary)
                .label(PROJECT_REVIEW_AND_SYNC)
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
    Notice::new("project-page-banner", title)
        .when_some(body, Notice::body)
        .action(action)
        .mt_2()
        .into_any_element()
}

pub(crate) fn team_plugins_banner_copy(
    project_name: &str,
    offers: &[PluginOffer],
) -> (String, String, String) {
    let mut sources = Vec::new();
    let mut targets = Vec::new();
    let mut repos = Vec::new();
    for offer in offers {
        for &harness in &offer.declared_by {
            if !sources.contains(&harness) {
                sources.push(harness);
            }
        }
        for &harness in &offer.missing {
            if !targets.contains(&harness) {
                targets.push(harness);
            }
        }
        let repo = offer.short_repository();
        if !repos.contains(&repo) {
            repos.push(repo);
        }
    }
    let from_text = harness_names(&sources);
    let to_text = harness_names(&targets);
    let title = if sources.len() == 1 {
        if offers.len() == 1 {
            format!("1 plugin from {from_text} isn’t in {to_text}")
        } else {
            format!(
                "{} plugins from {from_text} aren’t in {to_text}",
                offers.len()
            )
        }
    } else if offers.len() == 1 {
        format!("1 project plugin isn’t in {to_text}")
    } else {
        format!(
            "{} project plugins aren’t in all your harnesses",
            offers.len()
        )
    };
    let pronoun = if offers.len() == 1 { "its" } else { "their" };
    let repo_list = match repos.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    };
    let body = format!(
        "Bring {pronoun} skills, agents, and commands into {} from {repo_list}.",
        domain::trust::visible_text(project_name)
    );
    let action = if targets.len() == 1 {
        format!("Add to {to_text}")
    } else {
        "Add plugins".to_owned()
    };
    (title, body, action)
}

fn render_team_plugins_banner(project: &ProjectSummary, offers: &[PluginOffer]) -> AnyElement {
    let (title, body, action_label) = team_plugins_banner_copy(&project.name, offers);
    Notice::new("project-team-plugins-banner", title)
        .body(body)
        .action(
            app_button("project-dismiss-team-plugins", ButtonRole::Neutral)
                .label("Dismiss")
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(DismissTeamPlugins), cx);
                }),
        )
        .action(
            app_button("project-add-team-plugins", ButtonRole::Primary)
                .label(action_label)
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(OfferTeamPlugins), cx);
                }),
        )
        .mt_2()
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

    fn page(counts: [usize; 4], query: &str) -> ResourcePage {
        let request = engine::queries::ResourcePageRequest::new(0, 25, query, None)
            .with_scope(ResourceScope::ProjectOnly("project".into()));
        let mut page = ResourcePage::empty(
            engine::ids::LibraryId::from_u128(1),
            engine::ids::Generation::default(),
            &request,
        );
        page.kind_counts = counts;
        page
    }

    fn kinds(before: Option<&ProjectKinds>, counts: [usize; 4], query: &str) -> ProjectKinds {
        ProjectKinds::read(before, &page(counts, query))
            .unwrap_or_else(|| panic!("a Project's page has kinds"))
    }

    #[test]
    fn tabs_are_the_kinds_a_project_has_with_their_counts() {
        let mixed = kinds(None, [8, 3, 0, 1], "");
        assert_eq!(
            mixed.tabs(KindFilter::All),
            [
                ("All", KindFilter::All, 12),
                ("Skills", KindFilter::Skill, 8),
                ("Agents", KindFilter::Agent, 3),
                ("Instructions", KindFilter::Instruction, 1),
            ]
        );
        assert_eq!(mixed.single_kind_label(), None);
    }

    #[test]
    fn a_project_of_one_kind_has_a_count_and_no_tabs() {
        let skills = kinds(None, [8, 0, 0, 0], "");
        assert_eq!(skills.tabs(KindFilter::All), []);
        assert_eq!(skills.single_kind_label().as_deref(), Some("8 skills"));
        let empty = kinds(None, [0; 4], "");
        assert_eq!(empty.tabs(KindFilter::All), []);
        assert_eq!(empty.single_kind_label(), None);
    }

    /// Typing a search changes the counts, never which tabs there are.
    #[test]
    fn a_search_keeps_every_tab_in_place() {
        let before = kinds(None, [8, 3, 0, 0], "");
        let searched = kinds(Some(&before), [2, 0, 0, 0], "swift");
        assert_eq!(
            searched.tabs(KindFilter::All),
            [
                ("All", KindFilter::All, 2),
                ("Skills", KindFilter::Skill, 2),
                ("Agents", KindFilter::Agent, 0),
            ]
        );
        // Cleared, with the agents since deleted: one kind is left.
        assert_eq!(
            kinds(Some(&searched), [8, 0, 0, 0], "").tabs(KindFilter::All),
            []
        );
    }

    #[test]
    fn the_open_tab_stays_when_the_last_of_its_kind_goes() {
        let skills = kinds(None, [8, 0, 0, 0], "");
        assert_eq!(
            skills.tabs(KindFilter::Agent),
            [
                ("All", KindFilter::All, 8),
                ("Skills", KindFilter::Skill, 8),
                ("Agents", KindFilter::Agent, 0),
            ]
        );
    }

    #[test]
    fn a_settled_project_shows_no_banner() {
        assert_eq!(ProjectBanner::of(&project()), None);
    }

    #[test]
    fn files_not_yet_synced_ask_for_a_review() {
        let project = ProjectSummary {
            needs_trust: true,
            trusted: false,
            ..project()
        };
        assert_eq!(ProjectBanner::of(&project), Some(ProjectBanner::NotSynced));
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
            "deploy deleted, a changed, b changed, and 1 more"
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
    }

    #[test]
    fn team_plugins_banner_names_source_target_and_project() {
        use domain::harness::HarnessId;
        let one = [PluginOffer {
            plugin: "swift-tools".into(),
            repository: "github.com/acme/team-plugins".into(),
            declared_by: vec![HarnessId::ClaudeCode],
            missing: vec![HarnessId::Codex],
        }];
        let (title, body, action) = team_plugins_banner_copy("ember", &one);
        assert_eq!(title, "1 plugin from Claude Code isn’t in Codex");
        assert_eq!(
            body,
            "Bring its skills, agents, and commands into ember from acme/team-plugins."
        );
        assert_eq!(action, "Add to Codex");

        let two = [
            one[0].clone(),
            PluginOffer {
                plugin: "rust-tools".into(),
                repository: "github.com/acme/team-plugins".into(),
                declared_by: vec![HarnessId::Codex],
                missing: vec![HarnessId::ClaudeCode, HarnessId::Cursor],
            },
        ];
        let (title, body, action) = team_plugins_banner_copy("ember", &two);
        assert_eq!(title, "2 project plugins aren’t in all your harnesses");
        assert_eq!(
            body,
            "Bring their skills, agents, and commands into ember from acme/team-plugins."
        );
        assert_eq!(action, "Add plugins");
    }
}
