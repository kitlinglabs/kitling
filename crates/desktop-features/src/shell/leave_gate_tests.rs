//! The leave gate around the resource editor: every way off the Instructions page asks
//! about unsaved changes first, a navigation the discard prompt holds continues only after
//! Discard, and an open edit is never silently replaced.

use super::*;
use crate::actions::{NavigateBack, ShowInstructions, ShowSettings, ShowSkills};
use crate::routes::instructions::instructions_route::InstructionState;
use crate::routes::resource_editor::editor_controller::ResourceEditorController;
use crate::routes::resource_editor::state::{EditorDraft, ResourceEditorState};
use crate::shell::navigation::SettingsPage;
use crate::test_harness::notice_count;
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

fn instruction_state(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> InstructionState {
    view.read_with(cx, |view, cx| {
        view.instructions_route.read(cx).state().clone()
    })
}

fn start_instruction(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    let editor = editor(view, cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.add_harness_instruction(HarnessId::Codex, window, cx);
    });
    settle_library(cx);
}

fn open_dirty_instruction(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.show_settings(&ShowSettings, window, cx);
        view.show_instructions(&ShowInstructions, window, cx);
    });
    start_instruction(view, cx);
    type_content(view, "Explain changes plainly.", cx);
    settle_library(cx);
    assert_eq!(
        instruction_state(view, cx),
        InstructionState::New(HarnessId::Codex)
    );
    assert!(editor_open(view, cx));
}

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

fn leave_instruction(view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        view.show_skills(&ShowSkills, window, cx);
    });
    cx.run_until_parked();
}

#[gpui::test]
fn a_route_shortcut_on_a_dirty_instruction_page_passes_the_leave_gate(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);

        view.update_in(cx, |view, window, cx| {
            view.show_skills(&ShowSkills, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "leaving asks about the edit");
        assert_eq!(route(&view, cx), Route::Instructions);
        cx.simulate_prompt_answer("Keep editing");
        settle_library(cx);
        assert_eq!(route(&view, cx), Route::Instructions);
        assert_eq!(
            instruction_state(&view, cx),
            InstructionState::New(HarnessId::Codex)
        );
        assert!(editor_open(&view, cx));

        view.update_in(cx, |view, window, cx| {
            view.show_skills(&ShowSkills, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "leaving asks again");
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert_eq!(
            route(&view, cx),
            Route::Skills,
            "the held route change resumes"
        );
        assert!(!editor_open(&view, cx), "no editor is left without a page");
        assert_eq!(instruction_state(&view, cx), InstructionState::Closed);
        Ok(())
    })());
}

#[gpui::test]
fn settings_opened_from_an_instruction_passes_the_leave_gate(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);

        view.update_in(cx, |view, window, cx| {
            view.show_settings(&ShowSettings, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "leaving asks about the edit");
        assert_eq!(route(&view, cx), Route::Instructions);
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert_eq!(route(&view, cx), Route::Settings);
        assert!(!editor_open(&view, cx), "no editor is left without a page");
        Ok(())
    })());
}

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
            "Back stepped to the page before Instructions"
        );
        Ok(())
    })());
}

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
            view.open_settings_page(SettingsPage::About, window, cx);
        });
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt(), "a save in flight shows no prompt");
        assert_eq!(notice_count(cx), notices + 1, "the refusal says why");
        // The save commits and closes the instruction editor, as an instruction save does.
        let editor = editor(&view, cx);
        editor.update(cx, |editor, cx| editor.clear_editor(cx));
        settle_library(cx);
        assert_eq!(
            route(&view, cx),
            Route::Instructions,
            "the refused page change did not run"
        );
        Ok(())
    })());
}

#[gpui::test]
fn a_refused_discard_drops_the_instruction_it_held(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let other_id = library.create_skill("Other", "# Other")?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.show_settings(&ShowSettings, window, cx);
            view.show_instructions(&ShowInstructions, window, cx);
            view.instructions_route.update(cx, |route, cx| {
                route.start_new(HarnessId::Codex, cx);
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
            instruction_state(&view, cx),
            InstructionState::New(HarnessId::Codex),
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

#[gpui::test]
fn a_held_settings_page_opens_settings_after_discard(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);
        leave_and_answer(
            &view,
            "Discard changes",
            |view, window, cx| view.open_settings_page(SettingsPage::About, window, cx),
            cx,
        );
        assert_eq!(route(&view, cx), Route::Settings);
        assert_eq!(settings_page(&view, cx), SettingsPage::About);
        Ok(())
    })());
}

#[gpui::test]
fn searching_discover_waits_for_the_discard_prompt(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);
        let query = |view: &Entity<KitlingDesktop>, cx: &VisualTestContext| {
            view.read_with(cx, |view, cx| {
                let picks = view.library.read(cx).discover_picks().read(cx);
                picks.query().to_owned()
            })
        };
        view.update_in(cx, |view, window, cx| {
            view.search_discover("pdf", window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        assert_eq!(
            query(&view, cx),
            "",
            "nothing is searched before the answer"
        );
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert_eq!(route(&view, cx), Route::Discover);
        assert_eq!(query(&view, cx), "pdf");
        Ok(())
    })());
}

