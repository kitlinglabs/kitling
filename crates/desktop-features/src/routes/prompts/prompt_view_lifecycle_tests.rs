//! Tests for `prompt_view.rs`.

use super::*;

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

/// Body edits move the editor between clean and unsaved, which its status line shows.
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

/// An edit adds Cancel and Save to the editor toolbar; Copy and the "⋯" menu stay in place.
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

/// Cancel, like the Resource editor's, throws the edit away without asking: the saved text is
/// back and nothing is unsaved. (Escape still asks first, in the window.)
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

/// Written text with no name cannot be saved, and the disabled Save says why; once named, Save
/// enables and the reason goes. Save shows its ⌘S shortcut, as the Resource editor's does.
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

/// A list row spans the whole list column, so its hover and selection fills reach both edges.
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

/// A Library with prompts "Beta" and "Alpha", showing the Prompts page.
fn open_prompts(
    cx: &mut gpui::TestAppContext,
) -> (
    crate::test_harness::TempLibrary,
    [domain::prompt_context::Prompt; 2],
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
    (library, [alpha, beta], view, cx)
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

/// Opening Prompts shows the first prompt rather than an empty pane, without moving focus.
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

/// Choosing a prompt in the list puts the cursor in its content, ready to type.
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

/// The open prompt's row says when it has unsaved edits.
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

/// With no prompt open, the editor pane offers to start one.
#[gpui::test]
fn the_empty_editor_pane_offers_a_new_prompt(cx: &mut gpui::TestAppContext) {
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
        let action = desktop_ui::rendered_node(window, "new-prompt-from-pane");
        assert_eq!(action.role(), Some(gpui::Role::Button));
        assert_eq!(action.label(), Some("New prompt"));
    });
}

/// Clicking in the list does not draw the keyboard focus ring; arrow keys do.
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

/// A saved prompt says how to use it: Claude Code's command and plain words for any other
/// harness, and, with no harness connected to Kitling, a link to Settings → Agent access.
#[gpui::test]
fn a_saved_prompt_says_how_to_use_it(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .create_prompt("Standup", "Write my standup")
        .unwrap_or_else(|error| panic!("prompt: {error}"));
    let (shell, cx) = open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_prompts(&crate::actions::ShowPrompts, window, cx);
    });
    settle_library(cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let text = |id: &'static str| {
            desktop_ui::rendered_node(window, id)
                .label()
                .map(str::to_owned)
        };
        assert_eq!(
            text("prompt-claude-command").as_deref(),
            Some("In Claude Code: /mcp__kitling__standup")
        );
        assert_eq!(
            text("prompt-plain-words").as_deref(),
            Some("In other AI harnesses: Use my Kitling prompt ‘Standup’")
        );
    });
    let link = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, "prompt-agent-access-link").bounds()
    });
    cx.simulate_click(link.center(), gpui::Modifiers::default());
    settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.route(cx), desktop_app::navigation::Route::Settings);
        assert_eq!(
            shell.settings_route.read(cx).page(),
            crate::shell::navigation::SettingsPage::Agents
        );
    });
}

/// The editor's Copy button confirms in place: it reads "Copied" for two seconds, then
/// returns to "Copy prompt".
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

/// A Library with one prompt, open in a shell showing it for editing.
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

fn reopen_shell(
    shell: &mut crate::shell::desktop_shell::KitlingDesktop,
    window: &mut Window,
    cx: &mut Context<crate::shell::desktop_shell::KitlingDesktop>,
) {
    shell
        .library
        .update(cx, |library, cx| library.open_library(window, cx));
}

/// The save committed across a re-open, and its answer says so: the baseline moves, so the next
/// save does not conflict with the save before it.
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

/// Text typed behind a save in flight is not what committed: it stays, unsaved, across a re-open.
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

/// Someone else changed the prompt first: the answer reports the conflict across a re-open, and
/// the text stays.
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

/// A save of the old Library answers after a switch: the new Library's editor is not touched.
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

/// The delete committed across a re-open: the editor leaves the prompt, rather than offer a save
/// over something that is gone.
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

/// A delete of the old Library answers after a switch: the new Library's page is not touched.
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

/// A Library with prompts "Beta" and "Alpha", showing the Prompts page in a shell, its first prompt
/// open.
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

/// The prompt that is not open, which the query store has not read yet.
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

