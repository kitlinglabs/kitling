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

#[gpui::test]
fn opening_settings_or_returning_to_the_window_checks_an_unreachable_account_again(
    cx: &mut gpui::TestAppContext,
) {
    use desktop_app::account::AccountSessionState;

    let host = desktop_app::host::Host::inert();
    assert_eq!(host.account_credentials.save("stored"), Ok(()));
    cx.update(|cx| host.install(cx));
    let (view, cx) = shell_window(cx);
    let account = view.read_with(cx, |view, cx| {
        view.settings_route.read(cx).account_runtime()
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let checks = std::rc::Rc::new(std::cell::Cell::new(0));
    let _observed = cx.update({
        let checks = checks.clone();
        |_, cx| {
            cx.observe(&account, move |account, cx| {
                if account.read(cx).state() == AccountSessionState::Loading {
                    checks.set(checks.get() + 1);
                }
            })
        }
    });

    view.update_in(cx, |view, window, cx| {
        view.show_settings(&ShowSettings, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(checks.get(), 1, "opening Settings");

    cx.deactivate_window();
    cx.run_until_parked();
    assert_eq!(checks.get(), 1);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert_eq!(checks.get(), 2, "returning to the window");
}

#[gpui::test]
fn escape_on_a_page_without_details_changes_no_history(cx: &mut gpui::TestAppContext) {
    use crate::actions::CloseResourceDetails;
    let (view, _, cx) = mount(cx, Route::Skills, 2, ShellFrame::cached);
    view.update_in(cx, |view, window, cx| {
        select_resource(view, "resource-0", Some(true), cx);
        view.show_prompts(&ShowPrompts, window, cx);
    });
    settle(cx);
    let history = |cx: &gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            let state = view.shell_state().read(cx);
            (
                state.history().current().clone(),
                view.resource_route.read(cx).selected_id(cx).cloned(),
            )
        })
    };
    let before = history(cx);
    assert!(before.1.is_some(), "Skills keeps its selection");

    view.update_in(cx, |view, window, cx| {
        view.close_resource_details(&CloseResourceDetails, window, cx);
    });
    assert_eq!(history(cx), before);

    view.update_in(cx, |view, window, cx| {
        view.show_skills(&ShowSkills, window, cx);
        view.close_resource_details(&CloseResourceDetails, window, cx);
    });
    assert_eq!(history(cx).1, None);
}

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

#[gpui::test]
fn a_library_status_that_has_not_arrived_is_drawn_as_loading_never_as_empty(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = shell_window(cx);
    view.update_in(cx, |view, window, cx| {
        view.show_route(Route::Instructions, window, cx);
    });
    settle(cx);
    let drawn = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let nodes = gpui_base::test_support::snapshots(window);
            [
                "primary-nav-projects-loading",
                "instructions-loading",
                "instructions-empty",
            ]
            .map(|id| {
                let id = gpui::ElementId::from(id);
                nodes.iter().any(|node| node.path().contains(&id))
            })
        })
    };
    assert_eq!(drawn(cx), [true, true, false]);

    view.update_in(cx, |view, _, cx| {
        crate::routes::library::library_route::LibraryRoute::mutate(
            &view.library_route,
            cx,
            |route| {
                route.accept_status(engine::read_models::LibraryStatusReadModel::empty(
                    engine::ids::LibraryId::from_u128(1),
                ));
            },
        );
    });
    settle(cx);
    assert_eq!(drawn(cx), [false, false, true]);
}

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

