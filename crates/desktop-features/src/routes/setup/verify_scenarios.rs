//! Verify scenarios for the Setup route (docs/agent-verification.md). A Setup scenario opens as
//! a first run, on Setup's first step; each later step is reached the way a person reaches it,
//! with Continue. The sandbox has no AI harness installed.

use crate::features::library_file::EXPORT_HINT;
use crate::routes::library::harness_plugins::MOVE_INTO_KITLING;
use crate::routes::library::library_session_controller::one_click::UNDO_REPLACE;
use crate::routes::settings::agents_settings::CLI_NOT_INCLUDED;
use crate::routes::settings::plugin_name_settings::NOT_PLAIN;
use crate::routes::setup::setup_sources::{FIELD_LABEL, remove_label};
use crate::routes::setup::setup_view::{
    CHOICES_SAVED, CONTINUE_WITHOUT_ONE, NO_HARNESS_YET, NONE_FOUND_HEADING,
};
use crate::verify::scenario::{LIBRARY_FIXTURE, LibraryFileSeed, Scenario, ScenarioRoute, Seed};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

fn fixture() -> Seed {
    Seed::Fixture(LIBRARY_FIXTURE.to_owned())
}

fn button(name: &str) -> Query {
    Query::role(RoleName::Button).named(name)
}

/// Continue, by its id: its name follows the step ("Continue", then the Ready step's action).
fn continue_setup() -> Act {
    Act::Click(Query {
        id: Some("setup-continue".to_owned()),
        ..Query::role(RoleName::Button)
    })
}

/// The line under Import a Library file saying where the file comes from.
fn export_hint() -> Query {
    Query::role(RoleName::Native(gpui::Role::Note)).named(EXPORT_HINT)
}

/// A scenario that has continued past `steps` of Setup's steps.
fn after(state: &str, steps: usize) -> Result<Scenario, InvalidScenarioId> {
    let mut scenario = Scenario::new(ScenarioRoute::Setup, state, fixture())?;
    for _ in 0..steps {
        scenario = scenario.act(continue_setup());
    }
    Ok(scenario)
}

