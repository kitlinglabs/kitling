//! Verify scenarios for the Settings route (docs/agent-verification.md). The sandbox has no AI
//! harness installed and no account signed in.

use crate::routes::evals::eval_setup::NEW_EVALS_RUN_ON;
use crate::routes::paged_query_collection::TRY_AGAIN;
use crate::routes::settings::agent_setup_view::SHOW_SETUP_COMMAND;
use crate::routes::settings::agents_settings::{
    AGENT_EVALS_LABEL, AGENT_TRANSCRIPTS_LABEL, CLI_NOT_INCLUDED, DOLLARS_PER_DAY, DOLLARS_PER_RUN,
    KITLING_SKILL_LABEL, TOKENS_PER_DAY, TOKENS_PER_RUN, TOKENS_PROBLEM,
};
use crate::routes::settings::evals_settings;
use crate::routes::settings::harness_presenters::{
    ADD_A_HARNESS, ADD_HARNESS, ADVANCED, BRING_IN_PLUGINS, CHOOSE_PROMPT, EDIT, IN_EACH_PROJECT,
    NAME, NOT_INSTALLED, ON_THIS_MAC, ON_THIS_MAC_DETAIL, PROJECT_HINT, REMOVE, RESTART_NOW,
    SKILLS_FOLDER, YOUR_OWN, more_actions_label,
};
use crate::routes::settings::harnesses_view::NONE_FOUND_NOTE;
use crate::routes::settings::sources_settings::{COULDNT_READ, LOADING_SOURCES};
use crate::routes::setup::verify_scenarios::continue_setup;
use crate::verify::scenario::{LibraryFileSeed, Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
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

const NEW_SKILLS_ADD: &str = "Add 2 new skills in acme/team-plugins";
const NEW_SKILLS_SKIP: &str = "Skip 2 new skills in acme/team-plugins";

fn library_file(
    state: &str,
    seed: LibraryFileSeed,
    button_name: &str,
    status: &str,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Settings, state, Seed::LibraryFile(seed))?
            .act(Act::Click(Query::button(button_name)))
            .expect(Expectation::Present(Query::status(status))),
    )
}

