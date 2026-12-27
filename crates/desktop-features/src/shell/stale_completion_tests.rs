//! A mutation still in flight when the Library epoch moves. Re-opening the same Library moves the
//! epoch without resetting anything, so the mutation's answer must still end its own phase; a
//! switch to another Library resets the window, so an old answer must not reach the new Library.

use super::*;
use crate::routes::resource_editor::editor_controller::ResourceEditorController;
use crate::routes::resource_editor::state::{EditorDraft, ResourceEditorState};
use crate::routes::resources::resource_route::ResourceRoute;
use crate::test_harness::{notice_count, reopen_shell};
use desktop_app::resource_edit_session::ResourceEditStatus;

fn open_sheet(
    view: &Entity<KitlingDesktop>,
    cx: &mut VisualTestContext,
) -> (
    Entity<ResourceEditorController>,
    Entity<ResourceEditorState>,
) {
    let editor = view.update_in(cx, KitlingDesktop::resource_editor);
    let state = editor.read_with(cx, |editor, _| editor.state().clone());
    editor.update_in(cx, |editor, window, cx| {
        assert!(editor.open_resource_editor(false, window, cx));
    });
    settle_library(cx);
    (editor, state)
}

fn type_in_sheet(state: &Entity<ResourceEditorState>, content: &str, cx: &mut VisualTestContext) {
    state.update_in(cx, |state, window, cx| {
        set_sheet_content(state, content, window, cx);
    });
}

fn set_sheet_content(
    state: &mut ResourceEditorState,
    content: &str,
    window: &mut Window,
    cx: &mut Context<ResourceEditorState>,
) {
    let draft = EditorDraft {
        content: content.to_owned(),
        ..state.current_draft(cx)
    };
    state.set_values(&draft, window, cx);
    state.input_changed(cx);
}

fn sheet_content(state: &Entity<ResourceEditorState>, cx: &VisualTestContext) -> String {
    state.read_with(cx, |state, cx| state.current_draft(cx).content)
}

fn shown_resource_count(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> Option<usize> {
    view.read_with(cx, |view, cx| {
        view.library_route
            .read(cx)
            .model()
            .library_status_read_model
            .as_ref()
            .map(|model| model.resource_count)
    })
}

fn selected_resource(
    view: &Entity<KitlingDesktop>,
    cx: &VisualTestContext,
) -> Option<domain::identifiers::ResourceId> {
    view.read_with(cx, |view, cx| {
        view.resource_route.read(cx).selected_id(cx).cloned()
    })
}

fn assert_not_busy(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) {
    assert!(
        !view.read_with(cx, |view, cx| view.mutation_state.read(cx).is_busy()),
        "the shell stayed busy after the mutation answered"
    );
}

#[gpui::test]
fn a_save_answered_after_a_reopen_commits_and_clears_its_draft(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let (editor, state) = open_sheet(&view, cx);
        type_in_sheet(&state, "# Edited", cx);
        write_draft(cx);
        assert!(stored_draft(&view, &resource_id, cx)?.is_some());

        view.update_in(cx, |view, window, cx| {
            editor.update(cx, |editor, cx| editor.save_resource(window, cx));
            assert!(state.read(cx).is_saving(), "the save was not submitted");
            reopen_shell(view, window, cx);
        });
        settle_library(cx);

        assert!(
            !state.read_with(cx, |state, _| state.is_saving()),
            "the editor stayed Saving after its save answered"
        );
        assert_not_busy(&view, cx);
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert_eq!(
            stored_draft(&view, &resource_id, cx)?,
            None,
            "the recovery draft of a committed save stayed"
        );
        assert_eq!(
            state.read_with(cx, |state, _| state.intent().cloned()),
            None
        );
        assert!(
            view.read_with(cx, |view, cx| view
                .resource_route
                .read(cx)
                .selected_detail()
                .is_some()),
            "the saved Resource's details did not load again"
        );
        Ok(())
    })());
}