/// The read of a chosen prompt went with the old subscription: the attach reads it again, rather
/// than leave the pane loading with a row that does nothing when clicked.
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

/// A row's Copy waiting on its prompt's read across a re-open: the read went with the old
/// subscription, so the attach reads it again and the copy still happens.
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

/// Steps the shell's history Back or Forward, as cmd-[ and cmd-] do.
fn step_history(
    shell: &Entity<crate::shell::desktop_shell::KitlingDesktop>,
    back: bool,
    cx: &mut gpui::VisualTestContext,
) {
    shell.update_in(cx, |shell, window, cx| {
        if back {
            shell.navigate_back(&crate::actions::NavigateBack, window, cx);
        } else {
            shell.navigate_forward(&crate::actions::NavigateForward, window, cx);
        }
    });
    cx.run_until_parked();
}

/// The prompt the history's current entry names, beside the one the view has open.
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

/// Back from an edited prompt keeps the draft and leaves without asking; Forward returns to it,
/// still unsaved.
#[gpui::test]
fn back_from_an_edited_prompt_keeps_the_draft(cx: &mut gpui::TestAppContext) {
    use desktop_app::navigation::Route;
    let (_library, prompt, shell, view, cx) = open_edited_prompt(cx);
    step_history(&shell, true, cx);
    assert!(!cx.has_pending_prompt(), "Back asks nothing");
    assert_eq!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        Route::Resources
    );
    view.read_with(cx, |view, cx| {
        assert_eq!(view.selected_prompt_id(), Some(&prompt.id));
        assert_eq!(view.body.read(cx).value().as_str(), "Edited");
        assert!(view.has_unsaved_changes(cx), "Back dropped the edits");
    });
    let (entry, shown) = history_and_view_prompt(&shell, &view, cx);
    assert_eq!(entry, shown, "the history and the view disagree");

    step_history(&shell, false, cx);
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

/// Back while the prompt saves keeps the save: it stays in flight and its answer moves the
/// baseline.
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

/// Back to an entry naming another prompt, while this one holds edits: the edits stay open, and
/// the history's entry names the prompt the view shows rather than the one it refused.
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
    step_history(&shell, true, cx);
    let (entry, shown) = history_and_view_prompt(&shell, &view, cx);
    assert_eq!(entry, shown, "the history and the view disagree");
    view.read_with(cx, |view, cx| {
        assert_eq!(view.selected_prompt_id(), Some(&other.id));
        assert_eq!(view.body.read(cx).value().as_str(), "Edited");
        assert_eq!(view.error, None, "Back showed a refusal");
    });
}

/// Back onto a history entry naming a prompt deleted elsewhere (another window, an agent), so
/// this view never saw it go: its read answering not found closes it, as an entry naming no
/// prompt would, without showing it or an error for it, and the entry is rewritten to what the
/// view shows.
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
        shell.show_resources(&crate::actions::ShowResources, window, cx);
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

    step_history(&shell, true, cx);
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

use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault, VerifyFaults};
use std::time::Duration;

/// Whether the element with `id` is painted in the window's next frame.
/// Whether the list draws any prompt row.
fn any_prompt_row(cx: &mut gpui::VisualTestContext) -> bool {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        !crate::test_harness::keyed_rows("prompt-row-item", window).is_empty()
    })
}

fn drawn(id: impl Into<gpui::ElementId>, cx: &mut gpui::VisualTestContext) -> bool {
    let id = id.into();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .iter()
            .any(|node| node.path().last() == Some(&id))
    })
}

/// Makes the Library's reads answer `faults` from now on, as a verify scenario does.
fn fault(faults: &[ReadFault], cx: &gpui::TestAppContext) {
    cx.update(|cx| VerifyFaults::install(cx, faults));
}

fn fault_in(faults: &[ReadFault], cx: &mut gpui::VisualTestContext) {
    cx.update(|_, cx| VerifyFaults::install(cx, faults));
}

fn page_fault(answer: FaultAnswer) -> ReadFault {
    ReadFault::content(ContentRead::PromptPage, answer)
}

/// Clicks the painted element with `id`.
fn click(id: &'static str, cx: &mut gpui::VisualTestContext) {
    let center = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, id).bounds().center()
    });
    cx.simulate_click(center, gpui::Modifiers::default());
}

