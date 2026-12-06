//! The Kitling skill: a skill Kitling ships that tells agents when and how to use Kitling.
//!
//! It teaches Kitling's MCP server and `kitling` command. The person turns it on in Settings › Agents; it is then an
//! ordinary skill in their Library. This module reads it and plans the create, update or delete;
//! the caller submits that mutation as `app` through the write FIFO, so it is journaled,
//! delivered and versioned like any other.
//!
//! Kitling recognises its own copy by a marker in the skill's frontmatter
//! (`metadata.kitling-skill`), never by name alone: a skill named `kitling` without the marker is
//! the person's own and is never changed or deleted here. A marked copy whose text is an older
//! bundled text ([`PREVIOUS`]) is brought up to date when the Library opens; a copy the person
//! edited is left alone.

use domain::inputs::{CreateResourceInput, UpdateResourceInput};
use domain::resource::{InvocationPolicy, ResourceKind};
use engine::commands::{CommandResult, LibraryCommand};
use engine::ids::Generation;
use engine::mutations::LibraryMutation;
use engine::operation::Actor;
use engine::queries::ResourceSelector;
use engine::read_models::{ResourceDetail, ResourceResolution};

use crate::library::LibraryRuntime;

pub const SKILL_MD: &str = include_str!("../kitling-skill/SKILL.md");

pub const NAME: &str = "kitling";

pub const MARKER_KEY: &str = "kitling-skill";

/// Earlier bundled texts, oldest first. A marked copy whose text is one of these was never
/// edited, so it is replaced by [`SKILL_MD`]. Add the old text here whenever `SKILL.md` changes.
pub const PREVIOUS: &[&str] = &[];

/// Why the skill can't be added while another skill has its name.
pub const NAME_TAKEN: &str =
    "You already have a skill named kitling. Rename it, then turn this on again.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KitlingSkillState {
    Off,
    Current,
    Outdated,
    Edited,
    NameTaken,
}

impl KitlingSkillState {
    #[must_use]
    pub const fn is_on(self) -> bool {
        matches!(self, Self::Current | Self::Outdated | Self::Edited)
    }
}

#[must_use]
pub fn classify(content: Option<&str>) -> KitlingSkillState {
    classify_against(content, SKILL_MD, PREVIOUS)
}

fn classify_against(content: Option<&str>, current: &str, previous: &[&str]) -> KitlingSkillState {
    let Some(content) = content else {
        return KitlingSkillState::Off;
    };
    if marker(content).is_none() {
        KitlingSkillState::NameTaken
    } else if content == current {
        KitlingSkillState::Current
    } else if previous.contains(&content) {
        KitlingSkillState::Outdated
    } else {
        KitlingSkillState::Edited
    }
}

#[must_use]
pub fn marker(content: &str) -> Option<&str> {
    let mut in_metadata = false;
    for line in frontmatter(content)? {
        if line.trim_end() == "metadata:" {
            in_metadata = true;
        } else if !line.starts_with([' ', '\t']) {
            in_metadata = false;
        } else if in_metadata
            && let Some((key, value)) = line.trim().split_once(':')
            && key.trim() == MARKER_KEY
        {
            let value = value.trim().trim_matches(['"', '\'']);
            return (!value.is_empty()).then_some(value);
        }
    }
    None
}

fn description(content: &str) -> String {
    frontmatter(content)
        .into_iter()
        .flatten()
        .find_map(|line| line.strip_prefix("description:"))
        .map_or_default(|value| value.trim().to_owned())
}

fn frontmatter(content: &str) -> Option<impl Iterator<Item = &str>> {
    let rest = content.strip_prefix("---\n")?;
    let end = rest.find("\n---")?;
    Some(rest[..end].lines())
}

#[derive(Clone, Debug)]
pub struct KitlingSkillStatus {
    pub state: KitlingSkillState,
    detail: Option<Box<ResourceDetail>>,
}

