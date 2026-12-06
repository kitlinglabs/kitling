//! Verify scenarios for the Evals route (docs/agent-verification.md). The fixture Library
//! records one run each for Code Review (every test passes), Commit Message (some fail), SQL
//! Review (no trial finished) and API Design (interrupted at 7 of 13 trials), so the list has a
//! Needs you and a Scored group; Test Plan and Release Notes have neither an eval nor runs, so
//! Add eval offers them.

use crate::routes::evals::evals_presenters::LOADING;
use crate::routes::paged_query_collection::{REFRESH_FAILED, TRY_AGAIN};
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

fn native(role: gpui::Role, name: &str) -> Query {
    Query::role(RoleName::Native(role)).named(name)
}

fn option(name: &str) -> Query {
    Query::role(RoleName::Option).named(name)
}

fn effort(name: &str) -> Query {
    Query::role(RoleName::Radio).named(name)
}

fn skill(name: &str) -> Query {
    native(gpui::Role::ListBoxOption, name)
}

fn test_plan_sheet(id: &str) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Evals, id, Seed::fixture())?
        .act(Act::Click(Query::button("Add eval")))
        .act(Act::Click(skill("Test Plan"))))
}

/// The page's loading, error, and busy states, reached by faulting the overview read, which is
/// named for its first command (`read_eval_skills`). The window's runs read the overview too, so
/// a fault covers every opening read or none, never one by its position.
fn states() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let overview = |answer| ReadFault::new(OperationKind::ReadEvalSkills, answer);
    let load_error = || Query::id("evals-error");
    let card = || Query::role(RoleName::Native(gpui::Role::Region)).with_id("evals-inspector");
    let refresh = || Act::keys("cmd-1 cmd-6");
    Ok(vec![
        // A read that never answers: the loading panel, and nothing else.
        Scenario::new(ScenarioRoute::Evals, "loading", Seed::fixture())?
            .fault(overview(FaultAnswer::Hold))
            .expect(Expectation::Present(
                Query::status(LOADING).with_id("evals-loading"),
            ))
            .expect(Expectation::Absent(load_error()))
            .expect(Expectation::Absent(Query::id("evals-no-tests"))),
        // The first read fails: the error and its retry, never the empty state.
        Scenario::new(ScenarioRoute::Evals, "load-failed", Seed::fixture())?
            .fault(overview(FaultAnswer::Fail))
            .expect(Expectation::Present(load_error()))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Absent(Query::id("evals-loading")))
            .expect(Expectation::Absent(Query::id("evals-no-tests"))),
        // A re-read fails after the page showed: the results stay, with "Couldn’t refresh" and
        // Try again above them. The first four reads (every opening read) answer; each return to
        // the page reads again.
        Scenario::new(ScenarioRoute::Evals, "refresh-failed", Seed::fixture())?
            .fault(overview(FaultAnswer::Fail).after(4))
            .act(refresh())
            .act(refresh())
            .act(refresh())
            .act(refresh())
            .expect(Expectation::Present(card()))
            .expect(Expectation::Present(
                Query::status(REFRESH_FAILED).with_id("evals-refresh-failed"),
            ))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Absent(load_error())),
        // A busy Library is retried quietly until it answers.
        Scenario::new(ScenarioRoute::Evals, "busy-recovers", Seed::fixture())?
            .fault(overview(FaultAnswer::Busy).times(4))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(card()))
            .expect(Expectation::Never(load_error()))
            .expect(Expectation::Never(Query::id("evals-refresh-failed")))
            .expect(Expectation::Never(Query::button(TRY_AGAIN))),
    ])
}

