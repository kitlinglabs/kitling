//! Verify scenarios for the Resources route (docs/agent-verification.md). The fixture Library
//! holds the eleven Resources in `apps/desktop/tests/fixtures/library-source/fixture.json`.

use crate::routes::library::harness_line::{NO_HARNESS_YET, SET_UP_HARNESSES};
use crate::routes::paged_query_collection::{REFRESH_FAILED, TRY_AGAIN};
use crate::verify::scenario::{Scenario, ScenarioRoute, Seed};
use desktop_app::verify_faults::{FaultAnswer, ReadFault};
use engine::commands::OperationKind;
use gpui_verify::query::{Query, RoleName};
use gpui_verify::scenario::{Act, Expectation, InvalidScenarioId};

const FIXTURE_RESOURCES: usize = 11;

const ATTEMPTS_ROW: &str = "Claude tried 4 versions · best: Better on evals, not published";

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

const BETTER_ATTEMPT: &str = "Attempt 3 · tried just now, Better on evals, not published";

fn tree_item(name: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::TreeItem)).named(name)
}

const SORT_NAME: &str = "Sort by Name";

/// The Library notice's Set up harnesses; the details' own has the same name.
fn set_up_harnesses() -> Query {
    Query::button(SET_UP_HARNESSES).with_id("library-set-up-harnesses")
}

fn details_set_up_harnesses() -> Query {
    Query::button(SET_UP_HARNESSES).with_id("resource-set-up-harnesses")
}

fn versions_fact() -> Query {
    Query::id("resource-versions-fact")
}

const VERSION_HISTORY: &str = "Version history";

const DELETE_SKILL: &str = "Delete skill…";

fn search_box() -> Query {
    Query::role(RoleName::Textbox).named("Search resources")
}

fn deploy_row() -> Query {
    row("deploy, Skill in the Library")
}

fn delete_sheet(state: &str, seed: Seed) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Resources, state, seed)?
        .act(Act::Click(deploy_row()))
        .act(Act::Click(Query::button("More actions")))
        .act(Act::Click(
            Query::role(RoleName::Menuitem).named(DELETE_SKILL),
        ))
        .act(Act::WaitMs(500)))
}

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

fn add_from_git() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::library::add_from_git::{CONTINUE, NOT_A_LINK, URL_LABEL};
    let typed = |state: &str, text: &str| -> Result<Scenario, InvalidScenarioId> {
        Ok(
            Scenario::new(ScenarioRoute::Resources, state, Seed::fixture())?
                .act(Act::keys("cmd-alt-i"))
                .act(Act::WaitMs(300))
                .act(Act::Type {
                    target: Query::role(RoleName::Textbox).named(URL_LABEL),
                    text: text.to_owned(),
                }),
        )
    };
    Ok(vec![
        typed("add-from-git-short-form", "acme/skills@code-review")?.expect(Expectation::Present(
            Query::name("Skill code-review in github.com/acme/skills")
                .with_id("add-from-git-short-form"),
        )),
        typed("add-from-git-not-a-link", "./skills")?
            .act(Act::Click(Query::button(CONTINUE)))
            .expect(Expectation::Present(Query::name(NOT_A_LINK)))
            .expect(Expectation::Absent(Query::id("add-from-git-short-form"))),
    ])
}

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
        .expect(Expectation::Present(Query::button(&report)))
        .expect(Expectation::Present(Query::button("Dismiss notification"))),
        // Report problem opens the sheet with a pill saying what happened.
        Scenario::new(
            ScenarioRoute::Resources,
            "crash-notice-report",
            Seed::Help(HelpSeed::CrashedLastTime),
        )?
        .act(Act::Click(Query::button(&report)))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Dialog)).named(REPORT_A_PROBLEM),
        ))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Label))
                .named(UNEXPECTED_QUIT)
                .with_id("report-trigger"),
        )),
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
        .expect(Expectation::Focused(Query::button("Done"))),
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
        .expect(Expectation::Absent(Query::button("Use Kitling's version")))
        .expect(Expectation::Absent(Query::button(KEEP_THEIRS))),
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
        .expect(Expectation::Present(Query::button(SHOW_COPY_IN_FINDER)))
        .expect(Expectation::Absent(Query::button("Use Kitling's version")))
        .expect(Expectation::Absent(Query::button("Keep Cursor's"))),
        // A copy backed up before syncing is reflected quietly in the Versions trigger without an
        // inline note or Library-level sync banner.
        Scenario::new(
            ScenarioRoute::Resources,
            "detail-saved-copy-note",
            Seed::SavedCopy,
        )?
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(
            Query::button("2 versions · 1 saved copy · changed just now")
                .with_id("resource-versions-fact"),
        ))
        .expect(Expectation::Absent(Query::status(
            "Cursor's copy was saved in Version history",
        )))
        .expect(Expectation::Absent(Query::button(
            "View Cursor's saved copy",
        )))
        .expect(Expectation::Absent(Query::button("Use Kitling's version")))
        .expect(Expectation::Absent(Query::button(KEEP_THEIRS))),
    ])
}

const SEEDED_RELEASE_NOTES: &str = "Writes";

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

fn release_notes_update(
    state: &str,
    seed: crate::verify::scenario::SourceUpdateSeed,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(release_notes_details(state, seed)?
        .act(Act::Click(versions_fact()))
        .act(Act::Click(Query::button(
            "Received from release-notes, just now, current version",
        )))
        .act(Act::WaitMs(500)))
}

fn update_changes() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::verify::scenario::SourceUpdateSeed;
    let file = |name: &str| Query::role(RoleName::Listitem).named(name);
    Ok(vec![
        // The applied update: SKILL.md's counts and lines, and its image in words.
        release_notes_update("version-diff", SourceUpdateSeed::Applied)?
            .expect(Expectation::Present(Query::heading(
                "Changed from the version before",
            )))
            .expect(Expectation::Present(file("SKILL.md, +3 −1")))
            .expect(Expectation::Present(file("assets/example.png, changed")))
            .expect(Expectation::Absent(Query::button("Use this version"))),
        // A new script says it runs code; SKILL.md's declined tool says it isn't allowed
        // yet, with Allow beside it.
        release_notes_update("version-diff-script", SourceUpdateSeed::Script)?
            .expect(Expectation::Present(file(
                "scripts/check.sh, new · runs code",
            )))
            .expect(Expectation::Present(file(
                "SKILL.md, +2 −0 · not allowed yet",
            )))
            .expect(Expectation::Present(Query::button("Allow"))),
        // A long update counts its every line; the first 200 show in place (Show all, below
        // them, is pinned by `long_changes_show_their_first_200_lines_then_show_all`).
        release_notes_update("version-diff-long", SourceUpdateSeed::Long)?
            .expect(Expectation::Present(file("SKILL.md, +263 −0"))),
        // Updates paused: the banner's See changes shows the waiting update above the current
        // version, before Use update.
        release_notes_details("update-waiting-see-changes", SourceUpdateSeed::Waiting)?
            .act(Act::Click(Query::button("See changes")))
            .act(Act::WaitMs(500))
            .expect(Expectation::Present(Query::button(
                "Update waiting · not used yet",
            )))
            .expect(Expectation::Present(Query::heading(
                "What the update changes",
            )))
            .expect(Expectation::Present(file("SKILL.md, +1 −0"))),
    ])
}

