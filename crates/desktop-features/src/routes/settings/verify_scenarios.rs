//! Lean smoke scenarios for the Settings route (docs/agent-verification.md). The sandbox has no
//! AI harness installed and no account signed in.

use crate::routes::settings::harness_presenters::{NOT_INSTALLED, ON_THIS_MAC};
use crate::routes::settings::harnesses_view::NONE_FOUND_NOTE;
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

fn tree_item(name: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::TreeItem)).named(name)
}

fn page(state: &str, page: &str) -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Settings, state, Seed::fixture())?
            .act(Act::Click(tree_item(page))),
    )
}

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // General: Library actions, startup toggle, and section headings.
        Scenario::new(ScenarioRoute::Settings, "general", Seed::fixture())?
            .expect(Expectation::Present(Query::button("Show in Finder")))
            .expect(Expectation::Absent(Query::button("Copy path")))
            .expect(Expectation::Present(Query::button("Run setup again")))
            .expect(Expectation::Present(Query::button("Clear history")))
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named("Open at login"),
            ))
            .expect(Expectation::Present(Query::heading("General")))
            .expect(Expectation::Present(Query::heading("Library")))
            .expect(Expectation::Present(Query::heading("Startup")))
            .expect(Expectation::Selected(tree_item("General"))),
        // Harnesses: none installed in the sandbox, so every built-in links to its install page.
        page("harnesses", "Harnesses")?
            .expect(Expectation::Present(Query::heading("Harnesses")))
            .expect(Expectation::Absent(Query::heading(ON_THIS_MAC)))
            .expect(Expectation::Present(Query::heading(NOT_INSTALLED)))
            .expect(Expectation::Selected(tree_item("Harnesses")))
            .expect(Expectation::Absent(
                Query::role(RoleName::Switch).named("Use Claude Code"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Link).named("Get Claude Code, opens in your browser"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Native(gpui::Role::Note)).named(NONE_FOUND_NOTE),
                count: 1,
            }),
        // Appearance: theme selector offers System, Light, Dark.
        page("appearance", "Appearance")?.expect(Expectation::Count {
            query: Query::role(RoleName::Radio),
            count: 3,
        }),
        // About: update check and CLI socket path below Help.
        page("about", "About")?
            .expect(Expectation::Present(Query::button("Check now")))
            .act(Act::ScrollTo(Query::button("Copy path")))
            .expect(Expectation::Present(Query::button("Copy path"))),
    ])
}
