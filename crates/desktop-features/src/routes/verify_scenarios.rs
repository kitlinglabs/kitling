//! Verify scenarios for the Prompts and Contexts routes (docs/agent-verification.md), whose
//! views live directly under `routes/`. The fixture Library holds neither, so the scenarios
//! with content create it through the window.
//!
//! The state scenarios fault the list's page read (`desktop_app::verify_faults`). Opening a
//! route may read its first page more than once, so a fault covers every read or none, never
//! one by its position; `refresh-failed` faults only reads of a list that already holds a row.

use crate::routes::paged_query_collection::{REFRESH_FAILED, TRY_AGAIN};
use crate::verify::scenario::{LIBRARY_FIXTURE, Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault};
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

/// The Prompts and Contexts routes' scenarios.
pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let mut scenarios = content()?;
    for route in [StateRoute::PROMPTS, StateRoute::CONTEXTS] {
        scenarios.extend(states(&route)?);
    }
    let fixture = || Seed::Fixture(LIBRARY_FIXTURE.to_owned());
    // A prompt saved, then saved again with more written: the second save's re-read fails.
    scenarios.push(refresh_failed(
        &StateRoute::PROMPTS,
        write_prompt(Scenario::new(
            ScenarioRoute::Prompts,
            "refresh-failed",
            fixture(),
        )?)
        .act(Act::keys("cmd-s")),
        |scenario| {
            scenario
                .act(Act::Type {
                    target: Query::role(RoleName::Textbox).named("Prompt instructions"),
                    text: " And today.".to_owned(),
                })
                .act(Act::keys("cmd-s"))
        },
        // Escape leaves the saved prompt.
        [Act::keys("escape")],
        Query::role(RoleName::Option).named("Daily standup"),
    ));
    // A context saved, then a second one, whose save's re-read fails. Deleting the second
    // closes it at both widths (a compact window shows the open Context in the list's place);
    // its re-read fails too, and the deleted Context is neither listed nor opened again.
    scenarios.push(
        refresh_failed(
            &StateRoute::CONTEXTS,
            save_context(
                Scenario::new(ScenarioRoute::Contexts, "refresh-failed", fixture())?
                    .act(Act::Click(create_first_context())),
                "Release prep",
            ),
            // ⌘N, since a compact window shows the open Context without the toolbar.
            |scenario| save_context(scenario.act(Act::keys("cmd-n")), "Scratch"),
            [
                Act::Click(button("More actions")),
                Act::Click(Query::role(RoleName::Menuitem).named("Delete context")),
                Act::Click(button("Delete")),
            ],
            Query::role(RoleName::Option).named("Release prep, ~7 tokens"),
        )
        // No other row: the deleted Context is not listed.
        .expect(Expectation::Count {
            query: Query::role(RoleName::Option),
            count: 1,
        })
        // One status: the list's, never the deleted Context's own.
        .expect(Expectation::Count {
            query: Query::role(RoleName::Native(gpui::Role::Status)).named(REFRESH_FAILED),
            count: 1,
        })
        .expect(Expectation::Never(by_id("context-refresh-failed"))),
    );
    Ok(scenarios)
}

/// What the state scenarios of one route look for.
struct StateRoute {
    route: ScenarioRoute,
    /// The list's page read.
    page: ContentRead,
    /// The skeleton's status while the first read runs.
    loading: &'static str,
    /// The element ids of the first-load error, of the route's empty state, and of the
    /// status a failed re-read leaves above the rows.
    load_error: &'static str,
    empty_state: &'static str,
    refresh_failed: &'static str,
}

impl StateRoute {
    const PROMPTS: Self = Self {
        route: ScenarioRoute::Prompts,
        page: ContentRead::PromptPage,
        loading: "Loading prompts",
        load_error: "prompts-load-error",
        empty_state: "prompts-empty-state",
        refresh_failed: "prompts-refresh-failed",
    };
    const CONTEXTS: Self = Self {
        route: ScenarioRoute::Contexts,
        page: ContentRead::ContextCollections,
        loading: "Loading contexts",
        load_error: "contexts-load-error",
        empty_state: "contexts-empty-state",
        refresh_failed: "contexts-refresh-failed",
    };

    /// Every page read answers `answer`.
    const fn fault(&self, answer: FaultAnswer) -> ReadFault {
        ReadFault::content(self.page, answer)
    }
}

