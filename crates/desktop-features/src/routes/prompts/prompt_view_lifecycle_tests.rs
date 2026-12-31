//! Tests for `prompt_view.rs`.

use super::*;
use crate::test_harness::{
    HistoryStep, advance_past_every_retry, any_keyed_row, drawn, fault_in, reopen_shell,
    step_history,
};

#[gpui::test]
fn prompt_input_events_preserve_clean_hydration_and_reverted_edits(cx: &mut gpui::TestAppContext) {
    let window = cx.add_empty_window();
    let (view, body) = window.update(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        let view = cx.new(|cx| PromptView::new(&library, window, cx));
        let body = view.read(cx).body.clone();
        view.update(cx, |view, cx| {
            view.accept_prompt(
                desktop_app::content_authoring::fixtures::prompt("original"),
                window,
                cx,
            );
        });
        (view, body)
    });
    window.run_until_parked();
    window.update(|_, cx| assert!(!view.read(cx).authoring.is_dirty()));
    window.update(|window, cx| {
        body.update(cx, |body, cx| {
            body.set_value("submitted", window, cx);
            cx.emit(InputEvent::Change);
        });
    });
    window.run_until_parked();
    window.update(|_, cx| assert!(view.read(cx).authoring.is_dirty()));
    window.update(|window, cx| {
        body.update(cx, |body, cx| {
            body.set_value("original", window, cx);
            cx.emit(InputEvent::Change);
        });
    });
    window.run_until_parked();
    window.update(|_, cx| assert!(!view.read(cx).authoring.is_dirty()));
}

#[gpui::test]
fn unavailable_library_preserves_prompt_edits_when_saving(cx: &mut gpui::TestAppContext) {
    let window = cx.add_empty_window();
    window.update(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        let view = cx.new(|cx| PromptView::new(&library, window, cx));
        let (title, body) = {
            let view = view.read(cx);
            (view.title.clone(), view.body.clone())
        };
        title.update(cx, |title, cx| {
            title.set_value("Unsaved prompt", window, cx);
        });
        body.update(cx, |body, cx| body.set_value("Keep this text", window, cx));
        view.update(cx, |view, cx| {
            view.pane = PromptPane::Editing(PromptEdit::default());
            view.authoring.new_prompt();
            view.sync_authoring_inputs(cx);
            view.save(window, cx);
            assert!(view.has_unsaved_changes(cx));
            assert!(!view.lifecycle_saving());
            assert_eq!(title.read(cx).value().as_str(), "Unsaved prompt");
            assert_eq!(body.read(cx).value().as_str(), "Keep this text");
        });
    });
}

#[gpui::test]
fn body_keystrokes_track_the_prompt_save_state(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        PromptView::new(&library, window, cx)
    });
    view.update_in(cx, |view, window, cx| {
        view.accept_prompt(
            desktop_app::content_authoring::fixtures::prompt("original"),
            window,
            cx,
        );
    });
    cx.run_until_parked();
    let body = view.read_with(cx, |view, _| view.body.clone());
    let mut type_body = |text: &str| {
        body.update_in(cx, |body, window, cx| {
            body.set_value(text.to_owned(), window, cx);
            cx.emit(InputEvent::Change);
        });
        cx.run_until_parked();
        view.read_with(cx, PromptView::has_unsaved_changes)
    };
    assert!(!type_body("original"), "the loaded text is clean");
    assert!(type_body("o"), "an edit is unsaved");
    assert!(type_body("or"), "a further edit stays unsaved");
    assert!(type_body("ori"), "a further edit stays unsaved");
    assert!(!type_body("original"), "reverting is clean again");
    view.read_with(cx, |view, _| assert!(!view.authoring.is_dirty()));
}

#[gpui::test]
fn a_prompt_read_again_keeps_the_caret_and_undo_history(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        PromptView::new(&library, window, cx)
    });
    let accept = |content: &str, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            let mut prompt = desktop_app::content_authoring::fixtures::prompt("original");
            prompt.content = content.to_owned();
            view.accept_prompt(prompt, window, cx);
            view.data_root = Some(std::path::PathBuf::from("/tmp/kitling-test"));
            window.activate_window();
        });
        cx.run_until_parked();
    };
    accept("original", cx);
    let body = view.read_with(cx, |view, _| view.body.clone());
    body.update_in(cx, |body, window, cx| {
        gpui::Focusable::focus_handle(body, cx).focus(window, cx);
    });
    cx.simulate_keystrokes("right right right");
    cx.simulate_input("new ");
    let caret = body.read_with(cx, |body, _| body.cursor());
    assert_eq!(caret, 7);
    let typed = body.read_with(cx, |body, _| body.value().to_string());

    accept(&typed, cx);
    assert_eq!(body.read_with(cx, |body, _| body.cursor()), caret);
    cx.simulate_keystrokes("cmd-z");
    assert_ne!(
        body.read_with(cx, |body, _| body.value().to_string()),
        typed,
        "undo still reaches past the save"
    );
}

