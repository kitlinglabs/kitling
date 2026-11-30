//! Integration tests: the whole shell on a real temporary Library, opened through the real
//! supervisor, lanes, and storage. Only the native filesystem watcher is replaced: a test
//! delivers the watcher batch a disk change would produce.

use super::*;
use crate::test_harness::{TempLibrary, collection_pane, inspector, open_library, settle_library};
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use domain::identifiers::ResourceId;
use engine::commands::OperationKind;
use gpui::VisualTestContext;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// `#[gpui::test]` functions return `()`: each scenario returns a `Result` and fails here.
fn check(result: TestResult) {
    if let Err(error) = result {
        panic!("{error}");
    }
}

/// Selects `resource_id` the way a click on its row does, and waits for its detail.
fn select(view: &Entity<KitlingDesktop>, resource_id: &ResourceId, cx: &mut VisualTestContext) {
    let collection = view.read_with(cx, collection_pane);
    collection.update(cx, |_, cx| {
        cx.emit(
            crate::routes::library::library_collection_view::ResourceCollectionEvent::Select {
                resource_id: resource_id.clone(),
            },
        );
    });
    settle_library(cx);
}

/// Focuses the inspector's source editor and types `text` at its start.
fn type_into_inspector(view: &Entity<KitlingDesktop>, text: &str, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        inspector(view, cx).update(cx, |inspector, cx| {
            inspector.start_editing(window, cx);
        });
    });
    settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        let focus = inspector(view, cx)
            .read(cx)
            .content()
            .read(cx)
            .focus_handle(cx);
        focus.focus(window, cx);
    });
    settle_library(cx);
    cx.simulate_input(text);
    settle_library(cx);
}

fn inspector_content(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> String {
    view.read_with(cx, |view, cx| {
        inspector(view, cx)
            .read(cx)
            .content()
            .read(cx)
            .value()
            .to_string()
    })
}

fn edit_status(
    view: &Entity<KitlingDesktop>,
    cx: &VisualTestContext,
) -> Option<desktop_app::resource_edit_session::ResourceEditStatus> {
    view.read_with(cx, |view, cx| {
        view.resource_route
            .read(cx)
            .edit_session()
            .map(desktop_app::resource_edit_session::ResourceEditSession::status)
    })
}

/// The recovery draft the Library stores for `resource_id`, read through the window's own
/// request handle.
fn stored_draft(
    view: &Entity<KitlingDesktop>,
    resource_id: &ResourceId,
    cx: &mut VisualTestContext,
) -> Result<Option<domain::draft::ResourceDraft>, Box<dyn std::error::Error>> {
    let response = view
        .read_with(cx, |view, cx| view.library.read(cx).request_handle())
        .and_then(|handle| handle.request_resource_draft(resource_id.clone()))
        .ok_or("the Library admits no draft read")?;
    settle_library(cx);
    Ok(response
        .try_recv()
        .ok_or("the draft read was not answered")??)
}

/// Waits past the draft debounce so the typed edit is written as a recovery draft.
fn write_draft(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(crate::routes::resource_editor::drafts::EDITOR_DRAFT_DEBOUNCE_DELAY);
    settle_library(cx);
}

/// Dispatches Quit through the app's handler and answers the unsaved-changes prompt with
/// `answer`.
fn quit_answering(answer: &str, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.on_action(crate::keymap::quit);
        cx.dispatch_action(&crate::actions::Quit);
    });
    settle_library(cx);
    assert!(cx.has_pending_prompt(), "Quit asks about the unsaved edit");
    cx.simulate_prompt_answer(answer);
    settle_library(cx);
}

/// A Library holding one Skill whose inspector holds an unsaved edit already written as a
/// recovery draft.
struct DraftedEdit<'a> {
    library: TempLibrary,
    resource_id: ResourceId,
    head: domain::identifiers::RevisionId,
    view: Entity<KitlingDesktop>,
    cx: &'a mut VisualTestContext,
}

fn open_with_drafted_edit(
    cx: &mut gpui::TestAppContext,
) -> Result<DraftedEdit<'_>, Box<dyn std::error::Error>> {
    let library = TempLibrary::new()?;
    let resource_id = library.create_skill("Review", "# Review")?;
    let head = library.head(&resource_id)?;
    let (view, cx) = open_library(cx, &library);
    select(&view, &resource_id, cx);
    assert_eq!(inspector_content(&view, cx), "# Review");
    type_into_inspector(&view, "Draft ", cx);
    assert_eq!(inspector_content(&view, cx), "Draft # Review");
    write_draft(cx);
    let draft = stored_draft(&view, &resource_id, cx)?.ok_or("the edit stores no draft")?;
    assert_eq!(draft.content(), "Draft # Review");
    Ok(DraftedEdit {
        library,
        resource_id,
        head,
        view,
        cx,
    })
}

#[gpui::test]
fn quitting_and_discarding_clears_the_draft_and_keeps_the_head(cx: &mut gpui::TestAppContext) {
    check((|| {
        let DraftedEdit {
            library,
            resource_id,
            head,
            view,
            cx,
        } = open_with_drafted_edit(cx)?;
        quit_answering("Discard", cx);
        assert_eq!(stored_draft(&view, &resource_id, cx)?, None);
        assert_eq!(library.head(&resource_id)?, head);
        Ok(())
    })());
}

#[gpui::test]
fn quitting_and_saving_commits_a_new_head_and_clears_the_draft(cx: &mut gpui::TestAppContext) {
    check((|| {
        let DraftedEdit {
            library,
            resource_id,
            head,
            view,
            cx,
        } = open_with_drafted_edit(cx)?;
        quit_answering("Save", cx);
        assert_ne!(library.head(&resource_id)?, head);
        assert_eq!(stored_draft(&view, &resource_id, cx)?, None);
        let canonical = library
            .path()
            .join("resources")
            .join(resource_id.as_str())
            .join("canonical/SKILL.md");
        assert_eq!(std::fs::read_to_string(canonical)?, "Draft # Review");
        Ok(())
    })());
}

/// Delivers the watcher batch a content change of `resource_id`'s canonical file produces.
fn deliver_canonical_change(
    view: &Entity<KitlingDesktop>,
    resource_id: &ResourceId,
    cx: &mut VisualTestContext,
) -> TestResult {
    // What the native watcher reports for a content write to the Resource's canonical file.
    let invalidation = desktop_app::library_watch::WatchInvalidation {
        library: Some(desktop_app::library_watch::LibraryWatchChange {
            resource_ids: Some(vec![resource_id.clone()]),
            root_changed: false,
            rescan: false,
        }),
        ..desktop_app::library_watch::WatchInvalidation::default()
    };
    let library_id = view
        .read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .session()
                .subscription()
                .map(|subscription| subscription.library_id().clone())
        })
        .ok_or("the window is subscribed to the Library")?;
    cx.update(|_, cx| {
        cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
            .handle()
            .deliver_watch_batch_for_test(
                &library_id,
                &[desktop_app::library_watch::WatchMessage::Event(
                    invalidation,
                )],
            );
    });
    settle_library(cx);
    Ok(())
}

/// The names in the Resource list's current page.
fn listed_names(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, cx| {
        view.library_route
            .read(cx)
            .model()
            .library_resource_page
            .as_ref()
            .map(|page| {
                page.entries
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// Another writer (the CLI, another Kitling) commits a change: once the watcher reports the
/// changed file, the list and the open inspector show it.
#[gpui::test]
fn another_writers_commit_refreshes_the_list_and_the_inspector(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let head = library.head(&resource_id)?;
        let (view, cx) = open_library(cx, &library);
        select(&view, &resource_id, cx);
        assert_eq!(listed_names(&view, cx), ["Review"]);

        library.update_skill(&resource_id, "Renamed", "# Changed elsewhere", &head)?;
        settle_library(cx);
        assert_eq!(
            inspector_content(&view, cx),
            "# Review",
            "nothing refreshes before the watcher reports the change"
        );

        deliver_canonical_change(&view, &resource_id, cx)?;
        assert_eq!(listed_names(&view, cx), ["Renamed"]);
        assert_eq!(inspector_content(&view, cx), "# Changed elsewhere");
        assert_eq!(
            edit_status(&view, cx),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Clean)
        );
        Ok(())
    })());
}

/// A change from another writer never overwrites an unsaved local edit: the inspector keeps
/// the typed text and marks the edit as conflicting, while the list shows the new head.
#[gpui::test]
fn another_writers_commit_keeps_an_unsaved_local_edit(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let head = library.head(&resource_id)?;
        let (view, cx) = open_library(cx, &library);
        select(&view, &resource_id, cx);
        type_into_inspector(&view, "Local ", cx);

        library.update_skill(&resource_id, "Renamed", "# Changed elsewhere", &head)?;
        deliver_canonical_change(&view, &resource_id, cx)?;
        assert_eq!(listed_names(&view, cx), ["Renamed"]);
        assert_eq!(inspector_content(&view, cx), "Local # Review");
        assert_eq!(
            edit_status(&view, cx),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Conflict)
        );
        Ok(())
    })());
}

/// Preview shows the description: the rendered body drops the frontmatter that holds it, so
/// the summary above the body is the only place it appears in full.
#[gpui::test]
fn preview_shows_the_description_above_the_body(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        select(&view, &resource_id, cx);
        settle_library(cx);
        assert!(
            cx.debug_bounds("resource-description-summary").is_some(),
            "Preview shows the description"
        );
        Ok(())
    })());
}

/// Saving an edit whose base another writer replaced is refused by the Library's stale-head
/// precondition: the inspector shows its conflict status and keeps the typed text, and the
/// other writer's head stands.
#[gpui::test]
fn saving_over_a_stale_head_shows_the_conflict_and_keeps_the_edit(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let head = library.head(&resource_id)?;
        let (view, cx) = open_library(cx, &library);
        select(&view, &resource_id, cx);
        type_into_inspector(&view, "Local ", cx);
        library.update_skill(&resource_id, "Review", "# Changed elsewhere", &head)?;
        let competing = library.head(&resource_id)?;
        assert_eq!(
            edit_status(&view, cx),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Dirty),
            "the window has not seen the other writer's commit"
        );

        cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
        cx.simulate_keystrokes("cmd-s");
        settle_library(cx);
        assert_eq!(
            edit_status(&view, cx),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Conflict)
        );
        assert!(
            cx.debug_bounds("resource-edit-status").is_some(),
            "the inspector shows the edit's status"
        );
        assert_eq!(inspector_content(&view, cx), "Local # Review");
        assert_eq!(library.head(&resource_id)?, competing);
        Ok(())
    })());
}

/// Turns Edit on and focuses the field `focus` picks from the inspector.
fn edit_field(
    view: &Entity<KitlingDesktop>,
    focus: fn(
        &crate::routes::resources::resource_inspector::ResourceInspectorView,
        &gpui::App,
    ) -> gpui::FocusHandle,
    cx: &mut VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        let inspector = inspector(view, cx);
        inspector.update(cx, |inspector, cx| inspector.start_editing(window, cx));
        let focus = focus(inspector.read(cx), cx);
        focus.focus(window, cx);
    });
    settle_library(cx);
}

/// Turns Edit on and types `text` at the start of the description field.
fn type_into_description(view: &Entity<KitlingDesktop>, text: &str, cx: &mut VisualTestContext) {
    edit_field(
        view,
        |inspector, cx| inspector.description().read(cx).focus_handle(cx),
        cx,
    );
    cx.simulate_input(text);
    settle_library(cx);
}

/// Turns Edit on and replaces the name field's text with `text`.
fn retype_name(view: &Entity<KitlingDesktop>, text: &str, cx: &mut VisualTestContext) {
    edit_field(
        view,
        |inspector, cx| inspector.name().read(cx).focus_handle(cx),
        cx,
    );
    cx.simulate_keystrokes("cmd-a");
    cx.simulate_input(text);
    settle_library(cx);
}

fn inspector_description(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> String {
    view.read_with(cx, |view, cx| {
        inspector(view, cx)
            .read(cx)
            .description()
            .read(cx)
            .value()
            .to_string()
    })
}

fn inspector_name(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> String {
    view.read_with(cx, |view, cx| {
        inspector(view, cx)
            .read(cx)
            .name()
            .read(cx)
            .value()
            .to_string()
    })
}

/// Lets time pass well beyond every typing debounce, as a person pausing mid-sentence does.
fn pause(cx: &mut VisualTestContext) {
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    settle_library(cx);
}

/// Binds the app's shortcuts and makes the window key, so focus changes report blur.
fn bind_app_keys(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        cx.bind_keys(crate::keymap::app_key_bindings());
        window.activate_window();
    });
    settle_library(cx);
}

