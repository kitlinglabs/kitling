//! Verify scenarios for the Usage route (docs/agent-verification.md). The fixture Library has
//! no recorded activity and the sandbox has no harness that reports usage, so usage is
//! unavailable and every Resource is "too early to tell".
//!
//! The state scenarios fault the overview read (`desktop_app::verify_faults`). Opening the
//! fixture Library reads it several times, since the page reads again on every Library status
//! update, and how many of those land before the first frame settles depends on task order. So
//! a fault never names one of the opening reads by its position: it covers them all, or none.

use super::usage_presenters::{LOADING, REFRESH_FAILED, TRY_AGAIN};
use crate::verify::scenario::{LIBRARY_FIXTURE, Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

fn fixture() -> Seed {
    Seed::Fixture(LIBRARY_FIXTURE.to_owned())
}

/// Every overview read answers `answer`.
const fn overview_fault(answer: FaultAnswer) -> ReadFault {
    ReadFault::new(OperationKind::ReadUsageOverview, answer)
}

/// The node with element id `id`.
fn by_id(id: &str) -> Query {
    Query {
        id: Some(id.to_owned()),
        ..Query::default()
    }
}

/// The page's content: what the fixture's overview shows once it is read. No harness reports
/// usage there, so the section shows what each item costs, not what to trim.
fn content() -> Query {
    Query::role(RoleName::Heading).named(crate::routes::usage::usage_presenters::COST_HEADING)
}

fn try_again() -> Query {
    Query::role(RoleName::Button).named(TRY_AGAIN)
}

/// The full-page error, drawn only when a read failed with nothing to show.
fn load_error() -> Query {
    by_id("usage-error")
}

/// The no-Library empty state, the page's only one.
fn empty_state() -> Query {
    by_id("usage-empty-state")
}

/// Refresh Status (⇧⌘R): the Library reads its status again, and the page shown reads with it.
fn refresh_status() -> Act {
    Act::keys("cmd-shift-r")
}

/// The Usage route's loading, error, and busy states.
fn states() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // A read that never answers: the skeleton, announced once, and nothing else.
        Scenario::new(ScenarioRoute::Usage, "loading", fixture())?
            .fault(overview_fault(FaultAnswer::Hold))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status)).named(LOADING),
            ))
            .expect(Expectation::Absent(load_error()))
            .expect(Expectation::Absent(empty_state())),
        // The first read fails: the error and its retry, never the skeleton or an empty state.
        Scenario::new(ScenarioRoute::Usage, "load-failed", fixture())?
            .fault(overview_fault(FaultAnswer::Fail))
            .expect(Expectation::Present(load_error()))
            .expect(Expectation::Present(try_again()))
            .expect(Expectation::Absent(by_id("usage-loading")))
            .expect(Expectation::Absent(empty_state())),
        // A re-read fails after the page showed: the numbers stay, and the header says the
        // refresh failed. The first four reads (every opening read) answer; three Refresh
        // Status presses make sure a later read is asked, however many the opening made (a
        // return to the page within a minute reads nothing).
        Scenario::new(ScenarioRoute::Usage, "refresh-failed", fixture())?
            .fault(overview_fault(FaultAnswer::Fail).after(4))
            .act(refresh_status())
            .act(Act::WaitMs(500))
            .act(refresh_status())
            .act(Act::WaitMs(500))
            .act(refresh_status())
            .act(Act::WaitMs(500))
            .expect(Expectation::Present(content()))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status)).named(REFRESH_FAILED),
            ))
            .expect(Expectation::Present(try_again()))
            .expect(Expectation::Absent(load_error())),
        // A busy Library is retried quietly until it answers: four busy answers cover every
        // opening read, so the read the page keeps is busy at least once, and within
        // `BUSY_BACKOFF` (about 3.75 s) however many it gets. No frame offers a retry or an
        // error. The fixture's content has an alert of its own ("Usage isn't available"), so
        // the error is named by id rather than by role.
        Scenario::new(ScenarioRoute::Usage, "busy-recovers", fixture())?
            .fault(overview_fault(FaultAnswer::Busy).times(4))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(content()))
            .expect(Expectation::Never(try_again()))
            .expect(Expectation::Never(load_error()))
            .expect(Expectation::Never(by_id("usage-refresh-failed"))),
    ])
}

/// Too early to tell says why as a short list, a line a reason, not one long sentence.
fn too_early_reasons() -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(
        ScenarioRoute::Usage,
        "too-early-reasons",
        Seed::ClaudeCodeSessions,
    )?
    .act(Act::WaitMs(3_000))
    .act(Act::Click(
        Query::role(RoleName::Tab).named("Too early to tell"),
    ))
    .expect(Expectation::Present(
        Query::role(RoleName::Listitem).named("4 added in the last 30 days"),
    )))
}

