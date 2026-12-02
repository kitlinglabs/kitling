//! Tests for `context_view.rs`.

use super::*;
use domain::content_proposal::{ContextSave, NoteChange};
use domain::identifiers::{ContextCollectionId, ContextFileId, ProjectId};
use domain::prompt_context::{
    ContentFormat, ContextCollectionSummary, ContextDocumentSummary, ContextFile, ContextFileStatus,
};
use engine::contexts::{RenderedFile, RenderedNote};
use gpui::{TestAppContext, VisualTestContext};

const AT: &str = "2026-10-07T00:00:00.000Z";

type Route = Entity<LibraryRoute>;

fn build(cx: &mut TestAppContext) -> (Entity<ContextView>, Route, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let window = cx.add_empty_window();
    let (view, route) = window.update(|window, cx| {
        let library = crate::routes::library::library_session_controller::LibrarySessionController::unattached(window, cx);
        let search = cx.new(|cx| InputState::new(window, cx));
        let route = cx.new(|cx| LibraryRoute::new(search, cx));
        let view = cx.new(|cx| ContextView::new(&library, &route, window, cx));
        (view, route)
    });
    (view, route, window)
}

fn summary(id: &str, project: Option<&str>) -> ContextCollectionSummary {
    ContextCollectionSummary {
        id: desktop_app::test_id(id),
        title: id.to_uppercase(),
        slug: id.into(),
        description: String::new(),
        project_id: project.map(desktop_app::test_id::<ProjectId>),
        document_count: 0,
        file_count: 0,
        token_count: 0,
        created_at: AT.into(),
        updated_at: AT.into(),
    }
}

fn page(entries: Vec<ContextCollectionSummary>) -> ContextCollectionPage {
    ContextCollectionPage {
        offset: 0,
        limit: entries.len(),
        query: String::new(),
        total_count: entries.len(),
        entries,
    }
}

fn note(path: &str, updated_at: &str) -> ContextDocumentSummary {
    ContextDocumentSummary {
        id: desktop_app::test_id(format!("document-{}", path.replace('.', "-"))),
        collection_id: desktop_app::test_id("work"),
        relative_path: path.into(),
        name: path.into(),
        description: String::new(),
        content_format: ContentFormat::Markdown,
        digest: "digest".into(),
        token_count: 10,
        updated_at: updated_at.into(),
    }
}

fn file(path: &str) -> ContextFile {
    ContextFile {
        id: desktop_app::test_id::<ContextFileId>(format!(
            "file-{}",
            path.replace(['.', '/'], "-")
        )),
        collection_id: desktop_app::test_id::<ContextCollectionId>("work"),
        path: desktop_app::test_id(path),
        recorded_digest: desktop_app::test_id("old"),
        token_count: 7,
        recorded_at: AT.into(),
    }
}

fn detail(documents: Vec<ContextDocumentSummary>, files: Vec<ContextFile>) -> ContextCollection {
    ContextCollection {
        id: desktop_app::test_id("work"),
        title: "Work".into(),
        slug: "work".into(),
        description: String::new(),
        project_id: None,
        documents,
        files,
        created_at: AT.into(),
        updated_at: AT.into(),
    }
}

fn proposed_note(path: &str, body: &str) -> NoteChange {
    NoteChange {
        path: path.into(),
        body: body.into(),
        name: None,
    }
}

#[gpui::test]
fn note_edits_are_unsaved_until_they_match_the_saved_note(cx: &mut TestAppContext) {
    let (view, _, window) = build(cx);
    let body = window.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.accept_document(
                desktop_app::content_authoring::fixtures::document("original"),
                window,
                cx,
            );
            view.document_body.clone()
        })
    });
    window.run_until_parked();
    window.update(|_, cx| assert_eq!(view.read(cx).lifecycle_state(), (false, false)));
    for (text, dirty) in [("edited", true), ("original", false)] {
        window.update(|window, cx| {
            body.update(cx, |body, cx| {
                body.set_value(text, window, cx);
                cx.emit(InputEvent::Change);
            });
        });
        window.run_until_parked();
        window.update(|_, cx| assert_eq!(view.read(cx).lifecycle_state(), (dirty, false)));
    }
}

#[gpui::test]
fn saving_without_a_library_keeps_the_edits(cx: &mut TestAppContext) {
    let (view, _, window) = build(cx);
    window.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.accept_document(
                desktop_app::content_authoring::fixtures::document("original"),
                window,
                cx,
            );
            view.document_body
                .update(cx, |body, cx| body.set_value("Unsaved note", window, cx));
            view.save(window, cx);
            assert_eq!(view.lifecycle_state(), (true, false));
            assert_eq!(view.document_body.read(cx).value().as_str(), "Unsaved note");
        });
    });
}

