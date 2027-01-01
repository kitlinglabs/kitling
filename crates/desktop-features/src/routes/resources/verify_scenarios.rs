//! Lean smoke scenarios for the Library's kind pages (docs/agent-verification.md).
//!
//! Behavioral edge cases live in `#[gpui::test]` route/controller tests; this registry keeps the
//! representative layout and error states that `cargo xtask verify` renders across themes and
//! widths. The fixture Library holds six skills, two agents, two commands and one instruction
//! (`apps/desktop/tests/fixtures/library-source/fixture.json`).

use crate::presenters::{CHOOSE_YOUR_HARNESSES, FINISH_SETUP};
use crate::routes::paged_query_collection::{REFRESH_FAILED, TRY_AGAIN};
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId, WidthClass};

const FIXTURE_SKILLS: usize = 6;
const FIXTURE_AGENTS: usize = 2;
const FIXTURE_COMMANDS: usize = 2;
const SORT_NAME: &str = "Sort: Name";

fn row(name: &str) -> Query {
    Query::role(RoleName::Listitem).named(name)
}

fn search_box() -> Query {
    Query::role(RoleName::Textbox).named("Search skills")
}

fn alert(id: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::Alert)).with_id(id)
}

fn tab(name: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::Tab)).named(name)
}

/// A Project of several kinds: a tab for each kind it has, with its count.
fn project() -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(
        ScenarioRoute::Skills,
        "project",
        Seed::Project { agents: 1 },
    )?
    .expect(Expectation::Present(tab("All, 3")))
    .expect(Expectation::Present(tab("Skills, 2")))
    .expect(Expectation::Present(tab("Agents, 1")))
    .expect(Expectation::Count {
        query: Query::role(RoleName::Native(gpui::Role::Tab)),
        count: 3,
    }))
}

/// A Project of one kind: how many, and no tabs.
fn project_of_one_kind() -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(
        ScenarioRoute::Skills,
        "project-one-kind",
        Seed::Project { agents: 0 },
    )?
    .expect(Expectation::Present(Query::heading("storefront")))
    .expect(Expectation::Present(Query::id("resource-result-summary")))
    .expect(Expectation::Count {
        query: Query::role(RoleName::Native(gpui::Role::Tab)),
        count: 0,
    }))
}

/// Turning a skill off splits the count beside the page's name into its On | Off choice.
fn one_off() -> Result<Scenario, InvalidScenarioId> {
    let side = |label: String| Query::role(RoleName::Radio).named(label);
    Ok(
        Scenario::new(ScenarioRoute::Skills, "one-off", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(Query::button("More actions")))
            .act(Act::Click(
                Query::role(RoleName::Native(gpui::Role::MenuItem)).named("Turn off"),
            ))
            .act(Act::keys("escape"))
            .expect(Expectation::Present(side(format!(
                "On, {} skills",
                FIXTURE_SKILLS - 1
            ))))
            .expect(Expectation::Present(side("Off, 1 skill".to_owned()))),
    )
}

/// Create skill with nothing typed: the screenshot shows what the name and the description each
/// need, and the name has focus. (A field's error is part of its form, which queries don't see.)
fn new_sheet_errors() -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Skills, "new-errors", Seed::fixture())?
            .act(Act::Click(Query::button("New")))
            .act(Act::Click(Query::button("Create skill")))
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Name"),
            )),
    )
}

/// The kind menu lists the four kinds, then Prompt and Context, which hand over to their pages.
fn new_sheet_kinds() -> Result<Scenario, InvalidScenarioId> {
    let item =
        |name: &'static str| Expectation::Present(Query::role(RoleName::Menuitem).named(name));
    Ok(
        Scenario::new(ScenarioRoute::Skills, "new-kinds", Seed::fixture())?
            .act(Act::Click(Query::button("New")))
            .act(Act::Click(Query::id("create-resource-kind")))
            .expect(item("Skill"))
            .expect(item("Agent"))
            .expect(item("Command"))
            .expect(item("Instruction"))
            .expect(item("Prompt"))
            .expect(item("Context")),
    )
}

