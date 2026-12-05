//! Verify scenarios for the Resources route (docs/agent-verification.md). The fixture Library
//! holds the eleven Resources in `apps/desktop/tests/fixtures/library-source/fixture.json`.

use crate::routes::library::harness_line::{NO_HARNESS_YET, SET_UP_HARNESSES};
use crate::routes::paged_query_collection::TRY_AGAIN;
use crate::verify::scenario::{LIBRARY_FIXTURE, Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

/// How many Resources the fixture Library holds.
const FIXTURE_RESOURCES: usize = 11;

fn fixture() -> Seed {
    Seed::Fixture(LIBRARY_FIXTURE.to_owned())
}

/// A Resource row by its accessible name.
/// The row holding Claude's attempts at Code Review in `Seed::AgentEvals`.
const ATTEMPTS_ROW: &str = "Claude tried 4 versions · best: Better on evals, not published";

/// Code Review's version history in `Seed::AgentEvals`, opened from its Versions fact.
fn versions_with_attempts(state: &str) -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Resources, state, Seed::AgentEvals)?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(versions_fact())),
    )
}

fn row(name: &str) -> Query {
    Query::role(RoleName::Listitem).named(name)
}

/// The attempt the fixture's run found better than the published version.
const BETTER_ATTEMPT: &str = "Attempt 3 · tried just now, Better on evals, not published";

fn button(name: &str) -> Query {
    Query::role(RoleName::Button).named(name)
}

/// A sidebar navigation item: the sidebar is a tree.
fn tree_item(name: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::TreeItem)).named(name)
}

/// The sort control's name under the default order.
const SORT_NAME: &str = "Sort by Name";

/// Set up harnesses, a link to Settings' Harnesses page: the Library's while no harness gets it.
fn set_up_harnesses() -> Query {
    Query::role(RoleName::Link).named(SET_UP_HARNESSES)
}

/// The details' own Set up harnesses, a button, shown where the Library's line is not.
fn details_set_up_harnesses() -> Query {
    button(SET_UP_HARNESSES)
}

/// The Versions fact: one button named by its words ("2 versions · changed 1d ago"), which
/// opens the version history.
fn versions_fact() -> Query {
    Query {
        id: Some("resource-versions-fact".to_owned()),
        ..Query::default()
    }
}

/// The version history's heading.
const VERSION_HISTORY: &str = "Version history";

/// A Skill's More actions → Delete, which names what it deletes and opens its sheet.
const DELETE_SKILL: &str = "Delete skill…";

fn search_box() -> Query {
    Query::role(RoleName::Textbox).named("Search resources")
}

/// The seeded Project's only skill, `deploy`, as its row in the Project's list.
fn deploy_row() -> Query {
    row("deploy, Skill in the Library")
}

/// `deploy`'s More actions → Delete in a frame seeded with `seed`, its plan read.
fn delete_sheet(state: &str, seed: Seed) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Resources, state, seed)?
        .act(Act::Click(deploy_row()))
        .act(Act::Click(button("More actions")))
        .act(Act::Click(
            Query::role(RoleName::Menuitem).named(DELETE_SKILL),
        ))
        .act(Act::WaitMs(500)))
}

/// The Resources route's scenarios.
pub(crate) fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok([
        browsing()?,
        details_and_views()?,
        tab_out()?,
        sorting()?,
        states()?,
        projects()?,
        harness_unreadable()?,
        suggested_projects()?,
        approval_links()?,
        share()?,
        open_archive()?,
        select_many()?,
        turn_off()?,
        pending_changes()?,
        tags()?,
        update_check()?,
        update_changes()?,
        harness_edits()?,
        help()?,
        add_from_git()?,
    ]
    .concat())
}

/// Add from Git (File › Add from Git, ⌥⌘I) takes GitHub's short form (L12): `owner/repo@skill`
/// resolves as it is typed, and a text that is no form Kitling reads is refused with every
/// form named. Nothing is fetched: the verify app has no `git`.
fn add_from_git() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::library::add_from_git::{CONTINUE, NOT_A_LINK, URL_LABEL};
    let typed = |state: &str, text: &str| -> Result<Scenario, InvalidScenarioId> {
        Ok(Scenario::new(ScenarioRoute::Resources, state, fixture())?
            .act(Act::keys("cmd-alt-i"))
            .act(Act::WaitMs(300))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named(URL_LABEL),
                text: text.to_owned(),
            }))
    };
    Ok(vec![
        typed("add-from-git-short-form", "acme/skills@code-review")?.expect(Expectation::Present(
            Query {
                id: Some("add-from-git-short-form".to_owned()),
                ..Query::name("Skill code-review in github.com/acme/skills")
            },
        )),
        typed("add-from-git-not-a-link", "./skills")?
            .act(Act::Click(button(CONTINUE)))
            .expect(Expectation::Present(Query::name(NOT_A_LINK)))
            .expect(Expectation::Absent(Query {
                id: Some("add-from-git-short-form".to_owned()),
                ..Query::default()
            })),
    ])
}

/// After an unclean exit a toast floats bottom-right, offering to report it (L10); the first
/// window after an update shows What's new (L11).
fn help() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::settings::help_presenters::{
        QUIT_UNEXPECTEDLY, REPORT_A_PROBLEM, REPORT_PROBLEM, UNEXPECTED_QUIT, whats_new_title,
    };
    use crate::verify::scenario::HelpSeed;
    let report = format!("{REPORT_PROBLEM}: {QUIT_UNEXPECTEDLY}");
    Ok(vec![
        Scenario::new(
            ScenarioRoute::Resources,
            "crash-notice",
            Seed::Help(HelpSeed::CrashedLastTime),
        )?
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Alert)).named(QUIT_UNEXPECTEDLY),
        ))
        .expect(Expectation::Present(button(&report)))
        .expect(Expectation::Present(button("Dismiss notification"))),
        // Report problem opens the sheet with a pill saying what happened.
        Scenario::new(
            ScenarioRoute::Resources,
            "crash-notice-report",
            Seed::Help(HelpSeed::CrashedLastTime),
        )?
        .act(Act::Click(button(&report)))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Dialog)).named(REPORT_A_PROBLEM),
        ))
        .expect(Expectation::Present(Query {
            id: Some("report-trigger".to_owned()),
            ..Query::role(RoleName::Native(gpui::Role::Label)).named(UNEXPECTED_QUIT)
        })),
        Scenario::new(
            ScenarioRoute::Resources,
            "whats-new",
            Seed::Help(HelpSeed::UpdatedFromEarlier),
        )?
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Dialog))
                .named(whats_new_title(crate::routes::settings::whats_new::VERSION)),
        ))
        // Done holds the focus, not Read all changes, so only the primary action is ringed.
        .expect(Expectation::Focused(button("Done"))),
        // Tab still reaches Read all changes.
        Scenario::new(
            ScenarioRoute::Resources,
            "whats-new-tab",
            Seed::Help(HelpSeed::UpdatedFromEarlier),
        )?
        .act(Act::keys("tab"))
        .expect(Expectation::Focused(Query::role(RoleName::Link).named(
            format!(
                "{}, opens in your browser",
                crate::routes::settings::help_presenters::READ_ALL_CHANGES
            ),
        ))),
    ])
}

/// A frame seeded with an edit to a copy Kitling delivered (L6), Code Review's details open.
fn harness_edit(
    state: &str,
    seed: crate::verify::scenario::HarnessEditSeed,
    row_name: &str,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Resources, state, Seed::HarnessEdit(seed))?
            .act(Act::WaitMs(3_000))
            .act(Act::Click(row(row_name)))
            .act(Act::WaitMs(500)),
    )
}

/// Edited in a harness (L6): an edit taken in reads as a plain fact on its row; residual
/// unreadable edits show "Not synced: …" with Show in Finder on Resource details without a
/// "Needs you" row lead; synced copies leave a quiet note under Versions and arm the one-time
/// Library sync notice (D1/D11).
fn harness_edits() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::resources::resource_presenters::{KEEP_THEIRS, SHOW_COPY_IN_FINDER};
    use crate::verify::scenario::HarnessEditSeed;
    Ok(vec![
        // Cursor's edit became the current version: the row says so, with no warning, and
        // nothing waits on the details.
        harness_edit(
            "edited-in-harness",
            HarnessEditSeed::TakenIn,
            "Code Review, Skill in the Library, Edited in Cursor, just now",
        )?
        .expect(Expectation::Absent(button("Use Kitling's version")))
        .expect(Expectation::Absent(button(KEEP_THEIRS))),
        // Cursor's copy no longer reads: residual "Not synced: …" with Show in Finder only.
        harness_edit(
            "edit-unreadable",
            HarnessEditSeed::Unreadable,
            "Code Review, Skill in the Library",
        )?
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Group))
                .named("Not synced: Cursor's copy can't be read (its frontmatter isn't valid)."),
        ))
        .expect(Expectation::Present(button(SHOW_COPY_IN_FINDER)))
        .expect(Expectation::Absent(button("Use Kitling's version")))
        .expect(Expectation::Absent(button("Keep Cursor's"))),
        // A copy backed up before syncing leaves one calm note under Versions with View.
        Scenario::new(
            ScenarioRoute::Resources,
            "detail-saved-copy-note",
            Seed::SavedCopy,
        )?
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Status))
                .named("Cursor's copy was saved in Version history"),
        ))
        .expect(Expectation::Present(button("View Cursor's saved copy")))
        .expect(Expectation::Absent(button("Use Kitling's version")))
        .expect(Expectation::Absent(button(KEEP_THEIRS))),
        // One-time D1 Library sync notice when automatic sync backed up differing copies, with
        // Dismiss to silence it permanently.
        Scenario::new(
            ScenarioRoute::Resources,
            "auto-sync-notice",
            Seed::HarnessEdit(HarnessEditSeed::Synced),
        )?
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Status))
                .named("Kitling synced 2 copies; their previous versions are in Version history"),
        ))
        .expect(Expectation::Present(Query {
            id: Some("library-auto-sync-notice-dismiss".to_owned()),
            ..button("Dismiss")
        })),
    ])
}

