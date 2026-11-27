//! The Delete sheet's words (docs/library-clarity-plan.md, Phase 2): its title, the one
//! sentence that names where a delete removes from, the folders behind it, why a copy stops it,
//! and its button. Pure functions of the members and their deletion plans.

use crate::routes::library::install_questions_presenters::kind_words;
use crate::routes::resources::resource_presenters::home_shortened;
use crate::routes::usage::usage_presenters::join_names;
use domain::harness::HarnessId;
use domain::library::Project;
use domain::resource::ResourceKind;
use engine::insights::deletion::{
    DeletionArtifactPlan, DeletionArtifactState, DeletionBlock, ResourceDeletionPlan,
};

pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const CHECK_AGAIN: &str = "Check again";
pub(crate) const DELETE_EVERYWHERE: &str = "Delete everywhere";
pub(crate) const TRY_AGAIN: &str = "Try again";
pub(crate) const SHOW_IN_FINDER: &str = "Show in Finder";
pub(crate) const CHECKING: &str = "Checking where it’s installed";
pub(crate) const CHANGED_SINCE_OPENED: &str = "This changed since you opened it.";
pub(crate) const COULDNT_CHECK: &str = "Couldn’t check where it’s installed.";
const CANT_BE_UNDONE: &str = "This can’t be undone.";

/// Where one member of a delete stands: its plan is on its way, failed, or answered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MemberReview {
    Loading,
    /// The plan could not be read; the person's words for why.
    Failed(String),
    Planned(ResourceDeletionPlan),
}

/// One Resource a Delete acts on, as the sheet shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SheetMember {
    pub(crate) name: String,
    pub(crate) kind: ResourceKind,
    pub(crate) review: MemberReview,
}

impl SheetMember {
    /// The member's plan, when it can be deleted now.
    pub(crate) fn deletable_plan(&self) -> Option<&ResourceDeletionPlan> {
        match &self.review {
            MemberReview::Planned(plan) if blocking(plan).next().is_none() => Some(plan),
            _ => None,
        }
    }
}

/// One folder the sheet lists: where it is, who reads it, and why it stops the delete.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FolderRow {
    /// The path as shown, with the home folder as `~`.
    pub(crate) path: String,
    /// The path Show in Finder reveals.
    pub(crate) full_path: String,
    /// "Claude Code, Codex · comfy-app".
    pub(crate) detail: String,
    /// Why the row stops the delete; `None` on a clean row, and on the only blocking row,
    /// whose reason the sentence says.
    pub(crate) reason: Option<String>,
}

/// What the sheet's body says once every plan has answered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SheetBody {
    /// A plan is on its way: a spinner in place of the sentence.
    Loading,
    /// The only member's plan failed: why, with Try again.
    Failed(String),
    Ready {
        sentence: String,
        /// One line per bulk member that can't go yet.
        member_lines: Vec<String>,
        /// Folders that stop the delete: always shown with Show in Finder, each with its reason
        /// when there are several.
        blocking: Vec<FolderRow>,
        /// The other folders: inline when there is one, otherwise behind a disclosure.
        folders: Vec<FolderRow>,
    },
}

/// The sheet's action beside Cancel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SheetAction {
    /// Delete, with its label, enabled once there is something to delete.
    Delete { label: String, enabled: bool },
    /// Nothing can go yet: check the copies again.
    CheckAgain,
}

/// "skill", "skills", or "resources" when the kinds differ.
fn noun(kinds: &[ResourceKind], count: usize) -> &'static str {
    match kinds.split_first() {
        Some((first, rest)) if rest.iter().all(|kind| kind == first) => {
            let (one, many) = kind_words(*first);
            if count == 1 { one } else { many }
        }
        _ if count == 1 => "resource",
        _ => "resources",
    }
}

/// "Delete Code Review everywhere?", "Delete 3 skills everywhere?".
pub(crate) fn delete_title(members: &[SheetMember]) -> String {
    if let [only] = members {
        return format!("Delete {} everywhere?", only.name);
    }
    let kinds = members.iter().map(|member| member.kind).collect::<Vec<_>>();
    format!(
        "Delete {} {} everywhere?",
        members.len(),
        noun(&kinds, members.len())
    )
}

