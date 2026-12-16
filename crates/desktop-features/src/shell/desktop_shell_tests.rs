//! Presentation tests for the desktop shell and its pane views.

use super::*;
use crate::actions::{
    ClearLibraryFilters, NewPrompt, ShowAbout, ShowPrompts, ShowSettings, ShowSkills, ToggleFps,
};
use crate::routes::library::library_projection::KindFilter;
use crate::shell::navigation::SettingsPage;
use crate::shell::primary_sidebar::PrimarySidebarEvent;
use crate::test_harness::{
    ShellFrame, drawn, frame_harness, inspector, mount, notification_counter, redraw,
    select_resource, settle, shell_window,
};
use crate::verify::mount::seed_resource_page;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use desktop_app::setup::SetupSession;
use gpui::div;
use gpui::px;

fn begin_mutation(
    view: &Entity<KitlingDesktop>,
    cx: &mut gpui::VisualTestContext,
) -> MutationTicket {
    view.update(cx, |view, cx| {
        view.mutation_state.update(cx, MutationState::begin)
    })
}

fn finish_mutation(
    view: &Entity<KitlingDesktop>,
    ticket: MutationTicket,
    cx: &mut gpui::VisualTestContext,
) {
    view.update(cx, |view, cx| {
        view.mutation_state
            .update(cx, |state, cx| state.finish(ticket, cx));
    });
}

/// Counts the notifications `MutationState` sends observers such as the progress bar.
fn observe_mutation_notifications(
    view: &Entity<KitlingDesktop>,
    cx: &mut gpui::VisualTestContext,
) -> (Subscription, std::rc::Rc<std::cell::Cell<usize>>) {
    let notifications = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = std::rc::Rc::clone(&notifications);
    let mutation_state = view.read_with(cx, |view, _| view.mutation_state.clone());
    let subscription =
        cx.update(|_, cx| cx.observe(&mutation_state, move |_, _| counter.set(counter.get() + 1)));
    (subscription, notifications)
}

/// Whichever overlapping mutation finishes first, the state stays busy until the last, and
/// observers hear only the two changes of the flag.
#[gpui::test]
fn overlapping_mutations_keep_the_shell_busy_until_the_last_finishes(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = shell_window(cx);
    let (_subscription, notifications) = observe_mutation_notifications(&view, cx);
    let restore = begin_mutation(&view, cx);
    let delete = begin_mutation(&view, cx);
    assert_eq!(
        notifications.get(),
        1,
        "only the first begin changes the flag"
    );
    finish_mutation(&view, restore, cx);
    assert!(view.read_with(cx, KitlingDesktop::mutation_busy));
    assert_eq!(notifications.get(), 1, "the flag has not changed");
    finish_mutation(&view, delete, cx);
    assert!(!view.read_with(cx, KitlingDesktop::mutation_busy));
    assert_eq!(notifications.get(), 2);
}

/// A Library switch forgets outstanding mutations. One that answers afterwards belongs to the
/// Library that was left, and cannot end a mutation that began since.
#[gpui::test]
fn a_mutation_forgotten_by_a_library_switch_cannot_end_a_newer_one(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let forgotten = begin_mutation(&view, cx);
    view.update(cx, |view, cx| {
        view.mutation_state
            .update(cx, MutationState::forget_outstanding);
    });
    assert!(!view.read_with(cx, KitlingDesktop::mutation_busy));
    let newer = begin_mutation(&view, cx);
    let (_subscription, notifications) = observe_mutation_notifications(&view, cx);
    finish_mutation(&view, forgotten, cx);
    assert!(view.read_with(cx, KitlingDesktop::mutation_busy));
    assert_eq!(notifications.get(), 0, "a late finish changes nothing");
    finish_mutation(&view, newer, cx);
    assert!(!view.read_with(cx, KitlingDesktop::mutation_busy));
}

#[gpui::test]
fn editor_transition_resumes_when_saving_finishes_without_polling(cx: &mut gpui::TestAppContext) {
    use std::{cell::Cell, rc::Rc};
    let (view, cx) = shell_window(cx);
    let save = begin_mutation(&view, cx);
    let allowed = Rc::new(Cell::new(None));
    cx.update(|window, cx| {
        let guard = view.update(cx, |view, cx| view.confirm_editor_transition(window, cx));
        let allowed = Rc::clone(&allowed);
        cx.spawn(async move |_| allowed.set(Some(guard.await)))
            .detach();
    });
    cx.run_until_parked();
    assert_eq!(
        allowed.get(),
        None,
        "the transition waits while a save is in flight"
    );
    finish_mutation(&view, save, cx);
    // No clock advance: completion must be observed, not discovered by a timer.
    cx.run_until_parked();
    assert_eq!(allowed.get(), Some(true));
}

/// The Library route notifies on every query and page change; Settings shows only its status
/// read model, so it re-renders when that changes and not for the rest.
#[gpui::test]
fn settings_rerenders_only_when_the_library_status_it_shows_changes(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let (library_route, settings_view) = view.update_in(cx, |view, window, cx| {
        (view.library_route.clone(), view.settings_view(window, cx))
    });
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    let _counter = cx.update({
        let notified = notified.clone();
        move |_, cx| cx.observe(&settings_view, move |_, _| notified.set(notified.get() + 1))
    });
    settle(cx);
    notified.set(0);
    library_route.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(notified.get(), 0, "nothing Settings shows changed");
    cx.update(|_, cx| {
        crate::routes::library::library_route::LibraryRoute::mutate(&library_route, cx, |route| {
            route.accept_status(engine::read_models::LibraryStatusReadModel::empty(
                engine::ids::LibraryId::from_u128(1),
            ));
        });
    });
    cx.run_until_parked();
    assert_eq!(notified.get(), 1, "the status changed");
}

/// The Library session, Setup, mutation and Resources state notify for far more than Settings
/// shows; Settings re-renders only when what it shows from them changed.
#[gpui::test]
fn settings_ignores_notifications_that_change_nothing_it_shows(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let (settings_view, library, setup_route, mutation_state, resource_route) =
        view.update_in(cx, |view, window, cx| {
            let settings_view = view.settings_view(window, cx);
            let library = view.library.read(cx);
            (
                settings_view,
                view.library.clone(),
                library.setup_route().clone(),
                library.mutation_state().clone(),
                view.resource_route.clone(),
            )
        });
    let (notified, _subscription) = notification_counter(&settings_view, cx);
    settle(cx);
    notified.set(0);
    library.update(cx, |_, cx| cx.notify());
    setup_route.update(cx, |_, cx| cx.notify());
    mutation_state.update(cx, |_, cx| cx.notify());
    resource_route.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(notified.get(), 0, "nothing Settings shows changed");

    let ticket = mutation_state.update(cx, MutationState::begin);
    cx.run_until_parked();
    assert_eq!(
        notified.get(),
        1,
        "Clear history is disabled while a change saves"
    );
    mutation_state.update(cx, |state, cx| state.finish(ticket, cx));
    cx.run_until_parked();
    assert_eq!(notified.get(), 2);
}

/// The Instructions page shows the inline editor with the file's length and idle cost, and
/// leaving the page settles it.
#[gpui::test]
fn the_instructions_page_shows_the_inline_editor(cx: &mut gpui::TestAppContext) {
    use desktop_ui::rendered_node;
    let (view, cx) = shell_window(cx);
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Instructions, window, cx);
        view.instructions_view(window, cx);
        let draft = crate::routes::resource_editor::state::EditorDraft {
            name: "Codex instructions".into(),
            content: "Explain changes plainly.".into(),
            ..crate::routes::resource_editor::state::EditorDraft::empty(
                domain::resource::ResourceKind::Instruction,
            )
        };
        let editor = view.resource_editor(window, cx).read(cx).state().clone();
        assert!(editor.update(cx, |state, cx| {
            state.start_editor(ResourceAuthoringIntent::Create, &draft, window, cx)
        }));
        editor.update(cx, |state, cx| {
            state.instruction_context = Some(
                crate::routes::resource_editor::state::InstructionEditorContext {
                    harness: domain::harness::HarnessId::Codex,
                    shared_with: Vec::new(),
                    file_name: None,
                    path: None,
                },
            );
            cx.notify();
        });
        view.instructions_route.update(cx, |route, cx| {
            route.start_new(domain::harness::HarnessId::Codex, cx);
        });
    });
    settle(cx);
    cx.update(|window, _| {
        let length = rendered_node(window, "instruction-length");
        let label = length.label().unwrap_or_default().to_owned();
        assert!(
            label.starts_with("1 line, ~") && label.ends_with(" idle tokens"),
            "the footer counts the file's cost: {label}"
        );
    });
    view.update_in(cx, |view, window, cx| {
        view.show_skills(&crate::actions::ShowSkills, window, cx);
    });
    settle(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(
            view.route(cx),
            Route::Skills,
            "a clean new file lets the page go"
        );
        assert!(
            view.resource_editor
                .as_ref()
                .is_none_or(|editor| editor.read(cx).intent(cx).is_none()),
            "leaving the page settles the open instruction editor"
        );
        assert_eq!(
            view.instructions_route.read(cx).state(),
            &crate::routes::instructions::instructions_route::InstructionState::Closed
        );
    });
}

/// An instruction file opens to read, drawn like a Resource's content in the Library; Edit
/// shows its Markdown to change, and Cancel goes back to reading while nothing changed.
#[gpui::test]
fn an_instruction_opens_to_read_and_edit_shows_its_markdown(cx: &mut gpui::TestAppContext) {
    use crate::routes::resource_editor::state::EditorSurface;
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let id = library
        .create_harness_instruction(domain::harness::HarnessId::Codex, "# Plainly\n\nExplain.")
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_instructions(&crate::actions::ShowInstructions, window, cx);
        shell.resource_editor(window, cx).update(cx, |editor, cx| {
            editor.open_harness_instruction(domain::harness::HarnessId::Codex, id, window, cx);
        });
    });
    crate::test_harness::settle_library(cx);
    let surface = |shell: &Entity<KitlingDesktop>, cx: &mut gpui::VisualTestContext| {
        shell.read_with(cx, |shell, cx| {
            shell
                .resource_editor
                .as_ref()
                .map(|editor| editor.read(cx).state().read(cx).surface())
        })
    };
    assert_eq!(surface(&shell, cx), Some(EditorSurface::Preview));
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::find(window, &[], &"instruction-content".into()).is_some()
        );
        let edit = desktop_ui::rendered_node(window, "instruction-edit");
        assert_eq!(edit.label(), Some("Edit"));
    });
    shell.update_in(cx, |shell, window, cx| {
        shell
            .resource_editor(window, cx)
            .update(cx, |editor, cx| editor.edit_instruction(window, cx));
    });
    crate::test_harness::settle_library(cx);
    assert_eq!(surface(&shell, cx), Some(EditorSurface::Markdown));
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::find(window, &[], &"instruction-content".into()).is_none()
        );
        // As in the Library: Cancel and Save end the edit, and Save waits for a change.
        assert_eq!(
            desktop_ui::rendered_node(window, "instruction-cancel").label(),
            Some("Cancel")
        );
        let save = desktop_ui::rendered_node(window, "instruction-save");
        assert_eq!(save.label(), Some("Save"));
        assert_eq!(save.disabled(), Some(true));
    });
    shell.update_in(cx, |shell, window, cx| {
        shell
            .resource_editor(window, cx)
            .update(cx, |editor, cx| editor.read_instruction(window, cx));
    });
    crate::test_harness::settle_library(cx);
    assert_eq!(surface(&shell, cx), Some(EditorSurface::Preview));
}

/// On the Instructions page the keys do what the buttons do: Escape while editing goes back to
/// reading, as Cancel does, and Save does nothing while reading or before a change.
#[gpui::test]
fn the_instruction_pages_keys_match_its_buttons(cx: &mut gpui::TestAppContext) {
    use crate::routes::resource_editor::state::EditorSurface;
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let id = library
        .create_harness_instruction(domain::harness::HarnessId::Codex, "# Plainly\n\nExplain.")
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    let editor = shell.update_in(cx, |shell, window, cx| {
        shell.show_instructions(&crate::actions::ShowInstructions, window, cx);
        let editor = shell.resource_editor(window, cx);
        editor.update(cx, |editor, cx| {
            editor.open_harness_instruction(domain::harness::HarnessId::Codex, id, window, cx);
        });
        editor
    });
    crate::test_harness::settle_library(cx);
    let focus_text = |cx: &mut gpui::VisualTestContext| {
        editor.update_in(cx, |editor, window, cx| {
            let content = editor.state().read(cx).content_input().clone();
            content.update(cx, |content, cx| content.focus(window, cx));
        });
    };
    // Whether the editor is saving, and what it shows.
    let state = |cx: &mut gpui::VisualTestContext| {
        editor.read_with(cx, |editor, cx| {
            let state = editor.state().read(cx);
            (state.is_saving(), state.surface())
        })
    };
    focus_text(cx);
    cx.dispatch_action(crate::actions::SaveResource);
    assert_eq!(
        state(cx),
        (false, EditorSurface::Preview),
        "reading, Save waits"
    );

    editor.update_in(cx, |editor, window, cx| editor.edit_instruction(window, cx));
    crate::test_harness::settle_library(cx);
    focus_text(cx);
    cx.dispatch_action(crate::actions::SaveResource);
    assert_eq!(
        state(cx),
        (false, EditorSurface::Markdown),
        "unchanged, Save waits"
    );
    cx.dispatch_action(crate::actions::CancelEditor);
    let still_open = editor.read_with(cx, |editor, cx| editor.intent(cx).is_some());
    crate::test_harness::settle_library(cx);
    assert_eq!(
        (still_open, state(cx)),
        (true, (false, EditorSurface::Preview)),
        "Escape reads the file again without closing it"
    );
}