#[gpui::test]
fn reporting_a_problem_waits_for_the_discard_prompt(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);
        view.update_in(cx, |view, window, cx| {
            view.report_problem(&crate::actions::ReportProblem, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        assert!(crate::test_harness::topmost_sheet(cx).is_none());
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert_eq!(route(&view, cx), Route::Settings);
        assert_eq!(settings_page(&view, cx), SettingsPage::About);
        assert!(crate::test_harness::topmost_sheet(cx).is_some());
        Ok(())
    })());
}

#[gpui::test]
fn version_history_of_another_resource_waits_for_the_discard_prompt(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);
        let history = |view: &Entity<KitlingDesktop>, cx: &VisualTestContext| {
            view.read_with(cx, |view, cx| {
                let history = view.resource_route.read(cx).version_history().read(cx);
                history.is_open().then(|| history.resource_id().cloned())
            })
        };
        view.update_in(cx, |view, window, cx| {
            let action = crate::actions::ShowVersionHistory(resource_id.clone());
            view.show_version_history_of(&action, window, cx);
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        assert_eq!(history(&view, cx), None);
        cx.simulate_prompt_answer("Discard changes");
        settle_library(cx);
        assert_eq!(history(&view, cx), Some(Some(resource_id)));
        Ok(())
    })());
}

#[gpui::test]
fn the_shell_does_not_take_focus_from_an_open_prompt(cx: &mut gpui::TestAppContext) {
    check((|| {
        cx.update(|cx| cx.set_prompt_builder(crate::shell::prompt::render_prompt));
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        open_dirty_instruction(&view, cx);
        leave_instruction(&view, cx);
        crate::test_harness::settle(cx);
        cx.update(|window, cx| {
            assert!(window.has_active_prompt());
            window.blur(cx);
            window.draw(cx).clear(cx);
        });
        settle_library(cx);
        assert!(!view.update_in(cx, |view, window, _| view.focus_handle.is_focused(window)));
        Ok(())
    })());
}

#[gpui::test]
fn quitting_with_an_edited_sheet_asks_in_that_sheet(cx: &mut gpui::TestAppContext) {
    check((|| {
        cx.update(|cx| cx.set_prompt_builder(crate::shell::prompt::render_prompt));
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.new_resource_of_kind(ResourceKind::Skill, window, cx);
        });
        settle_library(cx);
        type_content(&view, "# Draft", cx);

        let left = view.update_in(cx, KitlingDesktop::confirm_editor_transition);
        cx.run_until_parked();
        let sheet = crate::test_harness::topmost_sheet(cx).ok_or("the sheet stays open")?;
        assert!(
            sheet
                .update(cx, |_, window, _| window.has_active_prompt())
                .is_ok_and(|asks| asks)
        );
        assert!(!cx.update(|window, _| window.has_active_prompt()));
        drop(left);
        Ok(())
    })());
}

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
        assert_eq!(crate::test_harness::dialog_layers(cx), 1);
        view.update_in(cx, |view, window, cx| {
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);
        assert_eq!(
            crate::test_harness::dialog_layers(cx),
            0,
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
        assert_eq!(crate::test_harness::dialog_layers(cx), 1);
        view.update_in(cx, |view, window, cx| {
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);
        assert_eq!(
            crate::test_harness::dialog_layers(cx),
            0,
            "the editor sheet closed"
        );
        Ok(())
    })());
}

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
        assert_eq!(route(&view, cx), Route::Instructions);
        leave_and_answer(&view, "Discard changes", check, cx);
        assert_eq!(route(&view, cx), Route::Settings);
        assert_eq!(settings_page(&view, cx), SettingsPage::About);
        assert!(checking(&view, cx), "the check started once About opened");
        Ok(())
    })());
}

#[gpui::test]
fn a_second_leave_during_a_discard_is_refused(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let resource_id = library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.show_settings(&ShowSettings, window, cx);
            view.show_instructions(&ShowInstructions, window, cx);
            view.instructions_route.update(cx, |route, cx| {
                route.start_new(HarnessId::Codex, cx);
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

#[gpui::test]
fn the_create_sheets_prompt_choice_hands_over_to_prompts(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.new_resource_of_kind(ResourceKind::Skill, window, cx);
        });
        settle_library(cx);
        assert!(editor_open(&view, cx));
        let editor = editor(&view, cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.create_elsewhere(
                crate::routes::settings::settings_route::HeldNavigation::NewPrompt,
                window,
                cx,
            );
        });
        settle_library(cx);
        assert!(!editor_open(&view, cx), "the sheet closed");
        assert_eq!(crate::test_harness::dialog_layers(cx), 0);
        assert_eq!(route(&view, cx), Route::Prompts);
        let editing = view.read_with(cx, |view, cx| {
            view.prompt_view
                .as_ref()
                .is_some_and(|prompts| prompts.read(cx).is_editing())
        });
        assert!(editing, "a new prompt draft opened");
        Ok(())
    })());
}
