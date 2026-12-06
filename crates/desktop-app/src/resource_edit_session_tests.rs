use super::*;
use domain::{identifiers::DraftGeneration, identifiers::DraftId, resource::ResourceKind};

pub(super) fn resource_id(value: &str) -> ResourceId {
    crate::test_id::<domain::identifiers::ResourceId>(format!("resource:{value}"))
}

pub(super) fn revision_id(value: &str) -> RevisionId {
    crate::test_id::<domain::identifiers::RevisionId>(format!("revision:{value}"))
}

pub(super) fn snapshot(name: &str, content: &str) -> ResourceEditSnapshot {
    ResourceEditSnapshot::new(name, "Description", Vec::new(), content)
}

#[test]
fn tags_are_trimmed_and_empty_values_are_removed() {
    assert_eq!(
        parse_tags(" review, adopted, , Security "),
        vec!["review", "adopted", "Security"]
    );
}

#[test]
fn matches_inputs_agrees_with_snapshot_equality() {
    let base = ResourceEditSnapshot::new(
        "Review",
        "Checks diffs",
        vec!["rust".to_owned(), "ui".to_owned()],
        "# Review",
    );
    let cases = [
        ("Review", "Checks diffs", "rust, ui", "# Review"),
        ("Review", "Checks diffs", " rust ,ui, ", "# Review"),
        ("Review", "Checks diffs", "rust,,ui", "# Review"),
        ("Review!", "Checks diffs", "rust, ui", "# Review"),
        ("Review", "", "rust, ui", "# Review"),
        ("Review", "Checks diffs", "ui, rust", "# Review"),
        ("Review", "Checks diffs", "rust", "# Review"),
        ("Review", "Checks diffs", "rust, ui", "# Review\n"),
    ];
    for (name, description, tags, content) in cases {
        let built = ResourceEditSnapshot::new(name, description, parse_tags(tags), content);
        assert_eq!(
            base.matches_inputs(name, description, tags, content),
            base == built,
            "{name:?} {description:?} {tags:?} {content:?}"
        );
    }
    let custom_policy = base.with_invocation_policy(InvocationPolicy {
        allow_model_invocation: !InvocationPolicy::default().allow_model_invocation,
        ..InvocationPolicy::default()
    });
    assert!(!custom_policy.matches_inputs("Review", "Checks diffs", "rust, ui", "# Review"));
}

fn session() -> ResourceEditSession {
    ResourceEditSession::new(
        resource_id("one"),
        revision_id("one"),
        snapshot("One", "# One"),
    )
}

fn recovery_draft() -> Result<ResourceDraft, Box<dyn std::error::Error>> {
    Ok(ResourceDraft::try_new(
        DraftId::try_new("draft:recovered")?,
        resource_id("one"),
        Some(revision_id("one")),
        domain::identifiers::BundleDigest::try_new("base-digest")?,
        ResourceKind::Skill,
        "Recovered".into(),
        "Description".into(),
        Vec::new(),
        "# Recovered".into(),
        DraftGeneration::try_new(20)?,
        "1".into(),
    )?)
}

#[test]
fn field_edits_compare_before_copying_and_share_unchanged_fields() {
    let mut session = session();
    let name = Arc::clone(&session.current_snapshot().name);
    session.edit_content_str("# One");
    session.edit_model_invocation(
        session
            .current_snapshot()
            .invocation_policy()
            .allow_model_invocation,
    );
    assert_eq!(session.edit_generation(), 0);
    assert_eq!(session.status(), ResourceEditStatus::Clean);

    session.edit_content_str("# Two");
    assert_eq!(session.edit_generation(), 1);
    assert_eq!(session.current_snapshot().content(), "# Two");
    assert!(Arc::ptr_eq(&name, &session.current_snapshot().name));

    let request = session
        .begin_save()
        .unwrap_or_else(|| panic!("dirty edit must admit a save"));
    session.edit_name_str("Renamed");
    assert_eq!(request.snapshot().name(), "One");
    assert_eq!(session.current_snapshot().name(), "Renamed");
    assert_eq!(session.edit_generation(), 2);
}