/// More actions' Open in hands the file to the person's editor, never to macOS's default for
/// its type (Xcode, for Markdown, on a Mac that has it).
#[gpui::test]
fn an_instruction_opens_in_the_persons_editor(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::RecordedEditors;
    use desktop_app::editors::{Editor, OpenWith};

    let editors = cx.update(|cx| RecordedEditors::install(&[Editor::Cursor, Editor::Xcode], cx));
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let id = library
        .create_harness_instruction(domain::harness::HarnessId::Codex, "# Plainly\n\nExplain.")
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_instructions(&crate::actions::ShowInstructions, window, cx);
        shell.resource_editor(window, cx).update(cx, |editor, cx| {
            editor.open_harness_instruction(domain::harness::HarnessId::Codex, id, window, cx);
        });
    });
    crate::test_harness::settle_library(cx);
    // The temporary Library delivers nothing, so name the file the harness would read.
    let file = std::path::PathBuf::from("/Users/sam/.codex/AGENTS.md");
    shell.update_in(cx, |shell, window, cx| {
        let editor = shell.resource_editor(window, cx).read(cx).state().clone();
        editor.update(cx, |state, cx| {
            let context = state
                .instruction_context
                .as_mut()
                .unwrap_or_else(|| panic!("the instruction is open"));
            context.path = Some(file.to_string_lossy().into_owned());
            cx.notify();
        });
    });
    cx.run_until_parked();
    // Opens More actions and returns the item named `label`, if it lists one.
    let menu_item = |label: &str, cx: &mut gpui::VisualTestContext| {
        let more = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, "instruction-more-actions")
        });
        cx.simulate_click(more.bounds().center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .find(|node| node.label() == Some(label))
        })
    };
    let item = menu_item("Open in Cursor", cx)
        .unwrap_or_else(|| panic!("More actions lists Open in Cursor"));
    cx.simulate_click(item.bounds().center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(editors.opened(), [(file, OpenWith::Editor(Editor::Cursor))]);

    // Another editor chosen in Settings renames the item.
    cx.update(|_, cx| desktop_app::preference_writer::set_editor(Some(Editor::Xcode), cx));
    crate::test_harness::settle_library(cx);
    assert!(
        menu_item("Open in Xcode", cx).is_some(),
        "More actions names the chosen editor"
    );
}

/// The page's summary gives an instruction's versions as a Resource's details do, and the
/// Versions fact opens Version history.
#[gpui::test]
fn an_instructions_versions_fact_opens_its_history(cx: &mut gpui::TestAppContext) {
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let id = library
        .create_harness_instruction(domain::harness::HarnessId::Codex, "First rules.")
        .unwrap_or_else(|error| panic!("{error}"));
    let head = library.head(&id).unwrap_or_else(|error| panic!("{error}"));
    library
        .update_skill(&id, "Codex instructions", "Second rules.", &head)
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_instructions(&crate::actions::ShowInstructions, window, cx);
        shell.resource_editor(window, cx).update(cx, |editor, cx| {
            editor.open_harness_instruction(domain::harness::HarnessId::Codex, id, window, cx);
        });
    });
    crate::test_harness::settle_library(cx);
    let versions = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, "instruction-version-history")
    });
    assert_eq!(versions.label(), Some("2 versions, changed just now"));
    cx.simulate_click(versions.bounds().center(), gpui::Modifiers::default());
    crate::test_harness::settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        let editor = shell
            .resource_editor
            .as_ref()
            .unwrap_or_else(|| panic!("the instruction is open"));
        assert!(editor.read(cx).state().read(cx).instruction_history_open);
    });
}

/// Saving an edit on the Instructions page leaves the saved file open to read: the page reopens
/// it once the save lands, never stuck on "Loading instructions" behind a "change in progress"
/// refusal.
#[gpui::test]
fn a_saved_instruction_reopens_to_read_on_its_page(cx: &mut gpui::TestAppContext) {
    use crate::routes::resource_editor::state::EditorSurface;
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let id = library
        .create_harness_instruction(domain::harness::HarnessId::Codex, "First rules.")
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_instructions(&crate::actions::ShowInstructions, window, cx);
        shell.resource_editor(window, cx).update(cx, |editor, cx| {
            editor.open_harness_instruction(
                domain::harness::HarnessId::Codex,
                id.clone(),
                window,
                cx,
            );
        });
    });
    crate::test_harness::settle_library(cx);
    let editor = shell.update_in(cx, KitlingDesktop::resource_editor);
    editor.update_in(cx, |editor, window, cx| editor.edit_instruction(window, cx));
    let content = editor.read_with(cx, |editor, cx| {
        editor.state().read(cx).content_input().clone()
    });
    content.update_in(cx, |content, window, cx| {
        content.set_value("Saved rules.", window, cx);
    });
    crate::test_harness::settle_library(cx);
    editor.update_in(cx, |editor, window, cx| editor.save_resource(window, cx));
    crate::test_harness::settle_library(cx);
    assert_eq!(
        library
            .revision_count(&id)
            .unwrap_or_else(|error| panic!("{error}")),
        2,
        "the save committed"
    );
    editor.read_with(cx, |editor, cx| {
        let state = editor.state().read(cx);
        assert!(
            matches!(
                state.intent(),
                Some(desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent::Update { resource_id, .. })
                    if *resource_id == id
            ),
            "the saved file is open again"
        );
        assert_eq!(state.surface(), EditorSurface::Preview, "it opens to read");
        assert_eq!(state.content_input().read(cx).value(), "Saved rules.");
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let labels = gpui_base::test_support::snapshots(window)
            .into_iter()
            .filter_map(|node| node.label().map(str::to_owned))
            .collect::<Vec<_>>();
        assert!(
            !labels
                .iter()
                .any(|label| label.contains("already has a change in progress")),
            "reopening is not refused: {labels:?}"
        );
        assert!(
            gpui_base::test_support::find(window, &[], &"instruction-content".into()).is_some(),
            "the page shows the saved text, not Loading instructions"
        );
    });
}

/// New while a file's details are still loading replaces the opening file: when the details
/// land, the new file stays the one open and targeted, and nothing is refused.
#[gpui::test]
fn new_while_a_file_is_opening_keeps_the_new_file(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId;
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let id = library
        .create_harness_instruction(HarnessId::Codex, "First rules.")
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    let notices = crate::test_harness::notice_count(cx);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_instructions(&crate::actions::ShowInstructions, window, cx);
        shell.resource_editor(window, cx).update(cx, |editor, cx| {
            editor.open_harness_instruction(HarnessId::Codex, id.clone(), window, cx);
            // The file's details are still loading.
            editor.new_harness_instruction(HarnessId::ClaudeCode, window, cx);
        });
    });
    crate::test_harness::settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        let editor = shell
            .resource_editor
            .as_ref()
            .unwrap_or_else(|| panic!("the editor was built"))
            .read(cx);
        assert_eq!(
            editor.intent(cx),
            Some(ResourceAuthoringIntent::Create),
            "the new file stays open"
        );
        assert_eq!(
            editor
                .state()
                .read(cx)
                .instruction_context
                .as_ref()
                .map(|context| context.harness),
            Some(HarnessId::ClaudeCode)
        );
        assert_eq!(
            shell.instructions_route.read(cx).state(),
            &crate::routes::instructions::instructions_route::InstructionState::New(
                HarnessId::ClaudeCode
            ),
            "the page targets the new file, not the one that was opening"
        );
    });
    assert_eq!(
        crate::test_harness::notice_count(cx),
        notices,
        "nothing was refused"
    );
}

#[gpui::test]
fn reopening_same_resource_after_settings_restores_preview(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let content = "# Reading survives navigation\n\nThe resource is still here.";
    let detail = desktop_app::resource_test_support::test_resource_detail(
        "resource:reading",
        "revision:reading",
        content,
    );
    let preview_reads = |view: &KitlingDesktop, cx: &mut App| {
        let preview = inspector(view, cx).read(cx).content_text().clone();
        preview.update(cx, |preview, cx| {
            preview.select_all(cx);
            preview
                .selected_text()
                .contains("Reading survives navigation")
        })
    };
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            select_resource(view, detail.resource.id.as_str(), Some(true), cx);
            view.resource_route.update(cx, |route, cx| {
                route.replace_detail(detail.clone(), window, cx);
            });
            assert!(preview_reads(view, cx));

            // Settings clears the document while retaining the selection and edit session.
            view.set_route(Route::Settings, window, cx);
            view.set_route(Route::Skills, window, cx);
            view.resource_route.update(cx, |route, cx| {
                route.set_inspector_visible(true, cx);
                route.replace_detail(detail, window, cx);
            });

            assert_eq!(
                inspector(view, cx)
                    .read(cx)
                    .content()
                    .read(cx)
                    .value()
                    .as_ref(),
                content
            );
            assert!(
                preview_reads(view, cx),
                "reopening the unchanged resource must restore its rendered document"
            );
        });
    });
}

#[gpui::test]
fn resource_type_switching_preserves_authored_fields(cx: &mut gpui::TestAppContext) {
    use crate::routes::resource_editor::state::EditorDraft;
    use domain::resource::ResourceKind;
    let (view, cx) = shell_window(cx);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            let expected = EditorDraft {
                kind: ResourceKind::Command,
                name: "Review changes".into(),
                description: "Preserve this description".into(),
                tags: "review, desktop".into(),
                content: "# Instructions\n\nPreserve this content.".into(),
            };
            let initial = EditorDraft {
                kind: ResourceKind::Agent,
                ..expected.clone()
            };
            let editor = view.resource_editor(window, cx);
            let state = editor.read(cx).state().clone();
            assert!(state.update(cx, |state, cx| {
                state.start_editor(ResourceAuthoringIntent::Create, &initial, window, cx)
            }));
            editor.update(cx, |editor, cx| {
                editor.creation_mut().begin_creation(
                    crate::routes::resource_editor::controller::CreateResourceContext {
                        kind: ResourceKind::Agent,
                        workspace:
                            desktop_app::workspace_selection::WorkspaceSelection::GlobalVault,
                        model_invocation: false,
                        options_open: false,
                    },
                );
                editor.set_editor_kind(ResourceKind::Command, cx);
            });
            assert_eq!(state.read(cx).current_draft(cx), expected);
            assert_eq!(
                editor
                    .read(cx)
                    .creation()
                    .creation_context()
                    .map(|context| context.kind),
                Some(ResourceKind::Command)
            );
        });
    });
}

#[gpui::test]
fn kind_filter_changes_restore_with_back_and_forward(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.activate_filter(KindFilter::Skill, window, cx);
            view.activate_filter(KindFilter::Agent, window, cx);
            assert!(view.shell_state().read(cx).history().can_go_back());
            view.navigate_back(&crate::actions::NavigateBack, window, cx);
            assert_eq!(
                view.library_route.read(cx).model().kind_filter,
                KindFilter::Skill
            );
            view.navigate_forward(&crate::actions::NavigateForward, window, cx);
            assert_eq!(
                view.library_route.read(cx).model().kind_filter,
                KindFilter::Agent
            );
            let index = view.shell_state().read(cx).history().current_index();
            view.activate_filter(KindFilter::Agent, window, cx);
            assert_eq!(view.shell_state().read(cx).history().current_index(), index);
            // Outside a Project every kind is its own page: All is no page, and stays put.
            view.activate_filter(KindFilter::All, window, cx);
            assert_eq!(view.route(cx), Route::Agents);
            assert_eq!(view.shell_state().read(cx).history().current_index(), index);
        });
    });
}

/// "Resources" is a place, not a filter reset: a harness filter chosen in Filters stays, as
/// a kind filter does.
#[gpui::test]
fn all_resources_keeps_the_harness_filter(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId;
    let (view, cx) = shell_window(cx);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.handle_collection_event(
                &crate::routes::library::library_collection_view::ResourceCollectionEvent::HarnessFilter(Some(HarnessId::Cursor)),
                window,
                cx,
            );
            view.show_skills(&ShowSkills, window, cx);
        });
    });
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, cx| view
            .library_route
            .read(cx)
            .model()
            .harness_filter),
        Some(HarnessId::Cursor)
    );
}

/// Whether the sidebar item `id` is rendered as the selected item.
fn sidebar_item_selected(id: &'static str, cx: &mut gpui::VisualTestContext) -> Option<bool> {
    let path = [
        gpui::ElementId::from(id),
        gpui::ElementId::from("sidebar-item"),
    ];
    cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.path().ends_with(&path))
            .unwrap_or_else(|| panic!("{id} is not rendered"))
            .selected()
    })
}