/// The Library, its Skill, and the window [`open_with_selected_skill`] opened.
type SelectedSkill<'a> = (
    TempLibrary,
    ResourceId,
    Entity<KitlingDesktop>,
    &'a mut VisualTestContext,
);

/// A Library holding one Skill, open with the Skill selected and the app's shortcuts bound.
fn open_with_selected_skill(
    cx: &mut gpui::TestAppContext,
) -> Result<SelectedSkill<'_>, Box<dyn std::error::Error>> {
    let library = TempLibrary::new()?;
    let resource_id = library.create_skill("Review", "# Review")?;
    let (view, cx) = open_library(cx, &library);
    bind_app_keys(cx);
    select(&view, &resource_id, cx);
    assert_eq!(library.revision_count(&resource_id)?, 1);
    Ok((library, resource_id, view, cx))
}

/// Pausing while typing never creates a version: the edit stays unsaved, so no AI harness
/// receives a half-typed description.
#[gpui::test]
fn typing_with_pauses_creates_no_version(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into_description(&view, "Checks ", cx);
        pause(cx);
        cx.simulate_input("diffs");
        pause(cx);
        assert_eq!(library.revision_count(&resource_id)?, 1);
        assert_eq!(
            edit_status(&view, cx),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Dirty)
        );
        Ok(())
    })());
}

/// Leaves Edit, as Done does.
fn press_done(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, _, cx| {
        inspector(view, cx).update(
            cx,
            crate::routes::resources::resource_inspector::ResourceInspectorView::finish_editing,
        );
    });
    settle_library(cx);
}

/// Done finishes the whole edit: the description and the body, however many pauses they had,
/// become one version.
#[gpui::test]
fn done_commits_every_field_as_one_version(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into_description(&view, "Checks ", cx);
        pause(cx);
        cx.simulate_input("diffs");
        pause(cx);
        type_into_inspector(&view, "Local ", cx);
        pause(cx);
        assert_eq!(library.revision_count(&resource_id)?, 1);
        press_done(&view, cx);
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert_eq!(inspector_description(&view, cx), "Checks diffs");
        assert_eq!(inspector_content(&view, cx), "Local # Review");
        assert_eq!(
            edit_status(&view, cx),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Clean)
        );
        edit_field(
            &view,
            |inspector, cx| inspector.content().read(cx).focus_handle(cx),
            cx,
        );
        press_done(&view, cx);
        assert_eq!(
            library.revision_count(&resource_id)?,
            2,
            "a finished edit with nothing new creates no version"
        );
        Ok(())
    })());
}

/// Moves keyboard focus to the Resource list, as a click outside the inspector does.
fn focus_list(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.resource_route
            .update(cx, |route, cx| route.focus_collection(window, cx));
    });
    settle_library(cx);
}

/// Moving between fields, or out of the details, does not finish the edit: only Done does.
#[gpui::test]
fn leaving_a_field_creates_no_version(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into_description(&view, "Checks diffs", cx);
        retype_name(&view, "review", cx);
        focus_list(&view, cx);
        assert_eq!(library.revision_count(&resource_id)?, 1);
        assert_eq!(
            edit_status(&view, cx),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Dirty)
        );
        Ok(())
    })());
}

/// An empty name is never committed.
#[gpui::test]
fn done_commits_only_a_valid_name(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        retype_name(&view, " ", cx);
        press_done(&view, cx);
        assert_eq!(library.revision_count(&resource_id)?, 1);
        assert_eq!(
            edit_status(&view, cx),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Invalid)
        );

        retype_name(&view, "review", cx);
        press_done(&view, cx);
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert_eq!(listed_names(&view, cx), ["review"]);
        Ok(())
    })());
}

/// Escape while editing cancels, as it does in the editor sheet and the New resource dialog.
/// With unsaved edits it asks first: Keep editing stays, Discard changes drops the edits and
/// returns to reading. It never commits (no rename question, no new version), and the details
/// stay open. With nothing unsaved it leaves Edit at once.
#[gpui::test]
fn escape_while_editing_cancels(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        retype_name(&view, "Review v2", cx);
        cx.simulate_keystrokes("escape");
        settle_library(cx);
        assert!(cx.has_pending_prompt(), "Escape asks before dropping edits");
        cx.simulate_prompt_answer("Keep editing");
        settle_library(cx);
        assert!(editing(&view, cx), "Keep editing stays in Edit");
        assert_eq!(inspector_name(&view, cx), "Review v2");

        cx.simulate_keystrokes("escape");
        settle_library(cx);
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert!(!editing(&view, cx));
        assert_eq!(inspector_name(&view, cx), "Review");
        assert_eq!(library.revision_count(&resource_id)?, 1);
        assert_eq!(
            edit_status(&view, cx),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Clean)
        );
        view.read_with(cx, |view, cx| {
            assert!(
                view.resource_route.read(cx).selected_id(cx).is_some(),
                "Escape while editing does not close the details"
            );
        });

        edit_field(
            &view,
            |inspector, cx| inspector.description().read(cx).focus_handle(cx),
            cx,
        );
        cx.simulate_keystrokes("escape");
        settle_library(cx);
        assert!(
            !cx.has_pending_prompt(),
            "nothing unsaved, so nothing to ask"
        );
        assert!(!editing(&view, cx));
        assert_eq!(library.revision_count(&resource_id)?, 1);
        Ok(())
    })());
}

/// Escape right after real keystrokes in the description or the body asks first, and so does
/// text the edit has not recorded yet (Escape compares the fields, not the edit's status);
/// Discard changes restores every field.
#[gpui::test]
fn escape_while_editing_cancels_typing_in_description_and_body(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let description = inspector_description(&view, cx);
        let body = inspector_content(&view, cx);
        edit_field(
            &view,
            |inspector, cx| inspector.description().read(cx).focus_handle(cx),
            cx,
        );
        cx.simulate_keystrokes("x y z escape");
        assert!(
            cx.has_pending_prompt(),
            "Escape asks before dropping typed description text"
        );
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert!(!editing(&view, cx));
        assert_eq!(inspector_description(&view, cx), description);

        edit_field(
            &view,
            |inspector, cx| inspector.content().read(cx).focus_handle(cx),
            cx,
        );
        cx.simulate_keystrokes("x y z escape");
        assert!(
            cx.has_pending_prompt(),
            "Escape asks before dropping typed body text"
        );
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert!(!editing(&view, cx));
        assert_eq!(inspector_content(&view, cx), body);

        // Text in the field the edit has not been told about (an input that set its value
        // without a change event) is still unsaved.
        edit_field(
            &view,
            |inspector, cx| inspector.description().read(cx).focus_handle(cx),
            cx,
        );
        view.update_in(cx, |view, window, cx| {
            let field = inspector(view, cx).read(cx).description().clone();
            field.update(cx, |input, cx| input.set_value("Unrecorded", window, cx));
        });
        cx.simulate_keystrokes("escape");
        assert!(
            cx.has_pending_prompt(),
            "Escape asks about text the edit has not recorded"
        );
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert!(!editing(&view, cx));
        assert_eq!(inspector_description(&view, cx), description);
        assert_eq!(library.revision_count(&resource_id)?, 1);
        Ok(())
    })());
}

/// An edit that was never finished is kept as a recoverable draft, not a version: opening the
/// Resource again (as after a crash) offers to restore it.
#[gpui::test]
fn an_unfinished_edit_is_kept_as_a_recoverable_draft(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into_description(&view, "Checks diffs", cx);
        pause(cx);
        assert!(stored_draft(&view, &resource_id, cx)?.is_some());

        // A Library switch drops the window's edit without saving it, as a closed window does.
        view.update(cx, |view, cx| {
            view.resource_route.update(
                cx,
                crate::routes::resources::resource_route::ResourceRoute::reset_for_library_switch,
            );
        });
        settle_library(cx);
        assert_eq!(library.revision_count(&resource_id)?, 1);
        select(&view, &resource_id, cx);
        assert!(
            cx.has_pending_prompt(),
            "reopening offers the unsaved draft"
        );
        cx.simulate_prompt_answer("Restore draft");
        settle_library(cx);
        assert_eq!(inspector_description(&view, cx), "Checks diffs");
        assert_eq!(library.revision_count(&resource_id)?, 1);
        Ok(())
    })());
}

/// Moving on to another Resource finishes the edit of the one being left.
#[gpui::test]
fn choosing_another_resource_commits_the_edit(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let other = library.create_skill("Deploy", "# Deploy")?;
        type_into_inspector(&view, "Local ", cx);
        pause(cx);
        select(&view, &other, cx);
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert_eq!(stored_draft(&view, &resource_id, cx)?, None);
        Ok(())
    })());
}

/// A rename that changes the name AI harnesses invoke the Skill by asks first; cancelling
/// keeps the current name and creates no version.
#[gpui::test]
fn renaming_asks_before_changing_the_invocation_name(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        retype_name(&view, "Code review", cx);
        press_done(&view, cx);
        settle_library(cx);
        assert!(cx.has_pending_prompt(), "the rename asks first");
        cx.simulate_prompt_answer("Cancel");
        settle_library(cx);
        assert_eq!(inspector_name(&view, cx), "Review");
        assert_eq!(library.revision_count(&resource_id)?, 1);

        retype_name(&view, "Code review", cx);
        press_done(&view, cx);
        settle_library(cx);
        cx.simulate_prompt_answer("Rename");
        settle_library(cx);
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert_eq!(listed_names(&view, cx), ["Code review"]);
        Ok(())
    })());
}

/// Choosing Save when quitting or closing asks before a rename too. Declining the rename keeps
/// the window open with the name restored; confirming it saves and lets the window close.
#[gpui::test]
fn saving_on_close_asks_before_a_rename(cx: &mut gpui::TestAppContext) {
    use std::{cell::Cell, rc::Rc};
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let request_close = |cx: &mut VisualTestContext| {
            let allowed = Rc::new(Cell::new(None));
            cx.update(|window, cx| {
                let guard = view.update(cx, |view, cx| view.confirm_editor_transition(window, cx));
                let allowed = Rc::clone(&allowed);
                cx.spawn(async move |_| allowed.set(Some(guard.await)))
                    .detach();
            });
            settle_library(cx);
            cx.simulate_prompt_answer("Save");
            settle_library(cx);
            allowed
        };

        retype_name(&view, "Code review", cx);
        let allowed = request_close(cx);
        assert!(cx.has_pending_prompt(), "the rename asks first");
        assert_eq!(library.revision_count(&resource_id)?, 1);
        cx.simulate_prompt_answer("Cancel");
        settle_library(cx);
        assert_eq!(
            allowed.get(),
            Some(false),
            "declining the rename cancels the close"
        );
        assert_eq!(inspector_name(&view, cx), "Review");
        assert_eq!(library.revision_count(&resource_id)?, 1);

        retype_name(&view, "Code review", cx);
        let allowed = request_close(cx);
        cx.simulate_prompt_answer("Rename");
        settle_library(cx);
        assert_eq!(allowed.get(), Some(true));
        assert_eq!(library.revision_count(&resource_id)?, 2);
        Ok(())
    })());
}

/// A rename that keeps the invocation name commits without asking.
#[gpui::test]
fn a_rename_that_keeps_the_invocation_name_commits_without_asking(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        retype_name(&view, "review", cx);
        cx.simulate_keystrokes("cmd-s");
        settle_library(cx);
        assert!(!cx.has_pending_prompt());
        assert_eq!(library.revision_count(&resource_id)?, 2);
        Ok(())
    })());
}

fn editing(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> bool {
    view.read_with(cx, |view, cx| inspector(view, cx).read(cx).editing())
}

/// Whether the last frame rendered an element with `id`.
fn rendered(id: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| gpui_base::test_support::find(window, &[], &id.into()).is_some())
}

/// Clicks the center of the element whose debug selector is `selector`.
fn click_selector(selector: &'static str, cx: &mut VisualTestContext) -> TestResult {
    let bounds = cx
        .debug_bounds(selector)
        .ok_or_else(|| format!("{selector} is not rendered"))?;
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    settle_library(cx);
    Ok(())
}

