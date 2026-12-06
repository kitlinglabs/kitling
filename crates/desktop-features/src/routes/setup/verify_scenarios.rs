//! Verify scenarios for the Setup route (docs/agent-verification.md). A Setup scenario opens as
//! a first run, on Setup's first step; each later step is reached the way a person reaches it,
//! with Continue. The sandbox has no AI harness installed.

use crate::features::harness_install::install_link_label;
use crate::features::library_file::EXPORT_HINT;
use crate::routes::settings::harness_presenters::SKILLS_ONLY;
use crate::routes::setup::setup_sources::{FIELD_LABEL, remove_label};
use crate::routes::setup::setup_view::{
    CHOICES_SAVED, CONTINUE_WITHOUT_ONE, NO_HARNESS_YET, NONE_FOUND_HEADING,
};
use crate::verify::scenario::{LibraryFileSeed, Scenario, ScenarioRoute, Seed};
use domain::harness::HarnessId;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

pub(crate) fn continue_setup() -> Act {
    Act::Click(Query::role(RoleName::Button).with_id("setup-continue"))
}

fn export_hint() -> Query {
    Query::role(RoleName::Native(gpui::Role::Note)).named(EXPORT_HINT)
}

fn after(state: &str, steps: usize) -> Result<Scenario, InvalidScenarioId> {
    let mut scenario = Scenario::new(ScenarioRoute::Setup, state, Seed::fixture())?;
    for _ in 0..steps {
        scenario = scenario.act(continue_setup());
    }
    Ok(scenario)
}

#[expect(clippy::too_many_lines, reason = "one flat list of scenarios")]
pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    // No harness is installed: the step says so, links to every built-in's install page (the
    // skills-only ones marked), and goes on without one.
    let mut first_run = after("first-run", 0)?
        .expect(Expectation::Present(Query::button("Set up later")))
        .expect(Expectation::Absent(Query::button("Back")))
        .expect(Expectation::Absent(Query::button("Cancel")))
        .expect(Expectation::Present(Query::heading(NONE_FOUND_HEADING)))
        .expect(Expectation::Present(Query::button(CONTINUE_WITHOUT_ONE)))
        // There is nothing to change in Settings yet.
        .expect(Expectation::Absent(
            Query::role(RoleName::Native(gpui::Role::Note)).with_id("setup-tools-note"),
        ))
        // A first run can start from another Mac's Library instead, and says where the file
        // comes from.
        .expect(Expectation::Present(Query::button("Import a Library file")))
        .expect(Expectation::Present(export_hint()));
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
    Ok(vec![
        // A first run can be put off while its choices are still open, and has no Back.
        first_run,
        // Skills-only harnesses found on this Mac are offered, unchosen, and say what they get.
        Scenario::new(
            ScenarioRoute::Setup,
            "tools-skills-only",
            Seed::MoreHarnesses,
        )?
        .expect(Expectation::Present(
            Query::role(RoleName::Checkbox).named(format!("Gemini CLI, {SKILLS_ONLY}")),
        ))
        .expect(Expectation::Present(
            Query::role(RoleName::Checkbox).named(format!("GitHub Copilot, {SKILLS_ONLY}")),
        )),
        // With no harness, Setup is two steps (Tools → Ready): Sources and Agents are skipped,
        // and the Ready screen says when skills will reach a harness.
        after("no-harness-ready", 1)?
            .expect(Expectation::Present(Query::heading(
                "Your Library is ready",
            )))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Note)).named(NO_HARNESS_YET),
            ))
            .expect(Expectation::Absent(Query::status("Adding your resources")))
            .expect(Expectation::Present(Query::button("Open Library"))),
        // Importing another Mac's Library into the new one says how much came, and leaves only
        // that line: a second import into it could only be refused.
        Scenario::new(
            ScenarioRoute::Setup,
            "import-library-file",
            Seed::LibraryFile(LibraryFileSeed::ImportIntoNew),
        )?
        .act(Act::Click(Query::button("Import a Library file")))
        .expect(Expectation::Present(Query::status(
            "Imported 11 skills from your other Mac.",
        )))
        .expect(Expectation::Absent(Query::button("Import a Library file")))
        .expect(Expectation::Absent(export_hint())),
        // A Library that already has skills refuses it and says why.
        Scenario::new(
            ScenarioRoute::Setup,
            "import-library-file-refused",
            Seed::LibraryFile(LibraryFileSeed::ImportIntoFull),
        )?
        .act(Act::Click(Query::button("Import a Library file")))
        .expect(Expectation::Present(Query::status(
            "This Library already has skills. Import into a new Library.",
        ))),
        // A new person who already keeps skills in Claude Code: leaving Tools saves the choice
        // and skips the plugin-name step (and Agents, since the sandbox has no bundled CLI).
        Scenario::new(
            ScenarioRoute::Setup,
            "existing-skills",
            Seed::ClaudeCodeSkills,
        )?
        .act(continue_setup())
        .act(continue_setup())
        .expect(Expectation::Present(Query::status(
            "2 skills, agents and commands, shared with Claude Code",
        )))
        .expect(Expectation::Present(Query::name(
            "Try it in Claude Code: type /kitling:deploy",
        ))),
        // With a detected harness, Continue on Tools saves the harness choice and opens Sources
        // directly (PluginName is skipped; kitling stays the default, editable in Settings).
        Scenario::new(ScenarioRoute::Setup, "sources", Seed::ClaudeCodeInstalled)?
            .act(continue_setup())
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named(FIELD_LABEL),
            ))
            .expect(Expectation::Present(Query::name(CHOICES_SAVED)))
            .expect(Expectation::Present(Query::button("Back")))
            .expect(Expectation::Absent(Query::button("Set up later"))),
        // A source that could not be added (the sandbox has no git) can be removed from the
        // list.
        Scenario::new(
            ScenarioRoute::Setup,
            "source-failed",
            Seed::ClaudeCodeInstalled,
        )?
        .act(continue_setup())
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named(FIELD_LABEL),
            text: "github.com/acme/missing".to_owned(),
        })
        .act(Act::Click(Query::button("Add")))
        .expect(Expectation::Present(Query::button(remove_label(
            "acme/missing",
        )))),
        // Claude Code's plugins come into the Library on their own, so the sources step has
        // nothing to move: only the address field and its suggestions.
        Scenario::new(
            ScenarioRoute::Setup,
            "sources-harness-plugins",
            Seed::ClaudeCodePlugins,
        )?
        .act(continue_setup())
        .expect(Expectation::Focused(
            Query::role(RoleName::Textbox).named(FIELD_LABEL),
        ))
        .expect(Expectation::Absent(Query::button("Move into Kitling"))),
        // When the CLI binary is not bundled (as in the sandbox build), Setup skips the Agents
        // step instead of showing a dead-end screen and lands directly on Ready.
        Scenario::new(
            ScenarioRoute::Setup,
            "agents-skipped-no-cli",
            Seed::ClaudeCodeInstalled,
        )?
        .act(continue_setup())
        .act(continue_setup())
        .expect(Expectation::Present(Query::heading(
            "Your Library is ready",
        )))
        .expect(Expectation::Absent(Query::id("setup-no-cli")))
        .expect(Expectation::Present(Query::button("Open Library"))),
    ])
}