#[test]
fn recovery_rejects_newer_edits_and_reopened_resources() {
    let mut first = session();
    let request = first
        .recovery_request()
        .unwrap_or_else(|| panic!("clean session"));
    assert!(first.accepts_recovery(&request));
    first.edit_content_str("# New text");
    assert!(!first.accepts_recovery(&request));
    first.edit_content_str("# One");
    assert!(!first.accepts_recovery(&request));
    assert!(!session().accepts_recovery(&request));
}

/// Both editors classify a recovered draft with one rule: it is compatible only when it was
/// written for the same Resource at the head the editor opened.
#[test]
fn inspector_and_sheet_recovery_share_one_compatibility_rule()
-> Result<(), Box<dyn std::error::Error>> {
    use super::authoring::{ResourceAuthoringIntent, ResourceAuthoringSession};
    use domain::identifiers::BundleDigest;
    let draft =
        |resource: &str, revision: &str| -> Result<ResourceDraft, Box<dyn std::error::Error>> {
            Ok(ResourceDraft::try_new(
                DraftId::try_new("draft:one")?,
                resource_id(resource),
                Some(revision_id(revision)),
                BundleDigest::try_new("digest")?,
                domain::resource::ResourceKind::Skill,
                "One".into(),
                String::new(),
                Vec::new(),
                "# Draft".into(),
                DraftGeneration::try_new(1)?,
                "1".into(),
            )?)
        };
    let inspector = session()
        .recovery_request()
        .ok_or("a clean inspector session offers recovery")?;
    let mut sheet_session = ResourceAuthoringSession::default();
    sheet_session.begin(
        ResourceAuthoringIntent::Update {
            resource_id: resource_id("one"),
            expected_head_revision_id: revision_id("one"),
            base_bundle_digest: "digest".into(),
            invocation_policy: InvocationPolicy::default(),
        },
        domain::resource::ResourceKind::Skill,
        snapshot("One", "# One"),
    )?;
    let sheet = sheet_session
        .recovery_request(&resource_id("one"))
        .ok_or("an open sheet offers recovery")?;
    for (draft, compatible) in [
        (draft("one", "one")?, true),
        (draft("one", "older")?, false),
        (draft("other", "one")?, false),
    ] {
        assert_eq!(
            inspector.is_compatible(&draft),
            compatible,
            "inspector {draft:?}"
        );
        assert_eq!(sheet.is_compatible(&draft), compatible, "sheet {draft:?}");
    }
    Ok(())
}

#[test]
fn recovery_rejects_changed_authoritative_head() {
    let mut session = session();
    let request = session
        .recovery_request()
        .unwrap_or_else(|| panic!("clean session"));
    session.admit_authoritative_update(AuthoritativeResourceUpdate::new(
        resource_id("one"),
        revision_id("new"),
        snapshot("One", "# New head"),
    ));
    assert!(!session.accepts_recovery(&request));
}

#[test]
fn recovery_preserves_durable_generation_and_rejects_duplicate_application()
-> Result<(), Box<dyn std::error::Error>> {
    let mut session = session();
    let request = session.recovery_request().ok_or("clean session")?;
    let draft = recovery_draft()?;
    assert!(session.restore_recovery(&request, &draft).is_some());
    assert_eq!(session.current_snapshot().content(), "# Recovered");
    assert_eq!(session.edit_generation(), 20);
    assert!(session.restore_recovery(&request, &draft).is_none());
    session.edit_content_str("# Later");
    assert_eq!(session.edit_generation(), 21);
    assert!(session.begin_save().is_some());
    Ok(())
}

#[test]
fn older_draft_is_reviewable_without_automatic_save() -> Result<(), Box<dyn std::error::Error>> {
    let mut session = ResourceEditSession::new(
        resource_id("one"),
        revision_id("new"),
        snapshot("One", "# Current"),
    );
    let request = session.recovery_request().ok_or("clean session")?;
    assert!(
        session
            .restore_recovery(&request, &recovery_draft()?)
            .is_some()
    );
    assert_eq!(session.current_snapshot().content(), "# Recovered");
    assert_eq!(session.status(), ResourceEditStatus::Conflict);
    assert!(session.begin_save().is_none());
    Ok(())
}