fn update_check() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let card = |name: &str| Query::status(name).with_id("resource-update-check-banner");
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
        .expect(Expectation::Present(Query::button("Run check again")))
        .expect(Expectation::Present(Query::button("Use the update anyway"))),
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
        .expect(Expectation::Present(Query::button("See cases")))
        .expect(Expectation::Present(Query::button("Use the update anyway"))),
    ])
}

fn selecting_two(state: &str) -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Resources, state, Seed::fixture())?
            .act(Act::Click(Query::button("Select")))
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(
                Query::role(RoleName::Checkbox).named("Select SQL Review"),
            )),
    )
}

fn select_many() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // The selection bar replaces the toolbar: the count and Select all on the left, the
        // kind's Delete and Done on the right; every row carries a checkbox.
        selecting_two("select-many")?
            .expect(Expectation::Present(Query::status("2 selected")))
            .expect(Expectation::Present(Query::button(format!(
                "Select all {FIXTURE_RESOURCES}"
            ))))
            .expect(Expectation::Present(Query::button("Delete 2 skills")))
            .expect(Expectation::Present(Query::button("Done selecting")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Checkbox),
                count: FIXTURE_RESOURCES,
            })
            .expect(Expectation::Absent(search_box()))
            .expect(Expectation::Absent(Query::heading("Code Review"))),
        // Delete opens the bulk Delete sheet over the selection.
        selecting_two("select-many-delete")?
            .act(Act::Click(Query::button("Delete 2 skills")))
            .act(Act::WaitMs(500))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Dialog))
                    .named("Delete 2 skills everywhere?"),
            ))
            .expect(Expectation::Focused(Query::button("Cancel"))),
    ])
}

fn off_line(text: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::Group))
        .named(text)
        .with_id("resource-off")
}

fn turned_off(state: &str, seed: Seed) -> Result<Scenario, InvalidScenarioId> {
    use crate::routes::resources::resource_presenters::TURN_OFF;
    Ok(Scenario::new(ScenarioRoute::Resources, state, seed)?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(Query::button("More actions")))
        .act(Act::Click(Query::role(RoleName::Menuitem).named(TURN_OFF)))
        .act(Act::WaitMs(1_500)))
}

fn turn_off() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::resources::resource_presenters::{TURN_OFF, TURN_ON};
    Ok(vec![
        // More actions offers Turn off just above Delete; an Instruction's menu has none.
        Scenario::new(ScenarioRoute::Resources, "turn-off-menu", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(Query::button("More actions")))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named(TURN_OFF),
            ))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named(DELETE_SKILL),
            )),
        // Turned off, the details lead with the Off line and its Turn on; More actions does
        // not repeat it.
        turned_off("off-details", Seed::fixture())?
            .expect(Expectation::Present(off_line("Off · in your Library only")))
            .expect(Expectation::Present(Query::button(TURN_ON)))
            .expect(Expectation::Absent(Query::role(RoleName::Menuitem))),
        // Cursor's copy of Code Review was edited there, so Turn off leaves it and says so.
        turned_off(
            "off-own-copy",
            Seed::HarnessEdit(crate::verify::scenario::HarnessEditSeed::Unreadable),
        )?
        .expect(Expectation::Present(off_line(
            "Off · Cursor still has your own copy",
        ))),
        // Filters › Off lists only Off Resources with a quiet context banner, a chip beside
        // Filters, full contrast, and an inline Turn on button on each row.
        turned_off("off-row-and-filter", Seed::fixture())?
            // Back to the whole list, as a compact window shows the details in its place.
            .act(Act::keys("escape"))
            .act(Act::Click(Query::button("Filters")))
            .act(Act::Click(Query::role(RoleName::Menuitem).named("Off")))
            .act(Act::WaitMs(1_000))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Group)).named("Off filter"),
            ))
            .expect(Expectation::Present(Query::status(
                "Stored in your Library with history, evals, and tags. Not delivered to any AI harness.",
            )))
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library, Off",
            )))
            .expect(Expectation::Present(Query::button("Turn on Code Review")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 1,
            }),
        // With an Instruction among the selection, Turn off counts only the rest.
        selecting_with_instruction("select-turn-off")?
            .expect(Expectation::Present(Query::button("Turn off 2")))
            .expect(Expectation::Present(Query::button("Delete 3 resources"))),
        // Turn off removes the two Skills from active Resources and prunes them from selection,
        // leaving only the Instruction selected.
        selecting_with_instruction("select-turned-off")?
            .act(Act::Click(Query::button("Turn off 2")))
            .act(Act::WaitMs(1_500))
            .expect(Expectation::Absent(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Absent(row("SQL Review, Skill in the Library")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_RESOURCES - 2,
            })
            .expect(Expectation::Present(Query::status("1 selected")))
            .expect(Expectation::Present(Query::button("Delete 1 instruction")))
            .expect(Expectation::Absent(Query::button("Turn off 2")))
            .expect(Expectation::Absent(Query::button("Turn on 2"))),
    ])
}

fn pending_changes() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let write = |answer| ReadFault::new(OperationKind::Mutate, answer);
    let delete_now = Query::button("Delete 2 skills").with_id("delete-sheet-delete");
    Ok(vec![
        selecting_with_instruction("pending-off")?
            .fault(write(FaultAnswer::Hold))
            .act(Act::Click(Query::button("Turn off 2")))
            .act(Act::WaitMs(500))
            .expect(Expectation::Absent(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Absent(row("SQL Review, Skill in the Library")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_RESOURCES - 2,
            }),
        selecting_two("pending-delete")?
            .fault(write(FaultAnswer::Hold))
            .act(Act::Click(Query::button("Delete 2 skills")))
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
            .act(Act::Click(Query::button("Turn off 2")))
            .act(Act::WaitMs(500))
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Present(row(
                "SQL Review, Skill in the Library",
            )))
            .expect(Expectation::Present(Query::button("Turn off 2")))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Alert)).named(
                    "Couldn’t turn off Code Review and SQL Review: failed (a verify fault).",
                ),
            )),
    ])
}

fn sidebar_tag(name: &str) -> Query {
    tree_item(name)
}

