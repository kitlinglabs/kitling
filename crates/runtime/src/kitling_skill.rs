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

/// The skill as this release ships it: the whole `SKILL.md`.
pub const SKILL_MD: &str = include_str!("../kitling-skill/SKILL.md");

/// The skill's name, as its frontmatter gives it.
pub const NAME: &str = "kitling";

/// The frontmatter key, under `metadata`, that marks Kitling's own copy.
pub const MARKER_KEY: &str = "kitling-skill";

/// Earlier bundled texts, oldest first. A marked copy whose text is one of these was never
/// edited, so it is replaced by [`SKILL_MD`]. Add the old text here whenever `SKILL.md` changes.
pub const PREVIOUS: &[&str] = &[];

/// Why the skill can't be added while another skill has its name.
pub const NAME_TAKEN: &str =
    "You already have a skill named kitling. Rename it, then turn this on again.";

/// What the Library holds under the Kitling skill's name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KitlingSkillState {
    /// No skill has the name, so the Kitling skill is off.
    Off,
    /// Kitling's copy, with this release's text.
    Current,
    /// Kitling's copy, unedited, with an earlier release's text.
    Outdated,
    /// Kitling's copy, changed since Kitling wrote it.
    Edited,
    /// The person's own skill has the name.
    NameTaken,
}

impl KitlingSkillState {
    /// Whether the Library holds Kitling's copy: the setting shows as on.
    #[must_use]
    pub const fn is_on(self) -> bool {
        matches!(self, Self::Current | Self::Outdated | Self::Edited)
    }
}

/// Classifies the text of the skill named [`NAME`], or `None` when there is none.
#[must_use]
pub fn classify(content: Option<&str>) -> KitlingSkillState {
    classify_against(content, SKILL_MD, PREVIOUS)
}

/// [`classify`] against `current` and `previous` bundled texts.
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

/// The frontmatter's `metadata.kitling-skill` value, if the text has one.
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

/// The skill's one-line `description` from its frontmatter.
fn description(content: &str) -> String {
    frontmatter(content)
        .into_iter()
        .flatten()
        .find_map(|line| line.strip_prefix("description:"))
        .map(|value| value.trim().to_owned())
        .unwrap_or_default()
}

/// The lines between the opening `---` and the closing one.
fn frontmatter(content: &str) -> Option<impl Iterator<Item = &str>> {
    let rest = content.strip_prefix("---\n")?;
    let end = rest.find("\n---")?;
    Some(rest[..end].lines())
}

/// The Kitling skill in one Library, as [`read`] found it.
#[derive(Clone, Debug)]
pub struct KitlingSkillStatus {
    pub state: KitlingSkillState,
    /// The skill named [`NAME`], when exactly one has the name.
    detail: Option<Box<ResourceDetail>>,
}

impl KitlingSkillStatus {
    /// The create that turns the skill on; `None` when the Library already holds Kitling's copy.
    ///
    /// # Errors
    ///
    /// [`NAME_TAKEN`] when the person's own skill has the name.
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

    /// The update that replaces an unedited copy of an earlier release's text with this
    /// release's; `None` for any other state.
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

/// Reads what `runtime`'s Library holds under the skill's name, as `app`. Blocks on the Library,
/// so call it off the UI thread.
///
/// # Errors
///
/// The Library could not be read.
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
///
/// # Errors
///
/// The deletion could not be planned.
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

/// Runs one read as `app`.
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
