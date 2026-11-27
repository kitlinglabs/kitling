//! The inspector's inline edit: a rename waiting on the person, a save answering after the
//! inspector moved on, and Use this version discarding an edit.

use super::*;
use crate::routes::resources::resource_route::{InlineEditStatus, ResourceRoute};
use desktop_app::resource_edit_session::ResourceEditStatus;

fn reopen(view: &mut KitlingDesktop, window: &mut Window, cx: &mut Context<KitlingDesktop>) {
    view.library
        .update(cx, |library, cx| library.open_library(window, cx));
}

fn notice_count(cx: &mut VisualTestContext) -> usize {
    cx.update(|window, cx| {
        gpui_component::Root::read(window, cx)
            .notification
            .read(cx)
            .notifications()
            .len()
    })
}

/// Moves the selection to `other` and straight back to `resource_id`, whose cached detail opens
/// a new edit session, all before anything in flight answers.
fn leave_and_return(
    view: &Entity<KitlingDesktop>,
    resource_id: &ResourceId,
    other: &ResourceId,
    cx: &mut VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.select(Some(other.clone()), cx);
            route.select(Some(resource_id.clone()), cx);
            route.request_detail(window, cx);
        });
    });
}

/// A rename waits for the person to confirm it. Nothing is submitted meanwhile, so the edit is
/// not saving and closing or quitting does not wait on the prompt.
#[gpui::test]
fn a_rename_waiting_on_the_person_is_not_saving(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        retype_name(&view, "Code review", cx);
        press_done(&view, cx);
        assert!(cx.has_pending_prompt(), "the rename asks first");
        assert_ne!(
            edit_status(&view, cx),
            Some(ResourceEditStatus::Saving),
            "the inspector reports Saving while it waits on the person"
        );
        assert_eq!(
            view.read_with(cx, |view, cx| view
                .resource_route
                .read(cx)
                .inline_edit_status()),
            Some(InlineEditStatus::AwaitingRename)
        );
        cx.simulate_prompt_answer("Rename");
        settle_library(cx);
        assert_eq!(library.revision_count(&resource_id)?, 2);
        Ok(())
    })());
}

/// A save of a Resource the inspector moved away from fails: the person is still told.
#[gpui::test]
fn a_failed_save_after_moving_on_raises_a_notice(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let other = library.create_skill("Deploy", "# Deploy")?;
        type_into_inspector(&view, "Local ", cx);
        let head = library.head(&resource_id)?;
        library.update_skill(&resource_id, "Review", "# Theirs", &head)?;
        let before = notice_count(cx);

        view.update(cx, |view, cx| {
            view.resource_route
                .update(cx, |route, cx| route.select(Some(other.clone()), cx));
        });
        settle_library(cx);

        assert_eq!(
            library.revision_count(&resource_id)?,
            2,
            "the save was refused"
        );
        assert_eq!(
            notice_count(cx),
            before + 1,
            "the refused save of the Resource left behind said nothing"
        );
        Ok(())
    })());
}

/// Text typed less than a debounce before moving on is written as the recovery draft, so a save
/// that then fails loses nothing.
#[gpui::test]
fn moving_on_writes_the_recovery_draft_of_unsaved_text(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let other = library.create_skill("Deploy", "# Deploy")?;
        type_into_inspector(&view, "Local ", cx);
        let head = library.head(&resource_id)?;
        library.update_skill(&resource_id, "Review", "# Theirs", &head)?;

        view.update(cx, |view, cx| {
            view.resource_route
                .update(cx, |route, cx| route.select(Some(other.clone()), cx));
        });
        settle_library(cx);
        write_draft(cx);

        let draft = stored_draft(&view, &resource_id, cx)?;
        assert!(
            draft.is_some_and(|draft| draft.content().starts_with("Local ")),
            "the unsaved text typed before moving on was not kept"
        );
        Ok(())
    })());
}

/// Leaving and reselecting the Resource while its save is in flight opens a new edit session.
/// The old save still commits, and the recovery draft it was saving is still deleted.
#[gpui::test]
fn a_save_answered_after_reselecting_clears_its_draft(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let other = library.create_skill("Deploy", "# Deploy")?;
        type_into_inspector(&view, "Local ", cx);
        write_draft(cx);
        assert!(stored_draft(&view, &resource_id, cx)?.is_some());

        view.update(cx, |view, cx| {
            view.resource_route
                .update(cx, ResourceRoute::commit_resource_edit)
                .detach();
        });
        assert_eq!(edit_status(&view, cx), Some(ResourceEditStatus::Saving));
        leave_and_return(&view, &resource_id, &other, cx);
        settle_library(cx);

        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert_eq!(
            stored_draft(&view, &resource_id, cx)?,
            None,
            "the committed edit's recovery draft was left behind"
        );
        Ok(())
    })());
}