/// A word only the seeded Release notes' description holds, so a search lists it alone, apart
/// from the fixture's own Release Notes. Rows sharing a name are told apart by their random
/// id, so the one row the search leaves is clicked by its role.
const SEEDED_RELEASE_NOTES: &str = "Writes";

/// Release notes, installed from Kitling's catalog, with its update applied or waiting as
/// `seed` says, its details opened by searching for the word only its description holds.
fn release_notes_details(
    state: &str,
    seed: crate::verify::scenario::SourceUpdateSeed,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Resources, state, Seed::SourceUpdate(seed))?
            .act(Act::Type {
                target: search_box(),
                text: SEEDED_RELEASE_NOTES.to_owned(),
            })
            .act(Act::Click(Query::role(RoleName::Listitem))),
    )
}

/// Release notes with its update applied, then Version history on the version the update made.
fn release_notes_update(
    state: &str,
    seed: crate::verify::scenario::SourceUpdateSeed,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(release_notes_details(state, seed)?
        .act(Act::Click(versions_fact()))
        .act(Act::Click(button(
            "Received from release-notes, just now, current version",
        )))
        .act(Act::WaitMs(500)))
}

/// What an update changed (L5): Version history on the version the update made, and the
/// banner's See changes on a waiting update, on what it would change.
fn update_changes() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::verify::scenario::SourceUpdateSeed;
    let file = |name: &str| Query::role(RoleName::Listitem).named(name);
    let heading = |name: &str| Query::role(RoleName::Heading).named(name);
    Ok(vec![
        // The applied update: SKILL.md's counts and lines, and its image in words.
        release_notes_update("version-diff", SourceUpdateSeed::Applied)?
            .expect(Expectation::Present(heading(
                "Changed from the version before",
            )))
            .expect(Expectation::Present(file("SKILL.md, +3 −1")))
            .expect(Expectation::Present(file("assets/example.png, changed")))
            .expect(Expectation::Absent(button("Use this version"))),
        // A new script says it runs code; SKILL.md's declined tool says it isn't allowed
        // yet, with Allow beside it.
        release_notes_update("version-diff-script", SourceUpdateSeed::Script)?
            .expect(Expectation::Present(file(
                "scripts/check.sh, new · runs code",
            )))
            .expect(Expectation::Present(file(
                "SKILL.md, +2 −0 · not allowed yet",
            )))
            .expect(Expectation::Present(button("Allow"))),
        // A long update counts its every line; the first 200 show in place (Show all, below
        // them, is pinned by `long_changes_show_their_first_200_lines_then_show_all`).
        release_notes_update("version-diff-long", SourceUpdateSeed::Long)?
            .expect(Expectation::Present(file("SKILL.md, +263 −0"))),
        // Updates paused: the banner's See changes shows the waiting update above the current
        // version, before Use update.
        release_notes_details("update-waiting-see-changes", SourceUpdateSeed::Waiting)?
            .act(Act::Click(button("See changes")))
            .act(Act::WaitMs(500))
            .expect(Expectation::Present(button(
                "Update waiting · not used yet",
            )))
            .expect(Expectation::Present(heading("What the update changes")))
            .expect(Expectation::Present(file("SKILL.md, +1 −0"))),
    ])
}

/// The details' card while a skill's update waits on its eval check (docs/evals-plan.md, E12).
fn update_check() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let card = |name: &str| Query {
        id: Some("resource-update-check-banner".to_owned()),
        ..Query::role(RoleName::Native(gpui::Role::Status)).named(name)
    };
    Ok(vec![
        // The check goes: its row and card say so, with what it runs and the time left.
        Scenario::new(
            ScenarioRoute::Resources,
            "update-waits-check",
            Seed::EvalsUpdateChecking,
        )?
        .act(Act::Type {
            target: search_box(),
            text: SEEDED_RELEASE_NOTES.to_owned(),
        })
        .act(Act::Click(Query::role(RoleName::Listitem)))
        .expect(Expectation::Present(card(
            "Update to v2 waits for its check. Running the 3 cases v1 passed every time, in \
             Claude Code, haiku. About 4 min left.",
        ))),
        // The check was stopped: the card says so, with Run check again and Use the update
        // anyway, and the follow banner no longer says Evals is testing it.
        Scenario::new(
            ScenarioRoute::Resources,
            "update-check-stopped",
            Seed::EvalsUpdateCheckStopped,
        )?
        .act(Act::Type {
            target: search_box(),
            text: SEEDED_RELEASE_NOTES.to_owned(),
        })
        .act(Act::Click(Query::role(RoleName::Listitem)))
        .expect(Expectation::Present(card(
            "Check stopped. The update to v2 waits. Its check stopped before it finished.",
        )))
        .expect(Expectation::Present(button("Run check again")))
        .expect(Expectation::Present(button("Use the update anyway"))),
        // The check found it too close to call: See cases and Use the update anyway.
        Scenario::new(
            ScenarioRoute::Resources,
            "update-check-too-close",
            Seed::EvalsUpdateTooClose,
        )?
        .act(Act::Type {
            target: search_box(),
            text: SEEDED_RELEASE_NOTES.to_owned(),
        })
        .act(Act::Click(Query::role(RoleName::Listitem)))
        .expect(Expectation::Present(button("See cases")))
        .expect(Expectation::Present(button("Use the update anyway"))),
    ])
}

/// Select on the toolbar, then Code Review's row and SQL Review's checkbox.
fn selecting_two(state: &str) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Resources, state, fixture())?
        .act(Act::Click(button("Select")))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(
            Query::role(RoleName::Checkbox).named("Select SQL Review"),
        )))
}

/// Selecting several Resources (docs/library-clarity-plan.md, Phase 5).
fn select_many() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // The selection bar replaces the toolbar: the count and Select all on the left, the
        // kind's Delete and Done on the right; every row carries a checkbox.
        selecting_two("select-many")?
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status)).named("2 selected"),
            ))
            .expect(Expectation::Present(button(&format!(
                "Select all {FIXTURE_RESOURCES}"
            ))))
            .expect(Expectation::Present(button("Delete 2 skills")))
            .expect(Expectation::Present(button("Done selecting")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Checkbox),
                count: FIXTURE_RESOURCES,
            })
            .expect(Expectation::Absent(search_box()))
            .expect(Expectation::Absent(
                Query::role(RoleName::Heading).named("Code Review"),
            )),
        // Delete opens the bulk Delete sheet over the selection.
        selecting_two("select-many-delete")?
            .act(Act::Click(button("Delete 2 skills")))
            .act(Act::WaitMs(500))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Dialog))
                    .named("Delete 2 skills everywhere?"),
            ))
            .expect(Expectation::Focused(button("Cancel"))),
    ])
}

/// The Off line of the details, named by its words.
fn off_line(text: &str) -> Query {
    Query {
        id: Some("resource-off".to_owned()),
        ..Query::role(RoleName::Native(gpui::Role::Group)).named(text)
    }
}

/// Code Review's More actions → Turn off in a frame seeded with `seed`, once it took.
fn turned_off(state: &str, seed: Seed) -> Result<Scenario, InvalidScenarioId> {
    use crate::routes::resources::resource_presenters::TURN_OFF;
    Ok(Scenario::new(ScenarioRoute::Resources, state, seed)?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(button("More actions")))
        .act(Act::Click(Query::role(RoleName::Menuitem).named(TURN_OFF)))
        .act(Act::WaitMs(1_500)))
}