/// A route's loading, error, and busy states. The fixture
/// holds no Prompts or Contexts, so once read the route shows its empty state.
fn states(route: &StateRoute) -> Result<Vec<Scenario>, InvalidScenarioId> {
    let fixture = || Seed::Fixture(LIBRARY_FIXTURE.to_owned());
    let try_again = || Query::role(RoleName::Button).named(TRY_AGAIN);
    Ok(vec![
        // A read that never answers: the skeleton, and nothing else.
        Scenario::new(route.route, "loading", fixture())?
            .fault(route.fault(FaultAnswer::Hold))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status)).named(route.loading),
            ))
            .expect(Expectation::Absent(by_id(route.load_error)))
            .expect(Expectation::Absent(by_id(route.empty_state))),
        // The first read fails: the error and its retry, never the empty state.
        Scenario::new(route.route, "load-failed", fixture())?
            .fault(route.fault(FaultAnswer::Fail))
            .expect(Expectation::Present(Query {
                id: Some(route.load_error.to_owned()),
                ..Query::role(RoleName::Native(gpui::Role::Alert))
            }))
            .expect(Expectation::Present(try_again()))
            .expect(Expectation::Absent(by_id(route.empty_state))),
        // A busy Library is retried quietly until it answers: three busy answers cover every
        // opening read, so the read the route keeps is busy at least once, and it answers
        // within the backoff. No frame offers a retry or shows an alert; the read's answer is
        // the empty state.
        Scenario::new(route.route, "busy-recovers", fixture())?
            .fault(route.fault(FaultAnswer::Busy).times(3))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(by_id(route.empty_state)))
            .expect(Expectation::Never(try_again()))
            .expect(Expectation::Never(Query::role(RoleName::Native(
                gpui::Role::Alert,
            ))))
            .expect(Expectation::Never(by_id(route.load_error))),
    ])
}

/// A failed re-read with rows shown: the rows stay, with "Couldn’t refresh" and Try again above
/// them, and the route's full-page error never shows. The list read fails only once it holds a
/// row (`after_rows`), so however many reads opening the route takes, the first to fail is the
/// re-read after the second change. `back_to_list` returns to the list, which a compact window
/// shows in the item's place.
fn refresh_failed(
    route: &StateRoute,
    scenario: Scenario,
    second_change: impl FnOnce(Scenario) -> Scenario,
    back_to_list: impl IntoIterator<Item = Act>,
    row: Query,
) -> Scenario {
    back_to_list
        .into_iter()
        .fold(
            second_change(scenario.fault(route.fault(FaultAnswer::Fail).after_rows())),
            Scenario::act,
        )
        // Only the row the failed re-read kept.
        .expect(Expectation::Count {
            query: row,
            count: 1,
        })
        .expect(Expectation::Present(Query {
            id: Some(route.refresh_failed.to_owned()),
            ..Query::role(RoleName::Native(gpui::Role::Status)).named(REFRESH_FAILED)
        }))
        .expect(Expectation::Present(button(TRY_AGAIN)))
        .expect(Expectation::Never(by_id(route.load_error)))
}

/// The node with element id `id`.
fn by_id(id: &str) -> Query {
    Query {
        id: Some(id.to_owned()),
        ..Query::default()
    }
}