#[gpui::test]
fn the_instructions_page_shows_the_inline_editor_and_settles_on_leave(
    cx: &mut gpui::TestAppContext,
) {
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
            label.starts_with("1 line, ~") && label.ends_with(" tokens"),
            "the page counts the file's cost: {label}"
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

#[gpui::test]
fn open_in_hands_an_instruction_to_the_persons_editor_not_macos_default(
    cx: &mut gpui::TestAppContext,
) {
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
    let file_the_harness_would_read = std::path::PathBuf::from("/Users/sam/.codex/AGENTS.md");
    shell.update_in(cx, |shell, window, cx| {
        let editor = shell.resource_editor(window, cx).read(cx).state().clone();
        editor.update(cx, |state, cx| {
            let context = state
                .instruction_context
                .as_mut()
                .unwrap_or_else(|| panic!("the instruction is open"));
            context.path = Some(file_the_harness_would_read.to_string_lossy().into_owned());
            cx.notify();
        });
    });
    cx.run_until_parked();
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
    assert_eq!(
        editors.opened(),
        [(
            file_the_harness_would_read,
            OpenWith::Editor(Editor::Cursor)
        )]
    );

    cx.update(|_, cx| desktop_app::preference_writer::set_editor(Some(Editor::Xcode), cx));
    crate::test_harness::settle_library(cx);
    assert!(
        menu_item("Open in Xcode", cx).is_some(),
        "More actions names the chosen editor"
    );
}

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

/// The Library page never lists instructions, so one arriving must not deselect the file.
#[gpui::test]
fn a_library_page_arriving_while_a_file_opens_does_not_stop_it(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::library_session_controller::LibrarySessionEvent;
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let id = library
        .create_harness_instruction(domain::harness::HarnessId::Codex, "First rules.")
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_instructions(&crate::actions::ShowInstructions, window, cx);
        shell.resource_editor(window, cx).update(cx, |editor, cx| {
            editor.open_harness_instruction(domain::harness::HarnessId::Codex, id, window, cx);
        });
        shell.library.update(cx, |_, cx| {
            cx.emit(LibrarySessionEvent::ResourcePageAccepted);
        });
    });
    crate::test_harness::settle_library(cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            gpui_base::test_support::find(window, &[], &"instruction-content".into()).is_some(),
            "the page shows the file, not Loading instructions"
        );
    });
}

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

#[gpui::test]
fn each_page_keeps_its_own_search_text(cx: &mut gpui::TestAppContext) {
    use crate::actions::{NavigateBack, NavigateForward, ShowAgents, ShowUsage};
    let (view, cx) = shell_window(cx);
    let search = |view: &KitlingDesktop, cx: &gpui::App| {
        let route = view.library_route.read(cx);
        let text = route.model().search.read(cx).value().to_string();
        assert_eq!(
            route.page_request(cx).query,
            text,
            "it asks for what it shows"
        );
        text
    };
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            let write = |view: &KitlingDesktop, text: &str, window: &mut Window, cx: &mut App| {
                let search = view.library_route.read(cx).model().search.clone();
                search.update(cx, |search, cx| search.set_value(text, window, cx));
            };
            view.show_skills(&ShowSkills, window, cx);
            write(view, "review", window, cx);
            view.show_agents(&ShowAgents, window, cx);
            assert_eq!(search(view, cx), "", "Agents has a search of its own");
            write(view, "tidy", window, cx);
            view.show_project("storefront".into(), window, cx);
            assert_eq!(search(view, cx), "");
            write(view, "checkout", window, cx);
            view.show_usage(&ShowUsage, window, cx);
            view.show_skills(&ShowSkills, window, cx);
            assert_eq!(search(view, cx), "review");
            view.show_project("storefront".into(), window, cx);
            assert_eq!(search(view, cx), "checkout");

            let mut step = |back: bool| {
                if back {
                    view.navigate_back(&NavigateBack, window, cx);
                } else {
                    view.navigate_forward(&NavigateForward, window, cx);
                }
                search(view, cx)
            };
            assert_eq!(step(true), "review", "back on Skills");
            step(true);
            assert_eq!(step(true), "checkout", "back on the Project");
            assert_eq!(step(true), "tidy", "back on Agents");
            assert_eq!(step(false), "checkout", "forward again");
            view.show_agents(&ShowAgents, window, cx);
            assert_eq!(search(view, cx), "tidy");
        });
    });
}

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
    for page in SettingsPage::ALL {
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
        assert_eq!(
            model.kind_filter,
            KindFilter::Agent,
            "Clear Filters keeps the kind: it is the page, not a filter"
        );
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
    let (installed, handle) = harness_appears_later(cx);
    let (shell, probe, cx) = mount(cx, Route::Skills, 0, SetupActionProbe::new);
    shell.update_in(cx, |view, window, cx| {
        // A first run: its first step, still waiting for the choices.
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.restart_steps(false, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    // With no harness there is only Continue without a harness.
    install_claude_code(&installed, &handle, cx);
    click_debug_element("setup-skip", cx);
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(*probe.read(cx).seen.borrow(), vec!["SkipSetup"]);
    });
}

#[gpui::test]
fn setup_opened_again_is_unfinished_until_it_is_left(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use runtime::preferences::SavedSetupStep;
    let (view, cx) = shell_window(cx);
    let saved = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| desktop_app::preference_writer::load_setup(cx).0)
    };
    cx.update(|_, cx| {
        drop(desktop_app::preference_writer::change_setup(
            desktop_app::preference_writer::SetupPreferenceChange::Completed,
            cx,
        ));
    });
    view.update_in(cx, |view, window, cx| {
        view.show_setup(&crate::actions::ShowSetup, window, cx);
    });
    settle(cx);
    let reopened = saved(cx);
    assert!(reopened.is_setup_unfinished(), "{reopened:?}");
    assert_eq!(reopened.setup_step(), SavedSetupStep::Tools);
    view.update_in(cx, |view, _, cx| {
        view.setup_route
            .update(cx, |route, cx| route.set_step(SetupStep::Sources, cx));
    });
    settle(cx);
    assert_eq!(
        saved(cx).setup_step(),
        SavedSetupStep::Sources,
        "quitting here reopens here"
    );
    view.update_in(cx, KitlingDesktop::leave_setup);
    settle(cx);
    let left = saved(cx);
    assert!(left.is_completed(), "{left:?}");
    assert_eq!(left.setup_step(), SavedSetupStep::Tools);
}

