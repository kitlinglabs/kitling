//! The leave gate around the resource editor: every way off a Settings instruction page asks
//! about unsaved changes first, a navigation the discard prompt holds continues only after
//! Discard, and an open edit is never silently replaced.

use super::*;
use crate::actions::{NavigateBack, ShowResources, ShowSettings};
use crate::routes::resource_editor::editor_controller::ResourceEditorController;
use crate::routes::resource_editor::state::{EditorDraft, ResourceEditorState};
use crate::shell::navigation::SettingsPage;
use domain::harness::HarnessId;
use domain::resource::ResourceKind;

fn editor(
    view: &Entity<KitlingDesktop>,
    cx: &mut VisualTestContext,
) -> Entity<ResourceEditorController> {
    view.update_in(cx, KitlingDesktop::resource_editor)
}

fn editor_state(
    view: &Entity<KitlingDesktop>,
    cx: &mut VisualTestContext,
) -> Entity<ResourceEditorState> {
    editor(view, cx).read_with(cx, |editor, _| editor.state().clone())
}

fn type_content(view: &Entity<KitlingDesktop>, content: &str, cx: &mut VisualTestContext) {
    let state = editor_state(view, cx);
    state.update_in(cx, |state, window, cx| {
        let draft = EditorDraft {
            content: content.to_owned(),
            ..state.current_draft(cx)
        };
        state.set_values(&draft, window, cx);
        state.input_changed(cx);
    });
}

fn content(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) -> String {
    let state = editor_state(view, cx);
    state.read_with(cx, |state, cx| state.current_draft(cx).content)
}

fn editor_open(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) -> bool {
    editor(view, cx).read_with(cx, |editor, cx| editor.intent(cx).is_some())
}

fn route(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> Route {
    view.read_with(cx, KitlingDesktop::route)
}

fn settings_page(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> SettingsPage {
    view.read_with(cx, |view, cx| view.settings_route.read(cx).page())
}

fn instruction_target(
    view: &Entity<KitlingDesktop>,
    cx: &VisualTestContext,
) -> Option<crate::routes::settings::settings_route::HarnessInstruction> {
    view.read_with(cx, |view, cx| {
        view.settings_route.read(cx).instruction_target().cloned()
    })
}

/// Starts a new Codex instruction on the Settings Harnesses page.
fn start_instruction(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    let editor = editor(view, cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.add_harness_instruction(HarnessId::Codex, window, cx);
    });
    settle_library(cx);
}

/// Settings, reached from Resources, on the Harnesses page with a new Codex instruction that
/// has unsaved text.
fn open_dirty_instruction(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.show_settings(&ShowSettings, window, cx);
        view.set_settings_page(SettingsPage::Harnesses, window, cx);
    });
    start_instruction(view, cx);
    type_content(view, "Explain changes plainly.", cx);
    settle_library(cx);
    assert!(instruction_target(view, cx).is_some());
    assert!(editor_open(view, cx));
}

/// How many notices the window shows.
fn notice_count(cx: &mut VisualTestContext) -> usize {
    cx.update(|window, cx| {
        gpui_component::Root::read(window, cx)
            .notification
            .read(cx)
            .notifications()
            .len()
    })
}

/// Asks to leave the dirty instruction page with `leave`, then answers the prompt.
fn leave_and_answer(
    view: &Entity<KitlingDesktop>,
    answer: &str,
    leave: impl FnOnce(&mut KitlingDesktop, &mut Window, &mut Context<KitlingDesktop>),
    cx: &mut VisualTestContext,
) {
    view.update_in(cx, leave);
    cx.run_until_parked();
    assert!(cx.has_pending_prompt(), "leaving asks about the edit");
    cx.simulate_prompt_answer(answer);
    settle_library(cx);
}

/// Back to the Harnesses list through the page's own Back button.
fn leave_instruction(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    let editor = editor(view, cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.leave_harness_instruction(window, cx);
    });
    cx.run_until_parked();
}

/// A route shortcut (cmd-1) on a dirty instruction page asks first. Keep editing stays on the
/// page with the edit; Discard closes the editor and then shows the route.
#[gpui::test]
fn a_route_shortcut_on_a_dirty_instruction_page_passes_the_leave_gate(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);

        view.update_in(cx, |view, window, cx| {
            view.show_resources(&ShowResources, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "leaving asks about the edit");
        assert_eq!(route(&view, cx), Route::Settings);
        cx.simulate_prompt_answer("Keep editing");
        settle_library(cx);
        assert_eq!(route(&view, cx), Route::Settings);
        assert!(instruction_target(&view, cx).is_some());
        assert!(editor_open(&view, cx));

        view.update_in(cx, |view, window, cx| {
            view.show_resources(&ShowResources, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "leaving asks again");
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert_eq!(
            route(&view, cx),
            Route::Resources,
            "the held route change resumes"
        );
        assert!(!editor_open(&view, cx), "no editor is left without a page");
        assert!(instruction_target(&view, cx).is_none());
        Ok(())
    })());
}