/// The shell places each route's cached view and chrome: the detail pane opens beside the
/// collection for a listed selection, every Settings page shows with its sidebar item selected,
/// and each route's titlebar offers its own create action.
#[gpui::test]
fn full_shell_renders_every_route_with_cached_panes(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    view.update(cx, |view, cx| {
        seed_resource_page(view, 4, cx).unwrap_or_else(|error| panic!("seeding failed: {error}"));
        select_resource(view, "resource-0", None, cx);
    });
    settle(cx);
    let detail_shown = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &"close-resource-details-loading".into())
                .is_some()
        })
    };
    assert!(!detail_shown(cx), "a selection alone keeps the collection");
    view.update(cx, |view, cx| {
        view.resource_route
            .update(cx, |route, cx| route.set_inspector_visible(true, cx));
    });
    settle(cx);
    assert!(
        detail_shown(cx),
        "showing the details of a listed selection opens the detail pane"
    );
    view.update_in(cx, |view, window, cx| {
        let detail = desktop_app::resource_test_support::test_resource_detail(
            "resource-0",
            "revision",
            "Body",
        );
        view.resource_route
            .update(cx, |route, cx| route.replace_detail(detail, window, cx));
    });
    settle(cx);
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::find(window, &[], &"resource-more-actions".into()).is_some(),
            "the detail pane shows the loaded detail"
        );
    });
    for page in SettingsPage::all() {
        view.update_in(cx, |view, window, cx| {
            view.settings_route
                .update(cx, |route, cx| route.set_page(page, cx));
            view.set_route(Route::Settings, window, cx);
        });
        settle(cx);
        let id = match page {
            SettingsPage::General => "settings-nav-general",
            SettingsPage::Harnesses => "settings-nav-harnesses",
            SettingsPage::Agents => "settings-nav-agents",
            SettingsPage::Evals => "settings-nav-evals",
            SettingsPage::Sources => "settings-nav-sources",
            SettingsPage::Appearance => "settings-nav-appearance",
            SettingsPage::Account => "settings-nav-account",
            SettingsPage::About => "settings-nav-about",
        };
        assert_eq!(sidebar_item_selected(id, cx), Some(true), "{page:?}");
    }
    for (route, create) in [
        (Route::Setup, None::<&str>),
        // New sits in the sidebar; the titlebar shows it only while the sidebar is hidden.
        (Route::Prompts, None),
        (Route::Contexts, None),
        (Route::Skills, None),
    ] {
        view.update_in(cx, |view, window, cx| view.set_route(route, window, cx));
        settle(cx);
        cx.update(|window, _| {
            let shown =
                gpui_base::test_support::find(window, &[], &"titlebar-create-resource".into())
                    .map(|node| node.label().map(str::to_owned));
            assert_eq!(
                shown,
                create.map(|label| Some(label.to_owned())),
                "{route:?}"
            );
        });
    }
    assert_eq!(
        view.read_with(cx, |view, cx| view
            .resource_route
            .read(cx)
            .selected_id(cx)
            .map(ToString::to_string)),
        Some("resource-0".to_owned()),
        "the selection survives the round trip"
    );
}

/// Every menu item and shortcut reaches the shell: each app action is handled with the main
/// window focused, the navigation actions land on their route, and the shipped keybindings
/// resolve to the same handlers.
#[gpui::test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of actions per dispatch mode"
)]
fn every_app_action_dispatches_to_the_shell(cx: &mut gpui::TestAppContext) {
    use crate::actions::{
        CancelEditor, ChooseProjectFolder, CloseResourceDetails, CloseWindow, DeleteResource,
        EditResource, FocusSearch, ImportResource, MinimizeWindow, NavigateBack, NavigateForward,
        NewAgent, NewCommand, NewContext, NewResource, OpenGlobalSearch, RefreshStatus, RetrySetup,
        ReturnToLibrary, SaveResource, ShowSetup, SkipSetup, ToggleSidebar, ZoomWindow,
    };
    let (view, cx) = crate::test_harness::root_shell_window(cx);
    settle(cx);
    cx.update(|window, cx| {
        let focus = view.focus_handle(cx);
        focus.focus(window, cx);
    });
    settle(cx);

    // Registered on the focused shell. Actions that open native pickers, component dialogs, or
    // window chrome, or that persist Setup preferences, are checked for availability only. Save
    // and Cancel Editing are handled only while an editor is open (checked at the end).
    let registered: Vec<Box<dyn gpui::Action>> = vec![
        Box::new(ShowSkills),
        Box::new(ShowPrompts),
        Box::new(crate::actions::ShowContexts),
        Box::new(crate::actions::ShowUsage),
        Box::new(ShowSettings),
        Box::new(ShowAbout),
        Box::new(crate::actions::StartNewLibrary),
        Box::new(ChooseProjectFolder),
        Box::new(ShowSetup),
        Box::new(SkipSetup),
        Box::new(RetrySetup),
        Box::new(ReturnToLibrary),
        Box::new(RefreshStatus),
        Box::new(NewResource),
        Box::new(NewAgent),
        Box::new(NewCommand),
        Box::new(NewPrompt),
        Box::new(NewContext),
        Box::new(OpenGlobalSearch),
        Box::new(ImportResource),
        Box::new(EditResource),
        Box::new(DeleteResource),
        Box::new(FocusSearch),
        Box::new(ClearLibraryFilters),
        Box::new(CloseResourceDetails),
        Box::new(NavigateBack),
        Box::new(NavigateForward),
        Box::new(ToggleSidebar),
        Box::new(ToggleFps),
        Box::new(MinimizeWindow),
        Box::new(ZoomWindow),
        Box::new(CloseWindow),
    ];
    cx.update(|window, cx| {
        for action in &registered {
            assert!(
                window.is_action_available(action.as_ref(), cx),
                "{} is not handled by the focused shell",
                action.name()
            );
        }
    });
    cx.update(|window, cx| {
        for action in [&SaveResource as &dyn gpui::Action, &CancelEditor] {
            assert!(
                !window.is_action_available(action, cx),
                "{} is available without an editor",
                action.name()
            );
        }
    });

    let route = |cx: &mut gpui::VisualTestContext| view.read_with(cx, KitlingDesktop::route);
    let expectations: [(Box<dyn gpui::Action>, Route); 7] = [
        (Box::new(ShowPrompts), Route::Prompts),
        (Box::new(crate::actions::ShowContexts), Route::Contexts),
        (Box::new(ShowSettings), Route::Settings),
        (Box::new(ShowSkills), Route::Skills),
        (Box::new(NavigateBack), Route::Settings),
        (Box::new(NavigateForward), Route::Skills),
        (Box::new(ShowAbout), Route::Settings),
    ];
    for (action, expected) in expectations {
        let name = action.name();
        cx.update(|window, cx| window.dispatch_action(action, cx));
        settle(cx);
        assert_eq!(route(cx), expected, "{name} landed on the wrong route");
    }
    view.read_with(cx, |view, cx| {
        assert_eq!(view.settings_route.read(cx).page(), SettingsPage::About);
    });

    // State-only actions run without a Library. Refresh Status and Retry Setup have no Library
    // to reach here, so they leave the window as it was; the open-Library test below sees them
    // arrive.
    let collapsed = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.shell_state().read(cx).sidebar_collapsed()
        })
    };
    let collapsed_before = collapsed(cx);
    cx.update(|window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx));
    settle(cx);
    assert_ne!(collapsed(cx), collapsed_before, "Toggle Sidebar");

    cx.update(|window, cx| window.dispatch_action(Box::new(ToggleFps), cx));
    settle(cx);
    // The monitor exists only in `dev-fps` builds; elsewhere the action is handled and ignored.
    #[cfg(feature = "dev-fps")]
    view.read_with(cx, |view, _| {
        assert!(view.fps_monitor.is_some(), "Toggle FPS showed no monitor");
    });

    let route_before = route(cx);
    for action in [
        Box::new(RefreshStatus) as Box<dyn gpui::Action>,
        Box::new(RetrySetup),
    ] {
        let name = action.name();
        cx.update(|window, cx| window.dispatch_action(action, cx));
        settle(cx);
        assert_eq!(route(cx), route_before, "{name} moved the window");
        view.read_with(cx, |view, cx| {
            assert!(
                view.library
                    .read(cx)
                    .session()
                    .read(cx)
                    .subscription()
                    .is_none(),
                "{name} opened a Library"
            );
        });
    }

    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.activate_filter(KindFilter::Agent, window, cx);
            view.resource_route
                .update(cx, |route, cx| route.set_only_off(true, cx));
        });
    });
    cx.update(|window, cx| window.dispatch_action(Box::new(ClearLibraryFilters), cx));
    settle(cx);
    view.read_with(cx, |view, cx| {
        let model = view.library_route.read(cx).model();
        assert!(!model.only_off, "Clear Filters");
        // The kind is the page, not a filter: it stays.
        assert_eq!(model.kind_filter, KindFilter::Agent, "Clear Filters");
    });

    cx.update(|_, cx| {
        view.update(cx, |view, cx| {
            seed_resource_page(view, 1, cx)
                .unwrap_or_else(|error| panic!("seeding failed: {error}"));
            select_resource(view, "resource-0", Some(true), cx);
        });
    });
    let inspecting = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            let route = view.resource_route.read(cx);
            let selection = route.selection().read(cx);
            (
                selection.selected_id().is_some(),
                selection.inspector_visible(),
            )
        })
    };
    assert_eq!(
        inspecting(cx),
        (true, true),
        "a Resource's details are open"
    );
    cx.update(|window, cx| window.dispatch_action(Box::new(CloseResourceDetails), cx));
    settle(cx);
    assert!(!inspecting(cx).0, "Close Details kept the selection");

    // The shipped shortcuts resolve to the same handlers.
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    for (keystroke, expected) in [
        ("cmd-1", Route::Skills),
        ("cmd-2", Route::Agents),
        ("cmd-3", Route::Commands),
        ("cmd-4", Route::Instructions),
        ("cmd-5", Route::Prompts),
        ("cmd-6", Route::Contexts),
        ("cmd-7", Route::Discover),
        ("cmd-9", Route::Evals),
        ("cmd-8", Route::Usage),
        ("cmd-,", Route::Settings),
        ("cmd-[", Route::Usage),
        ("cmd-]", Route::Settings),
    ] {
        cx.simulate_keystrokes(keystroke);
        settle(cx);
        assert_eq!(route(cx), expected, "{keystroke} landed on the wrong route");
    }

    // With an editor open, Save and Cancel Editing reach it; cancelling closes it again.
    let editing = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            (
                window.is_action_available(&SaveResource, cx),
                window.is_action_available(&CancelEditor, cx),
            )
        })
    };
    // Cmd+N does not open the New resource editor on Settings (or Setup).
    cx.update(|window, cx| window.dispatch_action(Box::new(NewResource), cx));
    settle(cx);
    assert_eq!(
        editing(cx),
        (false, false),
        "NewResource is gated away from Settings"
    );
    cx.simulate_keystrokes("cmd-1");
    settle(cx);
    assert_eq!(route(cx), Route::Skills);
    cx.update(|window, cx| window.dispatch_action(Box::new(NewResource), cx));
    settle(cx);
    assert_eq!(editing(cx), (true, true), "the New resource editor is open");
    cx.update(|window, cx| window.dispatch_action(Box::new(CancelEditor), cx));
    settle(cx);
    assert_eq!(
        editing(cx),
        (false, false),
        "Cancel Editing closed the editor"
    );
}

/// New on a page that lists no Resources (Discover, Usage, Evals) creates a Skill, whatever
/// kind the last Library page listed.
#[gpui::test]
fn new_away_from_the_library_creates_a_skill(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    settle(cx);
    for away in [Route::Discover, Route::Usage, Route::Evals] {
        view.update_in(cx, |view, window, cx| {
            view.set_route(Route::Agents, window, cx);
            view.set_route(away, window, cx);
            view.new_resource(&crate::actions::NewResource, window, cx);
        });
        settle(cx);
        let kind = view.update_in(cx, |view, window, cx| {
            let editor = view.resource_editor(window, cx);
            let kind = editor.read(cx).state().read(cx).current_draft(cx).kind;
            editor.update(cx, |editor, cx| editor.clear_editor(cx));
            kind
        });
        assert_eq!(kind, domain::resource::ResourceKind::Skill, "on {away:?}");
    }
}

/// The sidebar is gpui-component's `SidebarMenuItem`: each item is a Tab stop that Enter
/// activates, and the current route is its selected item.
#[gpui::test]
fn primary_sidebar_items_are_keyboard_reachable_and_announce_the_route(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = shell_window(cx);
    settle(cx);
    let item_path = |id: &'static str| {
        [
            gpui::ElementId::from(id),
            gpui::ElementId::from("sidebar-item"),
        ]
    };
    let item = |window: &Window, id: &'static str| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.path().ends_with(&item_path(id)))
            .unwrap_or_else(|| panic!("{id} is not rendered"))
    };
    cx.update(|window, _| {
        let contexts = item(window, "primary-nav-contexts");
        assert_eq!(contexts.role(), Some(gpui::Role::TreeItem));
        assert_eq!(contexts.label(), Some("Contexts"));
        assert_eq!(contexts.selected(), Some(false));
        let skills = item(window, "primary-nav-skills");
        assert_eq!(skills.label(), Some("Skills"));
        assert_eq!(skills.selected(), Some(true));
    });

    // Tab until the Contexts item has focus, then activate it from the keyboard.
    for _ in 0..40 {
        if cx.update(|window, _| item(window, "primary-nav-contexts").focused()) == Some(true) {
            break;
        }
        cx.update(Window::focus_next);
        settle(cx);
    }
    assert_eq!(
        cx.update(|window, _| item(window, "primary-nav-contexts").focused()),
        Some(true),
        "the Contexts item is reachable with Tab"
    );
    desktop_ui::press(cx, "enter");
    settle(cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Contexts);
}