#[gpui::test]
fn editing_keeps_the_prompt_toolbar_actions_visible(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        PromptView::new(&library, window, cx)
    });
    view.update_in(cx, |view, window, cx| {
        view.accept_prompt(
            desktop_app::content_authoring::fixtures::prompt("original"),
            window,
            cx,
        );
        view.data_root = Some(std::path::PathBuf::from("/tmp/kitling-test"));
    });
    cx.run_until_parked();
    let visible_actions = |cx: &mut gpui::VisualTestContext, ids: &[&'static str]| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let viewport = window.viewport_size();
            ids.iter()
                .map(|id| {
                    let node = desktop_ui::rendered_node(window, *id);
                    node.visible() && node.bounds().right() <= viewport.width
                })
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        visible_actions(cx, &["copy-prompt", "prompt-more-actions"]),
        [true, true]
    );
    let body = view.read_with(cx, |view, _| view.body.clone());
    body.update_in(cx, |body, window, cx| {
        body.set_value("edited", window, cx);
        cx.emit(InputEvent::Change);
    });
    cx.run_until_parked();
    assert_eq!(
        visible_actions(
            cx,
            &[
                "cancel-prompt-changes",
                "save-prompt",
                "copy-prompt",
                "prompt-more-actions"
            ]
        ),
        [true, true, true, true]
    );
}

#[gpui::test]
fn cancel_discards_the_edit_without_asking(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        PromptView::new(&library, window, cx)
    });
    view.update_in(cx, |view, window, cx| {
        view.accept_prompt(
            desktop_app::content_authoring::fixtures::prompt("original"),
            window,
            cx,
        );
        view.data_root = Some(std::path::PathBuf::from("/tmp/kitling-test"));
    });
    let body = view.read_with(cx, |view, _| view.body.clone());
    body.update_in(cx, |body, window, cx| {
        body.set_value("edited", window, cx);
        cx.emit(InputEvent::Change);
    });
    cx.run_until_parked();
    let cancel = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, "cancel-prompt-changes")
    });
    assert_eq!(cancel.label(), Some("Cancel"));
    cx.simulate_click(cancel.bounds().center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt(), "Cancel does not ask");
    assert!(view.read_with(cx, |view, _| !view.authoring.is_dirty()));
    assert_eq!(
        body.read_with(cx, |body, _| body.value().to_string()),
        "original"
    );
}

#[gpui::test]
fn cancel_asks_before_dropping_a_new_prompt_with_text(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        PromptView::new(&library, window, cx)
    });
    view.update_in(cx, |view, window, cx| {
        view.data_root = Some(std::path::PathBuf::from("/tmp/kitling-test"));
        view.new_prompt(window, cx);
    });
    let body = view.read_with(cx, |view, _| view.body.clone());
    body.update_in(cx, |body, window, cx| {
        body.set_value("Some text", window, cx);
        cx.emit(InputEvent::Change);
    });
    cx.run_until_parked();
    let writing =
        |cx: &mut gpui::VisualTestContext| view.read_with(cx, |view, _| view.authoring.is_dirty());
    for (answer, kept) in [("Keep editing", true), ("Discard changes", false)] {
        crate::test_harness::click("cancel-prompt-changes", cx);
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "nothing else holds the text");
        assert!(writing(cx));
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        assert_eq!(writing(cx), kept, "{answer}");
    }
    // One with nothing written closes at once.
    view.update_in(cx, |view, window, cx| {
        view.new_prompt(window, cx);
        view.leave_editor(window, cx);
    });
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(!view.read_with(cx, |view, _| view.pane.is_editing()));
}

#[gpui::test]
fn a_disabled_save_explains_the_missing_name_and_shows_its_shortcut(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        PromptView::new(&library, window, cx)
    });
    view.update_in(cx, |view, window, cx| {
        view.data_root = Some(std::path::PathBuf::from("/tmp/kitling-test"));
        view.new_prompt(window, cx);
    });
    let (title, body) = view.read_with(cx, |view, _| (view.title.clone(), view.body.clone()));
    body.update_in(cx, |body, window, cx| {
        body.set_value("Some text", window, cx);
        cx.emit(InputEvent::Change);
    });
    cx.run_until_parked();
    let save = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, "save-prompt")
        })
    };
    let unnamed = save(cx);
    assert!(!view.read_with(cx, |view, _| view.authoring.can_save()));
    assert_eq!(unnamed.description(), Some("Add a name to save"));
    let width_without_shortcut = unnamed.bounds().size.width;

    title.update_in(cx, |title, window, cx| {
        title.set_value("Named", window, cx);
        cx.emit(InputEvent::Change);
    });
    cx.run_until_parked();
    let named = save(cx);
    assert!(view.read_with(cx, |view, _| view.authoring.can_save()));
    assert_eq!(named.description(), None);

    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let with_shortcut = save(cx);
    assert!(
        with_shortcut.bounds().size.width > width_without_shortcut,
        "Save carries its ⌘S hint"
    );
}