#[gpui::test]
fn a_project_shows_its_own_contexts_and_those_without_one(cx: &mut TestAppContext) {
    let (view, route, window) = build(cx);
    window.update(|_, cx| {
        view.update(cx, |view, _| {
            view.collections.pages_mut().accept(page(vec![
                summary("shared", None),
                summary("app", Some("project-app")),
                summary("site", Some("project-site")),
            ]));
            view.project_rows();
        });
    });
    let shown = |window: &mut VisualTestContext| {
        window.update(|_, cx| {
            view.read(cx)
                .visible_collections()
                .map(|context| context.slug.clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(shown(window), ["shared", "app", "site"], "across projects");
    window.update(|_, cx| {
        route.update(cx, |route, cx| {
            route.set_workspace_selection(WorkspaceSelection::Project("project-app".into()));
            cx.notify();
        });
    });
    window.run_until_parked();
    assert_eq!(shown(window), ["shared", "app"]);
}

#[gpui::test]
fn file_rows_show_the_status_the_render_found(cx: &mut TestAppContext) {
    let (view, _, window) = build(cx);
    window.update(|_, cx| {
        view.update(cx, |view, _| {
            view.set_detail(Some(Arc::new(detail(
                vec![note("brief.md", AT)],
                vec![file("src/lib.rs"), file("gone.md")],
            ))));
            view.set_rendered(Some(Arc::new(RenderedContext {
                id: "work".into(),
                slug: "work".into(),
                title: "Work".into(),
                text: String::new(),
                token_count: 99,
                notes: vec![RenderedNote {
                    relative_path: "brief.md".into(),
                    token_count: 10,
                }],
                files: vec![
                    RenderedFile {
                        path: "gone.md".into(),
                        status: ContextFileStatus::Missing,
                        token_count: 0,
                    },
                    RenderedFile {
                        path: "src/lib.rs".into(),
                        status: ContextFileStatus::Changed,
                        token_count: 12,
                    },
                ],
            })));
            let rows = view
                .file_rows()
                .iter()
                .map(|row| (row.path.clone(), row.status))
                .collect::<Vec<_>>();
            assert_eq!(
                rows,
                [
                    ("gone.md".to_owned(), Some(ContextFileStatus::Missing)),
                    ("src/lib.rs".to_owned(), Some(ContextFileStatus::Changed)),
                ]
            );
            assert_eq!(
                view.loaded_token_count(view.note_rows(), view.file_rows()),
                99,
                "the render's size is the loaded size"
            );
        });
    });
}

/// Render reads the rows built when the open Context last changed, so a keystroke in the note
/// editor, which re-renders the view, does not sort them again.
#[gpui::test]
fn rows_are_built_once_per_change_of_the_open_context(cx: &mut TestAppContext) {
    let (view, _, window) = build(cx);
    window.update(|_, cx| {
        view.update(cx, |view, _| {
            view.set_detail(Some(Arc::new(detail(
                vec![note("b.md", AT), note("a.md", AT)],
                vec![file("z.rs"), file("y.rs")],
            ))));
            let (notes, again) = (view.note_rows(), view.note_rows());
            assert!(
                std::ptr::eq(notes.as_ptr(), again.as_ptr()),
                "note rows are reused"
            );
            let (files, again) = (view.file_rows(), view.file_rows());
            assert!(
                std::ptr::eq(files.as_ptr(), again.as_ptr()),
                "file rows are reused"
            );
        });
    });
}

#[test]
fn the_load_command_names_the_context_prompt() {
    assert_eq!(
        load_command("prompts-work"),
        "/mcp__kitling__ctx-prompts-work"
    );
}

/// A Library holding the "Work" Context with `notes` (path, body), opened in a window showing
/// Contexts.
fn open_work_context<'a>(
    cx: &'a mut TestAppContext,
    library: &crate::test_harness::TempLibrary,
    notes: &[(&str, &str)],
) -> (
    ContextCollection,
    Entity<ContextView>,
    &'a mut VisualTestContext,
) {
    let work = library
        .save_context(ContextSave {
            title: Some("Work".into()),
            notes: notes
                .iter()
                .map(|(path, body)| proposed_note(path, body))
                .collect(),
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("save the Work context: {error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, library);
    let view = shell.update_in(cx, |shell, window, cx| {
        shell.show_contexts(&crate::actions::ShowContexts, window, cx);
        shell.context_view(window, cx)
    });
    crate::test_harness::settle_library(cx);
    (work, view, cx)
}

fn document_id(context: &ContextCollection, path: &str) -> String {
    context
        .documents
        .iter()
        .find(|document| document.relative_path == path)
        .map_or_else(
            || panic!("{path} is in the Context"),
            |document| document.id.to_string(),
        )
}

/// A note row is a focusable control: Enter and Space open the note, as a click does.
#[gpui::test]
fn note_rows_open_their_note_from_the_keyboard(cx: &mut TestAppContext) {
    let library = crate::test_harness::TempLibrary::new()
        .unwrap_or_else(|error| panic!("temporary library: {error}"));
    let (work, view, cx) = open_work_context(
        cx,
        &library,
        &[("brief.md", "Brief"), ("rules.md", "Rules")],
    );
    view.update_in(cx, |view, window, cx| {
        view.select_collection(work.id.as_str(), window, cx);
    });
    crate::test_harness::settle_library(cx);
    for (index, (key, path)) in [("enter", "brief.md"), ("space", "rules.md")]
        .into_iter()
        .enumerate()
    {
        let row = gpui::ElementId::from(("context-note", index));
        let focused = (0..200).any(|_| {
            cx.update(|window, cx| {
                window.focus_next(cx);
                window.draw(cx).clear(cx);
                gpui_base::test_support::find(window, &[], &row)
                    .is_some_and(|node| node.focused() == Some(true))
            })
        });
        assert!(focused, "the {path} row takes keyboard focus");
        desktop_ui::press(cx, key);
        crate::test_harness::settle_library(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(
                view.selected_document_id.as_deref(),
                Some(document_id(&work, path).as_str()),
                "{key} opens {path}"
            );
            assert_eq!(view.document_body.read(cx).value().as_str(), {
                if path == "brief.md" { "Brief" } else { "Rules" }
            });
        });
    }
}

/// The open Context's list row shows the total its header shows (the loaded size, which
/// includes what loading adds around the notes), and every bare size names itself as tokens.
/// The header's two copy actions copy different things and say which.
#[gpui::test]
fn sizes_agree_with_the_header_and_say_they_are_tokens(cx: &mut TestAppContext) {
    let library = crate::test_harness::TempLibrary::new()
        .unwrap_or_else(|error| panic!("temporary library: {error}"));
    let (work, view, cx) = open_work_context(cx, &library, &[("brief.md", "Brief")]);
    view.update_in(cx, |view, window, cx| {
        view.select_collection(work.id.as_str(), window, cx);
    });
    crate::test_harness::settle_library(cx);
    let (header, stored) = view.read_with(cx, |view, _| {
        (
            view.loaded_token_count(view.note_rows(), view.file_rows()),
            work.token_count(),
        )
    });
    assert_ne!(header, stored, "loading adds to the notes' own size");
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let node = |id: gpui::ElementId| desktop_ui::rendered_node(window, id);
        let row = node(crate::test_harness::nth_keyed(
            "context-row-item",
            0,
            window,
        ));
        assert_eq!(
            row.label().map(str::to_owned),
            Some(format!("Work, ~{}", crate::presenters::token_label(header)))
        );
        assert_eq!(
            node(crate::test_harness::nth_keyed(
                "context-row-tokens",
                0,
                window
            ))
            .label()
            .map(str::to_owned),
            Some(format!("~{}", crate::presenters::token_label(header)))
        );
        let note_tokens = work.documents[0].token_count;
        assert_eq!(
            node(("context-note-tokens", 0usize).into())
                .label()
                .map(str::to_owned),
            Some(format!("~{}", crate::presenters::token_label(note_tokens)))
        );
        assert_eq!(node("copy-context".into()).label(), Some("Copy context"));
        assert_eq!(
            node("copy-context-command".into()).label(),
            Some("Copy command")
        );
    });
}

/// The "Work" Context with one note, opened with that note in the editor and edited, in a shell.
fn open_edited_note<'a>(
    cx: &'a mut TestAppContext,
    library: &crate::test_harness::TempLibrary,
) -> (
    Entity<crate::shell::desktop_shell::KitlingDesktop>,
    Entity<ContextView>,
    &'a mut VisualTestContext,
) {
    use crate::test_harness::{open_library, settle_library};
    let work = library
        .save_context(ContextSave {
            title: Some("Work".into()),
            notes: vec![proposed_note("rules.md", "Rules")],
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("save the Work context: {error}"));
    let (shell, cx) = open_library(cx, library);
    let view = shell.update_in(cx, |shell, window, cx| {
        shell.show_contexts(&crate::actions::ShowContexts, window, cx);
        shell.context_view(window, cx)
    });
    settle_library(cx);
    let note = document_id(&work, "rules.md");
    view.update_in(cx, |view, window, cx| {
        view.select_collection(work.id.as_str(), window, cx);
    });
    settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.select_document(&note, window, cx);
    });
    settle_library(cx);
    assert!(
        view.read_with(cx, |view, _| view.authoring.baseline().is_some()),
        "the note did not open"
    );
    type_note("Edited", &view, cx);
    (shell, view, cx)
}

fn type_note(text: &str, view: &Entity<ContextView>, cx: &mut VisualTestContext) {
    let text = text.to_owned();
    view.update_in(cx, |view, window, cx| {
        view.document_body.update(cx, |body, cx| {
            body.set_value(text, window, cx);
            cx.emit(InputEvent::Change);
        });
    });
    cx.run_until_parked();
}

fn reopen_shell(
    shell: &crate::shell::desktop_shell::KitlingDesktop,
    window: &Window,
    cx: &mut Context<crate::shell::desktop_shell::KitlingDesktop>,
) {
    shell
        .library
        .update(cx, |library, cx| library.open_library(window, cx));
}

/// The save committed across a re-open, and its answer says so: the baseline moves, so the next
/// save does not conflict with the save before it.
#[gpui::test]
fn a_note_save_answered_after_a_reopen_moves_the_baseline(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            view.save_document(window, cx);
            assert!(view.authoring.is_saving(), "the save was not submitted");
        });
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.authoring.is_saving(), "the save never ended");
        assert_eq!(
            view.authoring.baseline().map(|note| note.body.as_str()),
            Some("Edited"),
            "the committed save left the baseline stale"
        );
        assert!(!view.authoring.is_dirty());
    });

    type_note("Edited again", &view, cx);
    view.update_in(cx, |view, window, cx| view.save_document(window, cx));
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.error, None, "the next save was refused");
        assert_eq!(
            view.authoring.baseline().map(|note| note.body.as_str()),
            Some("Edited again"),
        );
    });
}

