use super::*;
use crate::routes::resource_editor::drafts::ResourceDraftHost as _;
use gpui::TestAppContext;

fn update_intent(resource_id: &str) -> ResourceAuthoringIntent {
    ResourceAuthoringIntent::Update {
        resource_id: desktop_app::test_id(resource_id.to_owned()),
        expected_head_revision_id: desktop_app::test_id::<domain::identifiers::RevisionId>(
            "revision-first",
        ),
        base_bundle_digest: "digest-first".to_owned(),
        invocation_policy: InvocationPolicy::default(),
    }
}

fn open_update_editor(route: &mut ResourceEditorState) -> u64 {
    let base = EditorDraft {
        name: "First".into(),
        content: "# First".into(),
        ..EditorDraft::empty(ResourceKind::Skill)
    };
    let session_generation = route
        .begin(update_intent("resource:first"), &base)
        .unwrap_or_else(|error| panic!("editor should start: {error}"));
    route.set_draft_id(
        DraftId::try_new("draft:first")
            .unwrap_or_else(|error| panic!("draft ID should be valid: {error}")),
    );
    route.track_input_changes = true;
    session_generation
}

fn first_resource() -> ResourceId {
    ResourceId::try_new("resource:first")
        .unwrap_or_else(|error| panic!("resource ID should be valid: {error}"))
}

fn edited(content: &str) -> EditorDraft {
    EditorDraft {
        name: "First".into(),
        content: content.into(),
        ..EditorDraft::empty(ResourceKind::Skill)
    }
}

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes `&mut TestAppContext`"
)]
fn a_newer_edit_makes_the_earlier_draft_write_and_recovery_stale(cx: &mut TestAppContext) {
    let (route, mut cx) = crate::test_harness::editor_window(cx);
    cx.update(|_, cx| {
        route.update(cx, |route, _| {
            open_update_editor(route);
            let EditorDraftTransition::Persist(first_identity) =
                route.apply_input(&edited("# First edit"))
            else {
                panic!("first edit should require persistence");
            };
            assert_eq!(first_identity.draft_generation, 1);
            route.drafts.set(DraftPersistence::Saving);
            let recovery_request = route
                .recovery_request(&first_resource())
                .unwrap_or_else(|| panic!("recovery should be available"));

            assert!(matches!(
                route.apply_input(&edited("# Second edit")),
                EditorDraftTransition::Persist(AuthoringEditIdentity {
                    draft_generation: 2,
                    ..
                })
            ));
            assert!(
                route.edit_drafts(&first_identity).is_none(),
                "a newer edit makes the first write's completion stale"
            );
            assert_eq!(route.drafts.persistence(), DraftPersistence::Dirty);
            assert!(!route.accepts_recovery(&recovery_request));
        });
    });
}

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes `&mut TestAppContext`"
)]
fn a_recovered_draft_applies_until_a_new_session_rejects_the_old_completions(
    cx: &mut TestAppContext,
) {
    let (route, mut cx) = crate::test_harness::editor_window(cx);
    cx.update(|_, cx| {
        route.update(cx, |route, _| {
            let session_generation = open_update_editor(route);
            let _ = route.apply_input(&edited("# Local edit"));
            let recovery_request = route
                .recovery_request(&first_resource())
                .unwrap_or_else(|| panic!("recovery should be available"));
            assert!(route.begin_recovery_application(&recovery_request));
            let recovered = EditorDraft {
                name: "Recovered".into(),
                content: "# Recovered".into(),
                ..EditorDraft::empty(ResourceKind::Skill)
            };
            assert!(
                route.apply_recovered_draft(
                    &recovery_request,
                    &recovered,
                    DraftId::try_new("draft:recovered")
                        .unwrap_or_else(|error| panic!("draft ID should be valid: {error}")),
                    7,
                    false,
                )
            );
            assert_eq!(route.authoring.draft_generation(), 7);
            assert_eq!(route.drafts.persistence(), DraftPersistence::Dirty);
            assert_eq!(route.surface, EditorSurface::Markdown);
            assert!(route.track_input_changes);

            let next_session = route
                .begin(
                    ResourceAuthoringIntent::Create,
                    &EditorDraft::empty(ResourceKind::Agent),
                )
                .unwrap_or_else(|error| panic!("second editor should start: {error}"));
            assert!(
                !route.accepts_completion(session_generation, 7),
                "a new session rejects every completion started by the previous one"
            );
            assert!(route.accepts_completion(next_session, 0));
        });
    });
}

