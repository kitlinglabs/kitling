//! The detail's Run with row: what a person types to run a Resource in each harness it reaches.
//!
//! One line for each thing to type, exactly as it is typed: `/deploy` for Claude Code and Cursor,
//! `$deploy` for Codex, `/cloudflare:agents-sdk` from a plugin Claude Code loads itself. Claude
//! Code's line comes first. An Agent's row is "Agent name", the same everywhere.

use domain::harness::HarnessId;
use domain::installation::{HarnessTarget, InstallationStatus};
use domain::resource::{ResourceKind, Scope, SourceStatus};
use engine::read_models::ResourceDetail;
use gpui::SharedString;

pub(crate) const RUN_WITH: &str = "Run with";
pub(crate) const AGENT_NAME: &str = "Agent name";
pub(crate) const NOT_DELIVERED: &str = "Not delivered to any harness";
pub(crate) const AGENT_HINT: &str = "Mention it by name or let the model hand work to it.";

/// The Run with row of a Skill, Agent or Command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RunWith {
    /// [`RUN_WITH`], or [`AGENT_NAME`] for an Agent.
    pub(crate) label: &'static str,
    /// Claude Code's line first, then the other harnesses'. Empty: no harness gets it, and the
    /// row says [`NOT_DELIVERED`].
    pub(crate) lines: Vec<RunWithLine>,
    /// Under the lines: which harnesses load a Skill only by themselves, or [`AGENT_HINT`].
    pub(crate) hint: Option<SharedString>,
}

/// One thing to type, its copy button's name, and who takes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RunWithLine {
    /// What Copy copies, whole: `/deploy`, `$deploy`, `/skill:deploy`.
    pub(crate) text: SharedString,
    /// "Claude Code and Cursor", "Claude Code, from plugin cloudflare", with ", in <project>"
    /// for a Project's copy.
    pub(crate) who: SharedString,
    /// The copy button's accessible name: "Copy the command for Codex".
    pub(crate) copy_label: SharedString,
}

/// One harness that has the Resource, and the name it has it under.
struct Reach<'a> {
    harness: HarnessId,
    name: String,
    /// The Project whose copy this is; `None` at user scope.
    project: Option<&'a str>,
    /// The marketplace plugin the harness loads it from itself.
    plugin: Option<&'a str>,
}

impl Reach<'_> {
    /// What a person types to run it there; `None` when only the harness's model starts it.
    fn typed(&self, kind: ResourceKind) -> Option<String> {
        let name = match self.plugin {
            Some(plugin) if runtime::harness_catalog::namespaces_by_plugin(self.harness) => {
                format!("{plugin}:{}", self.name)
            }
            _ => self.name.clone(),
        };
        match kind {
            ResourceKind::Agent => Some(name),
            ResourceKind::Command => Some(format!("/{name}")),
            ResourceKind::Skill => runtime::harness_catalog::skill_command(self.harness, &name),
            ResourceKind::Instruction => None,
        }
    }
}

/// The Run with row for `detail`; `None` for an Instruction, which nothing runs by name.
pub(crate) fn run_with(detail: &ResourceDetail) -> Option<RunWith> {
    let kind = detail.resource.kind;
    if kind == ResourceKind::Instruction {
        return None;
    }
    let mut reaches = reaches(detail);
    reaches.sort_by_key(|reach| {
        (
            !runtime::harness_catalog::namespaces_by_plugin(reach.harness),
            runtime::harness_catalog::display_name(reach.harness),
        )
    });
    let mut groups: Vec<Group<'_>> = Vec::new();
    let mut automatic: Vec<&str> = Vec::new();
    for reach in &reaches {
        let harness = runtime::harness_catalog::display_name(reach.harness);
        let Some(text) = reach.typed(kind) else {
            if !automatic.contains(&harness) {
                automatic.push(harness);
            }
            continue;
        };
        match groups.iter_mut().find(|group| {
            group.text == text && group.project == reach.project && group.plugin == reach.plugin
        }) {
            Some(group) => group.harnesses.push(harness),
            None => groups.push(Group {
                text,
                project: reach.project,
                plugin: reach.plugin,
                harnesses: vec![harness],
            }),
        }
    }
    // Nobody types it anywhere: its name is still what those harnesses show it under.
    if groups.is_empty()
        && let Some(reach) = reaches.first()
    {
        groups.push(Group {
            text: reach.name.clone(),
            project: reach.project,
            plugin: None,
            harnesses: automatic.clone(),
        });
    }
    let hint = match kind {
        ResourceKind::Agent if !groups.is_empty() => Some(AGENT_HINT.into()),
        ResourceKind::Skill if !automatic.is_empty() => Some(automatic_hint(&automatic).into()),
        _ => None,
    };
    Some(RunWith {
        label: if kind == ResourceKind::Agent {
            AGENT_NAME
        } else {
            RUN_WITH
        },
        lines: groups.iter().map(|group| group.line(kind)).collect(),
        hint,
    })
}