#[gpui::test]
fn prompt_rows_fill_the_list_width(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        PromptView::new(&library, window, cx)
    });
    view.update(cx, |view, _| {
        view.data_root = Some(std::path::PathBuf::from("/tmp/kitling-test"));
        view.prompts.pages_mut().accept(PromptPage {
            offset: 0,
            limit: 1,
            query: String::new(),
            total_count: 1,
            entries: vec![domain::prompt_context::PromptSummary {
                id: PromptId::try_new("prompt-1").unwrap_or_else(|error| panic!("{error}")),
                name: "Backend engineer persona".into(),
                slug: "backend-engineer-persona".into(),
                description: String::new(),
                content_format: domain::prompt_context::ContentFormat::Markdown,
                digest: "digest".into(),
                updated_at: "updated".into(),
            }],
        });
        view.project_prompt_rows();
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let list = desktop_ui::rendered_node(window, "prompt-list").bounds();
        let row = desktop_ui::rendered_node(
            window,
            crate::test_harness::nth_keyed("prompt-row-item", 0, window),
        )
        .bounds();
        assert_eq!(row.left(), list.left());
        assert_eq!(row.size.width, list.size.width);
    });
}

fn open_prompts(
    cx: &mut gpui::TestAppContext,
) -> (
    crate::test_harness::TempLibrary,
    [domain::prompt_context::Prompt; 2],
    Entity<PromptView>,
    &mut gpui::VisualTestContext,
) {
    let (library, prompts, _, view, cx) = open_prompts_in_shell(cx);
    (library, prompts, view, cx)
}

fn body_focused(view: &Entity<PromptView>, cx: &mut gpui::VisualTestContext) -> bool {
    cx.update(|window, cx| {
        view.read(cx)
            .body
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    })
}

#[gpui::test]
fn opening_prompts_shows_the_first_prompt(cx: &mut gpui::TestAppContext) {
    let (_library, [alpha, _], view, cx) = open_prompts(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.selected_prompt_id(), Some(&alpha.id));
        assert!(view.pane.is_editing());
        assert_eq!(view.title.read(cx).value().as_str(), "Alpha");
    });
    assert!(
        !body_focused(&view, cx),
        "opening the page does not take focus"
    );
}

#[gpui::test]
fn choosing_a_prompt_focuses_its_content(cx: &mut gpui::TestAppContext) {
    let (_library, [_, beta], view, cx) = open_prompts(cx);
    let row = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(
            window,
            crate::test_harness::nth_keyed("prompt-row-item", 1, window),
        )
        .bounds()
    });
    cx.simulate_click(row.center(), gpui::Modifiers::default());
    crate::test_harness::settle_library(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.selected_prompt_id(), Some(&beta.id));
        assert_eq!(view.body.read(cx).value().as_str(), "Beta content");
    });
    assert!(body_focused(&view, cx));
}

#[gpui::test]
fn an_edited_prompt_is_marked_in_the_list(cx: &mut gpui::TestAppContext) {
    let (_library, _, view, cx) = open_prompts(cx);
    let row_label = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(
                window,
                crate::test_harness::nth_keyed("prompt-row-item", 0, window),
            )
            .label()
            .map(str::to_owned)
        })
    };
    assert_eq!(row_label(cx).as_deref(), Some("Alpha"));
    let body = view.read_with(cx, |view, _| view.body.clone());
    body.update_in(cx, |body, window, cx| {
        body.set_value("Edited", window, cx);
        cx.emit(InputEvent::Change);
    });
    cx.run_until_parked();
    assert_eq!(row_label(cx).as_deref(), Some("Alpha, unsaved changes"));
}

#[gpui::test]
fn a_search_with_no_matches_still_offers_a_new_prompt(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        PromptView::new(&library, window, cx)
    });
    let query = view.update_in(cx, |view, _, _| {
        view.data_root = Some(std::path::PathBuf::from("/tmp/kitling-test"));
        view.query.clone()
    });
    query.update_in(cx, |query, window, cx| {
        query.set_value("missing", window, cx);
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let action = desktop_ui::rendered_node(window, "new-prompt");
        assert_eq!(action.role(), Some(gpui::Role::Button));
        assert_eq!(action.label(), Some("New prompt"));
    });
}