/// Turn off (docs/library-control-plan.md, Phase 2): a Skill, Agent or Command stays in the
/// Library and no harness loads it.
fn turn_off() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::resources::resource_presenters::{TURN_OFF, TURN_ON};
    Ok(vec![
        // More actions offers Turn off just above Delete; an Instruction's menu has none.
        Scenario::new(ScenarioRoute::Resources, "turn-off-menu", fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(button("More actions")))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named(TURN_OFF),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named(DELETE_SKILL),
            )),
        // Turned off, the details lead with the Off line and its Turn on; More actions does
        // not repeat it.
        turned_off("off-details", fixture())?
            .expect(Expectation::Present(off_line("Off · in your Library only")))
            .expect(Expectation::Present(button(TURN_ON)))
            .expect(Expectation::Absent(Query::role(RoleName::Menuitem))),
        // Cursor's copy of Code Review was edited there, so Turn off leaves it and says so.
        turned_off(
            "off-own-copy",
            Seed::HarnessEdit(crate::verify::scenario::HarnessEditSeed::Unreadable),
        )?
        .expect(Expectation::Present(off_line(
            "Off · Cursor still has your own copy",
        ))),
        // An Off row keeps its name and says Off before its description; Filters › Off lists
        // only Off Resources, with a chip beside Filters.
        turned_off("off-row-and-filter", fixture())?
            // Back to the whole list, as a compact window shows the details in its place.
            .act(Act::keys("escape"))
            .act(Act::Click(button("Filters")))
            .act(Act::Click(Query::role(RoleName::Menuitem).named("Off")))
            .act(Act::WaitMs(1_000))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Off filter"),
            ))
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library, Off",
            )))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 1,
            }),
        // With an Instruction among the selection, Turn off counts only the rest.
        selecting_with_instruction("select-turn-off")?
            .expect(Expectation::Present(button("Turn off 2")))
            .expect(Expectation::Present(button("Delete 3 resources"))),
        // Turn off acts on those two; once they are off it reads Turn on.
        selecting_with_instruction("select-turned-off")?
            .act(Act::Click(button("Turn off 2")))
            .act(Act::WaitMs(1_500))
            .expect(Expectation::Present(button("Turn on 2")))
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library, Off",
            )))
            .expect(Expectation::Present(row(
                "SQL Review, Skill in the Library, Off",
            ))),
    ])
}

/// A change shows its result from the click (docs/resource-changes-plan.md, Phase 3). With its
/// write held, Turn off marks its rows Off and a Delete takes its rows from the list; a change
/// the Library refuses shows its rows as they are again, with one notice.
fn pending_changes() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let write = |answer| ReadFault::new(OperationKind::Mutate, answer);
    let delete_now = Query {
        id: Some("delete-sheet-delete".to_owned()),
        ..button("Delete 2 skills")
    };
    Ok(vec![
        selecting_with_instruction("pending-off")?
            .fault(write(FaultAnswer::Hold))
            .act(Act::Click(button("Turn off 2")))
            .act(Act::WaitMs(500))
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library, Off",
            )))
            .expect(Expectation::Present(row(
                "SQL Review, Skill in the Library, Off",
            )))
            .expect(Expectation::Present(button("Turn on 2"))),
        selecting_two("pending-delete")?
            .fault(write(FaultAnswer::Hold))
            .act(Act::Click(button("Delete 2 skills")))
            .act(Act::WaitMs(500))
            .act(Act::Click(delete_now))
            .act(Act::WaitMs(500))
            .expect(Expectation::Absent(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Absent(row("SQL Review, Skill in the Library")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_RESOURCES - 2,
            }),
        selecting_with_instruction("failed-off-restores")?
            .fault(write(FaultAnswer::Fail))
            .act(Act::Click(button("Turn off 2")))
            .act(Act::WaitMs(500))
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Present(row(
                "SQL Review, Skill in the Library",
            )))
            .expect(Expectation::Present(button("Turn off 2")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Alert)).named(
                    "Couldn’t turn off Code Review and SQL Review: failed (a verify fault).",
                ),
            )),
    ])
}

/// The sidebar's item for a tag, by its accessible name ("review, 2 resources").
fn sidebar_tag(name: &str) -> Query {
    tree_item(name)
}

/// The review tag's page, opened from Code Review's details (the compact window hides the
/// sidebar), in a frame seeded with `seed`.
fn review_page(state: &str, seed: Seed) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Resources, state, seed)?
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(button("Open tag review")))
        .act(Act::WaitMs(1_000)))
}

/// Tags (docs/library-control-plan.md, Phase 3): chips in the details, Filters › Tag, tagging
/// the selection, and a tag's page with its Turn off, Rename tag and Remove tag.
fn tags() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::library::tag_presenters::{RENAME, RENAME_TAG, TAG_MORE_ACTIONS};
    let heading = |name: &str| Query::role(RoleName::Heading).named(name);
    Ok(vec![
        // The details' Tags row: one button per tag, each opening the tag's page.
        Scenario::new(ScenarioRoute::Resources, "tags-details", fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(button("Open tag review")))
            .expect(Expectation::Present(button("Open tag quality"))),
        // Filters › Tag lists each tag with its count, then Untagged; choosing one filters by
        // it with a "Tag is review" chip.
        Scenario::new(ScenarioRoute::Resources, "filters-tag", fixture())?
            .act(Act::Click(button("Filters")))
            .act(Act::Click(Query::role(RoleName::Menuitem).named("Tag")))
            .act(Act::Click(
                Query::role(RoleName::Menuitem).named("review, 2 resources"),
            ))
            .act(Act::WaitMs(1_000))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Tag is review filter"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 2,
            }),
        // Tag on the selection bar: a tag only some of the three carry shows a dash and
        // "2 of 3"; the list scrolls past the first eight.
        selecting_two("select-tag")?
            .act(Act::Click(
                Query::role(RoleName::Checkbox).named("Select Fix Lint"),
            ))
            .act(Act::Click(button("Tag")))
            .expect(Expectation::Present(
                Query::role(RoleName::Checkbox).named("database, 1 of 3"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Checkbox).named("quality, 2 of 3"),
            ))
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("New tag"),
            )),
        // A tag's page: its name, count and cost, and Turn off for its Skills, Agents and
        // Commands.
        review_page("tag-page", Seed::ClaudeCodeSessions)?
            .expect(Expectation::Present(heading("review")))
            .expect(Expectation::Present(button("Turn off these 2")))
            .expect(Expectation::Present(button(TAG_MORE_ACTIONS)))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 2,
            }),
        // With one of them off already: "1 of 2 is off" and Turn off the other one.
        turned_off("tag-page-some-off", fixture())?
            .act(Act::Click(button("Open tag review")))
            .act(Act::WaitMs(1_000))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status)).named("1 of 2 is off"),
            ))
            .expect(Expectation::Present(button("Turn off the other one"))),
        // ⋯ → Rename tag asks for the new name, its field focused.
        review_page("tag-rename-dialog", fixture())?
            .act(Act::Click(button(TAG_MORE_ACTIONS)))
            .act(Act::Click(
                Query::role(RoleName::Menuitem).named(RENAME_TAG),
            ))
            .act(Act::WaitMs(500))
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Tag name"),
            ))
            .expect(Expectation::Present(button(RENAME))),
        // Renamed, the page follows the new name and the old one leaves the sidebar.
        review_page("tag-rename", fixture())?
            .act(Act::Click(button(TAG_MORE_ACTIONS)))
            .act(Act::Click(
                Query::role(RoleName::Menuitem).named(RENAME_TAG),
            ))
            .act(Act::WaitMs(500))
            .act(Act::keys("cmd-a backspace"))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Tag name"),
                text: "code-review".to_owned(),
            })
            .act(Act::Click(button(RENAME)))
            .act(Act::WaitMs(1_500))
            .expect(Expectation::Present(heading("code-review")))
            .expect(Expectation::Absent(sidebar_tag("review, 2 resources"))),
        // The sidebar lists the five most used tags; Show 7 more lists the rest in place.
        Scenario::new(ScenarioRoute::Resources, "tags-show-more", fixture())?
            .only_at(gpui_verify::scenario::WidthClass::Regular)
            .act(Act::Click(tree_item("Show 7 more")))
            .expect(Expectation::Present(tree_item("Show fewer")))
            .expect(Expectation::Present(sidebar_tag("testing, 1 resource")))
            .expect(Expectation::Present(sidebar_tag("writing, 3 resources"))),
    ])
}

/// Select on the toolbar, then Code Review's row, and SQL Review's and the Project Conventions
/// Instruction's checkboxes.
fn selecting_with_instruction(state: &str) -> Result<Scenario, InvalidScenarioId> {
    Ok(selecting_two(state)?.act(Act::Click(
        Query::role(RoleName::Checkbox).named("Select Project Conventions"),
    )))
}

/// A Skill's More actions → Share on `row` in a frame seeded with `seed`.
fn share_menu(state: &str, seed: Seed, skill: &str) -> Result<Scenario, InvalidScenarioId> {
    use crate::routes::library::share_sheet::SHARE;
    Ok(Scenario::new(ScenarioRoute::Resources, state, seed)?
        .act(Act::Click(row(&format!("{skill}, Skill in the Library"))))
        .act(Act::Click(button("More actions")))
        .act(Act::Click(Query::role(RoleName::Menuitem).named(SHARE))))
}

