//! Lean smoke scenarios for the Prompts and Contexts routes (docs/agent-verification.md).

use crate::routes::paged_query_collection::TRY_AGAIN;
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // Empty Prompts route offers creation in its empty state; the sidebar keeps New.
        Scenario::new(ScenarioRoute::Prompts, "empty", Seed::fixture())?
            .expect(Expectation::Count {
                query: Query::button("New prompt"),
                count: 1,
            })
            .expect(Expectation::Present(Query::heading("Prompts"))),
        // Saved prompt via ⌘S shows detail actions.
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
            .expect(Expectation::Absent(Query::button("Save"))),
        // Prompts load failure shows alert + retry, never the empty state.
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
        // Empty Contexts route offers creating, importing, and copying the agent prompt.
        Scenario::new(ScenarioRoute::Contexts, "empty", Seed::fixture())?
            .expect(Expectation::Present(Query::heading("Contexts")))
            .expect(Expectation::Count {
                query: Query::button("New context"),
                count: 1,
            })
            .expect(Expectation::Present(Query::button("Import folder")))
            .expect(Expectation::Present(Query::button("Copy the request"))),
        // Saved context opens its detail pane with notes, project, and copy command actions.
        Scenario::new(ScenarioRoute::Contexts, "saved", Seed::fixture())?
            .act(Act::Click(create_first_context()))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Name (required)"),
                text: "Release prep".to_owned(),
            })
            .act(Act::Click(Query::button("Save")))
            .expect(Expectation::Present(Query::button("Note")))
            .expect(Expectation::Present(Query::button("Choose project")))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).with_id("copy-context-command"),
            )),
        // Contexts load failure shows alert + retry, never the empty state.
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