#[gpui::test]
fn a_save_answered_while_detached_clears_its_draft(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let (editor, state) = open_sheet(&view, cx);
        type_in_sheet(&state, "# Edited", cx);
        write_draft(cx);
        view.update_in(cx, |view, window, cx| {
            editor.update(cx, |editor, cx| editor.save_resource(window, cx));
            view.library
                .read(cx)
                .session()
                .clone()
                .update(cx, |session, _| session.detach_window());
        });
        settle_library(cx);
        assert!(!state.read_with(cx, |state, _| state.is_saving()));
        assert_eq!(library.revision_count(&resource_id)?, 2);
        view.update_in(cx, reopen_shell);
        settle_library(cx);
        assert_eq!(stored_draft(&view, &resource_id, cx)?, None);
        Ok(())
    })());
}

#[gpui::test]
fn a_save_refused_after_a_reopen_ends_in_conflict_and_keeps_the_text(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let (editor, state) = open_sheet(&view, cx);
        type_in_sheet(&state, "# Edited", cx);
        write_draft(cx);
        let head = library.head(&resource_id)?;
        library.update_skill(&resource_id, "Review", "# Theirs", &head)?;

        view.update_in(cx, |view, window, cx| {
            editor.update(cx, |editor, cx| editor.save_resource(window, cx));
            reopen_shell(view, window, cx);
        });
        settle_library(cx);

        assert!(
            !state.read_with(cx, |state, _| state.is_saving()),
            "the editor stayed Saving after its save answered"
        );
        assert!(
            crate::test_harness::drawn("editor-conflict", cx),
            "the refused save shows the conflict notice"
        );
        assert_eq!(
            state.read_with(cx, |state, _| state.error.clone()),
            None,
            "nothing beside the notice says to try again"
        );
        assert_eq!(sheet_content(&state, cx), "# Edited");
        assert!(state.read_with(cx, ResourceEditorState::is_dirty));
        assert!(stored_draft(&view, &resource_id, cx)?.is_some());
        assert_eq!(library.revision_count(&resource_id)?, 2);

        editor.update_in(cx, |editor, window, cx| editor.keep_own_version(window, cx));
        settle_library(cx);
        assert_eq!(
            library.revision_count(&resource_id)?,
            3,
            "the edit is a version over theirs"
        );
        assert_eq!(stored_draft(&view, &resource_id, cx)?, None);
        select(&view, &resource_id, cx);
        assert_eq!(inspector_text(&view, Field::Content, cx), "# Edited");
        Ok(())
    })());
}

#[gpui::test]
fn text_typed_behind_a_save_stays_dirty_after_a_reopen(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let (editor, state) = open_sheet(&view, cx);
        type_in_sheet(&state, "# Saved", cx);

        view.update_in(cx, |view, window, cx| {
            editor.update(cx, |editor, cx| editor.save_resource(window, cx));
            state.update(cx, |state, cx| {
                set_sheet_content(state, "# Newer", window, cx);
            });
            reopen_shell(view, window, cx);
        });
        settle_library(cx);

        assert!(
            !state.read_with(cx, |state, _| state.is_saving()),
            "the editor stayed Saving after its save answered"
        );
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert_eq!(sheet_content(&state, cx), "# Newer");
        assert!(state.read_with(cx, ResourceEditorState::is_dirty));
        Ok(())
    })());
}

#[gpui::test]
fn a_dirty_sheet_stays_dirty_after_a_reopen(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_selected_skill(cx)?;
        let (_editor, state) = open_sheet(&view, cx);
        type_in_sheet(&state, "# Edited", cx);
        view.update_in(cx, reopen_shell);
        settle_library(cx);
        assert_eq!(sheet_content(&state, cx), "# Edited");
        assert!(state.read_with(cx, ResourceEditorState::is_dirty));
        Ok(())
    })());
}