fn sheet_scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // Review: one list whose sections are named by their grader, no tabs; the tasks
        // (Passes when, Files) sit further down the list; the footer offers Save and Save and
        // run quick check.
        test_plan_sheet("sheet-review")?
            .expect(Expectation::Present(native(
                gpui::Role::Dialog,
                "Eval for Test Plan",
            )))
            .expect(Expectation::Present(native(
                gpui::Role::Label,
                "Drafted from SKILL.md. Edit or remove any before saving.",
            )))
            .expect(Expectation::Present(native(
                gpui::Role::Group,
                "Should load the skill, 5",
            )))
            .expect(Expectation::Present(native(
                gpui::Role::Group,
                "Shouldn't load it, 5",
            )))
            .expect(Expectation::Present(Query::button(
                "Remove should-load case 5",
            )))
            .expect(Expectation::Present(Query::button(
                "Add a case that should load the skill",
            )))
            .expect(Expectation::Present(Query::button("Save 13 cases")))
            .expect(Expectation::Present(Query::button(
                "Save and run quick check",
            ))),
        // Drafting, 24 s in: the elapsed time (shown; the line keeps its steady name so a
        // screen reader announces it once), how long it usually takes on the drafting model,
        // Write your own cases, Cancel, and no Save.
        test_plan_sheet("sheet-drafting")?
            .fault(ReadFault::draft_eval(FaultAnswer::Hold))
            .act(Act::WaitMs(24_000))
            .expect(Expectation::Present(Query::status(
                "Drafting cases from SKILL.md…",
            )))
            .expect(Expectation::Present(native(
                gpui::Role::Label,
                "Usually under a minute, on Claude Code · haiku.",
            )))
            .expect(Expectation::Present(Query::button("Write your own cases")))
            .expect(Expectation::Present(Query::button("Cancel")))
            .expect(Expectation::Absent(Query::button("Save 13 cases"))),
        // A failed draft: why, Try again and Write your own cases; no list until asked for.
        test_plan_sheet("sheet-draft-failed")?
            .fault(ReadFault::draft_eval(FaultAnswer::Fail))
            .expect(Expectation::Present(native(
                gpui::Role::Alert,
                "Couldn't draft cases: failed (a verify fault).",
            )))
            .expect(Expectation::Present(Query::button("Try again")))
            .expect(Expectation::Present(Query::button("Write your own cases")))
            .expect(Expectation::Absent(
                Query::role(RoleName::Textbox).named("Should-load case 1"),
            )),
        // Write your own cases while the draft goes on: the list opens with a case to write,
        // and the drafting line stays.
        test_plan_sheet("sheet-write-own")?
            .fault(ReadFault::draft_eval(FaultAnswer::Hold))
            .act(Act::Click(Query::button("Write your own cases")))
            .expect(Expectation::Present(Query::status(
                "Drafting cases from SKILL.md…",
            )))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Should-load case 1"),
            ))
            .expect(Expectation::Present(Query::button("Add a task")))
            .expect(Expectation::Absent(Query::button("Write your own cases"))),
        // A task written without its Passes when: Save says what it needs under the task.
        test_plan_sheet("sheet-passes-when-empty")?
            .fault(ReadFault::draft_eval(FaultAnswer::Hold))
            .act(Act::Click(Query::button("Write your own cases")))
            .act(Act::Click(Query::button("Add a task")))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Task 1 prompt"),
                text: "Summarise main.py".to_owned(),
            })
            .act(Act::Click(Query::button("Save 1 case")))
            .expect(Expectation::Present(Query::name(
                "Say what a good result does.",
            )))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Task 1 passes when"),
            ))
            .expect(Expectation::Present(native(
                gpui::Role::Dialog,
                "Eval for Test Plan",
            ))),
    ])
}