/// "Delete skill" ("Delete everywhere" when a changed copy goes to the Trash), or in bulk "Delete 2 skills" over the members that can go.
pub(crate) fn delete_label(members: &[SheetMember]) -> String {
    let kinds = members
        .iter()
        .filter(|member| member.deletable_plan().is_some())
        .map(|member| member.kind)
        .collect::<Vec<_>>();
    match members {
        [only] => match only.deletable_plan() {
            Some(plan) if changed(plan).next().is_some() => DELETE_EVERYWHERE.to_owned(),
            _ => format!("Delete {}", kind_words(only.kind).0),
        },
        _ => delete_count_label(&kinds),
    }
}

/// "Delete 3 skills", "Delete 3 resources" when the kinds differ, "Delete 1 skill".
pub(crate) fn delete_count_label(kinds: &[ResourceKind]) -> String {
    format!("Delete {} {}", kinds.len(), noun(kinds, kinds.len()))
}

/// A copy changed in its harness: the delete can still go, sending it to the Trash.
fn is_changed(artifact: &DeletionArtifactPlan) -> bool {
    artifact.state == DeletionArtifactState::Modified
        && artifact.reason == Some(DeletionBlock::ChangedInHarness)
}

/// A copy that isn't plain to remove: changed, or blocking.
const fn is_problem(artifact: &DeletionArtifactPlan) -> bool {
    matches!(
        artifact.state,
        DeletionArtifactState::Modified | DeletionArtifactState::Blocked
    )
}

/// The copies of `plan` that stop its delete.
fn blocking(plan: &ResourceDeletionPlan) -> impl Iterator<Item = &DeletionArtifactPlan> {
    plan.artifacts
        .iter()
        .filter(|artifact| is_problem(artifact) && !is_changed(artifact))
}

/// The copies of `plan` changed in their harness, which a delete sends to the Trash.
fn changed(plan: &ResourceDeletionPlan) -> impl Iterator<Item = &DeletionArtifactPlan> {
    plan.artifacts
        .iter()
        .filter(|artifact| is_changed(artifact))
}

/// "the copy changed in `OpenCode` goes", "the 2 copies changed in Cursor and `OpenCode` go".
fn changed_copies(plans: &[&ResourceDeletionPlan]) -> Option<String> {
    let changed = plans
        .iter()
        .flat_map(|plan| changed(plan))
        .collect::<Vec<_>>();
    let (copies, go) = match changed.len() {
        0 => return None,
        1 => ("the copy".to_owned(), "goes"),
        count => (format!("the {count} copies"), "go"),
    };
    Some(format!(
        "{copies} changed in {} {go}",
        join_names(&harness_names(
            changed
                .iter()
                .flat_map(|artifact| artifact.harnesses.iter().copied())
        ))
    ))
}

/// `harnesses` in the order the harness specs load.
fn in_spec_order(harnesses: impl IntoIterator<Item = HarnessId>) -> Vec<HarnessId> {
    let order = runtime::harness_catalog::harnesses();
    let mut harnesses = harnesses.into_iter().collect::<Vec<_>>();
    harnesses.sort_by_key(|harness| {
        order
            .iter()
            .position(|known| known == harness)
            .unwrap_or(usize::MAX)
    });
    harnesses.dedup();
    harnesses
}

fn harness_names(harnesses: impl IntoIterator<Item = HarnessId>) -> Vec<&'static str> {
    in_spec_order(harnesses)
        .into_iter()
        .map(runtime::harness_catalog::display_name)
        .collect()
}

/// Why a copy stops a delete, starting a row ("Changed in Codex").
fn row_reason(artifact: &DeletionArtifactPlan) -> String {
    match artifact.reason {
        Some(DeletionBlock::ChangedInHarness) => format!(
            "Changed in {}",
            join_names(&harness_names(artifact.harnesses.iter().copied()))
        ),
        Some(DeletionBlock::OutsideAllowedRoots) => {
            "Outside the folders Kitling can delete from".to_owned()
        }
        Some(DeletionBlock::EscapesProject) => {
            "Reached through a link out of its project".to_owned()
        }
        Some(DeletionBlock::BadLink) => "Its link changed".to_owned(),
        Some(DeletionBlock::CantInspect) | None => "Couldn’t be read".to_owned(),
    }
}

/// The same reason inside a sentence ("changed in Codex").
fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().collect::<String>() + chars.as_str()
    })
}

/// "the copy" → "The copy".
fn upper_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + chars.as_str()
    })
}