/// A long description opens with a Skill whose description runs over many lines.
fn open_with_long_description(
    cx: &mut gpui::TestAppContext,
) -> Result<(TempLibrary, Entity<KitlingDesktop>, &mut VisualTestContext), Box<dyn std::error::Error>>
{
    let library = TempLibrary::new()?;
    let description = "Reviews a pull request for correctness, naming, and tests. ".repeat(8);
    let resource_id = library.create_described_skill("Review", description.trim(), "# Review")?;
    let (view, cx) = open_library(cx, &library);
    bind_app_keys(cx);
    select(&view, &resource_id, cx);
    Ok((library, view, cx))
}

/// The description reads in full, with no Show more toggle, under its "When agents use this"
/// label. Reading is only reading: clicking the name or the description edits neither.
#[gpui::test]
fn reading_shows_the_full_description_and_edits_nothing(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, view, cx) = open_with_long_description(cx)?;
        assert!(!rendered("resource-description-toggle", cx));
        let text = cx
            .debug_bounds("resource-description-summary")
            .ok_or("the description is shown")?;
        assert!(
            text.size.height
                > gpui::px(
                    3.0 * crate::routes::resources::resource_presenters::RESOURCE_CONTENT_LINE_HEIGHT_PX
                ),
            "the description is not clamped: {text:?}"
        );
        assert!(cx.debug_bounds("resource-description-label").is_some());
        click_selector("resource-description-summary", cx)?;
        click_selector("resource-name", cx)?;
        assert!(!editing(&view, cx));
        assert!(cx.debug_bounds("resource-description-editor").is_none());
        assert!(cx.debug_bounds("resource-name-editor").is_none());
        Ok(())
    })());
}

/// Edit turns the name, the description, and the body into fields together; Cancel, with
/// nothing changed, returns every one of them to reading.
#[gpui::test]
fn edit_turns_every_field_into_a_field_and_cancel_returns(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, view, cx) = open_with_long_description(cx)?;
        click_control("resource-edit-toggle", cx);
        assert!(editing(&view, cx));
        assert!(cx.debug_bounds("resource-name-editor").is_some());
        assert!(cx.debug_bounds("resource-description-editor").is_some());
        assert!(cx.debug_bounds("resource-name").is_none());
        assert!(cx.debug_bounds("resource-description-summary").is_none());

        click_control("cancel-resource-edit", cx);
        assert!(!editing(&view, cx));
        assert!(cx.debug_bounds("resource-name").is_some());
        assert!(cx.debug_bounds("resource-description-summary").is_some());
        assert!(cx.debug_bounds("resource-name-editor").is_none());
        assert!(cx.debug_bounds("resource-description-editor").is_none());
        Ok(())
    })());
}

/// An "Instructions" label marks where the description ends and the body starts, in reading
/// and in Edit, with section spacing rather than a wide gap above it.
#[gpui::test]
fn an_instructions_label_starts_the_body(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _view, cx) = open_with_long_description(cx)?;
        for (description, body) in [
            ("resource-description-summary", "resource-content-preview"),
            (
                "resource-description-editor",
                "resource-content-source-editor",
            ),
        ] {
            if description == "resource-description-editor" {
                click_control("resource-edit-toggle", cx);
            }
            let description = cx
                .debug_bounds(description)
                .ok_or("the description is shown")?;
            let label = cx
                .debug_bounds("resource-body-label")
                .ok_or("the body is labelled")?;
            let body = cx.debug_bounds(body).ok_or("the body is shown")?;
            assert!(
                label.top() >= description.bottom(),
                "{label:?} {description:?}"
            );
            assert!(body.top() >= label.bottom(), "{body:?} {label:?}");
            assert!(
                label.top() - description.bottom() <= gpui::px(32.),
                "the label sits a section gap below the description: {label:?} {description:?}"
            );
        }
        cx.update(|window, _| {
            let label = desktop_ui::rendered_node(window, "resource-body-label");
            assert_eq!(label.label(), Some("Instructions"));
        });
        Ok(())
    })());
}

/// Clicks the rendered control `id`.
fn click_control(id: impl Into<gpui::ElementId>, cx: &mut VisualTestContext) {
    let id = id.into();
    let center = cx.update(|window, _| desktop_ui::rendered_node(window, id).bounds().center());
    cx.simulate_click(center, gpui::Modifiers::none());
    settle_library(cx);
}

/// While an edit is unsaved, one row under the header says so; the header's Save makes it a
/// version and returns to reading.
#[gpui::test]
fn the_unsaved_row_shows_while_dirty_and_save_clears_it(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        assert!(!rendered("resource-unsaved-row", cx));
        type_into_inspector(&view, "Local ", cx);
        cx.update(|window, _| {
            let row = desktop_ui::rendered_node(window, "resource-unsaved-row");
            assert_eq!(row.role(), Some(gpui::Role::Status));
            assert_eq!(
                row.label(),
                Some("Unsaved edits, not in your harnesses yet")
            );
            let save = desktop_ui::rendered_node(window, "save-resource-edit");
            assert_eq!(save.label(), Some("Save"));
            assert_ne!(save.disabled(), Some(true), "a change can be saved");
            let cancel = desktop_ui::rendered_node(window, "cancel-resource-edit");
            assert_eq!(cancel.label(), Some("Cancel"));
        });
        assert!(
            !rendered("discard-resource-edit", cx),
            "Cancel is the one way out"
        );
        click_control("save-resource-edit", cx);
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert!(!rendered("resource-unsaved-row", cx));
        assert!(!editing(&view, cx), "Save returns to reading");
        Ok(())
    })());
}

/// Cancel gives every unsaved edit up, without asking: the current version shows again, its
/// draft is gone, and the details return to reading.
#[gpui::test]
fn cancel_clears_the_unsaved_row_and_the_draft(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into_inspector(&view, "Local ", cx);
        write_draft(cx);
        assert!(stored_draft(&view, &resource_id, cx)?.is_some());
        click_control("cancel-resource-edit", cx);
        assert!(!cx.has_pending_prompt(), "Cancel was the answer");
        assert!(!rendered("resource-unsaved-row", cx));
        assert!(!editing(&view, cx));
        assert_eq!(inspector_content(&view, cx), "# Review");
        assert_eq!(stored_draft(&view, &resource_id, cx)?, None);
        assert_eq!(library.revision_count(&resource_id)?, 1);
        Ok(())
    })());
}

/// At the compact width (720 px) the details are one column, reading and editing: the header,
/// the unsaved row, the facts, the description, the "Instructions" label, and the body start on
/// one left edge, and every field and row ends on one right edge.
#[gpui::test]
fn a_narrow_details_pane_keeps_one_column(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, view, cx) = open_with_long_description(cx)?;
        cx.simulate_resize(gpui::size(gpui::px(720.), gpui::px(800.)));
        settle_library(cx);
        let edges = |cx: &mut VisualTestContext, ids: &[&'static str]| {
            ids.iter()
                .map(|id| {
                    let bounds = cx.debug_bounds(id).unwrap_or_else(|| {
                        cx.update(|window, _| desktop_ui::rendered_node(window, *id).bounds())
                    });
                    (*id, bounds.left(), bounds.right())
                })
                .collect::<Vec<_>>()
        };
        let reading = edges(
            cx,
            &[
                "resource-detail-compact-identity",
                "resource-facts",
                "resource-description-label",
                "resource-body-label",
            ],
        );
        for (id, left, _) in &reading {
            assert_eq!(
                *left, reading[0].1,
                "{id} starts on the column's edge: {reading:?}"
            );
        }
        type_into_inspector(&view, "Local ", cx);
        let editing = edges(
            cx,
            &[
                "resource-detail-compact-navigation",
                "resource-name-editor",
                "resource-unsaved-row",
                "resource-facts",
                "resource-description-editor",
                "resource-content-source-editor",
            ],
        );
        let left = reading[0].1;
        let right = editing[0].2;
        for (id, start, end) in &editing {
            if *id != "resource-name-editor" {
                assert_eq!(
                    *start, left,
                    "{id} starts on the column's edge: {editing:?}"
                );
            }
            assert_eq!(*end, right, "{id} ends on the column's edge: {editing:?}");
        }
        let last = cx.update(|window, _| {
            desktop_ui::rendered_node(window, "resource-more-actions").bounds()
        });
        assert_eq!(
            last.right(),
            right,
            "the header's last action ends there too"
        );
        Ok(())
    })());
}

/// Reports `event` from the detail pane, as its menu item or link does.
fn detail_event(
    view: &Entity<KitlingDesktop>,
    event: crate::routes::resources::resource_route::detail_view::ResourceDetailEvent,
    cx: &mut VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.handle_detail_event(event, window, cx);
        });
    });
    settle_library(cx);
}

/// More actions → Version history.
fn open_version_history(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    detail_event(
        view,
        crate::routes::resources::resource_route::detail_view::ResourceDetailEvent::ShowVersionHistory,
        cx,
    );
}

/// A Resource's first version, brought in from outside Kitling (an imported file or a Harness
/// folder found on first scan), is not an outside change: nothing changed. The inspector shows no
/// "Changed in" line, and history calls the version added, not changed.
#[gpui::test]
fn a_first_version_from_outside_kitling_is_not_an_outside_change(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let source = tempfile::tempdir()?;
        let path = source.path().join("imagegen.md");
        std::fs::write(&path, "# imagegen\n\nGenerate images.\n")?;
        let (view, cx) = open_library(cx, &library);
        bind_app_keys(cx);
        cx.update(|window, cx| {
            let editor = view.update(cx, |view, cx| view.resource_editor(window, cx));
            editor.update(cx, |editor, cx| {
                editor.import_resource_from_path(&path, window, cx);
            });
        });
        settle_library(cx);
        let resource_id = view
            .read_with(cx, |view, cx| {
                view.resource_route.read(cx).selected_id_cloned(cx)
            })
            .ok_or("the imported Resource is not selected")?;
        assert_eq!(library.revision_count(&resource_id)?, 1);
        select(&view, &resource_id, cx);
        assert!(
            rendered("resource-more-actions", cx),
            "the inspector shows the imported Resource"
        );

        assert!(
            !rendered("resource-delivery-exception", cx),
            "nothing changed outside Kitling"
        );
        open_version_history(&view, cx);
        let label = version_row(0, cx).label().unwrap_or_default().to_owned();
        assert!(
            label.starts_with("Added"),
            "the first version is added, not changed: {label}"
        );
        Ok(())
    })());
}

/// Two imports run at once, since nothing stops a second while the first is in flight. The first
/// to answer ends only itself: the shell stays busy until the other answers too.
#[gpui::test]
fn the_first_of_two_overlapping_mutations_to_answer_leaves_the_shell_busy(
    cx: &mut gpui::TestAppContext,
) {
    use crate::routes::resource_editor::editor_controller::ResourceEditorEvent;
    use std::{cell::RefCell, rc::Rc};
    check((|| {
        let library = TempLibrary::new()?;
        let source = tempfile::tempdir()?;
        let first = source.path().join("first.md");
        let second = source.path().join("second.md");
        std::fs::write(&first, "# first\n\nThe first import.\n")?;
        std::fs::write(&second, "# second\n\nThe second import.\n")?;
        let (view, cx) = open_library(cx, &library);
        let editor = view.update_in(cx, KitlingDesktop::resource_editor);
        let busy_after_each_import = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update(|_, cx| {
            let seen = Rc::clone(&busy_after_each_import);
            let mutation_state = view.read(cx).mutation_state.clone();
            cx.subscribe(&editor, move |_, event, cx| {
                if matches!(event, ResourceEditorEvent::Imported { .. }) {
                    seen.borrow_mut().push(mutation_state.read(cx).is_busy());
                }
            })
        });
        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.import_resource_from_path(&first, window, cx);
                editor.import_resource_from_path(&second, window, cx);
            });
        });
        settle_library(cx);
        assert_eq!(*busy_after_each_import.borrow(), [true, false]);
        Ok(())
    })());
}

/// A Library holding one Skill with two versions, open with the Skill selected. The first
/// version has a description and the second none, so the versions differ in metadata too.
fn open_with_two_versions(
    cx: &mut gpui::TestAppContext,
) -> Result<SelectedSkill<'_>, Box<dyn std::error::Error>> {
    let library = TempLibrary::new()?;
    let resource_id = library.create_described_skill("Review", "Reviews changes.", "# Review")?;
    let head = library.head(&resource_id)?;
    library.update_skill(&resource_id, "Review", "# Review twice", &head)?;
    let (view, cx) = open_library(cx, &library);
    bind_app_keys(cx);
    select(&view, &resource_id, cx);
    assert_eq!(library.revision_count(&resource_id)?, 2);
    Ok((library, resource_id, view, cx))
}