/// Text typed behind a save in flight is not what committed: it stays, unsaved, across a re-open.
#[gpui::test]
fn text_typed_behind_a_note_save_stays_dirty_after_a_reopen(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            view.save_document(window, cx);
            view.document_body.update(cx, |body, cx| {
                body.set_value("Newer", window, cx);
                cx.emit(InputEvent::Change);
            });
        });
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, cx| {
        assert!(!view.authoring.is_saving(), "the save never ended");
        assert_eq!(
            view.authoring.baseline().map(|note| note.body.as_str()),
            Some("Edited"),
            "the committed save left the baseline stale"
        );
        assert_eq!(view.document_body.read(cx).value().as_str(), "Newer");
        assert!(view.authoring.is_dirty());
    });
}

/// A save of the old Library answers after a switch: the new Library's editor is not touched.
#[gpui::test]
fn a_note_save_answered_after_a_switch_does_not_reach_the_new_library(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| view.save_document(window, cx));
        shell.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.authoring.is_saving());
        assert_eq!(view.error, None);
        assert!(view.authoring.baseline().is_none());
        assert_eq!(view.selected_collection_id, None);
    });
}

/// The read of a chosen note went with the old subscription: the attach reads it again, rather
/// than leave the note unopened with a row that does nothing when clicked.
#[gpui::test]
fn a_note_read_in_flight_at_a_reopen_still_opens(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let work = library
        .save_context(ContextSave {
            title: Some("Work".into()),
            notes: vec![
                proposed_note("brief.md", "Brief"),
                proposed_note("rules.md", "Rules"),
            ],
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("save the Work context: {error}"));
    let (shell, cx) = open_library(cx, &library);
    let view = shell.update_in(cx, |shell, window, cx| {
        shell.show_contexts(&crate::actions::ShowContexts, window, cx);
        shell.context_view(window, cx)
    });
    settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.select_collection(work.id.as_str(), window, cx);
    });
    settle_library(cx);
    let rules = document_id(&work, "rules.md");
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            view.select_document(&rules, window, cx);
            assert!(view.authoring.baseline().is_none(), "the read was cached");
        });
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.selected_document_id.as_deref(), Some(rules.as_str()));
        assert_eq!(
            view.authoring
                .baseline()
                .map(|document| document.id.to_string()),
            Some(rules.clone()),
            "the note never opened"
        );
        assert_eq!(view.document_body.read(cx).value().as_str(), "Rules");
    });
}

/// The editor is disabled while a Context change is in flight, so the keystrokes a rename's answer
/// could overwrite never reach the note.
#[gpui::test]
fn a_note_being_renamed_takes_no_typing(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    use gpui::EntityInputHandler as _;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    view.update_in(cx, |view, window, cx| view.save_document(window, cx));
    settle_library(cx);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_contexts(&crate::actions::ShowContexts, window, cx);
    });
    view.update_in(cx, |view, window, cx| {
        let document = view
            .authoring
            .baseline()
            .cloned()
            .unwrap_or_else(|| panic!("a note is open"));
        assert!(!view.authoring.is_dirty(), "the rename starts clean");
        assert!(view.submit_mutation(
            ContextAuthoringSession::rename_document(&document, "renamed".to_owned()),
            window,
            cx,
        ));
    });
    // The next frame, then a keystroke as the platform's input handler delivers it.
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.update_in(cx, |view, window, cx| {
        assert!(view.mutating, "the rename answered before the keystroke");
        view.document_body.update(cx, |body, cx| {
            body.replace_text_in_range(Some(0..0), "typed ", window, cx);
        });
    });
    view.read_with(cx, |view, cx| {
        assert_eq!(
            view.document_body.read(cx).value().as_str(),
            "Edited",
            "the editor took typing behind a rename, which its answer would overwrite"
        );
    });
    settle_library(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.error, None);
        assert_eq!(
            view.authoring
                .baseline()
                .map(|document| document.name.as_str()),
            Some("renamed")
        );
        assert_eq!(view.document_body.read(cx).value().as_str(), "Edited");
    });
}

