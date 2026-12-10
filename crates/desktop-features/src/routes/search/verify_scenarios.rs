//! Verify scenarios for global search, the ⌘K palette (docs/agent-verification.md). The palette
//! opens over any route; these open it over Resources on the fixture Library.

use crate::routes::paged_query_collection::TRY_AGAIN;
use crate::routes::search::global_search_route::PROMPT_SEARCH_FAILED;
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

fn result(name: &str) -> Query {
    Query::role(RoleName::Option).named(name)
}

fn palette_field() -> Query {
    Query::role(RoleName::Textbox).named("Search Library")
}

/// The palette's states, reached by faulting its Prompt search: Resources, the page it opens
/// over, reads no Prompts, so only the palette is faulted.
fn states() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let prompts = |answer| ReadFault::content(ContentRead::PromptPage, answer);
    let failed = || {
        Query::role(RoleName::Native(gpui::Role::Alert))
            .named(PROMPT_SEARCH_FAILED)
            .with_id("global-search-prompt-error")
    };
    let no_results = || Query::status("No results for ‘qqqq’");
    Ok(vec![
        // Nothing found yet and one search unanswered: never "No results".
        Scenario::new(ScenarioRoute::Resources, "palette-loading", Seed::fixture())?
            .fault(prompts(FaultAnswer::Hold))
            .act(Act::keys("cmd-k"))
            .act(Act::keys("q q q q"))
            .act(Act::WaitMs(500))
            .expect(Expectation::Present(palette_field()))
            .expect(Expectation::Absent(no_results()))
            .expect(Expectation::Absent(failed())),
        // One search fails: it says which, with a retry, and the others' results stay.
        Scenario::new(
            ScenarioRoute::Resources,
            "palette-load-failed",
            Seed::fixture(),
        )?
        .fault(prompts(FaultAnswer::Fail))
        .act(Act::keys("cmd-k"))
        .act(Act::keys("s q l"))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(failed()))
        .expect(Expectation::Present(Query::button(TRY_AGAIN)))
        .expect(Expectation::Present(result("SQL Review"))),
        // A busy Library is retried quietly until it answers.
        Scenario::new(
            ScenarioRoute::Resources,
            "palette-busy-recovers",
            Seed::fixture(),
        )?
        .fault(prompts(FaultAnswer::Busy).times(3))
        .act(Act::keys("cmd-k"))
        .act(Act::keys("q q q q"))
        .act(Act::WaitMs(4_000))
        .expect(Expectation::Present(no_results()))
        .expect(Expectation::Never(failed()))
        .expect(Expectation::Never(Query::button(TRY_AGAIN))),
    ])
}

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let mut scenarios = vec![
        // Every suggestion is an option named for its result, so a screen reader reads each.
        Scenario::new(ScenarioRoute::Resources, "palette", Seed::fixture())?
            .act(Act::keys("cmd-k"))
            .expect(Expectation::Present(palette_field()))
            .expect(Expectation::Present(result("API Design")))
            .expect(Expectation::Present(result("Code Review"))),
        // A query that finds nothing says so as a status, so a screen reader announces it.
        Scenario::new(
            ScenarioRoute::Resources,
            "palette-no-results",
            Seed::fixture(),
        )?
        .act(Act::keys("cmd-k"))
        .act(Act::keys("q q q q"))
        .expect(Expectation::Present(Query::status("No results for ‘qqqq’")))
        // Nothing in the Library: the way on is Discover, searching for the same words.
        .expect(Expectation::Present(Query::button(
            "Search Discover for ‘qqqq’",
        ))),
        // It opens Discover with the words in its search field.
        Scenario::new(
            ScenarioRoute::Resources,
            "palette-search-discover",
            Seed::fixture(),
        )?
        .act(Act::keys("cmd-k"))
        .act(Act::keys("q q q q"))
        .act(Act::Click(Query::button("Search Discover for ‘qqqq’")))
        .expect(Expectation::Absent(palette_field()))
        .expect(Expectation::Focused(
            Query::role(RoleName::Textbox).named("Search Discover"),
        ))
        // Discover searched for the words: none of its directory matches them.
        .expect(Expectation::Present(Query::status(
            "No skills match “qqqq”. Try fewer or broader words, like the task you want done.",
        ))),
        // Enter pressed straight after typing, before the query has settled, opens the first
        // result for what was typed once it arrives.
        Scenario::new(
            ScenarioRoute::Resources,
            "palette-type-enter",
            Seed::fixture(),
        )?
        .act(Act::keys("cmd-k"))
        .act(Act::keys("s q l enter"))
        .expect(Expectation::Absent(palette_field()))
        .expect(Expectation::Present(Query::heading("SQL Review"))),
    ];
    scenarios.extend(states()?);
    Ok(scenarios)
}