#[gpui::test]
fn the_list_focus_ring_follows_keyboard_use_only(cx: &mut gpui::TestAppContext) {
    let (_library, _, view, cx) = open_prompts(cx);
    let list = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, "prompt-list").bounds()
    });
    // Below the rows: the click focuses the list itself.
    cx.simulate_click(
        gpui::point(list.center().x, list.bottom() - gpui::px(20.)),
        gpui::Modifiers::default(),
    );
    cx.run_until_parked();
    let ring = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            let view = view.read(cx);
            assert!(
                view.list_focus_handle.is_focused(window),
                "the list has focus"
            );
            view.shows_list_focus_ring(window)
        })
    };
    assert!(!ring(cx), "a click shows no focus ring");
    desktop_ui::press(cx, "down");
    cx.run_until_parked();
    assert!(ring(cx), "keyboard navigation shows the ring");
}

#[gpui::test]
fn the_copy_button_confirms_in_place(cx: &mut gpui::TestAppContext) {
    let (_library, _, _view, cx) = open_prompts(cx);
    let label = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, "copy-prompt")
                .label()
                .map(str::to_owned)
        })
    };
    assert_eq!(label(cx).as_deref(), Some("Copy prompt"));
    let button = cx.update(|window, _| desktop_ui::rendered_node(window, "copy-prompt").bounds());
    cx.simulate_click(button.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
        Some("Alpha content".to_owned())
    );
    assert_eq!(label(cx).as_deref(), Some("Copied"));
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(label(cx).as_deref(), Some("Copy prompt"));
}

fn open_edited_prompt(
    cx: &mut gpui::TestAppContext,
) -> (
    crate::test_harness::TempLibrary,
    domain::prompt_context::Prompt,
    Entity<crate::shell::desktop_shell::KitlingDesktop>,
    Entity<PromptView>,
    &mut gpui::VisualTestContext,
) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let prompt = library
        .create_prompt("Alpha", "Alpha content")
        .unwrap_or_else(|error| panic!("prompt: {error}"));
    let (shell, cx) = open_library(cx, &library);
    let view = shell.update_in(cx, |shell, window, cx| {
        shell.show_prompts(&crate::actions::ShowPrompts, window, cx);
        shell.prompt_view(window, cx)
    });
    settle_library(cx);
    type_prompt("Edited", &view, cx);
    (library, prompt, shell, view, cx)
}

fn type_prompt(text: &str, view: &Entity<PromptView>, cx: &mut gpui::VisualTestContext) {
    let text = text.to_owned();
    view.update_in(cx, |view, window, cx| {
        view.body.update(cx, |body, cx| {
            body.set_value(text, window, cx);
            cx.emit(InputEvent::Change);
        });
    });
    cx.run_until_parked();
}

#[gpui::test]
fn a_prompt_save_answered_after_a_reopen_moves_the_baseline(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::settle_library;
    let (_library, _prompt, shell, view, cx) = open_edited_prompt(cx);
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            view.save(window, cx);
            assert!(view.lifecycle_saving(), "the save was not submitted");
        });
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.lifecycle_saving(), "the save never ended");
        assert_eq!(
            view.authoring
                .baseline()
                .map(|prompt| prompt.content.as_str()),
            Some("Edited"),
            "the committed save left the baseline stale"
        );
        assert!(!view.authoring.is_dirty());
    });

    type_prompt("Edited again", &view, cx);
    view.update_in(cx, |view, window, cx| view.save(window, cx));
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.error, None, "the next save was refused");
        assert_eq!(
            view.authoring
                .baseline()
                .map(|prompt| prompt.content.as_str()),
            Some("Edited again"),
        );
    });
}

#[gpui::test]
fn text_typed_behind_a_prompt_save_stays_dirty_after_a_reopen(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::settle_library;
    let (_library, _prompt, shell, view, cx) = open_edited_prompt(cx);
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            view.save(window, cx);
            view.body.update(cx, |body, cx| {
                body.set_value("Newer", window, cx);
                cx.emit(InputEvent::Change);
            });
        });
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, cx| {
        assert!(!view.lifecycle_saving(), "the save never ended");
        assert_eq!(
            view.authoring
                .baseline()
                .map(|prompt| prompt.content.as_str()),
            Some("Edited"),
            "the committed save left the baseline stale"
        );
        assert_eq!(view.body.read(cx).value().as_str(), "Newer");
        assert!(view.authoring.is_dirty());
    });
}