#[expect(clippy::too_many_lines, reason = "one flat list of scenarios")]
pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let mut scenarios = vec![
        // Moving the Library: Export and Import, with nothing said until one runs.
        Scenario::new(ScenarioRoute::Settings, "library-file", Seed::fixture())?
            .expect(Expectation::Present(Query::button("Export Library")))
            .expect(Expectation::Present(Query::button("Import Library")))
            .expect(Expectation::Absent(
                Query::role(RoleName::Native(gpui::Role::Status)).with_id("library-file-status"),
            )),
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
        // General: the Library is kept on this Mac, with Show in Finder and no path to choose
        // or copy.
        Scenario::new(ScenarioRoute::Settings, "general", Seed::fixture())?
            .expect(Expectation::Present(Query::button("Show in Finder")))
            .expect(Expectation::Absent(Query::button("Copy path")))
            .expect(Expectation::Present(Query::button("Run setup again")))
            .expect(Expectation::Present(Query::button("Clear history")))
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named("Open at login"),
            ))
            // The page and each section are headings; the sidebar marks the page.
            .expect(Expectation::Present(Query::heading("General")))
            .expect(Expectation::Present(Query::heading("Library")))
            .expect(Expectation::Present(Query::heading("Startup")))
            .expect(Expectation::Selected(tree_item("General"))),
        // Setup run again from Settings can be left before anything is saved: Cancel, where a
        // first run offers Set up later. The sandbox has no harness, so its first step says so.
        Scenario::new(ScenarioRoute::Settings, "setup-again", Seed::fixture())?
            .act(Act::Click(Query::button("Run setup again")))
            .expect(Expectation::Present(Query::button("Cancel")))
            .expect(Expectation::Absent(Query::button("Set up later")))
            .expect(Expectation::Present(Query::heading(
                crate::routes::setup::setup_view::NONE_FOUND_HEADING,
            ))),
        // Cancel returns to where Setup was opened.
        Scenario::new(
            ScenarioRoute::Settings,
            "setup-again-cancel",
            Seed::fixture(),
        )?
        .act(Act::Click(Query::button("Run setup again")))
        .act(Act::Click(Query::button("Cancel")))
        .expect(Expectation::Selected(tree_item("General")))
        .expect(Expectation::Present(Query::button("Run setup again")))
        // Settings still leaves for where it was opened from, not for Setup.
        .expect(Expectation::Present(tree_item(
            "Back to Library from Settings",
        ))),
        // Opened again with a detected harness, Setup asks for sources: one address field with its
        // Add. Past the saved choices, the optional steps can be left with Done.
        Scenario::new(
            ScenarioRoute::Settings,
            "setup-again-sources",
            Seed::ClaudeCodeInstalled,
        )?
        .act(Act::Click(Query::button("Run setup again")))
        .act(continue_setup())
        .expect(Expectation::Focused(
            Query::role(RoleName::Textbox).named("Repository or marketplace address"),
        ))
        .expect(Expectation::Present(Query::button("Add")))
        .expect(Expectation::Present(Query::button("Done")))
        .expect(Expectation::Absent(Query::button("Cancel"))),
        // Claude Code's plugins are brought into the Library on their own: its row says how many
        // came over and how many stay in Claude Code, and that line opens to explain why with
        // plugins grouped by marketplace. There is nothing to move.
        Scenario::new(
            ScenarioRoute::Settings,
            "harness-plugins-adopted",
            Seed::ClaudeCodePlugins,
        )?
        // The Library's status and plugins are read as it opens.
        .act(Act::WaitMs(3_000))
        .act(Act::Click(tree_item("Harnesses")))
        .act(Act::Click(Query::button(
            "1 plugin in your Library · 1 stays in Claude Code",
        )))
        .expect(Expectation::Present(Query::name(
            "Only plugins from git repositories sync to your Library.",
        )))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::ListItem)).named("my-tools: scratchpad"),
        ))
        .expect(Expectation::Present(Query::button(
            "1 plugin in your Library · 1 stays in Claude Code",
        )))
        .expect(Expectation::Absent(Query::button("Move into Kitling"))),
        // A plugin brought in from Claude Code says on its source's row what it left out: the
        // member the person's own Code Review kept out, by name under its line, and the parts
        // that stay with Claude Code.
        Scenario::new(
            ScenarioRoute::Settings,
            "sources-harness-plugin",
            Seed::ClaudeCodePlugins,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(tree_item("Sources")))
        .act(Act::Click(Query::button("1 kept as yours")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::ListItem)).named("Code Review"),
        ))
        .expect(Expectation::Present(Query::name(
            "Won't come across: hooks, MCP servers",
        ))),
        // A source's row counts what it brought; the count opens the Library on it alone, its
        // filter named on a chip.
        Scenario::new(
            ScenarioRoute::Settings,
            "sources-show-members",
            Seed::ClaudeCodePlugins,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(tree_item("Sources")))
        .act(Act::Click(Query::button(
            "Show 1 skill from release-tools in the Library",
        )))
        .expect(Expectation::Present(Query::name(
            "Source is release-tools filter",
        )))
        .expect(Expectation::Present(Query::button("Remove source filter"))),
        // Remove on a source asks first, its three choices stacked inside the confirmation:
        // keep what it brought, delete it everywhere, or cancel.
        Scenario::new(
            ScenarioRoute::Settings,
            "sources-remove",
            Seed::ClaudeCodePlugins,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(tree_item("Sources")))
        .act(Act::Click(Query::button("Actions for release-tools")))
        .act(Act::Click(Query::role(RoleName::Menuitem).named("Remove…")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::AlertDialog)).named("Remove release-tools?"),
        ))
        .expect(Expectation::Present(Query::button("Keep it, stop updates")))
        .expect(Expectation::Present(Query::button("Delete it everywhere")))
        .expect(Expectation::Present(Query::button("Cancel"))),
        // Clearing usage history asks first, in the window. Only the question's own buttons are
        // in reach while it is open, not the page's Clear history behind it.
        Scenario::new(ScenarioRoute::Settings, "clear-history", Seed::fixture())?
            .act(Act::Click(Query::button("Clear history")))
            .expect(Expectation::Present(Query::button("Cancel")))
            .expect(Expectation::Count {
                query: Query::button("Clear history"),
                count: 1,
            }),
        // A check that skipped a broken link in Pi's folder says how many and where, with the
        // folder to fix it in.
        Scenario::new(
            ScenarioRoute::Settings,
            "harnesses-broken-links",
            Seed::BrokenLinks,
        )?
        .act(Act::Click(tree_item("Harnesses")))
        .expect(Expectation::Present(Query::name(
            "1 broken link in ~/.pi/agent/skills",
        )))
        .expect(Expectation::Present(Query::button(
            "Show in Finder: 1 broken link in ~/.pi/agent/skills",
        ))),
        // Every supported harness is listed. Nothing is installed in the sandbox, so On this Mac
        // is left out, every one is under Not installed, and no row offers a switch or
        // instructions it could not act on: each offers its maker's install page, and that none
        // is on this Mac is said once.
        page("harnesses", "Harnesses")?
            .expect(Expectation::Present(Query::heading("Harnesses")))
            .expect(Expectation::Absent(Query::heading(ON_THIS_MAC)))
            .expect(Expectation::Present(Query::heading(NOT_INSTALLED)))
            .expect(Expectation::Selected(tree_item("Harnesses")))
            .expect(Expectation::Absent(
                Query::role(RoleName::Switch).named("Use Claude Code"),
            ))
            .expect(Expectation::Absent(Query::button(
                "Instructions for Claude Code",
            )))
            .expect(Expectation::Present(
                Query::role(RoleName::Link).named("Get Claude Code, opens in your browser"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Native(gpui::Role::Note)).named(NONE_FOUND_NOTE),
                count: 1,
            }),
        // The plugin name sits under Advanced, below the harnesses: opened, it can be changed,
        // and Save acts only once it changes.
        page("harnesses-plugin-name", "Harnesses")?
            .act(Act::ScrollTo(Query::button(ADVANCED)))
            .act(Act::Click(Query::button(ADVANCED)))
            .act(Act::ScrollTo(
                Query::role(RoleName::Textbox).named("Plugin name"),
            ))
            .expect(Expectation::Present(Query::heading("Claude Code plugin")))
            .expect(Expectation::Disabled(Query::button("Save"))),
        // Advanced starts folded at the bottom of Harnesses, the plugin name out of the way, below
        // the switch that turns bringing in plugins off.
        page("harnesses-advanced-plugin-name", "Harnesses")?
            .act(Act::ScrollTo(Query::button(ADVANCED)))
            .expect(Expectation::Present(Query::button(ADVANCED)))
            .expect(Expectation::Absent(
                Query::role(RoleName::Textbox).named("Plugin name"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named(BRING_IN_PLUGINS),
            )),
        // Agent access: the write policy and how to connect each harness.
        page("agents", "Agent access")?
            // The page title is not repeated by a section.
            .expect(Expectation::Count {
                query: Query::heading("Agent access"),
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
            .expect(Expectation::Absent(Query::heading("Eval budget")))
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
            .expect(Expectation::Absent(Query::button("Copy command")))
            .expect(Expectation::Absent(Query::name("Run this in Terminal:")))
            .expect(Expectation::Present(Query::button("Check again")))
            .expect(Expectation::Present(Query::status(CLI_NOT_INCLUDED)))
            .expect(Expectation::Absent(Query::heading("Command-line tool")))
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
        .act(Act::Click(tree_item("Agent access")))
        // Every harness that can connect is a choice, so at compact width the status is below.
        .act(Act::ScrollTo(Query::button(SHOW_SETUP_COMMAND)))
        .expect(Expectation::Absent(Query::name("Run this in Terminal:")))
        .expect(Expectation::Absent(Query::button("Copy command")))
        .expect(Expectation::Present(Query::button(SHOW_SETUP_COMMAND))),
        // Turning on "Agents can run evals" shows the transcript switch, off, and the budget
        // per run and per day, each in tokens and optional dollars.
        page("agents-evals-on", "Agent access")?
            .act(Act::Click(
                Query::role(RoleName::Switch).named(AGENT_EVALS_LABEL),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named(AGENT_TRANSCRIPTS_LABEL),
            ))
            .expect(Expectation::Present(Query::heading("Eval budget")))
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
            .expect(Expectation::Never(Query::id("kitling-skill-error-notice"))),
        // Under the budget, what agents' eval runs spent today against the daily budget.
        Scenario::new(ScenarioRoute::Settings, "agents-spend", Seed::AgentEvals)?
            .act(Act::Click(tree_item("Agent access")))
            .act(Act::Click(
                Query::role(RoleName::Switch).named(AGENT_EVALS_LABEL),
            ))
            .expect(Expectation::Present(Query::status(
                "Used today: 1.2M of 10M tokens",
            ))),
        // Settings › Evals: what new evals run on (the seeded setup: Claude Code on
        // haiku, Codex unticked with no model menu), drafting and judging, and Runs.
        page("evals", "Evals")?
            .expect(Expectation::Present(Query::heading(NEW_EVALS_RUN_ON)))
            .expect(Expectation::Present(
                Query::role(RoleName::Checkbox).named("Claude Code"),
            ))
            .expect(Expectation::Present(Query::button("Model for Claude Code")))
            .expect(Expectation::Absent(Query::button("Model for Codex")))
            .expect(Expectation::Present(Query::button("Refresh AI harnesses")))
            .expect(Expectation::Present(Query::heading("Drafting and judging")))
            .expect(Expectation::Present(Query::heading(evals_settings::RUNS)))
            .expect(Expectation::Present(Query::button(
                evals_settings::TRIALS_AT_ONCE,
            )))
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
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Alert))
                    .with_id("harness-settings-load-error"),
            ))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Absent(Query::id("harness-settings-loading"))),
        // No sources yet: the empty list offers adding one.
        page("sources", "Sources")?
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named("Update automatically"),
            ))
            .expect(Expectation::Present(Query::button("Add from Git"))),
        // A followed source whose check found skills it doesn't follow yet offers Add and
        // Skip on its row, never an Update that would change nothing.
        Scenario::new(
            ScenarioRoute::Settings,
            "sources-new-skills",
            Seed::Marketplace(crate::verify::scenario::MarketplaceSeed::NewSkills),
        )?
        .act(Act::Click(tree_item("Sources")))
        .expect(Expectation::Present(Query::button(NEW_SKILLS_ADD)))
        .expect(Expectation::Present(Query::button(NEW_SKILLS_SKIP)))
        // Another source can be added beside the ones listed.
        .expect(Expectation::Present(Query::button(
            crate::routes::library::add_from_git::ADD_TITLE,
        ))),
        // Skip answers them on this machine: they are not offered again.
        Scenario::new(
            ScenarioRoute::Settings,
            "sources-new-skills-skipped",
            Seed::Marketplace(crate::verify::scenario::MarketplaceSeed::NewSkills),
        )?
        .act(Act::Click(tree_item("Sources")))
        .act(Act::Click(Query::button(NEW_SKILLS_SKIP)))
        .expect(Expectation::Absent(Query::button(NEW_SKILLS_ADD)))
        .expect(Expectation::Absent(Query::button(NEW_SKILLS_SKIP))),
        // The theme is one choice of three.
        page("appearance", "Appearance")?.expect(Expectation::Count {
            query: Query::role(RoleName::Radio),
            count: 3,
        }),
        // Signed out, Account offers signing in.
        page("account", "Account")?.expect(Expectation::Present(Query::button("Sign in"))),
        // About offers an update check and the CLI socket path to copy.
        page("about", "About")?
            .expect(Expectation::Present(Query::button("Check now")))
            // Troubleshooting is below Help, past the fold of a compact window.
            .act(Act::ScrollTo(Query::button("Copy path")))
            .expect(Expectation::Present(Query::button("Copy path"))),
    ];
    scenarios.extend(states()?);
    scenarios.extend(help()?);
    scenarios.extend(more_harnesses()?);
    scenarios.push(unread_plugins()?);
    Ok(scenarios)
}