#[gpui::test]
fn a_save_answered_after_a_switch_does_not_reach_the_new_library(cx: &mut gpui::TestAppContext) {
    check((|| {
        let other = TempLibrary::new()?;
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let (editor, state) = open_sheet(&view, cx);
        type_in_sheet(&state, "# Edited", cx);

        view.update_in(cx, |view, window, cx| {
            editor.update(cx, |editor, cx| editor.save_resource(window, cx));
            view.switch_to_library(other.path(), window, cx);
            view.new_resource_of_kind(domain::resource::ResourceKind::Skill, window, cx);
        });
        settle_library(cx);

        assert!(matches!(
            state.read_with(cx, |state, _| state.intent().cloned()),
            Some(ResourceAuthoringIntent::Create)
        ));
        assert!(!state.read_with(cx, |state, _| state.is_saving()));
        assert_eq!(state.read_with(cx, |state, _| state.error.clone()), None);
        assert_eq!(shown_resource_count(&view, cx), Some(0));
        assert!(listed_names(&view, cx).is_empty());
        assert_eq!(
            library.revision_count(&resource_id)?,
            1,
            "the switch in the same turn abandons the save before it is written"
        );
        Ok(())
    })());
}

mod a_switch_at_any_step_of_a_save_does_not_reach_the_new_library {
    #[gpui::test]
    fn steps_0_mod_4(cx: &mut gpui::TestAppContext) {
        super::switch_at_each_step_of_a_save(0, cx);
    }

    #[gpui::test]
    fn steps_1_mod_4(cx: &mut gpui::TestAppContext) {
        super::switch_at_each_step_of_a_save(1, cx);
    }

    #[gpui::test]
    fn steps_2_mod_4(cx: &mut gpui::TestAppContext) {
        super::switch_at_each_step_of_a_save(2, cx);
    }

    #[gpui::test]
    fn steps_3_mod_4(cx: &mut gpui::TestAppContext) {
        super::switch_at_each_step_of_a_save(3, cx);
    }
}

fn switch_at_each_step_of_a_save(first: usize, cx: &mut gpui::TestAppContext) {
    check((|| {
        for steps in crate::test_harness::shard_steps(first, 2_000) {
            let other = TempLibrary::new()?;
            let (_library, resource_id, view, cx) = open_with_selected_skill(cx)?;
            let (editor, state) = open_sheet(&view, cx);
            type_in_sheet(&state, "# Edited", cx);
            write_draft(cx);
            assert!(stored_draft(&view, &resource_id, cx)?.is_some());
            view.update_in(cx, |_, window, cx| {
                editor.update(cx, |editor, cx| editor.save_resource(window, cx));
            });
            for _ in 0..steps {
                cx.executor().tick();
            }
            if !state.read_with(cx, |state, _| state.is_saving()) {
                assert!(steps > 0, "the save was not submitted");
                return Ok(());
            }
            view.update_in(cx, |view, window, cx| {
                view.switch_to_library(other.path(), window, cx);
                view.new_resource_of_kind(domain::resource::ResourceKind::Skill, window, cx);
            });
            settle_library(cx);

            assert!(
                matches!(
                    state.read_with(cx, |state, _| state.intent().cloned()),
                    Some(ResourceAuthoringIntent::Create)
                ),
                "the new Library's editor closed, switching after {steps} steps"
            );
            assert_eq!(
                state.read_with(cx, |state, _| state.error.clone()),
                None,
                "switching after {steps} steps"
            );
            assert!(listed_names(&view, cx).is_empty(), "after {steps} steps");
        }
        Err("the save never answered".into())
    })());
}