/// Every harness that has the Resource, once per harness and place: a plugin it loads itself
/// first, then Kitling's copy, then the person's own copy.
fn reaches<'a>(detail: &'a ResourceDetail) -> Vec<Reach<'a>> {
    let resource = &detail.resource;
    let slug = resource.slug.as_str();
    let target_of = |id: &str| {
        detail
            .targets
            .iter()
            .find(|target| target.id.as_str() == id)
    };
    let mut reaches: Vec<Reach<'a>> = Vec::new();
    let mut push = |reach: Reach<'a>| {
        if !reaches
            .iter()
            .any(|seen| seen.harness == reach.harness && seen.project == reach.project)
        {
            reaches.push(reach);
        }
    };
    for provided in &detail.plugin_provided {
        if let Some(target) = target_of(provided.target_id.as_str()) {
            push(Reach {
                harness: target.harness,
                name: slug.to_owned(),
                project: project_name(
                    detail,
                    target.scope,
                    target.project_id.as_deref(),
                    &target.label,
                ),
                plugin: Some(provided.plugin.as_str()),
            });
        }
    }
    let delivered = delivered_targets(detail);
    for target in &delivered {
        push(Reach {
            harness: target.harness,
            name: runtime::harness_catalog::delivered_name(resource, target),
            project: project_name(
                detail,
                target.scope,
                target.project_id.as_deref(),
                &target.label,
            ),
            plugin: None,
        });
    }
    for reach in reader_reaches(detail, delivered) {
        push(reach);
    }
    for source in resource
        .sources
        .iter()
        .filter(|source| source.status != SourceStatus::Missing)
    {
        push(Reach {
            harness: source.harness,
            name: source_name(&source.real_path).unwrap_or(slug).to_owned(),
            project: project_name(
                detail,
                source.scope,
                source.project_id.as_deref(),
                "a Project",
            ),
            plugin: None,
        });
    }
    reaches
}

/// The Targets that hold Kitling's copy: a present receipt or a link.
fn delivered_targets(detail: &ResourceDetail) -> Vec<&HarnessTarget> {
    detail
        .installation_receipts
        .iter()
        .filter(|receipt| {
            !matches!(
                receipt.status,
                InstallationStatus::Missing | InstallationStatus::NotInstalled
            )
        })
        .map(|receipt| receipt.target_id.as_str())
        .chain(detail.linked_target_ids.iter().map(String::as_str))
        .filter_map(|id| {
            detail
                .targets
                .iter()
                .find(|target| target.id.as_str() == id)
        })
        .collect()
}

/// The harnesses that load Kitling's copy from another harness's Skills folder.
pub(crate) fn reader_harnesses(detail: &ResourceDetail) -> impl Iterator<Item = HarnessId> {
    reader_reaches(detail, delivered_targets(detail))
        .into_iter()
        .map(|reach| reach.harness)
}

/// The harnesses that read another's Skills folder (Pi, `~/.agents/skills`) and step aside
/// while Kitling's copy is there: each runs that copy, by that copy's name.
fn reader_reaches<'a>(
    detail: &'a ResourceDetail,
    delivered: Vec<&'a HarnessTarget>,
) -> Vec<Reach<'a>> {
    if detail.resource.kind != ResourceKind::Skill {
        return Vec::new();
    }
    let active = detail
        .targets
        .iter()
        .filter(|target| target.available)
        .map(|target| target.harness)
        .collect::<Vec<_>>();
    let mut reaches = Vec::new();
    for target in delivered {
        let readers = runtime::harness_catalog::skill_folder_readers(target.harness, target.scope);
        reaches.extend(
            detail
                .targets
                .iter()
                .filter(|reader| {
                    reader.available
                        && reader.scope == target.scope
                        && reader.project_id == target.project_id
                        && readers.contains(&reader.harness)
                        && engine::target_application::served_through_a_reader(
                            detail,
                            reader,
                            &active,
                            runtime::harness_catalog::skill_folder_readers,
                        )
                })
                .map(|reader| Reach {
                    harness: reader.harness,
                    name: runtime::harness_catalog::delivered_name(&detail.resource, target),
                    project: project_name(
                        detail,
                        reader.scope,
                        reader.project_id.as_deref(),
                        &reader.label,
                    ),
                    plugin: None,
                }),
        );
    }
    reaches
}