/// Back held by the discard prompt resumes after Discard, as a page change does.
#[gpui::test]
fn back_held_by_the_discard_prompt_resumes_after_discard(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);

        view.update_in(cx, |view, window, cx| {
            view.navigate_back(&NavigateBack, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "Back asks about the edit");
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert!(!editor_open(&view, cx));
        assert_eq!(
            settings_page(&view, cx),
            SettingsPage::General,
            "Back stepped to the page before Harnesses"
        );
        Ok(())
    })());
}

/// A page change pressed while the instruction saves is refused with a notice and no prompt,
/// and nothing runs it once the save closes the editor.
#[gpui::test]
fn a_navigation_during_a_save_is_refused(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);
        let state = editor_state(&view, cx);
        state.update(cx, |state, cx| {
            let draft = state.current_draft(cx);
            assert!(
                state
                    .begin_save(&draft, domain::resource::InvocationPolicy::default(), None)
                    .is_ok()
            );
        });

        let notices = notice_count(cx);
        view.update_in(cx, |view, window, cx| {
            view.set_settings_page(SettingsPage::About, window, cx);
        });
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt(), "a save in flight shows no prompt");
        assert_eq!(notice_count(cx), notices + 1, "the refusal says why");
        // The save commits and closes the instruction editor, as an instruction save does.
        let editor = editor(&view, cx);
        editor.update(cx, |editor, cx| editor.clear_editor(cx));
        settle_library(cx);
        assert_eq!(
            settings_page(&view, cx),
            SettingsPage::Harnesses,
            "the refused page change did not run"
        );
        Ok(())
    })());
}

/// A discard refused because the Library is busy keeps the editor and its page, opens nothing
/// it held, and ends: leaving again asks again.
#[gpui::test]
fn a_refused_discard_drops_the_instruction_it_held(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let other_id = library.create_skill("Other", "# Other")?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.show_settings(&ShowSettings, window, cx);
            view.set_settings_page(SettingsPage::Harnesses, window, cx);
            view.settings_route.update(cx, |route, cx| {
                route.start_new_instruction(HarnessId::Codex, cx);
            });
            view.resource_route.update(cx, |route, cx| {
                route.select(Some(resource_id.clone()), cx);
                route.request_detail(window, cx);
            });
        });
        settle_library(cx);
        let editor = editor(&view, cx);
        editor.update_in(cx, |editor, window, cx| {
            assert!(editor.open_resource_editor(false, window, cx));
        });
        settle_library(cx);
        type_content(&view, "# Edited", cx);

        editor.update_in(cx, |editor, window, cx| {
            editor.open_harness_instruction(HarnessId::Codex, other_id.clone(), window, cx);
        });
        cx.run_until_parked();
        assert!(
            cx.has_pending_prompt(),
            "opening another instruction asks first"
        );
        view.update_in(cx, |view, window, cx| {
            view.library
                .update(cx, |library, cx| library.open_library(window, cx));
        });
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert!(
            editor_open(&view, cx),
            "the busy Library refused the discard"
        );

        assert_eq!(
            instruction_target(&view, cx),
            Some((None, HarnessId::Codex)),
            "the held instruction did not open"
        );
        leave_instruction(&view, cx);
        assert!(
            cx.has_pending_prompt(),
            "the refused discard ended, so leaving asks again"
        );
        cx.simulate_prompt_answer("Keep editing");
        settle_library(cx);
        Ok(())
    })());
}

/// Edit, chosen again while the sheet holds unsaved text, keeps that text.
#[gpui::test]
fn an_open_edit_is_not_replaced_by_another_edit(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.resource_route.update(cx, |route, cx| {
                route.select(Some(resource_id.clone()), cx);
                route.request_detail(window, cx);
            });
        });
        settle_library(cx);
        let editor = editor(&view, cx);
        editor.update_in(cx, |editor, window, cx| {
            assert!(editor.open_resource_editor(false, window, cx));
        });
        settle_library(cx);
        type_content(&view, "# Edited", cx);

        editor.update_in(cx, ResourceEditorController::edit_resource);
        settle_library(cx);
        assert_eq!(content(&view, cx), "# Edited", "the open edit was kept");
        Ok(())
    })());
}