/// [`share_menu`] on Code Review, then Add to a marketplace.
fn marketplace_sheet(
    state: &str,
    seed: crate::verify::scenario::MarketplaceSeed,
) -> Result<Scenario, InvalidScenarioId> {
    use crate::routes::library::share_sheet::ADD_TO_A_MARKETPLACE;
    Ok(share_menu(state, Seed::Marketplace(seed), "Code Review")?
        .act(Act::Click(button(ADD_TO_A_MARKETPLACE))))
}

/// The Share sheet's `index`th marketplace row, by its id: its name holds its folder, which
/// differs outside the verify sandbox.
fn marketplace_row(index: usize) -> Query {
    Query {
        id: Some(format!("share-marketplace-{index}")),
        ..Query::role(RoleName::Radio)
    }
}

/// Code Review's details in a frame where it was added to team-plugins, in `seed`'s state.
fn published(
    state: &str,
    seed: crate::verify::scenario::MarketplaceSeed,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Resources, state, Seed::Marketplace(seed))?
            .act(Act::Click(row("Code Review, Skill in the Library"))),
    )
}

/// Share (docs/marketplace-publishing-plan.md, Desktop): the sheet's two ways to share, the
/// marketplace sheet in each state a folder can be in, Done, an error, the Marketplace row in
/// each publication state, the changed-there dialog, and keyboard use.
#[allow(clippy::too_many_lines)] // One scenario per state, read top to bottom.
fn share() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::library::share_sheet::{
        ADD_TO_A_MARKETPLACE, CANCEL, DONE, EXPORT_A_COPY, MAKE_IT_A_MARKETPLACE, NO_MARKETPLACES,
        NOT_A_MARKETPLACE_YET, REPLACE_WITH_YOURS, SHOW_IN_FINDER, START_A_NEW_MARKETPLACE, add_to,
        added_line, changed_title, files_differ, files_to_add, marketplace_title, share_title,
    };
    use crate::verify::scenario::MarketplaceSeed;
    let status = |text: &str| Query::role(RoleName::Native(gpui::Role::Status)).named(text);
    let dialog = |name: &str| Query::role(RoleName::Native(gpui::Role::Dialog)).named(name);
    let alert_dialog = Query::role(RoleName::Native(gpui::Role::AlertDialog));
    Ok(vec![
        // Share offers the two ways to share, under the Skill's name.
        share_menu("share", fixture(), "Code Review")?
            .expect(Expectation::Present(dialog(&share_title("Code Review"))))
            .expect(Expectation::Present(button(EXPORT_A_COPY)))
            .expect(Expectation::Present(button(ADD_TO_A_MARKETPLACE))),
        // Escape closes it, and focus is back on More actions.
        share_menu("share-escape", fixture(), "Code Review")?
            .act(Act::keys("escape"))
            .expect(Expectation::Absent(dialog(&share_title("Code Review"))))
            .expect(Expectation::Focused(button("More actions"))),
        // Export a copy saves the Skill's folder as one file, then says where.
        share_menu(
            "share-exported",
            Seed::Marketplace(MarketplaceSeed::ExportCopy),
            "Code Review",
        )?
        .act(Act::Click(button(EXPORT_A_COPY)))
        .expect(Expectation::Present(status("Saved code-review.zip.")))
        .expect(Expectation::Present(button(SHOW_IN_FINDER)))
        .expect(Expectation::Present(button(DONE))),
        // Every marketplace Kitling knows as one radio group: the one it can add to first and
        // chosen, one that isn't a marketplace yet, and two it can't use, each saying why.
        marketplace_sheet("share-marketplaces", MarketplaceSeed::Candidates)?
            .expect(Expectation::Present(dialog(&marketplace_title(
                "Code Review",
            ))))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Radio),
                count: 4,
            })
            .expect(Expectation::Disabled(marketplace_row(2)))
            .expect(Expectation::Present(button(&add_to("team-plugins"))))
            .expect(Expectation::Present(button(&files_to_add(5)))),
        // The disclosure lists the files the publish writes.
        marketplace_sheet("share-files", MarketplaceSeed::Candidates)?
            .act(Act::Click(button(&files_to_add(5))))
            .expect(Expectation::Present(Query::name(
                "skills/code-review/SKILL.md",
            ))),
        // The arrow keys move the choice; a folder with no catalog says so beside an icon,
        // and the action becomes Make it a marketplace.
        marketplace_sheet("share-not-a-marketplace", MarketplaceSeed::Candidates)?
            .act(Act::Click(marketplace_row(0)))
            .act(Act::keys("down"))
            .expect(Expectation::Present(status(NOT_A_MARKETPLACE_YET)))
            .expect(Expectation::Present(button(MAKE_IT_A_MARKETPLACE))),
        // No marketplace known: the sheet says so and offers only the folder pickers.
        marketplace_sheet("share-no-marketplaces", MarketplaceSeed::EmptyFolder)?
            .expect(Expectation::Present(status(NO_MARKETPLACES)))
            .expect(Expectation::Present(button(START_A_NEW_MARKETPLACE)))
            .expect(Expectation::Absent(Query {
                id: Some("share-publish".to_owned()),
                ..Query::default()
            })),
        // Start a new marketplace with an empty folder offers to make it one.
        marketplace_sheet("share-start-marketplace", MarketplaceSeed::EmptyFolder)?
            .act(Act::Click(button(START_A_NEW_MARKETPLACE)))
            .expect(Expectation::Present(marketplace_row(0)))
            .expect(Expectation::Present(button(MAKE_IT_A_MARKETPLACE))),
        // Adding ends on Done, a status saying the commit and push are the user's.
        marketplace_sheet("share-done", MarketplaceSeed::Candidates)?
            .act(Act::Click(button(&add_to("team-plugins"))))
            .expect(Expectation::Present(status(&added_line(
                "team-plugins",
                true,
            ))))
            .expect(Expectation::Present(button(SHOW_IN_FINDER)))
            .expect(Expectation::Present(button(DONE))),
        // A marketplace Kitling can't write to says why in the sheet, which stays open.
        marketplace_sheet("share-error", MarketplaceSeed::Unwritable)?
            .act(Act::Click(button(&add_to("team-plugins"))))
            .expect(Expectation::Present(Query {
                id: Some("share-error".to_owned()),
                ..Query::role(RoleName::Native(gpui::Role::Alert))
            }))
            .expect(Expectation::Present(button(CANCEL))),
        // Each Marketplace row state under Versions.
        // Waiting for the user's commit, the row opens the clone where that happens.
        published("marketplace-waiting", MarketplaceSeed::Waiting)?
            .expect(Expectation::Present(status(
                "team-plugins · waiting for you to commit",
            )))
            .expect(Expectation::Present(button(SHOW_IN_FINDER))),
        published("marketplace-published", MarketplaceSeed::Published)?
            .expect(Expectation::Present(status("team-plugins"))),
        published("marketplace-behind", MarketplaceSeed::Behind)?
            .expect(Expectation::Present(status(
                "team-plugins has an older version",
            )))
            .expect(Expectation::Present(button("Update it there"))),
        // Update it there brings the marketplace up to date; the commit is the user's.
        published("marketplace-updated", MarketplaceSeed::Behind)?
            .act(Act::Click(button("Update it there")))
            .expect(Expectation::Present(status(
                "team-plugins · waiting for you to commit",
            ))),
        published("marketplace-changed", MarketplaceSeed::ChangedThere)?
            .expect(Expectation::Present(status(
                "team-plugins has changes made outside Kitling",
            )))
            .expect(Expectation::Present(button(REPLACE_WITH_YOURS))),
        published("marketplace-missing", MarketplaceSeed::Missing)?
            .expect(Expectation::Present(status("Can't find team-plugins")))
            .expect(Expectation::Present(button("Locate"))),
        // Replace with yours asks first, naming what differs.
        published("marketplace-replace-dialog", MarketplaceSeed::ChangedThere)?
            .act(Act::Click(button(REPLACE_WITH_YOURS)))
            .expect(Expectation::Present(
                alert_dialog
                    .clone()
                    .named(changed_title("Code Review", "team-plugins")),
            ))
            .expect(Expectation::Present(button(&files_differ(1)))),
        // A skill from a source with new skills says so on its Source line, with Add and Skip.
        Scenario::new(
            ScenarioRoute::Resources,
            "source-new-skills",
            Seed::Marketplace(MarketplaceSeed::NewSkills),
        )?
        .act(Act::Click(row("ship-it, Skill in the Library")))
        .expect(Expectation::Present(status(
            "2 new skills in acme/team-plugins",
        )))
        .expect(Expectation::Present(button(
            "Add 2 new skills in acme/team-plugins",
        ))),
        // Cancel leaves the folder as it is.
        published("marketplace-replace-cancel", MarketplaceSeed::ChangedThere)?
            .act(Act::Click(button(REPLACE_WITH_YOURS)))
            .act(Act::Click(button(CANCEL)))
            .expect(Expectation::Absent(alert_dialog))
            .expect(Expectation::Present(status(
                "team-plugins has changes made outside Kitling",
            ))),
    ])
}