/// What stops the delete of `plan`, after "Can't delete it yet: ".
fn blocked_clause(plan: &ResourceDeletionPlan) -> String {
    let blocking = plan
        .artifacts
        .iter()
        .filter(|artifact| is_problem(artifact))
        .collect::<Vec<_>>();
    let count = blocking.len();
    let copies = if count == 1 {
        "1 copy".to_owned()
    } else {
        format!("{count} copies")
    };
    let (is, its) = if count == 1 {
        ("is", "its")
    } else {
        ("are", "their")
    };
    let first = blocking.first().and_then(|artifact| artifact.reason);
    if !blocking.iter().all(|artifact| artifact.reason == first) {
        return format!("{copies} can’t be removed safely");
    }
    match first {
        Some(DeletionBlock::ChangedInHarness) => format!(
            "{copies} changed in {}",
            join_names(&harness_names(
                blocking
                    .iter()
                    .flat_map(|artifact| artifact.harnesses.iter().copied())
            ))
        ),
        Some(DeletionBlock::OutsideAllowedRoots) => {
            format!("{copies} {is} outside the folders Kitling can delete from")
        }
        Some(DeletionBlock::EscapesProject) => {
            format!("{copies} {is} reached through a link out of {its} project")
        }
        Some(DeletionBlock::BadLink) => {
            format!("the link to {copies} changed")
        }
        Some(DeletionBlock::CantInspect) | None => format!("{copies} couldn’t be read"),
    }
}

/// One folder of a plan as a row: its `~` path, its harnesses and Projects, and its reason
/// when it stops the delete.
fn folder_row(
    artifact: &DeletionArtifactPlan,
    projects: &[Project],
    home: Option<&str>,
) -> FolderRow {
    let mut detail = harness_names(artifact.harnesses.iter().copied()).join(", ");
    let project_names = artifact
        .project_ids
        .iter()
        .filter_map(|id| projects.iter().find(|project| project.id == id.as_str()))
        .map(|project| project.name.as_str())
        .collect::<Vec<_>>();
    if !project_names.is_empty() {
        if !detail.is_empty() {
            detail.push_str(" · ");
        }
        detail.push_str(&project_names.join(", "));
    }
    FolderRow {
        path: home_shortened(&artifact.display_path, home),
        full_path: artifact.display_path.clone(),
        detail,
        reason: is_problem(artifact).then(|| row_reason(artifact)),
    }
}

/// "Removes it from your Library, Claude Code, Codex and 2 projects. This can't be undone."
/// over every copy the plans remove (an already missing copy removes nothing); changed copies
/// are said to go to the Trash ("The copy changed in `OpenCode` goes to the Trash; the rest
/// can't be undone."). When every copy is in a Project, the harnesses are said to be there: "…and Claude Code in comfy-app."
fn removes_sentence(plans: &[&ResourceDeletionPlan], projects: &[Project], them: bool) -> String {
    let present = plans
        .iter()
        .flat_map(|plan| plan.artifacts.iter())
        .filter(|artifact| artifact.state != DeletionArtifactState::Missing)
        .collect::<Vec<_>>();
    let harnesses = harness_names(
        present
            .iter()
            .flat_map(|artifact| artifact.harnesses.iter().copied()),
    );
    let mut project_ids = present
        .iter()
        .flat_map(|artifact| artifact.project_ids.iter())
        .collect::<Vec<_>>();
    project_ids.sort();
    project_ids.dedup();
    let only_in_projects = !present.is_empty()
        && present
            .iter()
            .all(|artifact| !artifact.project_ids.is_empty());
    let mut places = vec!["your Library".to_owned()];
    if only_in_projects {
        let place = match project_ids.as_slice() {
            [only] => projects
                .iter()
                .find(|project| project.id == only.as_str())
                .map_or_else(|| "1 project".to_owned(), |project| project.name.clone()),
            ids => format!("{} projects", ids.len()),
        };
        // "from" keeps "Claude Code and Codex" one group after "your Library and".
        let from = if harnesses.len() > 1 { "from " } else { "" };
        places.push(format!("{from}{} in {place}", join_names(&harnesses)));
    } else {
        places.extend(harnesses.iter().map(|name| (*name).to_owned()));
        match project_ids.len() {
            0 => {}
            1 => places.push("1 project".to_owned()),
            count => places.push(format!("{count} projects")),
        }
    }
    let places = places.iter().map(String::as_str).collect::<Vec<_>>();
    let ending = changed_copies(plans).map_or_else(
        || CANT_BE_UNDONE.to_owned(),
        |copies| {
            format!(
                "{} to the Trash; the rest can’t be undone.",
                upper_first(&copies)
            )
        },
    );
    format!(
        "Removes {} from {}. {ending}",
        if them { "them" } else { "it" },
        join_names(&places)
    )
}