/// Deleting the open note committed across a re-open: the editor leaves it, rather than offer a
/// save over something that is gone.
#[gpui::test]
fn a_context_mutation_answered_after_a_reopen_applies(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            let document = view
                .authoring
                .baseline()
                .cloned()
                .unwrap_or_else(|| panic!("a note is open"));
            assert!(view.submit_mutation(
                ContextMutation::DeleteDocument {
                    id: document.id.to_string(),
                    expected: engine::content::ContentPrecondition::from_document(&document),
                },
                window,
                cx,
            ));
        });
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.mutating, "the mutation never ended");
        assert_eq!(view.error, None);
        assert!(
            view.authoring.baseline().is_none(),
            "the deleted note stayed open"
        );
        assert_eq!(view.selected_document_id, None);
    });
}

/// A mutation of the old Library answers after a switch: the new Library's page is not touched.
#[gpui::test]
fn a_context_mutation_answered_after_a_switch_does_not_reach_the_new_library(
    cx: &mut TestAppContext,
) {
    use crate::test_harness::{TempLibrary, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            let collection = view
                .detail
                .clone()
                .unwrap_or_else(|| panic!("a Context is open"));
            assert!(view.submit_mutation(
                ContextMutation::UpdateCollection {
                    id: collection.id.to_string(),
                    title: "Renamed".into(),
                    description: collection.description.clone(),
                    project_id: ProjectChange::Keep,
                    expected_updated_at: collection.updated_at.clone(),
                },
                window,
                cx,
            ));
        });
        shell.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.mutating);
        assert_eq!(view.error, None);
        assert!(view.detail.is_none(), "the old Library's Context came back");
        assert_eq!(view.selected_collection_id, None);
    });
}

/// Deleting the open Context committed across a re-open. Its row goes too, so the page does not
/// open the deleted Context again as the first one listed.
#[gpui::test]
fn a_context_deleted_across_a_reopen_stays_gone(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            let collection = view
                .detail
                .clone()
                .unwrap_or_else(|| panic!("a Context is open"));
            assert!(view.submit_mutation(
                ContextMutation::DeleteCollection {
                    id: collection.id.to_string(),
                    expected_updated_at: collection.updated_at.clone(),
                },
                window,
                cx,
            ));
        });
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.error, None);
        assert_eq!(
            view.selected_collection_id, None,
            "the deleted Context came back"
        );
        assert!(view.visible.is_empty(), "the deleted Context is listed");
    });
}

/// Deleting the open Context while the list's re-read fails: the kept rows still name it, but
/// it is neither listed nor opened again, and the other Context opens in its place.
#[gpui::test]
fn a_context_deleted_while_the_list_fails_to_refresh_stays_gone(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .save_context(ContextSave {
            title: Some("Home".into()),
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("save the Home context: {error}"));
    let (_, view, cx) = open_work_context(cx, &library, &[]);
    let (deleted, kept) = view.read_with(cx, |view, _| {
        let open = view
            .detail
            .clone()
            .unwrap_or_else(|| panic!("a Context is open"));
        let other = view
            .visible_collections()
            .find(|context| context.id != open.id)
            .map_or_else(
                || panic!("two Contexts are listed"),
                |context| context.id.to_string(),
            );
        (open, other)
    });
    fault_in(&[page_fault(FaultAnswer::Fail).after_rows()], cx);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            assert!(view.submit_mutation(
                ContextMutation::DeleteCollection {
                    id: deleted.id.to_string(),
                    expected_updated_at: deleted.updated_at.clone(),
                },
                window,
                cx,
            ));
        });
    });
    crate::test_harness::settle_library(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.selected_collection_id.as_deref(),
            Some(kept.as_str()),
            "the other Context opens, never the deleted one"
        );
        assert!(
            view.visible_collections()
                .all(|context| context.id != deleted.id),
            "the deleted Context is listed"
        );
    });
    assert!(drawn("contexts-refresh-failed", cx), "the list says so");
    assert!(
        !drawn("context-refresh-failed", cx),
        "no refresh error for the deleted Context"
    );
}

/// Back onto a history entry naming a Context deleted since: Contexts shows without it, as an
/// entry naming no Context would, and the entry is rewritten to what the view shows.
#[gpui::test]
fn history_never_reopens_a_deleted_context(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .save_context(ContextSave {
            title: Some("Home".into()),
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("save the Home context: {error}"));
    let work = library
        .save_context(ContextSave {
            title: Some("Work".into()),
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("save the Work context: {error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    let view = shell.update_in(cx, |shell, window, cx| {
        shell.show_contexts(&crate::actions::ShowContexts, window, cx);
        shell.context_view(window, cx)
    });
    crate::test_harness::settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.select_collection(work.id.as_str(), window, cx);
    });
    crate::test_harness::settle_library(cx);
    // History: Library, Contexts with Work open, Library, Contexts with Work open.
    shell.update_in(cx, |shell, window, cx| {
        shell.show_resources(&crate::actions::ShowResources, window, cx);
        shell.show_contexts(&crate::actions::ShowContexts, window, cx);
    });
    crate::test_harness::settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        assert!(view.submit_mutation(
            ContextMutation::DeleteCollection {
                id: work.id.to_string(),
                expected_updated_at: work.updated_at.clone(),
            },
            window,
            cx,
        ));
    });
    crate::test_harness::settle_library(cx);

    step_history(&shell, true, cx);
    step_history(&shell, true, cx);
    crate::test_harness::settle_library(cx);

    assert_eq!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        desktop_app::navigation::Route::Contexts
    );
    view.read_with(cx, |view, _| {
        assert_ne!(
            view.selected_collection_id.as_deref(),
            Some(work.id.as_str()),
            "Back reopened the deleted Context"
        );
        assert!(
            view.detail
                .as_ref()
                .is_none_or(|detail| detail.id != work.id),
            "the deleted Context is shown"
        );
    });
    let [entry, shown] = history_and_view_context(&shell, &view, cx);
    assert_eq!(entry, shown, "the history and the view disagree");
}