/// Draws the window and clicks the centre of the gpui-component control whose element path ends
/// with `path_suffix` (sidebar items render as `[<id>, "sidebar-item"]`). The draw is a full refresh
/// because cached panes that reuse their last paint do not record their controls.
fn click_rendered(path_suffix: &[&'static str], cx: &mut gpui::VisualTestContext) {
    let suffix: Vec<gpui::ElementId> = path_suffix.iter().map(|id| (*id).into()).collect();
    cx.run_until_parked();
    redraw(cx);
    let bounds = cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.path().ends_with(&suffix))
            .unwrap_or_else(|| panic!("{path_suffix:?} is not rendered"))
            .bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    settle(cx);
}

/// Draws the window and clicks the centre of the element tagged `selector`. The draw is a full
/// refresh because cached panes that reuse their last paint do not record debug bounds.
fn click_debug_element(selector: &'static str, cx: &mut gpui::VisualTestContext) {
    cx.run_until_parked();
    redraw(cx);
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not rendered"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    settle(cx);
}

/// Wraps the full shell and records Setup actions in the capture phase, before the shell's own
/// handlers persist Setup preferences to the user's home directory.
struct SetupActionProbe {
    shell: Entity<KitlingDesktop>,
    seen: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>,
}

impl SetupActionProbe {
    fn new(shell: Entity<KitlingDesktop>, _: &mut Context<Self>) -> Self {
        Self {
            shell,
            seen: std::rc::Rc::default(),
        }
    }
}

impl gpui::Render for SetupActionProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let show = std::rc::Rc::clone(&self.seen);
        let skip = std::rc::Rc::clone(&self.seen);
        div()
            .size_full()
            .flex()
            .capture_action(move |_: &crate::actions::ShowSetup, _, cx| {
                show.borrow_mut().push("ShowSetup");
                cx.stop_propagation();
            })
            .capture_action(move |_: &crate::actions::SkipSetup, _, cx| {
                skip.borrow_mut().push("SkipSetup");
                cx.stop_propagation();
            })
            .child(self.shell.clone())
    }
}

#[gpui::test]
fn settings_general_run_setup_again_dispatches_show_setup(cx: &mut gpui::TestAppContext) {
    let (shell, probe, cx) = mount(cx, Route::Skills, 0, SetupActionProbe::new);
    shell.update_in(cx, |view, window, cx| {
        view.settings_route
            .update(cx, |route, cx| route.set_page(SettingsPage::General, cx));
        view.set_route(Route::Settings, window, cx);
    });
    settle(cx);
    cx.update(|window, cx| {
        let focus = shell.focus_handle(cx);
        focus.focus(window, cx);
    });
    click_rendered(&["settings-run-setup-again"], cx);
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(*probe.read(cx).seen.borrow(), vec!["ShowSetup"]);
    });
}

#[gpui::test]
fn setup_set_up_later_dispatches_skip_setup(cx: &mut gpui::TestAppContext) {
    let (shell, probe, cx) = mount(cx, Route::Skills, 0, SetupActionProbe::new);
    shell.update_in(cx, |view, window, cx| {
        // A first run: its first step, still waiting for the choices.
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.restart_steps(cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    click_debug_element("setup-skip", cx);
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(*probe.read(cx).seen.borrow(), vec!["SkipSetup"]);
    });
}

/// The Setup page, which showing Setup built.
fn shown_setup(view: &KitlingDesktop) -> &Entity<crate::routes::setup::setup_view::SetupView> {
    view.setup_view
        .as_ref()
        .unwrap_or_else(|| panic!("showing Setup builds its page"))
}

/// A window opened on the Library builds neither the Settings nor the Setup page; each is built
/// when its route first shows.
#[gpui::test]
fn settings_and_setup_pages_are_built_on_their_first_visit(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let built = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, _| {
            (view.settings_view.is_some(), view.setup_view.is_some())
        })
    };
    assert_eq!(built(cx), (false, false), "only the Library's views exist");
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Settings, window, cx);
    });
    assert_eq!(
        built(cx),
        (true, false),
        "visiting Settings builds only its page"
    );
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Setup, window, cx);
    });
    assert_eq!(built(cx), (true, true), "showing Setup builds its page");
}

/// Arriving at the harnesses step puts focus on the first harness, so Space chooses it and Tab
/// walks the others; the step never leaves focus nowhere.
#[gpui::test]
fn the_tools_step_focuses_the_first_harness(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use desktop_app::supervisor::ApplicationSupervisor;
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(|host| {
        engine::harness_catalog::HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: vec![engine::harness_catalog::DeviceHarnessState {
                harness: domain::harness::HarnessId::ClaudeCode,
                detected: true,
                enabled: true,
                active: true,
                folder: None,
                folder_from_env: None,
            }],
        }
    });
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    // Detection lands when the harnesses are first configured.
    assert!(cx.update(|_, app| {
        handle.configure_harnesses(app, false, [domain::harness::HarnessId::ClaudeCode])
    }));
    settle(cx);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.set_step(SetupStep::Tools, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    shell.update_in(cx, |view, window, cx| {
        assert!(
            shown_setup(view).read(cx).first_tool_focused(window),
            "the harnesses step focuses its first harness"
        );
    });
}

/// A first run walks its steps: plain Return (and ⌘Return) or Continue moves on, leaving Tools
/// saves the choices and moves straight to Sources (skipping `PluginName`), and Back returns to
/// Tools.
#[gpui::test]
fn setup_steps_continue_and_leaving_tools_confirms_the_choices(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use desktop_app::supervisor::ApplicationSupervisor;
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(|host| {
        engine::harness_catalog::HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: vec![engine::harness_catalog::DeviceHarnessState {
                harness: domain::harness::HarnessId::ClaudeCode,
                detected: true,
                enabled: true,
                active: true,
                folder: None,
                folder_from_env: None,
            }],
        }
    });
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    assert!(cx.update(|_, app| {
        handle.configure_harnesses(app, false, [domain::harness::HarnessId::ClaudeCode])
    }));
    settle(cx);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.restart_steps(cx);
        });
        view.set_route(Route::Setup, window, cx);
        let focus = view.setup_route.focus_handle(cx);
        focus.focus(window, cx);
    });
    settle(cx);
    let step = |cx: &mut gpui::VisualTestContext| {
        shell.read_with(cx, |view, cx| view.setup_route.read(cx).step())
    };
    assert_eq!(step(cx), SetupStep::Tools);

    // Plain Return advances Tools (skipping PluginName) and confirms choices.
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    settle(cx);
    assert_eq!(
        step(cx),
        SetupStep::Sources,
        "Sources follows Tools directly when a harness is detected"
    );
    // The address field has focus: plain Return submits the field rather than advancing Setup.
    cx.simulate_input("not an address");
    cx.simulate_keystrokes("enter");
    settle(cx);
    shell.read_with(cx, |view, cx| {
        assert!(
            shown_setup(view).read(cx).source_field_error(cx),
            "a non-address shows the field's error"
        );
    });
    assert_eq!(
        step(cx),
        SetupStep::Sources,
        "plain Return in the address field stays on Sources"
    );
    cx.simulate_keystrokes("cmd-a backspace");
    cx.simulate_input("github.com/acme/tools");
    cx.simulate_keystrokes("enter");
    settle(cx);
    shell.read_with(cx, |view, cx| {
        let names = shown_setup(view).read(cx).source_names(cx);
        assert_eq!(
            names.first().map(String::as_str),
            Some("acme/tools"),
            "the typed address is listed first"
        );
    });
    shell.read_with(cx, |view, cx| {
        assert!(!view.setup_route.read(cx).session().awaiting_choices());
    });

    click_rendered(&["setup-back"], cx);
    assert_eq!(step(cx), SetupStep::Tools);

    // ⌘Return still advances too.
    cx.simulate_keystrokes("cmd-enter");
    cx.run_until_parked();
    settle(cx);
    assert_eq!(step(cx), SetupStep::Sources);
}

/// While Setup's last step is still finding resources, its progress bar spans the step's
/// content, the same width as the heading row above it and the card that follows.
#[gpui::test]
fn the_ready_steps_progress_bar_spans_the_step(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.set_step(SetupStep::Ready, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    redraw(cx);
    cx.update(|window, _| {
        let content = desktop_ui::rendered_node(window, "setup-step-content").bounds();
        let bar = desktop_ui::rendered_node(window, "setup-progress-bar").bounds();
        assert_eq!(
            (bar.left(), bar.right()),
            (content.left(), content.right()),
            "the bar spans the step's content"
        );
    });
}

/// Browsing Contexts never starts a new collection. Creating one opens the "New context" name
/// dialog on the app's `Root` layer, which test windows lack, so a navigation that creates a
/// collection panics here.
#[gpui::test]
fn show_contexts_browses_without_creating_a_collection(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    settle(cx);
    cx.update(|window, cx| {
        let focus = view.focus_handle(cx);
        focus.focus(window, cx);
    });
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    cx.simulate_keystrokes("cmd-6");
    settle(cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Contexts);

    cx.simulate_keystrokes("cmd-1");
    settle(cx);
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(crate::actions::ShowContexts), cx);
    });
    settle(cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Contexts);
}

/// An open editor session holds Library keyboard navigation, and typing into the editor does
/// not notify the shell.
#[gpui::test]
fn typing_in_the_resource_editor_does_not_notify_the_shell(cx: &mut gpui::TestAppContext) {
    use crate::routes::resource_editor::state::EditorDraft;
    use domain::resource::ResourceKind;

    let (view, _, cx) = mount(cx, Route::Skills, 3, ShellFrame::uncached);
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    settle(cx);
    let selected = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.resource_route
                .read(cx)
                .selected_id(cx)
                .map(ToString::to_string)
        })
    };
    let press_down = |cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.focus_library_collection(window, cx);
        });
        settle(cx);
        cx.simulate_keystrokes("down");
        settle(cx);
    };
    press_down(cx);
    assert_eq!(selected(cx).as_deref(), Some("resource-0"));

    let editor = view.update_in(cx, |view, window, cx| {
        view.resource_editor(window, cx).read(cx).state().clone()
    });
    let (notifications, _subscription) = notification_counter(&view, cx);
    cx.update(|window, cx| {
        editor.update(cx, |state, cx| {
            assert!(state.start_editor(
                ResourceAuthoringIntent::Create,
                &EditorDraft::empty(ResourceKind::Skill),
                window,
                cx,
            ));
        });
    });
    cx.run_until_parked();
    let before_typing = notifications.get();
    for name in ["D", "Dr", "Dra", "Draf", "Draft"] {
        cx.update(|window, cx| {
            editor.update(cx, |state, cx| {
                let draft = EditorDraft {
                    name: name.into(),
                    ..EditorDraft::empty(ResourceKind::Skill)
                };
                state.set_values(&draft, window, cx);
                state.input_changed(cx);
            });
        });
        cx.run_until_parked();
    }
    assert_eq!(notifications.get(), before_typing);

    press_down(cx);
    assert_eq!(
        selected(cx).as_deref(),
        Some("resource-0"),
        "an open editor session disables Library navigation"
    );
}

/// Setup renders register no next-frame callback, which would force an extra frame and platform
/// wake per render; its milestones are recorded when Setup completes, not when it renders.
#[gpui::test]
fn setup_renders_schedule_no_next_frame_callbacks(cx: &mut gpui::TestAppContext) {
    let (view, cx) = frame_harness(Route::Setup, cx);
    cx.update(Window::simulate_next_frame);

    let setup_route = view.read_with(cx, |view, _| view.setup_route.clone());
    for _ in 0..3 {
        setup_route.update(cx, |_, cx| cx.notify());
        settle(cx);
        assert_eq!(cx.update(Window::simulate_next_frame), 0);
    }
}

/// Whether the shell's mutation progress bar is in the last drawn frame.
fn mutation_progress_shown(cx: &mut gpui::VisualTestContext) -> bool {
    cx.debug_bounds("mutation-progress").is_some()
}

/// A mutation's busy flag shows and hides the progress bar the frame hosts beside the shell, and
/// Setup, which has no progress bar, hides it.
#[gpui::test]
fn mutation_progress_bar_tracks_busy_and_hides_on_setup(cx: &mut gpui::TestAppContext) {
    let (view, cx) = frame_harness(Route::Skills, cx);
    assert!(!mutation_progress_shown(cx));
    // The same path every mutation (import, delete, project add) takes.
    let mutation = begin_mutation(&view, cx);
    settle(cx);
    assert!(mutation_progress_shown(cx), "a mutation shows the bar");
    finish_mutation(&view, mutation, cx);
    settle(cx);
    assert!(!mutation_progress_shown(cx), "its end hides the bar");
    let _mutation = begin_mutation(&view, cx);
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    assert!(!mutation_progress_shown(cx), "Setup shows no progress bar");
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Skills, window, cx);
    });
    settle(cx);
    assert!(mutation_progress_shown(cx), "leaving Setup shows it again");
}

/// The updater notifies the Settings route on every download progress step; the shell does not
/// observe Settings, so those notifications never notify it. A page change shows in the Settings
/// view without the shell.
#[gpui::test]
fn updater_notifications_do_not_notify_the_shell(cx: &mut gpui::TestAppContext) {
    for route in [Route::Skills, Route::Settings] {
        let (view, cx) = frame_harness(route, cx);
        let updater = view.read_with(cx, |view, cx| view.settings_route.read(cx).updater());
        let (notifications, _subscription) = notification_counter(&view, cx);
        for _ in 0..3 {
            updater.update(cx, |_, cx| cx.notify());
            settle(cx);
        }
        view.update(cx, |view, cx| {
            view.settings_route
                .update(cx, |route, cx| route.set_page(SettingsPage::About, cx));
        });
        settle(cx);
        assert_eq!(
            notifications.get(),
            0,
            "{route:?}: shell notifications for updater and page changes"
        );
        if route == Route::Settings {
            assert_eq!(sidebar_item_selected("settings-nav-about", cx), Some(true));
        }
    }
}