/// Moving on while a rename waits for the person: the answer still applies to the edit it asked
/// about, so Rename saves it, and the next edit of the Resource saves too.
#[gpui::test]
fn a_rename_confirmed_after_moving_on_is_saved(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let other = library.create_skill("Deploy", "# Deploy")?;
        retype_name(&view, "Code review", cx);
        press_done(&view, cx);
        assert!(cx.has_pending_prompt(), "the rename asks first");
        view.update(cx, |view, cx| {
            view.resource_route
                .update(cx, |route, cx| route.select(Some(other.clone()), cx));
        });
        settle_library(cx);
        cx.simulate_prompt_answer("Rename");
        settle_library(cx);
        assert_eq!(
            library.revision_count(&resource_id)?,
            2,
            "the rename confirmed after moving on was not saved"
        );

        select(&view, &resource_id, cx);
        assert!(!cx.has_pending_prompt(), "the saved rename left a draft");
        type_into_inspector(&view, "Local ", cx);
        view.update(cx, |view, cx| {
            view.resource_route
                .update(cx, ResourceRoute::commit_resource_edit)
                .detach();
        });
        settle_library(cx);
        assert_eq!(
            library.revision_count(&resource_id)?,
            3,
            "the next edit session's save was silently skipped"
        );
        Ok(())
    })());
}

/// Text typed while a save is in flight, then moving on: the queued edit saves once the first
/// save commits, as it would have without moving on, and its draft is not deleted early.
#[gpui::test]
fn an_edit_typed_during_a_save_is_saved_after_moving_on(cx: &mut gpui::TestAppContext) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_selected_skill(cx)?;
        let other = library.create_skill("Deploy", "# Deploy")?;
        type_into_inspector(&view, "Saved ", cx);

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
                route.select(Some(other.clone()), cx);
            });
        });
        settle_library(cx);

        assert_eq!(
            library.revision_count(&resource_id)?,
            3,
            "the edit typed during the save was not saved"
        );
        assert_eq!(stored_draft(&view, &resource_id, cx)?, None);
        Ok(())
    })());
}

/// Discard and use, then moving on while the draft delete is in flight: the edit the person
/// chose to discard is never saved, and no restore runs for a history that closed.
#[gpui::test]
fn moving_on_during_discard_and_use_does_not_save_the_discarded_edit(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_two_versions(cx)?;
        let other = library.create_skill("Deploy", "# Deploy")?;
        let original = library.revision_digests(&resource_id)?;
        type_into_inspector(&view, "Unsaved ", cx);
        write_draft(cx);
        open_version_history(&view, cx);
        settle_library(cx);

        view.update_in(cx, |view, window, cx| {
            view.resource_route
                .update(cx, |route, cx| route.use_selected_version(window, cx));
        });
        cx.run_until_parked();
        // The answer is in, and the discard it starts has not finished when the person moves on.
        cx.simulate_prompt_answer("Discard and use");
        view.update(cx, |view, cx| {
            view.resource_route
                .update(cx, |route, cx| route.select(Some(other.clone()), cx));
        });
        settle_library(cx);

        let digests = library.revision_digests(&resource_id)?;
        assert!(
            original.contains(&digests[0]),
            "moving on saved the edit the person chose to discard"
        );
        assert_eq!(digests.len(), 2, "a restore ran for a closed history");
        Ok(())
    })());
}

/// Use this version's discard cannot reach a busy Library (here it is re-opening). The notice
/// says the edits were not discarded, so the inspector still shows them.
#[gpui::test]
fn use_this_version_on_a_busy_library_keeps_the_edit_it_did_not_discard(
    cx: &mut gpui::TestAppContext,
) {
    check((|| {
        let (library, resource_id, view, cx) = open_with_two_versions(cx)?;
        type_into_inspector(&view, "Unsaved ", cx);
        write_draft(cx);
        assert!(stored_draft(&view, &resource_id, cx)?.is_some());
        open_version_history(&view, cx);
        settle_library(cx);
        let before = notice_count(cx);

        view.update_in(cx, |view, window, cx| {
            view.resource_route
                .update(cx, |route, cx| route.use_selected_version(window, cx));
        });
        cx.run_until_parked();
        assert!(
            cx.has_pending_prompt(),
            "unsaved edits are not dropped silently"
        );
        view.update_in(cx, reopen);
        cx.simulate_prompt_answer("Discard and use");
        cx.run_until_parked();

        assert_eq!(notice_count(cx), before + 1, "the refusal says so");
        assert_eq!(
            edit_status(&view, cx),
            Some(ResourceEditStatus::Dirty),
            "the notice says the edits were kept, but the inspector dropped them"
        );
        assert!(inspector_content(&view, cx).starts_with("Unsaved "));
        settle_library(cx);
        assert_eq!(library.revision_count(&resource_id)?, 2);
        assert!(stored_draft(&view, &resource_id, cx)?.is_some());
        Ok(())
    })());
}
