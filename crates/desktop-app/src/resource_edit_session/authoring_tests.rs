use super::*;
use crate::resource_edit_session::tests::{resource_id, revision_id, snapshot};

#[test]
fn manual_and_autosave_admission_share_authored_name_rules() {
    for name in ["", " R ", "界", "bad\0name", "Two\nlines"] {
        let draft = snapshot(name, "# Content");
        assert!(!draft.is_valid());
        let request = ResourceAuthoringIntent::Create.save_request(
            &draft,
            AuthoringSaveContext {
                kind: ResourceKind::Skill,
                create_invocation_policy: InvocationPolicy::default(),
                project_id: None,
                draft_id: None,
                session_generation: 0,
                draft_generation: 0,
            },
        );
        assert_eq!(request, Err(AuthoringSaveRequestError::InvalidName));
    }
    assert!(snapshot("  Review  ", "# Content").is_valid());
}

fn create_context(kind: ResourceKind, allow_model_invocation: bool) -> AuthoringSaveContext {
    AuthoringSaveContext {
        kind,
        create_invocation_policy: InvocationPolicy {
            allow_model_invocation,
            ..InvocationPolicy::default()
        },
        project_id: None,
        draft_id: None,
        session_generation: 0,
        draft_generation: 0,
    }
}

fn described(name: &str, description: &str) -> ResourceEditSnapshot {
    ResourceEditSnapshot::new(name, description, Vec::new(), "")
}

/// A Skill that loads on its own is refused without a description, created or edited; one
/// invoked by hand, or another kind, may leave it empty.
#[test]
fn an_automatically_invoked_skill_needs_a_description() {
    let create = ResourceAuthoringIntent::Create;
    assert_eq!(
        create
            .save_request(
                &described("Review", " \n "),
                create_context(ResourceKind::Skill, true)
            )
            .err(),
        Some(AuthoringSaveRequestError::MissingDescription)
    );
    for (kind, automatic) in [
        (ResourceKind::Skill, false),
        (ResourceKind::Agent, true),
        (ResourceKind::Command, true),
    ] {
        assert!(
            create
                .save_request(&described("Review", ""), create_context(kind, automatic))
                .is_ok(),
            "{kind:?} automatic={automatic}"
        );
    }
    assert!(
        create
            .save_request(
                &described("Review", "Reviews a pull request."),
                create_context(ResourceKind::Skill, true)
            )
            .is_ok()
    );

    let update = ResourceAuthoringIntent::Update {
        resource_id: crate::test_id("resource:one"),
        expected_head_revision_id: revision_id("one"),
        base_bundle_digest: "base-digest".to_owned(),
        invocation_policy: InvocationPolicy {
            allow_model_invocation: true,
            ..InvocationPolicy::default()
        },
    };
    // An update keeps the Resource's own policy; the create policy is not read.
    assert_eq!(
        update
            .save_request(
                &described("Review", ""),
                create_context(ResourceKind::Skill, false)
            )
            .err(),
        Some(AuthoringSaveRequestError::MissingDescription)
    );
}

/// A new Resource needs an ASCII letter or digit in its name to derive its identifier from;
/// an existing one keeps its identifier, so an edit may still use any name.
#[test]
fn a_new_name_needs_an_ascii_letter_or_digit() {
    assert_eq!(
        ResourceAuthoringIntent::Create
            .save_request(
                &described("你好", ""),
                create_context(ResourceKind::Skill, false)
            )
            .err(),
        Some(AuthoringSaveRequestError::NameWithoutAsciiLetterOrDigit)
    );
    assert!(
        ResourceAuthoringIntent::Create
            .save_request(
                &described("你好 2", ""),
                create_context(ResourceKind::Skill, false)
            )
            .is_ok()
    );
    let update = ResourceAuthoringIntent::Update {
        resource_id: crate::test_id("resource:one"),
        expected_head_revision_id: revision_id("one"),
        base_bundle_digest: "base-digest".to_owned(),
        invocation_policy: InvocationPolicy::default(),
    };
    assert!(
        update
            .save_request(
                &described("你好", ""),
                create_context(ResourceKind::Skill, false)
            )
            .is_ok()
    );
}

