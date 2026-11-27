//! Tests for `save.rs`: how a save the Library refuses is reported.

use super::editor_controller::ResourceEditorController;
use super::state::{
    DESCRIPTION_REQUIRED, EditorDraft, NAME_WITHOUT_ASCII_LETTER_OR_DIGIT, ResourceEditorState,
    invocation_line,
};
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{TempLibrary, open_library, settle_library};
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use domain::resource::ResourceKind;
use gpui::{Entity, VisualTestContext};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// `#[gpui::test]` functions return `()`: each scenario returns a `Result` and fails here.
fn check(result: TestResult) {
    if let Err(error) = result {
        panic!("{error}");
    }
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

fn editor(
    view: &Entity<KitlingDesktop>,
    cx: &mut VisualTestContext,
) -> (
    Entity<ResourceEditorController>,
    Entity<ResourceEditorState>,
) {
    let editor = view.update_in(cx, KitlingDesktop::resource_editor);
    let state = editor.read_with(cx, |editor, _| editor.state().clone());
    (editor, state)
}

fn set_name(state: &Entity<ResourceEditorState>, name: &str, cx: &mut VisualTestContext) {
    set_fields(state, name, None, cx);
}

/// Types `name`, and `description` when given, into the open editor.
fn set_fields(
    state: &Entity<ResourceEditorState>,
    name: &str,
    description: Option<&str>,
    cx: &mut VisualTestContext,
) {
    state.update_in(cx, |state, window, cx| {
        let current = state.current_draft(cx);
        let draft = EditorDraft {
            name: name.to_owned(),
            description: description.map_or_else(|| current.description.clone(), ToOwned::to_owned),
            ..current
        };
        state.set_values(&draft, window, cx);
        state.input_changed(cx);
    });
}

fn save(
    view: &Entity<KitlingDesktop>,
    editor: &Entity<ResourceEditorController>,
    cx: &mut VisualTestContext,
) {
    view.update_in(cx, |_, window, cx| {
        editor.update(cx, |editor, cx| editor.save_resource(window, cx));
    });
    settle_library(cx);
}

/// What the editor reports: the name field's message, the editor-wide error, and the notices.
fn reported(
    state: &Entity<ResourceEditorState>,
    cx: &mut VisualTestContext,
) -> (Option<String>, Option<String>, usize) {
    let (name_error, error) = state.read_with(cx, |state, _| {
        (
            state.name_error.as_ref().map(ToString::to_string),
            state.error.as_ref().map(ToString::to_string),
        )
    });
    (name_error, error, notice_count(cx))
}

/// Nothing was submitted: the create dialog's editor is still open and not saving.
fn assert_still_creating(state: &Entity<ResourceEditorState>, cx: &VisualTestContext) {
    state.read_with(cx, |state, _| {
        assert!(matches!(
            state.intent(),
            Some(ResourceAuthoringIntent::Create)
        ));
        assert!(!state.is_saving(), "nothing was submitted");
    });
}

/// Creating a Skill with a name another Skill has says so once, on the name, and nowhere else.
#[gpui::test]
fn a_create_with_a_taken_name_says_so_once_on_the_name(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let (view, cx) = open_library(cx, &library);
        let (editor, state) = editor(&view, cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.new_resource_of_kind(ResourceKind::Skill, window, cx);
        });
        settle_library(cx);
        // A new Skill loads on its own, so it is described.
        set_fields(&state, "Review", Some("Reviews a pull request."), cx);
        save(&view, &editor, cx);

        assert_eq!(
            reported(&state, cx),
            (
                Some("A skill named “Review” already exists.".to_owned()),
                None,
                0
            )
        );
        Ok(())
    })());
}

/// A new Skill that loads on its own (the default) and has no description is refused on the
/// description field; nothing is created and nothing else is said.
#[gpui::test]
fn a_new_automatic_skill_without_a_description_is_refused_on_the_description(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        let (editor, state) = editor(&view, cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.new_resource_of_kind(ResourceKind::Skill, window, cx);
        });
        settle_library(cx);
        set_name(&state, "Review", cx);
        save(&view, &editor, cx);

        assert_eq!(reported(&state, cx), (None, None, 0));
        assert_eq!(
            state.read_with(cx, |state, _| state
                .description_error
                .as_ref()
                .map(ToString::to_string)),
            Some(DESCRIPTION_REQUIRED.to_owned())
        );
        assert_still_creating(&state, cx);

        // Turning automatic invocation off lets it go without one.
        editor.update_in(cx, |editor, _, cx| {
            editor.set_create_model_invocation(false, cx);
        });
        assert_eq!(
            state.read_with(cx, |state, _| state.description_error.clone()),
            None
        );
        Ok(())
    })());
}

/// The create dialog's name says the command Claude Code will call the new Skill by, from the
/// plugin name in use and the capped identifier; a name with nothing to derive it from is said
/// on the name instead, and not created.
#[gpui::test]
fn the_create_dialog_says_the_derived_command_under_the_name(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        let (editor, state) = editor(&view, cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.new_resource_of_kind(ResourceKind::Skill, window, cx);
        });
        settle_library(cx);
        let shown = |cx: &mut VisualTestContext| {
            editor.read_with(cx, |editor, cx| {
                let state = editor.state().read(cx);
                invocation_line(
                    editor.creation().plugin_name(),
                    state.kind(),
                    &state.current_draft(cx).name,
                )
            })
        };
        set_name(
            &state,
            "Review pull requests for security regressions and summarize the risky changes, thank you",
            cx,
        );
        assert_eq!(
            shown(cx).as_deref(),
            Some(
                "Claude Code calls it /kitling:review-pull-requests-for-security-regressions-and-summarize-the"
            )
        );

        set_name(&state, "你好", cx);
        assert_eq!(shown(cx), None);
        assert_eq!(
            reported(&state, cx),
            (Some(NAME_WITHOUT_ASCII_LETTER_OR_DIGIT.to_owned()), None, 0)
        );
        editor.update_in(cx, |editor, _, cx| {
            editor.set_create_model_invocation(false, cx);
        });
        save(&view, &editor, cx);
        assert_eq!(
            reported(&state, cx),
            (Some(NAME_WITHOUT_ASCII_LETTER_OR_DIGIT.to_owned()), None, 0)
        );
        assert_still_creating(&state, cx);
        Ok(())
    })());
}

/// Renaming a Skill in the editor sheet to another Skill's name says so once, on the name.
#[gpui::test]
fn a_rename_to_a_taken_name_says_so_once_on_the_name(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        library.create_skill("Review", "# Review")?;
        let other = library.create_skill("Other", "# Other")?;
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.resource_route.update(cx, |route, cx| {
                route.select(Some(other.clone()), cx);
                route.request_detail(window, cx);
            });
        });
        settle_library(cx);
        let (editor, state) = editor(&view, cx);
        editor.update_in(cx, |editor, window, cx| {
            assert!(editor.open_resource_editor(false, window, cx));
        });
        settle_library(cx);
        set_name(&state, "Review", cx);
        save(&view, &editor, cx);

        assert_eq!(
            reported(&state, cx),
            (
                Some("A skill named “Review” already exists.".to_owned()),
                None,
                0
            )
        );
        assert_eq!(library.revision_count(&other)?, 1);
        Ok(())
    })());
}