// The busy and unreadable-draft cases below each have an inspector twin in
// `resource_edit_controller.rs`: both editors share one draft workflow.

const LIBRARY_BUSY_DRAFT: &str = "Your Library is busy. The draft was not saved.";

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes `&mut TestAppContext`"
)]
fn busy_library_reports_the_unsaved_sheet_draft(cx: &mut TestAppContext) {
    let (route, mut cx) = crate::test_harness::editor_window(cx);
    cx.update(|_, cx| {
        route.update(cx, |route, cx| {
            let session_generation = open_update_editor(route);
            let edited = EditorDraft {
                name: "First".into(),
                content: "# Edited".into(),
                ..EditorDraft::empty(ResourceKind::Skill)
            };
            let EditorDraftTransition::Persist(identity) = route.apply_input(&edited) else {
                panic!("an edit should require persistence");
            };
            assert_eq!(identity.session_generation, session_generation);
            route.persist_draft(identity, cx);
            assert_eq!(
                route.draft_status(),
                (DraftPersistence::Error, Some(LIBRARY_BUSY_DRAFT.into()))
            );
        });
    });
}

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes `&mut TestAppContext`"
)]
fn unreadable_recovery_draft_is_reported_by_the_sheet(cx: &mut TestAppContext) {
    let (route, mut cx) = crate::test_harness::editor_window(cx);
    let (responder, response) = engine::responder::channel();
    cx.update(|window, cx| {
        route.update(cx, |route, cx| {
            open_update_editor(route);
            let resource_id = ResourceId::try_new("resource:first")
                .unwrap_or_else(|error| panic!("resource ID should be valid: {error}"));
            let request = route
                .recovery_request(&resource_id)
                .unwrap_or_else(|| panic!("recovery should be available"));
            crate::routes::resource_editor::drafts::recover_host_draft(
                request, response, None, window, cx,
            );
        });
    });
    let error = engine::errors::RequestError::Busy {
        reason: "queue full".into(),
    };
    let _ = responder.respond(Err(error.clone()));
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(
            route.read(cx).draft_status(),
            (
                DraftPersistence::Error,
                Some(crate::presenters::request_error_message(&error).into())
            )
        );
    });
}

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes `&mut TestAppContext`"
)]
fn changing_the_kind_is_one_edit_of_the_draft(cx: &mut TestAppContext) {
    let (route, mut cx) = crate::test_harness::editor_window(cx);
    cx.update(|window, cx| {
        route.update(cx, |route, cx| {
            assert!(
                !route.set_kind(ResourceKind::Agent, cx),
                "no editor is open, so there is no kind to change"
            );
            assert_eq!(route.draft_error(), None);

            assert!(route.start_editor(
                ResourceAuthoringIntent::Create,
                &EditorDraft::empty(ResourceKind::Skill),
                window,
                cx,
            ));
            assert!(!route.set_kind(ResourceKind::Skill, cx));
            assert_eq!(route.authoring.draft_generation(), 0);

            assert!(route.set_kind(ResourceKind::Agent, cx));
            assert_eq!(route.kind(), ResourceKind::Agent);
            assert_eq!(route.authoring.draft_generation(), 1);
            assert_eq!(route.drafts.persistence(), DraftPersistence::Dirty);
        });
    });
}