/// The sheet's body for `members` once read: the sentence, the bulk members that can't go, and
/// the folders, blocking ones first.
pub(crate) fn sheet_body(
    members: &[SheetMember],
    projects: &[Project],
    home: Option<&str>,
) -> SheetBody {
    if members
        .iter()
        .any(|member| member.review == MemberReview::Loading)
    {
        return SheetBody::Loading;
    }
    if let [only] = members {
        return match &only.review {
            MemberReview::Loading => SheetBody::Loading,
            MemberReview::Failed(error) => SheetBody::Failed(error.clone()),
            MemberReview::Planned(plan) => single_body(plan, projects, home),
        };
    }
    let deletable = members
        .iter()
        .filter_map(SheetMember::deletable_plan)
        .collect::<Vec<_>>();
    let member_lines = members
        .iter()
        .filter_map(|member| match &member.review {
            MemberReview::Planned(plan) => blocking(plan).next().map_or_else(
                || {
                    changed_copies(&[plan])
                        .map(|copies| format!("{}: {copies} to the Trash.", member.name))
                },
                |artifact| {
                    Some(format!(
                        "{} can’t be deleted yet: {}.",
                        member.name,
                        lower_first(&row_reason(artifact))
                    ))
                },
            ),
            MemberReview::Failed(_) => Some(format!(
                "{} can’t be deleted yet: Kitling couldn’t check it.",
                member.name
            )),
            MemberReview::Loading => None,
        })
        .collect();
    let sentence = if deletable.is_empty() {
        "Can’t delete them yet.".to_owned()
    } else {
        removes_sentence(&deletable, projects, deletable.len() > 1)
    };
    SheetBody::Ready {
        sentence,
        member_lines,
        blocking: Vec::new(),
        folders: present_folders(&deletable, projects, home),
    }
}

fn present_folders(
    plans: &[&ResourceDeletionPlan],
    projects: &[Project],
    home: Option<&str>,
) -> Vec<FolderRow> {
    let mut rows = plans
        .iter()
        .flat_map(|plan| plan.artifacts.iter())
        .filter(|artifact| artifact.state != DeletionArtifactState::Missing)
        .map(|artifact| folder_row(artifact, projects, home))
        .collect::<Vec<_>>();
    rows.dedup_by(|left, right| left.full_path == right.full_path);
    rows
}

fn single_body(plan: &ResourceDeletionPlan, projects: &[Project], home: Option<&str>) -> SheetBody {
    let (mut blocking, folders): (Vec<_>, Vec<_>) = present_folders(&[plan], projects, home)
        .into_iter()
        .partition(|row| row.reason.is_some());
    let deletable = self::blocking(plan).next().is_none();
    if deletable {
        // Only changed copies: each row says it goes to the Trash.
        for row in &mut blocking {
            if let Some(reason) = &mut row.reason {
                reason.push_str(" · goes to the Trash");
            }
        }
    } else if let [only] = blocking.as_mut_slice() {
        // One blocking copy: the sentence already says why.
        only.reason = None;
    }
    let sentence = if deletable {
        removes_sentence(&[plan], projects, false)
    } else {
        format!("Can’t delete it yet: {}.", blocked_clause(plan))
    };
    SheetBody::Ready {
        sentence,
        member_lines: Vec::new(),
        blocking,
        folders,
    }
}

/// Delete while something can go, or Check again when nothing can.
pub(crate) fn sheet_action(members: &[SheetMember]) -> SheetAction {
    let answered = members
        .iter()
        .all(|member| member.review != MemberReview::Loading);
    let deletable = members
        .iter()
        .filter(|member| member.deletable_plan().is_some())
        .count();
    let blocked = members
        .iter()
        .any(|member| matches!(&member.review, MemberReview::Planned(_)))
        && deletable == 0;
    if answered && blocked {
        return SheetAction::CheckAgain;
    }
    SheetAction::Delete {
        label: delete_label(members),
        enabled: answered && deletable > 0,
    }
}

/// "Show 4 folders".
pub(crate) fn show_folders(count: usize) -> String {
    format!("Show {count} folders")
}

#[cfg(test)]
#[path = "delete_sheet_presenters_tests.rs"]
mod tests;
