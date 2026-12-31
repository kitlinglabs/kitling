//! Lean smoke scenarios for the Usage route (docs/agent-verification.md).

use crate::presenters::TRY_AGAIN;
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let mut overview = Scenario::new(ScenarioRoute::Usage, "overview", Seed::ClaudeCodeChosen)?
        .expect(Expectation::Present(Query::heading("Usage")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Group)).named("Not enough data yet (2)"),
        ))
        .expect(Expectation::Absent(Query::id("usage-empty-state")));
    for range in ["7 days", "30 days", "90 days"] {
        overview = overview.expect(Expectation::Absent(Query::role(RoleName::Tab).named(range)));
    }
    let load_failed = Scenario::new(ScenarioRoute::Usage, "load-failed", Seed::ClaudeCodeChosen)?
        .fault(ReadFault::new(
            OperationKind::ReadUsageOverview,
            FaultAnswer::Fail,
        ))
        .expect(Expectation::Present(Query::id("usage-error")))
        .expect(Expectation::Present(Query::button(TRY_AGAIN)))
        .expect(Expectation::Absent(Query::id("usage-loading")))
        .expect(Expectation::Absent(Query::id("usage-notice")));

    // A row's checkbox shows on hover; once one is ticked every row shows its own, with the
    // selection's actions under the page.
    let selecting = Scenario::new(ScenarioRoute::Usage, "selecting", Seed::ClaudeCodeChosen)?
        .act(Act::Click(
            Query::role(RoleName::Checkbox).named("Select Security Auditor"),
        ))
        .expect(Expectation::Present(Query::id("usage-selection-bar")));

    Ok(vec![
        overview,
        selecting,
        load_failed,
        empty_state(
            Seed::fixture(),
            "not-set-up",
            "Choose your AI harnesses",
            "Finish setup",
        )?
        .expect(Expectation::Absent(Query::id("usage-body"))),
        empty_state(
            Seed::LibraryOnly,
            "library-only",
            "No AI harness chosen",
            "Choose harnesses",
        )?,
        empty_state(
            Seed::DeliveringEmptyLibrary,
            "empty-library",
            "No usage yet",
            "New skill",
        )?,
    ])
}

/// Usage in place of its body says what it needs: `title`, with `button`.
fn empty_state(
    seed: Seed,
    state: &str,
    title: &str,
    button: &str,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Usage, state, seed)?
        .expect(Expectation::Present(Query::heading("Usage")))
        .expect(Expectation::Present(Query::heading(title)))
        .expect(Expectation::Present(Query::button(button)))
        .expect(Expectation::Absent(Query::id("usage-notice"))))
}