/// The Setup page, which showing Setup built.
fn shown_setup(view: &KitlingDesktop) -> &Entity<crate::routes::setup::setup_view::SetupView> {
    view.setup_view
        .as_ref()
        .unwrap_or_else(|| panic!("showing Setup builds its page"))
}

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

/// Setup on its first step, awaiting the choices, with Claude Code found on this Mac.
fn setup_with_claude_code(
    cx: &mut gpui::TestAppContext,
) -> (Entity<KitlingDesktop>, &mut gpui::VisualTestContext) {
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
            route.restart_steps(false, cx);
        });
        view.set_route(Route::Setup, window, cx);
        let focus = view.setup_route.focus_handle(cx);
        focus.focus(window, cx);
    });
    settle(cx);
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    (shell, cx)
}

fn harnesses_confirmed(cx: &mut gpui::VisualTestContext) -> bool {
    cx.update(|_, cx| {
        desktop_app::preference_writer::load_setup(cx)
            .0
            .harness_configuration_confirmed
    })
}

/// Stands in for the preview an open Library would answer with.
fn show_setup_review(shell: &Entity<KitlingDesktop>, cx: &mut gpui::VisualTestContext) {
    shell.update(cx, |view, cx| {
        shown_setup(view).update(cx, |setup, cx| setup.show_review_for_test(cx));
    });
    settle(cx);
}

