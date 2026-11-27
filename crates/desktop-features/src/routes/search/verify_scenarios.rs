//! Verify scenarios for global search, the ⌘K palette (docs/agent-verification.md). The palette
//! opens over any route; these open it over Resources on the fixture Library.

use crate::verify::scenario::{LIBRARY_FIXTURE, Scenario, ScenarioRoute, Seed};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

fn fixture() -> Seed {
    Seed::Fixture(LIBRARY_FIXTURE.to_owned())
}

/// A palette result by its accessible name, which is the result's name.
fn result(name: &str) -> Query {
    Query::role(RoleName::Option).named(name)
}

fn palette_field() -> Query {
    Query::role(RoleName::Textbox).named("Search Library")
}

/// The palette's scenarios.
pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // Every suggestion is an option named for its result, so a screen reader reads each.
        Scenario::new(ScenarioRoute::Resources, "palette", fixture())?
            .act(Act::keys("cmd-k"))
            .expect(Expectation::Present(palette_field()))
            .expect(Expectation::Present(result("API Design")))
            .expect(Expectation::Present(result("Code Review"))),
        // A query that finds nothing says so as a status, so a screen reader announces it.
        Scenario::new(ScenarioRoute::Resources, "palette-no-results", fixture())?
            .act(Act::keys("cmd-k"))
            .act(Act::keys("q q q q"))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status)).named("No results for ‘qqqq’"),
            ))
            // Nothing in the Library: the way on is Discover, searching for the same words.
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Search Discover for ‘qqqq’"),
            )),
        // It opens Discover with the words in its search field.
        Scenario::new(
            ScenarioRoute::Resources,
            "palette-search-discover",
            fixture(),
        )?
        .act(Act::keys("cmd-k"))
        .act(Act::keys("q q q q"))
        .act(Act::Click(
            Query::role(RoleName::Button).named("Search Discover for ‘qqqq’"),
        ))
        .expect(Expectation::Absent(palette_field()))
        .expect(Expectation::Focused(
            Query::role(RoleName::Textbox).named("Search"),
        ))
        // Discover searched for the words: none of its directory matches them.
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Status)).named(
                "No skills match “qqqq”. Try fewer or broader words, like the task you want done.",
            ),
        )),
        // Enter pressed straight after typing, before the query has settled, opens the first
        // result for what was typed once it arrives.
        Scenario::new(ScenarioRoute::Resources, "palette-type-enter", fixture())?
            .act(Act::keys("cmd-k"))
            .act(Act::keys("s q l enter"))
            .expect(Expectation::Absent(palette_field()))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("SQL Review"),
            )),
    ])
}
