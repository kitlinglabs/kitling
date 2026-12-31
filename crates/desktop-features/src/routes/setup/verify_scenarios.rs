//! Lean smoke scenarios for the Setup route (docs/agent-verification.md). A Setup scenario opens
//! as a first run on Setup's first step.

use crate::features::harness_install::install_link_label;
use crate::features::setup_undo::UNDO_SETUP;
use crate::routes::settings::harness_presenters::SKILLS_ONLY;
use crate::routes::setup::setup_review_view::SAME_NAME;
use crate::routes::setup::setup_sources::FIELD_LABEL;
use crate::routes::setup::setup_view::{
    CHOICES_SAVED, CONTINUE_WITHOUT_ONE, DELIVERING, NONE_FOUND_HEADING, SET_UP, SKIP_FOR_NOW,
};
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    // No harness installed: offers the best-known ones, a Library import, and one way on.
    let first_run = Scenario::new(ScenarioRoute::Setup, "first-run", Seed::fixture())?
        .expect(Expectation::Absent(Query::button(SKIP_FOR_NOW)))
        .expect(Expectation::Absent(Query::button("Back")))
        .expect(Expectation::Absent(Query::button("Cancel")))
        .expect(Expectation::Present(Query::heading(NONE_FOUND_HEADING)))
        .expect(Expectation::Present(Query::button(CONTINUE_WITHOUT_ONE)))
        .expect(Expectation::Absent(
            Query::role(RoleName::Native(gpui::Role::Note)).with_id("setup-tools-note"),
        ))
        .expect(Expectation::Present(Query::button("Import a Library file")))
        .expect(Expectation::Present(
            Query::role(RoleName::Link).named(install_link_label("Claude Code")),
        ))
        .expect(Expectation::Absent(
            Query::role(RoleName::Link).named(install_link_label("Amp")),
        ));
    // The disclosure lists every built-in one.
    let first_run_every = Scenario::new(
        ScenarioRoute::Setup,
        "first-run-every-harness",
        Seed::fixture(),
    )?
    .act(Act::Click(Query::id("setup-install-more")))
    .act(Act::ScrollTo(
        Query::role(RoleName::Link).named(install_link_label("Amp")),
    ))
    .expect(Expectation::Present(
        Query::role(RoleName::Listitem).named(format!("Amp, {SKILLS_ONLY}")),
    ));

    // Continue shows what will change; nothing is saved yet.
    let review = Scenario::new(ScenarioRoute::Setup, "review", Seed::ClaudeCodeInstalled)?
        .act(Act::Click(
            Query::role(RoleName::Button).with_id("setup-continue"),
        ))
        .act(Act::Click(Query::id("setup-review-every-file")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::List)).with_id("setup-review-summary"),
        ))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::List)).with_id("setup-review-files"),
        ))
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).with_id("setup-review-changing"),
        ))
        .expect(Expectation::Present(Query::button(SKIP_FOR_NOW)))
        .expect(Expectation::Absent(Query::name(CHOICES_SAVED)));

    let [review_choice, review_compare] = review_questions()?;

    // The fixture Library has copies in a harness, so Ready offers to undo Setup. It opens after
    // the copies were written: until then Ready says they are on their way.
    let ready = Scenario::new(ScenarioRoute::Setup, "ready", Seed::SetupLeftOnSources)?
        .act(Act::Click(
            Query::role(RoleName::Button).with_id("setup-continue"),
        ))
        .expect(Expectation::Present(Query::button(UNDO_SETUP)));

    // Set up saves the choices and advances to Sources.
    let sources = Scenario::new(ScenarioRoute::Setup, "sources", Seed::ClaudeCodeInstalled)?
        .act(Act::Click(
            Query::role(RoleName::Button).with_id("setup-continue"),
        ))
        .act(Act::Click(Query::button(SET_UP)))
        .expect(Expectation::Focused(
            Query::role(RoleName::Textbox).named(FIELD_LABEL),
        ))
        .expect(Expectation::Present(Query::name(DELIVERING)))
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

    Ok(vec![
        first_run,
        first_run_every,
        review,
        review_choice,
        review_compare,
        ready,
        sources,
        resume_sources,
    ])
}

fn review_questions() -> Result<[Scenario; 2], InvalidScenarioId> {
    // One name with other content in two harnesses is asked about; the one edited last is chosen.
    let review_choice = Scenario::new(
        ScenarioRoute::Setup,
        "review-choice",
        Seed::SameNameInTwoHarnesses,
    )?
    .act(Act::Click(
        Query::role(RoleName::Button).with_id("setup-continue"),
    ))
    .expect(Expectation::Present(Query::heading(SAME_NAME)))
    .expect(Expectation::Present(Query::name(
        "Codex doesn’t take commands, so Fix Lint and Summarize Diff aren’t added there",
    )))
    .expect(Expectation::Present(
        Query::role(RoleName::Radio).named("Codex, Edited May 6, 2025, newest"),
    ));

    // The versions can be compared before choosing.
    let compare = || Query::button("See what differs in release-check");
    let review_compare = Scenario::new(
        ScenarioRoute::Setup,
        "review-compare",
        Seed::SameNameInTwoHarnesses,
    )?
    .act(Act::Click(
        Query::role(RoleName::Button).with_id("setup-continue"),
    ))
    // What is under it, so none of it is cut by the footer.
    .act(Act::ScrollTo(Query::id("setup-review-every-file")))
    .act(Act::Click(compare()))
    .act(Act::ScrollTo(Query::name(
        "Added in SKILL.md: Tag, then run the tests.",
    )))
    .expect(Expectation::Present(
        Query::role(RoleName::Radio).named("Keep both"),
    ))
    .expect(Expectation::Present(Query::name(
        "Added in SKILL.md: Tag, then run the tests.",
    )));

    Ok([review_choice, review_compare])
}
