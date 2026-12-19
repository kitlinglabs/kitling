//! Lean smoke scenarios for the Setup route (docs/agent-verification.md). A Setup scenario opens
//! as a first run on Setup's first step.

use crate::features::harness_install::install_link_label;
use crate::features::library_file::EXPORT_HINT;
use crate::routes::settings::harness_presenters::SKILLS_ONLY;
use crate::routes::setup::setup_sources::FIELD_LABEL;
use crate::routes::setup::setup_view::{
    CHOICES_SAVED, CONTINUE_WITHOUT_ONE, NONE_FOUND_HEADING, SKIP_FOR_NOW,
};
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use domain::harness::HarnessId;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    // No harness installed: explains how to install built-ins and offers Library import.
    let mut first_run = Scenario::new(ScenarioRoute::Setup, "first-run", Seed::fixture())?
        .expect(Expectation::Present(Query::button(SKIP_FOR_NOW)))
        .expect(Expectation::Absent(Query::button("Back")))
        .expect(Expectation::Absent(Query::button("Cancel")))
        .expect(Expectation::Present(Query::heading(NONE_FOUND_HEADING)))
        .expect(Expectation::Present(Query::button(CONTINUE_WITHOUT_ONE)))
        .expect(Expectation::Absent(
            Query::role(RoleName::Native(gpui::Role::Note)).with_id("setup-tools-note"),
        ))
        .expect(Expectation::Present(Query::button("Import a Library file")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Note)).named(EXPORT_HINT),
        ));
    for harness in HarnessId::BUILT_IN {
        let name = runtime::harness_catalog::display_name(harness);
        first_run = first_run.expect(Expectation::Present(
            Query::role(RoleName::Link).named(install_link_label(name)),
        ));
        if harness.is_skills_only() {
            first_run = first_run.expect(Expectation::Present(
                Query::role(RoleName::Listitem).named(format!("{name}, {SKILLS_ONLY}")),
            ));
        }
    }

    // With Claude Code installed, Continue saves choices and advances to Sources.
    let sources = Scenario::new(ScenarioRoute::Setup, "sources", Seed::ClaudeCodeInstalled)?
        .act(Act::Click(
            Query::role(RoleName::Button).with_id("setup-continue"),
        ))
        .expect(Expectation::Focused(
            Query::role(RoleName::Textbox).named(FIELD_LABEL),
        ))
        .expect(Expectation::Present(Query::name(CHOICES_SAVED)))
        .expect(Expectation::Present(Query::button("Back")))
        .expect(Expectation::Absent(Query::button(SKIP_FOR_NOW)));

    // Quit on Sources: Setup reopens there, the choice already saved.
    let resume_sources = Scenario::new(
        ScenarioRoute::Setup,
        "resume-sources",
        Seed::SetupLeftOnSources,
    )?
    .expect(Expectation::Present(
        Query::id("setup-heading").named("Where do you get your plugins?"),
    ))
    .expect(Expectation::Present(Query::name(CHOICES_SAVED)))
    .expect(Expectation::Absent(Query::button(SKIP_FOR_NOW)));

    Ok(vec![first_run, sources, resume_sources])
}
