//! Tests for `controller.rs`.

use super::create_dialog_is_on_top;
use crate::routes::resource_editor::editor_controller::ResourceEditorController;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{TempLibrary, open_library, settle_library};
use domain::identifiers::ResourceId;
use gpui::{Entity, FocusHandle, IntoElement};

struct DialogStack {
    create: FocusHandle,
    foreign: FocusHandle,
}

impl Render for DialogStack {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .child(div().id("create").track_focus(&self.create))
            .child(div().id("foreign").track_focus(&self.foreign))
    }
}

#[gpui::test]
fn a_foreign_dialog_on_top_defers_closing_the_create_dialog(cx: &mut gpui::TestAppContext) {
    let (stack, cx) = cx.add_window_view(|_, cx| DialogStack {
        create: cx.focus_handle(),
        foreign: cx.focus_handle(),
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let (create, foreign) = {
            let stack = stack.read(cx);
            (stack.create.clone(), stack.foreign.clone())
        };
        foreign.focus(window, cx);
        window.draw(cx).clear(cx);
        assert!(
            !create_dialog_is_on_top(&create, window, cx),
            "closing must not dismiss the foreign dialog on top"
        );
        create.focus(window, cx);
        window.draw(cx).clear(cx);
        assert!(create_dialog_is_on_top(&create, window, cx));
    });
}

use super::*;
use gpui::{Context, Render, TestAppContext, VisualTestContext, Window, div};
use gpui_component::v_flex;

struct CreateDialogScrollHostHarness;

impl Render for CreateDialogScrollHostHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(400.))
            .h(px(240.))
            .child(resource_editor_scroll_host(
                v_flex()
                    .debug_selector(|| "resource-create-form".to_owned())
                    .w_full()
                    .children((0..8).map(|index| {
                        div()
                            .debug_selector(move || format!("resource-create-field-{index}"))
                            .w_full()
                            .h(px(48.))
                            .flex_shrink_0()
                    })),
            ))
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        _ = window.draw(cx);
    });
}

#[gpui::test]
fn create_dialog_scroll_host_leaves_scrollbar_and_focus_clearance(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|_, _| CreateDialogScrollHostHarness);
    draw(cx);

    let Some(overlay) = cx.debug_bounds("scrollbar-overlay") else {
        panic!("scrollbar overlay should be present for overflowing form");
    };
    let Some(field) = cx.debug_bounds("resource-create-field-0") else {
        panic!("form field should have a layout bound");
    };

    assert!(
        field.right() + px(RESOURCE_EDITOR_SCROLLBAR_FOCUS_CLEARANCE)
            <= overlay.left() + overlay.size.width - Scrollbar::width()
    );
}

fn create_context(kind: ResourceKind) -> CreateResourceContext {
    CreateResourceContext {
        kind,
        return_scope: KindFilter::All,
        workspace: WorkspaceSelection::GlobalVault,
        model_invocation: false,
    }
}

#[test]
fn instruction_creation_keeps_ambient_invocation_policy() {
    let context = create_context(ResourceKind::Instruction);

    assert_eq!(context.invocation_policy(), InvocationPolicy::default());
}

/// A new Skill loads on its own when a task matches, as an adopted one does; an Agent or
/// Command waits to be asked for, as discovery defaults them.
#[test]
fn a_new_skill_starts_with_automatic_invocation_on() {
    let new = |kind| {
        CreateResourceContext::new(kind, KindFilter::All, WorkspaceSelection::GlobalVault)
            .model_invocation
    };
    assert!(new(ResourceKind::Skill));
    assert!(!new(ResourceKind::Agent));
    assert!(!new(ResourceKind::Command));
}

#[test]
fn skill_creation_uses_the_selected_invocation_boolean() {
    let mut context = create_context(ResourceKind::Skill);
    assert!(!context.invocation_policy().allow_model_invocation);

    context.model_invocation = true;

    assert!(context.invocation_policy().allow_model_invocation);
}