/// New opens the flat sheet headed by its kind's menu, with tags and automatic loading behind
/// one disclosure, and focuses Name.
fn new_sheet() -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Skills, "new", Seed::fixture())?
            .act(Act::Click(Query::button("New")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Dialog)).named("New resource"),
            ))
            .expect(Expectation::Present(Query::button("Skill, Type")))
            .expect(Expectation::Present(Query::button(
                "Options (tags & automatic loading)",
            )))
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Name"),
            ))
            .expect(Expectation::Present(Query::button("Create skill"))),
    )
}

/// Empty Library before Setup is confirmed: search and creation stay available; Filter and Sort
/// are disabled, and the empty page offers to finish Setup, with New skill beside it.
fn empty() -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Skills, "empty", Seed::EmptyLibrary)?
            .expect(Expectation::Absent(search_box()))
            .expect(Expectation::Absent(Query::button("Filter")))
            .expect(Expectation::Absent(Query::button(SORT_NAME)))
            .expect(Expectation::Present(Query::heading(CHOOSE_YOUR_HARNESSES)))
            .expect(Expectation::Present(Query::id("resource-finish-setup")))
            .expect(Expectation::Present(Query::button("New skill")))
            .expect(Expectation::Count {
                query: Query::button("New"),
                count: 1,
            })
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 0,
            }),
    )
}

/// Empty with Setup confirmed and no harness chosen: the page says its skills stay in the
/// Library, and nothing offers to finish Setup.
fn empty_library_only() -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(
        ScenarioRoute::Skills,
        "empty-library-only",
        Seed::LibraryOnly,
    )?
    .expect(Expectation::Absent(Query::button(FINISH_SETUP)))
    .expect(Expectation::Present(Query::heading("No skills yet")))
    .expect(Expectation::Present(Query::button("New skill")))
    .expect(Expectation::Present(Query::button("Browse Discover"))))
}

/// Where Setup is: a harness found after a confirmed Setup is offered the Library, and a skill
/// created before Setup is confirmed says in its details that it reaches no harness yet.
fn setup_toasts() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::shell::setup_toasts::{DELIVER, NOT_NOW, SAVED_TO_LIBRARY, found_title};
    // The details say it, so no toast repeats it.
    Ok(vec![
        Scenario::new(
            ScenarioRoute::Skills,
            "new-harness-toast",
            Seed::ClaudeCodeFound,
        )?
        .expect(Expectation::Present(Query::name(found_title(
            &domain::harness::HarnessId::parse("claude-code")
                .into_iter()
                .collect::<Vec<_>>(),
        ))))
        .expect(Expectation::Present(Query::button(DELIVER)))
        .expect(Expectation::Present(Query::button(NOT_NOW))),
        create_standup_summary("saved-not-delivered")?
            .expect(Expectation::Absent(Query::name(SAVED_TO_LIBRARY)))
            .expect(Expectation::Absent(Query::id("not-delivered-finish-setup"))),
        // Alone in a compact window the details say no harness has it, and lead to Setup (at
        // regular width the sidebar's footer does).
        create_standup_summary("saved-not-delivered-details")?
            .only_at(WidthClass::Compact)
            .expect(Expectation::Present(
                Query::id("resource-set-up-harnesses").named(FINISH_SETUP),
            )),
    ])
}

/// `state` on `route` once a refresh has read the harness folders: the sandbox never scans them
/// on its own.
pub(crate) fn after_a_refresh(
    route: ScenarioRoute,
    state: &str,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(route, state, Seed::OtherVersionInCodex)?
        .act(Act::keys("cmd-shift-r"))
        .act(Act::WaitMs(6_000)))
}