#[gpui::test]
fn a_prompt_save_refused_after_a_reopen_reports_it_and_keeps_the_text(
    cx: &mut gpui::TestAppContext,
) {
    use crate::test_harness::settle_library;
    use engine::prompts::{PromptApplication as _, PromptMutation};
    let (library, prompt, shell, view, cx) = open_edited_prompt(cx);
    let mut backend = library_backend::SqliteLibraryBackend::new(
        library.path().to_path_buf(),
        harnesses::inventory::HarnessEnvironment::for_home(library.path().join("home")),
    );
    backend
        .mutate_prompt(
            &PromptMutation::Update {
                input: domain::inputs::UpdatePromptInput {
                    id: prompt.id.clone(),
                    name: prompt.name.to_string(),
                    description: prompt.description.clone(),
                    content: "Theirs".into(),
                    content_format: prompt.content_format,
                },
                expected: engine::content::ContentPrecondition::from_prompt(&prompt),
            },
            &engine::operation::Actor::app(),
        )
        .unwrap_or_else(|error| panic!("the other write: {error}"));

    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| view.save(window, cx));
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, cx| {
        assert!(!view.lifecycle_saving(), "the save never ended");
        assert!(view.error.is_some(), "the refused save reported nothing");
        assert_eq!(view.body.read(cx).value().as_str(), "Edited");
        assert!(view.authoring.is_dirty());
    });
}

#[gpui::test]
fn a_prompt_save_answered_after_a_switch_does_not_reach_the_new_library(
    cx: &mut gpui::TestAppContext,
) {
    use crate::test_harness::{TempLibrary, settle_library};
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_library, _prompt, shell, view, cx) = open_edited_prompt(cx);
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| view.save(window, cx));
        shell.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.lifecycle_saving());
        assert_eq!(view.error, None);
        assert!(view.authoring.baseline().is_none());
        assert_eq!(view.selected_prompt_id(), None);
    });
}

#[gpui::test]
fn a_prompt_delete_answered_after_a_reopen_closes_the_editor(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::settle_library;
    let (_library, _prompt, shell, view, cx) = open_edited_prompt(cx);
    view.update_in(cx, PromptView::delete_prompt);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Delete");
    for _ in 0..2_000 {
        if view.read_with(cx, |view, _| view.pane.deleting()) {
            break;
        }
        cx.executor().tick();
    }
    assert!(
        view.read_with(cx, |view, _| view.pane.deleting()),
        "the delete was not submitted"
    );
    shell.update_in(cx, reopen_shell);
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.lifecycle_saving(), "the delete never ended");
        assert_eq!(view.error, None);
        assert_eq!(
            view.selected_prompt_id(),
            None,
            "the deleted prompt stayed open"
        );
        assert!(view.authoring.baseline().is_none());
    });
}

#[gpui::test]
fn a_prompt_delete_answered_after_a_switch_does_not_reach_the_new_library(
    cx: &mut gpui::TestAppContext,
) {
    use crate::test_harness::{TempLibrary, settle_library};
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_library, _prompt, shell, view, cx) = open_edited_prompt(cx);
    view.update_in(cx, PromptView::delete_prompt);
    cx.run_until_parked();
    cx.simulate_prompt_answer("Delete");
    for _ in 0..2_000 {
        if view.read_with(cx, |view, _| view.pane.deleting()) {
            break;
        }
        cx.executor().tick();
    }
    assert!(
        view.read_with(cx, |view, _| view.pane.deleting()),
        "the delete was not submitted"
    );
    shell.update_in(cx, |shell, window, cx| {
        shell.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.lifecycle_saving());
        assert_eq!(view.error, None);
        assert_eq!(view.selected_prompt_id(), None);
    });
}

fn open_prompts_in_shell(
    cx: &mut gpui::TestAppContext,
) -> (
    crate::test_harness::TempLibrary,
    [domain::prompt_context::Prompt; 2],
    Entity<crate::shell::desktop_shell::KitlingDesktop>,
    Entity<PromptView>,
    &mut gpui::VisualTestContext,
) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let beta = library
        .create_prompt("Beta", "Beta content")
        .unwrap_or_else(|error| panic!("prompt: {error}"));
    let alpha = library
        .create_prompt("Alpha", "Alpha content")
        .unwrap_or_else(|error| panic!("prompt: {error}"));
    let (shell, cx) = open_library(cx, &library);
    let view = shell.update_in(cx, |shell, window, cx| {
        shell.show_prompts(&crate::actions::ShowPrompts, window, cx);
        shell.prompt_view(window, cx)
    });
    settle_library(cx);
    (library, [alpha, beta], shell, view, cx)
}