/// The routes' content and editing scenarios.
#[expect(clippy::too_many_lines, reason = "one flat list of scenarios")]
fn content() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let fixture = || Seed::Fixture(LIBRARY_FIXTURE.to_owned());
    Ok(vec![
        // An open Library without Prompts offers creation twice: the toolbar and the empty
        // state's call to action (a Library-less shell shows only the toolbar's). Screen
        // readers find the page by its heading, which is not drawn.
        Scenario::new(ScenarioRoute::Prompts, "empty", fixture())?
            .expect(Expectation::Count {
                query: Query::role(RoleName::Button).named("New prompt"),
                count: 2,
            })
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("Prompts"),
            )),
        // An open Library without Contexts offers creating, importing, and the agent command.
        Scenario::new(ScenarioRoute::Contexts, "empty", fixture())?
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("Contexts"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Button).named("New context"),
                count: 2,
            })
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Import folder"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Copy the request"),
            ))
            // The save hint is plain words any connected harness acts on, naming none.
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Note)).named(
                    "End a good AI session by asking Save this session as a Kitling context",
                ),
            )),
        // A new prompt opens an editor that fits the window: at the compact width it replaces
        // the list, with a way back (the frame rules fail any control past the window's edge).
        Scenario::new(ScenarioRoute::Prompts, "new", fixture())?
            .act(Act::Click(create_first_prompt()))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Prompt name"),
            )),
        // Without a Library, Prompts offers the File menu's Choose Library as a button.
        Scenario::new(ScenarioRoute::Prompts, "no-library", Seed::EmptyLibrary)?.expect(
            Expectation::Present(Query::role(RoleName::Button).named("Choose Library")),
        ),
        // A written, unsaved prompt offers Cancel and Save, as the Resource editor does. Beside
        // the list (regular width) it is the list's selected row, by its typed name; the compact
        // width shows the editor alone, so `shell::responsive_layout_tests` checks the row at
        // both widths.
        write_prompt(Scenario::new(ScenarioRoute::Prompts, "draft", fixture())?)
            .expect(Expectation::Present(button("Cancel")))
            .expect(Expectation::Absent(button("Discard")))
            .expect(Expectation::Present(button("Save"))),
        // Escape leaves a new prompt with nothing written at once: the empty state is back.
        Scenario::new(ScenarioRoute::Prompts, "escape-new", fixture())?
            .act(Act::Click(create_first_prompt()))
            .act(Act::keys("escape"))
            .expect(Expectation::Absent(
                Query::role(RoleName::Textbox).named("Prompt name"),
            ))
            .expect(Expectation::Present(create_first_prompt())),
        // Escape on a written prompt asks first, in the window; the draft stays until answered.
        write_prompt(Scenario::new(
            ScenarioRoute::Prompts,
            "escape-draft",
            fixture(),
        )?)
        .act(Act::keys("escape"))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::AlertDialog))
                .named("Discard unsaved changes?"),
        ))
        .expect(Expectation::Present(button("Keep editing")))
        // The editor stays drawn behind the question, but out of reach: a screen reader stays
        // in the dialog until it is answered.
        .expect(Expectation::Absent(
            Query::role(RoleName::Textbox).named("Prompt name"),
        )),
        // Answered with Discard changes, the draft and its row are gone.
        write_prompt(Scenario::new(
            ScenarioRoute::Prompts,
            "escape-discard",
            fixture(),
        )?)
        .act(Act::keys("escape"))
        .act(Act::Click(button("Discard changes")))
        .expect(Expectation::Absent(
            Query::role(RoleName::Textbox).named("Prompt name"),
        ))
        .expect(Expectation::Absent(
            Query::role(RoleName::Option).named("Daily standup, unsaved changes"),
        )),
        // Tab leaves the instructions (it does not indent them), so every control stays in
        // reach of the keyboard: Activate reaches Cancel from the instructions by Tab alone, then
        // presses Return. Cancel throws the draft away without asking, as the Resource editor's
        // does.
        write_prompt(Scenario::new(
            ScenarioRoute::Prompts,
            "keyboard-reach",
            fixture(),
        )?)
        .act(Act::Activate(button("Cancel")))
        .expect(Expectation::Absent(Query::role(RoleName::Native(
            gpui::Role::AlertDialog,
        ))))
        .expect(Expectation::Absent(
            Query::role(RoleName::Textbox).named("Prompt name"),
        )),
        // Saved with ⌘S, the prompt is the Library's: its actions replace Cancel and Save.
        write_prompt(Scenario::new(ScenarioRoute::Prompts, "saved", fixture())?)
            .act(Act::keys("cmd-s"))
            .expect(Expectation::Present(button("More actions")))
            .expect(Expectation::Absent(button("Save"))),
        // New context asks for its name first, in a dialog named by its title.
        Scenario::new(ScenarioRoute::Contexts, "new", fixture())?
            .act(Act::Click(create_first_context()))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Dialog)).named("New context"),
            ))
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Name (required)"),
            ))
            .expect(Expectation::Present(button("Cancel"))),
        // A saved context opens with its empty notes and files, each offering how to add them.
        save_context(
            Scenario::new(ScenarioRoute::Contexts, "saved", fixture())?
                .act(Act::Click(create_first_context())),
            "Release prep",
        )
        .expect(Expectation::Present(button("Note")))
        .expect(Expectation::Present(button("Choose project")))
        .expect(Expectation::Present(button("Copy command"))),
    ])
}

fn button(name: &str) -> Query {
    Query::role(RoleName::Button).named(name)
}

/// The empty state's New prompt (the toolbar has one too).
fn create_first_prompt() -> Query {
    Query {
        id: Some("create-first-prompt".to_owned()),
        ..Query::role(RoleName::Button)
    }
}

/// The empty state's New context (the toolbar has one too).
fn create_first_context() -> Query {
    Query {
        id: Some("create-first-context".to_owned()),
        ..Query::role(RoleName::Button)
    }
}

/// `scenario`, whose New context dialog is open, with the context named `title` and saved.
fn save_context(scenario: Scenario, title: &str) -> Scenario {
    scenario
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Name (required)"),
            text: title.to_owned(),
        })
        .act(Act::Click(button("Save")))
}

/// `scenario` with a new prompt named and written, not yet saved.
fn write_prompt(scenario: Scenario) -> Scenario {
    scenario
        .act(Act::Click(create_first_prompt()))
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Prompt name"),
            text: "Daily standup".to_owned(),
        })
        .act(Act::Type {
            target: Query::role(RoleName::Textbox).named("Prompt instructions"),
            text: "Summarize what I did yesterday.".to_owned(),
        })
}
