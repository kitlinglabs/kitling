//! Lean smoke scenarios for the Instructions page (docs/agent-verification.md). The fixture has
//! no harness, so its page is empty; with Claude Code installed it offers new instructions.

use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // No harness reads instructions yet, and none is on to write one for.
        Scenario::new(ScenarioRoute::Instructions, "empty", Seed::fixture())?
            .expect(Expectation::Present(Query::heading("Instructions")))
            .expect(Expectation::Present(Query::id("instructions-empty")))
            .expect(Expectation::Absent(Query::button("Save changes"))),
        // New instructions for Claude Code open the inline editor: Cancel and Save in the
        // header, and the file's length and idle cost in the summary above the text.
        Scenario::new(
            ScenarioRoute::Instructions,
            "new",
            Seed::ClaudeCodeInstalled,
        )?
        .act(Act::Click(Query::button("New for Claude Code")))
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Instructions"),
            text: "Explain changes plainly.".to_owned(),
        })
        .expect(Expectation::Present(Query::id("instruction-length")))
        .expect(Expectation::Present(Query::button("Cancel")))
        .expect(Expectation::Present(Query::button("Save"))),
        // Saved, the file opens to read, drawn like a Resource's content, with Edit.
        Scenario::new(
            ScenarioRoute::Instructions,
            "saved",
            Seed::ClaudeCodeInstalled,
        )?
        .act(Act::Click(Query::button("New for Claude Code")))
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Instructions"),
            text: "# Working here\n\nExplain changes plainly.\n\n- Run the tests first.\n- Keep diffs small.".to_owned(),
        })
        .act(Act::Click(Query::button("Save")))
        .act(Act::WaitMs(1_500))
        .expect(Expectation::Present(Query::id("instruction-content")))
        .expect(Expectation::Present(Query::button("Edit")))
        .expect(Expectation::Absent(
            Query::role(RoleName::Textbox).named("Instructions"),
        )),
    ])
}