fn closed_prompt(
    prompts: &[domain::prompt_context::Prompt; 2],
    view: &Entity<PromptView>,
    cx: &gpui::VisualTestContext,
) -> domain::prompt_context::Prompt {
    let open = view.read_with(cx, |view, _| view.selected_prompt_id().cloned());
    prompts
        .iter()
        .find(|prompt| Some(&prompt.id) != open.as_ref())
        .cloned()
        .unwrap_or_else(|| panic!("one prompt is closed"))
}

#[gpui::test]
fn a_prompt_read_in_flight_at_a_reopen_still_opens(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::settle_library;
    let (_library, prompts, shell, view, cx) = open_prompts_in_shell(cx);
    let chosen = closed_prompt(&prompts, &view, cx);
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            view.edit_prompt(&chosen.id, window, cx);
            assert!(
                matches!(view.pane, PromptPane::Loading(_)),
                "the read was cached"
            );
        });
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, cx| {
        assert!(view.pane.is_editing(), "the pane stayed loading");
        assert_eq!(view.selected_prompt_id(), Some(&chosen.id));
        assert_eq!(view.body.read(cx).value().as_str(), chosen.content);
    });
}

#[gpui::test]
fn a_row_copy_waiting_at_a_reopen_still_copies(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::settle_library;
    let (_library, prompts, shell, view, cx) = open_prompts_in_shell(cx);
    let chosen = closed_prompt(&prompts, &view, cx);
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("before".into())));
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            view.copy_prompt(&chosen.id, window, cx);
            assert!(view.pending_copy.is_some(), "the read was cached");
        });
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
        Some(chosen.content.clone()),
        "the re-open dropped the row's copy"
    );
    assert!(view.read_with(cx, |view, _| view.pending_copy.is_none()));
}

fn history_and_view_prompt(
    shell: &Entity<crate::shell::desktop_shell::KitlingDesktop>,
    view: &Entity<PromptView>,
    cx: &gpui::VisualTestContext,
) -> (Option<String>, Option<String>) {
    shell.read_with(cx, |shell, cx| {
        (
            shell
                .shell_state()
                .read(cx)
                .history()
                .current()
                .prompt_id
                .clone(),
            view.read(cx).navigation_state(cx).1,
        )
    })
}

#[gpui::test]
fn back_from_an_edited_prompt_keeps_the_draft(cx: &mut gpui::TestAppContext) {
    use desktop_app::navigation::Route;
    let (_library, prompt, shell, view, cx) = open_edited_prompt(cx);
    step_history(&shell, HistoryStep::Back, cx);
    assert!(!cx.has_pending_prompt(), "Back asks nothing");
    assert_eq!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        Route::Skills
    );
    view.read_with(cx, |view, cx| {
        assert_eq!(view.selected_prompt_id(), Some(&prompt.id));
        assert_eq!(view.body.read(cx).value().as_str(), "Edited");
        assert!(view.has_unsaved_changes(cx), "Back dropped the edits");
    });
    let (entry, shown) = history_and_view_prompt(&shell, &view, cx);
    assert_eq!(entry, shown, "the history and the view disagree");

    step_history(&shell, HistoryStep::Forward, cx);
    assert_eq!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        Route::Prompts
    );
    view.read_with(cx, |view, cx| {
        assert_eq!(view.selected_prompt_id(), Some(&prompt.id));
        assert_eq!(view.body.read(cx).value().as_str(), "Edited");
        assert!(view.has_unsaved_changes(cx));
        assert_eq!(view.error, None);
    });
    let (entry, shown) = history_and_view_prompt(&shell, &view, cx);
    assert_eq!(entry, shown, "the history and the view disagree");
}

#[gpui::test]
fn back_during_a_prompt_save_keeps_the_save(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::settle_library;
    let (_library, _prompt, shell, view, cx) = open_edited_prompt(cx);
    view.update_in(cx, |view, window, cx| {
        view.save(window, cx);
        assert!(view.lifecycle_saving(), "the save was not submitted");
    });
    shell.update_in(cx, |shell, window, cx| {
        shell.navigate_back(&crate::actions::NavigateBack, window, cx);
    });
    assert!(
        view.read_with(cx, |view, _| view.lifecycle_saving()),
        "Back ended the save while it was in flight"
    );
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.lifecycle_saving(), "the save never ended");
        assert_eq!(
            view.authoring
                .baseline()
                .map(|prompt| prompt.content.as_str()),
            Some("Edited"),
            "the save's answer was dropped"
        );
        assert!(!view.authoring.is_dirty());
    });
}