#[gpui::test]
fn setup_saves_nothing_while_what_will_change_cannot_be_checked(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    // No Library is open, so the check fails.
    let (shell, cx) = setup_with_claude_code(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(drawn("setup-review-failed", cx));
    cx.simulate_keystrokes("enter");
    settle(cx);
    let step = shell.read_with(cx, |view, cx| view.setup_route.read(cx).step());
    assert_eq!(step, SetupStep::Review);
    assert!(!harnesses_confirmed(cx));
}

#[gpui::test]
fn setup_turns_on_only_the_harnesses_its_review_showed(cx: &mut gpui::TestAppContext) {
    use desktop_app::supervisor::ApplicationSupervisor;
    use domain::harness::HarnessId;
    let (shell, cx) = setup_with_claude_code(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    show_setup_review(&shell, cx);
    assert!(drawn("setup-review-summary", cx));

    // Cursor is installed while the review shows: it says what that changes first.
    let handle = cx.update(|_, cx| cx.global::<ApplicationSupervisor>().handle());
    handle.set_harness_detector_for_test(|host| {
        engine::harness_catalog::HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: [HarnessId::ClaudeCode, HarnessId::Cursor]
                .map(|harness| engine::harness_catalog::DeviceHarnessState {
                    harness,
                    detected: true,
                    enabled: true,
                    active: true,
                    folder: None,
                    folder_from_env: None,
                })
                .into(),
        }
    });
    cx.update(|_, cx| handle.detect_harnesses_for_test(cx));
    settle(cx);
    assert!(
        drawn("setup-review-failed", cx),
        "the review is read again, which fails without a Library"
    );
    show_setup_review(&shell, cx);

    // Unticked after Set up was pressed, Claude Code was still agreed to.
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::ContinueSetup), cx));
    shell.update(cx, |view, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.toggle_harness(
                HarnessId::ClaudeCode,
                &[HarnessId::ClaudeCode, HarnessId::Cursor],
                cx,
            );
        });
    });
    settle(cx);
    let saved = cx.update(|_, cx| desktop_app::preference_writer::load_setup(cx).0);
    assert_eq!(
        engine::harness_catalog::harnesses_from_mask(saved.enabled_harnesses_mask),
        [HarnessId::ClaudeCode, HarnessId::Cursor]
    );
}

#[gpui::test]
fn setup_steps_continue_and_leaving_tools_confirms_the_choices(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    let (shell, cx) = setup_with_claude_code(cx);
    let step = |cx: &mut gpui::VisualTestContext| {
        shell.read_with(cx, |view, cx| view.setup_route.read(cx).step())
    };
    assert_eq!(step(cx), SetupStep::Tools);

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    settle(cx);
    assert_eq!(
        step(cx),
        SetupStep::Review,
        "what will change is shown before anything is saved"
    );
    assert!(!harnesses_confirmed(cx));
    show_setup_review(&shell, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    settle(cx);
    assert_eq!(step(cx), SetupStep::Sources);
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
    assert_eq!(step(cx), SetupStep::Review);
    click_rendered(&["setup-back"], cx);
    assert_eq!(step(cx), SetupStep::Tools);

    cx.simulate_keystrokes("cmd-enter");
    cx.run_until_parked();
    settle(cx);
    assert_eq!(step(cx), SetupStep::Review, "⌘Return still advances too");
}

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

/// Creating a collection opens its name dialog on the app's `Root` layer, which test windows
/// lack, so a navigation that creates one panics here.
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

#[gpui::test]
fn mutation_progress_bar_tracks_busy_and_hides_on_setup(cx: &mut gpui::TestAppContext) {
    let (view, cx) = frame_harness(Route::Skills, cx);
    assert!(!mutation_progress_shown(cx));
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
        assert_eq!(view.settings_route.read(cx).page(), SettingsPage::General);
    });
}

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

