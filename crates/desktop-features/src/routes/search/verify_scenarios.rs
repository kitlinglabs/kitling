//! Lean smoke scenarios for global search, the ⌘K palette (docs/agent-verification.md).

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

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let prompts = |answer| ReadFault::content(ContentRead::PromptPage, answer);
    let failed = Query::role(RoleName::Native(gpui::Role::Alert))
        .named(PROMPT_SEARCH_FAILED)
        .with_id("global-search-prompt-error");
    Ok(vec![
        // Global search palette opened with ⌘K over Resources.
        Scenario::new(ScenarioRoute::Skills, "palette", Seed::fixture())?
            .act(Act::keys("cmd-k"))
            .expect(Expectation::Present(palette_field()))
            .expect(Expectation::Present(result("API Design, Skill")))
            .expect(Expectation::Present(result("Code Review, Skill"))),
        // Pages and settings are found by name or by what they are for.
        Scenario::new(ScenarioRoute::Skills, "palette-pages", Seed::fixture())?
            .act(Act::keys("cmd-k"))
            .act(Act::keys("h a r n e s s"))
            .act(Act::WaitMs(500))
            .expect(Expectation::Present(result("Harnesses, Settings"))),
        // Partial search failure names the failed section with retry while keeping other results.
        Scenario::new(
            ScenarioRoute::Skills,
            "palette-load-failed",
            Seed::fixture(),
        )?
        .fault(prompts(FaultAnswer::Fail))
        .act(Act::keys("cmd-k"))
        .act(Act::keys("s q l"))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(failed))
        .expect(Expectation::Present(Query::button(TRY_AGAIN)))
        .expect(Expectation::Present(result("SQL Review, Skill"))),
    ])
}