/// The first read fails with nothing loaded: the error and its retry, never "No prompts yet".
#[gpui::test]
fn a_first_load_failure_is_never_an_empty_state(cx: &mut gpui::TestAppContext) {
    fault(&[page_fault(FaultAnswer::Fail)], cx);
    let (_library, _, _view, cx) = open_prompts(cx);
    assert!(
        !drawn("prompts-empty-state", cx),
        "a failed read is not empty"
    );
    cx.update(|window, _| {
        let error = desktop_ui::rendered_node(window, "prompts-load-error");
        assert_eq!(error.role(), Some(gpui::Role::Alert));
        assert!(
            error
                .label()
                .is_some_and(|label| label.starts_with("Couldn’t load prompts")),
            "{:?}",
            error.label()
        );
        let retry = desktop_ui::rendered_node(window, "prompts-retry");
        assert_eq!(retry.label(), Some("Try again"));
    });
}

/// Try again clears the error at once and shows the read running.
#[gpui::test]
fn retrying_the_prompts_clears_the_error(cx: &mut gpui::TestAppContext) {
    fault(&[page_fault(FaultAnswer::Fail)], cx);
    let (_library, _, _view, cx) = open_prompts(cx);
    assert!(drawn("prompts-load-error", cx));
    fault_in(&[page_fault(FaultAnswer::Hold)], cx);
    click("prompts-retry", cx);
    crate::test_harness::settle_library(cx);
    assert!(
        !drawn("prompts-load-error", cx),
        "retrying clears the error"
    );
    assert!(drawn("prompts-loading", cx), "and shows the read running");
}

/// A re-read that fails keeps the prompts listed and says so above them, with a retry; no
/// full-page error and no alert.
#[gpui::test]
fn a_failed_refresh_keeps_the_prompts(cx: &mut gpui::TestAppContext) {
    let (_library, _, shell, _view, cx) = open_prompts_in_shell(cx);
    assert!(any_prompt_row(cx));
    fault_in(&[page_fault(FaultAnswer::Fail)], cx);
    let library = shell.read_with(cx, |shell, cx| {
        shell.library.read(cx).session().subscription().map_or_else(
            || panic!("the Library is attached"),
            |subscription| subscription.library_id().clone(),
        )
    });
    cx.update(|_, cx| {
        cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
            .handle()
            .invalidate_prompt_queries_for_test(&library);
    });
    crate::test_harness::settle_library(cx);
    assert!(any_prompt_row(cx), "the prompts stay");
    assert!(!drawn("prompts-load-error", cx), "no full-page error");
    assert!(!drawn("prompt-list-error", cx), "no alert over the list");
    cx.update(|window, _| {
        let status = desktop_ui::rendered_node(window, "prompts-refresh-failed");
        assert_eq!(status.role(), Some(gpui::Role::Status));
        assert_eq!(status.label(), Some("Couldn’t refresh"));
        assert_eq!(
            desktop_ui::rendered_node(window, "prompts-refresh-retry").label(),
            Some("Try again")
        );
    });
}

/// Nothing that says the read failed, or that there is nothing to read, is drawn.
fn assert_quiet(cx: &mut gpui::VisualTestContext, step: usize) {
    for id in [
        "prompts-load-error",
        "prompts-refresh-failed",
        "prompt-list-error",
        "prompts-empty-state",
    ] {
        assert!(!drawn(id, cx), "{id} drawn at step {step}");
    }
}

/// A busy Library is retried quietly, with a growing pause, until the prompts load; nothing
/// says it failed, or that there are none, while it does.
#[gpui::test]
fn busy_prompts_are_retried_quietly_until_they_load(cx: &mut gpui::TestAppContext) {
    fault(&[page_fault(FaultAnswer::Busy).times(2)], cx);
    let (_library, _, _view, cx) = open_prompts(cx);
    for step in 0..20 {
        assert_quiet(cx, step);
        cx.executor().advance_clock(Duration::from_millis(100));
        crate::test_harness::settle_library(cx);
    }
    assert!(any_prompt_row(cx), "the prompts load");
}

/// A Library still busy after every quiet retry is a failure after all, with Try again.
#[gpui::test]
fn prompts_busy_past_every_retry_become_an_error(cx: &mut gpui::TestAppContext) {
    fault(&[page_fault(FaultAnswer::Busy)], cx);
    let (_library, _, _view, cx) = open_prompts(cx);
    for _ in 0..6 {
        cx.executor().advance_clock(Duration::from_secs(5));
        crate::test_harness::settle_library(cx);
    }
    assert!(drawn("prompts-load-error", cx));
    assert!(drawn("prompts-retry", cx));
}