/// A harness keeping a different version is named on the item, and Review shows both.
fn other_version() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let opened = |state: &str| {
        Ok::<_, InvalidScenarioId>(
            after_a_refresh(ScenarioRoute::Skills, state)?.act(Act::Click(Query::name(
                "release-check, Skill in the Library, Codex has something else with this name",
            ))),
        )
    };
    let line = Query::name("Codex has a different version");
    Ok(vec![
        opened("other-version")?
            .expect(Expectation::Present(line.clone()))
            .expect(Expectation::Present(Query::button("Review"))),
        opened("other-version-review")?
            .act(Act::Click(Query::button("Review")))
            .act(Act::WaitMs(1_000))
            .expect(Expectation::Present(Query::name("− Your Library")))
            .expect(Expectation::Present(Query::name("+ Codex")))
            .expect(Expectation::Present(Query::button("Keep both")))
            .expect(Expectation::Present(Query::button("Use Library version")))
            .expect(Expectation::Present(Query::button(
                "Use version from Codex",
            ))),
        // After a save, the open details still say which harness kept its own version and offer
        // the review, so no notification repeats it.
        opened("other-version-saved")?
            .act(Act::Click(Query::button("Edit")))
            .act(Act::Type {
                target: Query::name("Resource description"),
                text: "Before tagging. ".to_owned(),
            })
            .act(Act::keys("cmd-s"))
            .act(Act::WaitMs(1_500))
            .expect(Expectation::Present(line.clone()))
            .expect(Expectation::Present(Query::button("Review")))
            .expect(Expectation::Present(Query::button("Edit")))
            .expect(Expectation::Absent(Query::id("saved-review-other-version"))),
        // One line above the list counts what needs a decision; each keeps its description.
        after_a_refresh(ScenarioRoute::Skills, "needs-decision")?.expect(Expectation::Present(
            Query::name("1 skill needs a decision"),
        )),
        // Review lists only those, each with its reason and the ways on.
        after_a_refresh(ScenarioRoute::Skills, "needs-decision-review")?
            .act(Act::Click(Query::button("Review what needs a decision")))
            .act(Act::WaitMs(1_000))
            .expect(Expectation::Present(Query::id(
                "resource-not-synced-filter-chip",
            )))
            .expect(Expectation::Present(Query::button(
                "Use theirs for release-check",
            )))
            .expect(Expectation::Present(Query::button(
                "Use mine for release-check",
            )))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 1,
            }),
        after_a_refresh(ScenarioRoute::Skills, "needs-decision-settled")?
            .act(Act::Click(Query::button("Review what needs a decision")))
            .act(Act::WaitMs(1_000))
            .act(Act::Click(Query::button("Use theirs for release-check")))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(Query::button("Show all")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 0,
            }),
        // The harnesses chip lists each harness with its own command to copy.
        opened("harnesses-list")?
            .act(Act::Click(Query::id("resource-harnesses-chip")))
            .expect(Expectation::Present(Query::button(
                "Copy /release-check for Claude Code",
            )))
            .expect(Expectation::Present(Query::button(
                "Copy $release-check for Codex",
            ))),
        opened("other-version-replaced")?
            .act(Act::Click(Query::button("Review")))
            .act(Act::WaitMs(1_000))
            .act(Act::Click(Query::button("Use Library version")))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Absent(line.clone()))
            .expect(Expectation::Absent(Query::name(
                "release-check, Skill in the Library, Codex has something else with this name",
            ))),
        opened("other-version-used")?
            .act(Act::Click(Query::button("Review")))
            .act(Act::WaitMs(1_000))
            .act(Act::Click(Query::button("Use version from Codex")))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Absent(line.clone()))
            .expect(Expectation::Absent(Query::name(
                "release-check, Skill in the Library, Codex has something else with this name",
            ))),
        opened("other-version-kept")?
            .act(Act::Click(Query::button("Review")))
            .act(Act::WaitMs(1_000))
            .act(Act::Click(Query::button("Keep both")))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Absent(line))
            .expect(Expectation::Present(Query::name(
                "Codex uses its own version",
            ))),
    ])
}

/// Creates the skill "Standup summary" from New, before Setup is confirmed.
fn create_standup_summary(name: &str) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Skills, name, Seed::fixture())?
        .act(Act::Click(Query::button("New")))
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Name"),
            text: "Standup summary".to_owned(),
        })
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Description"),
            text: "Summarizes a standup.".to_owned(),
        })
        .act(Act::Click(Query::button("Create skill")))
        .act(Act::WaitMs(1_000)))
}