#[gpui::test]
fn a_restore_answered_after_a_reopen_ends(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_two_versions(cx)?;
        open_version_history(&view, cx);
        settle_library(cx);

        view.update_in(cx, |view, window, cx| {
            view.resource_route
                .update(cx, |route, cx| route.use_selected_version(window, cx));
            assert!(
                view.resource_route
                    .read(cx)
                    .version_history()
                    .read(cx)
                    .restore_pending(),
                "the restore was not submitted"
            );
            reopen_shell(view, window, cx);
        });
        settle_library(cx);

        assert!(
            !view.read_with(cx, |view, cx| {
                view.resource_route
                    .read(cx)
                    .version_history()
                    .read(cx)
                    .restore_pending()
            }),
            "the history stayed pending after its restore answered"
        );
        assert_not_busy(&view, cx);
        assert_eq!(library.revision_count(&resource_id)?, 3);
        assert_eq!(
            view.read_with(cx, |view, cx| {
                view.resource_route
                    .read(cx)
                    .version_history()
                    .read(cx)
                    .items()
                    .len()
            }),
            3,
            "the history does not list the restored version"
        );
        Ok(())
    })());
}

#[gpui::test]
fn a_restore_answered_after_a_switch_does_not_reach_the_new_library(cx: &mut gpui::TestAppContext) {
    check((|| {
        let other = TempLibrary::new()?;
        let (_library, _resource_id, view, cx) = open_with_two_versions(cx)?;
        open_version_history(&view, cx);
        settle_library(cx);

        view.update_in(cx, |view, window, cx| {
            view.resource_route
                .update(cx, |route, cx| route.use_selected_version(window, cx));
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);

        assert_eq!(shown_resource_count(&view, cx), Some(0));
        assert!(listed_names(&view, cx).is_empty());
        assert_eq!(
            cx.update(|window, cx| { window.notifications(cx).len() }),
            0,
            "the new Library shows the old restore's notice"
        );
        Ok(())
    })());
}

fn project_folder(
    root: &tempfile::TempDir,
) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let project = root.path().join("comfy-app");
    let skill = project.join(".claude/skills/deploy");
    std::fs::create_dir_all(&skill)?;
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: deploy\ndescription: Deploy the app\n---\n\n# Deploy\n",
    )?;
    Ok(project)
}

fn source_refreshes(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> usize {
    view.read_with(cx, |view, cx| view.library.read(cx).source_refreshes())
}

fn assert_project_shown_and_scanned(
    view: &Entity<KitlingDesktop>,
    before: usize,
    cx: &VisualTestContext,
) {
    assert!(
        view.read_with(cx, |view, cx| {
            view.route(cx) == Route::Project
                && view
                    .library_route
                    .read(cx)
                    .model()
                    .workspace_selection
                    .project_id()
                    .is_some()
        }),
        "the added project's page was not shown"
    );
    assert!(
        source_refreshes(view, cx) > before,
        "no source scan settled after the add, so the project's files were never read"
    );
}

type ImportFixture<'a> = (
    TempLibrary,
    tempfile::TempDir,
    std::path::PathBuf,
    Entity<KitlingDesktop>,
    Entity<ResourceEditorController>,
    &'a mut VisualTestContext,
);

fn import_fixture(
    cx: &mut gpui::TestAppContext,
) -> Result<ImportFixture<'_>, Box<dyn std::error::Error>> {
    let library = TempLibrary::new()?;
    let source = tempfile::tempdir()?;
    let path = source.path().join("imported.md");
    std::fs::write(&path, "# imported\n\nBrought in from a file.\n")?;
    let (view, cx) = open_library(cx, &library);
    let editor = view.update_in(cx, KitlingDesktop::resource_editor);
    Ok((library, source, path, view, editor, cx))
}

#[gpui::test]
fn an_import_answered_after_a_reopen_is_listed(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _source, path, view, editor, cx) = import_fixture(cx)?;

        view.update_in(cx, |view, window, cx| {
            editor.update(cx, |editor, cx| {
                editor.import_resource_from_path(&path, window, cx);
            });
            assert!(view.mutation_state.read(cx).is_busy());
            reopen_shell(view, window, cx);
        });
        settle_library(cx);

        assert_not_busy(&view, cx);
        assert_eq!(listed_names(&view, cx), ["imported"]);
        assert_eq!(shown_resource_count(&view, cx), Some(1));
        assert!(
            selected_resource(&view, cx).is_some(),
            "the imported Resource was not selected"
        );
        assert_eq!(notice_count(cx), 1, "the import's notice was dropped");
        Ok(())
    })());
}