/// The rendered label of history row `index`.
fn version_row(
    index: usize,
    cx: &mut VisualTestContext,
) -> gpui_base::test_support::ElementSnapshot {
    cx.update(|window, _| desktop_ui::rendered_node(window, ("version-history-row", index)))
}

/// Whether one of the inspector's text inputs holds keyboard focus.
fn an_inspector_input_is_focused(
    view: &Entity<KitlingDesktop>,
    cx: &mut VisualTestContext,
) -> bool {
    view.update_in(cx, |view, window, cx| {
        let inspector = inspector(view, cx).read(cx);
        [
            inspector.name().read(cx).focus_handle(cx),
            inspector.content().read(cx).focus_handle(cx),
            inspector.description().read(cx).focus_handle(cx),
        ]
        .iter()
        .any(|input| input.contains_focused(window, cx))
    })
}

/// Whether the editor sheet holds an open session.
fn editor_sheet_open(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> bool {
    view.read_with(cx, |view, cx| {
        view.resource_editor
            .as_ref()
            .is_some_and(|editor| editor.read(cx).intent(cx).is_some())
    })
}

/// The label of the rendered element `id`.
fn rendered_label(id: impl Into<gpui::ElementId>, cx: &mut VisualTestContext) -> String {
    let id = id.into();
    cx.update(|window, _| {
        desktop_ui::rendered_node(window, id)
            .label()
            .unwrap_or_default()
            .to_owned()
    })
}

/// A Library holding one Skill with three versions, open with the Skill selected.
fn open_with_three_versions(
    cx: &mut gpui::TestAppContext,
) -> Result<SelectedSkill<'_>, Box<dyn std::error::Error>> {
    let library = TempLibrary::new()?;
    let resource_id = library.create_skill("Review", "# Review")?;
    let head = library.head(&resource_id)?;
    library.update_skill(&resource_id, "Review", "# Review twice", &head)?;
    let head = library.head(&resource_id)?;
    library.update_skill(&resource_id, "Review", "# Review thrice", &head)?;
    let (view, cx) = open_library(cx, &library);
    bind_app_keys(cx);
    select(&view, &resource_id, cx);
    assert_eq!(library.revision_count(&resource_id)?, 3);
    Ok((library, resource_id, view, cx))
}

/// Version history opens in place in the inspector: no sheet, no focused field, a back
/// control, the title with the Resource's name under it, and one list of versions, newest
/// first, the current one marked with a Current badge.
#[gpui::test]
fn version_history_opens_in_the_inspector(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_two_versions(cx)?;
        open_version_history(&view, cx);
        assert!(!editor_sheet_open(&view, cx), "no editor sheet opens");
        assert!(!an_inspector_input_is_focused(&view, cx));
        assert!(
            !rendered("resource-more-actions", cx),
            "the details give way"
        );
        assert_eq!(rendered_label("version-history-back", cx), "Back to Review");
        let title =
            cx.update(|window, _| desktop_ui::rendered_node(window, "version-history-title"));
        assert_eq!(title.role(), Some(gpui::Role::Heading));
        assert_eq!(title.label(), Some("Review"), "the name is the title");
        let section =
            cx.update(|window, _| desktop_ui::rendered_node(window, "version-history-label"));
        assert_eq!(section.role(), Some(gpui::Role::Heading));
        assert_eq!(section.label(), Some("Version history"));
        let current = version_row(0, cx);
        assert!(
            current
                .label()
                .is_some_and(|label| label.starts_with("Edited in Kitling,")
                    && label.ends_with(", current version")),
            "{:?}",
            current.label()
        );
        // Exactly one Current badge, on the current version.
        assert_eq!(
            rendered_label(("version-history-current-badge", 0_usize), cx),
            "Current"
        );
        assert!(
            cx.update(|window, _| gpui_base::test_support::find(
                window,
                &[],
                &("version-history-current-badge", 1_usize).into()
            )
            .is_none()),
            "only the current version has the badge"
        );
        // The newest earlier version is expanded by default, and keyboard focus is on it; the
        // current version expands by click to what it changed.
        assert_eq!(current.role(), Some(gpui::Role::Button));
        assert_eq!(current.expanded(), Some(false));
        let earlier = version_row(1, cx);
        assert_eq!(earlier.role(), Some(gpui::Role::Button));
        assert_eq!(earlier.expanded(), Some(true));
        assert_eq!(earlier.focused(), Some(true));
        Ok(())
    })());
}

/// The comparison a busy Library could not read yet is asked again quietly: no error shows
/// while it retries, and the changes do once the Library has room.
#[gpui::test]
fn a_busy_version_comparison_is_asked_again_quietly(cx: &mut gpui::TestAppContext) {
    use desktop_app::verify_faults::{FaultAnswer, ReadFault, VerifyFaults};
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_two_versions(cx)?;
        // The first comparison's read answers busy.
        cx.update(|_, cx| {
            VerifyFaults::install(
                cx,
                &[ReadFault::new(OperationKind::ReadRevisionChanges, FaultAnswer::Busy).times(1)],
            );
        });
        open_version_history(&view, cx);
        assert!(
            !rendered("version-history-diff-error", cx),
            "a busy comparison showed an error"
        );
        cx.executor()
            .advance_clock(crate::busy_backoff::BUSY_BACKOFF[0]);
        settle_library(cx);
        assert!(!rendered("version-history-diff-error", cx));
        assert!(
            !rendered_label(("version-history-file", 0_usize), cx).is_empty(),
            "the changes show once the Library has room"
        );
        Ok(())
    })());
}

/// A comparison still busy after every quiet retry fails in plain words, with Try again on
/// its button rather than in its message, and no raw error.
#[gpui::test]
fn a_version_comparison_busy_past_every_retry_fails_in_plain_words(cx: &mut gpui::TestAppContext) {
    use desktop_app::verify_faults::{FaultAnswer, ReadFault, VerifyFaults};
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_two_versions(cx)?;
        cx.update(|_, cx| {
            VerifyFaults::install(
                cx,
                &[ReadFault::new(
                    OperationKind::ReadRevisionChanges,
                    FaultAnswer::Busy,
                )],
            );
        });
        open_version_history(&view, cx);
        let (last, pauses) = crate::busy_backoff::BUSY_BACKOFF
            .split_last()
            .ok_or("the backoff has pauses")?;
        for pause in pauses {
            assert!(
                !rendered("version-history-diff-error", cx),
                "before {pause:?}"
            );
            cx.executor().advance_clock(*pause);
            settle_library(cx);
        }
        assert!(!rendered("version-history-diff-error", cx));
        cx.executor().advance_clock(*last);
        settle_library(cx);
        assert_eq!(
            rendered_label("version-history-diff-error", cx),
            "Couldn’t load the changes. Your Resource is unchanged."
        );
        assert!(rendered("retry-version-history-diff", cx));
        Ok(())
    })());
}

/// The labels of the open version's diff lines, in order.
fn diff_line_labels(cx: &mut VisualTestContext) -> Vec<String> {
    (0..24_usize)
        .filter_map(|index| {
            cx.update(|window, _| {
                gpui_base::test_support::find(
                    window,
                    &[],
                    &("version-history-diff-line", index).into(),
                )
                .and_then(|node| node.label().map(ToOwned::to_owned))
            })
        })
        .collect()
}

/// The open version says what it changed from the version before it (L5): each file with its
/// +/− counts in words, then its lines (lines that came marked +, lines that went marked −).
/// The current version has nothing to use; an earlier one offers Use this version. The newest
/// earlier version opens first; Enter collapses it and Space expands the current one.
#[gpui::test]
fn the_open_version_shows_what_it_changed_from_the_version_before(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_two_versions(cx)?;
        open_version_history(&view, cx);
        assert_eq!(version_row(1, cx).expanded(), Some(true));
        assert_eq!(rendered_label("use-this-version", cx), "Use this version");
        desktop_ui::press(cx, "enter");
        settle_library(cx);
        assert_eq!(version_row(1, cx).expanded(), Some(false));
        assert!(!rendered("version-history-expanded-heading", cx));
        cx.simulate_keystrokes("up");
        settle_library(cx);
        desktop_ui::press(cx, "space");
        settle_library(cx);
        assert_eq!(version_row(0, cx).expanded(), Some(true));
        assert_eq!(
            rendered_label("version-history-expanded-heading", cx),
            "Changed from the version before"
        );
        // The description is version metadata, not a file; its change leads the files'.
        assert_eq!(
            rendered_label(("version-history-file", 0_usize), cx),
            "Description, +0 −1"
        );
        assert_eq!(
            rendered_label(("version-history-file", 1_usize), cx),
            "SKILL.md, +1 −1"
        );
        // From the version before ("# Review") to the current one ("# Review twice").
        let lines = diff_line_labels(cx);
        assert!(
            lines.contains(&"Removed in SKILL.md: # Review".to_owned())
                && lines.contains(&"Added in SKILL.md: # Review twice".to_owned()),
            "{lines:?}"
        );
        assert!(
            !rendered("use-this-version", cx),
            "the current version is in use"
        );
        assert!(
            !rendered("version-history-show-all", cx),
            "every changed line already shows"
        );
        Ok(())
    })());
}

/// The arrow keys move between the versions, the current one included.
#[gpui::test]
fn the_arrow_keys_move_between_versions(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_three_versions(cx)?;
        open_version_history(&view, cx);
        assert_eq!(version_row(1, cx).focused(), Some(true));
        cx.simulate_keystrokes("down");
        settle_library(cx);
        assert_eq!(version_row(2, cx).focused(), Some(true));
        desktop_ui::press(cx, "enter");
        settle_library(cx);
        assert_eq!(version_row(2, cx).expanded(), Some(true));
        assert_eq!(
            version_row(1, cx).expanded(),
            Some(false),
            "one version is expanded at a time"
        );
        cx.simulate_keystrokes("up up");
        settle_library(cx);
        assert_eq!(
            version_row(0, cx).focused(),
            Some(true),
            "the current version too"
        );
        // A click expands too.
        click_control(("version-history-row", 1_usize), cx);
        assert_eq!(version_row(1, cx).expanded(), Some(true));
        Ok(())
    })());
}

/// A Resource with one version lists just that row, marked current, with no explanation
/// under it.
#[gpui::test]
fn a_single_version_shows_just_its_row(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_selected_skill(cx)?;
        open_version_history(&view, cx);
        assert!(
            version_row(0, cx)
                .label()
                .is_some_and(|label| label.ends_with(", current version"))
        );
        assert!(!rendered("version-history-expanded-heading", cx));
        assert!(!rendered("use-this-version", cx));
        assert!(
            !rendered("version-history-empty", cx),
            "no \"No earlier versions\""
        );
        assert_eq!(
            rendered_label(("version-history-current-badge", 0_usize), cx),
            "Current"
        );
        assert!(!rendered("version-history-single-note", cx));
        Ok(())
    })());
}

/// Version history keeps the details' header: the same height, the name as the title on the
/// same left edge, the back control where the details show the kind tile, and "Version
/// history" as a section label on the content's left edge, like "When agents use this".
#[gpui::test]
fn version_history_keeps_the_details_header(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_two_versions(cx)?;
        let details_header = cx
            .debug_bounds("resource-detail-header")
            .ok_or("the details header is shown")?;
        let details_title =
            cx.update(|window, _| desktop_ui::rendered_node(window, "resource-name").bounds());
        let description_label = cx
            .debug_bounds("resource-description-label")
            .ok_or("the description label is shown")?;
        open_version_history(&view, cx);
        let history_header = cx
            .debug_bounds("version-history-header")
            .ok_or("the history header is shown")?;
        let (title, section, row) = cx.update(|window, _| {
            let node = |id: gpui::ElementId| desktop_ui::rendered_node(window, id).bounds();
            (
                node("version-history-title".into()),
                node("version-history-label".into()),
                node(("version-history-row", 0_usize).into()),
            )
        });
        assert_eq!(history_header.size.height, details_header.size.height);
        assert_eq!(title.origin.x, details_title.origin.x, "the title lines up");
        assert_eq!(
            title.size.height, details_title.size.height,
            "same title size"
        );
        assert_eq!(section.origin.x, description_label.origin.x);
        assert!(
            (row.origin.x + gpui::px(12.) - section.origin.x).abs() <= gpui::px(1.),
            "a row's text starts on the content's left edge: {row:?} {section:?}"
        );
        Ok(())
    })());
}