/// Harnesses while the first status check runs, and Sources' loading and error states
/// (`read_upstream`, the sources list's read).
fn states() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let sources = |answer| ReadFault::new(OperationKind::ReadUpstream, answer);
    let failed = || Query::status(COULDNT_READ).with_id("sources-failed");
    Ok(vec![
        page("harnesses-loading", "Harnesses")?
            .fault(ReadFault::new(OperationKind::Refresh, FaultAnswer::Hold))
            .expect(Expectation::Present(Query::id("harness-settings-loading")))
            .expect(Expectation::Absent(Query::id(
                "harness-settings-load-error",
            ))),
        page("sources-loading", "Sources")?
            .fault(sources(FaultAnswer::Hold))
            .expect(Expectation::Present(
                Query::status(LOADING_SOURCES).with_id("sources-loading"),
            ))
            .expect(Expectation::Absent(failed()))
            .expect(Expectation::Absent(Query::id("sources-empty-text"))),
        // The first read fails: the failure and its retry, never "No sources yet".
        page("sources-load-failed", "Sources")?
            .fault(sources(FaultAnswer::Fail))
            .expect(Expectation::Present(Query::heading(COULDNT_READ)))
            .expect(Expectation::Present(Query::id("sources-failed")))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Absent(Query::id("sources-empty-text"))),
        // A busy Library is retried quietly until it answers (the fixture has no sources).
        page("sources-busy-recovers", "Sources")?
            .fault(sources(FaultAnswer::Busy).times(3))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(Query::id("sources-empty-text")))
            .expect(Expectation::Never(failed()))
            .expect(Expectation::Never(Query::button(TRY_AGAIN))),
        // Skip changes the source, and the re-read after it fails: its row stays.
        Scenario::new(
            ScenarioRoute::Settings,
            "sources-refresh-failed",
            Seed::Marketplace(crate::verify::scenario::MarketplaceSeed::NewSkills),
        )?
        .fault(sources(FaultAnswer::Fail).after_rows())
        .act(Act::Click(tree_item("Sources")))
        .act(Act::Click(Query::button(NEW_SKILLS_SKIP)))
        .expect(Expectation::Present(failed()))
        .expect(Expectation::Present(Query::button(TRY_AGAIN)))
        .expect(Expectation::Present(Query::button(NEW_SKILLS_ADD))),
    ])
}

