//! The detail's Run with row: what a person types to run a Resource in each harness it reaches.
//!
//! Claude Code's line comes first (`/kitling:review`, or `/cloudflare:agents-sdk` from the
//! plugin Claude Code loads itself), then one line for every other harness under the name
//! Kitling delivers there (`kitling-review`), with a hint saying how each of those harnesses
//! runs it. An Agent's row is "Agent name"; a Command is `/name` everywhere.

use domain::harness::HarnessId;
use domain::installation::{HarnessTarget, InstallationStatus};
use domain::resource::{ResourceKind, Scope, SourceStatus};
use engine::read_models::ResourceDetail;
use gpui::SharedString;

pub(crate) const RUN_WITH: &str = "Run with";
pub(crate) const AGENT_NAME: &str = "Agent name";
pub(crate) const NOT_DELIVERED: &str = "Not delivered to any harness";
pub(crate) const AGENT_HINT: &str = "Mention it by name or let the model hand work to it.";
const OTHER_HARNESSES: &str = "Other harnesses";

/// The Run with row of a Skill, Agent or Command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RunWith {
    /// [`RUN_WITH`], or [`AGENT_NAME`] for an Agent.
    pub(crate) label: &'static str,
    /// Claude Code's line first, then the other harnesses'. Empty: no harness gets it, and the
    /// row says [`NOT_DELIVERED`].
    pub(crate) lines: Vec<RunWithLine>,
    /// Under the lines: how each other harness runs a Skill, or [`AGENT_HINT`].
    pub(crate) hint: Option<SharedString>,
}

/// One thing to type, its copy button's name, and who takes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RunWithLine {
    /// `/kitling:review`, `kitling-review`, `/kitling-deploy`.
    pub(crate) text: SharedString,
    /// "Claude Code", "Claude Code, from plugin cloudflare", "Other harnesses", "Codex and Pi",
    /// with ", in <project>" for a Project's copy.
    pub(crate) who: SharedString,
    /// The copy button's accessible name: "Copy the Claude Code command".
    pub(crate) copy_label: SharedString,
}

/// One harness that has the Resource, and the name it has it under.
struct Reach<'a> {
    harness: HarnessId,
    name: String,
    /// The Project whose copy this is; `None` at user scope.
    project: Option<&'a str>,
    /// Claude Code runs it from this plugin (a marketplace plugin it loads, or Kitling's own).
    plugin: Option<&'a str>,
    /// The plugin is the one Claude Code loads itself, not Kitling's.
    from_plugin: bool,
}