/// In a narrow window Version history stacks its header exactly like the details: back on its
/// own line above, then the kind tile and the name, each in the same place.
#[gpui::test]
fn a_narrow_version_history_stacks_its_header_like_the_details(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_two_versions(cx)?;
        cx.simulate_resize(gpui::size(gpui::px(600.), gpui::px(900.)));
        settle_library(cx);
        let bounds = |cx: &mut VisualTestContext, id: &'static str| {
            cx.update(|window, _| desktop_ui::rendered_node(window, id).bounds())
        };
        let details = (
            cx.debug_bounds("resource-detail-compact-navigation")
                .ok_or("the details stack their header")?,
            cx.debug_bounds("resource-detail-compact-identity")
                .ok_or("the details stack their header")?,
            bounds(cx, "back-to-library"),
            bounds(cx, "resource-name"),
        );
        open_version_history(&view, cx);
        let history = (
            cx.debug_bounds("version-history-compact-navigation")
                .ok_or("the history stacks its header")?,
            cx.debug_bounds("version-history-compact-identity")
                .ok_or("the history stacks its header")?,
            bounds(cx, "version-history-back"),
            bounds(cx, "version-history-title"),
        );
        assert_eq!(history.0, details.0, "the back line is in the same place");
        assert_eq!(history.1, details.1, "the name row is in the same place");
        assert_eq!(history.2, details.2, "back is in the same place");
        assert_eq!(history.3, details.3, "the name is in the same place");
        assert!(history.2.origin.y + history.2.size.height <= history.3.origin.y);
        // Just under the breakpoint, beside the sidebar (a narrow window hides it until shown),
        // the label and the rows keep the stacked header's left edge.
        cx.simulate_resize(gpui::size(gpui::px(750.), gpui::px(900.)));
        settle_library(cx);
        view.update(cx, |view, cx| {
            view.shell_state()
                .update(cx, crate::shell::shell_state::ShellState::toggle_sidebar);
        });
        settle_library(cx);
        let (back, label, row) = cx.update(|window, _| {
            let node = |id: gpui::ElementId| desktop_ui::rendered_node(window, id).bounds();
            (
                node("version-history-back".into()),
                node("version-history-label".into()),
                node(("version-history-row", 0_usize).into()),
            )
        });
        assert_eq!(label.origin.x, back.origin.x, "{label:?} {back:?}");
        assert!((row.origin.x + gpui::px(12.) - label.origin.x).abs() <= gpui::px(1.));
        Ok(())
    })());
}

/// A fact's value starts right after its label, left-aligned, not centred in the space left.
#[gpui::test]
fn a_fact_value_sits_next_to_its_label(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, _view, cx) = open_with_two_versions(cx)?;
        let (value, cell) = cx.update(|window, _| {
            let node = |id: gpui::ElementId| desktop_ui::rendered_node(window, id).bounds();
            (
                node("resource-versions-fact".into()),
                node("resource-versions-fact-value".into()),
            )
        });
        assert_eq!(value.origin.x, cell.origin.x);
        assert!(
            value.size.width < cell.size.width,
            "the value is as wide as its words: {value:?} in {cell:?}"
        );
        Ok(())
    })());
}

/// View change opens the history on the current version, showing what the change did.
#[gpui::test]
fn view_change_opens_the_history_on_what_the_change_did(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_two_versions(cx)?;
        detail_event(
            &view,
            crate::routes::resources::resource_route::detail_view::ResourceDetailEvent::ViewChange,
            cx,
        );
        assert_eq!(version_row(0, cx).expanded(), Some(true));
        assert_eq!(
            rendered_label("version-history-expanded-heading", cx),
            "Changed from the version before"
        );
        assert!(
            !rendered("use-this-version", cx),
            "the current version is in use"
        );
        Ok(())
    })());
}

/// Escape and the back control return to the details, and so does navigating Back.
#[gpui::test]
fn leaving_version_history_returns_to_the_details(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, resource_id, view, cx) = open_with_two_versions(cx)?;
        open_version_history(&view, cx);
        cx.simulate_keystrokes("escape");
        settle_library(cx);
        assert!(!rendered("version-history", cx));
        assert!(
            rendered("resource-more-actions", cx),
            "Escape returns to the details"
        );
        view.read_with(cx, |view, cx| {
            assert_eq!(
                view.resource_route.read(cx).selected_id(cx),
                Some(&resource_id)
            );
        });

        open_version_history(&view, cx);
        click_control("version-history-back", cx);
        assert!(!rendered("version-history", cx));
        assert!(rendered("resource-more-actions", cx));

        open_version_history(&view, cx);
        cx.simulate_keystrokes("cmd-[");
        settle_library(cx);
        assert!(!rendered("version-history", cx));
        assert!(
            rendered("resource-more-actions", cx),
            "Back returns to the details"
        );
        cx.simulate_keystrokes("cmd-]");
        settle_library(cx);
        assert!(
            rendered("version-history", cx),
            "Forward returns to the history"
        );
        Ok(())
    })());
}

/// The editor sheet edits; it no longer has a History surface.
#[gpui::test]
fn the_editor_sheet_offers_no_history(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_two_versions(cx)?;
        view.update_in(cx, |view, window, cx| {
            view.resource_editor(window, cx)
                .update(cx, |editor, cx| editor.edit_resource(window, cx));
        });
        settle_library(cx);
        assert!(editor_sheet_open(&view, cx));
        cx.update(|window, _| {
            let labels = gpui_base::test_support::snapshots(window)
                .into_iter()
                .filter_map(|node| node.label().map(str::to_owned))
                .collect::<Vec<_>>();
            assert!(labels.iter().any(|label| label == "Preview"));
            assert!(
                !labels.iter().any(|label| label.starts_with("History")),
                "{labels:?}"
            );
        });
        Ok(())
    })());
}

/// Use this version makes an older version current through a new Revision with its content,
/// then lists the new head as current.
#[gpui::test]
fn use_this_version_creates_a_new_head_with_the_old_digest(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let original = library.revision_digests(&resource_id)?;
        type_into_inspector(&view, "Local ", cx);
        cx.simulate_keystrokes("cmd-s");
        settle_library(cx);
        assert_eq!(library.revision_count(&resource_id)?, 2);

        open_version_history(&view, cx);
        assert!(!editor_sheet_open(&view, cx));
        click_control("use-this-version", cx);
        let digests = library.revision_digests(&resource_id)?;
        assert_eq!(digests.len(), 3);
        assert_eq!(digests[0], original[0]);
        // The list refreshed: three versions, the restored one current.
        let current = version_row(0, cx);
        assert!(
            current
                .label()
                .is_some_and(|label| label.ends_with(", current version")),
            "{:?}",
            current.label()
        );
        assert!(rendered("version-history", cx), "the history stays open");
        // Nothing is expanded, and focus moved to the version that was used.
        assert_eq!(version_row(2, cx).expanded(), Some(false));
        assert_eq!(version_row(2, cx).focused(), Some(true));
        // It follows no source, so its notification offers Undo.
        assert_eq!(rendered_label("restore-undo", cx), "Undo");
        assert!(!rendered("restore-resume-updates", cx));
        settle_notifications(cx);
        click_control("restore-undo", cx);
        let digests = library.revision_digests(&resource_id)?;
        assert_eq!(
            digests.len(),
            4,
            "Undo restores the version that was current"
        );
        assert_eq!(digests[0], digests[2]);
        Ok(())
    })());
}

/// Draws a fresh frame so a new notification's buttons can be found. Notifications don't slide in
/// during tests: the harness turns on reduced motion.
fn settle_notifications(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

/// Use this version on a skill that follows a source pauses its updates, and the notification
/// says so with Resume updates.
#[gpui::test]
fn use_this_version_on_a_following_skill_offers_resume_updates(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, resource_id, view, cx) = open_with_two_versions(cx)?;
        follow_a_source(
            &view,
            &resource_id,
            engine::upstream::FollowState::Following,
            cx,
        );
        open_version_history(&view, cx);
        click_control("use-this-version", cx);
        assert_eq!(
            rendered_label("restore-resume-updates", cx),
            "Resume updates"
        );
        assert!(!rendered("restore-undo", cx));
        Ok(())
    })());
}

/// Shows `resource_id` as the one member of a git source, taking its updates as `updates`.
fn follow_a_source(
    view: &Entity<KitlingDesktop>,
    resource_id: &ResourceId,
    updates: engine::upstream::FollowState,
    cx: &mut VisualTestContext,
) {
    let mut status = crate::routes::library::sources_state::tests::status(None);
    status.members[0].resource_id = resource_id.clone();
    status.members[0].updates = updates;
    status.source.members[0].resource_id = resource_id.clone();
    let sources = view.read_with(cx, |view, cx| view.library.read(cx).sources().clone());
    sources.update(cx, |sources, cx| sources.receive(Ok(vec![status]), cx));
    cx.run_until_parked();
}

/// A skill whose updates are paused because the person went back says so in a banner with
/// Resume updates; its facts are its source and its versions, and there is no "Used by" row.
#[gpui::test]
fn a_paused_skill_shows_why_in_its_details(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, resource_id, view, cx) = open_with_two_versions(cx)?;
        follow_a_source(
            &view,
            &resource_id,
            engine::upstream::FollowState::Paused(engine::upstream::PauseReason::WentBack),
            cx,
        );
        let banner =
            cx.update(|window, _| desktop_ui::rendered_node(window, "resource-follow-banner"));
        assert_eq!(banner.role(), Some(gpui::Role::Status));
        assert_eq!(
            banner.label(),
            Some(
                "Updates paused. You went back to an earlier version, so updates from \
                 acme/skills won't replace it."
            )
        );
        assert_eq!(
            rendered_label("resource-follow-banner-resume", cx),
            "Resume updates"
        );
        assert!(!rendered("resource-follow-banner-use-update", cx));
        assert_eq!(
            rendered_label("resource-versions-fact", cx),
            "2 versions · changed just now"
        );
        cx.update(|window, _| {
            assert!(
                !gpui_base::test_support::snapshots(window)
                    .into_iter()
                    .filter_map(|node| node.label().map(str::to_owned))
                    .any(|label| label.starts_with("Used by")),
                "the details have no Used by row"
            );
        });
        // The Versions fact is words, not a control; its Version history button opens the
        // history.
        cx.update(|window, _| {
            let fact = desktop_ui::rendered_node(window, "resource-versions-fact");
            assert_eq!(fact.role(), Some(gpui::Role::Label));
            let button = desktop_ui::rendered_node(window, "resource-version-history");
            assert_eq!(button.role(), Some(gpui::Role::Button));
            assert_eq!(button.label(), Some("Version history"));
        });
        click_control("resource-version-history", cx);
        assert!(rendered("version-history", cx));
        Ok(())
    })());
}

/// An update the person's edit kept out offers Use update; one kept out by a pause offers
/// Resume updates as well.
#[gpui::test]
fn a_waiting_update_offers_use_update(cx: &mut gpui::TestAppContext) {
    use engine::upstream::{FollowState, PauseReason, WaitingBecause};
    check((|| {
        let (_library, resource_id, view, cx) = open_with_two_versions(cx)?;
        follow_a_source(
            &view,
            &resource_id,
            FollowState::UpdateWaiting(WaitingBecause::Edited),
            cx,
        );
        assert_eq!(
            rendered_label("resource-follow-banner", cx),
            "Update available. acme/skills has an update. You've changed this skill, so it \
             wasn't applied."
        );
        assert_eq!(
            rendered_label("resource-follow-banner-use-update", cx),
            "Use update"
        );
        assert!(!rendered("resource-follow-banner-resume", cx));

        follow_a_source(
            &view,
            &resource_id,
            FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::Chosen)),
            cx,
        );
        assert_eq!(
            rendered_label("resource-follow-banner", cx),
            "Update available. Updates are paused for this skill."
        );
        assert!(rendered("resource-follow-banner-use-update", cx));
        assert!(rendered("resource-follow-banner-resume", cx));

        follow_a_source(&view, &resource_id, FollowState::Following, cx);
        assert!(!rendered("resource-follow-banner", cx));
        Ok(())
    })());
}