fn help() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::settings::help_presenters::{
        COPY_REPORT, HIDE_DIAGNOSTICS, HIDE_LOG_LINES, OPEN_GITHUB_ISSUE, PREVIEW_DIAGNOSTICS,
        PUBLIC_NOTE, REPORT_A_PROBLEM, SAVE_LOGS, SAVED_TO_DOWNLOADS, SHOW_IN_FINDER,
        SHOW_LOG_LINES, whats_new_title,
    };
    use crate::routes::settings::whats_new::VERSION;
    use crate::verify::scenario::HelpSeed;
    let about = |state: &str| -> Result<Scenario, InvalidScenarioId> {
        Ok(
            Scenario::new(ScenarioRoute::Settings, state, Seed::Help(HelpSeed::Logs))?
                .act(Act::Click(tree_item("About"))),
        )
    };
    let sheet = || Query::role(RoleName::Native(gpui::Role::Dialog)).named(REPORT_A_PROBLEM);
    Ok(vec![
        // What's new, Report a problem and Save logs, above Troubleshooting.
        about("about-help")?
            .expect(Expectation::Present(Query::button(format!(
                "Show {}",
                whats_new_title(VERSION)
            ))))
            .expect(Expectation::Present(Query::button(REPORT_A_PROBLEM)))
            .expect(Expectation::Present(Query::button(SAVE_LOGS)))
            .expect(Expectation::Present(Query::heading("Help"))),
        // What goes with the report is one row, with Preview; opened from Help, no pill.
        about("report-problem")?
            .act(Act::Click(Query::button(REPORT_A_PROBLEM)))
            .expect(Expectation::Present(sheet()))
            .expect(Expectation::Present(Query::button(OPEN_GITHUB_ISSUE)))
            .expect(Expectation::Present(Query::button(COPY_REPORT)))
            .expect(Expectation::Present(Query::button(PREVIEW_DIAGNOSTICS)))
            .expect(Expectation::Absent(Query::id("report-diagnostics")))
            .expect(Expectation::Absent(Query::id("report-trigger")))
            .expect(Expectation::Present(Query::button(SHOW_LOG_LINES)))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Note)).named(PUBLIC_NOTE),
            )),
        // Preview shows every diagnostics line.
        about("report-problem-diagnostics-shown")?
            .act(Act::Click(Query::button(REPORT_A_PROBLEM)))
            .act(Act::Click(Query::button(PREVIEW_DIAGNOSTICS)))
            .expect(Expectation::Present(Query::button(HIDE_DIAGNOSTICS)))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).with_id("report-diagnostics"),
            )),
        // Show expands the log lines, redacted.
        about("report-problem-logs-shown")?
            .act(Act::Click(Query::button(REPORT_A_PROBLEM)))
            .act(Act::Click(Query::button(SHOW_LOG_LINES)))
            .expect(Expectation::Present(Query::button(HIDE_LOG_LINES)))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).with_id("report-log-lines"),
            )),
        // Before the first release the feed has nothing published: a check says so calmly, as a
        // status rather than an alert, and Check now stays offered.
        Scenario::new(
            ScenarioRoute::Settings,
            "about-release-feed-not-published",
            Seed::Help(HelpSeed::ReleaseFeedNotPublished),
        )?
        .act(Act::Click(tree_item("About")))
        .act(Act::Click(Query::button("Check now")))
        .act(Act::WaitMs(300))
        .expect(Expectation::Present(Query::status(
            "Updates will be available after the first release.",
        )))
        .expect(Expectation::Present(Query::button("Check now"))),
        // Save logs writes the zip to the sandbox's Downloads and says so.
        about("logs-saved")?
            .act(Act::Click(Query::button(SAVE_LOGS)))
            .expect(Expectation::Present(Query::status(SAVED_TO_DOWNLOADS)))
            .expect(Expectation::Present(Query::button(SHOW_IN_FINDER))),
    ])
}