/// The app opened from an approval link an agent gave the user (`kitling://approval/<id>`):
/// the skill whose tools wait, with its banner asking Allow or Don't allow; or, for a request
/// already answered, the Library as it was and a notice that nothing waits.
fn approval_links() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::verify::scenario::ApprovalLinkSeed;
    Ok(vec![
        Scenario::new(
            ScenarioRoute::Resources,
            "approval-link",
            Seed::ApprovalLink(ApprovalLinkSeed::WaitingTools),
        )?
        .expect(Expectation::Present(by_id("resource-request-banner")))
        .expect(Expectation::Present(by_id("resource-request-allow")))
        .expect(Expectation::Present(by_id("resource-request-dont-allow"))),
        Scenario::new(
            ScenarioRoute::Resources,
            "approval-link-answered",
            Seed::ApprovalLink(ApprovalLinkSeed::Answered),
        )?
        .expect(Expectation::Absent(by_id("resource-request-banner")))
        .expect(Expectation::Present(row(
            "Commit Message, Skill in the Library",
        ))),
    ])
}

/// A shared skill (`.zip`) opened from Finder (Phase 4 of docs/library-clarity-plan.md): the
/// Install sheet opens on it, names the zip, asks about a taken name, and says why it refused a
/// zip with two skills. Opening it installs nothing.
fn open_archive() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::library::install_sheet_presenters::{
        CLOSE, INSTALL_CONFIRM, KEEP_BOTH, REPLACE_YOURS,
    };
    use crate::verify::scenario::OpenArchiveSeed;
    let opened = |state: &str, seed: OpenArchiveSeed| -> Result<Scenario, InvalidScenarioId> {
        Ok(
            Scenario::new(ScenarioRoute::Resources, state, Seed::OpenArchive(seed))?
                .act(Act::WaitMs(500)),
        )
    };
    let clash = Query::name("You already have a skill named Code Review, decision required");
    Ok(vec![
        // The source line reads "From Release Checklist.zip" (a text line, checked in the shot).
        opened("open-archive", OpenArchiveSeed::NewSkill)?
            .expect(Expectation::Present(button(INSTALL_CONFIRM)))
            .expect(Expectation::Absent(
                Query::role(RoleName::Radio).named(KEEP_BOTH),
            )),
        opened("open-archive-name-clash", OpenArchiveSeed::NameClash)?
            .expect(Expectation::Present(clash))
            .expect(Expectation::Present(
                Query::role(RoleName::Radio).named(KEEP_BOTH),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Radio).named(REPLACE_YOURS),
            ))
            .expect(Expectation::Disabled(button(INSTALL_CONFIRM))),
        // Keep both chosen: the sheet names what it adds it as (a text line, checked in the
        // shot), and Install is ready.
        opened(
            "open-archive-name-clash-keep-both",
            OpenArchiveSeed::NameClash,
        )?
        .act(Act::Click(Query::role(RoleName::Radio).named(KEEP_BOTH)))
        .expect(Expectation::Selected(
            Query::role(RoleName::Radio).named(KEEP_BOTH),
        ))
        .expect(Expectation::Present(Query::name(
            "You already have a skill named Code Review.",
        ))),
        opened("open-archive-refused", OpenArchiveSeed::TwoFolders)?
            .expect(Expectation::Present(Query::name(
                "This zip holds 2 skill folders. Open a zip with one skill.",
            )))
            .expect(Expectation::Present(button(CLOSE)))
            .expect(Expectation::Absent(button(INSTALL_CONFIRM))),
    ])
}

/// A Project's page (`Seed::Project`): its name heads the page, the list holds only what the
/// repository adds, and the banner offers copying its files to the other agents.
fn projects() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::library::project_page_header::PROJECT_REVIEW_AND_COPY;
    let heading = Query::role(RoleName::Heading).named("comfy-app");
    Ok(vec![
        Scenario::new(ScenarioRoute::Resources, "project", Seed::Project)?
            .expect(Expectation::Present(heading))
            .expect(Expectation::Absent(
                Query::role(RoleName::Heading).named("Resources"),
            ))
            .expect(Expectation::Present(by_id("project-page-banner")))
            .expect(Expectation::Present(button(PROJECT_REVIEW_AND_COPY)))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 1,
            }),
        // A Project whose folder is gone says so first and offers removing it; nothing can be
        // copied from a folder that is not there.
        Scenario::new(
            ScenarioRoute::Resources,
            "project-folder-missing",
            Seed::ProjectFolderMissing,
        )?
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("comfy-app"),
        ))
        .expect(Expectation::Present(button("Remove project")))
        .expect(Expectation::Absent(button(PROJECT_REVIEW_AND_COPY))),
        // A Project whose folder is there but not readable asks for access, and checks again;
        // Remove project stays in the More menu, since the folder is still there.
        Scenario::new(
            ScenarioRoute::Resources,
            "project-folder-unreadable",
            Seed::ProjectFolderUnreadable,
        )?
        .expect(Expectation::Present(Query {
            id: Some("project-page-banner".to_owned()),
            ..Query::name(
                "Can’t read folder. Allow Kitling in System Settings › Privacy & Security › \
                 Files and Folders, then check again.",
            )
        }))
        .expect(Expectation::Present(button("Open Privacy settings")))
        .expect(Expectation::Present(button("Check again")))
        .expect(Expectation::Absent(button("Remove project")))
        .expect(Expectation::Absent(button(PROJECT_REVIEW_AND_COPY))),
        // A committed skill changed since: the page says a change waits in git, names it,
        // and offers the folder where it is committed.
        Scenario::new(
            ScenarioRoute::Resources,
            "project-changes-to-commit",
            Seed::ProjectChangesToCommit,
        )?
        .expect(Expectation::Present(Query {
            id: Some("project-page-banner".to_owned()),
            ..Query::name("1 change to commit. deploy changed")
        }))
        .expect(Expectation::Present(button("Show in Finder"))),
        // The banner's review opens the copy sheet over the page.
        Scenario::new(ScenarioRoute::Resources, "project-copy", Seed::Project)?
            .act(Act::Click(button(PROJECT_REVIEW_AND_COPY)))
            .expect(Expectation::Present(button("Copy")))
            .expect(Expectation::Present(button("Not now"))),
    ])
}

/// A check that couldn't read Codex's folder (`Seed::HarnessUnreadable`) names it in the
/// refresh bar and says the skills there are unchanged; the items shown stay.
fn harness_unreadable() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        Scenario::new(
            ScenarioRoute::Resources,
            "harness-unreadable",
            Seed::HarnessUnreadable,
        )?
        .expect(Expectation::Present(Query {
            id: Some("resources-refresh-failed".to_owned()),
            ..Query::name(
                "Couldn’t read Codex’s folder (~/.codex). Your skills there are unchanged.",
            )
        }))
        .expect(Expectation::Present(button(TRY_AGAIN)))
        .expect(Expectation::Count {
            query: Query::role(RoleName::Listitem),
            count: FIXTURE_RESOURCES,
        }),
    ])
}

/// Suggested Projects (`Seed::SuggestedProjects`): a repository an agent ran in shows under a
/// "Suggested" label in the sidebar, after "Add project", and "Don't suggest" removes it from
/// the keyboard.
fn suggested_projects() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let suggested = || Query::role(RoleName::Native(gpui::Role::Group)).named("Suggested");
    let row = || tree_item("Add comfy-app, used by your agents recently");
    let dismiss = || button("Don't suggest comfy-app");
    Ok(vec![
        Scenario::new(
            ScenarioRoute::Resources,
            "suggested-project",
            Seed::SuggestedProjects,
        )?
        // A compact window hides the sidebar the suggestions are in.
        .only_at(gpui_verify::scenario::WidthClass::Regular)
        .expect(Expectation::Present(suggested()))
        .expect(Expectation::Present(row()))
        .expect(Expectation::Present(dismiss()))
        .expect(Expectation::Present(tree_item("Add project"))),
        Scenario::new(
            ScenarioRoute::Resources,
            "suggested-project-dismissed",
            Seed::SuggestedProjects,
        )?
        // A compact window hides the sidebar the suggestions are in.
        .only_at(gpui_verify::scenario::WidthClass::Regular)
        .act(Act::Activate(dismiss()))
        .expect(Expectation::Absent(suggested()))
        .expect(Expectation::Absent(row()))
        .expect(Expectation::Present(tree_item("Add project"))),
    ])
}

/// The node with element id `id`.
fn by_id(id: &str) -> Query {
    Query {
        id: Some(id.to_owned()),
        ..Query::default()
    }
}

/// The alert with element id `id`.
fn alert(id: &str) -> Query {
    Query {
        id: Some(id.to_owned()),
        ..Query::role(RoleName::Native(gpui::Role::Alert))
    }
}

