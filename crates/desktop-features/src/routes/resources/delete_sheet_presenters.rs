//! The Delete sheet's words: its title, the one
//! sentence that names where a delete removes from, the folders behind it, why a copy stops it,
//! and its button. Pure functions of the members and their deletion plans.

use crate::presenters::{capitalised, counted, join_names};
use crate::routes::discover::install::install_questions_presenters::kind_words;
use crate::routes::resources::resource_presenters::home_shortened;
use domain::harness::HarnessId;
use domain::identifiers::ProjectId;
use domain::library::Project;
use domain::resource::ResourceKind;
use engine::insights::deletion::{
    DeletedLink, DeletionArtifactPlan, DeletionArtifactState, DeletionBlock, ResourceDeletionPlan,
};
use engine::read_models::PluginLoad;

pub(crate) use crate::presenters::CANCEL;
pub(crate) const CHECK_AGAIN: &str = "Check again";
pub(crate) const DELETE_EVERYWHERE: &str = "Delete everywhere";
pub(crate) use crate::presenters::TRY_AGAIN;
pub(crate) const SHOW_IN_FINDER: &str = "Show in Finder";
pub(crate) const CHECKING: &str = "Checking where it’s installed";
pub(crate) const CHANGED_SINCE_OPENED: &str = "This changed since you opened it.";
pub(crate) const COULDNT_CHECK: &str = "Couldn’t check where it’s installed.";
const CANT_BE_UNDONE: &str = "This can’t be undone.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MemberReview {
    Loading,
    Failed(String),
    Planned(ResourceDeletionPlan),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SheetMember {
    pub(crate) name: String,
    pub(crate) kind: ResourceKind,
    pub(crate) review: MemberReview,
}