fn harnesses_page(state: &str, seed: Seed) -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Settings, state, seed)?
            .act(Act::Click(tree_item("Harnesses"))),
    )
}

fn field(name: &str) -> Query {
    Query::role(RoleName::Textbox).named(name)
}

fn folder_status(text: &str) -> Query {
    Query::status(text).with_id("add-harness-folder-status")
}

fn sheet() -> Query {
    Query::role(RoleName::Native(gpui::Role::Dialog)).named(ADD_A_HARNESS)
}

fn save_harness() -> Act {
    Act::Click(Query::role(RoleName::Button).with_id("add-harness-save"))
}

fn add_harness(
    state: &str,
    seed: Seed,
    name: &str,
    folder: &str,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(harnesses_page(state, seed)?
        .act(Act::ScrollTo(Query::button(ADD_HARNESS)))
        .act(Act::Click(Query::button(ADD_HARNESS)))
        .act(Act::Type {
            target: field(NAME),
            text: name.to_owned(),
        })
        .act(Act::Type {
            target: field(SKILLS_FOLDER),
            text: folder.to_owned(),
        })
        .act(Act::WaitMs(500)))
}

/// Pi has packages whose skills Kitling can't read yet: its row says how many, so the person
/// knows Delete and Turn off don't reach them.
fn unread_plugins() -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(
        ScenarioRoute::Settings,
        "harnesses-unread-plugins",
        Seed::PiPackages,
    )?
    .act(Act::WaitMs(3_000))
    .act(Act::Click(tree_item("Harnesses")))
    .expect(Expectation::Present(
        Query::role(RoleName::Native(gpui::Role::Note))
            .named("2 packages · Kitling can't see the skills they add yet"),
    )))
}