/// The list's and the details' loading, error, and busy states,
/// reached by faulting the Resource page read (`read_resource_page`) or the detail read
/// (`read_resource`). Opening the route may read its first page more than once, so a fault
/// covers every read or none, never one by its position.
fn states() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let page = |answer| ReadFault::new(OperationKind::ReadResourcePage, answer);
    Ok(vec![
        // A first page that never answers: the loading panel, and nothing else.
        Scenario::new(ScenarioRoute::Resources, "loading", fixture())?
            .fault(page(FaultAnswer::Hold))
            .expect(Expectation::Present(Query {
                id: Some("resource-library-loading".to_owned()),
                ..Query::role(RoleName::Native(gpui::Role::Status))
            }))
            .expect(Expectation::Absent(by_id("resources-load-error")))
            .expect(Expectation::Absent(by_id("resource-empty-state"))),
        // The first page fails: the error and its retry, never an empty Library.
        Scenario::new(ScenarioRoute::Resources, "load-failed", fixture())?
            .fault(page(FaultAnswer::Fail))
            .expect(Expectation::Present(alert("resources-load-error")))
            .expect(Expectation::Present(button(TRY_AGAIN)))
            .expect(Expectation::Absent(by_id("resource-empty-state"))),
        // A busy Library is retried quietly until it answers: three busy answers cover every
        // opening read, so the read the list keeps is busy at least once, and it answers within
        // the backoff. No frame offers a retry or shows an alert.
        Scenario::new(ScenarioRoute::Resources, "busy-recovers", fixture())?
            .fault(page(FaultAnswer::Busy).times(3))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Never(button(TRY_AGAIN)))
            .expect(Expectation::Never(Query::role(RoleName::Native(
                gpui::Role::Alert,
            ))))
            .expect(Expectation::Never(by_id("resources-load-error"))),
        // A Resource whose detail read fails: its details say so with a retry, never the raw
        // error.
        Scenario::new(ScenarioRoute::Resources, "detail-load-failed", fixture())?
            .fault(ReadFault::new(
                OperationKind::ReadResource,
                FaultAnswer::Fail,
            ))
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(alert("resource-detail-load-error")))
            .expect(Expectation::Present(button(TRY_AGAIN))),
        // A Library whose database is damaged can't open: its screen replaces the sidebar and
        // the page, with Try again first and Start a new Library beside it.
        Scenario::new(
            ScenarioRoute::Resources,
            "library-couldnt-open",
            Seed::DamagedLibrary,
        )?
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("Kitling couldn’t open your Library"),
        ))
        .expect(Expectation::Present(button(TRY_AGAIN)))
        .expect(Expectation::Present(button("Start a new Library…")))
        .expect(Expectation::Present(button("Show details")))
        .expect(Expectation::Absent(button("All resources"))),
        // Show details names the failure and the folder, to copy for support.
        Scenario::new(
            ScenarioRoute::Resources,
            "library-couldnt-open-details",
            Seed::DamagedLibrary,
        )?
        .act(Act::Click(button("Show details")))
        .expect(Expectation::Present(button("Copy details")))
        .expect(Expectation::Present(button("Show in Finder")))
        .expect(Expectation::Present(button("Hide details"))),
        // Start a new Library asks first, saying nothing is deleted.
        Scenario::new(
            ScenarioRoute::Resources,
            "library-start-new",
            Seed::DamagedLibrary,
        )?
        .act(Act::Click(button("Start a new Library…")))
        .expect(Expectation::Present(button("Cancel")))
        .expect(Expectation::Present(button("Start a new Library"))),
    ])
}

/// Scenarios of the list: empty, populated, searched, selected, and its menus.
#[allow(clippy::too_many_lines)] // One flat list of scenarios.
fn browsing() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // No Library open: the toolbar still offers search and creation, and no row shows. The
        // empty state offers creation too: every empty state has a next action. Filters and sort
        // have nothing to act on, so they are disabled; there is no view to switch.
        Scenario::new(ScenarioRoute::Resources, "empty", Seed::EmptyLibrary)?
            .expect(Expectation::Present(search_box()))
            .expect(Expectation::Disabled(button("Filters")))
            .expect(Expectation::Disabled(button(SORT_NAME)))
            .expect(Expectation::Absent(
                Query::role(RoleName::Tab).named("Grid view"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Button).named("New resource"),
                count: 2,
            })
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 0,
            }),
        // The fixture Library, loaded through the real supervisor: every Resource is a row.
        // Screen readers find the page by its heading, which is not drawn.
        Scenario::new(ScenarioRoute::Resources, "populated", fixture())?
            .expect(Expectation::Present(search_box()))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("Resources"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_RESOURCES,
            })
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Present(row(
                "Security Auditor, Agent in the Library",
            ))),
        // Typing filters by name and description through the Library's query.
        Scenario::new(ScenarioRoute::Resources, "search", fixture())?
            .act(Act::Type {
                target: search_box(),
                text: "review".to_owned(),
            })
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 3,
            })
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Present(row(
                "SQL Review, Skill in the Library",
            )))
            .expect(Expectation::Absent(row(
                "Commit Message, Skill in the Library",
            )))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Clear search"),
            )),
        // Clicking a row opens its details: beside the list at regular width, in place of it
        // (with "Back to Library") at compact width.
        Scenario::new(ScenarioRoute::Resources, "select", fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("Code Review"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("Instructions"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Button).named("Edit"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("When agents use this"),
            )),
        // The sandbox has no harness. Beside the list, the Library says so once, above it, with
        // the way to change that; the details do not repeat it for each Resource.
        Scenario::new(ScenarioRoute::Resources, "select-no-harness", fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status)).named(NO_HARNESS_YET),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Native(gpui::Role::Label))
                    .named("Not installed in any AI harness"),
            ))
            .expect(Expectation::Count {
                query: set_up_harnesses(),
                count: 1,
            })
            .expect(Expectation::Absent(details_set_up_harnesses()))
            .only_at(gpui_verify::scenario::WidthClass::Regular),
        // Compact, the details take the list's place, so they say it themselves.
        Scenario::new(
            ScenarioRoute::Resources,
            "select-no-harness-compact",
            fixture(),
        )?
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Label))
                .named("Not installed in any AI harness"),
        ))
        .expect(Expectation::Count {
            query: details_set_up_harnesses(),
            count: 1,
        })
        .only_at(gpui_verify::scenario::WidthClass::Compact),
        // Every AI harness installed and chosen, the state the landing page's hero recording
        // shows: the Library once delivery to all of them has finished.
        Scenario::new(
            ScenarioRoute::Resources,
            "every-harness",
            Seed::EveryHarness,
        )?
        .act(Act::WaitMs(3_000))
        .expect(Expectation::Count {
            query: Query::role(RoleName::Listitem),
            count: FIXTURE_RESOURCES,
        }),
        // Code Review open there. A Resource every harness has says nothing about harnesses:
        // no installed-nowhere line, no Set up harnesses, and no copy needing attention.
        Scenario::new(
            ScenarioRoute::Resources,
            "select-every-harness",
            Seed::EveryHarness,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("Code Review"),
        ))
        .expect(Expectation::Absent(by_id("resource-installed-in-none")))
        .expect(Expectation::Absent(set_up_harnesses()))
        .expect(Expectation::Absent(details_set_up_harnesses()))
        .expect(Expectation::Absent(by_id("resource-attention"))),
        // Delivered for real: deleting Code Review there would remove it from the four folders
        // the harnesses read (a harness that already reads another harness's copy gets none).
        Scenario::new(
            ScenarioRoute::Resources,
            "every-harness-folders",
            Seed::EveryHarness,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(button("More actions")))
        .act(Act::Click(
            Query::role(RoleName::Menuitem).named(DELETE_SKILL),
        ))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(button("Show 4 folders"))),
        // A search alone that matches nothing says it was the search, and offers to clear it
        // (beside the search field's own Clear search).
        Scenario::new(ScenarioRoute::Resources, "no-results", fixture())?
            .act(Act::Type {
                target: search_box(),
                text: "zzz".to_owned(),
            })
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 0,
            })
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status))
                    .named("No resources found. No resources match “zzz”."),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Button).named("Clear search"),
                count: 2,
            }),
        // The Filters menu opens from the keyboard alone.
        Scenario::new(ScenarioRoute::Resources, "filters-menu", fixture())?
            .act(Act::Activate(
                Query::role(RoleName::Button).named("Filters"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named("Resource"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named("Harness"),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Menuitem).named("Needs attention"),
            )),
    ])
}

/// Tab leaves the editors' multi-line boxes: the keyboard is never trapped in them.
fn tab_out() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // Tab in the new resource's Instructions moves on to the dialog's actions instead of
        // indenting, so the keyboard is never trapped in the box.
        Scenario::new(ScenarioRoute::Resources, "new-tab", fixture())?
            .act(Act::Click(button("New resource")))
            .act(Act::Click(
                Query::role(RoleName::Textbox).named("Instructions"),
            ))
            .act(Act::keys("tab"))
            .expect(Expectation::Focused(button("Cancel"))),
        // Tab in the edited Markdown source moves on without editing it.
        Scenario::new(ScenarioRoute::Resources, "edit-tab", fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(button("Edit")))
            .act(Act::keys("tab"))
            .expect(Expectation::Disabled(button("Save")))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Raw Markdown source"),
            )),
    ])
}