#[gpui::test]
fn an_import_answered_while_detached_stays_selected(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _source, path, view, editor, cx) = import_fixture(cx)?;

        view.update_in(cx, |view, window, cx| {
            editor.update(cx, |editor, cx| {
                editor.import_resource_from_path(&path, window, cx);
            });
            view.library
                .read(cx)
                .session()
                .clone()
                .update(cx, |session, _| session.detach_window());
        });
        settle_library(cx);
        view.update_in(cx, reopen_shell);
        settle_library(cx);

        assert_eq!(listed_names(&view, cx), ["imported"]);
        assert!(
            selected_resource(&view, cx).is_some(),
            "the imported Resource was not selected"
        );
        assert_eq!(notice_count(cx), 1, "the import's notice was dropped");
        Ok(())
    })());
}

#[gpui::test]
fn an_import_refused_after_a_reopen_says_so(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, source, _path, view, editor, cx) = import_fixture(cx)?;
        let missing = source.path().join("missing.md");

        view.update_in(cx, |view, window, cx| {
            editor.update(cx, |editor, cx| {
                editor.import_resource_from_path(&missing, window, cx);
            });
            reopen_shell(view, window, cx);
        });
        settle_library(cx);

        assert!(listed_names(&view, cx).is_empty());
        assert_eq!(selected_resource(&view, cx), None);
        assert_eq!(notice_count(cx), 1, "the refused import said nothing");
        Ok(())
    })());
}

#[gpui::test]
fn an_import_answered_after_a_switch_does_not_reach_the_new_library(cx: &mut gpui::TestAppContext) {
    check((|| {
        let other = TempLibrary::new()?;
        let (_library, _source, path, view, editor, cx) = import_fixture(cx)?;

        view.update_in(cx, |view, window, cx| {
            editor.update(cx, |editor, cx| {
                editor.import_resource_from_path(&path, window, cx);
            });
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);

        assert!(listed_names(&view, cx).is_empty());
        assert_eq!(shown_resource_count(&view, cx), Some(0));
        assert_eq!(selected_resource(&view, cx), None);
        assert_eq!(notice_count(cx), 0, "the new Library shows the old notice");
        Ok(())
    })());
}

#[gpui::test]
fn a_project_added_with_no_reopen_is_listed_and_selected(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let root = tempfile::tempdir()?;
        let project = project_folder(&root)?;
        let (view, cx) = open_library(cx, &library);
        let before = source_refreshes(&view, cx);
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.add_project_from_path(&project, window, cx);
            });
        });
        settle_library(cx);
        pause(cx);
        assert_eq!(
            view.read_with(cx, |view, cx| {
                view.library_route.read(cx).model().projects.len()
            }),
            1
        );
        assert_project_shown_and_scanned(&view, before, cx);
        Ok(())
    })());
}

#[gpui::test]
fn a_project_added_before_a_reopen_answers_is_listed(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let root = tempfile::tempdir()?;
        let project = project_folder(&root)?;
        let (view, cx) = open_library(cx, &library);

        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.add_project_from_path(&project, window, cx);
            });
            assert!(
                view.mutation_state.read(cx).is_busy(),
                "the add was not submitted"
            );
            reopen_shell(view, window, cx);
        });
        settle_library(cx);

        assert_not_busy(&view, cx);
        assert_eq!(
            view.read_with(cx, |view, cx| {
                view.library_route.read(cx).model().projects.len()
            }),
            1
        );
        Ok(())
    })());
}

#[gpui::test]
fn a_project_added_before_a_reopen_is_still_shown_and_scanned(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let root = tempfile::tempdir()?;
        let project = project_folder(&root)?;
        let (view, cx) = open_library(cx, &library);
        let before = source_refreshes(&view, cx);

        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.add_project_from_path(&project, window, cx);
            });
            reopen_shell(view, window, cx);
        });
        settle_library(cx);
        pause(cx);

        assert_project_shown_and_scanned(&view, before, cx);
        Ok(())
    })());
}

