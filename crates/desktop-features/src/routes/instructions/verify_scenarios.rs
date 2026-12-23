//! Lean smoke scenarios for the Instructions page (docs/agent-verification.md). The fixture has
//! no harness, so its page is empty; an empty Library delivering to Claude Code offers new
//! instructions for it.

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
        // Setup confirmed with no harness on: instructions need one, so the page offers to choose.
        Scenario::new(ScenarioRoute::Instructions, "library-only", Seed::LibraryOnly)?
            .expect(Expectation::Present(Query::heading("No AI harness chosen")))
            .expect(Expectation::Present(Query::button("Choose harnesses"))),
        Scenario::new(ScenarioRoute::Instructions, "choose-harnesses", Seed::LibraryOnly)?
            .act(Act::Click(Query::id("instructions-choose-harnesses")))
            .expect(Expectation::Present(Query::heading("Harnesses"))),
        // The Library's own instructions are Codex's AGENTS.md, so they are listed as that and Codex
        // is offered no New.
        crate::routes::resources::verify_scenarios::after_a_refresh(ScenarioRoute::Instructions, "two-harnesses")?
        .expect(Expectation::Present(Query::heading("AGENTS.md")))
        .expect(Expectation::Absent(Query::button("New for Codex"))),
        // New instructions for Claude Code open the inline editor: Cancel and Save in the
        // header, and the file's length and idle cost in the summary above the text.
        Scenario::new(
            ScenarioRoute::Instructions,
            "new",
            Seed::DeliveringEmptyLibrary,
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
            Seed::ClaudeCodeChosen,
        )?
        .act(Act::Click(Query::button("Edit")))
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Instructions"),
            text: "# Working here\n\nExplain changes plainly.\n\n- Run the tests first.\n- Keep diffs small.".to_owned(),
        })
        .act(Act::Click(Query::button("Save")))
        .act(Act::WaitMs(4_000))
        .expect(Expectation::Present(Query::id("instruction-content")))
        .expect(Expectation::Present(Query::button("Edit")))
        .expect(Expectation::Absent(
            Query::role(RoleName::Textbox).named("Instructions"),
        )),
    ])
}
