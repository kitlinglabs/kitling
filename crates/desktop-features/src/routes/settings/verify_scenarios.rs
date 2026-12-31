//! Lean smoke scenarios for the Settings route (docs/agent-verification.md). The sandbox has no
//! AI harness installed and no account signed in.

use crate::routes::settings::harness_presenters::{
    FINISH_SETUP, NO_HARNESSES_CHOSEN, NOT_INSTALLED, ON_THIS_MAC,
};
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
        // General: appearance, Library actions, startup toggle, and section headings.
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
            .expect(Expectation::Present(Query::heading("Appearance")))
            .expect(Expectation::Present(Query::heading("App")))
            // Theme offers System, Light, Dark; Library layout List, Compact list, Grid.
            .expect(Expectation::Count {
                query: Query::role(RoleName::Radio),
                count: 6,
            })
            .expect(Expectation::Selected(tree_item("General"))),
        // Harnesses: none installed in the sandbox, so the supported ones wait behind their
        // disclosure under one line saying what to do.
        page("harnesses", "Harnesses")?
            .expect(Expectation::Present(Query::heading("Harnesses")))
            .expect(Expectation::Present(Query::heading(ON_THIS_MAC)))
            .expect(Expectation::Present(Query::id("harness-others-disclosure")))
            .expect(Expectation::Selected(tree_item("Harnesses")))
            .expect(Expectation::Absent(
                Query::role(RoleName::Switch).named("Use Claude Code"),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Link).named("Get Claude Code, opens in your browser"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Native(gpui::Role::Note)).named(NONE_FOUND_NOTE),
                count: 1,
            }),
        // With Claude Code installed, it is the one row on this Mac, and the harnesses not on
        // this Mac wait behind one disclosure. Setup is not confirmed, so the page offers to
        // finish it.
        Scenario::new(
            ScenarioRoute::Settings,
            "harnesses-installed",
            Seed::ClaudeCodeInstalled,
        )?
        .act(Act::Click(tree_item("Harnesses")))
        .expect(Expectation::Present(Query::heading(ON_THIS_MAC)))
        // Off until turned on, so no instructions link yet.
        .expect(Expectation::Absent(Query::button(
            "Instructions for Claude Code",
        )))
        .expect(Expectation::Absent(
            Query::role(RoleName::Native(gpui::Role::Group)).named(NOT_INSTALLED),
        ))
        .expect(Expectation::Present(Query::id("harness-others-disclosure")))
        .expect(Expectation::Present(Query::status(NO_HARNESSES_CHOSEN)))
        .expect(Expectation::Present(Query::button(FINISH_SETUP))),
        // Chosen in a confirmed Setup, there is nothing left to finish.
        Scenario::new(
            ScenarioRoute::Settings,
            "harnesses-set-up",
            Seed::ClaudeCodeChosen,
        )?
        .act(Act::Click(tree_item("Harnesses")))
        .expect(Expectation::Present(Query::heading(ON_THIS_MAC)))
        .expect(Expectation::Absent(Query::status(NO_HARNESSES_CHOSEN)))
        .expect(Expectation::Absent(Query::button(FINISH_SETUP))),
        // Opening the disclosure lists the harnesses not on this Mac.
        Scenario::new(
            ScenarioRoute::Settings,
            "harnesses-others",
            Seed::ClaudeCodeInstalled,
        )?
        .act(Act::Click(tree_item("Harnesses")))
        .act(Act::Click(Query::id("harness-others-disclosure")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Group)).named(NOT_INSTALLED),
        )),
        // Choosing Grid lays the Library's Skills out as cards.
        page("library-layout-grid", "General")?
            .act(Act::Click(Query::role(RoleName::Radio).named("Grid")))
            .act(Act::keys("cmd-1"))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Native(gpui::Role::GridCell)),
                count: 6,
            }),
        // Agent access: this build has no command-line tool, so one line says why nothing can
        // connect, and the CLI socket is put away.
        Scenario::new(
            ScenarioRoute::Settings,
            "agent-access",
            Seed::ClaudeCodeInstalled,
        )?
        .act(Act::Click(tree_item("Agent access")))
        .expect(Expectation::Present(Query::heading("MCP connection")))
        .expect(Expectation::Present(Query::id("mcp-needs-cli")))
        .expect(Expectation::Absent(Query::button("Copy path"))),
        // Troubleshooting opens to the CLI socket's path.
        page("agent-access-troubleshooting", "Agent access")?
            .act(Act::Click(Query::id("settings-troubleshooting")))
            .act(Act::ScrollTo(Query::button("Copy path")))
            .expect(Expectation::Present(Query::button("Copy path"))),
        // About: update check and Help.
        page("about", "About")?
            .expect(Expectation::Present(Query::button("Check now")))
            .expect(Expectation::Present(Query::heading("Help"))),
    ])
}