#[test]
fn reopened_session_rejects_previous_save_completion() {
    let mut previous = session();
    previous.edit_content_str("# Changed");
    let Some(request) = previous.begin_save() else {
        panic!("valid save");
    };
    let mut reopened = session();
    reopened.edit_content_str("# Changed");
    assert!(reopened.begin_save().is_some());
    assert_eq!(
        reopened.complete_save(
            request,
            SaveOutcome::Failed {
                message: "old".into()
            }
        ),
        SaveCompletionAdmission::Stale,
    );
    assert!(reopened.is_saving());
}

#[test]
fn edit_during_in_flight_save_keeps_one_latest_pending_snapshot() {
    let mut session = session();
    session.edit(snapshot("Edited", "# Edited"));
    let Some(first_request) = session.begin_save() else {
        panic!("the initial snapshot should be dirty for this test");
    };
    let latest = snapshot("Latest", "# Latest");

    session.edit(snapshot("Middle", "# Middle"));
    session.edit(latest.clone());

    assert_eq!(session.status(), ResourceEditStatus::Saving);
    assert_eq!(session.current_snapshot(), &latest);
    let completion = session.complete_save(
        first_request,
        SaveOutcome::Committed {
            head_revision_id: revision_id("two"),
            bundle_digest: "digest-two".into(),
            updated_at: "time-two".into(),
        },
    );
    let SaveCompletionAdmission::Committed {
        follow_up: Some(follow_up),
    } = completion
    else {
        panic!("a newer valid edit should be submitted after the first commit");
    };
    assert_eq!(follow_up.snapshot(), &latest);
    assert_eq!(follow_up.expected_head_revision_id(), &revision_id("two"));
}

#[test]
fn model_invocation_edits_share_the_serialized_save_lane() {
    let mut session = session();

    session.edit_model_invocation(true);

    assert_eq!(session.status(), ResourceEditStatus::Dirty);
    let request = session
        .begin_save()
        .unwrap_or_else(|| panic!("invocation edit should enter the save lane"));
    assert!(
        request
            .snapshot()
            .invocation_policy()
            .allow_model_invocation
    );

    session.edit_model_invocation(false);
    let completion = session.complete_save(
        request,
        SaveOutcome::Committed {
            head_revision_id: revision_id("two"),
            bundle_digest: "digest-two".into(),
            updated_at: "time-two".into(),
        },
    );
    let SaveCompletionAdmission::Committed {
        follow_up: Some(follow_up),
    } = completion
    else {
        panic!("the newer invocation edit should be coalesced behind the active save");
    };
    assert!(
        !follow_up
            .snapshot()
            .invocation_policy()
            .allow_model_invocation
    );
}

#[test]
fn stale_completion_is_rejected_after_a_follow_up_is_admitted() {
    let mut session = session();
    session.edit(snapshot("Edited", "# Edited"));
    let Some(first_request) = session.begin_save() else {
        panic!("the initial snapshot should be dirty for this test");
    };
    let stale_request = first_request.clone();
    session.edit(snapshot("Latest", "# Latest"));
    let _ = session.complete_save(
        first_request,
        SaveOutcome::Committed {
            head_revision_id: revision_id("two"),
            bundle_digest: "digest-two".into(),
            updated_at: "time-two".into(),
        },
    );
    let stale = session.complete_save(
        stale_request,
        SaveOutcome::Committed {
            head_revision_id: revision_id("stale"),
            bundle_digest: "digest-stale".into(),
            updated_at: "time-stale".into(),
        },
    );

    assert_eq!(stale, SaveCompletionAdmission::Stale);
    assert_eq!(&session.base_revision_id, &revision_id("two"));
}

#[test]
fn latest_snapshot_wins_over_intermediate_edits() {
    let mut session = session();
    session.edit(snapshot("Edited", "# Edited"));
    let Some(first_request) = session.begin_save() else {
        panic!("the initial snapshot should be dirty for this test");
    };
    session.edit(snapshot("Second", "# Second"));
    let latest = snapshot("Third", "# Third");
    session.edit(latest.clone());

    let completion = session.complete_save(
        first_request,
        SaveOutcome::Committed {
            head_revision_id: revision_id("two"),
            bundle_digest: "digest-two".into(),
            updated_at: "time-two".into(),
        },
    );
    let SaveCompletionAdmission::Committed {
        follow_up: Some(follow_up),
    } = completion
    else {
        panic!("the newest valid snapshot should be admitted");
    };

    assert_eq!(follow_up.snapshot(), &latest);
    assert!(session.save.accepts_completion(&follow_up));
}