fn more_harnesses() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let use_gemini = Query::role(RoleName::Switch).named("Use Gemini CLI");
    let note = |line: &str| Query::role(RoleName::Native(gpui::Role::Note)).named(line);
    let get = |harness: &str| {
        Query::role(RoleName::Link).named(format!("Get {harness}, opens in your browser"))
    };
    Ok(vec![
        // Two groups by installation, then the person's own. Gemini CLI and GitHub Copilot are
        // on this Mac: each has the same switch as the full harnesses, off until turned on, and
        // says it gets only Skills. Every harness not installed offers its maker's page, none
        // hidden.
        harnesses_page("harnesses-more", Seed::MoreHarnesses)?
            .expect(Expectation::Present(Query::heading(ON_THIS_MAC)))
            .expect(Expectation::Present(Query::name(ON_THIS_MAC_DETAIL)))
            .expect(Expectation::Present(use_gemini.clone()))
            .expect(Expectation::Present(
                Query::role(RoleName::Switch).named("Use GitHub Copilot"),
            ))
            .expect(Expectation::Absent(Query::button("Turn on Gemini CLI")))
            .expect(Expectation::Present(Query::heading(NOT_INSTALLED)))
            .expect(Expectation::Absent(get("Gemini CLI"))),
        harnesses_page("harnesses-more-not-installed", Seed::MoreHarnesses)?
            .act(Act::ScrollTo(Query::button(ADD_HARNESS)))
            .expect(Expectation::Present(Query::heading(YOUR_OWN)))
            .expect(Expectation::Present(get("Cline")))
            .expect(Expectation::Present(get("Amp")))
            .expect(Expectation::Absent(get("Gemini CLI"))),
        // The switch is the only way a skills-only harness starts getting skills.
        harnesses_page("harnesses-turned-on", Seed::MoreHarnesses)?
            .act(Act::Click(use_gemini.clone()))
            .expect(Expectation::Present(Query::name(
                "Gemini CLI enabled. Library Resources will stay available there.",
            ))),
        // With Codex on, Kitling writes ~/.agents/skills, which both skills-only harnesses also
        // read: one turned on says so; one still off says turning it on manages it directly.
        harnesses_page("harnesses-shared-folder-on", Seed::SharedCodexFolder)?
            .act(Act::Click(use_gemini))
            .expect(Expectation::Present(note(
                "Also reads ~/.agents/skills (shared with Codex).",
            )))
            .expect(Expectation::Present(note(
                "Reads ~/.agents/skills (shared with Codex) — toggle on to manage directly.",
            ))),
        // The sheet: three fields, Choose, and where it saves once the name makes a file name.
        harnesses_page("add-harness", Seed::MoreHarnesses)?
            .act(Act::ScrollTo(Query::button(ADD_HARNESS)))
            .act(Act::Click(Query::button(ADD_HARNESS)))
            .act(Act::Type {
                target: field(NAME),
                text: "Hermes".to_owned(),
            })
            .expect(Expectation::Present(sheet()))
            .expect(Expectation::Present(field(SKILLS_FOLDER)))
            .expect(Expectation::Present(field(IN_EACH_PROJECT)))
            .expect(Expectation::Present(Query::button(CHOOSE_PROMPT)))
            .expect(Expectation::Present(Query::name(PROJECT_HINT)))
            .expect(Expectation::Present(Query::name(
                "Saved as harnesses/hermes.toml",
            ))),
        // The folder is read once typing pauses, and what it holds is said under it.
        add_harness(
            "add-harness-found",
            Seed::MoreHarnesses,
            "Hermes",
            "~/.hermes/skills",
        )?
        .expect(Expectation::Present(folder_status(
            "Found 4 skills there. Kitling adds them to your Library, then sends your skills \
             there.",
        ))),
        // Another harness's folder: that app already gets the skills through it. Add harness
        // stays pressable and the sheet stays open with the problem under the folder.
        add_harness(
            "add-harness-taken-folder",
            Seed::MoreHarnesses,
            "Hermes",
            "~/.agents/skills",
        )?
        .act(save_harness())
        .expect(Expectation::Present(folder_status(
            "Codex already uses ~/.agents/skills, so this app gets your skills through Codex.",
        )))
        .expect(Expectation::Present(sheet())),
        // Add harness saves the spec; the new row waits for a restart.
        add_harness(
            "harnesses-added",
            Seed::MoreHarnesses,
            "Hermes",
            "~/.hermes/skills",
        )?
        .act(save_harness())
        .expect(Expectation::Absent(sheet()))
        .act(Act::ScrollTo(Query::button(RESTART_NOW)))
        .expect(Expectation::Present(Query::button(more_actions_label(
            "Hermes",
        ))))
        .expect(Expectation::Present(Query::button(RESTART_NOW))),
        // One the person added: where it reads skills, and ⋯ with Edit and Remove.
        harnesses_page("harnesses-custom", Seed::CustomHarness)?
            .act(Act::ScrollTo(Query::button(more_actions_label("Hermes"))))
            .act(Act::Click(Query::button(more_actions_label("Hermes"))))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named(EDIT),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named(REMOVE),
            )),
    ])
}