#[gpui::test]
fn back_to_another_prompt_over_a_draft_keeps_history_and_view_together(
    cx: &mut gpui::TestAppContext,
) {
    let (_library, prompts, shell, view, cx) = open_prompts_in_shell(cx);
    let other = closed_prompt(&prompts, &view, cx);
    shell.update_in(cx, |shell, window, cx| {
        shell.open_global_search_target(
            crate::routes::search::global_search_route::GlobalSearchTarget::Prompt(
                other.id.clone(),
            ),
            window,
            cx,
        );
    });
    crate::test_harness::settle_library(cx);
    type_prompt("Edited", &view, cx);
    step_history(&shell, HistoryStep::Back, cx);
    let (entry, shown) = history_and_view_prompt(&shell, &view, cx);
    assert_eq!(entry, shown, "the history and the view disagree");
    view.read_with(cx, |view, cx| {
        assert_eq!(view.selected_prompt_id(), Some(&other.id));
        assert_eq!(view.body.read(cx).value().as_str(), "Edited");
        assert_eq!(view.error, None, "Back showed a refusal");
    });
}

#[gpui::test]
fn history_never_reopens_a_prompt_deleted_elsewhere(cx: &mut gpui::TestAppContext) {
    use engine::prompts::{PromptApplication as _, PromptMutation, PromptMutationOutcome};
    let (library, prompts, shell, view, cx) = open_prompts_in_shell(cx);
    let other = closed_prompt(&prompts, &view, cx);
    // History: Prompts with the first open, Prompts with `other` open, Library.
    shell.update_in(cx, |shell, window, cx| {
        shell.open_global_search_target(
            crate::routes::search::global_search_route::GlobalSearchTarget::Prompt(
                other.id.clone(),
            ),
            window,
            cx,
        );
    });
    crate::test_harness::settle_library(cx);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_skills(&crate::actions::ShowSkills, window, cx);
    });
    crate::test_harness::settle_library(cx);
    // Deleted through the Library itself, as an agent would: this window is never told.
    let deleted = library_backend::SqliteLibraryBackend::new(
        library.path().to_path_buf(),
        harnesses::inventory::HarnessEnvironment::for_home(library.path().join("home")),
    )
    .mutate_prompt(
        &PromptMutation::Delete {
            id: other.id.clone(),
            expected: engine::content::ContentPrecondition::from_prompt(&other),
        },
        &engine::operation::Actor::app(),
    );
    assert!(
        matches!(deleted, Ok(PromptMutationOutcome::Deleted)),
        "{deleted:?}"
    );

    step_history(&shell, HistoryStep::Back, cx);
    crate::test_harness::settle_library(cx);

    assert_eq!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        desktop_app::navigation::Route::Prompts
    );
    view.read_with(cx, |view, _| {
        assert_ne!(
            view.selected_prompt_id(),
            Some(&other.id),
            "Back reopened the prompt deleted elsewhere"
        );
        assert!(
            !matches!(view.pane, PromptPane::LoadFailed { .. }),
            "an error is shown for it"
        );
        assert!(
            view.prompts
                .entries()
                .iter()
                .all(|prompt| prompt.id != other.id),
            "the deleted prompt is listed"
        );
    });
    let (entry, shown) = history_and_view_prompt(&shell, &view, cx);
    assert_eq!(entry, shown, "the history and the view disagree");
}

// The page's read states (docs/testing.md, "Routes that read data"), with the Library's reads
// faulted as a verify scenario faults them.

use crate::routes::route_state_tests::{
    ItemStates, ListStates, OpenRoute, item_state_tests, list_state_tests,
};
use crate::shell::desktop_shell::KitlingDesktop;
use desktop_app::supervisor::SupervisorHandle;
use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault};

fn open_route(cx: &mut gpui::TestAppContext) -> OpenRoute<'_> {
    let (library, _, shell, _, cx) = open_prompts_in_shell(cx);
    (library, shell, cx)
}

const LIST: ListStates = ListStates {
    open: open_route,
    page_fault: |answer| ReadFault::content(ContentRead::PromptPage, answer),
    invalidate: SupervisorHandle::invalidate_prompt_queries_for_test,
    rows_drawn: |cx| any_keyed_row("prompt-row-item", cx),
    empty: "prompts-empty-state",
    loading: "prompts-loading",
    load_error: "prompts-load-error",
    load_error_title: "Couldn’t load prompts",
    retry: "prompts-retry",
    refresh_failed: "prompts-refresh-failed",
    refresh_retry: "prompts-refresh-retry",
    alerts: &["prompt-list-error"],
};

list_state_tests!(LIST);