/// The Usage route's scenarios, and the Library rows' usage meter, which shows the same
/// evidence.
pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let mut overview = Scenario::new(ScenarioRoute::Usage, "overview", fixture())?
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("Usage"),
        ))
        .expect(Expectation::Present(content()))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Group)).named("Too early to tell · 10"),
        ));
    // With no usage to read, a period changes nothing, so the page offers none.
    for range in ["7 days", "30 days", "90 days"] {
        overview = overview.expect(Expectation::Absent(Query::role(RoleName::Tab).named(range)));
    }
    let mut scenarios = vec![
        overview,
        // Claude Code reports its sessions: the page's real job. The period tabs show, What you
        // can trim lists each skill with what it costs every session, and no notice says usage
        // is unavailable. The seed's `Skill` calls (Code Review in two sessions, SQL Review in
        // one, each named with its plugin prefix) count as uses.
        Scenario::new(ScenarioRoute::Usage, "sessions", Seed::ClaudeCodeSessions)?
            .act(Act::WaitMs(3_000))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("What you can trim"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Tab).named("30 days"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Link).named("Code Review"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Cell)).named("Used 2 times"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Cell)).named("Used once"),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Heading).named(super::usage_presenters::COST_HEADING),
            )),
        too_early_reasons()?,
        // With 10 or more sessions, Suggested to delete offers checkboxes for the skills no
        // session called; two selected, the bar's Delete opens one sheet for both.
        Scenario::new(
            ScenarioRoute::Usage,
            "delete-bulk",
            Seed::ClaudeCodeManySessions,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(
            Query::role(RoleName::Checkbox).named("Select API Design"),
        ))
        .act(Act::Click(
            Query::role(RoleName::Checkbox).named("Select Test Plan"),
        ))
        .act(Act::Click(Query::role(RoleName::Button).named("Delete 2")))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Dialog)).named("Delete 2 skills everywhere?"),
        ))
        .expect(Expectation::Focused(
            Query::role(RoleName::Button).named("Cancel"),
        )),
        pending_delete()?,
        // The only group is the tab shown, and its rows name only what is known: no empty
        // "Every session" or "Use" columns, and "not reported" is said once, by the page. Each
        // cell says its own part of the row.
        Scenario::new(ScenarioRoute::Usage, "unavailable-rows", fixture())?
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("API Design"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Cell)).named("111 tokens each use"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::ColumnHeader))
                    .named(super::usage_presenters::EACH_USE_COLUMN),
            )),
        // A row's menu opens it in the Library, edits its description, or deletes it.
        // ⋯ opens the row's actions on a line of its own under it, so nothing in the table is
        // covered: the rows below move down instead.
        Scenario::new(ScenarioRoute::Usage, "row-menu", fixture())?
            .act(Act::Click(
                Query::role(RoleName::Button).named("More for API Design"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Open API Design in Library"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Delete API Design"),
            ))
            .expect(Expectation::Absent(Query::role(RoleName::Menuitem)))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Code Review"),
            )),
        // A Skill's row actions offer Turn off just before Delete, so an unused Skill can stop
        // costing tokens without being lost.
        Scenario::new(ScenarioRoute::Usage, "turn-off-menu", fixture())?
            .act(Act::Click(
                Query::role(RoleName::Button).named("More for API Design"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Turn off API Design"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Delete API Design"),
            )),
        usage_meter_unreported()?,
    ];
    scenarios.extend(states()?);
    Ok(scenarios)
}

/// Delete pressed in the bulk sheet, its write held: both rows leave the page at once.
fn pending_delete() -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(
        ScenarioRoute::Usage,
        "pending-delete",
        Seed::ClaudeCodeManySessions,
    )?
    .fault(ReadFault::new(OperationKind::Mutate, FaultAnswer::Hold))
    .act(Act::WaitMs(3_000))
    .act(Act::Click(
        Query::role(RoleName::Checkbox).named("Select API Design"),
    ))
    .act(Act::Click(
        Query::role(RoleName::Checkbox).named("Select Test Plan"),
    ))
    .act(Act::Click(Query::role(RoleName::Button).named("Delete 2")))
    .act(Act::WaitMs(500))
    .act(Act::Click(by_id("delete-sheet-delete")))
    .act(Act::WaitMs(500))
    .expect(Expectation::Absent(
        Query::role(RoleName::Checkbox).named("Select API Design"),
    ))
    .expect(Expectation::Absent(
        Query::role(RoleName::Checkbox).named("Select Test Plan"),
    )))
}

/// Library rows draw no usage meter while no harness reports usage: an empty meter would say
/// nothing. The meter only shows under an activity order, so the scenario switches to one.
fn usage_meter_unreported() -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(
        ScenarioRoute::Resources,
        "usage-meter-unreported",
        fixture(),
    )?
    .act(Act::Click(
        Query::role(RoleName::Button).named("Sort by Name"),
    ))
    .act(Act::Click(
        Query::role(RoleName::Menuitem).named("Recently used"),
    ))
    .expect(Expectation::Present(
        Query::role(RoleName::Button).named("Sort by Recently used · 30 days"),
    ))
    .expect(Expectation::Absent(
        Query::role(RoleName::Native(gpui::Role::Image)).named("No recorded uses · Last 30 days"),
    )))
}