fn review_page(state: &str, seed: Seed) -> Result<Scenario, InvalidScenarioId> {
    Ok(Scenario::new(ScenarioRoute::Resources, state, seed)?
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(Query::button("Open tag review")))
        .act(Act::WaitMs(1_000)))
}

fn tags() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::library::tag_presenters::{RENAME, RENAME_TAG, TAG_MORE_ACTIONS};
    Ok(vec![
        // The details' Tags row: one button per tag, each opening the tag's page.
        Scenario::new(ScenarioRoute::Resources, "tags-details", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(Query::button("Open tag review")))
            .expect(Expectation::Present(Query::button("Open tag quality"))),
        // Filters › Tag lists each tag with its count, then Untagged; choosing one filters by
        // it with a "Tag is review" chip.
        Scenario::new(ScenarioRoute::Resources, "filters-tag", Seed::fixture())?
            .act(Act::Click(Query::button("Filters")))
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
            .act(Act::Click(Query::button("Tag")))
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
            .expect(Expectation::Present(Query::heading("review")))
            .expect(Expectation::Present(Query::button("Turn off these 2")))
            .expect(Expectation::Present(Query::button(TAG_MORE_ACTIONS)))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 2,
            }),
        // With one of them off already: "1 of 2 is off" and Turn off the other one.
        turned_off("tag-page-some-off", Seed::fixture())?
            .act(Act::Click(Query::button("Open tag review")))
            .act(Act::WaitMs(1_000))
            .expect(Expectation::Present(Query::status("1 of 2 is off")))
            .expect(Expectation::Present(Query::button(
                "Turn off the other one",
            ))),
        // ⋯ → Rename tag asks for the new name, its field focused.
        review_page("tag-rename-dialog", Seed::fixture())?
            .act(Act::Click(Query::button(TAG_MORE_ACTIONS)))
            .act(Act::Click(
                Query::role(RoleName::Menuitem).named(RENAME_TAG),
            ))
            .act(Act::WaitMs(500))
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Tag name"),
            ))
            .expect(Expectation::Present(Query::button(RENAME))),
        // Renamed, the page follows the new name and the old one leaves the sidebar.
        review_page("tag-rename", Seed::fixture())?
            .act(Act::Click(Query::button(TAG_MORE_ACTIONS)))
            .act(Act::Click(
                Query::role(RoleName::Menuitem).named(RENAME_TAG),
            ))
            .act(Act::WaitMs(500))
            .act(Act::keys("cmd-a backspace"))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Tag name"),
                text: "code-review".to_owned(),
            })
            .act(Act::Click(Query::button(RENAME)))
            .act(Act::WaitMs(1_500))
            .expect(Expectation::Present(Query::heading("code-review")))
            .expect(Expectation::Absent(sidebar_tag("review, 2 resources"))),
        // The sidebar lists the five most used tags; Show 7 more lists the rest in place.
        Scenario::new(ScenarioRoute::Resources, "tags-show-more", Seed::fixture())?
            .only_at(gpui_verify::scenario::WidthClass::Regular)
            .act(Act::Click(tree_item("Show 7 more")))
            .expect(Expectation::Present(tree_item("Show fewer")))
            .expect(Expectation::Present(sidebar_tag("testing, 1 resource")))
            .expect(Expectation::Present(sidebar_tag("writing, 3 resources"))),
    ])
}

fn selecting_with_instruction(state: &str) -> Result<Scenario, InvalidScenarioId> {
    Ok(selecting_two(state)?.act(Act::Click(
        Query::role(RoleName::Checkbox).named("Select Project Conventions"),
    )))
}

fn share_menu(state: &str, seed: Seed, skill: &str) -> Result<Scenario, InvalidScenarioId> {
    use crate::routes::library::share_sheet::SHARE;
    Ok(Scenario::new(ScenarioRoute::Resources, state, seed)?
        .act(Act::Click(row(&format!("{skill}, Skill in the Library"))))
        .act(Act::Click(Query::button("More actions")))
        .act(Act::Click(Query::role(RoleName::Menuitem).named(SHARE))))
}

fn marketplace_sheet(
    state: &str,
    seed: crate::verify::scenario::MarketplaceSeed,
) -> Result<Scenario, InvalidScenarioId> {
    use crate::routes::library::share_sheet::ADD_TO_A_MARKETPLACE;
    Ok(share_menu(state, Seed::Marketplace(seed), "Code Review")?
        .act(Act::Click(Query::button(ADD_TO_A_MARKETPLACE))))
}

fn marketplace_row(index: usize) -> Query {
    Query::role(RoleName::Radio).with_id(format!("share-marketplace-{index}"))
}

fn published(
    state: &str,
    seed: crate::verify::scenario::MarketplaceSeed,
) -> Result<Scenario, InvalidScenarioId> {
    Ok(
        Scenario::new(ScenarioRoute::Resources, state, Seed::Marketplace(seed))?
            .act(Act::Click(row("Code Review, Skill in the Library"))),
    )
}

