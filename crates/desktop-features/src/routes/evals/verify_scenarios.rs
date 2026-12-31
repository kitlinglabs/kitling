//! Lean smoke scenarios for the Evals route (docs/agent-verification.md). The fixture Library
//! records runs for Code Review, Commit Message, SQL Review, and API Design.

use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // Overview shows filter tabs and the unified list of skills with evals.
        Scenario::new(ScenarioRoute::Evals, "overview", Seed::ClaudeCodeChosen)?
            .expect(Expectation::Present(Query::heading("Evals")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Tab)).named("All 4"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::List)).named("Evals"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Link).named("Code Review, 100 Great, Passed"),
            )),
        // Opening a tested skill shows its own page: score, metrics, cases, then SKILL.md lint.
        Scenario::new(ScenarioRoute::Evals, "tested-skill", Seed::ClaudeCodeChosen)?
            .act(Act::Click(
                Query::role(RoleName::Link).named("Code Review, 100 Great, Passed"),
            ))
            .expect(Expectation::Present(Query::button("Back to Evals")))
            .expect(Expectation::Present(Query::heading("Code Review")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Triggers 3 of 3"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Task 6 of 6"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Quality 8 of 10"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Security Clean"),
            ))
            .expect(Expectation::Present(Query::button("8/10, See checks")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group))
                    .named("reviews a diff, 3/3 trials, 44–100%, passed every time"),
            )),
        // A skill without an eval opens on what would draft its cases; nothing runs yet.
        Scenario::new(ScenarioRoute::Evals, "add-eval", Seed::ClaudeCodeChosen)?
            .act(Act::Click(Query::button("Add eval")))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Search skills"),
                text: "Test Plan".to_owned(),
            })
            .act(Act::keys("enter"))
            .expect(Expectation::Present(Query::id("eval-sheet-start")))
            .expect(Expectation::Present(Query::button("Draft cases")))
            .expect(Expectation::Present(Query::button("Write your own cases"))),
        // First-time Evals setup offers the harnesses turned on (Claude Code, not Codex, which
        // is installed but off), ticked as the only one, with its model and drafting.
        Scenario::new(ScenarioRoute::Evals, "setup", Seed::EvalsNotSetUp)?
            .expect(Expectation::Present(Query::heading("Set up evals")))
            .expect(Expectation::Present(
                Query::role(RoleName::Checkbox).named("Claude Code"),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Checkbox).named("Codex"),
            ))
            .expect(Expectation::Present(Query::button("Model for Claude Code")))
            .expect(Expectation::Present(Query::button(
                "Model for drafting and judging",
            )))
            .expect(Expectation::Present(Query::button("Save and continue"))),
        // Before Setup, while no harness is chosen, and with no skill: the empty state comes
        // before Set up evals, whose harnesses never show.
        empty_state(
            Seed::fixture(),
            "not-set-up",
            "Choose your AI harnesses",
            "Finish setup",
        )?,
        empty_state(
            Seed::LibraryOnly,
            "library-only",
            "No AI harness chosen",
            "Choose harnesses",
        )?,
        empty_state(
            Seed::DeliveringEmptyLibrary,
            "empty-library",
            "No skills to evaluate yet",
            "New skill",
        )?,
    ])
}

/// Evals in place of its page says what it needs: `title`, with `button`, and no Set up evals.
fn empty_state(
    seed: Seed,
    state: &str,
    title: &str,
    button: &str,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Evals, state, seed)?
        .expect(Expectation::Present(Query::heading("Evals")))
        .expect(Expectation::Present(Query::heading(title)))
        .expect(Expectation::Present(Query::button(button)))
        .expect(Expectation::Absent(Query::heading("Set up evals")))
        .expect(Expectation::Absent(Query::role(RoleName::Checkbox))))
}