fn saved_sheet_scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // Saved, the skill has cases: Edit eval opens them as they are, with nothing to save yet.
        test_plan_sheet("sheet-edit")?
            .act(Act::Click(Query::button("Save 13 cases")))
            .act(Act::Click(Query::button("Edit eval for Test Plan")))
            .expect(Expectation::Present(native(
                gpui::Role::Dialog,
                "Eval for Test Plan",
            )))
            .expect(Expectation::Present(native(
                gpui::Role::Group,
                "Should load the skill, 5",
            )))
            .expect(Expectation::Disabled(Query::button("Save 13 cases"))),
        // Saved, the page names no next run: the Run popover owns the estimate, and says what
        // the run takes there.
        test_plan_sheet("next-run-estimate")?
            .act(Act::Click(Query::button("Save 13 cases")))
            .expect(Expectation::Absent(Query::name(
                "Next run: 13 trials · about 3–4 min · about 330k–420k tokens.",
            )))
            .expect(Expectation::Present(Query::heading("Test Plan")))
            .expect(Expectation::Present(Query::name("Not run yet · 13 cases"))),
        // The footer's quick check of the sheet's cases names where it runs; Change opens this
        // eval's harnesses and models (the seeded setup: Claude Code on haiku), saved with it.
        test_plan_sheet("sheet-models")?
            .act(Act::Click(Query::button(
                "Change this eval's AI harnesses and models",
            )))
            .expect(Expectation::Present(native(
                gpui::Role::Group,
                "This eval runs on",
            )))
            .expect(Expectation::Present(
                Query::role(RoleName::Checkbox).named("Claude Code"),
            ))
            .expect(Expectation::Present(Query::button("Model for Claude Code")))
            .expect(Expectation::Present(Query::button("Done")))
            .expect(Expectation::Present(Query::button("Save 13 cases"))),
        // Each harness's model picker: a search over its own models by name, the one it holds
        // checked, Other model ID…, and the efforts that model takes.
        test_plan_sheet("sheet-model-menu")?
            .act(Act::Click(Query::button(
                "Change this eval's AI harnesses and models",
            )))
            .act(Act::Click(Query::button("Model for Claude Code")))
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Search Claude Code models"),
            ))
            .expect(Expectation::Present(option("Opus 5.5")))
            .expect(Expectation::Present(option("Other model ID…")))
            .expect(Expectation::Selected(effort("Default"))),
        // An effort picked for this eval: the footer line names it with the model, and Save
        // writes it beside the model.
        test_plan_sheet("sheet-model-effort")?
            .act(Act::Click(Query::button(
                "Change this eval's AI harnesses and models",
            )))
            .act(Act::Click(Query::button("Model for Claude Code")))
            .act(Act::Click(effort("High")))
            .expect(Expectation::Selected(effort("High")))
            .expect(Expectation::Present(Query::name(
                "13 trials · about 3–4 min · Claude Code (Haiku 5.5 · High)",
            ))),
    ])
}

fn run_popover(id: &str) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Evals, id, Seed::fixture())?
        .act(Act::Click(
            Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                .named("API Design, Stopped at 7 of 13"),
        ))
        .act(Act::Click(Query::button("Run eval"))))
}

fn run_popover_scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // Run eval opens the popover anchored to it, on standard (the skill has a result).
        run_popover("run-popover")?
            .expect(Expectation::Present(Query::heading("Run eval on v2")))
            .expect(Expectation::Present(
                Query::role(RoleName::Radio).named("Standard · 2 to 3 per case"),
            ))
            // One harness to run in: its model picker alone, no checkbox to untick.
            .expect(Expectation::Absent(
                Query::role(RoleName::Checkbox).named("Claude Code"),
            ))
            .expect(Expectation::Present(Query::button("Model for Claude Code")))
            .expect(Expectation::Present(Query::name(
                "If Claude Code hits its usage limit, the run pauses until it resets.",
            )))
            .expect(Expectation::Present(Query::button("Cancel"))),
        // Another model runs this one time, and says so (by its name) before the run. Picking
        // it keeps the picker open for its effort.
        run_popover("run-popover-other-model")?
            .act(Act::Click(Query::button("Model for Claude Code")))
            .act(Act::Click(option("Opus 5.5")))
            .expect(Expectation::Present(Query::name(
                "Runs once on Opus 5.5. Compared only with runs on Opus 5.5.",
            )))
            .expect(Expectation::Present(Query::name(
                "No trials on Opus 5.5 yet: estimated from Haiku 5.5.",
            )))
            .expect(Expectation::Present(effort("Max"))),
        // Only the effort changed for this run: the model shown goes with it, and the run says
        // so.
        run_popover("run-popover-effort")?
            .act(Act::Click(Query::button("Model for Claude Code")))
            .act(Act::Click(effort("High")))
            .expect(Expectation::Selected(effort("High")))
            .expect(Expectation::Present(Query::name(
                "Runs once on Haiku 5.5 · High. Compared only with runs on Haiku 5.5 · High.",
            ))),
        // A quick check of the case that failed, which already ran: nothing to run, Done, and
        // Run again. (The judged task would run: the fixture's trials name no judging model.)
        run_popover("up-to-date")?
            .act(Act::Click(
                Query::role(RoleName::Radio).named("Quick check · 1 per case"),
            ))
            .act(Act::Click(
                Query::role(RoleName::Radio).named("1 that failed"),
            ))
            .expect(Expectation::Present(Query::name(
                "Up to date: every case ran on v2 in Claude Code 2.1.330.",
            )))
            .expect(Expectation::Present(Query::button("Done")))
            .expect(Expectation::Present(Query::button("Run again · 1 trial"))),
        // Claude Code was updated since the result ran: the result says so, with Run again.
        Scenario::new(ScenarioRoute::Evals, "stale", Seed::EvalsHarnessUpdated)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("API Design, Stopped at 7 of 13"),
            ))
            .expect(Expectation::Present(Query::name(
                "Ran on Claude Code 2.1.330, now 2.1.331.",
            ))),
    ])
}