#[allow(clippy::too_many_lines)] // One scenario per state, read top to bottom.
fn share() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::library::share_sheet::{
        ADD_TO_A_MARKETPLACE, CANCEL, DONE, EXPORT_A_COPY, MAKE_IT_A_MARKETPLACE, NO_MARKETPLACES,
        NOT_A_MARKETPLACE_YET, REPLACE_WITH_YOURS, SHOW_IN_FINDER, START_A_NEW_MARKETPLACE, add_to,
        added_line, changed_title, files_differ, files_to_add, marketplace_title, share_title,
    };
    use crate::verify::scenario::MarketplaceSeed;
    let dialog = |name: &str| Query::role(RoleName::Native(gpui::Role::Dialog)).named(name);
    let alert_dialog = Query::role(RoleName::Native(gpui::Role::AlertDialog));
    Ok(vec![
        // Share offers the two ways to share, under the Skill's name.
        share_menu("share", Seed::fixture(), "Code Review")?
            .expect(Expectation::Present(dialog(&share_title("Code Review"))))
            .expect(Expectation::Present(Query::button(EXPORT_A_COPY)))
            .expect(Expectation::Present(Query::button(ADD_TO_A_MARKETPLACE))),
        // Escape closes it, and focus is back on More actions.
        share_menu("share-escape", Seed::fixture(), "Code Review")?
            .act(Act::keys("escape"))
            .expect(Expectation::Absent(dialog(&share_title("Code Review"))))
            .expect(Expectation::Focused(Query::button("More actions"))),
        // Export a copy saves the Skill's folder as one file, then says where.
        share_menu(
            "share-exported",
            Seed::Marketplace(MarketplaceSeed::ExportCopy),
            "Code Review",
        )?
        .act(Act::Click(Query::button(EXPORT_A_COPY)))
        .expect(Expectation::Present(Query::status(
            "Saved code-review.zip.",
        )))
        .expect(Expectation::Present(Query::button(SHOW_IN_FINDER)))
        .expect(Expectation::Present(Query::button(DONE))),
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
            .expect(Expectation::Present(Query::button(add_to("team-plugins"))))
            .expect(Expectation::Present(Query::button(files_to_add(5)))),
        // The disclosure lists the files the publish writes.
        marketplace_sheet("share-files", MarketplaceSeed::Candidates)?
            .act(Act::Click(Query::button(files_to_add(5))))
            .expect(Expectation::Present(Query::name(
                "skills/code-review/SKILL.md",
            ))),
        // The arrow keys move the choice; a folder with no catalog says so beside an icon,
        // and the action becomes Make it a marketplace.
        marketplace_sheet("share-not-a-marketplace", MarketplaceSeed::Candidates)?
            .act(Act::Click(marketplace_row(0)))
            .act(Act::keys("down"))
            .expect(Expectation::Present(Query::status(NOT_A_MARKETPLACE_YET)))
            .expect(Expectation::Present(Query::button(MAKE_IT_A_MARKETPLACE))),
        // No marketplace known: the sheet says so and offers only the folder pickers.
        marketplace_sheet("share-no-marketplaces", MarketplaceSeed::EmptyFolder)?
            .expect(Expectation::Present(Query::status(NO_MARKETPLACES)))
            .expect(Expectation::Present(Query::button(START_A_NEW_MARKETPLACE)))
            .expect(Expectation::Absent(Query::id("share-publish"))),
        // Start a new marketplace with an empty folder offers to make it one.
        marketplace_sheet("share-start-marketplace", MarketplaceSeed::EmptyFolder)?
            .act(Act::Click(Query::button(START_A_NEW_MARKETPLACE)))
            .expect(Expectation::Present(marketplace_row(0)))
            .expect(Expectation::Present(Query::button(MAKE_IT_A_MARKETPLACE))),
        // Adding ends on Done, a status saying the commit and push are the user's.
        marketplace_sheet("share-done", MarketplaceSeed::Candidates)?
            .act(Act::Click(Query::button(add_to("team-plugins"))))
            .expect(Expectation::Present(Query::status(added_line(
                "team-plugins",
                true,
            ))))
            .expect(Expectation::Present(Query::button(SHOW_IN_FINDER)))
            .expect(Expectation::Present(Query::button(DONE))),
        // A marketplace Kitling can't write to says why in the sheet, which stays open.
        marketplace_sheet("share-error", MarketplaceSeed::Unwritable)?
            .act(Act::Click(Query::button(add_to("team-plugins"))))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Alert)).with_id("share-error"),
            ))
            .expect(Expectation::Present(Query::button(CANCEL))),
        // Each Marketplace row state under Versions.
        // Waiting for the user's commit, the row opens the clone where that happens.
        published("marketplace-waiting", MarketplaceSeed::Waiting)?
            .expect(Expectation::Present(Query::status(
                "team-plugins · waiting for you to commit",
            )))
            .expect(Expectation::Present(Query::button(SHOW_IN_FINDER))),
        published("marketplace-published", MarketplaceSeed::Published)?
            .expect(Expectation::Present(Query::status("team-plugins"))),
        published("marketplace-behind", MarketplaceSeed::Behind)?
            .expect(Expectation::Present(Query::status(
                "team-plugins has an older version",
            )))
            .expect(Expectation::Present(Query::button("Update it there"))),
        // Update it there brings the marketplace up to date; the commit is the user's.
        published("marketplace-updated", MarketplaceSeed::Behind)?
            .act(Act::Click(Query::button("Update it there")))
            .expect(Expectation::Present(Query::status(
                "team-plugins · waiting for you to commit",
            ))),
        published("marketplace-changed", MarketplaceSeed::ChangedThere)?
            .expect(Expectation::Present(Query::status(
                "team-plugins has changes made outside Kitling",
            )))
            .expect(Expectation::Present(Query::button(REPLACE_WITH_YOURS))),
        published("marketplace-missing", MarketplaceSeed::Missing)?
            .expect(Expectation::Present(Query::status(
                "Can't find team-plugins",
            )))
            .expect(Expectation::Present(Query::button("Locate"))),
        // Replace with yours asks first, naming what differs.
        published("marketplace-replace-dialog", MarketplaceSeed::ChangedThere)?
            .act(Act::Click(Query::button(REPLACE_WITH_YOURS)))
            .expect(Expectation::Present(
                alert_dialog
                    .clone()
                    .named(changed_title("Code Review", "team-plugins")),
            ))
            .expect(Expectation::Present(Query::button(files_differ(1)))),
        // A skill from a source with new skills says so on its Source line, with Add and Skip.
        Scenario::new(
            ScenarioRoute::Resources,
            "source-new-skills",
            Seed::Marketplace(MarketplaceSeed::NewSkills),
        )?
        .act(Act::Click(row("ship-it, Skill in the Library")))
        .expect(Expectation::Present(Query::status(
            "2 new skills in acme/team-plugins",
        )))
        .expect(Expectation::Present(Query::button(
            "Add 2 new skills in acme/team-plugins",
        ))),
        // Cancel leaves the folder as it is.
        published("marketplace-replace-cancel", MarketplaceSeed::ChangedThere)?
            .act(Act::Click(Query::button(REPLACE_WITH_YOURS)))
            .act(Act::Click(Query::button(CANCEL)))
            .expect(Expectation::Absent(alert_dialog))
            .expect(Expectation::Present(Query::status(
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
        .expect(Expectation::Present(Query::id("resource-request-banner")))
        .expect(Expectation::Present(Query::id("resource-request-allow")))
        .expect(Expectation::Present(Query::id(
            "resource-request-dont-allow",
        ))),
        Scenario::new(
            ScenarioRoute::Resources,
            "approval-link-answered",
            Seed::ApprovalLink(ApprovalLinkSeed::Answered),
        )?
        .expect(Expectation::Absent(Query::id("resource-request-banner")))
        .expect(Expectation::Present(row(
            "Commit Message, Skill in the Library",
        ))),
    ])
}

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
            .expect(Expectation::Present(Query::button(INSTALL_CONFIRM)))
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
            .expect(Expectation::Disabled(Query::button(INSTALL_CONFIRM))),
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
            .expect(Expectation::Present(Query::button(CLOSE)))
            .expect(Expectation::Absent(Query::button(INSTALL_CONFIRM))),
    ])
}