/// Back onto a history entry naming a Context deleted elsewhere (another window, an agent), so
/// this view never saw it go: its read answering not found closes it, as an entry naming no
/// Context would, without showing it or a refresh error for it, and the entry is rewritten to
/// what the view shows.
#[gpui::test]
fn history_never_reopens_a_context_deleted_elsewhere(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .save_context(ContextSave {
            title: Some("Home".into()),
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("save the Home context: {error}"));
    let work = library
        .save_context(ContextSave {
            title: Some("Work".into()),
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("save the Work context: {error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    let view = shell.update_in(cx, |shell, window, cx| {
        shell.show_contexts(&crate::actions::ShowContexts, window, cx);
        shell.context_view(window, cx)
    });
    crate::test_harness::settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.select_collection(work.id.as_str(), window, cx);
    });
    crate::test_harness::settle_library(cx);
    // History: Library, Contexts with Work open, Library.
    shell.update_in(cx, |shell, window, cx| {
        shell.show_resources(&crate::actions::ShowResources, window, cx);
    });
    crate::test_harness::settle_library(cx);
    // Deleted through the Library itself, as an agent would: this window is never told.
    library
        .mutate_context(
            &ContextMutation::DeleteCollection {
                id: work.id.to_string(),
                expected_updated_at: work.updated_at.clone(),
            },
            &engine::operation::Actor::app(),
        )
        .unwrap_or_else(|error| panic!("delete the Work context: {error}"));

    step_history(&shell, true, cx);
    crate::test_harness::settle_library(cx);

    assert_eq!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        desktop_app::navigation::Route::Contexts
    );
    view.read_with(cx, |view, _| {
        assert_ne!(
            view.selected_collection_id.as_deref(),
            Some(work.id.as_str()),
            "Back reopened the Context deleted elsewhere"
        );
        assert!(
            view.detail
                .as_ref()
                .is_none_or(|detail| detail.id != work.id),
            "the deleted Context is shown"
        );
        assert_eq!(view.detail_failure, None, "an error is shown for it");
        assert!(
            view.visible_collections()
                .all(|context| context.id != work.id),
            "the deleted Context is listed"
        );
    });
    let [entry, shown] = history_and_view_context(&shell, &view, cx);
    assert_eq!(entry, shown, "the history and the view disagree");
}

/// Steps the shell's history Back or Forward, as cmd-[ and cmd-] do.
fn step_history(
    shell: &Entity<crate::shell::desktop_shell::KitlingDesktop>,
    back: bool,
    cx: &mut VisualTestContext,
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

/// The Context and note the history's current entry names, beside those the view has open.
fn history_and_view_context(
    shell: &Entity<crate::shell::desktop_shell::KitlingDesktop>,
    view: &Entity<ContextView>,
    cx: &VisualTestContext,
) -> [(Option<String>, Option<String>); 2] {
    shell.read_with(cx, |shell, cx| {
        let shell_state = shell.shell_state().read(cx);
        let entry = shell_state.history().current();
        let (_, collection, document) = view.read(cx).navigation_state(cx);
        [
            (
                entry.context_collection_id.clone(),
                entry.context_document_id.clone(),
            ),
            (collection, document),
        ]
    })
}

/// Back from an edited note keeps the draft and leaves without asking; Forward returns to it,
/// still unsaved.
#[gpui::test]
fn back_from_an_edited_note_keeps_the_draft(cx: &mut TestAppContext) {
    use crate::test_harness::TempLibrary;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    step_history(&shell, true, cx);
    assert!(!cx.has_pending_prompt(), "Back asks nothing");
    assert_eq!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        desktop_app::navigation::Route::Resources
    );
    view.read_with(cx, |view, cx| {
        assert_eq!(view.document_body.read(cx).value().as_str(), "Edited");
        assert!(view.has_unsaved_changes(), "Back dropped the edits");
    });
    let [entry, shown] = history_and_view_context(&shell, &view, cx);
    assert_eq!(entry, shown, "the history and the view disagree");

    step_history(&shell, false, cx);
    assert_eq!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        desktop_app::navigation::Route::Contexts
    );
    view.read_with(cx, |view, cx| {
        assert_eq!(view.document_body.read(cx).value().as_str(), "Edited");
        assert!(view.has_unsaved_changes());
        assert_eq!(view.error, None);
    });
    let [entry, shown] = history_and_view_context(&shell, &view, cx);
    assert_eq!(entry, shown, "the history and the view disagree");
}

/// Back while the note saves keeps the save: it stays in flight and its answer moves the
/// baseline.
#[gpui::test]
fn back_during_a_note_save_keeps_the_save(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.save_document(window, cx);
        assert!(view.authoring.is_saving(), "the save was not submitted");
    });
    shell.update_in(cx, |shell, window, cx| {
        shell.navigate_back(&crate::actions::NavigateBack, window, cx);
    });
    assert!(
        view.read_with(cx, |view, _| view.authoring.is_saving()),
        "Back ended the save while it was in flight"
    );
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.authoring.is_saving(), "the save never ended");
        assert_eq!(
            view.authoring.baseline().map(|note| note.body.as_str()),
            Some("Edited"),
            "the save's answer was dropped"
        );
        assert!(!view.authoring.is_dirty());
    });
}

/// A name dialog left open across a Library switch: its Save never reaches the new Library,
/// even when that Library holds the same Context (a twin).
#[gpui::test]
fn a_text_dialog_saved_after_a_switch_does_not_reach_the_new_library(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, dialog_layers, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    view.update_in(cx, |view, window, cx| view.save_document(window, cx));
    settle_library(cx);
    let twin = library
        .twin()
        .unwrap_or_else(|error| panic!("twin: {error}"));
    view.update_in(cx, ContextView::rename_collection);
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 1, "the rename dialog did not open");
    shell.update_in(cx, |shell, window, cx| {
        shell.switch_to_library(twin.path(), window, cx);
    });
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 1, "the switch closed the dialog");
    cx.update(|window, cx| {
        window.dispatch_action(
            Box::new(gpui_component::dialog::Confirm { secondary: false }),
            cx,
        );
    });
    assert!(
        !view.read_with(cx, |view, _| view.mutating),
        "the old Library's dialog changed the new Library"
    );
    assert_eq!(
        dialog_layers(cx),
        1,
        "the refused dialog closed with its text"
    );
    settle_library(cx);
}

/// Copy waiting on the Context's render across a re-open: the render went with the old
/// subscription, so the attach renders again and the copy still happens, once.
#[gpui::test]
fn a_context_copy_waiting_at_a_reopen_still_copies(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("before".into())));
    shell.update_in(cx, |shell, window, cx| {
        view.update(cx, |view, cx| {
            view.copy_context(cx);
            assert!(view.pending_copy, "the render was not asked for");
        });
        reopen_shell(shell, window, cx);
    });
    settle_library(cx);
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert!(
        copied.is_some_and(|text| text.contains("Rules")),
        "the re-open dropped the copy"
    );
    assert!(
        !view.read_with(cx, |view, _| view.pending_copy),
        "the copy still waits, so a later render would overwrite the clipboard"
    );
}