/// An update the banner offers (Use update) is said once: the Source line names the source
/// without repeating "Update available" or its Update button. A member following as usual
/// keeps the Source line's Update.
#[gpui::test]
fn an_update_the_banner_offers_is_not_repeated_on_the_source_line(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::sources_state::tests::{check as checked, pin};
    use engine::upstream::{FollowState, WaitingBecause};
    check((|| {
        let (_library, resource_id, view, cx) = open_with_two_versions(cx)?;
        let offered = |updates: FollowState| {
            let mut status = crate::routes::library::sources_state::tests::status(Some(checked(
                Some(pin('b')),
                None,
            )));
            status.members[0].resource_id = resource_id.clone();
            status.members[0].updates = updates;
            status.source.members[0].resource_id = resource_id.clone();
            if let Some(check) = status.last_check.as_mut() {
                check.changed_members = vec![resource_id.clone()];
            }
            status
        };
        let sources = view.read_with(cx, |view, cx| view.library.read(cx).sources().clone());
        sources.update(cx, |sources, cx| {
            sources.receive(
                Ok(vec![offered(FollowState::UpdateWaiting(
                    WaitingBecause::Edited,
                ))]),
                cx,
            );
        });
        cx.run_until_parked();
        assert!(rendered("resource-follow-banner-use-update", cx));
        assert_eq!(rendered_label("resource-source-line", cx), "acme/skills");
        assert!(!rendered("resource-source-line-action", cx));

        sources.update(cx, |sources, cx| {
            sources.receive(Ok(vec![offered(FollowState::Following)]), cx);
        });
        cx.run_until_parked();
        assert!(!rendered("resource-follow-banner", cx));
        assert_eq!(
            rendered_label("resource-source-line", cx),
            "acme/skills · Update available"
        );
        assert!(rendered("resource-source-line-action", cx));
        Ok(())
    })());
}

/// Use this version with unsaved edits asks first; confirming discards them and their draft.
#[gpui::test]
fn use_this_version_with_unsaved_edits_asks_and_discards_them(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let original = library.revision_digests(&resource_id)?;
        type_into_inspector(&view, "Local ", cx);
        cx.simulate_keystrokes("cmd-s");
        settle_library(cx);
        type_into_inspector(&view, "Unsaved ", cx);
        write_draft(cx);
        assert!(stored_draft(&view, &resource_id, cx)?.is_some());

        open_version_history(&view, cx);
        click_control("use-this-version", cx);
        assert!(
            cx.has_pending_prompt(),
            "unsaved edits are not dropped silently"
        );
        cx.simulate_prompt_answer("Discard and use");
        settle_library(cx);
        let digests = library.revision_digests(&resource_id)?;
        assert_eq!(digests.len(), 3);
        assert_eq!(digests[0], original[0]);
        assert_eq!(stored_draft(&view, &resource_id, cx)?, None);
        Ok(())
    })());
}

/// Creating a Resource from the editor sheet commits it to the Library, lists it, closes the
/// sheet, and raises one completion notice.
#[gpui::test]
fn creating_from_the_sheet_lists_the_resource_and_raises_a_notice(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        cx.update(|window, cx| {
            cx.bind_keys(crate::keymap::app_key_bindings());
            let focus = view.focus_handle(cx);
            focus.focus(window, cx);
        });
        cx.simulate_keystrokes("cmd-n");
        settle_library(cx);
        let editor = view.read_with(cx, |view, cx| {
            view.resource_editor
                .as_ref()
                .unwrap_or_else(|| panic!("Cmd-N builds the Resource editor"))
                .read(cx)
                .state()
                .clone()
        });
        assert_eq!(
            editor.read_with(cx, |state, _| state.intent().cloned()),
            Some(ResourceAuthoringIntent::Create),
            "New resource opens the create sheet"
        );
        // The sheet opens with its name field focused.
        cx.simulate_input("Created skill");
        settle_library(cx);
        // A new Skill loads on its own, so it needs a description.
        editor.update_in(cx, |state, window, cx| {
            let draft = crate::routes::resource_editor::state::EditorDraft {
                description: "Shows a created skill.".into(),
                ..state.current_draft(cx)
            };
            state.set_values(&draft, window, cx);
            state.input_changed(cx);
        });
        settle_library(cx);
        cx.simulate_keystrokes("cmd-enter");
        settle_library(cx);

        assert_eq!(listed_names(&view, cx), ["Created skill"]);
        assert_eq!(
            editor.read_with(cx, |state, _| state.intent().cloned()),
            None
        );
        let notices = cx.update(|window, cx| {
            gpui_component::Root::read(window, cx)
                .notification
                .read(cx)
                .notifications()
                .len()
        });
        assert_eq!(notices, 1, "the create raises one completion notice");
        Ok(())
    })());
}

/// A created Resource is shown where it lands: selected, its details open, and its row
/// scrolled into view even far down a long list.
#[gpui::test]
fn a_created_resource_is_selected_shown_and_in_view(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        for index in 0..80 {
            library.create_skill(&format!("Skill {index:02}"), "# Body\n")?;
        }
        let (view, cx) = open_library(cx, &library);
        cx.update(|window, cx| {
            cx.bind_keys(crate::keymap::app_key_bindings());
            let focus = view.focus_handle(cx);
            focus.focus(window, cx);
        });
        cx.simulate_keystrokes("cmd-n");
        settle_library(cx);
        let editor = view.read_with(cx, |view, cx| {
            view.resource_editor
                .as_ref()
                .unwrap_or_else(|| panic!("Cmd-N builds the Resource editor"))
                .read(cx)
                .state()
                .clone()
        });
        cx.simulate_input("Zebra skill");
        settle_library(cx);
        editor.update_in(cx, |state, window, cx| {
            let draft = crate::routes::resource_editor::state::EditorDraft {
                description: "Lands last by name.".into(),
                ..state.current_draft(cx)
            };
            state.set_values(&draft, window, cx);
            state.input_changed(cx);
        });
        settle_library(cx);
        cx.simulate_keystrokes("cmd-enter");
        settle_library(cx);

        let names = listed_names(&view, cx);
        assert_eq!(names.last().map(String::as_str), Some("Zebra skill"));
        let created = view.read_with(cx, |view, cx| {
            let route = view.resource_route.read(cx);
            let selection = route.selection().read(cx);
            assert!(
                selection.inspector_visible(),
                "the created Resource's details open"
            );
            selection.selected_id().cloned()
        });
        let created = created.unwrap_or_else(|| panic!("the created Resource is selected"));
        let selected_name = view.read_with(cx, |view, cx| {
            view.library_route
                .read(cx)
                .model()
                .library_resource_page
                .as_ref()
                .and_then(|page| page.entries.iter().find(|entry| entry.id == created))
                .map(|entry| entry.name.clone())
        });
        assert_eq!(selected_name.as_deref(), Some("Zebra skill"));
        let scrolled = view.read_with(cx, |view, cx| {
            view.library_route
                .read(cx)
                .model()
                .resource_list_scroll
                .0
                .borrow()
                .base_handle
                .offset()
                .y
        });
        assert!(
            scrolled < gpui::px(0.0),
            "the list scrolls the created row into view (offset {scrolled:?})"
        );
        Ok(())
    })());
}

/// Save and Cancel Editing have nothing to act on without an editor, so the menu shows them
/// disabled; opening the New resource sheet makes them available.
#[gpui::test]
fn save_is_unavailable_without_an_editor(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Plain skill", "# Body\n")?;
        let (view, cx) = open_library(cx, &library);
        cx.update(|window, cx| {
            cx.bind_keys(crate::keymap::app_key_bindings());
            let focus = view.focus_handle(cx);
            focus.focus(window, cx);
        });
        settle_library(cx);
        let available = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                (
                    window.is_action_available(&crate::actions::SaveResource, cx),
                    window.is_action_available(&crate::actions::CancelEditor, cx),
                )
            })
        };
        assert_eq!(available(cx), (false, false), "no editor is open");
        cx.simulate_keystrokes("cmd-n");
        settle_library(cx);
        assert_eq!(
            available(cx),
            (true, true),
            "the New resource sheet is open"
        );
        Ok(())
    })());
}

/// Opens global search as Cmd-K does and waits for the empty query's suggestions.
fn open_global_search(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| view.open_global_search(window, cx));
    settle_library(cx);
}

/// Types into the focused search palette and waits out the query debounce and the pages.
fn type_search_query(text: &str, cx: &mut VisualTestContext) {
    cx.simulate_input(text);
    cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
    settle_library(cx);
}

fn search_state(
    view: &Entity<KitlingDesktop>,
    cx: &VisualTestContext,
) -> (bool, String, Vec<String>) {
    view.read_with(cx, |view, cx| {
        let route = view.global_search_route.read(cx);
        let names = route
            .results()
            .iter()
            .map(|entry| entry.name.to_string())
            .collect();
        (route.is_active(), route.query(cx), names)
    })
}

#[gpui::test]
fn typing_in_global_search_pages_the_library_and_enter_opens_the_highlighted_result(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Alpha review", "# Alpha")?;
        let beta = library.create_skill("Beta review", "# Beta")?;
        library.create_skill("Deploy", "# Deploy")?;
        let (view, cx) = open_library(cx, &library);
        open_global_search(&view, cx);
        let (active, query, suggestions) = search_state(&view, cx);
        assert!(active);
        assert_eq!(query, "");
        assert_eq!(suggestions.len(), 3, "the empty query suggests the Library");

        // The query reaches the Library's paged search; the palette does not filter locally.
        type_search_query("review", cx);
        let (_, query, results) = search_state(&view, cx);
        assert_eq!(query, "review");
        assert_eq!(results, ["Alpha review", "Beta review"]);

        // The palette highlights the first row; Down moves it by position.
        cx.simulate_keystrokes("down enter");
        settle_library(cx);
        let (active, _, _) = search_state(&view, cx);
        assert!(!active, "confirming a result closes search");
        assert!(!cx.update(gpui_component::WindowExt::has_active_dialog));
        view.read_with(cx, |view, cx| {
            assert_eq!(view.route(cx), Route::Resources);
            assert_eq!(view.resource_route.read(cx).selected_id(cx), Some(&beta));
        });
        Ok(())
    })());
}

#[gpui::test]
fn escape_clears_the_global_search_query_then_closes_search(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        open_global_search(&view, cx);
        type_search_query("missing", cx);
        let (_, _, results) = search_state(&view, cx);
        assert!(results.is_empty());

        // The first Escape clears the query, and the suggestions are searched again.
        cx.simulate_keystrokes("escape");
        cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
        settle_library(cx);
        let (active, query, suggestions) = search_state(&view, cx);
        assert!(active, "Escape on a query keeps search open");
        assert_eq!(query, "");
        assert_eq!(suggestions, ["Review"]);

        // Escape on the empty query closes the dialog and the route with it.
        cx.simulate_keystrokes("escape");
        settle_library(cx);
        let (active, _, _) = search_state(&view, cx);
        assert!(!active);
        assert!(!cx.update(gpui_component::WindowExt::has_active_dialog));
        Ok(())
    })());
}

/// A search in flight when the Library re-opens is asked again over the new subscription, and
/// only its answers show.
#[gpui::test]
fn a_search_in_flight_at_a_reopen_still_answers(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Alpha one", "# One")?;
        library.create_skill("Beta", "# Beta")?;
        library.create_prompt("Alpha prompt", "Prompt")?;
        let (view, cx) = open_library(cx, &library);
        open_global_search(&view, cx);
        cx.simulate_input("Alpha");
        cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
        view.update_in(cx, |view, window, cx| {
            view.library
                .update(cx, |library, cx| library.open_library(window, cx));
        });
        settle_library(cx);
        let (active, _, results) = search_state(&view, cx);
        assert!(active);
        assert_eq!(results, ["Alpha one", "Alpha prompt"]);
        assert!(!view.read_with(cx, |view, cx| {
            view.global_search_route.read(cx).searching(cx)
        }));
        Ok(())
    })());
}

/// The registration failure the Library error page shows for, in the presenter's copy.
fn library_error(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .session()
            .open()
            .error_page()
            .map(|cause| match cause {
                desktop_app::library_session::LibraryErrorCause::NoLibrary => {
                    panic!("these windows choose a Library")
                }
                desktop_app::library_session::LibraryErrorCause::Registration(error) => {
                    crate::presenters::supervisor_error_message(error)
                }
            })
    })
}