const ITEM: ItemStates = ItemStates {
    open: open_route,
    read: ContentRead::Prompt,
    is_open: |shell, cx| {
        let view = shell.update_in(cx, KitlingDesktop::prompt_view);
        view.read_with(cx, |view, cx| {
            view.pane.is_editing() && view.title.read(cx).value().as_str() == "Alpha"
        })
    },
    waiting: "prompt-pane-empty",
    load_error: "prompt-load-error",
    retry: "prompt-retry",
    alerts: &["prompt-error"],
};

item_state_tests!(ITEM);

#[gpui::test]
fn a_full_prompt_queue_is_retried_quietly(cx: &mut gpui::TestAppContext) {
    let (_library, _, view, cx) = open_prompts(cx);
    view.update(cx, |view, cx| {
        let handle = view
            .prompts
            .request_handle()
            .cloned()
            .unwrap_or_else(|| panic!("the Library is attached"));
        // Fills the queue with reads that nothing has run yet.
        for index in 0.. {
            let id = PromptId::try_new(format!("queued-{index}"))
                .unwrap_or_else(|error| panic!("{error}"));
            if !handle.request_prompt_detail(&id) {
                break;
            }
        }
        let update = view.prompts.refresh("Alpha".to_owned());
        view.prompts_changed(update, cx);
    });
    LIST.retries_quietly(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.prompts.error(), None);
        assert!(!view.prompts.is_loading(), "the read was asked again");
        assert_eq!(view.prompts.entries().len(), 1, "Alpha answered");
    });
}

#[gpui::test]
fn saving_while_the_library_reopens_says_so_and_keeps_the_edit(cx: &mut gpui::TestAppContext) {
    let (_library, prompts, shell, view, cx) = open_prompts_in_shell(cx);
    let chosen = closed_prompt(&prompts, &view, cx);
    view.update_in(cx, |view, window, cx| {
        view.accept_prompt(chosen.clone(), window, cx);
    });
    cx.run_until_parked();
    shell.update_in(cx, reopen_shell);
    view.update_in(cx, |view, window, cx| {
        assert!(
            view.prompts.request_handle().is_none(),
            "the Library is still attached"
        );
        view.save(window, cx);
        assert_eq!(view.error, None, "there is nothing to save yet");
        view.body.update(cx, |body, cx| {
            body.set_value("Edited", window, cx);
        });
        view.save(window, cx);
        assert_eq!(
            view.error,
            Some(crate::presenters::LIBRARY_REOPENING.into())
        );
        assert!(view.authoring.is_dirty());
    });
    crate::test_harness::settle_library(cx);
}

fn prompt_fault(answer: FaultAnswer) -> ReadFault {
    ReadFault::content(ContentRead::Prompt, answer)
}

#[gpui::test]
fn a_busy_row_copy_copies_once_the_library_has_room(cx: &mut gpui::TestAppContext) {
    let (_library, prompts, _shell, view, cx) = open_prompts_in_shell(cx);
    let chosen = closed_prompt(&prompts, &view, cx);
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("before".into())));
    fault_in(&[prompt_fault(FaultAnswer::Busy).times(2)], cx);
    view.update_in(cx, |view, window, cx| {
        view.copy_prompt(&chosen.id, window, cx);
    });
    crate::test_harness::settle_library(cx);
    ITEM.retries_quietly(cx);
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
        Some(chosen.content.clone())
    );
}

#[gpui::test]
fn a_row_copy_busy_past_every_retry_fails_in_plain_words(cx: &mut gpui::TestAppContext) {
    let (_library, prompts, _shell, view, cx) = open_prompts_in_shell(cx);
    let chosen = closed_prompt(&prompts, &view, cx);
    fault_in(&[prompt_fault(FaultAnswer::Busy)], cx);
    view.update_in(cx, |view, window, cx| {
        view.copy_prompt(&chosen.id, window, cx);
    });
    crate::test_harness::settle_library(cx);
    assert!(!drawn("prompt-error", cx), "busy is not yet a failure");
    advance_past_every_retry(cx);
    view.read_with(cx, |view, _| {
        assert!(view.pending_copy.is_none(), "the copy ended");
        assert_eq!(view.error.clone(), Some(PROMPT_COPY_FAILED.into()));
    });
}

/// The More actions button opens its menu on mouse down, with no click handler.
#[gpui::test]
fn assistive_technology_can_press_a_menu_button(cx: &mut gpui::TestAppContext) {
    let (_library, _, _view, cx) = open_prompts(cx);
    cx.update(|window, cx| {
        window.force_a11y_active_for_tests(true);
        window.draw(cx).clear(cx);
        let tree = window
            .last_a11y_tree()
            .unwrap_or_else(|| panic!("no accessibility tree"));
        let (_, more) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("More actions"))
            .unwrap_or_else(|| panic!("no More actions button"));
        assert!(more.supports_action(gpui::AccessibleAction::Click));
    });
}
