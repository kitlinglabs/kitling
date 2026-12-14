//! Lean smoke scenarios for the Library's kind pages (docs/agent-verification.md).
//!
//! Behavioral edge cases live in `#[gpui::test]` route/controller tests; this registry keeps the
//! representative layout and error states that `cargo xtask verify` renders across themes and
//! widths. The fixture Library holds six skills, two agents, two commands and one instruction
//! (`apps/desktop/tests/fixtures/library-source/fixture.json`).

use crate::routes::paged_query_collection::{REFRESH_FAILED, TRY_AGAIN};
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

const FIXTURE_SKILLS: usize = 6;
const FIXTURE_AGENTS: usize = 2;
const FIXTURE_COMMANDS: usize = 2;
const SORT_NAME: &str = "Sort by Name";

fn row(name: &str) -> Query {
    Query::role(RoleName::Listitem).named(name)
}

fn search_box() -> Query {
    Query::role(RoleName::Textbox).named("Search skills")
}

fn alert(id: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::Alert)).with_id(id)
}

fn tab(name: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::Tab)).named(name)
}

/// A Project of several kinds: a tab for each kind it has, with its count.
fn project() -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(
        ScenarioRoute::Skills,
        "project",
        Seed::Project { agents: 1 },
    )?
    .expect(Expectation::Present(tab("All, 3")))
    .expect(Expectation::Present(tab("Skills, 2")))
    .expect(Expectation::Present(tab("Agents, 1")))
    .expect(Expectation::Count {
        query: Query::role(RoleName::Native(gpui::Role::Tab)),
        count: 3,
    }))
}

/// A Project of one kind: how many, and no tabs.
fn project_of_one_kind() -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(
        ScenarioRoute::Skills,
        "project-one-kind",
        Seed::Project { agents: 0 },
    )?
    .expect(Expectation::Present(Query::id("page-header-count")))
    .expect(Expectation::Count {
        query: Query::role(RoleName::Native(gpui::Role::Tab)),
        count: 0,
    }))
}

/// Turning a skill off splits the count beside the page's name into its On | Off choice.
fn one_off() -> Result<Scenario, InvalidScenarioId> {
    let side = |label: String| Query::role(RoleName::Radio).named(label);
    Ok(
        Scenario::new(ScenarioRoute::Skills, "one-off", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(Query::button("More actions")))
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::MenuItem)).named("Turn off"),
            ))
            .act(Act::keys("escape"))
            .expect(Expectation::Present(side(format!(
                "On, {} skills",
                FIXTURE_SKILLS - 1
            ))))
            .expect(Expectation::Present(side("Off, 1 skill".to_owned()))),
    )
}

/// New opens the flat sheet with the four kinds as radios and Prompt and Context as buttons
/// beside them (they hand over to their pages), tags and automatic loading behind one
/// disclosure, and focuses Name.
fn new_sheet() -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Skills, "new", Seed::fixture())?
            .act(Act::Click(Query::button("New")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Dialog)).named("New resource"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Radio),
                count: 4,
            })
            .expect(Expectation::Present(Query::button("New Prompt")))
            .expect(Expectation::Present(Query::button("New Context")))
            .expect(Expectation::Present(Query::button(
                "Options (tags & automatic loading)",
            )))
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Name"),
            ))
            .expect(Expectation::Present(Query::button("Create skill"))),
    )
}

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let page = |answer| ReadFault::new(OperationKind::ReadResourcePage, answer);
    Ok(vec![
        // Empty Library: search and creation stay available; Filter and Sort are disabled, and
        // the empty page offers to create its own kind.
        Scenario::new(ScenarioRoute::Skills, "empty", Seed::EmptyLibrary)?
            .expect(Expectation::Present(search_box()))
            .expect(Expectation::Disabled(Query::button("Filter")))
            .expect(Expectation::Disabled(Query::button(SORT_NAME)))
            .expect(Expectation::Present(Query::button("Create skill")))
            .expect(Expectation::Count {
                query: Query::button("New"),
                count: 1,
            })
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 0,
            }),
        // Populated fixture Library loaded through the real supervisor: Skills lists only skills.
        Scenario::new(ScenarioRoute::Skills, "populated", Seed::fixture())?
            .expect(Expectation::Present(search_box()))
            .expect(Expectation::Present(Query::button("Filter")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_SKILLS,
            })
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Absent(row(
                "Security Auditor, Agent in the Library",
            ))),
        // Agents and Commands are pages of their own.
        Scenario::new(ScenarioRoute::Agents, "populated", Seed::fixture())?
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Search agents"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_AGENTS,
            })
            .expect(Expectation::Present(row(
                "Security Auditor, Agent in the Library",
            ))),
        Scenario::new(ScenarioRoute::Commands, "populated", Seed::fixture())?
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Search commands"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_COMMANDS,
            }),
        // Selecting a row opens its details (split at regular width, full view at compact).
        Scenario::new(ScenarioRoute::Skills, "select", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(Query::heading("Code Review")))
            .expect(Expectation::Present(Query::heading("Instructions")))
            .expect(Expectation::Present(Query::button("Edit")))
            .expect(Expectation::Present(Query::heading("When agents use this"))),
        one_off()?,
        project()?,
        project_of_one_kind()?,
        new_sheet()?,
        // First page load failure shows the error and retry, never the empty state.
        Scenario::new(ScenarioRoute::Skills, "load-failed", Seed::fixture())?
            .fault(page(FaultAnswer::Fail))
            .expect(Expectation::Present(alert("resources-load-error")))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Absent(Query::id("resource-empty-state"))),
        // Refresh failure keeps loaded rows and shows the inline refresh banner.
        Scenario::new(ScenarioRoute::Skills, "refresh-failed", Seed::fixture())?
            .fault(page(FaultAnswer::Fail).after_rows())
            .act(Act::keys("cmd-shift-r"))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(
                Query::status(REFRESH_FAILED).with_id("resources-refresh-failed"),
            ))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_SKILLS,
            })
            .expect(Expectation::Never(Query::id("resources-load-error"))),
        // Damaged Library recovery screen replaces the sidebar and route body.
        Scenario::new(
            ScenarioRoute::Skills,
            "library-couldnt-open",
            Seed::DamagedLibrary,
        )?
        .expect(Expectation::Present(Query::heading(
            "Kitling couldn’t open your Library",
        )))
        .expect(Expectation::Present(Query::button(TRY_AGAIN)))
        .expect(Expectation::Present(Query::button("Start a new Library")))
        .expect(Expectation::Present(Query::button("Show details")))
        .expect(Expectation::Absent(Query::button("Skills"))),
    ])
}