/// Wraps the full shell and records chrome actions in the capture phase: the global search
/// palette and the create flow need the app's `Root` layer, which test windows lack, and choosing
/// a Library opens a native folder picker.
struct ChromeActionProbe {
    shell: Entity<KitlingDesktop>,
    seen: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>,
}

impl ChromeActionProbe {
    fn new(shell: Entity<KitlingDesktop>, _: &mut Context<Self>) -> Self {
        Self {
            shell,
            seen: std::rc::Rc::default(),
        }
    }
}

impl gpui::Render for ChromeActionProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let search = std::rc::Rc::clone(&self.seen);
        let create = std::rc::Rc::clone(&self.seen);
        let start_over = std::rc::Rc::clone(&self.seen);
        let retry = std::rc::Rc::clone(&self.seen);
        div()
            .size_full()
            .flex()
            .capture_action(move |_: &crate::actions::OpenGlobalSearch, _, cx| {
                search.borrow_mut().push("OpenGlobalSearch");
                cx.stop_propagation();
            })
            .capture_action(move |_: &crate::actions::NewResource, _, cx| {
                create.borrow_mut().push("NewResource");
                cx.stop_propagation();
            })
            .capture_action(move |_: &crate::actions::StartNewLibrary, _, cx| {
                start_over.borrow_mut().push("StartNewLibrary");
                cx.stop_propagation();
            })
            .capture_action(move |_: &crate::actions::RefreshStatus, _, cx| {
                retry.borrow_mut().push("RefreshStatus");
                cx.stop_propagation();
            })
            .child(self.shell.clone())
    }
}

/// Each titlebar control reaches the shell with nothing focused: the buttons dispatch the
/// shell's actions on its root focus handle, as their shortcuts reach its handlers.
#[gpui::test]
fn titlebar_controls_reach_the_shell(cx: &mut gpui::TestAppContext) {
    use desktop_ui::rendered_node;
    let (view, probe, cx) = mount(cx, Route::Skills, 0, ChromeActionProbe::new);
    settle(cx);
    cx.update(Window::blur);
    let collapsed = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.shell_state().read(cx).sidebar_collapsed()
        })
    };

    // Losing focus returns it to the route, so the click is measured against that.
    let before = cx.update(|window, cx| window.focused(cx));
    click_rendered(&["toggle-primary-sidebar"], cx);
    assert!(collapsed(cx));
    assert_eq!(
        cx.update(|window, cx| window.focused(cx)),
        before,
        "the click reached the shell without moving focus"
    );
    cx.update(|window, _| {
        let toggle = rendered_node(window, "toggle-primary-sidebar");
        assert_eq!(toggle.role(), Some(gpui::Role::Button));
        assert_eq!(toggle.label(), Some("Expand sidebar"));
    });
    click_rendered(&["toggle-primary-sidebar"], cx);
    assert!(!collapsed(cx));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "toggle-primary-sidebar").label(),
            Some("Collapse sidebar")
        );
    });

    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&ShowPrompts, window, cx);
    });
    settle(cx);
    click_rendered(&["navigate-back"], cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Skills);
    click_rendered(&["navigate-forward"], cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Prompts);
    // Quick open and New live in the sidebar; New joins the titlebar only while it is hidden.
    click_rendered(&["primary-nav-quick-open"], cx);
    click_rendered(&["primary-nav-new"], cx);
    click_rendered(&["toggle-primary-sidebar"], cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "titlebar-create-resource").label(),
            Some("New")
        );
    });
    click_rendered(&["titlebar-create-resource"], cx);
    cx.update(|_, cx| {
        assert_eq!(
            *probe.read(cx).seen.borrow(),
            vec!["OpenGlobalSearch", "NewResource", "NewResource"]
        );
    });
}

/// The titlebar holds only the sidebar toggle and Back and Forward beside the traffic lights, in
/// reading order: over the sidebar while it shows, at the start of the content titlebar once it
/// is hidden, where New joins them.
#[gpui::test]
fn titlebar_groups_every_control_beside_the_traffic_lights(cx: &mut gpui::TestAppContext) {
    use desktop_ui::rendered_node;
    let (view, _, cx) = mount(cx, Route::Skills, 0, ChromeActionProbe::new);
    settle(cx);
    let sidebar_width = desktop_ui::tokens::SIDEBAR_MEASUREMENTS.width(false);
    let row = |window: &Window, ids: &[&'static str]| {
        ids.iter()
            .map(|id| rendered_node(window, *id).bounds())
            .collect::<Vec<_>>()
    };
    let assert_in_order = |bounds: &[gpui::Bounds<gpui::Pixels>]| {
        for pair in bounds.windows(2) {
            assert!(pair[0].right() <= pair[1].left(), "{bounds:?}");
        }
    };
    let shown = [
        "toggle-primary-sidebar",
        "navigate-back",
        "navigate-forward",
    ];

    cx.update(|window, _| {
        let bounds = row(window, &shown);
        assert_in_order(&bounds);
        assert!(
            bounds[2].right() < sidebar_width,
            "the row fits over the sidebar: {bounds:?}"
        );
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &gpui::ElementId::from("titlebar-create-resource")
            )
            .is_none(),
            "New is in the sidebar while it shows"
        );
    });

    view.update(cx, |view, cx| {
        view.shell_state().update(cx, ShellState::toggle_sidebar);
    });
    settle(cx);
    cx.update(|window, _| {
        let bounds = row(
            window,
            &[
                "toggle-primary-sidebar",
                "navigate-back",
                "navigate-forward",
                "titlebar-create-resource",
            ],
        );
        assert_in_order(&bounds);
        assert!(
            bounds[3].right() < sidebar_width,
            "the row stays where it was"
        );
    });
}

/// Start a new Library, once confirmed, moves the Library that couldn't open aside with every
/// file in it, and opens an empty one in the same folder on Setup.
#[gpui::test]
fn start_a_new_library_sets_the_old_one_aside_and_opens_setup(cx: &mut gpui::TestAppContext) {
    use crate::features::library_unavailable::UnavailableScreen;
    use crate::test_harness::{open_library_at, settle_library};
    let parent = tempfile::tempdir().unwrap_or_else(|error| panic!("temporary folder: {error}"));
    let root = parent.path().join("Library");
    std::fs::create_dir_all(&root).unwrap_or_else(|error| panic!("Library folder: {error}"));
    std::fs::write(root.join("workspace.db"), "not a database")
        .unwrap_or_else(|error| panic!("damaged database: {error}"));
    let (view, cx) = open_library_at(cx, &root, |_| {});
    let screen = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| view.library.read(cx).unavailable_screen(cx))
    };
    assert_eq!(screen(cx), Some(UnavailableScreen::CouldNotOpen));

    view.update_in(cx, |view, window, cx| {
        view.start_new_library(&crate::actions::StartNewLibrary, window, cx);
    });
    settle_library(cx);
    assert!(
        std::fs::read(root.join("workspace.db")).is_ok_and(|bytes| bytes == b"not a database"),
        "nothing moves before the person confirms"
    );
    cx.simulate_prompt_answer("Start a new Library");
    settle_library(cx);

    let date = chrono::Local::now().format("%Y-%m-%d");
    let aside = parent
        .path()
        .join(format!("Library (couldn't open {date})"));
    assert_eq!(
        std::fs::read_to_string(aside.join("workspace.db"))
            .ok()
            .as_deref(),
        Some("not a database"),
        "the old Library keeps its files beside the new one"
    );
    assert_eq!(screen(cx), None, "the new Library opened");
    assert!(view.read_with(cx, |view, cx| {
        view.library.read(cx).request_handle(cx).is_some()
    }));
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Setup);
}

/// A Library that can't be opened replaces the sidebar and every page but Settings with its
/// screen, whose Try again and Start a new Library reach the shell with nothing focused.
#[gpui::test]
fn a_library_that_cannot_open_replaces_every_page_but_settings(cx: &mut gpui::TestAppContext) {
    use desktop_ui::rendered_node;
    let (view, probe, cx) = mount(cx, Route::Skills, 0, ChromeActionProbe::new);
    view.update(cx, |view, cx| {
        view.library.update(cx, |library, cx| {
            library.switch_library("/nonexistent/Kitling/Library".into(), cx);
            library.session().clone().update(cx, |session, _| {
                let open = session.open_mut();
                open.begin_registration();
                open.registration_failed(runtime::errors::SupervisorError::LibraryUnavailable(
                    "database disk image is malformed".into(),
                ));
            });
            library.sync_gate(cx);
            cx.notify();
        });
    });
    settle(cx);
    let sidebar_item = [
        gpui::ElementId::from("primary-nav-contexts"),
        gpui::ElementId::from("sidebar-item"),
    ];
    for route in [Route::Skills, Route::Prompts, Route::Setup] {
        view.update_in(cx, |view, window, cx| view.set_route(route, window, cx));
        settle(cx);
        assert!(drawn("library-unavailable-heading", cx), "{route:?}");
        cx.update(|window, _| {
            assert_eq!(
                rendered_node(window, "library-unavailable-heading").label(),
                Some("Kitling couldn’t open your Library"),
                "{route:?}"
            );
            assert!(
                !gpui_base::test_support::snapshots(window)
                    .into_iter()
                    .any(|node| node.path().ends_with(&sidebar_item)),
                "{route:?} still shows the sidebar"
            );
        });
    }
    cx.update(Window::blur);
    click_rendered(&["retry-library-open"], cx);
    click_rendered(&["start-new-library"], cx);
    cx.update(|_, cx| {
        assert_eq!(
            *probe.read(cx).seen.borrow(),
            vec!["RefreshStatus", "StartNewLibrary"]
        );
    });
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Settings, window, cx);
    });
    settle(cx);
    assert!(
        !drawn("library-unavailable-heading", cx),
        "Settings shows over the screen"
    );
}

/// The details follow the Library's current error: a retry that fails again for another reason
/// shows the new reason, though the screen stays the same.
#[gpui::test]
fn the_unavailable_details_follow_the_current_error(cx: &mut gpui::TestAppContext) {
    use desktop_ui::rendered_node;
    let (view, _, cx) = mount(cx, Route::Skills, 0, ChromeActionProbe::new);
    let fail = |reason: &str, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |view, cx| {
            view.library.update(cx, |library, cx| {
                library.session().clone().update(cx, |session, _| {
                    let open = session.open_mut();
                    open.begin_registration();
                    open.registration_failed(runtime::errors::SupervisorError::LibraryUnavailable(
                        reason.into(),
                    ));
                });
                library.sync_gate(cx);
                cx.notify();
            });
        });
        settle(cx);
    };
    view.update(cx, |view, cx| {
        view.library.update(cx, |library, cx| {
            library.switch_library("/nonexistent/Kitling/Library".into(), cx);
        });
    });
    fail("database disk image is malformed", cx);
    click_rendered(&["library-unavailable-details-toggle"], cx);
    let detail = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            rendered_node(window, "library-unavailable-detail")
                .label()
                .unwrap_or_default()
                .to_owned()
        })
    };
    assert!(
        detail(cx).contains("database disk image is malformed"),
        "{}",
        detail(cx)
    );
    fail("unable to open database file", cx);
    let shown = detail(cx);
    assert!(
        shown.contains("unable to open database file"),
        "the details still show the earlier error: {shown}"
    );
}

/// While the Library is opening within `SLOW_OPEN`, the shell renders only a bare canvas (no
/// sidebar, no top loading banner, no spinner). Past `SLOW_OPEN`, it reveals the quiet Opening
/// screen in the same bare frame; once attached, it reveals the workspace with its items.
#[gpui::test]
fn an_opening_library_holds_bare_canvas_until_slow_open_then_reveals_workspace(
    cx: &mut gpui::TestAppContext,
) {
    use crate::features::library_unavailable::{LibraryGate, SLOW_OPEN, UnavailableScreen};
    use crate::test_harness::{TempLibrary, open_library_with, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("temp library: {error}"));
    library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("skill: {error}"));
    let mut release = None;
    let (view, cx) = open_library_with(cx, &library, |supervisor| {
        release = Some(supervisor.hold_open_for_test());
    });
    let gate = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| view.library.read(cx).library_gate(cx))
    };
    assert_eq!(gate(cx), LibraryGate::OpeningQuiet);
    assert!(drawn("library-opening-quiet", cx));
    assert!(!drawn("library-opening", cx));
    assert!(!drawn("resource-library-loading", cx));

    cx.executor().advance_clock(SLOW_OPEN);
    settle_library(cx);
    assert_eq!(
        gate(cx),
        LibraryGate::Unavailable(UnavailableScreen::Opening)
    );
    assert!(drawn("library-opening", cx));
    assert!(!drawn("library-opening-quiet", cx));
    assert!(!drawn("resource-library-loading", cx));
    cx.update(|window, _| {
        assert_eq!(
            desktop_ui::rendered_node(window, "library-opening").label(),
            Some("Opening your Library")
        );
    });

    drop(release);
    settle_library(cx);
    assert_eq!(gate(cx), LibraryGate::Workspace);
    assert!(!drawn("library-opening", cx));
    assert!(!drawn("library-opening-quiet", cx));
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .any(|node| {
                    node.label()
                        .is_some_and(|label| label.starts_with("Review, Skill"))
                }),
            "expected workspace to show Review skill after attach"
        );
    });
}