/// The sidebar's footer, drawn only at regular width (compact collapses the sidebar): before
/// Setup is confirmed it is Finish setup, beside the page's own on an empty Library and alone on
/// a populated one; with no harness chosen it says Library only.
fn footer() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        Scenario::new(
            ScenarioRoute::Skills,
            "footer-not-set-up",
            Seed::EmptyLibrary,
        )?
        .only_at(WidthClass::Regular)
        // The empty page offers it, so the footer doesn't.
        .expect(Expectation::Absent(Query::id("primary-nav-finish-setup")))
        .expect(Expectation::Count {
            query: Query::button(FINISH_SETUP),
            count: 1,
        }),
        Scenario::new(
            ScenarioRoute::Skills,
            "footer-not-set-up-populated",
            Seed::fixture(),
        )?
        .only_at(WidthClass::Regular)
        .expect(Expectation::Count {
            query: Query::button(FINISH_SETUP),
            count: 1,
        }),
        Scenario::new(ScenarioRoute::Skills, "guide", Seed::fixture())?
            .only_at(WidthClass::Regular)
            .act(Act::Click(Query::button("Help")))
            .expect(Expectation::Present(Query::heading("How Kitling works"))),
        Scenario::new(
            ScenarioRoute::Skills,
            "footer-library-only",
            Seed::LibraryOnly,
        )?
        .only_at(WidthClass::Regular)
        .expect(Expectation::Present(Query::button("Choose harnesses")))
        .expect(Expectation::Absent(Query::id("primary-nav-finish-setup"))),
    ])
}

pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let page = |answer| ReadFault::new(OperationKind::ReadResourcePage, answer);
    let mut scenarios = vec![
        empty()?,
        empty_library_only()?,
        // Populated fixture Library loaded through the real supervisor: Skills lists only skills.
        // Setup is not confirmed, which only the sidebar's footer says (`footer`).
        Scenario::new(ScenarioRoute::Skills, "populated", Seed::fixture())?
            .expect(Expectation::Absent(Query::heading(CHOOSE_YOUR_HARNESSES)))
            .expect(Expectation::Absent(Query::id("resource-finish-setup")))
            .expect(Expectation::Present(search_box()))
            .expect(Expectation::Present(Query::button("Filter")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_SKILLS,
            })
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Absent(row(
                "Security Auditor, Agent in the Library",
            ))),
        // Agents and Commands are pages of their own.
        Scenario::new(ScenarioRoute::Agents, "populated", Seed::fixture())?
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Search agents"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_AGENTS,
            })
            .expect(Expectation::Present(row(
                "Security Auditor, Agent in the Library",
            ))),
        Scenario::new(ScenarioRoute::Commands, "populated", Seed::fixture())?
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Search commands"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_COMMANDS,
            }),
        // Selecting a row opens its details (split at regular width, full view at compact).
        Scenario::new(ScenarioRoute::Skills, "select", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(Query::heading("Code Review")))
            .expect(Expectation::Present(Query::button("Edit")))
            .expect(Expectation::Present(Query::button("Add tag")))
            .expect(Expectation::Absent(Query::heading("When agents use this"))),
        one_off()?,
        project()?,
        project_of_one_kind()?,
        new_sheet()?,
        new_sheet_kinds()?,
        new_sheet_errors()?,
        // First page load failure shows the error and retry, never the empty state.
        Scenario::new(ScenarioRoute::Skills, "load-failed", Seed::fixture())?
            .fault(page(FaultAnswer::Fail))
            .expect(Expectation::Present(alert("resources-load-error")))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Absent(Query::id("resource-empty-state"))),
        // Refresh failure keeps loaded rows and shows the inline refresh banner.
        Scenario::new(ScenarioRoute::Skills, "refresh-failed", Seed::fixture())?
            .fault(page(FaultAnswer::Fail).after_rows())
            .act(Act::keys("cmd-shift-r"))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(
                Query::status(REFRESH_FAILED).with_id("resources-refresh-failed"),
            ))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_SKILLS,
            })
            .expect(Expectation::Never(Query::id("resources-load-error"))),
        // Damaged Library recovery screen replaces the sidebar and route body.
        Scenario::new(
            ScenarioRoute::Skills,
            "library-couldnt-open",
            Seed::DamagedLibrary,
        )?
        .expect(Expectation::Present(Query::heading(
            "Kitling couldn’t open your Library",
        )))
        .expect(Expectation::Present(Query::button(TRY_AGAIN)))
        .expect(Expectation::Present(Query::button("Start a new Library")))
        .expect(Expectation::Present(Query::button("Show details")))
        .expect(Expectation::Absent(Query::button("Skills"))),
    ];
    scenarios.extend(footer()?);
    scenarios.extend(other_version()?);
    scenarios.extend(setup_toasts()?);
    Ok(scenarios)
}