#[expect(clippy::too_many_lines, reason = "one flat list of scenarios")]
pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // The list answers "Which skills need me?"; the first row is selected.
        Scenario::new(ScenarioRoute::Evals, "overview", Seed::fixture())?
            .expect(Expectation::Present(
                Query::heading("Evals"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Needs you"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Scored"),
            ))
            .expect(Expectation::Present(
                Query::heading("SQL Review"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Why it couldn't finish"),
            )),
        // A tested skill shows its score, then the stat bar: Triggers, Task, Quality as advice
        // with its checks one click away, and Security; All beside What failed lists every case.
        Scenario::new(ScenarioRoute::Evals, "tested-skill", Seed::fixture())?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Code Review, 100 Great, First run"),
            ))
            .expect(Expectation::Present(
                Query::heading("Code Review"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Triggers 3 of 3"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Task 6 of 6"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Quality 8 of 10"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Security Clean"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Link).named("See checks"),
            ))
            .act(Act::Click(Query::role(RoleName::Tab).named("All (3)")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group))
                    .named("reviews a diff, 3 of 3, 44–100% · passed every time"),
            )),
        // A finished run says what it ran on and took once, beside the version, read from the
        // stored run so it survives a relaunch: the fixture's runs take 3 minutes and 9 trials
        // of 18,400 tokens. The model reads by its name, never its id.
        Scenario::new(ScenarioRoute::Evals, "finished-took", Seed::fixture())?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Code Review, 100 Great, First run"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Label))
                    .named("v1 · Claude Code (Haiku 5.5) · Took 3 min · 166k tokens"),
            )),
        // A quick check's result: labelled as one, its counts with no score tile, the note
        // that it can change, Run standard with its cost, and what it took. Its row sits in
        // Quick checks.
        Scenario::new(ScenarioRoute::Evals, "finished-quick", Seed::EvalsQuickCheck)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Test Plan, Triggers 2 of 3 · task 1 of 1"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Quick checks"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Label))
                    .named("Quick check"),
            ))
            .expect(Expectation::Present(Query::status("Triggers 2 of 3, task 1 of 1.")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Label))
                    .named("One trial per case, so this can change."),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Label))
                    .named("v2 · Claude Code (Haiku 5.5) · Took 9 min · 130k tokens"),
            )),
        // A version worse than the one before (E10, Worse): one verdict naming the measure that
        // decided it, what it ran on, the Triggers row, the score's single kind, and Go back /
        // Keep. Seven of ten trigger cases fell, so Triggers is worse by its test.
        Scenario::new(ScenarioRoute::Evals, "worse", Seed::EvalsWorse)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Test Plan, 70 Needs work, Down 23 from v2"),
            ))
            .expect(Expectation::Present(Query::status("Worse than v2. Triggers 21 of 30, down from 28.")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Label))
                    .named("v3 · Claude Code (Haiku 5.5) · Took 24 min · 564k tokens"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Label))
                    .named("Score from triggers only."),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Triggers 21 of 30"),
            ))
            .expect(Expectation::Present(Query::button("Go back to v2")))
            .expect(Expectation::Present(Query::button("Keep v3"))),
        // An update whose before-update check couldn't finish: it waits for the person,
        // says how many trials timed out and why that holds it, with Run check again and Use
        // the update anyway.
        Scenario::new(
            ScenarioRoute::Evals,
            "update-couldnt-finish",
            Seed::EvalsUpdateUnfinished,
        )?
        .act(Act::Click(
            Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                .named("Release notes, 100 Great, Update waits: 3 trials timed out"),
        ))
        .expect(Expectation::Present(Query::name(
            "Update waits: 3 trials timed out. A trial that never finishes counts as failed, so the update doesn't apply on its own.",
        )))
        .expect(Expectation::Present(Query::button("Run check again")))
        .expect(Expectation::Present(Query::button("Use the update anyway"))),
        // An update whose before-update check was stopped: nothing checks it, so it waits for
        // the person with Run check again and Use the update anyway.
        Scenario::new(
            ScenarioRoute::Evals,
            "update-check-stopped",
            Seed::EvalsUpdateCheckStopped,
        )?
        .act(Act::Click(
            Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                .named("Release notes, 100 Great, Check stopped"),
        ))
        .expect(Expectation::Present(Query::name(
            "Check stopped. The update to v2 waits. Its check stopped before it finished.",
        )))
        .expect(Expectation::Present(Query::button("Run check again")))
        .expect(Expectation::Present(Query::button("Use the update anyway"))),
        // An update whose before-update check moved a case down without a certain answer
        //: it waits for the person, with See cases and Use the update anyway.
        Scenario::new(
            ScenarioRoute::Evals,
            "update-too-close",
            Seed::EvalsUpdateTooClose,
        )?
        .act(Act::Click(
            Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                .named("Release notes, 100 Great, Update waits: too close to call"),
        ))
        .expect(Expectation::Present(Query::name(
            "Update waits: too close to call. 1 case v1 passed every time now fails.",
        )))
        .expect(Expectation::Present(Query::button("See cases")))
        .expect(Expectation::Present(Query::button("Use the update anyway"))),
        // Kitling's own run after a save says which version it checks and how long is left
        Scenario::new(ScenarioRoute::Evals, "check-running", Seed::EvalsCheckRunning)?
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Commit Message, Checking v1 · 4 min left"),
            )),
        // Automatic runs live in Edit eval, not on the page. Turning one on asks once what each
        // run does and costs. API Design's version has cases, so the ask says what each
        // run takes.
        Scenario::new(ScenarioRoute::Evals, "automatic-run-on", Seed::fixture())?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("API Design, Stopped at 7 of 13"),
            ))
            .act(Act::Click(Query::button("Edit eval for API Design")))
            .expect(Expectation::Present(native(
                gpui::Role::Group,
                "Run automatically",
            )))
            .act(Act::Click(
                Query::role(RoleName::Checkbox).named("After each save"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Heading)).named("Run after each save"),
            ))
            .expect(Expectation::Present(Query::button("Cancel")))
            .expect(Expectation::Present(Query::button("Turn on")))
            .expect(Expectation::Present(Query::name(
                "About 1 min and 71k tokens each time",
            ))),
        // A run stopped by a quit (or the person) reads the same after relaunch: how far it got,
        // its counts so far, no score, and Finish run for the trials it is missing.
        Scenario::new(ScenarioRoute::Evals, "stopped", Seed::fixture())?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("API Design, Stopped at 7 of 13"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Label))
                    .named("Stopped at 7 of 13 trials."),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Label))
                    .named("Triggers 5 of 6 so far · Task 1 of 1 so far"),
            ))
            .expect(Expectation::Present(Query::button("Finish run · 6 trials"))),
        // Where the harnesses disagree on a test, the grid lays them side by side.
        Scenario::new(ScenarioRoute::Evals, "by-harness", Seed::fixture())?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Commit Message, 83 Good, First run"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("By harness"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named(
                    "follows conventional commits: Claude Code: The skill didn't load. Codex: The skill didn't load.",
                ),
            )),
        // A failing case's row opens its trials: this version's beside the baseline's, step by
        // step, under the trial sheet's title.
        Scenario::new(ScenarioRoute::Evals, "see-a-try", Seed::fixture())?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Commit Message, 83 Good, First run"),
            ))
            .act(Act::Click(
                Query::button("See trials of follows conventional commits"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Dialog)).named("Trials in Claude Code"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("This version (v1)"),
            ))
            // What the viewer covers is not drawn, so none of it stays in reach.
            .expect(Expectation::Absent(
                Query::button("How the score works"),
            )),
        // ⓘ beside the score opens how the score works, in three lines.
        Scenario::new(ScenarioRoute::Evals, "how-the-score-works", Seed::fixture())?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Code Review, 100 Great, First run"),
            ))
            .act(Act::Click(Query::button("How the score works")))
            .expect(Expectation::Present(Query::name(
                "Quality and Security are shown beside it, not averaged in.",
            )))
            // Nothing failed: Failed says so in one line, and All stays a click away.
            .expect(Expectation::Present(Query::name("Every case passed.")))
            .expect(Expectation::Present(Query::role(RoleName::Tab).named("All (3)")))
            // Automatic runs live in Edit eval, not on the page.
            .expect(Expectation::Absent(
                Query::role(RoleName::Checkbox).named("After each save"),
            )),
        // Quality's value opens its checks to fix under the stat bar, each as its problem and
        // its fix.
        Scenario::new(ScenarioRoute::Evals, "quality-checks", Seed::fixture())?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Code Review, 100 Great, First run"),
            ))
            .act(Act::Click(Query::role(RoleName::Link).named("See checks")))
            .expect(Expectation::Present(native(
                gpui::Role::Group,
                "Quality checks to fix",
            ))),
        // ↑ moves the selection to the row above.
        Scenario::new(ScenarioRoute::Evals, "keyboard", Seed::fixture())?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Commit Message, 83 Good, First run"),
            ))
            .act(Act::keys("up"))
            .expect(Expectation::Present(
                Query::heading("Code Review"),
            )),
        // No skill has an eval: the page is the picker, timed by the estimate.
        Scenario::new(ScenarioRoute::Evals, "picker", Seed::NoEvalRuns)?
            .expect(Expectation::Present(
                Query::heading("No skills have evals yet"),
            ))
            .expect(Expectation::Present(Query::name(
                "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives \
                 a first result in about 10 minutes.",
            )))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Search skills"),
            ))
            .expect(Expectation::Present(skill("Code Review"))),
        // The search narrows both groups by name.
        Scenario::new(ScenarioRoute::Evals, "picker-search", Seed::NoEvalRuns)?
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Search skills"),
                text: "sql".to_owned(),
            })
            .expect(Expectation::Present(skill("SQL Review")))
            .expect(Expectation::Absent(skill("Code Review")))
            .expect(Expectation::Absent(skill("API Design"))),
        // Suggested: the three most used skills that fail a Quality check, each with its usage
        // and the check it fails; All skills: the rest by name, with their usage.
        Scenario::new(ScenarioRoute::Evals, "picker-suggested", Seed::NoEvalRuns)?
            .expect(Expectation::Present(skill("Commit Message")))
            .expect(Expectation::Present(skill("API Design")))
            .expect(Expectation::Present(skill("Release Notes"))),
        // The list header's Add eval offers the same rows: the skills whose version has no
        // cases, those never run (Test Plan) and those listed whose current version has none
        // (the fixture's Code Review ran an earlier one), which their own page offers Add eval
        // for too. The fixture records no loads, so nothing is suggested.
        Scenario::new(ScenarioRoute::Evals, "add-eval-picker", Seed::fixture())?
            .act(Act::Click(Query::button("Add eval")))
            .expect(Expectation::Present(native(
                gpui::Role::Group,
                "Skills without an eval",
            )))
            .expect(Expectation::Present(skill("Test Plan")))
            .expect(Expectation::Present(skill("Code Review"))),
        // A head an agent's run tested says who started it and what it spent, under where it
        // ran.
        Scenario::new(ScenarioRoute::Evals, "agent-run", Seed::AgentEvals)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Code Review, 100 Great, First run"),
            ))
            .expect(Expectation::Present(Query::name(
                "Started by Claude · 600k tokens.",
            ))),
        // An agent's run in progress shows as the person's own does: running in the list, its
        // trial, who started it, and Stop.
        Scenario::new(ScenarioRoute::Evals, "agent-running", Seed::AgentEvalRunning)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Commit Message, Running…"),
            ))
            .expect(Expectation::Present(Query::button("Stop run")))
            .expect(Expectation::Present(Query::name("Started by Claude"))),
        // The person can stop an agent's run.
        Scenario::new(ScenarioRoute::Evals, "agent-running-stop", Seed::AgentEvalRunning)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Commit Message, Running…"),
            ))
            .act(Act::Click(Query::button("Stop run")))
            .expect(Expectation::Disabled(Query::button("Stop run"))),
        // The person's run as it goes, listed under Running: its count and time left as the
        // headline, the counts so far with its tokens, the failure as it landed, and the last
        // result in one muted line.
        Scenario::new(ScenarioRoute::Evals, "running", Seed::EvalsRunning)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Commit Message, Running · 4 min left"),
            ))
            .expect(Expectation::Present(native(gpui::Role::Group, "Running")))
            .expect(Expectation::Present(Query::name("Standard · 3 of 6 trials")))
            .expect(Expectation::Present(Query::name("about 4 min left")))
            .expect(Expectation::Present(Query::name("2 passed")))
            .expect(Expectation::Present(Query::name("1 failed")))
            .expect(Expectation::Present(Query::name("· 25k tokens so far")))
            .expect(Expectation::Present(Query::button(
                "See a trial of follows conventional commits",
            )))
            .expect(Expectation::Present(Query::button("Stop run"))),
        // A run in two harnesses side by side counts each harness and names the harness of
        // each failure.
        Scenario::new(
            ScenarioRoute::Evals,
            "running-several-harnesses",
            Seed::EvalsRunningSeveralHarnesses,
        )?
        .act(Act::Click(
            Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                .named("Commit Message, Running · 5 min left"),
        ))
        .expect(Expectation::Present(Query::name("Standard · 5 of 12 trials")))
        .expect(Expectation::Present(Query::name(
            "Claude Code 3 of 6 · Codex 2 of 6",
        ))),
        // Off the Evals page the sidebar's Evals item says a run is going and its time left.
        Scenario::new(
            ScenarioRoute::Resources,
            "eval-running-sidebar",
            Seed::EvalsRunning,
        )?
        // A compact window hides the sidebar the Evals item is in.
        .only_at(gpui_verify::scenario::WidthClass::Regular)
        .expect(Expectation::Present(Query::name(
            "Evals, a run is going, about 4 minutes left",
        ))),
        // A run paused on Claude Code's usage limit: where it stopped and why, when it
        // resumes, its counts so far, and Stop run; its row says it waits.
        Scenario::new(ScenarioRoute::Evals, "paused", Seed::EvalsPaused)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Commit Message, Paused · resumes 00:30"),
            ))
            .expect(Expectation::Present(Query::name(
                "Paused at 3 of 6 trials: Claude Code usage limit. Resumes at 00:30.",
            )))
            .expect(Expectation::Present(Query::name(
                "Triggers 1 of 1 so far · Task 1 of 2 so far",
            )))
            .expect(Expectation::Present(Query::button("Stop run"))),
        // A quick check queued behind the run going (E5, E8): its row and inspector say when it
        // starts, with Cancel; Run stays on for a third skill, whose run would queue too.
        Scenario::new(ScenarioRoute::Evals, "queued", Seed::EvalsQueued)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Code Review, Queued · starts in about 4 min"),
            ))
            .expect(Expectation::Present(Query::name(
                "Queued · starts in about 4 min",
            )))
            .expect(Expectation::Present(Query::button(
                "Cancel the queued run of Code Review",
            ))),
        Scenario::new(ScenarioRoute::Evals, "queued-popover", Seed::EvalsQueued)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("API Design, Stopped at 7 of 13"),
            ))
            .act(Act::Click(Query::button("Run eval")))
            .expect(Expectation::Present(Query::button("Queue 4 trials")))
            .expect(Expectation::Present(Query::name(
                "Starts after Code Review, in about 14 min.",
            ))),
        // A skill from a source whose evals/ Kitling can't read: its source's own format, a
        // quiet status, not Needs you.
        Scenario::new(ScenarioRoute::Evals, "not-a-kitling-eval", Seed::UnreadableEvals)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Release notes, Not a Kitling eval"),
            ))
            .expect(Expectation::Present(Query::name(
                "Its evals/ folder is its source's own format, so Kitling doesn't score it.",
            ))),
        // The person's own skill with an eval Kitling can't read: it needs them, and the page
        // says so.
        Scenario::new(ScenarioRoute::Evals, "unreadable-own-eval", Seed::UnreadableEvals)?
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::ListBoxOption))
                    .named("Standup notes, Eval can't be read"),
            ))
            .expect(Expectation::Present(Query::name(
                "Kitling can't read this skill's eval.",
            ))),
    ]
    .into_iter()
    .chain(states()?)
    .chain(sheet_scenarios()?)
    .chain(saved_sheet_scenarios()?)
    .chain(run_popover_scenarios()?)
    .chain(setup_scenarios()?)
    .collect())
}