/// The Project's name for a copy at `scope` (its Target's label when the Project is not
/// listed); `None` at user scope.
fn project_name<'a>(
    detail: &'a ResourceDetail,
    scope: Scope,
    project_id: Option<&str>,
    fallback: &'a str,
) -> Option<&'a str> {
    (scope == Scope::Project).then(|| {
        detail
            .projects
            .iter()
            .find(|project| Some(project.id.as_str()) == project_id)
            .map_or(fallback, |project| project.name.as_str())
    })
}

/// The name a harness knows the person's own copy by: its skill folder's, or its file's.
fn source_name(path: &str) -> Option<&str> {
    let path = std::path::Path::new(path);
    let named = if path.file_name().is_some_and(|name| name == "SKILL.md") {
        path.parent()?.file_name()
    } else {
        path.file_stem()
    };
    named.and_then(|name| name.to_str())
}

/// The harnesses that run the Resource by typing one thing, in one place.
struct Group<'a> {
    text: String,
    project: Option<&'a str>,
    plugin: Option<&'a str>,
    harnesses: Vec<&'static str>,
}

impl Group<'_> {
    fn line(&self, kind: ResourceKind) -> RunWithLine {
        let harnesses = super::resource_presenters::some_harnesses(&self.harnesses);
        let what = if kind == ResourceKind::Agent {
            "agent name"
        } else {
            "command"
        };
        let copy_label = format!("Copy the {what} for {harnesses}");
        let mut who = harnesses;
        if let Some(plugin) = self.plugin {
            who.push_str(", from plugin ");
            who.push_str(plugin);
        }
        if let Some(project) = self.project {
            who.push_str(", in ");
            who.push_str(project);
        }
        RunWithLine {
            text: self.text.clone().into(),
            who: who.into(),
            copy_label: copy_label.into(),
        }
    }
}

/// "Amp loads it automatically."
fn automatic_hint(harnesses: &[&str]) -> String {
    format!(
        "{} {} it automatically.",
        super::resource_presenters::harness_list(harnesses),
        if harnesses.len() == 1 {
            "loads"
        } else {
            "load"
        }
    )
}

/// The name a list row shows, muted, after its title: what harnesses load it by. `loaded` is
/// where each harness loads it from, as the Library list has it (Kitling's copies and the
/// person's own folders). When only a folder of the person's own under another name serves them,
/// that folder's name. `plugin` is `None` on a Project's page, where every item is delivered by
/// its slug. `None` for an Instruction.
pub(crate) fn row_delivered_name(
    kind: ResourceKind,
    slug: &str,
    plugin: Option<&str>,
    loaded: &[(HarnessId, String)],
) -> Option<String> {
    if kind == ResourceKind::Instruction || slug.is_empty() {
        return None;
    }
    let delivered =
        engine::plugin_name::member_name(plugin, slug).unwrap_or_else(|| slug.to_owned());
    let names = loaded
        .iter()
        .filter_map(|(_, path)| source_name(path))
        .collect::<Vec<_>>();
    let name = match names.first() {
        Some(theirs) if !names.contains(&delivered.as_str()) => (*theirs).to_owned(),
        _ => delivered,
    };
    Some(if kind == ResourceKind::Command {
        format!("/{name}")
    } else {
        name
    })
}

/// What a list row's Copy invocation copies: Claude Code's command, from the plugin it loads
/// itself when `claude_has_plugin`.
pub(crate) fn row_claude_command(
    kind: ResourceKind,
    slug: &str,
    plugin: Option<&str>,
    claude_has_plugin: bool,
) -> Option<String> {
    if slug.is_empty() {
        return None;
    }
    let name = match plugin {
        Some(plugin) if claude_has_plugin => format!("{plugin}:{slug}"),
        _ => engine::plugin_name::member_name(plugin, slug).unwrap_or_else(|| slug.to_owned()),
    };
    match kind {
        ResourceKind::Skill | ResourceKind::Command => Some(format!("/{name}")),
        ResourceKind::Agent => Some(name),
        ResourceKind::Instruction => None,
    }
}

#[cfg(test)]
mod tests;