/// The sidebar's choices that coordinate several routes reach the shell as events.
#[gpui::test]
fn primary_sidebar_events_reach_the_shell(cx: &mut gpui::TestAppContext) {
    use desktop_app::workspace_selection::WorkspaceSelection;
    let (view, cx) = shell_window(cx);
    settle(cx);
    let sidebar = view.read_with(cx, |view, _| view.primary_sidebar.clone());
    let emit = |event: PrimarySidebarEvent, cx: &mut gpui::VisualTestContext| {
        sidebar.update(cx, |_, cx| cx.emit(event));
        settle(cx);
    };

    let project = "project-1".to_owned();
    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&ShowPrompts, window, cx);
    });
    emit(PrimarySidebarEvent::ShowProject(project.clone()), cx);
    let shown = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            (
                view.route(cx),
                view.library_route
                    .read(cx)
                    .model()
                    .workspace_selection
                    .clone(),
            )
        })
    };
    assert_eq!(
        shown(cx),
        (Route::Project, WorkspaceSelection::Project(project)),
        "a Project's item opens its page"
    );
    // A Project is a page, not a mode: leaving it shows the whole Library everywhere else.
    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&ShowPrompts, window, cx);
    });
    assert_eq!(
        shown(cx),
        (Route::Prompts, WorkspaceSelection::GlobalVault),
        "another destination kept the Project's scope"
    );
    view.update_in(cx, |view, window, cx| {
        view.navigate_back(&crate::actions::NavigateBack, window, cx);
    });
    settle(cx);
    assert_eq!(
        shown(cx).1,
        WorkspaceSelection::Project("project-1".into()),
        "Back returns to the Project's page"
    );

    emit(PrimarySidebarEvent::OpenHarnesses, cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.route(cx), Route::Settings);
        assert_eq!(view.settings_route.read(cx).page(), SettingsPage::Harnesses);
    });
    emit(PrimarySidebarEvent::OpenAccount, cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.route(cx), Route::Settings);
        assert_eq!(view.settings_route.read(cx).page(), SettingsPage::Account);
    });
}

/// The Settings sidebar is a cached child of the Settings view: it marks the current page, and
/// choosing a page or Back reaches the shell.
#[gpui::test]
fn settings_sidebar_shows_the_page_and_navigates(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    view.update_in(cx, |view, window, cx| {
        view.show_settings(&ShowSettings, window, cx);
    });
    settle(cx);
    let item_path = |id: &'static str| {
        [
            gpui::ElementId::from(id),
            gpui::ElementId::from("sidebar-item"),
        ]
    };
    let item = |window: &Window, id: &'static str| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.path().ends_with(&item_path(id)))
            .unwrap_or_else(|| panic!("{id} is not rendered"))
    };
    cx.update(|window, _| {
        assert_eq!(item(window, "settings-nav-general").selected(), Some(true));
        assert_eq!(item(window, "settings-nav-about").selected(), Some(false));
        assert_eq!(
            item(window, "leave-settings").label(),
            Some("Back to Skills from Settings")
        );
    });

    click_rendered(&["settings-nav-about", "sidebar-item"], cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.settings_route.read(cx).page(), SettingsPage::About);
    });
    cx.update(|window, _| {
        assert_eq!(item(window, "settings-nav-about").selected(), Some(true));
        assert_eq!(item(window, "settings-nav-general").selected(), Some(false));
    });

    click_rendered(&["leave-settings", "sidebar-item"], cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Skills);
}

#[gpui::test]
fn leaving_settings_restores_an_open_resource_and_its_details(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let detail = desktop_app::resource_test_support::test_resource_detail(
        "resource:reading",
        "revision:reading",
        "# API Design",
    );
    view.update_in(cx, |view, window, cx| {
        select_resource(view, detail.resource.id.as_str(), Some(true), cx);
        view.resource_route.update(cx, |route, cx| {
            route.replace_detail(detail.clone(), window, cx);
        });
        view.show_settings(&ShowSettings, window, cx);
    });
    settle(cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Settings);

    click_rendered(&["leave-settings", "sidebar-item"], cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.route(cx), Route::Skills);
        let selection = view.resource_route.read(cx).selection().read(cx);
        assert_eq!(
            selection
                .selected_id()
                .map(domain::identifiers::ResourceId::as_str),
            Some("resource:reading")
        );
        assert!(
            selection.inspector_visible(),
            "leaving Settings restores the open resource details"
        );
    });
}

/// The General Settings page reads the Library session directly: a watch failure shows as a
/// status line under the Library row and offers a retry.
#[gpui::test]
fn settings_general_page_shows_the_library_watch_status(cx: &mut gpui::TestAppContext) {
    use desktop_app::library_session::{LibraryWatchStatus, LibraryWatchStatusError};
    use desktop_ui::rendered_node;
    let (view, cx) = shell_window(cx);
    view.update_in(cx, |view, window, cx| {
        view.show_settings(&ShowSettings, window, cx);
    });
    settle(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    library.update(cx, |library, cx| {
        library.set_status(
            LibraryWatchStatus::Error(LibraryWatchStatusError::RegistrationFailed),
            cx,
        );
    });
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "library-status").label(),
            Some("Couldn’t refresh right now. Your existing Library is still available.")
        );
        assert_eq!(
            rendered_node(window, "settings-retry-refresh").role(),
            Some(gpui::Role::Button)
        );
    });
}

/// A Settings page taller than the window scrolls, and its column is centred in the area beside
/// the Settings navigation.
#[gpui::test]
fn settings_page_scrolls_and_centres_its_column(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Settings, 0, ShellFrame::cached);
    cx.simulate_resize(gpui::size(px(1440.), px(600.)));
    settle(cx);
    let library_bounds = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            desktop_ui::rendered_node(window, "settings-section-Library").bounds()
        })
    };
    let before = library_bounds(cx);
    let sidebar_width = desktop_ui::tokens::SIDEBAR_MEASUREMENTS.width(false);
    let content_centre = (sidebar_width + px(1440.)) / 2.;
    assert!(
        (before.center().x - content_centre).abs() <= px(1.),
        "the column is centred: {:?} vs {content_centre:?}",
        before.center().x
    );

    // The scroll region handles the wheel only while the pointer is over it.
    cx.simulate_mouse_move(before.center(), None, gpui::Modifiers::default());
    settle(cx);
    cx.simulate_event(gpui::ScrollEvent {
        position: before.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-300.))),
        ..Default::default()
    });
    settle(cx);
    let after = library_bounds(cx);
    assert!(
        after.top() < before.top(),
        "the page scrolls: {:?} then {:?}",
        before.top(),
        after.top()
    );
}

/// Every row's controls stay inside their group on Settings > General, so no button overflows
/// the panel at the default window width.
#[gpui::test]
fn settings_agents_controls_stay_inside_their_groups(cx: &mut gpui::TestAppContext) {
    let (shell, _, cx) = mount(cx, Route::Settings, 0, ShellFrame::cached);
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    shell.update(cx, |view, cx| {
        view.settings_route
            .update(cx, |route, cx| route.set_page(SettingsPage::Agents, cx));
    });
    settle(cx);
    cx.update(|window, _| {
        let group = desktop_ui::rendered_node(window, "settings-section-MCP connection").bounds();
        // Check again always shows; the snippet's copy button only when this build can
        // connect harnesses (a build without the command-line tool hides the command).
        let check_again = desktop_ui::rendered_node(window, "mcp-check-again");
        let copy = gpui_base::test_support::find(window, &[], &"mcp-snippet-copy".into());
        for (button, node) in [
            ("mcp-check-again", Some(check_again)),
            ("mcp-snippet-copy", copy),
        ]
        .into_iter()
        .filter_map(|(button, node)| node.map(|node| (button, node)))
        {
            let bounds = node.bounds();
            assert!(
                bounds.right() <= group.right(),
                "{button} ends at {:?}, past the group's edge at {:?}",
                bounds.right(),
                group.right()
            );
        }
    });
}

/// The eval budget's token and dollar fields stay inside the "Eval budget" group at the default
/// window width, beside each row's description.
#[gpui::test]
fn eval_budget_fields_stay_inside_their_group(cx: &mut gpui::TestAppContext) {
    let (shell, _, cx) = mount(cx, Route::Settings, 0, ShellFrame::cached);
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    shell.update(cx, |view, cx| {
        view.settings_route.update(cx, |route, cx| {
            let evals = route.preferences().agent_evals;
            route.set_agent_evals(
                runtime::preferences::AgentEvalSettings {
                    evals: runtime::preferences::AgentEvalPolicy::On,
                    ..evals
                },
                cx,
            );
            route.set_page(SettingsPage::Agents, cx);
        });
    });
    settle(cx);
    cx.update(|window, _| {
        let group = desktop_ui::rendered_node(window, "settings-section-Eval budget").bounds();
        for row in [
            "agent-eval-budget-run-fields",
            "agent-eval-budget-day-fields",
        ] {
            let fields = desktop_ui::rendered_node(window, row).bounds();
            assert!(
                fields.right() <= group.right(),
                "{row} ends at {:?}, past the group's edge at {:?}",
                fields.right(),
                group.right()
            );
        }
    });
}

/// Selects `resource-1`, loads its detail into the inspector, shows its source, and focuses the
/// source input.
fn open_inspector_source(view: &Entity<KitlingDesktop>, cx: &mut gpui::VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        select_resource(view, "resource-1", Some(true), cx);
        view.resource_route.update(cx, |route, cx| {
            route.replace_detail(
                desktop_app::resource_test_support::test_resource_detail(
                    "resource-1",
                    "revision:one",
                    "# Base",
                ),
                window,
                cx,
            );
            route
                .inspector_view()
                .cloned()
                .unwrap_or_else(|| panic!("a loaded detail builds the inspector"))
                .update(cx, |inspector, cx| inspector.start_editing(window, cx));
        });
    });
    settle(cx);
    view.update_in(cx, |view, window, cx| {
        let focus = inspector(view, cx)
            .read(cx)
            .content()
            .read(cx)
            .focus_handle(cx);
        focus.focus(window, cx);
    });
    settle(cx);
}

/// With the inspector inside the shell, GPUI re-renders the shell as the ancestor of the typed
/// input, but typing edits only the Resources route's session: the shell is not notified.
#[gpui::test]
fn inspector_typing_inside_the_shell_does_not_notify_it(cx: &mut gpui::TestAppContext) {
    let (view, cx) = frame_harness(Route::Skills, cx);
    open_inspector_source(&view, cx);
    // The first keystroke switches the window to keyboard input modality, which GPUI answers
    // with one whole-window refresh, so it is typed before measuring.
    cx.simulate_input("a");
    settle(cx);
    let (notifications, _subscription) = notification_counter(&view, cx);
    for text in ["b", "c", "d"] {
        cx.simulate_input(text);
        settle(cx);
    }
    view.read_with(cx, |view, cx| {
        let content = inspector(view, cx).read(cx).content().read(cx).value();
        assert_eq!(
            content.as_ref(),
            "abcd# Base",
            "the keystrokes reach the inspector"
        );
        assert_eq!(
            view.resource_route
                .read(cx)
                .edit_session()
                .map(desktop_app::resource_edit_session::ResourceEditSession::status),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Dirty),
            "the Resources route's edit session takes the edit"
        );
    });
    assert_eq!(
        notifications.get(),
        0,
        "shell notifications for three keystrokes"
    );
}

/// What a route or surface needs is built when it is first shown or opened, not before first
/// paint: a window that opens on Resources builds neither the Prompts and Contexts views, the
/// Resource editor, the inspector, nor the search palette, so the Library search is its only
/// text input. Each is built on the first visit or opening.
#[gpui::test]
fn routes_and_surfaces_are_built_on_first_use(cx: &mut gpui::TestAppContext) {
    let (view, cx) = frame_harness(Route::Skills, cx);
    let built = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            [
                view.prompt_view.is_some(),
                view.context_view.is_some(),
                view.resource_editor.is_some(),
                view.resource_route.read(cx).inspector_view().is_some(),
                view.global_search_route.read(cx).palette_built(),
            ]
        })
    };
    assert_eq!(
        built(cx),
        [false; 5],
        "the first paint of Resources builds only what Resources shows"
    );

    view.update(cx, |view, cx| {
        select_resource(view, "resource-0", Some(true), cx);
    });
    settle(cx);
    assert_eq!(
        built(cx),
        [false, false, false, true, false],
        "opening a selection's details builds the inspector"
    );

    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&ShowPrompts, window, cx);
        view.show_contexts(&crate::actions::ShowContexts, window, cx);
    });
    settle(cx);
    assert_eq!(
        built(cx),
        [true, true, false, true, false],
        "visiting Prompts and Contexts builds their views"
    );
}

/// Switching Library leaves a marketplace Open marketplace scoped Discover to, and a
/// marketplace read started for the old Library lands on nothing.
#[gpui::test]
fn switching_library_leaves_the_marketplace_and_drops_its_read(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    let picks = library.read_with(cx, |library, _| library.discover_picks().clone());
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(
            crate::routes::discover::discover_picks::tests::marketplace(1),
            Vec::new(),
            cx,
        );
    });
    assert!(picks.read_with(cx, |picks, _| picks.marketplace().is_some()));
    let started = library.read_with(cx, |library, cx| {
        library.session().read(cx).begin_operation()
    });
    assert!(library.read_with(cx, |library, cx| {
        library.session().read(cx).same_library(started)
    }));
    let scratch = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    library.update(cx, |library, cx| {
        library.switch_library(scratch.path().to_path_buf(), cx);
    });
    assert!(
        picks.read_with(cx, |picks, _| picks.marketplace().is_none()),
        "the old Library's marketplace scope is gone"
    );
    assert!(
        !library.read_with(cx, |library, cx| library
            .session()
            .read(cx)
            .same_library(started)),
        "a read for the old Library is dropped"
    );
}

