//! Lean smoke scenarios for the Discover route (docs/agent-verification.md). Both executors
//! install the real catalog over an always-offline transport, showing the bundled catalog and
//! directory.

use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let search = || Query::role(RoleName::Textbox).named("Search Discover");
    Ok(vec![
        // Offline Discover renders Popular list and search input without loading skeletons.
        Scenario::new(ScenarioRoute::Discover, "offline", Seed::EmptyLibrary)?
            .expect(Expectation::Present(search()))
            .expect(Expectation::Absent(Query::name("Loading picks")))
            .expect(Expectation::Present(Query::heading("Popular")))
            .expect(Expectation::Present(Query::heading("Discover"))),
        // Searching filters the offline catalog and switches from sort to kind tabs.
        Scenario::new(ScenarioRoute::Discover, "search", Seed::EmptyLibrary)?
            .act(Act::Type {
                target: search(),
                text: "review".to_owned(),
            })
            .expect(Expectation::Focused(search()))
            .expect(Expectation::Present(Query::button("Clear search")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status)).with_id("discover-result-count"),
            ))
            .expect(Expectation::Absent(Query::button("Sort: Most installs")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Tab)).named("Collections"),
            )),
        // Clicking a skill card opens its detail page with breadcrumbs, trust note, and facts.
        Scenario::new(ScenarioRoute::Discover, "skill", Seed::EmptyLibrary)?
            .act(Act::Click(Query::id(
                "discover-result-repository-vercel-labs/skills/skills/find-skills-open",
            )))
            .expect(Expectation::Present(Query::button("Back to Discover")))
            .expect(Expectation::Present(Query::heading("find-skills")))
            .expect(Expectation::Present(Query::button("Install find-skills")))
            .expect(Expectation::Present(Query::id("discover-trust")))
            .expect(Expectation::Present(Query::id("discover-fact-Installs")))
            .expect(Expectation::Present(search())),
    ])
}
