//! Lean smoke scenarios for the Prompts and Contexts routes (docs/agent-verification.md).

use crate::features::harness_uses::USE_IN;
use crate::routes::paged_query_collection::TRY_AGAIN;
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

/// A saved prompt, open.
fn prompt(state: &str, seed: Seed) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Prompts, state, seed)?
        .act(Act::Click(create_first_prompt()))
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Prompt name"),
            text: "Daily standup".to_owned(),
        })
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Prompt instructions"),
            text: "Summarize what I did yesterday.".to_owned(),
        })
        .act(Act::keys("cmd-s"))
        .act(Act::WaitMs(1_000)))
}

/// A saved context, open.
fn context(state: &str, seed: Seed) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Contexts, state, seed)?
        .act(Act::Click(create_first_context()))
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Name (required)"),
            text: "Release prep".to_owned(),
        })
        .act(Act::Click(Query::button("Save")))
        .act(Act::WaitMs(1_000)))
}

/// Use in… lists each harness that is on, with what picking it copies.
fn in_harnesses(saved: Scenario) -> Scenario {
    let item = |name| Query::role(RoleName::Menuitem).named(name);
    saved
        .act(Act::Click(Query::button(USE_IN)))
        .expect(Expectation::Present(item("Claude Code, Copy command")))
        .expect(Expectation::Present(item("Codex, Copy request")))
}

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        Scenario::new(ScenarioRoute::Prompts, "empty", Seed::fixture())?
            .expect(Expectation::Count {
                query: Query::button("New prompt"),
                count: 1,
            })
            .expect(Expectation::Present(Query::heading("Prompts"))),
        Scenario::new(ScenarioRoute::Prompts, "saved", Seed::fixture())?
            .act(Act::Click(create_first_prompt()))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Prompt name"),
                text: "Daily standup".to_owned(),
            })
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Prompt instructions"),
                text: "Summarize what I did yesterday.".to_owned(),
            })
            .act(Act::keys("cmd-s"))
            .expect(Expectation::Present(Query::button("More actions")))
            .expect(Expectation::Absent(Query::id("use-in-harness")))
            .expect(Expectation::Absent(Query::button("Save"))),
        in_harnesses(prompt("in-harnesses", Seed::OtherVersionInCodex)?),
        prompt("not-connected", Seed::ClaudeCodeChosen)?
            .expect(Expectation::Present(Query::button("Set up Claude Code"))),
        Scenario::new(ScenarioRoute::Prompts, "load-failed", Seed::fixture())?
            .fault(ReadFault::content(
                ContentRead::PromptPage,
                FaultAnswer::Fail,
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Alert)).with_id("prompts-load-error"),
            ))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Absent(Query::id("prompts-empty-state"))),
        Scenario::new(ScenarioRoute::Contexts, "empty", Seed::fixture())?
            .expect(Expectation::Present(Query::heading("Contexts")))
            .expect(Expectation::Count {
                query: Query::button("New context"),
                count: 1,
            })
            .expect(Expectation::Present(Query::button("Import folder")))
            .expect(Expectation::Present(Query::button("Copy the request"))),
        Scenario::new(ScenarioRoute::Contexts, "saved", Seed::fixture())?
            .act(Act::Click(create_first_context()))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Name (required)"),
                text: "Release prep".to_owned(),
            })
            .act(Act::Click(Query::button("Save")))
            .expect(Expectation::Present(Query::button("Note")))
            .expect(Expectation::Present(Query::button("Choose project")))
            // No harness is on, so there is none to use it in.
            .expect(Expectation::Absent(Query::id("use-in-harness"))),
        in_harnesses(context("in-harnesses", Seed::OtherVersionInCodex)?),
        context("not-connected", Seed::ClaudeCodeChosen)?
            .expect(Expectation::Present(Query::button("Set up Claude Code"))),
        Scenario::new(ScenarioRoute::Contexts, "load-failed", Seed::fixture())?
            .fault(ReadFault::content(
                ContentRead::ContextCollections,
                FaultAnswer::Fail,
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Alert)).with_id("contexts-load-error"),
            ))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Absent(Query::id("contexts-empty-state"))),
    ])
}

fn create_first_prompt() -> Query {
    Query::role(RoleName::Button).with_id("create-first-prompt")
}

fn create_first_context() -> Query {
    Query::role(RoleName::Button).with_id("create-first-context")
}