fn projects() -> Result<Vec<Scenario>, InvalidScenarioId> {
    use crate::routes::library::project_page_header::PROJECT_REVIEW_AND_SYNC;
    use crate::routes::library::project_trust_presenters::{
        TRUST_PROJECT_CONFIRM, TRUST_PROJECT_NOT_NOW,
    };
    let heading = Query::heading("comfy-app");
    Ok(vec![
        Scenario::new(ScenarioRoute::Resources, "project", Seed::Project)?
            .expect(Expectation::Present(heading))
            .expect(Expectation::Absent(Query::heading("Resources")))
            .expect(Expectation::Present(Query::id("project-page-banner")))
            .expect(Expectation::Present(Query::button(PROJECT_REVIEW_AND_SYNC)))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 1,
            }),
        // A Project whose folder is gone says so first and offers removing it; nothing can be
        // synced from a folder that is not there.
        Scenario::new(
            ScenarioRoute::Resources,
            "project-folder-missing",
            Seed::ProjectFolderMissing,
        )?
        .expect(Expectation::Present(Query::heading("comfy-app")))
        .expect(Expectation::Present(Query::button("Remove project")))
        .expect(Expectation::Absent(Query::button(PROJECT_REVIEW_AND_SYNC))),
        // A Project whose folder is there but not readable asks for access, and checks again;
        // Remove project stays in the More menu, since the folder is still there.
        Scenario::new(
            ScenarioRoute::Resources,
            "project-folder-unreadable",
            Seed::ProjectFolderUnreadable,
        )?
        .expect(Expectation::Present(
            Query::name(
                "Can’t read folder. Allow Kitling in System Settings › Privacy & Security › \
                 Files and Folders, then check again.",
            )
            .with_id("project-page-banner"),
        ))
        .expect(Expectation::Present(Query::button("Open Privacy settings")))
        .expect(Expectation::Present(Query::button("Check again")))
        .expect(Expectation::Absent(Query::button("Remove project")))
        .expect(Expectation::Absent(Query::button(PROJECT_REVIEW_AND_SYNC))),
        // A committed skill changed since: the page says a change waits in git, names it,
        // and offers the folder where it is committed.
        Scenario::new(
            ScenarioRoute::Resources,
            "project-changes-to-commit",
            Seed::ProjectChangesToCommit,
        )?
        .expect(Expectation::Present(
            Query::name("1 change to commit. deploy changed").with_id("project-page-banner"),
        ))
        .expect(Expectation::Present(Query::button("Show in Finder"))),
        // The banner's review opens the sync review sheet over the page.
        Scenario::new(ScenarioRoute::Resources, "project-copy", Seed::Project)?
            .act(Act::Click(Query::button(PROJECT_REVIEW_AND_SYNC)))
            .expect(Expectation::Present(Query::button(TRUST_PROJECT_CONFIRM)))
            .expect(Expectation::Present(Query::button(TRUST_PROJECT_NOT_NOW))),
    ])
}

fn harness_unreadable() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        Scenario::new(
            ScenarioRoute::Resources,
            "harness-unreadable",
            Seed::HarnessUnreadable,
        )?
        .expect(Expectation::Present(
            Query::name(
                "Couldn’t read Codex’s folder (~/.codex). Your skills there are unchanged.",
            )
            .with_id("resources-refresh-failed"),
        ))
        .expect(Expectation::Present(Query::button(TRY_AGAIN)))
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
    let dismiss = || Query::button("Don't suggest comfy-app");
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

fn alert(id: &str) -> Query {
    Query::role(RoleName::Native(gpui::Role::Alert)).with_id(id)
}

/// The list's and the details' loading, error, and busy states,
/// reached by faulting the Resource page read (`read_resource_page`) or the detail read
/// (`read_resource`). Opening the route may read its first page more than once, so a fault
/// covers every read or none, never one by its position.
fn states() -> Result<Vec<Scenario>, InvalidScenarioId> {
    let page = |answer| ReadFault::new(OperationKind::ReadResourcePage, answer);
    Ok(vec![
        // A first page that never answers: the loading panel, and nothing else.
        Scenario::new(ScenarioRoute::Resources, "loading", Seed::fixture())?
            .fault(page(FaultAnswer::Hold))
            .expect(Expectation::Present(
                Query::role(RoleName::Native(gpui::Role::Status))
                    .with_id("resource-library-loading"),
            ))
            .expect(Expectation::Absent(Query::id("resources-load-error")))
            .expect(Expectation::Absent(Query::id("resource-empty-state"))),
        // The first page fails: the error and its retry, never an empty Library.
        Scenario::new(ScenarioRoute::Resources, "load-failed", Seed::fixture())?
            .fault(page(FaultAnswer::Fail))
            .expect(Expectation::Present(alert("resources-load-error")))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Absent(Query::id("resource-empty-state"))),
        // A re-read fails with the list shown: every row stays, with "Couldn’t refresh" and Try
        // again above them.
        Scenario::new(ScenarioRoute::Resources, "refresh-failed", Seed::fixture())?
            .fault(page(FaultAnswer::Fail).after_rows())
            .act(Act::keys("cmd-shift-r"))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(
                Query::status(REFRESH_FAILED).with_id("resources-refresh-failed"),
            ))
            .expect(Expectation::Present(Query::button(TRY_AGAIN)))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: FIXTURE_RESOURCES,
            })
            .expect(Expectation::Never(Query::id("resources-load-error"))),
        // A busy Library is retried quietly until it answers: three busy answers cover every
        // opening read, so the read the list keeps is busy at least once, and it answers within
        // the backoff. No frame offers a retry or shows an alert.
        Scenario::new(ScenarioRoute::Resources, "busy-recovers", Seed::fixture())?
            .fault(page(FaultAnswer::Busy).times(3))
            .act(Act::WaitMs(4_000))
            .expect(Expectation::Present(row(
                "Code Review, Skill in the Library",
            )))
            .expect(Expectation::Never(Query::button(TRY_AGAIN)))
            .expect(Expectation::Never(Query::role(RoleName::Native(
                gpui::Role::Alert,
            ))))
            .expect(Expectation::Never(Query::id("resources-load-error"))),
        // A Resource whose detail read fails: its details say so with a retry, never the raw
        // error.
        Scenario::new(
            ScenarioRoute::Resources,
            "detail-load-failed",
            Seed::fixture(),
        )?
        .fault(ReadFault::new(
            OperationKind::ReadResource,
            FaultAnswer::Fail,
        ))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .expect(Expectation::Present(alert("resource-detail-load-error")))
        .expect(Expectation::Present(Query::button(TRY_AGAIN))),
        // A Library whose database is damaged can't open: its screen replaces the sidebar and
        // the page, with Try again first and Start a new Library beside it.
        Scenario::new(
            ScenarioRoute::Resources,
            "library-couldnt-open",
            Seed::DamagedLibrary,
        )?
        .expect(Expectation::Present(Query::heading(
            "Kitling couldn’t open your Library",
        )))
        .expect(Expectation::Present(Query::button(TRY_AGAIN)))
        .expect(Expectation::Present(Query::button("Start a new Library…")))
        .expect(Expectation::Present(Query::button("Show details")))
        .expect(Expectation::Absent(Query::button("Resources"))),
        // Show details names the failure and the folder, to copy for support.
        Scenario::new(
            ScenarioRoute::Resources,
            "library-couldnt-open-details",
            Seed::DamagedLibrary,
        )?
        .act(Act::Click(Query::button("Show details")))
        .expect(Expectation::Present(Query::button("Copy details")))
        .expect(Expectation::Present(Query::button("Show in Finder")))
        .expect(Expectation::Present(Query::button("Hide details"))),
        // Start a new Library asks first, saying nothing is deleted.
        Scenario::new(
            ScenarioRoute::Resources,
            "library-start-new",
            Seed::DamagedLibrary,
        )?
        .act(Act::Click(Query::button("Start a new Library…")))
        .expect(Expectation::Present(Query::button("Cancel")))
        .expect(Expectation::Present(Query::button("Start a new Library"))),
    ])
}

