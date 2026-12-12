//! Lean smoke scenarios for the Resources route (docs/agent-verification.md).
//!
//! Behavioral edge cases live in `#[gpui::test]` route/controller tests; this registry keeps the
//! representative layout and error states that `cargo xtask verify` renders across themes and
//! widths. The fixture Library holds the eleven Resources in
//! `apps/desktop/tests/fixtures/library-source/fixture.json`.

use crate::routes::paged_query_collection::{REFRESH_FAILED, TRY_AGAIN};
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

const FIXTURE_RESOURCES: usize = 11;
const SORT_NAME: &str = "Sort by Name";

fn row(name: &str) -> Query {
    Query::role(RoleName::Listitem).named(name)
}

fn search_box() -> Query {
    Query::role(RoleName::Textbox).named("Search resources")
}

fn alert(id: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::Alert)).with_id(id)
}

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let page = |answer| ReadFault::new(OperationKind::ReadResourcePage, answer);
    Ok(vec![
        // Empty Library: search and creation stay available; filters and sort are disabled.
        Scenario::new(ScenarioRoute::Resources, "empty", Seed::EmptyLibrary)?
            .expect(Expectation::Present(search_box()))
            .expect(Expectation::Disabled(Query::button("Filters")))
            .expect(Expectation::Disabled(Query::button(SORT_NAME)))
            .expect(Expectation::Absent(
                Query::role(RoleName::Tab).named("Grid view"),
            ))
            .expect(Expectation::Count {
                query: Query::button("New resource"),
                count: 2,
            })
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 0,
            }),
        // Populated fixture Library loaded through the real supervisor.
        Scenario::new(ScenarioRoute::Resources, "populated", Seed::fixture())?
            .expect(Expectation::Present(search_box()))
            .expect(Expectation::Present(Query::heading("Resources")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_RESOURCES,
            })
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Present(row(
                "Security Auditor, Agent in the Library",
            ))),
        // Selecting a row opens its details (split at regular width, full view at compact).
        Scenario::new(ScenarioRoute::Resources, "select", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(Query::heading("Code Review")))
            .expect(Expectation::Present(Query::heading("Instructions")))
            .expect(Expectation::Present(Query::button("Edit")))
            .expect(Expectation::Present(Query::heading("When agents use this"))),
        // New resource sheet opens with four kinds and focuses Name.
        Scenario::new(ScenarioRoute::Resources, "new", Seed::fixture())?
            .act(Act::Click(Query::button("New resource")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Dialog)).named("New resource"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Radio),
                count: 4,
            })
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Name"),
            ))
            .expect(Expectation::Present(Query::button("Create skill"))),
        // Grid view shows every Resource as a card.
        Scenario::new(ScenarioRoute::Resources, "grid", Seed::fixture())?
            .act(Act::Click(Query::role(RoleName::Tab).named("Grid view")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Native(gpui::Role::GridCell)),
                count: FIXTURE_RESOURCES,
            }),
        // First page load failure shows the error and retry, never the empty state.
        Scenario::new(ScenarioRoute::Resources, "load-failed", Seed::fixture())?
            .fault(page(FaultAnswer::Fail))
            .expect(Expectation::Present(alert("resources-load-error")))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Absent(Query::id("resource-empty-state"))),
        // Refresh failure keeps loaded rows and shows the inline refresh banner.
        Scenario::new(ScenarioRoute::Resources, "refresh-failed", Seed::fixture())?
            .fault(page(FaultAnswer::Fail).after_rows())
            .act(Act::keys("cmd-shift-r"))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(
                Query::status(REFRESH_FAILED).with_id("resources-refresh-failed"),
            ))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_RESOURCES,
            })
            .expect(Expectation::Never(Query::id("resources-load-error"))),
        // Damaged Library recovery screen replaces the sidebar and route body.
        Scenario::new(
            ScenarioRoute::Resources,
            "library-couldnt-open",
            Seed::DamagedLibrary,
        )?
        .expect(Expectation::Present(Query::heading(
            "Kitling couldn’t open your Library",
        )))
        .expect(Expectation::Present(Query::button(TRY_AGAIN)))
        .expect(Expectation::Present(Query::button("Start a new Library…")))
        .expect(Expectation::Present(Query::button("Show details")))
        .expect(Expectation::Absent(Query::button("Resources"))),
    ])
}