/// A request queue too full to take the read is busy too: retried quietly, never an error.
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
    for step in 0..20 {
        assert_quiet(cx, step);
        cx.executor().advance_clock(Duration::from_millis(100));
        crate::test_harness::settle_library(cx);
    }
    view.read_with(cx, |view, _| {
        assert_eq!(view.prompts.error(), None);
        assert!(!view.prompts.is_loading(), "the read was asked again");
        assert_eq!(view.prompts.entries().len(), 1, "Alpha answered");
    });
}

/// A prompt whose read fails says so in its pane, with a way to read it again, instead of an
/// alert beside "No prompt open".
#[gpui::test]
fn a_prompt_that_fails_to_open_offers_a_retry(cx: &mut gpui::TestAppContext) {
    fault(
        &[ReadFault::content(ContentRead::Prompt, FaultAnswer::Fail)],
        cx,
    );
    let (_library, [alpha, _], view, cx) = open_prompts(cx);
    assert!(
        !drawn("prompt-pane-empty", cx),
        "a failed read is not empty"
    );
    assert!(!drawn("prompt-error", cx), "no alert beside it");
    cx.update(|window, _| {
        let error = desktop_ui::rendered_node(window, "prompt-load-error");
        assert_eq!(error.role(), Some(gpui::Role::Alert));
        assert_eq!(
            desktop_ui::rendered_node(window, "prompt-retry").label(),
            Some("Try again")
        );
    });
    fault_in(&[], cx);
    click("prompt-retry", cx);
    crate::test_harness::settle_library(cx);
    view.read_with(cx, |view, cx| {
        assert!(view.pane.is_editing(), "the retry opened it");
        assert_eq!(view.title.read(cx).value().as_str(), alpha.name);
    });
}

/// Advances the clock in 100 ms steps, checking after each that nothing says a prompt's read
/// failed.
fn advance_quietly(steps: usize, cx: &mut gpui::VisualTestContext) {
    for step in 0..steps {
        for id in ["prompt-load-error", "prompt-error"] {
            assert!(!drawn(id, cx), "{id} drawn at step {step}");
        }
        cx.executor().advance_clock(Duration::from_millis(100));
        crate::test_harness::settle_library(cx);
    }
}

/// Advances the clock past every quiet retry.
fn advance_past_every_retry(cx: &mut gpui::VisualTestContext) {
    for pause in crate::busy_backoff::BUSY_BACKOFF {
        cx.executor().advance_clock(pause);
        crate::test_harness::settle_library(cx);
    }
}

fn prompt_fault(answer: FaultAnswer) -> ReadFault {
    ReadFault::content(ContentRead::Prompt, answer)
}

/// A prompt the Library is too busy to read yet opens once it has room; nothing says it
/// failed while it waits.
#[gpui::test]
fn a_busy_prompt_opens_once_the_library_has_room(cx: &mut gpui::TestAppContext) {
    fault(&[prompt_fault(FaultAnswer::Busy).times(2)], cx);
    let (_library, [alpha, _], view, cx) = open_prompts(cx);
    advance_quietly(20, cx);
    view.read_with(cx, |view, cx| {
        assert!(view.pane.is_editing());
        assert_eq!(view.title.read(cx).value().as_str(), alpha.name);
    });
}

/// A prompt still busy after every quiet retry failed to open, with Try again.
#[gpui::test]
fn a_prompt_busy_past_every_retry_fails_to_open(cx: &mut gpui::TestAppContext) {
    fault(&[prompt_fault(FaultAnswer::Busy)], cx);
    let (_library, _, _view, cx) = open_prompts(cx);
    assert!(!drawn("prompt-load-error", cx), "busy is not yet a failure");
    advance_past_every_retry(cx);
    assert!(drawn("prompt-load-error", cx));
    assert!(drawn("prompt-retry", cx));
}

/// A row's Copy waits out a busy Library and copies once it has room.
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
    advance_quietly(20, cx);
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
        Some(chosen.content.clone())
    );
}

/// A row's Copy still busy after every quiet retry ends and says so in plain words.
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
    assert_eq!(PROMPT_COPY_FAILED, "Couldn’t copy this prompt.");
}