#[allow(clippy::too_many_lines)] // One flat list of scenarios.
fn browsing() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // No Library open: the toolbar still offers search and creation, and no row shows. The
        // empty state offers creation too: every empty state has a next action. Filters and sort
        // have nothing to act on, so they are disabled; there is no view to switch.
        Scenario::new(ScenarioRoute::Resources, "empty", Seed::EmptyLibrary)?
            .expect(Expectation::Present(search_box()))
            .expect(Expectation::Disabled(Query::button("Filters")))
            .expect(Expectation::Disabled(Query::button(SORT_NAME)))
            .expect(Expectation::Absent(
                Query::role(RoleName::Tab).named("Grid view"),
            ))
            .expect(Expectation::Count {
                query: Query::button("New resource"),
                count: 2,
            })
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 0,
            }),
        // The fixture Library, loaded through the real supervisor: every Resource is a row.
        // Screen readers find the page by its heading, which is not drawn.
        Scenario::new(ScenarioRoute::Resources, "populated", Seed::fixture())?
            .expect(Expectation::Present(search_box()))
            .expect(Expectation::Present(Query::heading("Resources")))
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
        Scenario::new(ScenarioRoute::Resources, "search", Seed::fixture())?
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
            .expect(Expectation::Present(Query::button("Clear search"))),
        // Clicking a row opens its details: beside the list at regular width, in place of it
        // (with "Back to Library") at compact width.
        Scenario::new(ScenarioRoute::Resources, "select", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(Query::heading("Code Review")))
            .expect(Expectation::Present(Query::heading("Instructions")))
            .expect(Expectation::Present(Query::button("Edit")))
            .expect(Expectation::Present(Query::heading("When agents use this"))),
        // The sandbox has no harness. Beside the list, the Library says so once, above it, with
        // the way to change that; the details do not repeat it for each Resource.
        Scenario::new(
            ScenarioRoute::Resources,
            "select-no-harness",
            Seed::fixture(),
        )?
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .expect(Expectation::Present(Query::status(NO_HARNESS_YET)))
        .expect(Expectation::Absent(
            Query::role(RoleName::Native(gpui::Role::Label)).with_id("resource-installed-in-none"),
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
            Seed::fixture(),
        )?
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Label))
                .named("None")
                .with_id("resource-installed-in-none"),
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
        .expect(Expectation::Present(Query::heading("Code Review")))
        .expect(Expectation::Absent(Query::id("resource-installed-in-none")))
        .expect(Expectation::Absent(set_up_harnesses()))
        .expect(Expectation::Absent(details_set_up_harnesses()))
        .expect(Expectation::Absent(Query::id("resource-attention"))),
        // Delivered for real: deleting Code Review there would remove it from the four folders
        // the harnesses read (a harness that already reads another harness's copy gets none).
        Scenario::new(
            ScenarioRoute::Resources,
            "every-harness-folders",
            Seed::EveryHarness,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(Query::button("More actions")))
        .act(Act::Click(
            Query::role(RoleName::Menuitem).named(DELETE_SKILL),
        ))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(Query::button("Show 4 folders"))),
        // A search alone that matches nothing says it was the search, and offers to clear it
        // (beside the search field's own Clear search).
        Scenario::new(ScenarioRoute::Resources, "no-results", Seed::fixture())?
            .act(Act::Type {
                target: search_box(),
                text: "zzz".to_owned(),
            })
            .expect(Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 0,
            })
            .expect(Expectation::Present(Query::status(
                "No resources found. No resources match “zzz”.",
            )))
            .expect(Expectation::Count {
                query: Query::button("Clear search"),
                count: 2,
            }),
        // The Filters menu opens from the keyboard alone.
        Scenario::new(ScenarioRoute::Resources, "filters-menu", Seed::fixture())?
            .act(Act::Activate(Query::button("Filters")))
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
        Scenario::new(ScenarioRoute::Resources, "new-tab", Seed::fixture())?
            .act(Act::Click(Query::button("New resource")))
            .act(Act::Click(
                Query::role(RoleName::Textbox).named("Instructions"),
            ))
            .act(Act::keys("tab"))
            .expect(Expectation::Focused(Query::button("Cancel"))),
        // Tab in the edited Markdown source moves on without editing it.
        Scenario::new(ScenarioRoute::Resources, "edit-tab", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(Query::button("Edit")))
            .act(Act::keys("tab"))
            .expect(Expectation::Disabled(Query::button("Save")))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Raw Markdown source"),
            )),
    ])
}