fn setup_scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let claude_code = || Query::role(RoleName::Checkbox).named("Claude Code");
    Ok(vec![
        // Two harnesses and no usage: none is ticked, so neither shows a model picker.
        Scenario::new(ScenarioRoute::Evals, "setup", Seed::EvalsNotSetUp)?
            .expect(Expectation::Present(Query::heading("Set up evals")))
            .expect(Expectation::Present(claude_code()))
            .expect(Expectation::Present(
                Query::role(RoleName::Checkbox).named("Codex"),
            ))
            .expect(Expectation::Absent(Query::button("Model for Claude Code")))
            .expect(Expectation::Present(Query::name("Claude Code · haiku")))
            .expect(Expectation::Present(Query::button("Save and continue"))),
        // Ticked, Claude Code's model picker: its own models by name with what each is for,
        // Other model ID…, and the efforts it takes (Default until one is chosen).
        Scenario::new(
            ScenarioRoute::Evals,
            "setup-model-menu",
            Seed::EvalsNotSetUp,
        )?
        .act(Act::Click(claude_code()))
        .act(Act::Click(Query::button("Model for Claude Code")))
        .expect(Expectation::Present(option("Opus 5.5")))
        .expect(Expectation::Present(option("Haiku 5.5")))
        .expect(Expectation::Present(option("Other model ID…")))
        .expect(Expectation::Selected(effort("Default")))
        .expect(Expectation::Present(effort("Extra high"))),
        // A model and an effort chosen: the picker stays open for the effort, and its button
        // reads "Opus 5.5 · High".
        Scenario::new(
            ScenarioRoute::Evals,
            "setup-model-effort",
            Seed::EvalsNotSetUp,
        )?
        .act(Act::Click(claude_code()))
        .act(Act::Click(Query::button("Model for Claude Code")))
        .act(Act::Click(option("Opus 5.5")))
        .act(Act::Click(effort("High")))
        .expect(Expectation::Selected(effort("High")))
        .expect(Expectation::Present(option("Opus 5.5"))),
        // Save and continue with Claude Code ticked and no model: the error under its row.
        Scenario::new(
            ScenarioRoute::Evals,
            "setup-missing-model",
            Seed::EvalsNotSetUp,
        )?
        .act(Act::Click(claude_code()))
        .act(Act::Click(Query::button("Save and continue")))
        .expect(Expectation::Present(Query::name(
            "Choose a model for Claude Code.",
        ))),
        // Nothing installed can run evals: why, and Check again.
        Scenario::new(
            ScenarioRoute::Evals,
            "setup-no-harness",
            Seed::EvalsNoHarness,
        )?
        .expect(Expectation::Present(Query::name(
            crate::routes::evals::eval_setup::no_harness(),
        )))
        .expect(Expectation::Present(Query::button("Check again"))),
    ])
}
