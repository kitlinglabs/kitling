//! Verify scenarios for the Settings route (docs/agent-verification.md). The sandbox has no AI
//! harness installed and no account signed in.

use crate::routes::evals::eval_setup::NEW_EVALS_RUN_ON;
use crate::routes::library::library_session_controller::one_click::UNDO_REPLACE;
use crate::routes::paged_query_collection::TRY_AGAIN;
use crate::routes::settings::agent_setup_view::SHOW_SETUP_COMMAND;
use crate::routes::settings::agents_settings::{
    AGENT_EVALS_LABEL, AGENT_TRANSCRIPTS_LABEL, CLI_NOT_INCLUDED, DOLLARS_PER_DAY, DOLLARS_PER_RUN,
    KITLING_SKILL_LABEL, TOKENS_PER_DAY, TOKENS_PER_RUN, TOKENS_PROBLEM,
};
use crate::routes::settings::evals_settings;
use crate::routes::settings::harnesses_view::NONE_FOUND_NOTE;
use crate::verify::scenario::{LIBRARY_FIXTURE, LibraryFileSeed, Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

fn fixture() -> Seed {
    Seed::Fixture(LIBRARY_FIXTURE.to_owned())
}

fn button(name: &str) -> Query {
    Query::role(RoleName::Button).named(name)
}

fn heading(name: &str) -> Query {
    Query::role(RoleName::Heading).named(name)
}

/// Setup's Continue, by its id: its name follows the step.
fn continue_setup() -> Act {
    Act::Click(Query {
        id: Some("setup-continue".to_owned()),
        ..Query::role(RoleName::Button)
    })
}

/// A scenario on the Settings page named `page`, opened from the Settings sidebar.
fn page(state: &str, page: &str) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Settings, state, fixture())?.act(Act::Click(button(page))))
}

/// Add and Skip on the seeded source's two new skills, by their names.
const NEW_SKILLS_ADD: &str = "Add 2 new skills in acme/team-plugins";
const NEW_SKILLS_SKIP: &str = "Skip 2 new skills in acme/team-plugins";

/// The status line under Export Library and Import Library, by what it says.
fn library_file_status(text: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::Status)).named(text)
}

/// General's Library panel after `act` on a frame seeded with `seed`'s Library file.
fn library_file(
    state: &str,
    seed: LibraryFileSeed,
    button_name: &str,
    status: &str,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Settings, state, Seed::LibraryFile(seed))?
            .act(Act::Click(button(button_name)))
            .expect(Expectation::Present(library_file_status(status))),
    )
}