impl SheetMember {
    pub(crate) fn deletable_plan(&self) -> Option<&ResourceDeletionPlan> {
        match &self.review {
            MemberReview::Planned(plan) if blocking(plan).next().is_none() => Some(plan),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FolderRow {
    pub(crate) path: String,
    pub(crate) full_path: String,
    pub(crate) detail: String,
    pub(crate) reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SheetBody {
    Loading,
    Failed(String),
    Ready {
        sentence: String,
        /// One line per bulk member that can't go yet.
        member_lines: Vec<String>,
        blocking: Vec<FolderRow>,
        /// The other locations, links among them: inline when there is one, otherwise behind a
        /// disclosure.
        folders: Vec<FolderRow>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SheetAction {
    Delete { label: String, enabled: bool },
    CheckAgain,
}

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

pub(crate) fn delete_count_label(kinds: &[ResourceKind]) -> String {
    format!("Delete {} {}", kinds.len(), noun(kinds, kinds.len()))
}

fn is_changed(artifact: &DeletionArtifactPlan) -> bool {
    artifact.state == DeletionArtifactState::Modified
        && artifact.reason == Some(DeletionBlock::ChangedInHarness)
}

const fn is_problem(artifact: &DeletionArtifactPlan) -> bool {
    matches!(
        artifact.state,
        DeletionArtifactState::Modified | DeletionArtifactState::Blocked
    )
}

fn blocking(plan: &ResourceDeletionPlan) -> impl Iterator<Item = &DeletionArtifactPlan> {
    plan.artifacts
        .iter()
        .filter(|artifact| is_problem(artifact) && !is_changed(artifact))
}

fn changed(plan: &ResourceDeletionPlan) -> impl Iterator<Item = &DeletionArtifactPlan> {
    plan.artifacts
        .iter()
        .filter(|artifact| is_changed(artifact))
}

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

/// The name `load`'s harness turns its one skill off by, when Kitling can ask it to: a skill
/// the harness loads now, in a harness with such a switch (Codex), under a plain name.
pub(crate) fn switch_name(load: &PluginLoad) -> Option<&str> {
    load.switch
        .as_ref()
        .filter(|switch| {
            !switch.off
                && runtime::harness_cli::can_switch_plugin_skills(load.harness)
                && runtime::harness_cli::plain_skill_name(load.harness, &switch.name)
        })
        .map(|switch| switch.name.as_str())
}

/// Whether a Delete or Turn off leaves `load`'s harness loading the skill: it loads it now and
/// Kitling can't turn that one skill off there.
fn stays_loaded(load: &PluginLoad) -> bool {
    load.loads() && !load.unconfirmed && switch_name(load).is_none()
}

/// Over each Resource's plugin loads (one slice per Resource), the ones `keep` picks: their
/// harnesses and plugins, each once, and what to call the Resources ("it", "them", "3 of
/// them"). `None` when it picks none.
fn loads_phrase(
    loads: &[&[PluginLoad]],
    them: bool,
    keep: impl Fn(&PluginLoad) -> bool,
) -> Option<(String, String, String)> {
    let loaded = loads.iter().filter(|loads| loads.iter().any(&keep)).count();
    if loaded == 0 {
        return None;
    }
    let all = loads
        .iter()
        .flat_map(|loads| loads.iter())
        .filter(|load| keep(load));
    let harnesses = harness_names(all.clone().map(|load| load.harness));
    let mut plugins = Vec::<&str>::new();
    for load in all {
        if !plugins.contains(&load.plugin.as_str()) {
            plugins.push(&load.plugin);
        }
    }
    let object = if !them {
        "it".to_owned()
    } else if loaded == loads.len() {
        "them".to_owned()
    } else {
        format!("{loaded} of them")
    };
    let plugins = format!(
        "the {} plugin{}",
        join_names(&plugins),
        if plugins.len() == 1 { "" } else { "s" }
    );
    Some((join_names(&harnesses), plugins, object))
}

/// What a Delete or Turn off leaves loading, over each Resource's plugin loads (one slice per
/// Resource): "Claude Code still loads it from the rust-skills plugin." `them` says the
/// action covered several Resources; "3 of them" when only some are loaded from a plugin.
/// A skill Kitling turns off in its harness ([`switch_name`]) is not left loading. `None` when
/// nothing is left loading.
pub(crate) fn plugin_loads_sentence(loads: &[&[PluginLoad]], them: bool) -> Option<String> {
    let (harnesses, plugins, object) = loads_phrase(loads, them, stays_loaded)?;
    let verb = if harnesses.contains(" and ") {
        "load"
    } else {
        "loads"
    };
    Some(format!("{harnesses} still {verb} {object} from {plugins}."))
}

/// What a Delete or Turn off turns off in a harness that can turn one skill of a plugin off:
/// "Codex stops loading it from the agent-router plugin; the plugin's other skills stay on."
pub(crate) fn plugin_switch_sentence(loads: &[&[PluginLoad]], them: bool) -> Option<String> {
    let (harnesses, plugins, object) =
        loads_phrase(loads, them, |load| switch_name(load).is_some())?;
    let verb = if harnesses.contains(" and ") {
        "stop"
    } else {
        "stops"
    };
    Some(format!(
        "{harnesses} {verb} loading {object} from {plugins}; the plugin’s other skills stay on."
    ))
}

/// What a Delete or Turn off may leave loading in a harness whose plugins Kitling can't tell
/// are on (Cursor's marketplace plugins), matched by name only: "Cursor may still load a skill
/// with its name from the pstack plugin; only Cursor's Plugins settings can uninstall it."
pub(crate) fn plugin_maybe_sentence(loads: &[&[PluginLoad]], them: bool) -> Option<String> {
    let (harnesses, plugins, _) = loads_phrase(loads, them, |load| load.unconfirmed)?;
    let (object, pronoun) = if them {
        ("skills with their names", "them")
    } else {
        ("a skill with its name", "it")
    };
    Some(format!(
        "{harnesses} may still load {object} from {plugins}; only {harnesses}’s Plugins settings \
         can uninstall {pronoun}."
    ))
}

/// One skill of a plugin that Kitling asks its harness to turn off or on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SkillSwitchRequest {
    pub(crate) harness: HarnessId,
    /// The plugin's name: visible text.
    pub(crate) plugin: String,
    /// The plain `plugin:skill` name the harness knows the skill by.
    pub(crate) name: String,
    pub(crate) enabled: bool,
}

/// The plugin skills of `loads` to turn off (`enabled` false: the ones loaded now) or on again
/// (the ones turned off), each once, in a harness Kitling can ask.
pub(crate) fn skill_switches<'a>(
    loads: impl IntoIterator<Item = &'a PluginLoad>,
    enabled: bool,
) -> Vec<SkillSwitchRequest> {
    let mut switches = Vec::<SkillSwitchRequest>::new();
    for load in loads {
        let Some(switch) = load.switch.as_ref().filter(|switch| {
            switch.off == enabled
                && runtime::harness_cli::can_switch_plugin_skills(load.harness)
                && runtime::harness_cli::plain_skill_name(load.harness, &switch.name)
        }) else {
            continue;
        };
        if switches
            .iter()
            .any(|known| known.harness == load.harness && known.name == switch.name)
        {
            continue;
        }
        switches.push(SkillSwitchRequest {
            harness: load.harness,
            plugin: load.plugin.clone(),
            name: switch.name.clone(),
            enabled,
        });
    }
    switches
}

/// The notice when Kitling could not turn a plugin skill off or on: "Codex still loads
/// m01-ownership from the rust-skills plugin: <reason>".
pub(crate) fn skill_switch_failed(switch: &SkillSwitchRequest, reason: &str) -> String {
    let harness = runtime::harness_catalog::display_name(switch.harness);
    let skill = domain::trust::visible_text(
        switch
            .name
            .split_once(':')
            .map_or(switch.name.as_str(), |(_, skill)| skill),
    );
    let said = if switch.enabled {
        format!(
            "Couldn’t turn {skill} back on in {harness}’s {} plugin",
            switch.plugin
        )
    } else {
        format!(
            "{harness} still loads {skill} from the {} plugin",
            switch.plugin
        )
    };
    if reason.is_empty() {
        format!("{said}.")
    } else {
        format!("{said}: {reason}")
    }
}

/// A plugin the Delete sheet offers to uninstall from its harness, because that harness, or one
/// that loads that harness's plugins (Cursor loads Claude Code's), still loads a Resource being
/// deleted from it and its own command can remove it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UninstallOffer {
    pub(crate) harness: HarnessId,
    /// The plugin's name: visible text.
    pub(crate) plugin: String,
    /// The plain `name@marketplace` id the harness's command takes.
    pub(crate) plugin_id: String,
    /// The other harnesses that load this plugin from `harness`, which stop loading it too.
    pub(crate) also: Vec<HarnessId>,
}

impl UninstallOffer {
    /// "Also uninstall rust-skills from Claude Code", and "(Cursor stops loading it too)" when
    /// another harness loads it from there.
    pub(crate) fn label(&self) -> String {
        let label = format!(
            "Also uninstall {} from {}",
            self.plugin,
            runtime::harness_catalog::display_name(self.harness)
        );
        if self.also.is_empty() {
            return label;
        }
        let names = harness_names(self.also.iter().copied());
        format!(
            "{label} ({} {} loading it too)",
            join_names(&names),
            if names.len() == 1 { "stops" } else { "stop" }
        )
    }
}

/// The plugins the sheet offers to uninstall: each once, over the members that can be deleted,
/// at user scope with a plain id, in a harness whose own command Kitling can run (the plugin's
/// owner, for another harness's plugin), while it still loads a member Kitling can't turn off
/// there on its own.
pub(crate) fn uninstall_offers(members: &[SheetMember]) -> Vec<UninstallOffer> {
    let mut offers = Vec::<UninstallOffer>::new();
    for load in members
        .iter()
        .filter_map(SheetMember::deletable_plan)
        .flat_map(|plan| plan.plugin_loads.iter())
        .filter(|load| stays_loaded(load))
    {
        let owner = load.owner();
        let Some(id) = load.plugin_id.as_deref().filter(|id| {
            runtime::harness_cli::can_uninstall_plugins(owner)
                && runtime::harness_cli::plain_plugin_id(id)
        }) else {
            continue;
        };
        let index = offers
            .iter()
            .position(|offer| offer.harness == owner && offer.plugin_id == id)
            .unwrap_or_else(|| {
                offers.push(UninstallOffer {
                    harness: owner,
                    plugin: load.plugin.clone(),
                    plugin_id: id.to_owned(),
                    also: Vec::new(),
                });
                offers.len() - 1
            });
        if load.harness != owner && !offers[index].also.contains(&load.harness) {
            offers[index].also.push(load.harness);
        }
    }
    offers
}

/// Under the offers: what uninstalling takes with it, since the plugin may hold more than the
/// Resources being deleted.
pub(crate) const UNINSTALL_TAKES_ALL: &str = "Uninstalling removes everything in the plugin from that harness: its other skills, agents \
     and commands, and its hooks and MCP servers.";

/// The notice when an uninstall the sheet started ends: done, or why not (`failure`, the
/// harness's own words when it said any).
pub(crate) fn uninstall_notice(offer: &UninstallOffer, failure: Option<&str>) -> String {
    let harness = runtime::harness_catalog::display_name(offer.harness);
    match failure {
        None => format!("Uninstalled {} from {harness}.", offer.plugin),
        Some("") => format!("Couldn’t uninstall {} from {harness}.", offer.plugin),
        Some(reason) => format!(
            "Couldn’t uninstall {} from {harness}: {reason}",
            offer.plugin
        ),
    }
}

/// Said once a Resource is deleted; `locations` is how many places in the harnesses' folders it
/// left, the ones the sheet listed.
pub(crate) fn deleted_notice(name: &str, locations: usize) -> String {
    if locations == 0 {
        return format!("Deleted {name}");
    }
    let locations = counted(locations, "location", "locations");
    format!("Deleted {name} from {locations} in your AI harnesses")
}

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

fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().collect::<String>() + chars.as_str()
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
    let copies = counted(count, "copy", "copies");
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

/// "Claude Code in comfy-app".
fn whose(harnesses: &[HarnessId], project_ids: &[ProjectId], projects: &[Project]) -> String {
    let mut detail = harness_names(harnesses.iter().copied()).join(", ");
    let project_names = project_ids
        .iter()
        .filter_map(|id| projects.iter().find(|project| project.id == id.as_str()))
        .map(|project| project.name.as_str())
        .collect::<Vec<_>>();
    if !project_names.is_empty() {
        if !detail.is_empty() {
            detail.push_str(" in ");
        }
        detail.push_str(&project_names.join(", "));
    }
    detail
}

fn link_row(link: &DeletedLink, projects: &[Project], home: Option<&str>) -> FolderRow {
    FolderRow {
        path: home_shortened(&link.display_path, home),
        full_path: link.display_path.clone(),
        detail: format!(
            "Link for {}",
            whose(&link.harnesses, &link.project_ids, projects)
        ),
        reason: None,
    }
}

fn folder_row(
    artifact: &DeletionArtifactPlan,
    projects: &[Project],
    home: Option<&str>,
) -> FolderRow {
    FolderRow {
        path: home_shortened(&artifact.display_path, home),
        full_path: artifact.display_path.clone(),
        detail: whose(&artifact.harnesses, &artifact.project_ids, projects),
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
                capitalised(&copies)
            )
        },
    );
    let sentence = format!(
        "Removes {} from {}. {ending}",
        if them { "them" } else { "it" },
        join_names(&places)
    );
    let loads = plans
        .iter()
        .map(|plan| plan.plugin_loads.as_slice())
        .collect::<Vec<_>>();
    [
        Some(sentence),
        plugin_switch_sentence(&loads, them),
        plugin_loads_sentence(&loads, them),
        plugin_maybe_sentence(&loads, them),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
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
        .flat_map(|plan| {
            let mut rows = plan
                .present()
                .map(|artifact| folder_row(artifact, projects, home))
                .chain(plan.links.iter().map(|link| link_row(link, projects, home)))
                .collect::<Vec<_>>();
            rows.sort_by(|left, right| left.full_path.cmp(&right.full_path));
            rows
        })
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
                reason.push_str(", goes to the Trash");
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

pub(crate) fn show_locations(count: usize) -> String {
    format!("Show {count} locations")
}

#[cfg(test)]
#[path = "delete_sheet_presenters_tests.rs"]
mod tests;