/// A Library another runtime owns cannot be registered, so the window says it waits for it,
/// with nothing to press. Once the owner lets go, the next try after the backoff opens it and
/// lists its Resources.
#[gpui::test]
fn a_library_owned_elsewhere_is_waited_for_and_opens_once_released(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let location = storage::library_location::resolve_library_location(library.path())?;
        let owner = runtime::owner::RuntimeOwner::acquire(&location)
            .map_err(|error| format!("owner lock: {error}"))?;
        let (view, cx) = open_library(cx, &library);
        assert_eq!(
            library_error(&view, cx).as_deref(),
            Some(
                "This Library is open in another copy of Kitling. Close it there, then try again."
            )
        );
        cx.update(|window, _| {
            assert_eq!(
                desktop_ui::rendered_node(window, "library-unavailable-heading").label(),
                Some("Your Library is open somewhere else")
            );
            assert!(
                gpui_base::test_support::find(window, &[], &"retry-library-open".into()).is_none(),
                "waiting offers nothing to press"
            );
        });
        assert!(listed_names(&view, cx).is_empty());

        drop(owner);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        settle_library(cx);
        assert_eq!(library_error(&view, cx), None);
        assert_eq!(listed_names(&view, cx), ["Review"]);
        Ok(())
    })());
}

/// A database that is not a Library fails registration, which shows the Library error page.
#[gpui::test]
fn an_invalid_library_database_shows_the_error_page(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        std::fs::write(
            storage::library_store::LibraryStore::database_path(library.path()),
            b"not a database",
        )?;
        let (view, cx) = open_library(cx, &library);
        assert_eq!(
            library_error(&view, cx).as_deref(),
            Some("Kitling couldn’t open this Library.")
        );
        cx.update(|window, _| {
            let retry = desktop_ui::rendered_node(window, "retry-library-open");
            assert_eq!(retry.role(), Some(gpui::Role::Button));
        });
        Ok(())
    })());
}

/// Refresh after a failed registration opens the Library again rather than refreshing a
/// subscription that does not exist.
#[gpui::test]
fn refresh_after_a_failed_registration_opens_the_library(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let location = storage::library_location::resolve_library_location(library.path())?;
        let owner = runtime::owner::RuntimeOwner::acquire(&location)
            .map_err(|error| format!("owner lock: {error}"))?;
        let (view, cx) = open_library(cx, &library);
        assert!(library_error(&view, cx).is_some());

        drop(owner);
        view.update_in(cx, |view, window, cx| {
            view.library
                .update(cx, |library, cx| library.reload(window, cx));
        });
        settle_library(cx);
        assert_eq!(library_error(&view, cx), None);
        assert_eq!(listed_names(&view, cx), ["Review"]);
        Ok(())
    })());
}

/// A registration refused for a reason the error page does not show (the registration was
/// lost) left the window looking attached: Refresh queued a refresh over no subscription, and
/// the Library never opened again.
#[gpui::test]
fn refresh_after_a_lost_registration_opens_the_library(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let (view, cx) = crate::test_harness::open_library_with(cx, &library, |supervisor| {
            supervisor.refuse_next_registration_for_test(
                runtime::errors::SupervisorError::RegistrationLost,
            );
        });
        assert!(listed_names(&view, cx).is_empty());

        view.update_in(cx, |view, window, cx| {
            view.library
                .update(cx, |library, cx| library.reload(window, cx));
        });
        settle_library(cx);
        assert_eq!(listed_names(&view, cx), ["Review"]);
        Ok(())
    })());
}

/// A switch whose registration fails showed the old Library's sources: they were replaced only
/// when a registration succeeded.
#[gpui::test]
fn a_failed_switch_shows_none_of_the_old_librarys_sources(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        let sources = view.read_with(cx, |view, cx| view.library.read(cx).sources().clone());
        sources.update(cx, |sources, cx| {
            sources.receive(
                Ok(vec![crate::routes::library::sources_state::tests::status(
                    None,
                )]),
                cx,
            );
        });
        assert_eq!(
            sources.read_with(cx, |sources, _| sources.statuses().len()),
            1
        );

        let other = tempfile::tempdir()?;
        cx.update(|_, cx| {
            cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
                .handle()
                .refuse_next_registration_for_test(
                    runtime::errors::SupervisorError::RegistrationLost,
                );
        });
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.switch_library(other.path().to_path_buf(), window, cx);
                library.open_library(window, cx);
            });
        });
        settle_library(cx);
        assert!(
            sources.read_with(cx, |sources, _| sources.statuses().is_empty()),
            "the old Library's sources are still shown"
        );
        Ok(())
    })());
}

/// An unusable Library (its lane failed twice) shows the quit-and-reopen notice. Refresh could
/// only fail the same way, so it does not run.
#[gpui::test]
fn an_unusable_library_shows_its_notice_and_does_not_refresh(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.deliver_status_for_test(
                    runtime::outcomes::LibraryStatusUpdate::Error(
                        engine::errors::RequestError::Unusable,
                    ),
                    window,
                    cx,
                );
            });
        });
        let label = view.read_with(cx, |view, cx| view.library.read(cx).sync_status_label(cx));
        assert!(label.contains("Quit and reopen Kitling"), "{label}");
        // The notice takes the items' place, with nothing to try again.
        settle_library(cx);
        cx.update(|window, _| {
            let notice = desktop_ui::rendered_node(window, "resources-unusable");
            assert_eq!(notice.role(), Some(gpui::Role::Alert));
            assert_eq!(
                notice.label(),
                Some("Kitling stopped using this Library. Quit and reopen Kitling.")
            );
            assert!(
                !gpui_base::test_support::snapshots(window)
                    .iter()
                    .any(|node| {
                        node.path().last() == Some(&gpui::ElementId::from("resources-retry"))
                            || node
                                .label()
                                .is_some_and(|label| label.starts_with("Review, Skill"))
                    }),
                "no retry, and no items that can no longer be opened"
            );
        });

        view.update_in(cx, |view, window, cx| {
            view.library
                .update(cx, |library, cx| library.reload(window, cx));
        });
        let status = view.read_with(cx, |view, cx| {
            view.library.read(cx).session().status().clone()
        });
        assert!(
            !matches!(
                status,
                desktop_app::library_session::LibraryWatchStatus::Pending
            ),
            "an unusable Library refreshed again: {status:?}"
        );
        Ok(())
    })());
}

/// A page read that failed because the Library became unusable showed the retryable items
/// banner, and an open still waiting for its first page stayed "Opening your Library".
#[gpui::test]
fn an_unusable_page_read_shows_the_unusable_notice(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        let (library_id, key) = view.read_with(cx, |view, cx| {
            let library = view.library.read(cx);
            let library_id = library
                .session()
                .subscription()
                .map(|subscription| subscription.library_id().clone());
            let key = desktop_app::library_queries::LibraryQueryStore::resource_key(
                &library.current_resource_page_request(cx),
            );
            (library_id, key)
        });
        let library_id = library_id.ok_or("no subscription")?;
        cx.update(|_, cx| {
            cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
                .handle()
                .fail_query_for_test(
                    &library_id,
                    &key,
                    runtime::errors::SupervisorError::Request(
                        engine::errors::RequestError::Unusable,
                    ),
                );
        });
        settle_library(cx);
        let label = view.read_with(cx, |view, cx| view.library.read(cx).sync_status_label(cx));
        assert!(label.contains("Quit and reopen Kitling"), "{label}");
        Ok(())
    })());
}

/// Makes the Library's Resource detail reads answer `answer`, `times` times (every time when
/// `None`), as a verify scenario does.
fn fault_details(
    answer: desktop_app::verify_faults::FaultAnswer,
    times: Option<u32>,
    cx: &mut VisualTestContext,
) {
    let fault = desktop_app::verify_faults::ReadFault::new(
        engine::commands::OperationKind::ReadResource,
        answer,
    );
    let fault = match times {
        Some(times) => fault.times(times),
        None => fault,
    };
    cx.update(|_, cx| desktop_app::verify_faults::VerifyFaults::install(cx, &[fault]));
}

/// Whether a painted node has `id`, or a label that contains `text`.
fn painted(id: &'static str, cx: &mut VisualTestContext) -> bool {
    let id = gpui::ElementId::from(id);
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .iter()
            .any(|node| node.path().last() == Some(&id))
    })
}

fn painted_label_containing(text: &str, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .iter()
            .any(|node| node.label().is_some_and(|label| label.contains(text)))
    })
}

/// A detail whose first read fails says so in the pane, in words a person can act on (never
/// the raw error), with a retry that reads it again.
#[gpui::test]
fn a_detail_that_fails_to_open_offers_a_retry(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let review = library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        fault_details(desktop_app::verify_faults::FaultAnswer::Fail, None, cx);
        select(&view, &review, cx);
        cx.update(|window, _| {
            let error = desktop_ui::rendered_node(window, "resource-detail-load-error");
            assert_eq!(error.role(), Some(gpui::Role::Alert));
            assert_eq!(
                error.label(),
                Some("Couldn’t open this resource. Nothing in your Library changed.")
            );
            let retry = desktop_ui::rendered_node(window, "resource-detail-retry");
            assert_eq!(retry.role(), Some(gpui::Role::Button));
            assert_eq!(retry.label(), Some("Try again"));
        });
        assert!(
            !painted_label_containing("verify fault", cx),
            "the raw error is not shown"
        );

        fault_details(desktop_app::verify_faults::FaultAnswer::Fail, Some(0), cx);
        let center = cx.update(|window, _| {
            desktop_ui::rendered_node(window, "resource-detail-retry")
                .bounds()
                .center()
        });
        cx.simulate_click(center, gpui::Modifiers::none());
        settle_library(cx);
        assert!(
            !painted("resource-detail-load-error", cx),
            "Try again clears it"
        );
        assert!(painted("resource-name", cx), "and the detail opens");
        Ok(())
    })());
}

/// A busy Library is retried quietly until the detail opens; no error shows while it does.
#[gpui::test]
fn a_busy_detail_is_retried_quietly_until_it_opens(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let review = library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        fault_details(desktop_app::verify_faults::FaultAnswer::Busy, Some(2), cx);
        select(&view, &review, cx);
        for step in 0..20 {
            assert!(
                !painted("resource-detail-load-error", cx),
                "an error drawn at step {step}"
            );
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(100));
            settle_library(cx);
        }
        assert!(painted("resource-name", cx), "the detail opens");
        Ok(())
    })());
}

/// Longer than any delay before the pane says a detail is loading.
const PAST_LOADING_DELAY: std::time::Duration = std::time::Duration::from_secs(1);

/// The label of the shown Resource's name heading, if one is drawn.
fn shown_name(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        gpui_base::test_support::find(window, &[], &"resource-name".into())
            .and_then(|node| node.label().map(str::to_owned))
    })
}

/// Switching to another Resource keeps the one being left on screen while the next one is
/// read, so the pane does not flash an empty state between them; once the next one answers,
/// it takes its place.
#[gpui::test]
fn switching_resources_keeps_the_outgoing_detail_until_the_next_answers(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let library = TempLibrary::new()?;
        let review = library.create_skill("Review", "# Review")?;
        let deploy = library.create_skill("Deploy", "# Deploy")?;
        let ship = library.create_skill("Ship", "# Ship")?;
        let (view, cx) = open_library(cx, &library);
        cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(1000.)));
        select(&view, &review, cx);
        assert_eq!(shown_name(cx).as_deref(), Some("Review"));

        fault_details(desktop_app::verify_faults::FaultAnswer::Hold, Some(1), cx);
        select(&view, &deploy, cx);
        assert!(
            !painted("resource-inspector-empty", cx),
            "no empty pane while the next detail is read"
        );
        assert_eq!(
            shown_name(cx).as_deref(),
            Some("Review"),
            "the outgoing detail stays"
        );

        // A third Resource, since the held read of Deploy never answers.
        select(&view, &ship, cx);
        assert_eq!(
            shown_name(cx).as_deref(),
            Some("Ship"),
            "a detail that answers replaces it"
        );
        Ok(())
    })());
}

