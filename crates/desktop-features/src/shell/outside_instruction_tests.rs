//! An instruction saved by something other than the Instructions page while the page has it.

use super::*;
use crate::actions::ShowInstructions;
use crate::routes::resource_editor::state::{EditorDraft, EditorSurface, ResourceEditorState};
use crate::test_harness::drawn;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use domain::harness::HarnessId;

fn open_instruction(
    view: &Entity<KitlingDesktop>,
    resource_id: &ResourceId,
    cx: &mut VisualTestContext,
) -> Entity<ResourceEditorState> {
    let editor = view.update_in(cx, |view, window, cx| {
        view.show_instructions(&ShowInstructions, window, cx);
        view.resource_editor(window, cx)
    });
    editor.update_in(cx, |editor, window, cx| {
        editor.open_harness_instruction(HarnessId::Codex, resource_id.clone(), window, cx);
    });
    settle_library(cx);
    editor.read_with(cx, |editor, _| editor.state().clone())
}

/// The Resource open, its text, and the version a save would replace.
fn opened(
    state: &Entity<ResourceEditorState>,
    cx: &VisualTestContext,
) -> Option<(ResourceId, String, domain::identifiers::RevisionId)> {
    state.read_with(cx, |state, cx| match state.intent() {
        Some(ResourceAuthoringIntent::Update {
            resource_id,
            expected_head_revision_id,
            ..
        }) => Some((
            resource_id.clone(),
            state.current_draft(cx).content,
            expected_head_revision_id.clone(),
        )),
        _ => None,
    })
}

fn save_elsewhere(
    library: &TempLibrary,
    view: &Entity<KitlingDesktop>,
    resource_id: &ResourceId,
    content: &str,
    cx: &mut VisualTestContext,
) -> TestResult {
    let head = library.head(resource_id)?;
    library.update_skill(resource_id, "Codex instructions", content, &head)?;
    deliver_canonical_change(view, resource_id, cx)
}

#[gpui::test]
fn an_unedited_instruction_shows_what_was_saved_elsewhere(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let id = library.create_harness_instruction(HarnessId::Codex, "Be brief.")?;
        let (view, cx) = open_library(cx, &library);
        let state = open_instruction(&view, &id, cx);
        assert_eq!(
            opened(&state, cx),
            Some((id.clone(), "Be brief.".to_owned(), library.head(&id)?))
        );

        save_elsewhere(&library, &view, &id, "Be thorough.", cx)?;
        assert_eq!(
            opened(&state, cx),
            Some((id.clone(), "Be thorough.".to_owned(), library.head(&id)?))
        );
        let surface = |cx: &VisualTestContext| state.read_with(cx, |state, _| state.surface());
        assert_eq!(surface(cx), EditorSurface::Preview, "still open to read");

        state.update_in(cx, |state, window, cx| {
            state.set_surface(EditorSurface::Markdown, window, cx);
        });
        save_elsewhere(&library, &view, &id, "Be careful.", cx)?;
        assert_eq!(
            opened(&state, cx).map(|(_, content, _)| content).as_deref(),
            Some("Be careful.")
        );
        assert_eq!(surface(cx), EditorSurface::Markdown, "still open to edit");
        Ok(())
    })());
}

#[gpui::test]
fn an_edited_instruction_says_at_once_that_it_was_saved_elsewhere(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let id = library.create_harness_instruction(HarnessId::Codex, "Be brief.")?;
        let first = library.head(&id)?;
        let (view, cx) = open_library(cx, &library);
        let state = open_instruction(&view, &id, cx);
        state.update_in(cx, |state, window, cx| {
            let draft = EditorDraft {
                content: "Be kind.".to_owned(),
                ..state.current_draft(cx)
            };
            state.set_values(&draft, window, cx);
            state.input_changed(cx);
        });

        save_elsewhere(&library, &view, &id, "Be thorough.", cx)?;
        assert_eq!(opened(&state, cx), Some((id, "Be kind.".to_owned(), first)));
        assert!(drawn("editor-keep-own-version", cx));
        Ok(())
    })());
}

#[gpui::test]
fn an_instruction_changed_while_another_was_open_opens_as_it_is_now(cx: &mut gpui::TestAppContext) {
    check((|| {
        let library = TempLibrary::new()?;
        let codex = library.create_harness_instruction(HarnessId::Codex, "Be brief.")?;
        let claude = library.create_harness_instruction(HarnessId::ClaudeCode, "Be calm.")?;
        let (view, cx) = open_library(cx, &library);
        open_instruction(&view, &codex, cx);
        open_instruction(&view, &claude, cx);
        save_elsewhere(&library, &view, &codex, "Be thorough.", cx)?;

        let state = open_instruction(&view, &codex, cx);
        assert_eq!(
            opened(&state, cx),
            Some((
                codex.clone(),
                "Be thorough.".to_owned(),
                library.head(&codex)?
            ))
        );
        Ok(())
    })());
}
