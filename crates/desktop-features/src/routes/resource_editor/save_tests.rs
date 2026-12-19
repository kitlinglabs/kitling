use super::editor_controller::ResourceEditorController;
use super::state::{
    DESCRIPTION_REQUIRED, EditorDraft, NAME_WITHOUT_ASCII_LETTER_OR_DIGIT, ResourceEditorState,
    invocation_line,
};
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{TempLibrary, check, notice_count, open_library, settle_library};
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use domain::resource::ResourceKind;
use gpui::{Entity, VisualTestContext};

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

fn assert_still_creating(state: &Entity<ResourceEditorState>, cx: &VisualTestContext) {
    state.read_with(cx, |state, _| {
        assert!(matches!(
            state.intent(),
            Some(ResourceAuthoringIntent::Create)
        ));
        assert!(!state.is_saving(), "nothing was submitted");
    });
}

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

#[gpui::test]
fn a_new_skill_saved_before_setup_says_it_reaches_no_harness(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let (view, cx) = open_library(cx, &library);
        let (editor, state) = editor(&view, cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.new_resource_of_kind(ResourceKind::Skill, window, cx);
        });
        settle_library(cx);
        set_fields(&state, "Release notes", Some("Writes release notes."), cx);
        save(&view, &editor, cx);

        let labels = cx.update(|window, cx| {
            _ = window.draw(cx);
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .filter_map(|node| node.label().map(ToOwned::to_owned))
                .collect::<Vec<_>>()
        });
        let saved = labels
            .iter()
            .filter(|label| *label == crate::shell::setup_toasts::SAVED_TO_LIBRARY)
            .count();
        assert_eq!(saved, 1, "{labels:?}");
        assert!(
            !labels
                .iter()
                .any(|label| label.starts_with("Created in Library")),
            "{labels:?}"
        );
        Ok(())
    })());
}