/// The title bar's Back steps out of a marketplace or a detail on Discover before it leaves the
/// page, so it never strands someone there with the marketplace still open when they return.
#[gpui::test]
fn back_and_forward_move_through_discover_like_any_page(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    let picks = library.read_with(cx, |library, _| library.discover_picks().clone());
    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&crate::actions::ShowPrompts, window, cx);
        view.show_discover(&crate::actions::ShowDiscover, window, cx);
    });
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(
            crate::routes::discover::discover_picks::tests::marketplace(1),
            Vec::new(),
            cx,
        );
    });
    picks.update(cx, |picks, cx| picks.open_detail("tool-0".to_owned(), cx));
    let back = |view: &gpui::Entity<KitlingDesktop>, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.navigate_back(&crate::actions::NavigateBack, window, cx);
        });
    };
    let forward = |view: &gpui::Entity<KitlingDesktop>, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.navigate_forward(&crate::actions::NavigateForward, window, cx);
        });
    };
    back(&view, cx);
    picks.read_with(cx, |picks, _| {
        assert!(picks.marketplace().is_some() && picks.selected_key().is_none());
    });
    back(&view, cx);
    picks.read_with(cx, |picks, _| assert!(picks.marketplace().is_none()));
    view.read_with(cx, |view, cx| {
        assert_eq!(view.shell_state().read(cx).route(), Route::Discover);
    });
    back(&view, cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.shell_state().read(cx).route(), Route::Prompts);
    });
    // Forward retraces them all, which no in-page Back could offer.
    forward(&view, cx);
    forward(&view, cx);
    forward(&view, cx);
    picks.read_with(cx, |picks, _| {
        assert!(picks.marketplace().is_some());
        assert_eq!(picks.selected_key(), Some("tool-0"));
    });
    view.read_with(cx, |view, cx| {
        assert_eq!(view.shell_state().read(cx).route(), Route::Discover);
        assert!(!view.shell_state().read(cx).history().can_go_forward());
    });
}

/// Typing a search adds no steps: Back from it leaves the page, and a detail opened from it goes
/// back to the same words.
#[gpui::test]
fn a_search_adds_no_history_steps_per_keystroke(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    let picks = library.read_with(cx, |library, _| library.discover_picks().clone());
    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&crate::actions::ShowPrompts, window, cx);
        view.show_discover(&crate::actions::ShowDiscover, window, cx);
    });
    for query in ["r", "re", "rel"] {
        picks.update(cx, |picks, cx| picks.set_query(query, cx));
    }
    picks.update(cx, |picks, cx| picks.open_detail("pick-x".to_owned(), cx));
    view.update_in(cx, |view, window, cx| {
        view.navigate_back(&crate::actions::NavigateBack, window, cx);
    });
    picks.read_with(cx, |picks, _| {
        assert_eq!(picks.query(), "rel");
        assert!(picks.selected_key().is_none());
    });
    view.update_in(cx, |view, window, cx| {
        view.navigate_back(&crate::actions::NavigateBack, window, cx);
    });
    view.read_with(cx, |view, cx| {
        assert_eq!(view.shell_state().read(cx).route(), Route::Prompts);
    });
}

/// Choosing Discover again while on it returns to its list, from a marketplace or a detail.
#[gpui::test]
fn choosing_discover_again_returns_to_its_list(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    let picks = library.read_with(cx, |library, _| library.discover_picks().clone());
    view.update_in(cx, |view, window, cx| {
        view.show_discover(&crate::actions::ShowDiscover, window, cx);
    });
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(
            crate::routes::discover::discover_picks::tests::marketplace(1),
            Vec::new(),
            cx,
        );
        picks.open_detail("tool-0".to_owned(), cx);
    });
    view.update_in(cx, |view, window, cx| {
        view.show_discover(&crate::actions::ShowDiscover, window, cx);
    });
    picks.read_with(cx, |picks, _| {
        assert!(picks.marketplace().is_none() && !picks.detail_shown());
    });
}

/// The app showing Discover because it just opened a marketplace on it leaves that marketplace
/// open; only the person choosing the page returns to the list.
#[gpui::test]
fn revealing_discover_keeps_the_marketplace_it_opened(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    let picks = library.read_with(cx, |library, _| library.discover_picks().clone());
    view.update_in(cx, |view, window, cx| {
        view.show_discover(&crate::actions::ShowDiscover, window, cx);
    });
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(
            crate::routes::discover::discover_picks::tests::marketplace(1),
            Vec::new(),
            cx,
        );
    });
    view.update_in(cx, |view, window, cx| {
        view.reveal_discover(&crate::actions::RevealDiscover, window, cx);
    });
    assert!(picks.read_with(cx, |picks, _| picks.marketplace().is_some()));
}

/// A change in a Project's git is announced once, in plain words; what already waited when the
/// Library's first status arrived is not announced at all.
#[gpui::test]
fn a_change_to_commit_is_announced_once(cx: &mut gpui::TestAppContext) {
    use domain::library::{ProjectChange, ProjectChangeKind};
    use engine::read_models::{LibraryStatusReadModel, ProjectSummary};
    let (view, cx) = shell_window(cx);
    settle(cx);
    let status = |changes: Vec<ProjectChange>| {
        let mut status = LibraryStatusReadModel::empty(engine::ids::LibraryId::from_u128(1));
        status.projects = vec![ProjectSummary {
            id: "project".into(),
            name: "comfy-app".into(),
            path: "/comfy-app".into(),
            folder: engine::read_models::ProjectFolder::Present,
            needs_trust: false,
            trusted: true,
            changes_to_commit: changes,
        }];
        status
    };
    let change = |path: &str, kind| ProjectChange {
        path: path.into(),
        kind,
    };
    let take = |changes: Vec<ProjectChange>, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |view, cx| {
            crate::routes::library::library_route::LibraryRoute::mutate(
                &view.library_route,
                cx,
                |route| route.accept_status(status(changes)),
            );
            view.library
                .update(cx, |library, cx| library.take_new_changes(cx))
        })
    };
    let waiting = change(".claude/skills/review/SKILL.md", ProjectChangeKind::Changed);
    assert!(
        take(vec![waiting.clone()], cx).is_empty(),
        "what already waited"
    );
    let deleted = change(".claude/skills/deploy/SKILL.md", ProjectChangeKind::Deleted);
    let new = take(vec![waiting.clone(), deleted.clone()], cx);
    assert_eq!(new.len(), 1);
    assert_eq!(
        super::changes_to_commit_notice("comfy-app", &new),
        "deploy deleted in comfy-app. Commit it in git when you're ready."
    );
    assert!(
        take(vec![waiting, deleted], cx).is_empty(),
        "announced once"
    );
}

/// Edit on user-wide instructions in Usage opens their editor over Usage, named by the file and
/// the harnesses that read it, instead of leaving for the Library, which never lists them.
#[gpui::test]
fn usage_edits_global_instructions_in_place(cx: &mut gpui::TestAppContext) {
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let id = library
        .create_harness_instruction(
            domain::harness::HarnessId::Codex,
            "Explain changes plainly.",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_usage(&crate::actions::ShowUsage, window, cx);
    });
    crate::test_harness::settle_library(cx);
    let usage = shell.update_in(cx, |shell, window, cx| shell.usage_view(window, cx));
    usage.update(cx, |_, cx| {
        cx.emit(crate::routes::usage::usage_view::UsageViewEvent::EditResource(id.clone()));
    });
    crate::test_harness::settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.route(cx), Route::Usage, "Usage stays where it was");
        let editor = shell
            .resource_editor
            .as_ref()
            .unwrap_or_else(|| panic!("Edit opens the editor"))
            .read(cx);
        assert!(
            matches!(
                editor.intent(cx),
                Some(ResourceAuthoringIntent::Update { ref resource_id, .. }) if *resource_id == id
            ),
            "{:?}",
            editor.intent(cx)
        );
        let context = editor
            .state()
            .read(cx)
            .instruction_context
            .clone()
            .unwrap_or_else(|| panic!("the instruction editor, without the Resource fields"));
        let listed = crate::routes::library::library_projection::global_instruction_summaries_from_read_model(
            shell.library_route.read(cx).model().library_status_read_model.as_deref(),
            None,
        );
        assert_eq!(
            context.file_name,
            listed.into_iter().find(|entry| entry.id == id).map(|entry| entry.filename),
            "named as Settings lists it"
        );
        assert_eq!(context.harness, domain::harness::HarnessId::Codex);
    });
}

/// Editing user-wide instructions from Usage leaves the Library's selection alone, while the
/// editor is open and after it closes: the Library never lists them, so they must not take its
/// place.
#[gpui::test]
fn usage_instruction_edit_keeps_the_library_selection(cx: &mut gpui::TestAppContext) {
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let skill = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let instruction = library
        .create_harness_instruction(
            domain::harness::HarnessId::Codex,
            "Explain changes plainly.",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.resource_route.update(cx, |route, cx| {
            route.select(Some(skill.clone()), cx);
            route.request_detail(window, cx);
        });
    });
    crate::test_harness::settle_library(cx);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_usage(&crate::actions::ShowUsage, window, cx);
    });
    crate::test_harness::settle_library(cx);
    let usage = shell.update_in(cx, |shell, window, cx| shell.usage_view(window, cx));
    usage.update(cx, |_, cx| {
        cx.emit(
            crate::routes::usage::usage_view::UsageViewEvent::EditResource(instruction.clone()),
        );
    });
    crate::test_harness::settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        let editor = shell
            .resource_editor
            .as_ref()
            .unwrap_or_else(|| panic!("Edit opens the editor"))
            .read(cx);
        assert!(
            matches!(
                editor.intent(cx),
                Some(ResourceAuthoringIntent::Update { ref resource_id, .. }) if *resource_id == instruction
            ),
            "{:?}",
            editor.intent(cx)
        );
        assert_eq!(
            shell.resource_route.read(cx).selected_id(cx),
            Some(&skill),
            "the open editor leaves the Library's selection alone"
        );
    });
    let editor = shell.read_with(cx, |shell, _| {
        shell
            .resource_editor
            .clone()
            .unwrap_or_else(|| panic!("Edit opens the editor"))
    });
    editor.update_in(
        cx,
        crate::routes::resource_editor::editor_controller::ResourceEditorController::cancel_editor,
    );
    crate::test_harness::settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        assert!(
            shell
                .resource_editor
                .as_ref()
                .is_none_or(|editor| editor.read(cx).intent(cx).is_none()),
            "Cancel closes the unchanged editor"
        );
        assert_eq!(
            shell.resource_route.read(cx).selected_id(cx),
            Some(&skill),
            "closing the editor leaves the Library's selection alone"
        );
    });
}

/// Codex's user-wide instructions with one version per entry of `versions`, oldest first, and a
/// selected skill; the editor opened on them from Usage. Returns the Library, the instructions'
/// id, the skill's id, the shell, and the editor.
fn instruction_editor_over_usage<'a>(
    cx: &'a mut gpui::TestAppContext,
    versions: &[&str],
) -> (
    crate::test_harness::TempLibrary,
    domain::identifiers::ResourceId,
    domain::identifiers::ResourceId,
    Entity<KitlingDesktop>,
    Entity<crate::routes::resource_editor::editor_controller::ResourceEditorController>,
    &'a mut gpui::VisualTestContext,
) {
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let skill = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let (first, later) = versions
        .split_first()
        .unwrap_or_else(|| panic!("at least one version"));
    let instruction = library
        .create_harness_instruction(domain::harness::HarnessId::Codex, first)
        .unwrap_or_else(|error| panic!("{error}"));
    for content in later {
        let head = library
            .head(&instruction)
            .unwrap_or_else(|error| panic!("{error}"));
        library
            .update_skill(&instruction, "Codex instructions", content, &head)
            .unwrap_or_else(|error| panic!("{error}"));
    }
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.resource_route.update(cx, |route, cx| {
            route.select(Some(skill.clone()), cx);
            route.request_detail(window, cx);
        });
    });
    crate::test_harness::settle_library(cx);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_usage(&crate::actions::ShowUsage, window, cx);
    });
    crate::test_harness::settle_library(cx);
    let usage = shell.update_in(cx, |shell, window, cx| shell.usage_view(window, cx));
    usage.update(cx, |_, cx| {
        cx.emit(
            crate::routes::usage::usage_view::UsageViewEvent::EditResource(instruction.clone()),
        );
    });
    crate::test_harness::settle_library(cx);
    let editor = shell.read_with(cx, |shell, _| {
        shell
            .resource_editor
            .clone()
            .unwrap_or_else(|| panic!("Edit opens the editor"))
    });
    (library, instruction, skill, shell, editor, cx)
}

fn instruction_text(
    editor: &Entity<crate::routes::resource_editor::editor_controller::ResourceEditorController>,
    cx: &gpui::VisualTestContext,
) -> String {
    editor.read_with(cx, |editor, cx| {
        editor
            .state()
            .read(cx)
            .content_input()
            .read(cx)
            .value()
            .to_string()
    })
}