/// The Setup route's scenarios.
#[expect(clippy::too_many_lines, reason = "one flat list of scenarios")]
pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // A first run can be put off while its choices are still open, and has no Back.
        after("first-run", 0)?
            .expect(Expectation::Present(button("Set up later")))
            .expect(Expectation::Absent(button("Back")))
            .expect(Expectation::Absent(button("Cancel")))
            // No harness is installed: the step says so, links to each one's install page, and
            // goes on without one. There is nothing to change in Settings yet.
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named(NONE_FOUND_HEADING),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Link).named("Get Claude Code, opens in your browser"),
            ))
            .expect(Expectation::Present(button(CONTINUE_WITHOUT_ONE)))
            .expect(Expectation::Absent(Query {
                id: Some("setup-tools-note".to_owned()),
                ..Query::role(RoleName::Native(gpui::Role::Note))
            }))
            // A first run can start from another Mac's Library instead, and says where the
            // file comes from.
            .expect(Expectation::Present(button("Import a Library file")))
            .expect(Expectation::Present(export_hint())),
        // With no harness, Setup skips the step that connects harnesses: the sources lead to
        // the Library, which says when the skills will reach a harness.
        after("no-harness-ready", 2)?
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("Your Library is ready"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Note)).named(NO_HARNESS_YET),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Native(gpui::Role::Status)).named("Adding your resources"),
            ))
            .expect(Expectation::Present(button("Open Library"))),
        // Importing another Mac's Library into the new one says how much came, and leaves only
        // that line: a second import into it could only be refused.
        Scenario::new(
            ScenarioRoute::Setup,
            "import-library-file",
            Seed::LibraryFile(LibraryFileSeed::ImportIntoNew),
        )?
        .act(Act::Click(button("Import a Library file")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Status))
                .named("Imported 11 skills from your other Mac."),
        ))
        .expect(Expectation::Absent(button("Import a Library file")))
        .expect(Expectation::Absent(export_hint())),
        // A Library that already has skills refuses it and says why.
        Scenario::new(
            ScenarioRoute::Setup,
            "import-library-file-refused",
            Seed::LibraryFile(LibraryFileSeed::ImportIntoFull),
        )?
        .act(Act::Click(button("Import a Library file")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Status))
                .named("This Library already has skills. Import into a new Library."),
        )),
        // With Claude Code installed, as on most Macs, the harnesses are followed by the name
        // Claude Code shows before each skill, with the cursor in its field.
        Scenario::new(
            ScenarioRoute::Setup,
            "plugin-name",
            Seed::ClaudeCodeInstalled,
        )?
        .act(continue_setup())
        .expect(Expectation::Focused(
            Query::role(RoleName::Textbox).named("Plugin name"),
        ))
        .expect(Expectation::Present(button("Back")))
        .expect(Expectation::Present(button("Set up later"))),
        // A new person who already keeps skills in Claude Code: once the choices are saved,
        // Setup adds them to the new Library and offers one to try.
        Scenario::new(
            ScenarioRoute::Setup,
            "existing-skills",
            Seed::ClaudeCodeSkills,
        )?
        .act(continue_setup())
        .act(continue_setup())
        .act(continue_setup())
        .act(continue_setup())
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Status))
                .named("2 skills, agents and commands, shared with Claude Code"),
        ))
        .expect(Expectation::Present(Query::name(
            "Try it in Claude Code: type /kitling:deploy",
        ))),
        // Claude Code is not installed, so no plugin name is asked: Continue goes from the
        // harnesses to the sources, which every Setup asks for. With no harness there was
        // nothing to choose, so the step claims no saved choices.
        after("sources", 1)?
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named(FIELD_LABEL),
            ))
            .expect(Expectation::Absent(Query::name(CHOICES_SAVED)))
            .expect(Expectation::Absent(button("Set up later"))),
        // A source that could not be added (the sandbox has no git) can be removed from the
        // list.
        after("source-failed", 1)?
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named(FIELD_LABEL),
                text: "github.com/acme/missing".to_owned(),
            })
            .act(Act::Click(button("Add")))
            .expect(Expectation::Present(button(&remove_label("acme/missing")))),
        // A plugin name Claude Code could not use is refused as it is typed, under the field.
        Scenario::new(
            ScenarioRoute::Setup,
            "plugin-name-invalid",
            Seed::ClaudeCodeInstalled,
        )?
        .act(continue_setup())
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Plugin name"),
            text: " Bad".to_owned(),
        })
        .expect(Expectation::Present(Query {
            id: Some("setup-save-error".to_owned()),
            ..Query::name(NOT_PLAIN)
        })),
        // Moving Claude Code's plugins into Kitling, when one couldn't move (the sandbox has no
        // git), says so on the Move into Kitling row, with each failure behind Show details and
        // Try again for it.
        Scenario::new(
            ScenarioRoute::Setup,
            "move-summary",
            Seed::ClaudeCodePlugins,
        )?
        .act(continue_setup())
        .act(continue_setup())
        .act(Act::Click(button(MOVE_INTO_KITLING)))
        .act(Act::Click(Query {
            id: Some("plugin-picker-add".to_owned()),
            ..Query::role(RoleName::Button)
        }))
        .act(Act::Click(button("Show details")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Group)).named("Couldn't move"),
        ))
        .expect(Expectation::Present(button(
            "Try the 1 that couldn't move again",
        ))),
        // A move that replaced one of the person's own skills offers Undo replace as the Move
        // into Kitling row's action; undoing puts the skill back, and the row says so in place
        // of the button.
        Scenario::new(
            ScenarioRoute::Setup,
            "move-undo-replace",
            Seed::MoveReplacedSkill,
        )?
        .act(continue_setup())
        .act(continue_setup())
        .act(Act::Click(button(UNDO_REPLACE)))
        .expect(Expectation::Present(Query::name(
            "Moved 1 plugin · your Code Review is back",
        )))
        .expect(Expectation::Absent(button(UNDO_REPLACE))),
        // A move of eight plugins asks everything once: one sheet with a section per plugin
        // that asks (headed by its name), the skill two plugins bring asked once, and one line
        // for the four that ask nothing, at the end. The sections scroll; Cancel and Add stay
        // below them.
        Scenario::new(
            ScenarioRoute::Setup,
            "move-batched-review",
            Seed::MoveBatchedReview,
        )?
        .expect(Expectation::Present(Query::name("Add 8 plugins")))
        .expect(Expectation::Present(Query::name(
            "More than one plugin brings this name",
        )))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Heading)).named("review-kit"),
        ))
        .expect(Expectation::Present(button("Cancel")))
        .expect(Expectation::Present(button("Add"))),
        // After the sources, the last optional step can no longer be put off once the choices
        // are saved. It connects the chosen harnesses, so it needs one: Claude Code here.
        Scenario::new(ScenarioRoute::Setup, "agents", Seed::ClaudeCodeInstalled)?
            .act(continue_setup())
            .act(continue_setup())
            .act(continue_setup())
            .expect(Expectation::Absent(
                Query::role(RoleName::Textbox).named("Plugin name"),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Textbox).named(FIELD_LABEL),
            ))
            .expect(Expectation::Present(button("Back")))
            .expect(Expectation::Absent(button("Set up later")))
            // A first run has no Done: only a rerun can be left early.
            .expect(Expectation::Absent(button("Done")))
            // The sandbox build has no command-line tool: one plain line, no rows to connect.
            .expect(Expectation::Present(Query {
                id: Some("setup-no-cli".to_owned()),
                ..Query::name(CLI_NOT_INCLUDED)
            })),
    ])
}