/// One Skill open in the editor sheet with text the Library holds as a recovery draft.
fn open_edited_skill(
    cx: &mut gpui::TestAppContext,
) -> (
    TempLibrary,
    ResourceId,
    Entity<KitlingDesktop>,
    Entity<ResourceEditorController>,
    &mut gpui::VisualTestContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let resource_id = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id.clone()), cx);
            route.request_detail(window, cx);
        });
    });
    settle_library(cx);
    let editor = view.update_in(cx, KitlingDesktop::resource_editor);
    editor.update_in(cx, |editor, window, cx| {
        assert!(editor.open_resource_editor(false, window, cx));
    });
    settle_library(cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.state.update(cx, |state, cx| {
            let draft = crate::routes::resource_editor::state::EditorDraft {
                content: "# Edited".into(),
                ..state.current_draft(cx)
            };
            state.set_values(&draft, window, cx);
            state.input_changed(cx);
        });
    });
    cx.executor()
        .advance_clock(crate::routes::resource_editor::drafts::EDITOR_DRAFT_DEBOUNCE_DELAY);
    settle_library(cx);
    (library, resource_id, view, editor, cx)
}

fn stored_draft(
    view: &Entity<KitlingDesktop>,
    resource_id: &ResourceId,
    cx: &mut gpui::VisualTestContext,
) -> Option<domain::draft::ResourceDraft> {
    let response = view
        .read_with(cx, |view, cx| view.library.read(cx).request_handle())
        .and_then(|handle| handle.request_resource_draft(resource_id.clone()))
        .unwrap_or_else(|| panic!("the Library admits no draft read"));
    settle_library(cx);
    response
        .try_recv()
        .unwrap_or_else(|| panic!("the draft read was not answered"))
        .unwrap_or_else(|error| panic!("{error:?}"))
}

/// The discard the person asked for still happens on a re-open of the same Library.
#[gpui::test]
fn a_discard_answered_after_a_reopen_closes_the_editor(cx: &mut gpui::TestAppContext) {
    let (_library, resource_id, view, editor, cx) = open_edited_skill(cx);
    assert!(stored_draft(&view, &resource_id, cx).is_some());
    view.update_in(cx, |view, window, cx| {
        editor.update(cx, |editor, cx| {
            editor.discard_editor_changes(false, None, window, cx);
        });
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    settle_library(cx);
    assert!(editor.read_with(cx, |editor, cx| editor.intent(cx).is_none()));
    assert!(stored_draft(&view, &resource_id, cx).is_none());
    assert!(
        !view.read_with(cx, |view, cx| view.mutation_state.read(cx).is_busy()),
        "the shell stayed busy after the discard answered"
    );
}

/// A discard of the old Library answers after a switch: the editor since opened in the new
/// Library is not the one discarded, whichever step of the discard the switch lands on.
#[gpui::test]
fn a_discard_answered_after_a_switch_leaves_the_new_librarys_editor(cx: &mut gpui::TestAppContext) {
    for steps in 0..200 {
        let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (_library, _resource_id, view, editor, cx) = open_edited_skill(cx);
        editor.update_in(cx, |editor, window, cx| {
            editor.discard_editor_changes(false, None, window, cx);
        });
        for _ in 0..steps {
            cx.executor().tick();
        }
        if editor.read_with(cx, |editor, cx| editor.intent(cx).is_none()) {
            assert!(steps > 0, "the discard closed the editor at once");
            return;
        }
        view.update_in(cx, |view, window, cx| {
            view.switch_to_library(other.path(), window, cx);
            view.new_resource_of_kind(domain::resource::ResourceKind::Skill, window, cx);
        });
        settle_library(cx);
        editor.read_with(cx, |editor, cx| {
            assert!(
                editor.intent(cx).is_some(),
                "the old Library's discard closed the new Library's editor, after {steps} steps"
            );
            assert_eq!(
                editor.state.read(cx).draft_error(),
                None,
                "the old Library's discard failed in the new Library's editor, after {steps} steps"
            );
        });
    }
    panic!("the discard never answered");
}