/// Instructions edited from Usage open in the sheet, whose header names the file and whose
/// footer holds the edit actions: the body adds no second Save or Cancel.
#[gpui::test]
fn the_instruction_sheet_has_one_save_and_one_cancel(cx: &mut gpui::TestAppContext) {
    let (_library, _instruction, _skill, _shell, _editor, cx) =
        instruction_editor_over_usage(cx, &["First rules."]);
    crate::test_harness::redraw(cx);
    let sheet = crate::test_harness::topmost_sheet(cx)
        .unwrap_or_else(|| panic!("the instructions open in a sheet"));
    let buttons = cx
        .cx
        .update_window(sheet, |_, window, _| {
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .filter(|node| node.role() == Some(gpui::Role::Button))
                .filter_map(|node| node.label().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|error| panic!("read the sheet: {error}"));
    let count = |word: &str| {
        buttons
            .iter()
            .filter(|label| label.starts_with(word))
            .count()
    };
    assert_eq!((count("Save"), count("Cancel")), (1, 1), "{buttons:?}");
}

/// Use this version in the instruction editor restores the expanded version, returns to the
/// text at the new head, and leaves Usage and the Library's selection where they were.
#[gpui::test]
fn the_instruction_editor_restores_a_version_in_place(cx: &mut gpui::TestAppContext) {
    let (library, instruction, skill, shell, editor, cx) =
        instruction_editor_over_usage(cx, &["First rules.", "Second rules."]);
    let first_digest = library
        .revision_digests(&instruction)
        .unwrap_or_else(|error| panic!("{error}"))[1]
        .clone();
    assert_eq!(instruction_text(&editor, cx), "Second rules.");
    cx.update(|_, cx| {
        assert!(
            crate::routes::resource_editor::instruction_history_button(&editor, cx).is_some(),
            "an earlier version offers Version history"
        );
    });
    editor.update_in(cx, |editor, window, cx| {
        editor.open_instruction_history(window, cx);
    });
    crate::test_harness::settle_library(cx);
    let history = editor.read_with(cx, |editor, _| editor.instruction_history.clone());
    history.read_with(cx, |history, _| {
        assert!(
            history.selected_item().is_some(),
            "the earlier version opens"
        );
        assert_eq!(history.use_blocked(), None);
    });
    history.update(cx, |_, cx| {
        cx.emit(crate::routes::resources::version_history::VersionHistoryEvent::UseVersion);
    });
    crate::test_harness::settle_library(cx);
    assert_eq!(
        library
            .revision_digests(&instruction)
            .unwrap_or_else(|error| panic!("{error}"))[0],
        first_digest,
        "the earlier version is current again"
    );
    assert_eq!(instruction_text(&editor, cx), "First rules.");
    let head = library
        .head(&instruction)
        .unwrap_or_else(|error| panic!("{error}"));
    shell.read_with(cx, |shell, cx| {
        let editor = editor.read(cx);
        assert!(
            !editor.state().read(cx).instruction_history_open,
            "back to the text"
        );
        assert!(
            matches!(
                editor.intent(cx),
                Some(ResourceAuthoringIntent::Update { ref expected_head_revision_id, .. })
                    if *expected_head_revision_id == head
            ),
            "the editor edits the new head: {:?}",
            editor.intent(cx)
        );
        assert!(editor.state().read(cx).instruction_context.is_some());
        assert_eq!(shell.route(cx), Route::Usage);
        assert_eq!(shell.resource_route.read(cx).selected_id(cx), Some(&skill));
    });
}

/// Unsaved edits block Use this version, and say why, instead of being dropped unasked.
#[gpui::test]
fn unsaved_instruction_edits_block_using_a_version(cx: &mut gpui::TestAppContext) {
    let (library, instruction, _skill, _shell, editor, cx) =
        instruction_editor_over_usage(cx, &["First rules.", "Second rules."]);
    let content = editor.read_with(cx, |editor, cx| {
        editor.state().read(cx).content_input().clone()
    });
    content.update_in(cx, |content, window, cx| {
        content.set_value("Unsaved rules.", window, cx);
    });
    crate::test_harness::settle_library(cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.open_instruction_history(window, cx);
    });
    crate::test_harness::settle_library(cx);
    let history = editor.read_with(cx, |editor, _| editor.instruction_history.clone());
    history.read_with(cx, |history, _| {
        assert_eq!(
            history.use_blocked().map(gpui::SharedString::as_str),
            Some(crate::routes::resources::version_history::RESTORE_DRAFT_PENDING)
        );
    });
    history.update(cx, |_, cx| {
        cx.emit(crate::routes::resources::version_history::VersionHistoryEvent::UseVersion);
    });
    crate::test_harness::settle_library(cx);
    assert_eq!(
        library
            .revision_count(&instruction)
            .unwrap_or_else(|error| panic!("{error}")),
        2,
        "nothing was restored"
    );
    assert_eq!(instruction_text(&editor, cx), "Unsaved rules.");
}

/// Saving instructions says so with Undo, which restores the version the save replaced.
#[gpui::test]
fn undo_takes_back_an_instruction_save(cx: &mut gpui::TestAppContext) {
    let (library, instruction, _skill, _shell, editor, cx) =
        instruction_editor_over_usage(cx, &["First rules."]);
    let first_digest = library
        .revision_digests(&instruction)
        .unwrap_or_else(|error| panic!("{error}"))[0]
        .clone();
    let content = editor.read_with(cx, |editor, cx| {
        editor.state().read(cx).content_input().clone()
    });
    content.update_in(cx, |content, window, cx| {
        content.set_value("Saved rules.", window, cx);
    });
    crate::test_harness::settle_library(cx);
    editor.update_in(cx, |editor, window, cx| editor.save_resource(window, cx));
    crate::test_harness::settle_library(cx);
    assert_eq!(
        library
            .revision_count(&instruction)
            .unwrap_or_else(|error| panic!("{error}")),
        2,
        "the save committed"
    );
    click_rendered(&["instruction-undo"], cx);
    crate::test_harness::settle_library(cx);
    let digests = library
        .revision_digests(&instruction)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(digests.len(), 3, "Undo is a new version");
    assert_eq!(
        digests[0], first_digest,
        "the version before the save is current"
    );
}

/// ⌘F finds in the page shown: on the Library it puts focus in the page's search field, as Find does
/// in a Mac app; ⌘K and the title bar keep the Library-wide palette.
#[gpui::test]
fn find_focuses_the_library_filter(cx: &mut gpui::TestAppContext) {
    let (view, cx) = crate::test_harness::root_shell_window(cx);
    settle(cx);
    // A cancelled New resource leaves its settled editor behind; ⌘F still finds the filter.
    cx.update(|window, cx| {
        view.focus_handle(cx).focus(window, cx);
        window.dispatch_action(Box::new(crate::actions::NewResource), cx);
    });
    settle(cx);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::CancelEditor), cx));
    settle(cx);
    view.read_with(cx, |view, cx| {
        assert!(
            view.resource_editor
                .as_ref()
                .is_some_and(|editor| editor.read(cx).intent(cx).is_none()),
            "Cancel settles the New resource editor"
        );
    });
    cx.update(|window, cx| {
        view.focus_handle(cx).focus(window, cx);
        window.dispatch_action(Box::new(crate::actions::FocusSearch), cx);
    });
    settle(cx);
    cx.update(|window, cx| {
        let search = view.read(cx).library_route.read(cx).model().search.clone();
        assert!(
            search.read(cx).focus_handle(cx).is_focused(window),
            "⌘F focuses the page's search field"
        );
    });
}

/// A first run with zero detected harnesses skips Sources and Agents: Continue on Tools saves
/// and goes straight to Ready (2 steps).
#[gpui::test]
fn a_first_run_with_no_harnesses_skips_sources_and_agents(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.set_step(SetupStep::Tools, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    click_rendered(&["setup-continue"], cx);
    cx.run_until_parked();
    shell.read_with(cx, |view, cx| {
        assert_eq!(view.setup_route.read(cx).step(), SetupStep::Ready);
        assert!(!view.setup_route.read(cx).session().awaiting_choices());
    });
}

/// Continue on a Mac with no AI harness saves no choice: a harness installed afterwards is
/// turned on as soon as it is detected, as Setup's "Install one now or later" promises.
#[gpui::test]
fn a_harness_installed_after_an_empty_setup_is_turned_on(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use domain::harness::HarnessId;
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.set_step(SetupStep::Tools, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    click_rendered(&["setup-continue"], cx);
    cx.run_until_parked();
    let configuration = cx.update(|_, cx| {
        desktop_app::preference_writer::load_setup(cx)
            .0
            .harness_configuration()
            .snapshot()
    });
    assert!(
        !configuration.confirmed,
        "an empty choice is not saved as one: {configuration:?}"
    );
    assert!(
        configuration.is_enabled_for_detection(HarnessId::ClaudeCode, true),
        "Claude Code installed later is on: {configuration:?}"
    );
    shell.read_with(cx, |view, cx| {
        assert!(
            !view.setup_route.read(cx).session().awaiting_choices(),
            "Continue still lets Setup go on"
        );
    });
}

/// Installs a supervisor whose detection finds Claude Code once `installed` is set, starting
/// from an unconfirmed configuration with nothing found. [`install_claude_code`] stands in for
/// installing and opening Claude Code while Kitling runs.
fn harness_appears_later(
    cx: &gpui::TestAppContext,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    desktop_app::supervisor::SupervisorHandle,
) {
    use desktop_app::supervisor::ApplicationSupervisor;
    use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};
    use std::sync::atomic::Ordering;
    let installed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    let probe = std::sync::Arc::clone(&installed);
    handle.set_harness_detector_for_test(move |host| {
        let found = probe.load(Ordering::SeqCst);
        HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: vec![DeviceHarnessState {
                harness: domain::harness::HarnessId::ClaudeCode,
                detected: found,
                enabled: found,
                active: found,
                folder: None,
                folder_from_env: None,
            }],
        }
    });
    assert!(cx.update(|app| handle.configure_harnesses(app, false, [])));
    cx.run_until_parked();
    (installed, handle)
}

/// Claude Code installed and opened now, then a detection pass.
fn install_claude_code(
    installed: &std::sync::atomic::AtomicBool,
    handle: &desktop_app::supervisor::SupervisorHandle,
    cx: &mut gpui::VisualTestContext,
) {
    installed.store(true, std::sync::atomic::Ordering::SeqCst);
    // A configuration change is what starts a detection pass in a test; unconfirmed, it still
    // turns on whatever is detected.
    assert!(cx.update(|_, app| {
        handle.configure_harnesses(app, false, [domain::harness::HarnessId::ClaudeCode])
    }));
    settle(cx);
}

/// A harness installed while Setup's first step found none takes the list's place as its card,
/// and is announced by name.
#[gpui::test]
fn a_harness_installed_during_setup_replaces_the_install_list(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use desktop_ui::rendered_node;
    let (installed, handle) = harness_appears_later(cx);
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.set_step(SetupStep::Tools, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    cx.update(|window, _| {
        rendered_node(window, "setup-install-list");
        // It offers every built-in, the skills-only ones too.
        for harness in domain::harness::HarnessId::BUILT_IN {
            rendered_node(
                window,
                gpui::SharedString::from(format!("setup-install-{}", harness.wire_value())),
            );
        }
    });

    install_claude_code(&installed, &handle, cx);
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::find(window, &[], &"setup-install-list".into()).is_none(),
            "the install list gives way"
        );
        rendered_node(window, "setup-tool-claude-code");
        let found = rendered_node(window, "setup-found");
        assert_eq!(found.role(), Some(gpui::Role::Status));
        assert_eq!(found.label(), Some("Claude Code found"));
    });
}

/// The Library says once that no AI harness gets it; when the first arrives it says which, until
/// dismissed.
#[gpui::test]
fn the_library_says_when_the_first_harness_arrives(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::harness_line::NO_HARNESS_YET;
    use desktop_ui::rendered_node;
    let (installed, handle) = harness_appears_later(cx);
    let (_, _, cx) = mount(cx, Route::Skills, 2, ShellFrame::cached);
    settle(cx);
    let line = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &"library-harness-line".into())
                .and_then(|node| node.label().map(str::to_owned))
        })
    };
    assert_eq!(line(cx).as_deref(), Some(NO_HARNESS_YET));

    install_claude_code(&installed, &handle, cx);
    assert_eq!(
        line(cx).as_deref(),
        Some("Claude Code now has your Library.")
    );
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "library-harness-line").role(),
            Some(gpui::Role::Status)
        );
    });

    click_rendered(&["library-harness-line-dismiss"], cx);
    settle(cx);
    assert_eq!(line(cx), None, "dismissed, the line is gone");
}

/// While assistive technology is active the shell draws its panes uncached
/// (`cached_unless_a11y`): GPUI builds the accessibility tree while painting, so a cached pane
/// that did not re-render would drop its nodes from the next frame's tree.
#[gpui::test]
fn panes_keep_their_accessibility_nodes_on_a_frame_they_did_not_re_render(
    cx: &mut gpui::TestAppContext,
) {
    let (_, _, cx) = mount(cx, Route::Skills, 3, ShellFrame::uncached);
    settle(cx);
    cx.update(|window, _| window.force_a11y_active_for_tests(true));
    settle(cx);
    let nodes = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            let tree = window
                .last_a11y_tree()
                .unwrap_or_else(|| panic!("no accessibility tree was built"));
            tree.nodes
                .iter()
                .map(|(id, _)| *id)
                .collect::<std::collections::BTreeSet<_>>()
        })
    };
    let first = nodes(cx);
    // The window, the sidebar's items and the collection's rows at least.
    assert!(first.len() > 10, "only {} nodes", first.len());

    // Nothing notified: only the uncached shell renders this frame.
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(nodes(cx), first);
}