impl KitlingSkillStatus {
    pub fn enable(&self) -> Result<Option<LibraryMutation>, String> {
        match self.state {
            KitlingSkillState::NameTaken => Err(NAME_TAKEN.to_owned()),
            KitlingSkillState::Off => Ok(Some(LibraryMutation::CreateResource {
                input: CreateResourceInput {
                    name: NAME.to_owned(),
                    description: description(SKILL_MD),
                    kind: ResourceKind::Skill,
                    content: SKILL_MD.to_owned(),
                    tags: Vec::new(),
                    invocation_policy: InvocationPolicy::default(),
                },
                project_id: None,
                idempotency_key: None,
            })),
            KitlingSkillState::Current
            | KitlingSkillState::Outdated
            | KitlingSkillState::Edited => Ok(None),
        }
    }

    #[must_use]
    pub fn bring_up_to_date(&self) -> Option<LibraryMutation> {
        let detail = self.detail.as_ref()?;
        if self.state != KitlingSkillState::Outdated {
            return None;
        }
        let resource = &detail.resource;
        Some(LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                id: resource.id.clone(),
                name: resource.name.clone(),
                description: description(SKILL_MD),
                content: SKILL_MD.to_owned(),
                tags: resource.tags.clone(),
                invocation_policy: resource.invocation_policy,
            },
            precondition: detail.precondition(),
        })
    }
}

pub fn read(runtime: &LibraryRuntime) -> Result<KitlingSkillStatus, String> {
    let resolution = run(runtime, |generation| LibraryCommand::ResolveResource {
        generation,
        selector: ResourceSelector {
            kind: ResourceKind::Skill,
            value: NAME.to_owned(),
        },
    })?;
    let CommandResult::ResourceResolution { resolution, .. } = resolution else {
        return Err("the Library answered a lookup with another result".to_owned());
    };
    let resource_id = match resolution {
        ResourceResolution::Resolved(resolved) => resolved.resource_id,
        ResourceResolution::NotFound => {
            return Ok(KitlingSkillStatus {
                state: KitlingSkillState::Off,
                detail: None,
            });
        }
        // Several skills answer to the name, so one at least is the person's: leave them alone.
        ResourceResolution::Ambiguous(_) => {
            return Ok(KitlingSkillStatus {
                state: KitlingSkillState::NameTaken,
                detail: None,
            });
        }
    };
    let read = run(runtime, |generation| LibraryCommand::ReadResource {
        generation,
        resource_id,
    })?;
    let CommandResult::Resource { detail, .. } = read else {
        return Err("the Library answered a skill read with another result".to_owned());
    };
    Ok(KitlingSkillStatus {
        state: classify(Some(&detail.resource.entrypoint_content)),
        detail: Some(detail),
    })
}

/// The delete that turns the skill off.
///
/// Kitling's copy, edited or not, leaves the Library and every harness. `None` when the Library holds no copy of Kitling's; a skill without the marker
/// is never planned for deletion. Blocks on the Library, so call it off the UI thread.
pub fn plan_disable(
    runtime: &LibraryRuntime,
    status: &KitlingSkillStatus,
) -> Result<Option<LibraryMutation>, String> {
    let Some(detail) = status.detail.as_ref().filter(|_| status.state.is_on()) else {
        return Ok(None);
    };
    let planned = run(runtime, |generation| {
        LibraryCommand::PrepareResourceDeletion {
            generation,
            resource_id: detail.resource.id.clone(),
            precondition: detail.precondition(),
        }
    })?;
    let CommandResult::ResourceDeletionPlan { plan, .. } = planned else {
        return Err("the Library answered a deletion plan with another result".to_owned());
    };
    Ok(Some(LibraryMutation::DeleteResource {
        plan: Box::new(plan),
    }))
}

fn run(
    runtime: &LibraryRuntime,
    command: impl FnOnce(Generation) -> LibraryCommand,
) -> Result<CommandResult, String> {
    let generation = runtime
        .coordinator()
        .current_generation()
        .map_err(|error| error.to_string())?;
    match runtime
        .execute_direct(command(generation), Actor::app())
        .map_err(|failure| failure.detail)?
    {
        CommandResult::Stale => Err("Your Library changed meanwhile. Try again.".to_owned()),
        CommandResult::Cancelled => Err("The read was cancelled.".to_owned()),
        result => Ok(result),
    }
}

#[cfg(test)]
#[path = "kitling_skill_tests.rs"]
mod tests;