/// Copy of a Context whose render fails: the copy ends and says so, rather than wait for a later
/// render to overwrite the clipboard unasked.
#[gpui::test]
fn a_context_copy_whose_render_fails_ends(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_shell, view, cx) = open_edited_note(cx, &library);
    let collection = view
        .read_with(cx, |view, _| view.detail.clone())
        .unwrap_or_else(|| panic!("the Context is open"));
    library
        .mutate_context(
            &engine::contexts::ContextMutation::DeleteCollection {
                id: collection.id.to_string(),
                expected_updated_at: collection.updated_at.clone(),
            },
            &engine::operation::Actor::app(),
        )
        .unwrap_or_else(|error| panic!("delete the Context elsewhere: {error}"));
    view.update(cx, ContextView::copy_context);
    settle_library(cx);
    view.read_with(cx, |view, _| {
        assert!(
            !view.pending_copy,
            "the failed copy still waits, so a later render would overwrite the clipboard"
        );
        assert!(view.error.is_some(), "the failed copy said nothing");
    });
}

/// A change asked for while the Library re-opens (a dismissal, an import) cannot be sent: the
/// view says so rather than drop it silently.
#[gpui::test]
fn a_context_change_refused_while_detached_says_so(cx: &mut TestAppContext) {
    use crate::test_harness::{TempLibrary, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (shell, view, cx) = open_edited_note(cx, &library);
    shell.update_in(cx, |shell, window, cx| reopen_shell(shell, window, cx));
    view.update_in(cx, |view, window, cx| {
        assert!(
            view.collections.request_handle().is_none(),
            "the Library is still attached"
        );
        {
            assert!(!view.submit_mutation(
                ContextMutation::DismissProposal {
                    id: "proposal".into(),
                },
                window,
                cx,
            ));
            assert!(view.error.is_some(), "the refused change said nothing");
        }
    });
    settle_library(cx);
}

/// A Context found by global search opens on Contexts with that Context shown, from another
/// route.
#[gpui::test]
fn a_context_chosen_in_global_search_opens_on_contexts(cx: &mut TestAppContext) {
    use crate::routes::search::global_search_route::GlobalSearchTarget;
    let library = crate::test_harness::TempLibrary::new()
        .unwrap_or_else(|error| panic!("temporary library: {error}"));
    let work = library
        .save_context(ContextSave {
            title: Some("Work".into()),
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("save the Work context: {error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    crate::test_harness::settle_library(cx);
    assert_ne!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        desktop_app::navigation::Route::Contexts
    );
    shell.update_in(cx, |shell, window, cx| {
        shell.open_global_search_target(GlobalSearchTarget::Context(work.id.clone()), window, cx);
    });
    crate::test_harness::settle_library(cx);
    assert_eq!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        desktop_app::navigation::Route::Contexts
    );
    let view = shell.update_in(
        cx,
        crate::shell::desktop_shell::KitlingDesktop::context_view,
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.selected_collection_id.clone()),
        Some(work.id.to_string())
    );
}

/// Each header copy action confirms on its own button: copying the command leaves the
/// context's copy icon as it was.
#[gpui::test]
fn copying_the_command_confirms_on_the_command_button(cx: &mut TestAppContext) {
    let library = crate::test_harness::TempLibrary::new()
        .unwrap_or_else(|error| panic!("temporary library: {error}"));
    let (work, view, cx) = open_work_context(cx, &library, &[("brief.md", "Brief")]);
    view.update_in(cx, |view, window, cx| {
        view.select_collection(work.id.as_str(), window, cx);
    });
    crate::test_harness::settle_library(cx);
    view.update(cx, ContextView::copy_load_command);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let label = |id: &'static str| {
            desktop_ui::rendered_node(window, id)
                .label()
                .map(str::to_owned)
        };
        assert_eq!(label("copy-context").as_deref(), Some("Copy context"));
        assert_eq!(label("copy-context-command").as_deref(), Some("Copied"));
    });
}

/// New note → Save opens the new note with the keyboard in it, ready to write.
#[gpui::test]
fn a_new_note_takes_the_keyboard(cx: &mut TestAppContext) {
    let library = crate::test_harness::TempLibrary::new()
        .unwrap_or_else(|error| panic!("temporary library: {error}"));
    let (work, view, cx) = open_work_context(cx, &library, &[("brief.md", "Brief")]);
    view.update_in(cx, |view, window, cx| {
        view.select_collection(work.id.as_str(), window, cx);
    });
    crate::test_harness::settle_library(cx);
    let sent = view.update_in(cx, |view, window, cx| {
        view.submit_mutation(
            ContextMutation::CreateDocumentFromName {
                collection_id: work.id.to_string(),
                name: "Plan".into(),
            },
            window,
            cx,
        )
    });
    assert!(sent, "the new note was sent");
    crate::test_harness::settle_library(cx);
    cx.update(|window, cx| {
        let body = view.read(cx).document_body.clone();
        assert!(
            gpui::Focusable::focus_handle(body.read(cx), cx).is_focused(window),
            "the new note's editor has the keyboard"
        );
    });
}

/// Tab and Shift-Tab in the note editor move focus on instead of indenting the note, as in the
/// Prompt editor, so the keyboard is never trapped in the box.
#[gpui::test]
fn tab_leaves_the_note_editor_without_editing_it(cx: &mut TestAppContext) {
    let library = crate::test_harness::TempLibrary::new()
        .unwrap_or_else(|error| panic!("temporary library: {error}"));
    let (work, view, cx) = open_work_context(cx, &library, &[("brief.md", "Brief")]);
    view.update_in(cx, |view, window, cx| {
        view.select_collection(work.id.as_str(), window, cx);
    });
    crate::test_harness::settle_library(cx);
    view.update_in(cx, |view, window, cx| {
        view.select_document(&document_id(&work, "brief.md"), window, cx);
    });
    crate::test_harness::settle_library(cx);
    for key in ["tab", "shift-tab"] {
        cx.update(|window, cx| {
            let body = view.read(cx).document_body.clone();
            body.update(cx, |body, cx| body.focus(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.simulate_keystrokes(key);
        crate::test_harness::settle_library(cx);
        cx.update(|window, cx| {
            let body = view.read(cx).document_body.clone();
            assert_eq!(
                body.read(cx).value().as_str(),
                "Brief",
                "{key} must not edit the note"
            );
            assert!(
                !gpui::Focusable::focus_handle(body.read(cx), cx).is_focused(window),
                "{key} must move focus out of the note"
            );
        });
    }
}

// The page's read states (docs/testing.md, "Routes that read data"), with the Library's reads
// faulted as a verify scenario faults them.

use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault, VerifyFaults};
use std::time::Duration;

/// Whether the element with `id` is painted in the window's next frame.
/// Whether the list draws any Context row.
fn any_context_row(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        !crate::test_harness::keyed_rows("context-row-item", window).is_empty()
    })
}

fn drawn(id: impl Into<gpui::ElementId>, cx: &mut VisualTestContext) -> bool {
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
fn fault(faults: &[ReadFault], cx: &TestAppContext) {
    cx.update(|cx| VerifyFaults::install(cx, faults));
}

fn fault_in(faults: &[ReadFault], cx: &mut VisualTestContext) {
    cx.update(|_, cx| VerifyFaults::install(cx, faults));
}

fn page_fault(answer: FaultAnswer) -> ReadFault {
    ReadFault::content(ContentRead::ContextCollections, answer)
}

/// Clicks the painted element with `id`.
fn click(id: &'static str, cx: &mut VisualTestContext) {
    let center = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, id).bounds().center()
    });
    cx.simulate_click(center, gpui::Modifiers::default());
}