#[gpui::test]
fn back_steps_out_of_a_discover_marketplace_or_detail_before_the_page(
    cx: &mut gpui::TestAppContext,
) {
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

#[gpui::test]
fn a_change_to_commit_is_announced_once_and_never_one_already_waiting(
    cx: &mut gpui::TestAppContext,
) {
    use domain::library::{ProjectChange, ProjectChangeKind};
    use engine::read_models::{LibraryStatusReadModel, ProjectSummary};
    let (view, cx) = shell_window(cx);
    settle(cx);
    let status = |changes: Option<Vec<ProjectChange>>| {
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
    let take = |changes: Option<Vec<ProjectChange>>, cx: &mut gpui::VisualTestContext| {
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
    assert!(take(None, cx).is_empty(), "git was not asked yet");
    assert!(
        take(Some(vec![waiting.clone()]), cx).is_empty(),
        "what already waited"
    );
    let deleted = change(".claude/skills/deploy/SKILL.md", ProjectChangeKind::Deleted);
    let new = take(Some(vec![waiting.clone(), deleted.clone()]), cx);
    assert_eq!(new.len(), 1);
    assert_eq!(
        super::changes_to_commit_notice("comfy-app", &new),
        "deploy deleted in comfy-app. Commit it in git when you're ready."
    );
    assert!(
        take(Some(vec![waiting, deleted]), cx).is_empty(),
        "announced once"
    );
}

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

#[gpui::test]
fn a_version_history_change_redraws_only_the_windows_that_show_it(cx: &mut gpui::TestAppContext) {
    struct Unrelated(std::rc::Rc<std::cell::Cell<usize>>);
    impl gpui::Render for Unrelated {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            self.0.set(self.0.get() + 1);
            gpui::div()
        }
    }
    let (_library, _, _, _shell, editor, cx) =
        instruction_editor_over_usage(cx, &["First rules.", "Second rules."]);
    let draws = std::rc::Rc::new(std::cell::Cell::new(0));
    cx.update(|_, cx| {
        let draws = std::rc::Rc::clone(&draws);
        cx.open_window(gpui::WindowOptions::default(), |_, cx| {
            cx.new(|_| Unrelated(draws))
        })
        .unwrap_or_else(|error| panic!("{error}"));
    });
    crate::test_harness::settle_library(cx);
    let before = draws.get();
    assert!(before > 0, "the other window was drawn");

    let history = editor.read_with(cx, |editor, _| editor.instruction_history.clone());
    history.update(cx, |_, cx| cx.notify());
    crate::test_harness::settle_library(cx);
    assert_eq!(draws.get(), before);
}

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
    view.update(cx, |view, cx| {
        seed_resource_page(view, 1, cx).unwrap_or_else(|error| panic!("seeding failed: {error}"));
    });
    settle(cx);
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

#[gpui::test]
fn a_setup_reopened_on_agents_waits_for_detection(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    let step = |cx: &mut gpui::VisualTestContext| {
        shell.read_with(cx, |view, cx| view.setup_route.read(cx).step())
    };
    shell.update_in(cx, |view, window, cx| {
        // As at launch: the page is built before the first detection answers.
        desktop_app::supervisor::ApplicationSupervisor::install_for_test(cx);
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.set_step(SetupStep::Agents, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    assert_eq!(
        step(cx),
        SetupStep::Agents,
        "no harness has been looked for yet"
    );
    // The test host has no harness and no command-line tool.
    settle(cx);
    assert_eq!(step(cx), SetupStep::Ready);
}

#[gpui::test]
fn setup_continues_only_once_it_knows_which_harnesses_there_are(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    shell.update_in(cx, |view, window, cx| {
        desktop_app::supervisor::ApplicationSupervisor::install_for_test(cx);
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.set_step(SetupStep::Tools, cx);
        });
        view.set_route(Route::Setup, window, cx);
        shown_setup(view).update(cx, |setup, cx| setup.advance(window, cx));
    });
    settle(cx);
    assert!(!harnesses_confirmed(cx));
    click_rendered(&["setup-continue"], cx);
    cx.run_until_parked();
    assert!(harnesses_confirmed(cx), "none was found: Library only");
}

#[gpui::test]
fn an_empty_setup_confirms_library_only(cx: &mut gpui::TestAppContext) {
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
        configuration.confirmed && configuration.enabled_harnesses.is_empty(),
        "an empty choice is saved as Library only: {configuration:?}"
    );
    assert!(
        !configuration.is_enabled_for_detection(HarnessId::ClaudeCode, true),
        "Claude Code installed later stays off until the person turns it on: {configuration:?}"
    );
    shell.read_with(cx, |view, cx| {
        assert!(
            !view.setup_route.read(cx).session().awaiting_choices(),
            "Continue still lets Setup go on"
        );
    });
}

#[gpui::test]
fn setup_records_every_harness_it_found_as_offered(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use desktop_app::supervisor::ApplicationSupervisor;
    use domain::harness::HarnessId;
    use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(|host| {
        let configuration = host.configuration().snapshot();
        HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: [HarnessId::ClaudeCode, HarnessId::Codex]
                .into_iter()
                .map(|harness| {
                    let enabled = configuration.is_enabled_for_detection(harness, true);
                    DeviceHarnessState {
                        harness,
                        detected: true,
                        enabled,
                        active: enabled,
                        folder: None,
                        folder_from_env: None,
                    }
                })
                .collect(),
        }
    });
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    // Detection lands when the harnesses are first configured.
    assert!(cx.update(|_, app| handle.configure_harnesses(app, false, [])));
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
    // Both are found and pre-ticked; the person leaves Codex out.
    click_rendered(&["setup-tool-codex"], cx);
    settle(cx);
    click_rendered(&["setup-continue"], cx);
    cx.run_until_parked();
    settle(cx);
    show_setup_review(&shell, cx);
    click_rendered(&["setup-continue"], cx);
    cx.run_until_parked();
    let saved = cx.update(|_, cx| desktop_app::preference_writer::load_setup(cx).0);
    assert_eq!(
        (
            saved.harness_configuration_confirmed,
            engine::harness_catalog::harnesses_from_mask(saved.enabled_harnesses_mask),
            saved.offered_harnesses(),
        ),
        (
            true,
            vec![HarnessId::ClaudeCode],
            vec![HarnessId::ClaudeCode, HarnessId::Codex],
        )
    );
}

/// Installs a supervisor whose detection finds Claude Code once `installed` is set, starting
/// from an unconfirmed configuration with nothing found; Claude Code is enabled as the
/// configuration says. [`install_claude_code`] stands in for installing and opening Claude Code
/// while Kitling runs.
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
        let enabled = host
            .configuration()
            .snapshot()
            .is_enabled_for_detection(domain::harness::HarnessId::ClaudeCode, found);
        HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: vec![DeviceHarnessState {
                harness: domain::harness::HarnessId::ClaudeCode,
                detected: found,
                enabled,
                active: found && enabled,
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
    cx.update(|_, app| handle.detect_harnesses_for_test(app));
    settle(cx);
}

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
    });
    crate::test_harness::click("setup-install-more", cx);
    cx.update(|window, _| {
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

/// Setup's first step over a Mac [`harness_appears_later`] describes.
fn show_setup_tools(shell: &Entity<KitlingDesktop>, cx: &mut gpui::VisualTestContext) {
    use crate::routes::setup::setup_route::SetupStep;
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.set_step(SetupStep::Tools, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
}

#[gpui::test]
fn setups_first_step_finds_a_harness_within_seconds_and_only_while_it_shows(
    cx: &mut gpui::TestAppContext,
) {
    use crate::routes::setup::setup_view::HARNESS_LOOK;
    use std::sync::atomic::Ordering;
    let (installed, _) = harness_appears_later(cx);
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    show_setup_tools(&shell, cx);
    let look = |found: bool, cx: &mut gpui::VisualTestContext| {
        installed.store(found, Ordering::SeqCst);
        cx.executor().advance_clock(HARNESS_LOOK);
        settle(cx);
        drawn("setup-tool-claude-code", cx)
    };
    assert!(!drawn("setup-tool-claude-code", cx));
    assert!(look(true, cx), "installed while the step shows");
    // The person leaves it out; it goes and comes back.
    click_rendered(&["setup-tool-claude-code"], cx);
    settle(cx);
    assert!(!look(false, cx), "removed while the step shows");
    assert!(look(true, cx));
    let chosen = shell.read_with(cx, |view, cx| {
        view.setup_route
            .read(cx)
            .chosen_harnesses()
            .map(<[_]>::to_vec)
    });
    assert_eq!(chosen, Some(Vec::new()), "the person's choice stays");

    shell.update_in(cx, |view, window, cx| {
        view.set_route(Route::Skills, window, cx);
    });
    settle(cx);
    let detected = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| {
            cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
                .harness_availability()
                .read(cx)
                .read_model()
                .harnesses[0]
                .detected
        })
    };
    look(false, cx);
    assert!(detected(cx), "no other page looks every two seconds");
}

#[gpui::test]
fn setups_first_step_looks_again_when_the_window_becomes_active(cx: &mut gpui::TestAppContext) {
    let (installed, _) = harness_appears_later(cx);
    let (shell, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    show_setup_tools(&shell, cx);
    cx.deactivate_window();
    settle(cx);
    installed.store(true, std::sync::atomic::Ordering::SeqCst);
    cx.update(|window, _| window.activate_window());
    settle(cx);
    assert!(drawn("setup-tool-claude-code", cx));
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
    assert!(
        first.len() > 10,
        "the window, the sidebar's items and the collection's rows at least, not only {}",
        first.len()
    );

    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        nodes(cx),
        first,
        "nothing notified, so only the uncached shell rendered this frame"
    );
}

#[gpui::test]
fn setup_uses_the_chosen_version_and_undo_gives_the_folders_back(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use crate::test_harness::{
        click, drawn, install_harness_stub, open_library_at_home, settle_library,
    };
    const CLAUDE: &str = "---\nname: review\ndescription: Reviews.\n---\nMine for Claude.\n";
    const CODEX: &str = "---\nname: review\ndescription: Reviews.\n---\nMine for Codex.\n";
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|e| panic!("{e}"));
    let root = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let home = root.path().canonicalize().unwrap_or_else(|e| panic!("{e}"));
    let claude = home.join(".claude/skills/review/SKILL.md");
    let codex = home.join(".agents/skills/review/SKILL.md");
    let write = |path: &std::path::Path, text: &str| {
        let folder = path.parent().unwrap_or_else(|| panic!("a folder"));
        std::fs::create_dir_all(folder).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(path, text).unwrap_or_else(|e| panic!("{e}"));
    };
    write(&claude, CLAUDE);
    write(&codex, CODEX);
    write(&home.join(".codex/config.toml"), "");
    install_harness_stub(&home, "claude");
    install_harness_stub(&home, "codex");
    let read = |path: &std::path::Path| {
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    };

    let (view, cx) = open_library_at_home(cx, &library, &home, []);
    view.update_in(cx, |view, window, cx| {
        view.show_setup(&crate::actions::ShowSetup, window, cx);
    });
    settle_library(cx);
    // Both are found, so both are ticked.
    click("setup-continue", cx);
    settle_library(cx);
    let step = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| view.setup_route.read(cx).step())
    };
    assert_eq!(step(cx), SetupStep::Review);
    assert!(drawn("setup-review-same-name", cx));
    assert_eq!((read(&claude), read(&codex)), (CLAUDE.into(), CODEX.into()));

    click("setup-review-version-0-1", cx);
    click("setup-continue", cx);
    settle_library(cx);
    assert_eq!(step(cx), SetupStep::Sources);
    for _ in 0..4 {
        settle_library(cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(10));
    }
    assert_eq!((read(&claude), read(&codex)), (CODEX.into(), CODEX.into()));

    view.update_in(cx, |view, _, cx| {
        view.setup_route
            .update(cx, |route, cx| route.set_step(SetupStep::Ready, cx));
    });
    settle_library(cx);
    assert!(drawn("undo-setup", cx));
    click("undo-setup", cx);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer(crate::features::setup_undo::UNDO_SETUP);
    settle_library(cx);
    assert_eq!((read(&claude), read(&codex)), (CLAUDE.into(), CODEX.into()));
    assert!(!home.join(".codex/skills").exists());
    assert!(drawn("setup-undone", cx) && !drawn("undo-setup", cx));
    let saved = cx.update(|_, cx| desktop_app::preference_writer::load_setup(cx).0);
    assert_eq!(saved.enabled_harnesses_mask, 0, "Library only");
}