#[test]
fn manual_update_request_preserves_policy_and_completion_identity() {
    let policy = InvocationPolicy {
        allow_model_invocation: true,
        user: domain::resource::InvocationSetting::Deny,
    };
    let intent = ResourceAuthoringIntent::Update {
        resource_id: crate::test_id("resource:one"),
        expected_head_revision_id: revision_id("one"),
        base_bundle_digest: "base-digest".to_owned(),
        invocation_policy: policy,
    };
    let request = intent
        .save_request(
            &snapshot("Edited", "# Edited"),
            AuthoringSaveContext {
                kind: ResourceKind::Skill,
                create_invocation_policy: InvocationPolicy::default(),
                project_id: None,
                draft_id: DraftId::try_new("draft:one".to_owned()).ok(),
                session_generation: 7,
                draft_generation: 11,
            },
        )
        .unwrap_or_else(|error| panic!("manual save request: {error:?}"));

    let LibraryMutation::UpdateResource { input, .. } = request.mutation else {
        panic!("update authoring must produce an update mutation");
    };
    assert_eq!(input.invocation_policy, policy);
    assert_eq!(request.session_generation, 7);
    assert_eq!(request.draft_generation, 11);
}

#[test]
fn create_save_request_preserves_the_selected_project() {
    let mut session = ResourceAuthoringSession::default();
    session
        .begin(
            ResourceAuthoringIntent::Create,
            ResourceKind::Skill,
            snapshot("Project Skill", "# Project Skill"),
        )
        .unwrap_or_else(|error| panic!("create editor should start: {error}"));

    let request = session
        .begin_save(InvocationPolicy::default(), Some("project-1".into()))
        .unwrap_or_else(|error| panic!("create save should begin: {error:?}"));

    let LibraryMutation::CreateResource { project_id, .. } = request.mutation() else {
        panic!("create authoring must produce a create mutation");
    };
    assert_eq!(project_id.as_deref(), Some("project-1"));
}

fn manual_session() -> ResourceAuthoringSession {
    let mut session = ResourceAuthoringSession::default();
    session
        .begin(
            ResourceAuthoringIntent::Update {
                resource_id: crate::test_id("resource:one"),
                expected_head_revision_id: revision_id("one"),
                base_bundle_digest: "digest-one".to_owned(),
                invocation_policy: InvocationPolicy::default(),
            },
            ResourceKind::Skill,
            snapshot("One", "# One"),
        )
        .unwrap_or_else(|error| panic!("manual editor should start: {error}"));
    session
}

#[test]
fn edits_respect_the_persisted_draft_generation_limit() {
    let mut session = manual_session();
    let draft_id = crate::test_id::<domain::identifiers::DraftId>("draft:one");
    let original = snapshot("One", "# One");
    session.restore_draft(
        ResourceKind::Skill,
        original.clone(),
        draft_id,
        i64::MAX as u64 - 1,
    );
    let edited = snapshot("Edited", "# Edited");
    assert!(session.edit(ResourceKind::Skill, edited.clone()).is_ok());
    assert_eq!(session.draft_generation(), i64::MAX as u64);
    assert!(session.edit(ResourceKind::Skill, edited.clone()).is_ok());

    assert!(session.edit(ResourceKind::Agent, original).is_err());
    assert_eq!(session.draft_generation(), i64::MAX as u64);
    assert_eq!(session.kind(), Some(ResourceKind::Skill));
    let request = session
        .begin_save(InvocationPolicy::default(), None)
        .unwrap_or_else(|error| panic!("the last valid edit should remain saveable: {error:?}"));
    assert_eq!(request.snapshot, edited);
}

#[test]
fn field_edits_match_whole_snapshot_edits_and_share_unchanged_fields() {
    let mut session = manual_session();
    let unchanged = session
        .edit_field(DraftField::Content, "# One")
        .unwrap_or_else(|error| panic!("an unchanged field is admitted: {error}"));
    assert_eq!(
        unchanged.draft_generation, 0,
        "an unchanged field is not an edit"
    );
    let name = session
        .current()
        .map(|(_, snapshot)| Arc::clone(&snapshot.name));

    let edited = session
        .edit_field(DraftField::Content, "# Edited")
        .unwrap_or_else(|error| panic!("a content edit is admitted: {error}"));
    assert_eq!(edited.draft_generation, 1);
    let tagged = session
        .edit_field(DraftField::Tags, "review, , docs")
        .unwrap_or_else(|error| panic!("a tag edit is admitted: {error}"));
    assert_eq!(tagged.draft_generation, 2);

    let (_, snapshot) = session
        .current()
        .unwrap_or_else(|| panic!("active session"));
    assert!(name.is_some_and(|name| Arc::ptr_eq(&name, &snapshot.name)));
    let mut whole = manual_session();
    let _ = whole.edit(
        ResourceKind::Skill,
        ResourceEditSnapshot::new(
            "One",
            "Description",
            vec!["review".into(), "docs".into()],
            "# Edited",
        ),
    );
    assert_eq!(
        whole.current().map(|(_, snapshot)| snapshot),
        Some(snapshot)
    );
    assert!(session.is_dirty());
}