/// The first read fails with nothing loaded: the error and its retry, never "No contexts yet"
/// with an alert above it.
#[gpui::test]
fn a_first_load_failure_is_never_an_empty_state(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    fault(&[page_fault(FaultAnswer::Fail)], cx);
    let (_, _view, cx) = open_work_context(cx, &library, &[]);
    assert!(
        !drawn("contexts-empty-state", cx),
        "a failed read is not empty"
    );
    assert!(!drawn("contexts-error", cx), "no alert above it");
    cx.update(|window, _| {
        let error = desktop_ui::rendered_node(window, "contexts-load-error");
        assert_eq!(error.role(), Some(gpui::Role::Alert));
        assert!(
            error
                .label()
                .is_some_and(|label| label.starts_with("Couldn’t load contexts")),
            "{:?}",
            error.label()
        );
        let retry = desktop_ui::rendered_node(window, "contexts-retry");
        assert_eq!(retry.label(), Some("Try again"));
    });
}

/// Try again clears the error at once and shows the read running.
#[gpui::test]
fn retrying_the_contexts_clears_the_error(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    fault(&[page_fault(FaultAnswer::Fail)], cx);
    let (_, _view, cx) = open_work_context(cx, &library, &[]);
    assert!(drawn("contexts-load-error", cx));
    fault_in(&[page_fault(FaultAnswer::Hold)], cx);
    click("contexts-retry", cx);
    crate::test_harness::settle_library(cx);
    assert!(
        !drawn("contexts-load-error", cx),
        "retrying clears the error"
    );
    assert!(drawn("contexts-loading", cx), "and shows the read running");
}

/// A re-read that fails keeps the Contexts listed and says so above them, with a retry; no
/// full-page error and no alert.
#[gpui::test]
fn a_failed_refresh_keeps_the_contexts(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .save_context(ContextSave {
            title: Some("Work".into()),
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("save the Work context: {error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_contexts(&crate::actions::ShowContexts, window, cx);
    });
    crate::test_harness::settle_library(cx);
    assert!(any_context_row(cx));
    fault_in(&[page_fault(FaultAnswer::Fail)], cx);
    cx.update(|_, cx| {
        let library = shell
            .read(cx)
            .library
            .read(cx)
            .session()
            .subscription()
            .map_or_else(
                || panic!("the Library is attached"),
                |subscription| subscription.library_id().clone(),
            );
        cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
            .handle()
            .invalidate_context_queries_for_test(&library);
    });
    crate::test_harness::settle_library(cx);
    assert!(any_context_row(cx), "the Contexts stay");
    assert!(!drawn("contexts-load-error", cx), "no full-page error");
    assert!(!drawn("context-list-error", cx), "no alert over the list");
    cx.update(|window, _| {
        let status = desktop_ui::rendered_node(window, "contexts-refresh-failed");
        assert_eq!(status.role(), Some(gpui::Role::Status));
        assert_eq!(status.label(), Some("Couldn’t refresh"));
        assert_eq!(
            desktop_ui::rendered_node(window, "contexts-refresh-retry").label(),
            Some("Try again")
        );
    });
}

/// Nothing that says the read failed, or that there is nothing to read, is drawn.
fn assert_quiet(cx: &mut VisualTestContext, step: usize) {
    for id in [
        "contexts-load-error",
        "contexts-refresh-failed",
        "context-list-error",
        "contexts-error",
        "contexts-empty-state",
    ] {
        assert!(!drawn(id, cx), "{id} drawn at step {step}");
    }
}

/// A busy Library is retried quietly, with a growing pause, until the Contexts load; nothing
/// says it failed, or that there are none, while it does.
#[gpui::test]
fn busy_contexts_are_retried_quietly_until_they_load(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    fault(&[page_fault(FaultAnswer::Busy).times(2)], cx);
    let (_, _view, cx) = open_work_context(cx, &library, &[]);
    for step in 0..20 {
        assert_quiet(cx, step);
        cx.executor().advance_clock(Duration::from_millis(100));
        crate::test_harness::settle_library(cx);
    }
    assert!(any_context_row(cx), "the Contexts load");
}

/// A Library still busy after every quiet retry is a failure after all, with Try again.
#[gpui::test]
fn contexts_busy_past_every_retry_become_an_error(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    fault(&[page_fault(FaultAnswer::Busy)], cx);
    let (_, _view, cx) = open_work_context(cx, &library, &[]);
    for _ in 0..6 {
        cx.executor().advance_clock(Duration::from_secs(5));
        crate::test_harness::settle_library(cx);
    }
    assert!(drawn("contexts-load-error", cx));
    assert!(drawn("contexts-retry", cx));
}

/// A Context whose read fails says so in its pane, with a way to read it again, instead of an
/// alert over a spinner that never ends.
#[gpui::test]
fn a_context_that_fails_to_open_offers_a_retry(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    fault(
        &[ReadFault::content(
            ContentRead::ContextCollection,
            FaultAnswer::Fail,
        )],
        cx,
    );
    let (work, view, cx) = open_work_context(cx, &library, &[]);
    assert!(!drawn("context-loading", cx), "the read is over");
    assert!(!drawn("context-error", cx), "no alert");
    cx.update(|window, _| {
        let error = desktop_ui::rendered_node(window, "context-load-error");
        assert_eq!(error.role(), Some(gpui::Role::Alert));
        assert_eq!(
            desktop_ui::rendered_node(window, "context-retry").label(),
            Some("Try again")
        );
    });
    fault_in(&[], cx);
    click("context-retry", cx);
    crate::test_harness::settle_library(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.detail.as_ref().map(|detail| detail.id.clone()),
            Some(work.id.clone()),
            "the retry opened it"
        );
    });
    assert!(!drawn("context-load-error", cx));
}