#[gpui::test]
fn setting_up_without_questions_forgets_the_answers_of_an_earlier_try(
    cx: &mut gpui::TestAppContext,
) {
    use crate::routes::setup::setup_route::SetupStep;
    use crate::test_harness::{
        TempLibrary, click, install_harness_stub, open_library_at_home, settle_library,
    };
    use engine::setup::{SetupChoice, SetupChosen};
    let library = TempLibrary::new().unwrap_or_else(|e| panic!("{e}"));
    let root = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let home = root.path().canonicalize().unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(home.join(".claude/skills")).unwrap_or_else(|e| panic!("{e}"));
    install_harness_stub(&home, "claude");
    let store = || {
        storage::library_store::LibraryStore::open(library.path()).unwrap_or_else(|e| panic!("{e}"))
    };
    // Answered while Codex was chosen too; Setup never finished.
    store()
        .record_setup_choices(&[SetupChoice {
            kind: domain::resource::ResourceKind::Skill,
            slug: domain::resource::slugify("review"),
            chosen: SetupChosen::Use {
                path: None,
                replaces: vec![
                    home.join(".agents/skills/review")
                        .to_string_lossy()
                        .into_owned(),
                ],
            },
        }])
        .unwrap_or_else(|e| panic!("{e}"));

    let (view, cx) = open_library_at_home(cx, &library, &home, []);
    view.update_in(cx, |view, window, cx| {
        view.show_setup(&crate::actions::ShowSetup, window, cx);
    });
    settle_library(cx);
    click("setup-continue", cx);
    settle_library(cx);
    click("setup-continue", cx);
    settle_library(cx);
    let step = view.read_with(cx, |view, cx| view.setup_route.read(cx).step());
    assert_eq!(step, SetupStep::Sources);
    let waiting = store().setup_choices().unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(waiting, []);
}