#[allow(clippy::too_many_lines)] // One flat list of scenarios.
fn details_and_views() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // The Library's Set up harnesses opens Settings on the Harnesses page.
        Scenario::new(
            ScenarioRoute::Resources,
            "set-up-harnesses",
            Seed::fixture(),
        )?
        .act(Act::Click(set_up_harnesses()))
        .expect(Expectation::Present(Query::heading("Harnesses")))
        // Nothing is installed in the sandbox: the page says so once, above the list.
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Note))
                .named(crate::routes::settings::harnesses_view::NONE_FOUND_NOTE),
        )),
        // A Command's description is what it does, not when agents pick it, so it is labelled
        // as a description.
        Scenario::new(ScenarioRoute::Resources, "select-command", Seed::fixture())?
            .act(Act::Click(row("Fix Lint, Command in the Library")))
            .expect(Expectation::Present(Query::heading("Description")))
            .expect(Expectation::Absent(Query::heading("When agents use this"))),
        // Edit turns the details into fields, the instructions into their Markdown source.
        Scenario::new(ScenarioRoute::Resources, "edit", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(Query::button("Edit")))
            .expect(Expectation::Present(
                Query::role(RoleName::Textbox).named("Resource name"),
            ))
            .expect(Expectation::Focused(
                Query::role(RoleName::Textbox).named("Raw Markdown source"),
            ))
            // Two actions end an edit: Cancel, and Save, which waits for a change.
            .expect(Expectation::Present(Query::button("Cancel")))
            .expect(Expectation::Disabled(Query::button("Save")))
            .expect(Expectation::Absent(Query::button("Done"))),
        // An unsaved edit says so; Save is the one way to keep it, Cancel the one way out.
        Scenario::new(ScenarioRoute::Resources, "edit-unsaved", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(Query::button("Edit")))
            .act(Act::keys("cmd-a backspace"))
            .expect(Expectation::Present(Query::status(
                "Unsaved edits, not in your harnesses yet",
            )))
            .expect(Expectation::Present(Query::button("Cancel")))
            .expect(Expectation::Count {
                query: Query::button("Save"),
                count: 1,
            })
            // Instructions emptied: there is nothing to save as the skill yet.
            .expect(Expectation::Disabled(Query::button("Save")))
            .expect(Expectation::Count {
                query: Query::button("Discard"),
                count: 0,
            })
            .expect(Expectation::Absent(Query::button("Done"))),
        // A skill's More actions offers Add eval, which opens its sheet on the Evals page.
        Scenario::new(ScenarioRoute::Resources, "add-eval-menu", Seed::fixture())?
            .act(Act::Click(row("Test Plan, Skill in the Library")))
            .act(Act::Click(Query::button("More actions")))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named("Add eval"),
            ))
            // A setting in the menu is a toggled item, announced as checked or not checked.
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named("Allow automatic invocation"),
            )),
        Scenario::new(
            ScenarioRoute::Resources,
            "add-eval-opens-sheet",
            Seed::fixture(),
        )?
        .act(Act::Click(row("Test Plan, Skill in the Library")))
        .act(Act::Click(Query::button("More actions")))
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
            .expect(Expectation::Present(Query::id("delete-sheet-sentence")))
            .expect(Expectation::Present(Query::id("delete-sheet-folders")))
            .expect(Expectation::Focused(Query::button("Cancel")))
            .expect(Expectation::Present(Query::button("Delete skill"))),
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
        .expect(Expectation::Present(Query::button(
            crate::routes::resources::resource_presenters::OPEN_OTHER_RESOURCE,
        )))
        .expect(Expectation::Present(Query::button(
            crate::routes::resources::resource_presenters::KEEP_THEIRS,
        )))
        .expect(Expectation::Absent(Query::button("Use Kitling's version"))),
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
        .expect(Expectation::Present(Query::button("Send"))),
        // A skill an enabled Claude Code plugin provides: its Source row names the plugin it is
        // from, and its plugin line offers Uninstall plugin, the one way to stop Claude Code
        // loading it.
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
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Group)).named("Claude Code plugin"),
        ))
        .expect(Expectation::Present(Query::button("Uninstall plugin")))
        .expect(Expectation::Present(Query::id(
            "resource-source-fact-value",
        ))),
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
        .expect(Expectation::Present(
            Query::name("/release-tools:changelog").with_id("resource-invocation-fact"),
        )),
        // Deleting a skill an enabled Claude Code plugin still loads: the sheet says Claude Code
        // still loads it, and offers to uninstall the plugin too, unticked, with what that takes.
        Scenario::new(
            ScenarioRoute::Resources,
            "plugin-delete-uninstall",
            Seed::ClaudeCodePlugins,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row(
            "changelog, Skill in the Library, From plugin release-tools",
        )))
        .act(Act::WaitMs(500))
        .act(Act::Click(Query::button("More actions")))
        .act(Act::Click(
            Query::role(RoleName::Menuitem).named(DELETE_SKILL),
        ))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(Query::id("delete-sheet-sentence")))
        .expect(Expectation::Present(Query::name(
            "Also uninstall release-tools from Claude Code",
        ))),
        // A skill named like one in Cursor's marketplace plugin: Kitling can't tell whether
        // Cursor has the plugin on, so the details say Cursor may load a skill of the name from
        // it, and only Cursor's Plugins settings can uninstall it.
        Scenario::new(
            ScenarioRoute::Resources,
            "plugin-cursor-maybe",
            Seed::CursorMarketplacePlugin,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(
            Query::role(RoleName::Native(gpui::Role::Group))
                .named("Cursor’s pstack plugin may have one too"),
        )),
        // Deleting it: the sheet says Cursor may still load a skill of the name from the plugin,
        // and offers no uninstall.
        Scenario::new(
            ScenarioRoute::Resources,
            "plugin-cursor-maybe-delete",
            Seed::CursorMarketplacePlugin,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::WaitMs(500))
        .act(Act::Click(Query::button("More actions")))
        .act(Act::Click(
            Query::role(RoleName::Menuitem).named(DELETE_SKILL),
        ))
        .act(Act::WaitMs(500))
        .expect(Expectation::Present(Query::id("delete-sheet-sentence")))
        .expect(Expectation::Absent(Query::name(
            "Also uninstall pstack from Cursor",
        ))),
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
        .act(Act::Click(Query::button("More actions")))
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
        .expect(Expectation::Present(Query::status("Asks before running")))
        .expect(Expectation::Present(Query::button(
            "Allow its tool permissions",
        ))),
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
        .expect(Expectation::Present(Query::status(
            crate::routes::resources::resource_presenters::PERMISSIONS_UNREADABLE,
        )))
        .expect(Expectation::Present(Query::button(
            "Allow its tool permissions",
        )))
        .expect(Expectation::Absent(Query::status(
            crate::routes::resources::resource_presenters::ASKS_BEFORE_RUNNING,
        )))
        .expect(Expectation::Absent(Query::id("resource-installed-in-none")))
        .expect(Expectation::Absent(Query::id("resource-taken-copy"))),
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
            "impact · ~/.codex/skills/impact-2",
        )))
        .expect(Expectation::Present(Query::button("Keep")))
        .expect(Expectation::Present(Query::button("Remove 2 extra copies"))),
        // In two folders (Claude Code's and Codex's), the folders sit behind "Show 2 folders";
        // opened, each row gives its path and the harnesses that read it.
        Scenario::new(
            ScenarioRoute::Resources,
            "delete-locations-open",
            Seed::ClaudeCodeAndCodex,
        )?
        .act(Act::WaitMs(3_000))
        .act(Act::Click(row("Code Review, Skill in the Library")))
        .act(Act::Click(Query::button("More actions")))
        .act(Act::Click(
            Query::role(RoleName::Menuitem).named(DELETE_SKILL),
        ))
        .act(Act::WaitMs(500))
        .act(Act::Click(Query::button("Show 2 folders")))
        .expect(Expectation::Present(Query::id("delete-sheet-folders")))
        .expect(Expectation::Present(Query::button("Delete skill"))),
        // Return presses the focused button, Cancel: the sheet closes and nothing is deleted.
        delete_sheet("delete-return-cancels", Seed::Project)?
            .act(Act::Activate(Query::button("Cancel")))
            .expect(Expectation::Absent(Query::button("Delete skill")))
            .expect(Expectation::Absent(Query::role(RoleName::Native(
                gpui::Role::Dialog,
            )))),
        // Escape cancels.
        delete_sheet("delete-escape", Seed::Project)?
            .act(Act::keys("escape"))
            .expect(Expectation::Absent(Query::button("Delete skill")))
            .expect(Expectation::Absent(Query::role(RoleName::Native(
                gpui::Role::Dialog,
            )))),
        // A copy changed in the harness doesn't stop the delete: the sentence says it goes to
        // the Trash, its row says so with Show in Finder, and Delete everywhere sits beside
        // Cancel, which keeps focus.
        delete_sheet("delete-changed-copy", Seed::ProjectChangesToCommit)?
            .expect(Expectation::Present(Query::button("Delete everywhere")))
            .expect(Expectation::Absent(Query::button("Check again")))
            .expect(Expectation::Present(Query::id("delete-sheet-blocking")))
            .expect(Expectation::Focused(Query::button("Cancel"))),
        // The Versions fact is the one way in on the details, and the Tags row offers a quiet
        // Add tag; neither has a box around it.
        Scenario::new(ScenarioRoute::Resources, "versions-fact", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .expect(Expectation::Present(versions_fact()))
            .expect(Expectation::Absent(Query::button(VERSION_HISTORY)))
            .expect(Expectation::Present(Query::button("Add tag"))),
        // The Versions fact opens the history in the details pane.
        Scenario::new(ScenarioRoute::Resources, "versions", Seed::fixture())?
            .act(Act::Click(row("Code Review, Skill in the Library")))
            .act(Act::Click(versions_fact()))
            .expect(Expectation::Present(Query::heading(VERSION_HISTORY)))
            .expect(Expectation::Present(Query::button("Back to Code Review"))),
        // Claude's unpublished attempts sit in one shut row under the version they were tried
        // against, with the best verdict among them.
        versions_with_attempts("history-attempts")?
            .expect(Expectation::Present(Query::button(ATTEMPTS_ROW))),
        // Opened, the row lists each attempt, numbered so ones tried the same minute read
        // apart, by when it was tried and its verdict, if any.
        versions_with_attempts("history-attempts-open")?
            .act(Act::Click(Query::button(ATTEMPTS_ROW)))
            .expect(Expectation::Present(Query::button(BETTER_ATTEMPT)))
            .expect(Expectation::Present(Query::button(
                "Attempt 2 · tried just now, Worse on evals, not published",
            )))
            .expect(Expectation::Present(Query::button(
                "Attempt 1 · tried just now, not published",
            )))
            .expect(Expectation::Present(Query::button(
                "Attempt 4 · tried just now, not published",
            ))),
        // An attempt opens like an earlier version: what using it changes, and Use this
        // version.
        versions_with_attempts("history-attempt-expanded")?
            .act(Act::Click(Query::button(ATTEMPTS_ROW)))
            .act(Act::Click(Query::button(BETTER_ATTEMPT)))
            .expect(Expectation::Present(Query::button("Use this version"))),
        // Use this version publishes the attempt; its siblings then disappear, and the
        // published version reads as Claude's change with the run that compared it with the
        // version before (failing every case against passing most).
        versions_with_attempts("history-attempt-use")?
            .act(Act::Click(Query::button(ATTEMPTS_ROW)))
            .act(Act::Click(Query::button(BETTER_ATTEMPT)))
            .act(Act::Click(Query::button("Use this version")))
            .expect(Expectation::Absent(Query::button(ATTEMPTS_ROW)))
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
        .expect(Expectation::Present(Query::heading(VERSION_HISTORY)))
        .expect(Expectation::Present(Query::button(
            "Edited in Kitling, just now, current version",
        )))
        .expect(Expectation::Present(Query::button(
            "Saved from Cursor before syncing, just now",
        )))
        .expect(Expectation::Present(Query::heading(
            "Changed from the version before",
        )))
        .expect(Expectation::Present(
            Query::role(RoleName::Listitem).named("SKILL.md, +2 −1"),
        ))
        .expect(Expectation::Present(Query::button("Use this version"))),
        // New resource opens its form, one type of four chosen, in a dialog named by its title.
        Scenario::new(ScenarioRoute::Resources, "new", Seed::fixture())?
            .act(Act::Click(Query::button("New resource")))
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
            .expect(Expectation::Present(Query::button("Create skill"))),
        // A skill created in the editor is shown where it lands: its row selected and its
        // details open, though by name it sorts last. (Compact, the details take the list's
        // place, so no row is painted to be selected.)
        Scenario::new(ScenarioRoute::Resources, "create-reveals", Seed::fixture())?
            .act(Act::Click(Query::button("New resource")))
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Name"),
                text: "Zebra notes".to_owned(),
            })
            .act(Act::Type {
                target: Query::role(RoleName::Textbox).named("Description"),
                text: "Lands last by name.".to_owned(),
            })
            .act(Act::Click(Query::button("Create skill")))
            .act(Act::WaitMs(500))
            .expect(Expectation::Absent(
                Query::role(RoleName::Native(gpui::Role::Dialog)).named("New resource"),
            ))
            .expect(Expectation::Selected(row(
                "Zebra notes, Skill in the Library",
            )))
            .expect(Expectation::Present(Query::heading("Zebra notes")))
            // Untagged, its Tags row is the quiet words "Add tag…", named Add tag.
            .expect(Expectation::Present(Query::button("Add tag")))
            .only_at(gpui_verify::scenario::WidthClass::Regular),
        // The grid shows every Resource as a card.
        Scenario::new(ScenarioRoute::Resources, "grid", Seed::fixture())?
            .act(Act::Click(Query::role(RoleName::Tab).named("Grid view")))
            .expect(Expectation::Count {
                query: Query::role(RoleName::Native(gpui::Role::GridCell)),
                count: FIXTURE_RESOURCES,
            }),
        // The compact list keeps every row.
        Scenario::new(ScenarioRoute::Resources, "compact-list", Seed::fixture())?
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

fn sorting() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok(vec![
        // A fresh Library sorts by name. A name order has no period: the button names the order
        // alone, and the menu offers no period.
        Scenario::new(ScenarioRoute::Resources, "sort-menu", Seed::fixture())?
            .act(Act::Click(Query::button(SORT_NAME)))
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
        Scenario::new(ScenarioRoute::Resources, "sort-recent", Seed::fixture())?
            .act(Act::Click(Query::button(SORT_NAME)))
            .act(Act::Click(
                Query::role(RoleName::Menuitem).named("Recently used"),
            ))
            .act(Act::Click(Query::button("Sort by Recently used · 30 days")))
            .expect(Expectation::Present(
                Query::role(RoleName::Menuitem).named("Last 90 days"),
            )),
    ])
}