/// Advances the clock through `steps` pauses of 100 ms, checking after each that nothing says
/// a read failed.
fn advance_quietly(steps: usize, cx: &mut VisualTestContext) {
    for step in 0..steps {
        for id in [
            "context-load-error",
            "context-refresh-failed",
            "context-error",
        ] {
            assert!(!drawn(id, cx), "{id} drawn at step {step}");
        }
        cx.executor().advance_clock(Duration::from_millis(100));
        crate::test_harness::settle_library(cx);
    }
}

/// Advances the clock past every quiet retry.
fn advance_past_every_retry(cx: &mut VisualTestContext) {
    for pause in crate::busy_backoff::BUSY_BACKOFF {
        cx.executor().advance_clock(pause);
        crate::test_harness::settle_library(cx);
    }
}

/// Re-reads every Context query of the shell's Library, as a change made elsewhere does.
fn invalidate_contexts(view: &Entity<ContextView>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        let library = view.read(cx).collections.request_handle().map_or_else(
            || panic!("the Library is attached"),
            |handle| handle.library_id().clone(),
        );
        cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
            .handle()
            .invalidate_context_queries_for_test(&library);
    });
    crate::test_harness::settle_library(cx);
}

/// A Context the Library is too busy to read yet opens once it has room; nothing says it
/// failed while it waits.
#[gpui::test]
fn a_busy_context_opens_once_the_library_has_room(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    fault(
        &[ReadFault::content(ContentRead::ContextCollection, FaultAnswer::Busy).times(2)],
        cx,
    );
    let (work, view, cx) = open_work_context(cx, &library, &[]);
    advance_quietly(20, cx);
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.detail.as_ref().map(|detail| detail.id.clone()),
            Some(work.id.clone())
        );
    });
}

/// A Context still busy after every quiet retry failed to open, with Try again.
#[gpui::test]
fn a_context_busy_past_every_retry_fails_to_open(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    fault(
        &[ReadFault::content(
            ContentRead::ContextCollection,
            FaultAnswer::Busy,
        )],
        cx,
    );
    let (_, _view, cx) = open_work_context(cx, &library, &[]);
    assert!(
        !drawn("context-load-error", cx),
        "busy is not yet a failure"
    );
    advance_past_every_retry(cx);
    assert!(drawn("context-load-error", cx));
    assert!(drawn("context-retry", cx));
    assert!(!drawn("context-error", cx), "no alert besides");
}

/// An open Context whose re-read fails stays shown, with "Couldn’t refresh" and Try again
/// above it rather than an alert carrying the cause; a busy re-read says nothing.
#[gpui::test]
fn a_failed_re_read_keeps_the_open_context(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_, view, cx) = open_work_context(cx, &library, &[("rules.md", "Rules")]);
    assert!(view.read_with(cx, |view, _| view.detail.is_some()));

    fault_in(
        &[ReadFault::content(ContentRead::ContextCollection, FaultAnswer::Busy).times(2)],
        cx,
    );
    invalidate_contexts(&view, cx);
    advance_quietly(20, cx);

    fault_in(
        &[ReadFault::content(
            ContentRead::ContextCollection,
            FaultAnswer::Fail,
        )],
        cx,
    );
    invalidate_contexts(&view, cx);
    assert!(
        view.read_with(cx, |view, _| view.detail.is_some()),
        "the Context stays"
    );
    assert!(!drawn("context-error", cx), "no alert");
    assert!(!drawn("context-load-error", cx), "no full-pane error");
    cx.update(|window, _| {
        let status = desktop_ui::rendered_node(window, "context-refresh-failed");
        assert_eq!(status.role(), Some(gpui::Role::Status));
        assert_eq!(status.label(), Some("Couldn’t refresh"));
        assert_eq!(
            desktop_ui::rendered_node(window, "context-refresh-retry").label(),
            Some("Try again")
        );
    });
    fault_in(&[], cx);
    click("context-refresh-retry", cx);
    crate::test_harness::settle_library(cx);
    assert!(!drawn("context-refresh-failed", cx), "the retry read it");
}

/// A note the Library is too busy to read yet opens once it has room; one still busy after
/// every retry says it couldn’t open, in plain words.
#[gpui::test]
fn a_busy_note_opens_quietly_or_fails_in_plain_words(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (work, view, cx) = open_work_context(
        cx,
        &library,
        &[("brief.md", "Brief"), ("rules.md", "Rules")],
    );
    fault_in(
        &[ReadFault::content(ContentRead::ContextDocument, FaultAnswer::Busy).times(2)],
        cx,
    );
    let brief = document_id(&work, "brief.md");
    view.update_in(cx, |view, window, cx| {
        view.select_document(&brief, window, cx);
    });
    crate::test_harness::settle_library(cx);
    advance_quietly(20, cx);
    assert_eq!(
        view.read_with(cx, |view, cx| view
            .document_body
            .read(cx)
            .value()
            .to_string()),
        "Brief"
    );

    fault_in(
        &[ReadFault::content(
            ContentRead::ContextDocument,
            FaultAnswer::Busy,
        )],
        cx,
    );
    let rules = document_id(&work, "rules.md");
    view.update_in(cx, |view, window, cx| {
        view.select_document(&rules, window, cx);
    });
    crate::test_harness::settle_library(cx);
    assert!(!drawn("context-error", cx), "busy is not yet a failure");
    advance_past_every_retry(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.error.clone()),
        Some(NOTE_OPEN_FAILED.into())
    );
    assert_eq!(NOTE_OPEN_FAILED, "Couldn’t open this note.");
}

/// Copy waits out a busy Library and copies once it has room; one still busy after every
/// retry ends the copy and says so in plain words.
#[gpui::test]
fn a_busy_context_copy_copies_quietly_or_fails_in_plain_words(cx: &mut TestAppContext) {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_, view, cx) = open_work_context(cx, &library, &[("rules.md", "Rules")]);
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("before".into())));
    fault_in(
        &[ReadFault::content(ContentRead::RenderContext, FaultAnswer::Busy).times(2)],
        cx,
    );
    view.update(cx, ContextView::copy_context);
    crate::test_harness::settle_library(cx);
    advance_quietly(20, cx);
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert!(
        copied.is_some_and(|text| text.contains("Rules")),
        "the copy waited out the busy Library"
    );

    fault_in(
        &[ReadFault::content(
            ContentRead::RenderContext,
            FaultAnswer::Busy,
        )],
        cx,
    );
    view.update(cx, ContextView::copy_context);
    crate::test_harness::settle_library(cx);
    assert!(!drawn("context-error", cx), "busy is not yet a failure");
    advance_past_every_retry(cx);
    view.read_with(cx, |view, _| {
        assert!(!view.pending_copy, "the copy ended");
        assert_eq!(view.error.clone(), Some(CONTEXT_COPY_FAILED.into()));
    });
}