/// The note under Setup's Sources step, with `refused` the choices that can't be carried out, and
/// whether its last step names them.
fn setup_note_with_refused_choices(
    refused: &[&str],
    cx: &mut gpui::TestAppContext,
) -> (Option<String>, bool) {
    use crate::routes::setup::setup_route::SetupStep;
    use crate::test_harness::{
        TempLibrary, drawn, install_harness_stub, label_of, open_library_at_home, settle_library,
    };
    use engine::setup::{SetupChoice, SetupChosen};
    let library = TempLibrary::new().unwrap_or_else(|e| panic!("{e}"));
    let root = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let home = root.path().canonicalize().unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(home.join(".claude/skills")).unwrap_or_else(|e| panic!("{e}"));
    install_harness_stub(&home, "claude");
    let choices = refused
        .iter()
        .map(|slug| SetupChoice {
            kind: domain::resource::ResourceKind::Skill,
            slug: domain::resource::slugify(slug),
            chosen: SetupChosen::Use {
                path: None,
                replaces: Vec::new(),
            },
        })
        .collect::<Vec<_>>();
    storage::library_store::LibraryStore::open(library.path())
        .and_then(|store| store.record_refused_setup_choices(&choices))
        .unwrap_or_else(|e| panic!("{e}"));

    let (view, cx) = open_library_at_home(
        cx,
        &library,
        &home,
        [domain::harness::HarnessId::ClaudeCode],
    );
    view.update_in(cx, |view, window, cx| {
        view.show_setup(&crate::actions::ShowSetup, window, cx);
    });
    settle_library(cx);
    let show = |step: SetupStep, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, _, cx| {
            view.setup_route
                .update(cx, |route, cx| route.set_step(step, cx));
        });
        settle_library(cx);
    };
    show(SetupStep::Sources, cx);
    let note = label_of("setup-saved-note", cx);
    show(SetupStep::Ready, cx);
    (note, drawn("setup-unsettled", cx))
}

#[gpui::test]
fn setup_names_a_chosen_version_that_is_not_in_place(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_presenters::unsettled_label;
    assert_eq!(
        setup_note_with_refused_choices(&["deploy"], cx),
        (unsettled_label(&["deploy"], &[]), true)
    );
}

#[gpui::test]
fn setup_says_the_harnesses_are_set_up_once_every_choice_is_in_place(
    cx: &mut gpui::TestAppContext,
) {
    use crate::routes::setup::setup_view::CHOICES_SAVED;
    assert_eq!(
        setup_note_with_refused_choices(&[], cx),
        (Some(CHOICES_SAVED.to_owned()), false)
    );
}