#[gpui::test]
fn a_project_added_while_detached_is_still_shown_and_scanned(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let root = tempfile::tempdir()?;
        let project = project_folder(&root)?;
        let (view, cx) = open_library(cx, &library);
        let before = source_refreshes(&view, cx);

        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.add_project_from_path(&project, window, cx);
            });
            view.library
                .read(cx)
                .session()
                .clone()
                .update(cx, |session, _| session.detach_window());
        });
        settle_library(cx);
        pause(cx);
        view.update_in(cx, reopen_shell);
        settle_library(cx);
        pause(cx);

        assert_project_shown_and_scanned(&view, before, cx);
        Ok(())
    })());
}

#[gpui::test]
fn a_project_added_just_before_a_reopen_is_still_shown_and_scanned(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let root = tempfile::tempdir()?;
        let project = project_folder(&root)?;
        let (view, cx) = open_library(cx, &library);
        let before = source_refreshes(&view, cx);

        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.add_project_from_path(&project, window, cx);
            });
        });
        settle_library(cx);
        assert_eq!(
            source_refreshes(&view, cx),
            before,
            "the add answered and its scan already ran, so the re-open drops nothing"
        );
        view.update_in(cx, reopen_shell);
        settle_library(cx);
        pause(cx);

        assert_project_shown_and_scanned(&view, before, cx);
        Ok(())
    })());
}

#[gpui::test]
fn an_inline_save_answered_after_a_reopen_commits_and_clears_its_draft(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into(&view, Field::Content, "Local ", cx);
        write_draft(cx);
        assert!(stored_draft(&view, &resource_id, cx)?.is_some());

        view.update_in(cx, |view, window, cx| {
            view.resource_route
                .update(cx, ResourceRoute::commit_resource_edit)
                .detach();
            assert_eq!(
                view.resource_route
                    .read(cx)
                    .edit_session()
                    .map(desktop_app::resource_edit_session::ResourceEditSession::status),
                Some(ResourceEditStatus::Saving),
                "the save was not submitted"
            );
            reopen_shell(view, window, cx);
        });
        settle_library(cx);

        assert_ne!(
            edit_status(&view, cx),
            Some(ResourceEditStatus::Saving),
            "the inspector stayed Saving after its save answered"
        );
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert_eq!(stored_draft(&view, &resource_id, cx)?, None);
        Ok(())
    })());
}

#[gpui::test]
fn an_inline_save_answered_while_detached_clears_its_draft(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into(&view, Field::Content, "Local ", cx);
        write_draft(cx);
        view.update_in(cx, |view, _, cx| {
            view.resource_route
                .update(cx, ResourceRoute::commit_resource_edit)
                .detach();
            view.library
                .read(cx)
                .session()
                .clone()
                .update(cx, |session, _| session.detach_window());
        });
        settle_library(cx);
        assert_ne!(edit_status(&view, cx), Some(ResourceEditStatus::Saving));
        assert_eq!(library.revision_count(&resource_id)?, 2);
        view.update_in(cx, reopen_shell);
        settle_library(cx);
        assert_eq!(stored_draft(&view, &resource_id, cx)?, None);
        Ok(())
    })());
}

#[gpui::test]
fn an_inline_save_refused_after_a_reopen_ends_in_conflict_and_keeps_the_text(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into(&view, Field::Content, "Local ", cx);
        let head = library.head(&resource_id)?;
        library.update_skill(&resource_id, "Review", "# Theirs", &head)?;

        view.update_in(cx, |view, window, cx| {
            view.resource_route
                .update(cx, ResourceRoute::commit_resource_edit)
                .detach();
            reopen_shell(view, window, cx);
        });
        settle_library(cx);

        assert_eq!(
            edit_status(&view, cx),
            Some(ResourceEditStatus::Conflict),
            "the inspector did not report the refused save"
        );
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert!(inspector_text(&view, Field::Content, cx).starts_with("Local "));
        Ok(())
    })());
}

