//! Lean smoke scenarios for the Usage route (docs/agent-verification.md).

use crate::presenters::TRY_AGAIN;
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Expectation, InvalidScenarioId};

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let mut overview = Scenario::new(ScenarioRoute::Usage, "overview", Seed::fixture())?
        .expect(Expectation::Present(Query::heading("Usage")))
        .expect(Expectation::Present(Query::heading(
            crate::routes::usage::usage_presenters::EVERYTHING_HEADING,
        )))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Group)).named("Not judged yet (10)"),
        ))
        .expect(Expectation::Present(Query::button(
            crate::routes::library::harness_line::SET_UP_HARNESSES,
        )));
    for range in ["7 days", "30 days", "90 days"] {
        overview = overview.expect(Expectation::Absent(Query::role(RoleName::Tab).named(range)));
    }
    let load_failed = Scenario::new(ScenarioRoute::Usage, "load-failed", Seed::fixture())?
        .fault(ReadFault::new(
            OperationKind::ReadUsageOverview,
            FaultAnswer::Fail,
        ))
        .expect(Expectation::Present(Query::id("usage-error")))
        .expect(Expectation::Present(Query::button(TRY_AGAIN)))
        .expect(Expectation::Absent(Query::id("usage-loading")))
        .expect(Expectation::Absent(Query::id("usage-notice")));

    Ok(vec![overview, load_failed])
}