/// A switch to another Library closes the create dialog and the editor sheet the old
/// Library's editor opened.
#[gpui::test]
fn a_library_switch_closes_the_editor_overlay(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let other = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.new_resource_of_kind(ResourceKind::Skill, window, cx);
        });
        settle_library(cx);
        assert!(cx.update(gpui_component::WindowExt::has_active_dialog));
        view.update_in(cx, |view, window, cx| {
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);
        assert!(
            !cx.update(gpui_component::WindowExt::has_active_dialog),
            "the create dialog closed"
        );

        view.update_in(cx, |view, window, cx| {
            view.switch_to_library(library.path(), window, cx);
        });
        settle_library(cx);
        view.update_in(cx, |view, window, cx| {
            view.resource_route.update(cx, |route, cx| {
                route.select(Some(resource_id.clone()), cx);
                route.request_detail(window, cx);
            });
        });
        settle_library(cx);
        let editor = editor(&view, cx);
        editor.update_in(cx, |editor, window, cx| {
            assert!(editor.open_resource_editor(false, window, cx));
        });
        settle_library(cx);
        assert!(cx.update(gpui_component::WindowExt::has_active_sheet));
        view.update_in(cx, |view, window, cx| {
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);
        assert!(
            !cx.update(gpui_component::WindowExt::has_active_sheet),
            "the editor sheet closed"
        );
        Ok(())
    })());
}

/// New prompt held by the discard prompt resumes as New prompt: a new draft on Prompts.
#[gpui::test]
fn a_held_new_prompt_resumes_as_a_new_prompt(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);
        leave_and_answer(
            &view,
            "Discard changes",
            |view, window, cx| {
                view.new_prompt(&crate::actions::NewPrompt, window, cx);
            },
            cx,
        );
        assert_eq!(route(&view, cx), Route::Prompts);
        let editing = view.read_with(cx, |view, cx| {
            view.prompt_view
                .as_ref()
                .is_some_and(|prompts| prompts.read(cx).is_editing())
        });
        assert!(editing, "the new prompt draft opened");
        Ok(())
    })());
}

/// Check for Updates held by the discard prompt checks only once About opens after Discard.
#[gpui::test]
fn a_held_update_check_starts_only_after_discard(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);
        let checking = |view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| {
                view.settings_route.read(cx).update_status(cx) != gpui_updater::UpdateStatus::Idle
            })
        };
        let check =
            |view: &mut KitlingDesktop, window: &mut Window, cx: &mut Context<KitlingDesktop>| {
                view.check_for_updates(&crate::actions::CheckForUpdates, window, cx);
            };
        leave_and_answer(&view, "Keep editing", check, cx);
        assert!(!checking(&view, cx), "Keep editing started no check");
        assert_eq!(settings_page(&view, cx), SettingsPage::Harnesses);
        leave_and_answer(&view, "Discard changes", check, cx);
        assert_eq!(settings_page(&view, cx), SettingsPage::About);
        assert!(checking(&view, cx), "the check started once About opened");
        Ok(())
    })());
}

/// Back pressed again while a discard is still clearing its draft is refused with a notice, so
/// the history steps back once, not twice.
#[gpui::test]
fn a_second_leave_during_a_discard_is_refused(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.show_settings(&ShowSettings, window, cx);
            view.set_settings_page(SettingsPage::Harnesses, window, cx);
            view.settings_route.update(cx, |route, cx| {
                route.start_new_instruction(HarnessId::Codex, cx);
            });
            view.resource_route.update(cx, |route, cx| {
                route.select(Some(resource_id.clone()), cx);
                route.request_detail(window, cx);
            });
        });
        settle_library(cx);
        let editor = editor(&view, cx);
        editor.update_in(cx, |editor, window, cx| {
            assert!(editor.open_resource_editor(false, window, cx));
        });
        settle_library(cx);
        type_content(&view, "# Edited", cx);

        let back =
            |view: &mut KitlingDesktop, window: &mut Window, cx: &mut Context<KitlingDesktop>| {
                view.navigate_back(&NavigateBack, window, cx);
            };
        view.update_in(cx, back);
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "Back asks about the edit");
        cx.simulate_prompt_answer("Discard changes");
        let clearing = |view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| view.mutation_state.read(cx).is_busy())
        };
        let mut steps = 0;
        while !(clearing(&view, cx) && editor_open(&view, cx)) {
            assert!(steps < 200, "the discard never started clearing its draft");
            cx.executor().tick();
            steps += 1;
        }

        let notices = notice_count(cx);
        view.update_in(cx, back);
        let asked_again = cx.has_pending_prompt();
        if asked_again {
            cx.simulate_prompt_answer("Discard changes");
        }
        settle_library(cx);
        assert!(!asked_again, "a discard in flight shows no second prompt");
        assert_eq!(notice_count(cx), notices + 1, "the refusal says why");
        assert!(!editor_open(&view, cx));
        assert_eq!(route(&view, cx), Route::Settings, "Back ran once");
        assert_eq!(settings_page(&view, cx), SettingsPage::General);
        Ok(())
    })());
}