#[test]
fn the_invocation_line_caps_the_command_at_64_bytes_on_a_word_end() {
    let long =
        "Review pull requests for security regressions and summarize the risky changes, thank you";
    assert_eq!(
        invocation_line(ResourceKind::Skill, long).as_deref(),
        Some(
            "Claude Code calls it /review-pull-requests-for-security-regressions-and-summarize-the"
        )
    );
    assert_eq!(
        invocation_line(ResourceKind::Command, "2FA check").as_deref(),
        Some("Claude Code calls it /command-2fa-check")
    );
    assert_eq!(
        invocation_line(ResourceKind::Agent, "Code Reviewer").as_deref(),
        Some("Claude Code calls it code-reviewer")
    );
    for (kind, name) in [
        (ResourceKind::Instruction, "Project rules"),
        (ResourceKind::Skill, ""),
        (ResourceKind::Skill, "你好"),
    ] {
        assert_eq!(invocation_line(kind, name), None, "{kind:?} {name:?}");
    }
}

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes `&mut TestAppContext`"
)]
fn a_new_name_without_a_letter_or_digit_is_said_at_once(cx: &mut TestAppContext) {
    let (route, mut cx) = crate::test_harness::editor_window(cx);
    cx.update(|window, cx| {
        route.update(cx, |route, cx| {
            let empty = EditorDraft::empty(ResourceKind::Skill);
            assert!(route.start_editor(ResourceAuthoringIntent::Create, &empty, window, cx));
            let _ = route.apply_field(DraftField::Name, "你好");
            assert_eq!(
                route.name_error.as_deref(),
                Some(NAME_WITHOUT_ASCII_LETTER_OR_DIGIT)
            );
            let unnamed = EditorDraft {
                name: "你好".into(),
                ..EditorDraft::empty(ResourceKind::Skill)
            };
            assert_eq!(
                route
                    .begin_save(&unnamed, InvocationPolicy::default(), None)
                    .err(),
                Some(AuthoringSaveRequestError::NameWithoutAsciiLetterOrDigit)
            );
            assert_eq!(
                route.name_error.as_deref(),
                Some(NAME_WITHOUT_ASCII_LETTER_OR_DIGIT)
            );
            let _ = route.apply_field(DraftField::Name, "你好 2");
            assert_eq!(route.name_error, None);

            open_update_editor(route);
            let _ = route.apply_field(DraftField::Name, "你好");
            assert_eq!(route.name_error, None);
        });
    });
}

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes `&mut TestAppContext`"
)]
fn an_automatic_skill_without_a_description_is_refused_on_the_description(cx: &mut TestAppContext) {
    let (route, mut cx) = crate::test_harness::editor_window(cx);
    cx.update(|window, cx| {
        route.update(cx, |route, cx| {
            let empty = EditorDraft::empty(ResourceKind::Skill);
            assert!(route.start_editor(ResourceAuthoringIntent::Create, &empty, window, cx));
            let automatic = InvocationPolicy {
                allow_model_invocation: true,
                ..InvocationPolicy::default()
            };
            let undescribed = EditorDraft {
                name: "Review".into(),
                description: "  ".into(),
                ..EditorDraft::empty(ResourceKind::Skill)
            };
            assert_eq!(
                route.begin_save(&undescribed, automatic, None).err(),
                Some(AuthoringSaveRequestError::MissingDescription)
            );
            assert_eq!(
                (
                    route.description_error.as_deref(),
                    route.name_error.as_deref()
                ),
                (Some(DESCRIPTION_REQUIRED), None)
            );
            assert!(!route.is_saving(), "nothing was submitted");

            let _ = route.apply_field(DraftField::Description, "Reviews a pull request.");
            assert_eq!(route.description_error, None);

            assert_eq!(
                route.begin_save(&undescribed, automatic, None).err(),
                Some(AuthoringSaveRequestError::MissingDescription)
            );
            route.clear_description_error();
            assert_eq!(route.description_error, None);
            assert!(
                route
                    .begin_save(&undescribed, InvocationPolicy::default(), None)
                    .is_ok(),
                "a Skill invoked only by hand may go without a description"
            );
        });
    });
}

#[gpui::test]
#[expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes `&mut TestAppContext`"
)]
fn a_skill_without_a_name_or_description_is_told_both_at_once(cx: &mut TestAppContext) {
    let (route, mut cx) = crate::test_harness::editor_window(cx);
    cx.update(|window, cx| {
        route.update(cx, |route, cx| {
            let empty = EditorDraft::empty(ResourceKind::Skill);
            assert!(route.start_editor(ResourceAuthoringIntent::Create, &empty, window, cx));
            let automatic = InvocationPolicy {
                allow_model_invocation: true,
                ..InvocationPolicy::default()
            };
            assert_eq!(
                route.begin_save(&empty, automatic, None).err(),
                Some(AuthoringSaveRequestError::InvalidName),
                "the name is the first to fix"
            );
            assert_eq!(
                (
                    route.name_error.as_deref(),
                    route.description_error.as_deref()
                ),
                (Some(NAME_TOO_SHORT), Some(DESCRIPTION_REQUIRED))
            );
        });
    });
}