/// The Settings route's scenarios.
#[expect(clippy::too_many_lines, reason = "one flat list of scenarios")]
pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // Moving the Library: Export and Import, with nothing said until one runs.
        Scenario::new(ScenarioRoute::Settings, "library-file", fixture())?
            .expect(Expectation::Present(button("Export Library")))
            .expect(Expectation::Present(button("Import Library")))
            .expect(Expectation::Absent(Query {
                id: Some("library-file-status".to_owned()),
                ..Query::role(RoleName::Native(gpui::Role::Status))
            })),
        library_file(
            "library-file-exported",
            LibraryFileSeed::Export,
            "Export Library",
            "Saved your Library to “Moved.kitling-library”. Import it on the other Mac.",
        )?,
        library_file(
            "library-file-export-refused",
            LibraryFileSeed::ExportInsideLibrary,
            "Export Library",
            "Save the Library file outside the Library's own folder.",
        )?,
        library_file(
            "library-file-imported",
            LibraryFileSeed::ImportIntoNew,
            "Import Library",
            "Imported 11 skills.",
        )?,
        library_file(
            "library-file-import-refused",
            LibraryFileSeed::ImportIntoFull,
            "Import Library",
            "This Library already has skills. Import into a new Library.",
        )?,
        // General with an open Library: its location can be revealed and copied.
        Scenario::new(ScenarioRoute::Settings, "general", fixture())?
            .expect(Expectation::Present(button("Show in Finder")))
            .expect(Expectation::Present(button("Copy path")))
            .expect(Expectation::Present(button("Run setup again")))
            .expect(Expectation::Present(button("Clear history")))
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named("Open at login"),
            ))
            // The page and each section are headings; the sidebar marks the page.
            .expect(Expectation::Present(heading("General")))
            .expect(Expectation::Present(heading("Library")))
            .expect(Expectation::Present(heading("Startup")))
            .expect(Expectation::Selected(button("General")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status)).named("Watching folder"),
            )),
        // Setup run again from Settings can be left before anything is saved: Cancel, where a
        // first run offers Set up later. The sandbox has no harness, so its first step says so.
        Scenario::new(ScenarioRoute::Settings, "setup-again", fixture())?
            .act(Act::Click(button("Run setup again")))
            .expect(Expectation::Present(button("Cancel")))
            .expect(Expectation::Absent(button("Set up later")))
            .expect(Expectation::Present(heading(
                crate::routes::setup::setup_view::NONE_FOUND_HEADING,
            ))),
        // Cancel returns to where Setup was opened.
        Scenario::new(ScenarioRoute::Settings, "setup-again-cancel", fixture())?
            .act(Act::Click(button("Run setup again")))
            .act(Act::Click(button("Cancel")))
            .expect(Expectation::Selected(button("General")))
            .expect(Expectation::Present(button("Run setup again")))
            // Settings still leaves for where it was opened from, not for Setup.
            .expect(Expectation::Present(button(
                "Back to Library from Settings",
            ))),
        // Opened again, Setup asks for sources (a first run leaves them to Add from Git): one
        // address field with its Add. Past the saved choices, the optional steps can be left
        // with Done. The sandbox has no Claude Code, so no plugin name step comes first.
        Scenario::new(ScenarioRoute::Settings, "setup-again-sources", fixture())?
            .act(Act::Click(button("Run setup again")))
            .act(continue_setup())
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Repository or marketplace address"),
            ))
            .expect(Expectation::Present(button("Add")))
            .expect(Expectation::Present(button("Done")))
            .expect(Expectation::Absent(button("Cancel"))),
        // Moving Claude Code's plugins into Kitling from Settings, when one couldn't move (the
        // sandbox has no git), ends in one summary sheet naming each failure, with Close and Try
        // again for only those.
        Scenario::new(
            ScenarioRoute::Settings,
            "move-summary",
            Seed::ClaudeCodePlugins,
        )?
        .act(Act::Click(button("Harnesses")))
        .act(Act::Click(button("Move into Kitling")))
        .act(Act::Click(Query {
            id: Some("plugin-picker-add".to_owned()),
            ..Query::role(RoleName::Button)
        }))
        .expect(Expectation::Present(Query::name(
            "Moved 0 of 1 · 1 couldn't move",
        )))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Group)).named("Couldn't come over"),
        ))
        .expect(Expectation::Present(button("Close")))
        .expect(Expectation::Present(Query {
            id: Some("queue-summary-retry".to_owned()),
            ..Query::role(RoleName::Button)
        })),
        // A move that replaced one of the person's own skills, and where one plugin couldn't
        // move, ends in the summary sheet with Undo replace beside Close and Try again.
        Scenario::new(
            ScenarioRoute::Settings,
            "move-summary-undo",
            Seed::MoveReplacedSkill,
        )?
        .expect(Expectation::Present(Query::name(
            "Moved 1 of 2 · 1 couldn't move · Code Review replaced",
        )))
        .expect(Expectation::Present(button(UNDO_REPLACE)))
        .expect(Expectation::Present(button("Close"))),
        // Clearing usage history asks first, in the window. Only the question's own buttons are
        // in reach while it is open, not the page's Clear history behind it.
        Scenario::new(ScenarioRoute::Settings, "clear-history", fixture())?
            .act(Act::Click(button("Clear history")))
            .expect(Expectation::Present(button("Cancel")))
            .expect(Expectation::Count {
                query: button("Clear history"),
                count: 1,
            }),
        // A check that skipped a broken link in Pi's folder says how many and where, with the
        // folder to fix it in.
        Scenario::new(
            ScenarioRoute::Settings,
            "harnesses-broken-links",
            Seed::BrokenLinks,
        )?
        .act(Act::Click(button("Harnesses")))
        .expect(Expectation::Present(Query::name(
            "1 broken link in ~/.pi/agent/skills",
        )))
        .expect(Expectation::Present(
            Query::role(RoleName::Link)
                .named("Show in Finder: 1 broken link in ~/.pi/agent/skills"),
        )),
        // Every supported harness has a switch and its instructions, and the plugin name can
        // be changed.
        page("harnesses", "Harnesses")?
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Plugin name"),
            ))
            .expect(Expectation::Present(heading("Harnesses")))
            .expect(Expectation::Present(heading("Claude Code plugin")))
            .expect(Expectation::Selected(button("Harnesses")))
            // Nothing is installed in the sandbox, so no row offers a switch or instructions it
            // could not act on: each offers its maker's install page, and that none is on this
            // Mac is said once, above the list.
            .expect(Expectation::Absent(
                Query::role(RoleName::Switch).named("Use Claude Code"),
            ))
            .expect(Expectation::Absent(button("Instructions for Claude Code")))
            .expect(Expectation::Present(
                Query::role(RoleName::Link).named("Get Claude Code, opens in your browser"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Native(gpui::Role::Note)).named(NONE_FOUND_NOTE),
                count: 1,
            })
            // Save acts only once the name changes; until then it says it cannot.
            .expect(Expectation::Disabled(button("Save"))),
        // Agent access: the write policy and how to connect each harness.
        page("agents", "Agent access")?
            // The page title is not repeated by a section.
            .expect(Expectation::Count {
                query: heading("Agent access"),
                count: 1,
            })
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named("Agents can change skills"),
            ))
            // Running evals is off until the user turns it on; its transcript switch and budget
            // stay out of the way until then.
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named(AGENT_EVALS_LABEL),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Switch).named(AGENT_TRANSCRIPTS_LABEL),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Textbox).named(TOKENS_PER_RUN),
            ))
            .expect(Expectation::Absent(heading("Eval budget")))
            // Every built-in harness that can run MCP servers can be chosen.
            .expect(Expectation::Present(
                Query::role(RoleName::Radio).named("Claude Code"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Radio).named("Codex"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Radio).named("Cursor"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Radio).named("OpenCode"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Radio).named("Pi"),
            ))
            // The sandbox build has no command-line tool: connecting says so, once, and points
            // at no install that cannot happen, nor at a command that cannot run. The tool's own
            // section is not shown; Check again still picks up a tool installed another way.
            .expect(Expectation::Absent(button("Copy command")))
            .expect(Expectation::Absent(Query::name("Run this in Terminal:")))
            .expect(Expectation::Present(button("Check again")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status)).named(CLI_NOT_INCLUDED),
            ))
            .expect(Expectation::Absent(heading("Command-line tool")))
            .expect(Expectation::Absent(Query::name(
                "Not included in this build of Kitling",
            )))
            .expect(Expectation::Absent(Query::name(
                "Install the command-line tool above first: the server runs through it.",
            ))),
        // A connected harness needs no setup: the command to run is behind a closed
        // disclosure, not shown as a step to take.
        Scenario::new(
            ScenarioRoute::Settings,
            "agents-connected",
            Seed::AgentConnected,
        )?
        .act(Act::Click(button("Agent access")))
        .expect(Expectation::Absent(Query::name("Run this in Terminal:")))
        .expect(Expectation::Absent(button("Copy command")))
        .expect(Expectation::Present(button(SHOW_SETUP_COMMAND))),
        // Turning on "Agents can run evals" shows the transcript switch, off, and the budget
        // per run and per day, each in tokens and optional dollars.
        page("agents-evals-on", "Agent access")?
            .act(Act::Click(
                Query::role(RoleName::Switch).named(AGENT_EVALS_LABEL),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named(AGENT_TRANSCRIPTS_LABEL),
            ))
            .expect(Expectation::Present(heading("Eval budget")))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named(TOKENS_PER_RUN),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named(DOLLARS_PER_RUN),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named(TOKENS_PER_DAY),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named(DOLLARS_PER_DAY),
            )),
        // Turning the Kitling skill on adds it to the Library without an error; the switch
        // stays where the user can turn it off again. Last on the page, below a compact
        // window's fold.
        page("agents-kitling-skill-on", "Agent access")?
            .only_at(gpui_verify::scenario::WidthClass::Regular)
            .act(Act::Click(
                Query::role(RoleName::Switch).named(KITLING_SKILL_LABEL),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named(KITLING_SKILL_LABEL),
            ))
            .expect(Expectation::Never(Query {
                id: Some("kitling-skill-error-notice".to_owned()),
                ..Query::default()
            })),
        // Under the budget, what agents' eval runs spent today against the daily budget.
        Scenario::new(ScenarioRoute::Settings, "agents-spend", Seed::AgentEvals)?
            .act(Act::Click(button("Agent access")))
            .act(Act::Click(
                Query::role(RoleName::Switch).named(AGENT_EVALS_LABEL),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status))
                    .named("Used today: 1.2M of 10M tokens"),
            )),
        // Settings › Evals (E13): what new evals run on (the seeded setup: Claude Code on
        // haiku, Codex unticked with no model menu), drafting and judging, and Runs.
        page("evals", "Evals")?
            .expect(Expectation::Present(heading(NEW_EVALS_RUN_ON)))
            .expect(Expectation::Present(
                Query::role(RoleName::Checkbox).named("Claude Code"),
            ))
            .expect(Expectation::Present(button("Model for Claude Code")))
            .expect(Expectation::Absent(button("Model for Codex")))
            .expect(Expectation::Present(heading("Drafting and judging")))
            .expect(Expectation::Present(heading(evals_settings::RUNS)))
            .expect(Expectation::Present(button(evals_settings::TRIALS_AT_ONCE)))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named(evals_settings::TOKEN_BUDGET),
            )),
        // A token budget that doesn't read says why under its row and isn't saved.
        page("evals-budget-invalid", "Evals")?
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named(evals_settings::TOKEN_BUDGET),
                text: "lots".to_owned(),
            })
            .act(Act::keys("enter"))
            .expect(Expectation::Present(Query::name(
                evals_settings::BUDGET_PROBLEM,
            ))),
        // A budget that isn't a number says why under its row and isn't saved.
        page("agents-budget-invalid", "Agent access")?
            .act(Act::Click(
                Query::role(RoleName::Switch).named(AGENT_EVALS_LABEL),
            ))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named(TOKENS_PER_DAY),
                text: "lots".to_owned(),
            })
            .act(Act::keys("enter"))
            .expect(Expectation::Present(Query::name(TOKENS_PROBLEM))),
        // The Library's first status check (its refresh) fails: Harnesses says it couldn't
        // load, with Try again, instead of a loading panel that never ends.
        page("harnesses-load-failed", "Harnesses")?
            .fault(ReadFault::new(OperationKind::Refresh, FaultAnswer::Fail))
            .expect(Expectation::Present(Query {
                id: Some("harness-settings-load-error".to_owned()),
                ..Query::role(RoleName::Native(gpui::Role::Alert))
            }))
            .expect(Expectation::Present(button(TRY_AGAIN)))
            .expect(Expectation::Absent(Query {
                id: Some("harness-settings-loading".to_owned()),
                ..Query::default()
            })),
        // No sources yet: the empty list offers adding one.
        page("sources", "Sources")?
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named("Update automatically"),
            ))
            .expect(Expectation::Present(button("Add from Git"))),
        // A followed source whose check found skills it doesn't follow yet offers Add and
        // Skip on its row, never an Update that would change nothing.
        Scenario::new(
            ScenarioRoute::Settings,
            "sources-new-skills",
            Seed::Marketplace(crate::verify::scenario::MarketplaceSeed::NewSkills),
        )?
        .act(Act::Click(button("Sources")))
        .expect(Expectation::Present(button(NEW_SKILLS_ADD)))
        .expect(Expectation::Present(button(NEW_SKILLS_SKIP)))
        // Another source can be added beside the ones listed.
        .expect(Expectation::Present(button(
            crate::routes::library::add_from_git::ADD_TITLE,
        ))),
        // Skip answers them on this machine: they are not offered again.
        Scenario::new(
            ScenarioRoute::Settings,
            "sources-new-skills-skipped",
            Seed::Marketplace(crate::verify::scenario::MarketplaceSeed::NewSkills),
        )?
        .act(Act::Click(button("Sources")))
        .act(Act::Click(button(NEW_SKILLS_SKIP)))
        .expect(Expectation::Absent(button(NEW_SKILLS_ADD)))
        .expect(Expectation::Absent(button(NEW_SKILLS_SKIP))),
        // The theme is one choice of three.
        page("appearance", "Appearance")?.expect(Expectation::Count {
            query: Query::role(RoleName::Radio),
            count: 3,
        }),
        // Signed out, Account offers signing in.
        page("account", "Account")?.expect(Expectation::Present(button("Sign in"))),
        // About offers an update check and the CLI socket path to copy.
        page("about", "About")?
            .expect(Expectation::Present(button("Check now")))
            .expect(Expectation::Present(button("Copy path"))),
    ])
}