/// The stand-in keeps its Versions fact, so the body under the facts does not jump while the
/// next detail is read; the next Resource never shows the outgoing one's count.
#[gpui::test]
fn the_outgoing_detail_keeps_its_versions_fact(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, _review, view, cx) = open_with_two_versions(cx)?;
        let deploy = library.create_skill("Deploy", "# Deploy")?;
        let ship = library.create_skill("Ship", "# Ship")?;
        let versions = |view: &Entity<KitlingDesktop>, cx: &VisualTestContext| {
            view.read_with(cx, |view, cx| view.resource_route.read(cx).versions_fact())
        };
        let before = versions(&view, cx).ok_or("the Versions fact is read")?;
        fault_details(desktop_app::verify_faults::FaultAnswer::Hold, Some(1), cx);
        select(&view, &deploy, cx);
        assert_eq!(
            versions(&view, cx),
            Some(before.clone()),
            "the stand-in keeps it"
        );
        select(&view, &ship, cx);
        assert_eq!(shown_name(cx).as_deref(), Some("Ship"));
        assert_ne!(versions(&view, cx), Some(before), "Ship has its own count");
        Ok(())
    })());
}

/// A detail keeps its Versions row while its version list is still being read, so the body
/// does not move down when the count arrives.
#[gpui::test]
fn the_versions_row_is_kept_while_the_count_is_read(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let review = library.create_skill("Review", "# Review")?;
        let deploy = library.create_skill("Deploy", "# Deploy")?;
        let (view, cx) = open_library(cx, &library);
        cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(1000.)));
        select(&view, &review, cx);
        let facts = |cx: &mut VisualTestContext| cx.debug_bounds("resource-facts");
        let read = facts(cx).ok_or("the facts are shown")?;
        assert!(rendered("resource-versions-fact-value", cx));

        let fault = desktop_app::verify_faults::ReadFault::new(
            engine::commands::OperationKind::ReadResourceRevisions,
            desktop_app::verify_faults::FaultAnswer::Hold,
        )
        .times(1);
        cx.update(|_, cx| desktop_app::verify_faults::VerifyFaults::install(cx, &[fault]));
        select(&view, &deploy, cx);
        assert_eq!(shown_name(cx).as_deref(), Some("Deploy"));
        assert!(
            rendered("resource-versions-fact-value", cx),
            "the Versions row waits for its count"
        );
        assert_eq!(
            facts(cx).ok_or("the facts are shown")?.size,
            read.size,
            "the facts keep their height"
        );
        Ok(())
    })());
}

/// The outgoing detail is only a stand-in: clicking its Edit does not start editing, since the
/// selection has already moved on.
#[gpui::test]
fn the_outgoing_detail_cannot_be_edited(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let review = library.create_skill("Review", "# Review")?;
        let deploy = library.create_skill("Deploy", "# Deploy")?;
        let (view, cx) = open_library(cx, &library);
        cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(1000.)));
        select(&view, &review, cx);
        fault_details(desktop_app::verify_faults::FaultAnswer::Hold, Some(1), cx);
        select(&view, &deploy, cx);
        let edit = cx.update(|window, _| {
            desktop_ui::rendered_node(window, "resource-edit-toggle")
                .bounds()
                .center()
        });
        cx.simulate_click(edit, gpui::Modifiers::none());
        settle_library(cx);
        assert!(!editing(&view, cx), "a stand-in detail cannot be edited");
        Ok(())
    })());
}

/// A detail that is slow to read says "Loading" only after a short delay, so a fast read never
/// flashes it; when it does show, the close button sits where the details' close button does.
#[gpui::test]
fn a_slow_detail_says_loading_after_a_delay_with_the_close_button_in_place(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let library = TempLibrary::new()?;
        let review = library.create_skill("Review", "# Review")?;
        let deploy = library.create_skill("Deploy", "# Deploy")?;
        let (view, cx) = open_library(cx, &library);
        cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(1000.)));
        select(&view, &review, cx);
        let close = cx.update(|window, _| {
            desktop_ui::rendered_node(window, "close-resource-details").bounds()
        });

        fault_details(desktop_app::verify_faults::FaultAnswer::Hold, Some(1), cx);
        select(&view, &deploy, cx);
        assert!(
            !painted("resource-detail-loading", cx),
            "no loading message before the delay"
        );
        cx.executor().advance_clock(PAST_LOADING_DELAY);
        settle_library(cx);
        assert!(
            painted("resource-detail-loading", cx),
            "a slow read says it is loading"
        );
        let loading_close = cx.update(|window, _| {
            desktop_ui::rendered_node(window, "close-resource-details-loading").bounds()
        });
        assert_eq!(
            loading_close, close,
            "the loading pane's close button sits where the details' one does"
        );
        Ok(())
    })());
}

/// The first detail opened also waits out the delay before saying it is loading.
#[gpui::test]
fn a_first_detail_says_loading_only_after_a_delay(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let review = library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        fault_details(desktop_app::verify_faults::FaultAnswer::Hold, Some(1), cx);
        select(&view, &review, cx);
        assert!(!painted("resource-detail-loading", cx));
        cx.executor().advance_clock(PAST_LOADING_DELAY);
        settle_library(cx);
        assert!(painted("resource-detail-loading", cx));
        Ok(())
    })());
}

/// A harness's instructions whose read fails say so as the other pages do: what failed, in a
/// title that does not repeat the action, and a "Try again" button.
#[gpui::test]
fn instructions_that_fail_to_load_say_so_with_a_retry(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let instructions = library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        fault_details(desktop_app::verify_faults::FaultAnswer::Fail, None, cx);
        view.update_in(cx, |view, window, cx| {
            view.show_settings(&crate::actions::ShowSettings, window, cx);
            view.set_settings_page(
                crate::shell::navigation::SettingsPage::Harnesses,
                window,
                cx,
            );
            view.resource_editor(window, cx).update(cx, |editor, cx| {
                editor.open_harness_instruction(
                    domain::harness::HarnessId::Codex,
                    instructions.clone(),
                    window,
                    cx,
                );
            });
        });
        settle_library(cx);
        cx.update(|window, _| {
            let error = desktop_ui::rendered_node(window, "harness-instructions-error");
            assert_eq!(error.role(), Some(gpui::Role::Alert));
            assert_eq!(
                error.label(),
                Some("Couldn’t load these instructions. Nothing in your Library changed.")
            );
            let retry = desktop_ui::rendered_node(window, "retry-harness-instructions");
            assert_eq!(retry.label(), Some("Try again"));
        });
        Ok(())
    })());
}

#[path = "stale_completion_tests.rs"]
mod stale_completion_tests;

#[path = "leave_gate_tests.rs"]
mod leave_gate_tests;

#[path = "inline_edit_tests.rs"]
mod inline_edit_tests;

/// Discard on closing is refused when the drafts cannot be cleared (here the window is
/// re-opening its Library), and the window stays open. The edit carries on, so autosave writes
/// the latest text as the recovery draft again.
#[gpui::test]
fn a_refused_discard_leaves_inspector_autosave_on(cx: &mut gpui::TestAppContext) {
    use std::{cell::Cell, rc::Rc};
    check((|| {
        let DraftedEdit {
            resource_id,
            view,
            cx,
            ..
        } = open_with_drafted_edit(cx)?;
        type_into_inspector(&view, "More ", cx);
        let latest = inspector_content(&view, cx);
        assert_ne!(latest, "Draft # Review");
        let allowed = Rc::new(Cell::new(None));
        cx.update(|window, cx| {
            let guard = view.update(cx, |view, cx| view.confirm_editor_transition(window, cx));
            let allowed = Rc::clone(&allowed);
            cx.spawn(async move |_| allowed.set(Some(guard.await)))
                .detach();
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "closing asks about the edit");
        view.update_in(cx, |view, window, cx| {
            view.library
                .update(cx, |library, cx| library.open_library(window, cx));
        });
        cx.simulate_prompt_answer("Discard");
        settle_library(cx);
        assert_eq!(allowed.get(), Some(false), "the discard was not refused");
        assert_eq!(inspector_content(&view, cx), latest);
        // The re-open dropped the loaded detail; read it again, as the open inspector does.
        view.update_in(cx, |view, window, cx| {
            view.resource_route
                .update(cx, |route, cx| route.request_detail(window, cx));
        });
        settle_library(cx);

        write_draft(cx);
        let draft = stored_draft(&view, &resource_id, cx)?.ok_or("the edit stores no draft")?;
        assert_eq!(draft.content(), latest, "autosave stayed off");
        Ok(())
    })());
}

/// Automatic catch-up while energy is constrained invalidates the shown detail without reading
/// it again. When that lands while the inspector's own read runs, the read is retired and never
/// answers, so the inspector must ask again rather than wait.
#[gpui::test]
fn a_detail_read_retired_while_it_runs_is_asked_again(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_selected_skill(cx)?;
        let library_id = view
            .read_with(cx, |view, cx| {
                view.library
                    .read(cx)
                    .session()
                    .subscription()
                    .map(|subscription| subscription.library_id().clone())
            })
            .ok_or("no subscription")?;
        let invalidate = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
                    .handle()
                    .invalidate_resource_queries_for_test(&library_id, false);
            });
        };
        cx.update(|_, cx| {
            cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
                .handle()
                .set_energy_constrained(true);
        });
        settle_library(cx);
        let loading = |view: &Entity<KitlingDesktop>, cx: &VisualTestContext| {
            view.read_with(cx, |view, cx| {
                view.resource_route.read(cx).inspector().loading()
            })
        };
        for steps in 0..200 {
            invalidate(cx);
            settle_library(cx);
            view.update_in(cx, |view, window, cx| {
                view.resource_route
                    .update(cx, |route, cx| route.request_detail(window, cx));
            });
            if !loading(&view, cx) {
                return Err(format!("the stale detail was not read again at step {steps}").into());
            }
            for _ in 0..steps {
                cx.executor().tick();
            }
            // Once the read finishes within `steps` ticks, every longer wait meets the same
            // finished read: the sweep has covered every point the change can land on.
            let finished = !loading(&view, cx);
            invalidate(cx);
            settle_library(cx);
            if loading(&view, cx) {
                return Err(
                    format!("the inspector still waits after a change at step {steps}").into(),
                );
            }
            if finished {
                return if steps > 0 {
                    Ok(())
                } else {
                    Err("the read was never in flight".into())
                };
            }
        }
        Ok(())
    })());
}

/// The Library's first refresh fails before the window has attached to it: the window still
/// learns the status failed, so Settings → Harnesses offers Try again rather than loading
/// forever.
#[gpui::test]
fn a_status_that_failed_before_the_window_attached_is_still_shown(cx: &mut gpui::TestAppContext) {
    use desktop_app::library_session::{LibraryWatchStatus, LibraryWatchStatusError};
    use desktop_app::verify_faults::{FaultAnswer, ReadFault, VerifyFaults};
    check((|| {
        let library = TempLibrary::new()?;
        cx.update(|cx| {
            VerifyFaults::install(
                cx,
                &[ReadFault::new(OperationKind::Refresh, FaultAnswer::Fail)],
            );
        });
        let (view, cx) = open_library(cx, &library);
        let status = view.read_with(cx, |view, cx| {
            view.library.read(cx).session().status().clone()
        });
        assert_eq!(
            status,
            LibraryWatchStatus::Error(LibraryWatchStatusError::RefreshFailed)
        );
        Ok(())
    })());
}

/// A Skill's name and description have one home, their fields: the source editor shows only the
/// body, and a description edit rewrites the frontmatter of the Library file and of the
/// `SKILL.md` every harness receives, keeping the Skill's other keys.
#[gpui::test]
fn description_field_edit_reaches_frontmatter_and_harness_copy(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_described_skill(
            "Review",
            "Checks diffs",
            "---\nname: review\nlicense: MIT\ndescription: Checks diffs\n---\n\n# Review\n",
        )?;
        let (view, cx) = open_library(cx, &library);
        bind_app_keys(cx);
        select(&view, &resource_id, cx);
        assert_eq!(inspector_content(&view, cx), "# Review");
        type_into_description(&view, "Carefully ", cx);
        press_done(&view, cx);
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert_eq!(inspector_content(&view, cx), "# Review");
        let expected = "---\nname: review\nlicense: MIT\ndescription: Carefully Checks diffs\n---\n\n# Review\n";
        let canonical = library
            .path()
            .join("resources")
            .join(resource_id.as_str())
            .join("canonical/SKILL.md");
        assert_eq!(std::fs::read_to_string(canonical)?, expected);
        let resource = view
            .read_with(cx, |view, cx| {
                view.resource_route
                    .read(cx)
                    .selected_detail()
                    .map(|detail| detail.resource.clone())
            })
            .ok_or("the Skill is no longer selected")?;
        assert_eq!(harnesses::catalog::skill_document(&resource), expected);
        Ok(())
    })());
}