#[test]
fn lifecycle_decision_drains_the_admitted_save_without_saving_newer_edits() {
    let mut session = session();
    session.edit(snapshot("Admitted", "# Admitted"));
    let Some(request) = session.begin_save() else {
        panic!("valid edit should save");
    };
    session.edit(snapshot("Unsubmitted", "# Unsubmitted"));
    let completion = session.complete_save_with_follow_up(
        request,
        SaveOutcome::Committed {
            head_revision_id: revision_id("two"),
            bundle_digest: "digest-two".into(),
            updated_at: "time-two".into(),
        },
        false,
    );
    assert!(matches!(
        completion,
        SaveCompletionAdmission::Committed { follow_up: None }
    ));
    assert!(!session.is_saving());
    assert_eq!(session.status(), ResourceEditStatus::Dirty);
    assert_eq!(session.current_snapshot().name(), "Unsubmitted");
    let Some(resumed) = session.begin_save() else {
        panic!("Save or resumed autosave should admit the retained edit");
    };
    assert_eq!(resumed.snapshot().name(), "Unsubmitted");
    assert_eq!(resumed.expected_head_revision_id(), &revision_id("two"));
}

#[test]
fn invalid_newer_edits_do_not_hide_an_in_flight_save_from_lifecycle_checks() {
    let mut session = session();
    session.edit(snapshot("Edited", "# Edited"));
    let Some(request) = session.begin_save() else {
        panic!("valid edit should save");
    };
    session.edit(snapshot("", "# Newer invalid edit"));
    assert_eq!(session.status(), ResourceEditStatus::Saving);
    assert!(session.is_saving());
    session.complete_save(
        request,
        SaveOutcome::Failed {
            message: "offline".into(),
        },
    );
    assert!(!session.is_saving());
    assert_eq!(session.current_snapshot().name(), "");
    assert_eq!(session.status(), ResourceEditStatus::Error);
}

#[test]
fn invalid_draft_becoming_valid_reopens_save_admission() {
    let mut session = session();
    session.edit(snapshot("", "# Draft"));

    assert_eq!(session.status(), ResourceEditStatus::Invalid);
    assert!(session.begin_save().is_none());

    session.edit(snapshot("Valid", "# Valid"));
    assert_eq!(session.status(), ResourceEditStatus::Dirty);
    assert!(session.begin_save().is_some());
}

#[test]
fn retry_after_failure_reuses_the_latest_local_snapshot() {
    let mut session = session();
    session.edit(snapshot("Edited", "# Edited"));
    let Some(first_request) = session.begin_save() else {
        panic!("the initial snapshot should be dirty for this test");
    };
    let failure = session.complete_save(
        first_request,
        SaveOutcome::Failed {
            message: "temporary failure".into(),
        },
    );

    assert_eq!(failure, SaveCompletionAdmission::Failed);
    assert_eq!(session.status(), ResourceEditStatus::Error);

    let Some(retry_request) = session.begin_save() else {
        panic!("a failed valid snapshot should be retryable");
    };
    assert_eq!(retry_request.snapshot(), session.current_snapshot());
    let success = session.complete_save(
        retry_request,
        SaveOutcome::Committed {
            head_revision_id: revision_id("two"),
            bundle_digest: "digest-two".into(),
            updated_at: "time-two".into(),
        },
    );

    assert_eq!(
        success,
        SaveCompletionAdmission::Committed { follow_up: None }
    );
    assert_eq!(session.status(), ResourceEditStatus::Clean);
}

#[test]
fn conflict_admission_preserves_dirty_text() {
    let mut session = session();
    let local = snapshot("Local", "# Local");
    session.edit(local.clone());
    let admission = session.admit_authoritative_update(AuthoritativeResourceUpdate::new(
        resource_id("one"),
        revision_id("remote"),
        snapshot("Remote", "# Remote"),
    ));

    assert_eq!(admission, AuthoritativeUpdateAdmission::Conflict);
    assert_eq!(session.status(), ResourceEditStatus::Conflict);
    assert_eq!(session.current_snapshot(), &local);
    assert!(session.save.is_conflicted());
    assert!(session.begin_save().is_none());
}