/// The Run with row for `detail`; `None` for an Instruction, which nothing runs by name.
pub(crate) fn run_with(detail: &ResourceDetail) -> Option<RunWith> {
    let kind = detail.resource.kind;
    if kind == ResourceKind::Instruction {
        return None;
    }
    let mut reaches = reaches(detail);
    reaches.sort_by_key(|reach| runtime::harness_catalog::display_name(reach.harness));
    let (claude, others): (Vec<_>, Vec<_>) = reaches
        .into_iter()
        .partition(|reach| runtime::harness_catalog::namespaces_by_plugin(reach.harness));
    let mut lines: Vec<RunWithLine> = claude
        .iter()
        .map(|reach| claude_line(kind, reach))
        .collect();
    let groups = groups(&others);
    let one_group = groups.len() == 1;
    lines.extend(
        groups
            .iter()
            .map(|group| other_line(kind, group, one_group)),
    );
    let hint = match kind {
        ResourceKind::Agent if !lines.is_empty() => Some(AGENT_HINT.into()),
        ResourceKind::Skill if !others.is_empty() => Some(skill_hint(&others).into()),
        _ => None,
    };
    Some(RunWith {
        label: if kind == ResourceKind::Agent {
            AGENT_NAME
        } else {
            RUN_WITH
        },
        lines,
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
                from_plugin: true,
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
            plugin: kitlings_plugin(target, resource.kind),
            from_plugin: false,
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
            from_plugin: false,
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
/// while Kitling's copy is there: each runs that copy, by that copy's name (a folder outside a
/// plugin first, whose name the harness sees).
fn reader_reaches<'a>(
    detail: &'a ResourceDetail,
    mut delivered: Vec<&'a HarnessTarget>,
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
    delivered.sort_by_key(|target| runtime::harness_catalog::namespaces_by_plugin(target.harness));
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
                    from_plugin: false,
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

/// Kitling's plugin at `target` when `kind` goes into it there (Claude Code at user scope),
/// named by the prefix.
fn kitlings_plugin(target: &HarnessTarget, kind: ResourceKind) -> Option<&str> {
    runtime::harness_catalog::installs_into_plugin(target.harness, target.scope, kind).then(|| {
        target
            .install_roots
            .name_prefix
            .as_deref()
            .unwrap_or(engine::plugin_name::DEFAULT_PREFIX)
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

fn claude_line(kind: ResourceKind, reach: &Reach<'_>) -> RunWithLine {
    let name = reach.plugin.map_or_else(
        || reach.name.clone(),
        |plugin| format!("{plugin}:{}", reach.name),
    );
    let text = if kind == ResourceKind::Agent {
        name
    } else {
        format!("/{name}")
    };
    let harness = runtime::harness_catalog::display_name(reach.harness);
    let mut who = harness.to_owned();
    if let (true, Some(plugin)) = (reach.from_plugin, reach.plugin) {
        who.push_str(", from plugin ");
        who.push_str(plugin);
    }
    if let Some(project) = reach.project {
        who.push_str(", in ");
        who.push_str(project);
    }
    let copy_label = if kind == ResourceKind::Agent {
        format!("Copy the {harness} agent name")
    } else {
        format!("Copy the {harness} command")
    };
    RunWithLine {
        text: text.into(),
        who: who.into(),
        copy_label: copy_label.into(),
    }
}

/// The other harnesses that have the Resource under one name in one place.
struct Group<'a> {
    name: &'a str,
    project: Option<&'a str>,
    harnesses: Vec<HarnessId>,
}

fn groups<'a>(others: &'a [Reach<'_>]) -> Vec<Group<'a>> {
    let mut groups: Vec<Group<'a>> = Vec::new();
    for reach in others {
        match groups
            .iter_mut()
            .find(|group| group.name == reach.name && group.project == reach.project)
        {
            Some(group) => group.harnesses.push(reach.harness),
            None => groups.push(Group {
                name: &reach.name,
                project: reach.project,
                harnesses: vec![reach.harness],
            }),
        }
    }
    groups
}

/// A Skill's one line says "Other harnesses" and the hint names them; an Agent's or Command's
/// line, or one of several, names its harnesses.
fn other_line(kind: ResourceKind, group: &Group<'_>, one_group: bool) -> RunWithLine {
    let harnesses = if kind == ResourceKind::Skill && one_group {
        OTHER_HARNESSES.to_owned()
    } else {
        let names: Vec<&str> = group
            .harnesses
            .iter()
            .map(|harness| runtime::harness_catalog::display_name(*harness))
            .collect();
        super::resource_presenters::some_harnesses(&names)
    };
    let copy_label = match kind {
        ResourceKind::Command => "Copy the command for",
        ResourceKind::Agent => "Copy the agent name for",
        ResourceKind::Skill | ResourceKind::Instruction => "Copy the name for",
    };
    let copy_label = if harnesses == OTHER_HARNESSES {
        format!("{copy_label} other harnesses")
    } else {
        format!("{copy_label} {harnesses}")
    };
    let who = match group.project {
        Some(project) => format!("{harnesses}, in {project}"),
        None => harnesses,
    };
    RunWithLine {
        text: if kind == ResourceKind::Command {
            format!("/{}", group.name).into()
        } else {
            group.name.to_owned().into()
        },
        who: who.into(),
        copy_label: copy_label.into(),
    }
}

/// "Type $kitling-review in Codex, /skill:kitling-review in Pi and omp. Amp loads it
/// automatically.": what each other harness takes, harnesses that type the same together.
fn skill_hint(others: &[Reach<'_>]) -> String {
    let mut typed: Vec<(String, Vec<&str>)> = Vec::new();
    let mut automatic: Vec<&str> = Vec::new();
    for reach in others {
        let harness = runtime::harness_catalog::display_name(reach.harness);
        match runtime::harness_catalog::skill_command(
            reach.harness,
            &reach.name,
            engine::plugin_name::DEFAULT_PREFIX,
        ) {
            Some(command) => match typed.iter_mut().find(|(seen, _)| *seen == command) {
                Some((_, harnesses)) => {
                    if !harnesses.contains(&harness) {
                        harnesses.push(harness);
                    }
                }
                None => typed.push((command, vec![harness])),
            },
            None if !automatic.contains(&harness) => automatic.push(harness),
            None => {}
        }
    }
    let mut hint = String::new();
    if !typed.is_empty() {
        let parts: Vec<String> = typed
            .iter()
            .map(|(command, harnesses)| {
                format!(
                    "{command} in {}",
                    super::resource_presenters::harness_list(harnesses)
                )
            })
            .collect();
        hint.push_str("Type ");
        hint.push_str(&parts.join(", "));
        hint.push('.');
    }
    if !automatic.is_empty() {
        if !hint.is_empty() {
            hint.push(' ');
        }
        hint.push_str(&super::resource_presenters::harness_list(&automatic));
        hint.push_str(if automatic.len() == 1 {
            " loads it automatically."
        } else {
            " load it automatically."
        });
    }
    hint
}

/// The name a list row shows, muted, after its title: what harnesses other than Claude Code
/// load it by. `loaded` is where each harness loads it from, as the Library list has it
/// (Kitling's copies and the person's own folders), named as Run with names them. While any of them holds Kitling's copy, or none loads
/// it yet, that is the name Kitling delivers it under, given Kitling's `prefix`; when only the
/// person's own folder serves them (one from before Kitling, or put back from the Trash), that
/// folder's name, as Run with shows it. `prefix` is `None` on a Project's page, where items
/// keep their name. `None` for an Instruction.
pub(crate) fn row_delivered_name(
    kind: ResourceKind,
    slug: &str,
    plugin: Option<&str>,
    prefix: Option<&str>,
    loaded: &[(HarnessId, String)],
) -> Option<String> {
    if kind == ResourceKind::Instruction || slug.is_empty() {
        return None;
    }
    let name = prefix.map_or_else(
        || slug.to_owned(),
        |prefix| {
            let kitlings = engine::plugin_name::member_name(plugin, slug)
                .unwrap_or_else(|| engine::plugin_name::named(prefix, slug));
            let others = loaded
                .iter()
                .filter(|(harness, _)| !runtime::harness_catalog::namespaces_by_plugin(*harness))
                .filter_map(|(_, path)| source_name(path))
                .collect::<Vec<_>>();
            match others.first() {
                Some(theirs) if !others.contains(&kitlings.as_str()) => (*theirs).to_owned(),
                _ => kitlings,
            }
        },
    );
    Some(if kind == ResourceKind::Command {
        format!("/{name}")
    } else {
        name
    })
}

/// What a list row's Copy invocation copies: Claude Code's command, from the plugin it loads
/// itself when `claude_has_plugin`, else from Kitling's plugin `kitling`.
pub(crate) fn row_claude_command(
    kind: ResourceKind,
    slug: &str,
    plugin: Option<&str>,
    claude_has_plugin: bool,
    kitling: &str,
) -> Option<String> {
    if slug.is_empty() {
        return None;
    }
    let name = match plugin {
        Some(plugin) if claude_has_plugin => format!("{plugin}:{slug}"),
        _ => format!(
            "{kitling}:{}",
            engine::plugin_name::member_name(plugin, slug).unwrap_or_else(|| slug.to_owned())
        ),
    };
    match kind {
        ResourceKind::Skill | ResourceKind::Command => Some(format!("/{name}")),
        ResourceKind::Agent => Some(name),
        ResourceKind::Instruction => None,
    }
}

#[cfg(test)]
mod tests;
