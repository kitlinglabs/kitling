//! Lean smoke scenarios for the Evals route (docs/agent-verification.md). The fixture Library
//! records runs for Code Review, Commit Message, SQL Review, and API Design.

use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // Overview lists Needs you and Scored groups with the first row selected.
        Scenario::new(ScenarioRoute::Evals, "overview", Seed::fixture())?
            .expect(Expectation::Present(Query::heading("Evals")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Needs you"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Scored"),
            ))
            .expect(Expectation::Present(Query::heading("SQL Review")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Why it couldn't finish"),
            )),
        // Selecting a tested skill shows its score, stat bar, and All cases tab.
        Scenario::new(ScenarioRoute::Evals, "tested-skill", Seed::fixture())?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Code Review, 100 Great, First run"),
            ))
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
            .act(Act::Click(Query::role(RoleName::Tab).named("All (3)")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group))
                    .named("reviews a diff, 3 of 3, 44–100% · passed every time"),
            )),
        // First-time Evals setup shows detected harnesses; drafting enables once a harness is
        // checked.
        Scenario::new(ScenarioRoute::Evals, "setup", Seed::EvalsNotSetUp)?
            .expect(Expectation::Present(Query::heading("Set up evals")))
            .expect(Expectation::Present(
                Query::role(RoleName::Checkbox).named("Claude Code"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Checkbox).named("Codex"),
            ))
            .act(Act::Click(
                Query::role(RoleName::Checkbox).named("Claude Code"),
            ))
            .expect(Expectation::Present(Query::button("Model for Claude Code")))
            .expect(Expectation::Present(Query::name("Claude Code (Haiku 5.5)")))
            .expect(Expectation::Present(Query::button("Save and continue"))),
    ])
}