#[gpui::test]
fn text_typed_behind_an_inline_save_stays_dirty_after_a_reopen(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into(&view, Field::Content, "Saved ", cx);

        view.update_in(cx, |view, window, cx| {
            view.resource_route
                .update(cx, ResourceRoute::commit_resource_edit)
                .detach();
            let content = inspector(view, cx).read(cx).content().clone();
            let text = format!("Newer {}", content.read(cx).value());
            content.update(cx, |content, cx| content.set_value(text, window, cx));
            view.resource_route.update(cx, |route, cx| {
                route.resource_inspector_input_changed(
                    crate::routes::resources::resource_inspector::ResourceInspectorField::Content,
                    cx,
                );
            });
            assert_eq!(
                view.resource_route
                    .read(cx)
                    .edit_session()
                    .map(|session| session.current_snapshot().content().starts_with("Newer ")),
                Some(true),
                "the typing did not reach the edit session"
            );
            reopen_shell(view, window, cx);
        });
        settle_library(cx);

        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert_eq!(edit_status(&view, cx), Some(ResourceEditStatus::Dirty));
        assert!(inspector_text(&view, Field::Content, cx).contains("Newer "));
        Ok(())
    })());
}

#[gpui::test]
fn a_dirty_inspector_stays_dirty_after_a_reopen(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (_library, _resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into(&view, Field::Content, "Local ", cx);
        view.update_in(cx, reopen_shell);
        settle_library(cx);
        assert_eq!(edit_status(&view, cx), Some(ResourceEditStatus::Dirty));
        assert!(inspector_text(&view, Field::Content, cx).starts_with("Local "));
        Ok(())
    })());
}

#[gpui::test]
fn an_inline_save_answered_after_a_switch_does_not_reach_the_new_library(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let other = TempLibrary::new()?;
        let (_library, _resource_id, view, cx) = open_with_selected_skill(cx)?;
        type_into(&view, Field::Content, "Local ", cx);

        view.update_in(cx, |view, window, cx| {
            view.resource_route
                .update(cx, ResourceRoute::commit_resource_edit)
                .detach();
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);

        assert_eq!(shown_resource_count(&view, cx), Some(0));
        assert!(listed_names(&view, cx).is_empty());
        Ok(())
    })());
}

#[gpui::test]
fn a_refused_discard_leaves_sheet_autosave_on(cx: &mut gpui::TestAppContext) {
    use std::{cell::Cell, rc::Rc};
    check((|| {
        let (_library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let (_editor, state) = open_sheet(&view, cx);
        type_in_sheet(&state, "# Edited", cx);
        write_draft(cx);
        assert!(stored_draft(&view, &resource_id, cx)?.is_some());
        type_in_sheet(&state, "# Edited again", cx);

        let allowed = Rc::new(Cell::new(None));
        cx.update(|window, cx| {
            let guard = view.update(cx, |view, cx| view.confirm_editor_transition(window, cx));
            let allowed = Rc::clone(&allowed);
            cx.spawn(async move |_| allowed.set(Some(guard.await)))
                .detach();
        });
        cx.run_until_parked();
        assert!(cx.has_pending_prompt(), "closing asks about the edit");
        view.update_in(cx, reopen_shell);
        cx.simulate_prompt_answer("Discard");
        settle_library(cx);
        assert_eq!(allowed.get(), Some(false), "the discard was not refused");
        assert_eq!(sheet_content(&state, cx), "# Edited again");

        write_draft(cx);
        let draft = stored_draft(&view, &resource_id, cx)?.ok_or("the edit stores no draft")?;
        assert_eq!(draft.content(), "# Edited again", "autosave stayed off");
        Ok(())
    })());
}