#[test]
fn manual_edit_during_save_advances_head_without_clearing_newer_text() {
    let mut session = manual_session();
    session
        .edit(ResourceKind::Skill, snapshot("Edited", "# Edited"))
        .unwrap_or_else(|error| panic!("edit should be admitted: {error}"));
    let request = session
        .begin_save(InvocationPolicy::default(), None)
        .unwrap_or_else(|error| panic!("save should begin: {error:?}"));
    assert!(session.save_matches_latest_edit(&request));
    session
        .edit(ResourceKind::Skill, snapshot("Latest", "# Latest"))
        .unwrap_or_else(|error| panic!("newer edit should be admitted: {error}"));
    assert!(!session.save_matches_latest_edit(&request));

    let completion = session.complete_save(
        request,
        AuthoringSaveOutcome::Committed {
            resource_id: resource_id("one"),
            head: Some(AuthoringCommittedHead {
                resource_id: resource_id("one"),
                head_revision_id: revision_id("two"),
                bundle_digest: "digest-two".into(),
            }),
        },
    );

    assert_eq!(
        completion,
        AuthoringSaveCompletion::Committed {
            has_newer_edits: true
        }
    );
    assert!(session.is_dirty());
    let follow_up = session
        .begin_save(InvocationPolicy::default(), None)
        .unwrap_or_else(|error| panic!("newer edit should be retryable: {error:?}"));
    let LibraryMutation::UpdateResource { precondition, .. } = follow_up.mutation() else {
        panic!("manual update should retain an optimistic precondition");
    };
    assert_eq!(precondition.head(), Some(&revision_id("two")));
}

#[test]
fn manual_retry_has_distinct_completion_identity() {
    let mut session = manual_session();
    session
        .edit(ResourceKind::Skill, snapshot("Edited", "# Edited"))
        .unwrap_or_else(|error| panic!("edit should be admitted: {error}"));
    let first = session
        .begin_save(InvocationPolicy::default(), None)
        .unwrap_or_else(|error| panic!("first save should begin: {error:?}"));
    let stale = first.clone();
    assert_eq!(
        session.complete_save(
            first,
            AuthoringSaveOutcome::Failed {
                message: "temporary".into()
            }
        ),
        AuthoringSaveCompletion::Failed
    );
    let retry = session
        .begin_save(InvocationPolicy::default(), None)
        .unwrap_or_else(|error| panic!("retry should begin: {error:?}"));

    assert_ne!(retry, stale);
    assert_eq!(
        session.complete_save(
            stale,
            AuthoringSaveOutcome::Failed {
                message: "late".into()
            }
        ),
        AuthoringSaveCompletion::Stale
    );
    assert!(session.accepts_save_completion(&retry));
}

#[test]
fn manual_conflict_preserves_dirty_state_and_blocks_retry() {
    let mut session = manual_session();
    session
        .edit(ResourceKind::Skill, snapshot("Local", "# Local"))
        .unwrap_or_else(|error| panic!("edit should be admitted: {error}"));
    let request = session
        .begin_save(InvocationPolicy::default(), None)
        .unwrap_or_else(|error| panic!("save should begin: {error:?}"));

    assert_eq!(
        session.complete_save(
            request,
            AuthoringSaveOutcome::Conflict {
                message: "changed remotely".into()
            }
        ),
        AuthoringSaveCompletion::Conflict
    );
    assert!(session.is_dirty());
    assert_eq!(
        session.begin_save(InvocationPolicy::default(), None),
        Err(AuthoringSaveRequestError::Conflict)
    );
}