/// Scenarios of a selected Resource's details, the other views, and a long Library.
#[allow(clippy::too_many_lines)] // One flat list of scenarios.
fn details_and_views() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // The Library's Set up harnesses opens Settings on the Harnesses page.
        Scenario::new(ScenarioRoute::Resources, "set-up-harnesses", fixture())?
            .act(Act::Click(set_up_harnesses()))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("Harnesses"),
            ))
            // Nothing is installed in the sandbox: the page says so once, above the list.
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Note))
                    .named(crate::routes::settings::harnesses_view::NONE_FOUND_NOTE),
            )),
        // A Command's description is what it does, not when agents pick it, so it is labelled
        // as a description.
        Scenario::new(ScenarioRoute::Resources, "select-command", fixture())?
            .act(Act::Click(row("Fix Lint, Command in the Library")))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("Description"),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Heading).named("When agents use this"),
            )),
        // Edit turns the details into fields, the instructions into their Markdown source.
        Scenario::new(ScenarioRoute::Resources, "edit", fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(button("Edit")))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Resource name"),
            ))
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Raw Markdown source"),
            ))
            // Two actions end an edit: Cancel, and Save, which waits for a change.
            .expect(Expectation::Present(button("Cancel")))
            .expect(Expectation::Disabled(button("Save")))
            .expect(Expectation::Absent(button("Done"))),
        // An unsaved edit says so; Save is the one way to keep it, Cancel the one way out.
        Scenario::new(ScenarioRoute::Resources, "edit-unsaved", fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(button("Edit")))
            .act(Act::keys("cmd-a backspace"))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status))
                    .named("Unsaved edits, not in your harnesses yet"),
            ))
            .expect(Expectation::Present(button("Cancel")))
            .expect(Expectation::Count {
                query: button("Save"),
                count: 1,
            })
            // Instructions emptied: there is nothing to save as the skill yet.
            .expect(Expectation::Disabled(button("Save")))
            .expect(Expectation::Count {
                query: button("Discard"),
                count: 0,
            })
            .expect(Expectation::Absent(button("Done"))),
        // A skill's More actions offers Add eval, which opens its sheet on the Evals page.
        Scenario::new(ScenarioRoute::Resources, "add-eval-menu", fixture())?
            .act(Act::Click(row("Test Plan, Skill in the Library")))
            .act(Act::Click(button("More actions")))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named("Add eval"),
            ))
            // A setting in the menu is a toggled item, announced as checked or not checked.
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named("Allow automatic invocation"),
            )),
        Scenario::new(ScenarioRoute::Resources, "add-eval-opens-sheet", fixture())?
            .act(Act::Click(row("Test Plan, Skill in the Library")))
            .act(Act::Click(button("More actions")))
            .act(Act::Click(
                Query::role(RoleName::Menuitem).named("Add eval"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Dialog)).named("Eval for Test Plan"),
            )),
        // Delete opens its sheet with the plan read: one sentence naming where it removes
        // from, the one folder inline, Cancel focused and the kind's Delete beside it.
        delete_sheet("delete-locations", Seed::Project)?
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Dialog))
                    .named("Delete deploy everywhere?"),
            ))
            .expect(Expectation::Present(by_id("delete-sheet-sentence")))
            .expect(Expectation::Present(Query {
                id: Some("delete-sheet-folders".to_owned()),
                ..Query::default()
            }))
            .expect(Expectation::Focused(button("Cancel")))
            .expect(Expectation::Present(button("Delete skill"))),
        // A Skill `fix-lint` holds the folder in Kitling's plugin where Claude Code would read
        // the Fix Lint Command: the Command's details name the Skill there, with Open and Keep
        // theirs, and never Use Kitling's version.
        Scenario::new(
            ScenarioRoute::Resources,
            "detail-name-in-use",
            Seed::NameInUse,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row("Fix Lint, Command in the Library")))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Group))
                .named("Not synced: the skill “fix-lint” already uses this name in Claude Code"),
        ))
        .expect(Expectation::Present(button(
            crate::routes::resources::resource_presenters::OPEN_OTHER_RESOURCE,
        )))
        .expect(Expectation::Present(button(
            crate::routes::resources::resource_presenters::KEEP_THEIRS,
        )))
        .expect(Expectation::Absent(button("Use Kitling's version"))),
        // A plugin brought in from Claude Code, then turned off there: its skill stays in the
        // Library and on every other harness, and its details say it is not sent to Claude Code,
        // with Send to send Kitling's copy there after all.
        Scenario::new(
            ScenarioRoute::Resources,
            "plugin-not-sent",
            Seed::ClaudeCodePluginTurnedOff,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row(
            "changelog, Skill in the Library, From plugin release-tools",
        )))
        .act(Act::WaitMs(500))
        // Send shows only beside a Target the Resource is not sent to.
        .expect(Expectation::Present(button("Send"))),
        // A skill an enabled Claude Code plugin provides: its Source row names the plugin it is
        // from and nothing more, since Kitling has no copy there to remove.
        Scenario::new(
            ScenarioRoute::Resources,
            "plugin-source",
            Seed::ClaudeCodePlugins,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row(
            "changelog, Skill in the Library, From plugin release-tools",
        )))
        .act(Act::WaitMs(500))
        .expect(Expectation::Absent(
            Query::role(RoleName::Native(gpui::Role::Group)).named("Claude Code plugin"),
        ))
        .expect(Expectation::Present(Query {
            id: Some("resource-source-fact-value".to_owned()),
            ..Query::default()
        })),
        // Claude Code runs it from the plugin that provides it, not from Kitling's plugin.
        Scenario::new(
            ScenarioRoute::Resources,
            "plugin-source-command",
            Seed::ClaudeCodePlugins,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row(
            "changelog, Skill in the Library, From plugin release-tools",
        )))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(Query {
            id: Some("resource-invocation-fact".to_owned()),
            name: Some("/release-tools:changelog".to_owned()),
            ..Query::default()
        })),
        // More actions holds the source's actions after the skill's own: Show all from it and
        // Stop updates. Check for updates and Remove stay in Settings › Sources.
        Scenario::new(
            ScenarioRoute::Resources,
            "plugin-source-actions",
            Seed::ClaudeCodePlugins,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row(
            "changelog, Skill in the Library, From plugin release-tools",
        )))
        .act(Act::WaitMs(500))
        .act(Act::Click(button("More actions")))
        .expect(Expectation::Absent(
            Query::role(RoleName::Menuitem).named("Check for updates"),
        ))
        .expect(Expectation::Present(
            Query::role(RoleName::Menuitem).named("Stop updates to this skill"),
        ))
        .expect(Expectation::Present(
            Query::role(RoleName::Menuitem).named("Show all from release-tools"),
        ))
        .expect(Expectation::Absent(
            Query::role(RoleName::Menuitem).named("Remove release-tools…"),
        )),
        // Installed with its tool permissions declined: the Permissions row says the harness
        // asks before running it, with a quiet Allow.
        Scenario::new(
            ScenarioRoute::Resources,
            "detail-permissions",
            Seed::SourceUpdate(crate::verify::scenario::SourceUpdateSeed::Script),
        )?
        .act(Act::Type {
            target: search_box(),
            text: SEEDED_RELEASE_NOTES.to_owned(),
        })
        .act(Act::Click(Query::role(RoleName::Listitem)))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Status)).named("Asks before running"),
        ))
        .expect(Expectation::Present(button("Allow its tool permissions"))),
        // Installed with unreadable frontmatter permissions declined: surfaced once on the
        // Permissions row with Allow, no misleading "Asks before running", no "Not installed in
        // any AI harness", and zero per-harness "Not synced: couldn't update" rows.
        Scenario::new(
            ScenarioRoute::Resources,
            "detail-permissions-unreadable",
            Seed::PermissionsUnreadable,
        )?
        .act(Act::WaitMs(1_500))
        .act(Act::Click(row("ai-daily, Command in the Library")))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Status))
                .named(crate::routes::resources::resource_presenters::PERMISSIONS_UNREADABLE),
        ))
        .expect(Expectation::Present(button("Allow its tool permissions")))
        .expect(Expectation::Absent(
            Query::role(RoleName::Native(gpui::Role::Status))
                .named(crate::routes::resources::resource_presenters::ASKS_BEFORE_RUNNING),
        ))
        .expect(Expectation::Absent(by_id("resource-installed-in-none")))
        .expect(Expectation::Absent(by_id("resource-taken-copy"))),
        // Copies an older Kitling made by mistake are offered once, after the Library opens:
        // each listed, with Keep and Remove 2 extra copies.
        Scenario::new(
            ScenarioRoute::Resources,
            "numbered-copies",
            Seed::NumberedCopies,
        )?
        .act(Act::WaitMs(3_000))
        .expect(Expectation::Present(Query::name(
            crate::shell::numbered_copies::NUMBERED_COPIES_TITLE,
        )))
        .expect(Expectation::Present(Query::name(
            "impact — ~/.codex/skills/impact-2",
        )))
        .expect(Expectation::Present(button("Keep")))
        .expect(Expectation::Present(button("Remove 2 extra copies"))),
        // In two folders (Claude Code's and Codex's), the folders sit behind "Show 2 folders";
        // opened, each row gives its path and the harnesses that read it.
        Scenario::new(
            ScenarioRoute::Resources,
            "delete-locations-open",
            Seed::ClaudeCodeAndCodex,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(button("More actions")))
        .act(Act::Click(
            Query::role(RoleName::Menuitem).named(DELETE_SKILL),
        ))
        .act(Act::WaitMs(500))
        .act(Act::Click(button("Show 2 folders")))
        .expect(Expectation::Present(Query {
            id: Some("delete-sheet-folders".to_owned()),
            ..Query::default()
        }))
        .expect(Expectation::Present(button("Delete skill"))),
        // Return presses the focused button, Cancel: the sheet closes and nothing is deleted.
        delete_sheet("delete-return-cancels", Seed::Project)?
            .act(Act::Activate(button("Cancel")))
            .expect(Expectation::Absent(button("Delete skill")))
            .expect(Expectation::Absent(Query::role(RoleName::Native(
                gpui::Role::Dialog,
            )))),
        // Escape cancels.
        delete_sheet("delete-escape", Seed::Project)?
            .act(Act::keys("escape"))
            .expect(Expectation::Absent(button("Delete skill")))
            .expect(Expectation::Absent(Query::role(RoleName::Native(
                gpui::Role::Dialog,
            )))),
        // A copy changed in the harness doesn't stop the delete: the sentence says it goes to
        // the Trash, its row says so with Show in Finder, and Delete everywhere sits beside
        // Cancel, which keeps focus.
        delete_sheet("delete-changed-copy", Seed::ProjectChangesToCommit)?
            .expect(Expectation::Present(button("Delete everywhere")))
            .expect(Expectation::Absent(button("Check again")))
            .expect(Expectation::Present(Query {
                id: Some("delete-sheet-blocking".to_owned()),
                ..Query::default()
            }))
            .expect(Expectation::Focused(button("Cancel"))),
        // The Versions fact is the one way in on the details, and the Tags row offers a quiet
        // Add tag; neither has a box around it.
        Scenario::new(ScenarioRoute::Resources, "versions-fact", fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(versions_fact()))
            .expect(Expectation::Absent(button(VERSION_HISTORY)))
            .expect(Expectation::Present(button("Add tag"))),
        // The Versions fact opens the history in the details pane.
        Scenario::new(ScenarioRoute::Resources, "versions", fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(versions_fact()))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named(VERSION_HISTORY),
            ))
            .expect(Expectation::Present(button("Back to Code Review"))),
        // Claude's unpublished attempts sit in one shut row under the version they were tried
        // against, with the best verdict among them.
        versions_with_attempts("history-attempts")?.expect(Expectation::Present(
            Query::role(RoleName::Button).named(ATTEMPTS_ROW),
        )),
        // Opened, the row lists each attempt, numbered so ones tried the same minute read
        // apart, by when it was tried and its verdict, if any.
        versions_with_attempts("history-attempts-open")?
            .act(Act::Click(button(ATTEMPTS_ROW)))
            .expect(Expectation::Present(button(BETTER_ATTEMPT)))
            .expect(Expectation::Present(button(
                "Attempt 2 · tried just now, Worse on evals, not published",
            )))
            .expect(Expectation::Present(button(
                "Attempt 1 · tried just now, not published",
            )))
            .expect(Expectation::Present(button(
                "Attempt 4 · tried just now, not published",
            ))),
        // An attempt opens like an earlier version: what using it changes, and Use this
        // version.
        versions_with_attempts("history-attempt-expanded")?
            .act(Act::Click(button(ATTEMPTS_ROW)))
            .act(Act::Click(button(BETTER_ATTEMPT)))
            .expect(Expectation::Present(button("Use this version"))),
        // Use this version publishes the attempt; its siblings then disappear, and the
        // published version reads as Claude's change with the run that compared it with the
        // version before (failing every case against passing most).
        versions_with_attempts("history-attempt-use")?
            .act(Act::Click(button(ATTEMPTS_ROW)))
            .act(Act::Click(button(BETTER_ATTEMPT)))
            .act(Act::Click(button("Use this version")))
            .expect(Expectation::Absent(button(ATTEMPTS_ROW)))
            .expect(Expectation::Present(Query::name(
                "Changed by Claude · Better on evals (0 to 100), just now, current version",
            ))),
        // A harness copy saved before syncing sits directly after the published version it was
        // saved against, never marked current, and opens directly to its diff against that parent
        // with Use this version.
        Scenario::new(
            ScenarioRoute::Resources,
            "history-saved-copy",
            Seed::SavedCopy,
        )?
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(versions_fact()))
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named(VERSION_HISTORY),
        ))
        .expect(Expectation::Present(button(
            "Edited in Kitling, just now, current version",
        )))
        .expect(Expectation::Present(button(
            "Saved from Cursor before syncing, just now",
        )))
        .expect(Expectation::Present(
            Query::role(RoleName::Heading).named("Changed from the version before"),
        ))
        .expect(Expectation::Present(
            Query::role(RoleName::Listitem).named("SKILL.md, +2 −1"),
        ))
        .expect(Expectation::Present(button("Use this version"))),
        // New resource opens its form, one type of four chosen, in a dialog named by its title.
        Scenario::new(ScenarioRoute::Resources, "new", fixture())?
            .act(Act::Click(button("New resource")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Dialog)).named("New resource"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Radio),
                count: 4,
            })
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Name"),
            ))
            .expect(Expectation::Present(button("Create skill"))),
        // A skill created in the editor is shown where it lands: its row selected and its
        // details open, though by name it sorts last. (Compact, the details take the list's
        // place, so no row is painted to be selected.)
        Scenario::new(ScenarioRoute::Resources, "create-reveals", fixture())?
            .act(Act::Click(button("New resource")))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Name"),
                text: "Zebra notes".to_owned(),
            })
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Description"),
                text: "Lands last by name.".to_owned(),
            })
            .act(Act::Click(button("Create skill")))
            .act(Act::WaitMs(500))
            .expect(Expectation::Absent(
                Query::role(RoleName::Native(gpui::Role::Dialog)).named("New resource"),
            ))
            .expect(Expectation::Selected(row(
                "Zebra notes, Skill in the Library",
            )))
            .expect(Expectation::Present(
                Query::role(RoleName::Heading).named("Zebra notes"),
            ))
            // Untagged, its Tags row is the quiet words "Add tag…", named Add tag.
            .expect(Expectation::Present(button("Add tag")))
            .only_at(gpui_verify::scenario::WidthClass::Regular),
        // The grid shows every Resource as a card.
        Scenario::new(ScenarioRoute::Resources, "grid", fixture())?
            .act(Act::Click(Query::role(RoleName::Tab).named("Grid view")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Native(gpui::Role::GridCell)),
                count: FIXTURE_RESOURCES,
            }),
        // The compact list keeps every row.
        Scenario::new(ScenarioRoute::Resources, "compact-list", fixture())?
            .act(Act::Click(
                Query::role(RoleName::Tab).named("Compact list view"),
            ))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_RESOURCES,
            }),
        // A long Library paints only the rows that fit: the list is virtual, and the row cut
        // by the window's bottom edge is the list's next row, not an overflow.
        Scenario::new(
            ScenarioRoute::Resources,
            "many",
            Seed::Resources { count: 2000 },
        )?
        .expect(Expectation::Present(row(
            "Resource 0, Skill in the Library",
        )))
        .expect(Expectation::Absent(row(
            "Resource 1999, Skill in the Library",
        ))),
    ])
}

/// Scenarios of the sort control.
fn sorting() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // A fresh Library sorts by name. A name order has no period: the button names the order
        // alone, and the menu offers no period.
        Scenario::new(ScenarioRoute::Resources, "sort-menu", fixture())?
            .act(Act::Click(button(SORT_NAME)))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named("Recently used"),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named("Largest footprint"),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Menuitem).named("Last 30 days"),
            ))
            .expect(Expectation::Absent(
                Query::role(RoleName::Menuitem).named("All time"),
            )),
        // An activity order offers its period, and the button names both in the menu's words.
        Scenario::new(ScenarioRoute::Resources, "sort-recent", fixture())?
            .act(Act::Click(button(SORT_NAME)))
            .act(Act::Click(
                Query::role(RoleName::Menuitem).named("Recently used"),
            ))
            .act(Act::Click(button("Sort by Recently used · 30 days")))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named("Last 90 days"),
            )),
    ])
}
