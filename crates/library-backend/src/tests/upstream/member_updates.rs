//! Per-skill updates of a source: going back to an earlier version pauses that one skill, a
//! paused or edited skill keeps its copy when its source updates (nothing waits for an
//! answer), and the update it did not take can be used later.

use super::*;
use domain::identifiers::RevisionId;
use engine::upstream::{FollowState, FollowUpdates, PauseReason, WaitingBecause};

/// A source of two skills, `notes` and `review`, at `commit`.
fn two_skills(commit: char, notes: &str, review: &str) -> Result<UpstreamSnapshot, Box<dyn Error>> {
    snapshot(
        commit,
        &[
            ("notes/SKILL.md", notes, false),
            ("review/SKILL.md", review, false),
        ],
    )
}

fn notes_at(version: &str) -> String {
    NOTES.replace("# Notes", &format!("# Notes {version}"))
}

fn review_at(version: &str) -> String {
    REVIEW.replace("# Review", &format!("# Review {version}"))
}

fn mutate(fixture: &Fixture, mutation: LibraryMutation) -> Result<CommandResult, Box<dyn Error>> {
    Ok(fixture.coordinator.execute_as(
        LibraryCommand::Mutate {
            generation: fixture.coordinator.current_generation()?,
            mutation,
        },
        Actor::app(),
    )?)
}

/// Resolves `next` as Kitling applies an update for the user, with nothing approved.
fn apply_update(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    next: &UpstreamSnapshot,
) -> Result<(), Box<dyn Error>> {
    let plan = plan(fixture, source_id, next)?;
    let answers = engine::source_review::update_answers(&plan);
    let reviewed = reviewed_update(next, &plan, &[])?;
    committed(resolve_as(
        fixture,
        source_id,
        next,
        answers.resolutions,
        reviewed,
        Actor::app(),
    )?)?;
    Ok(())
}

/// The member of `source_id` called `name`.
fn member_named(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    name: &str,
) -> Result<ResourceId, Box<dyn Error>> {
    Ok(status(fixture, source_id)?
        .members
        .into_iter()
        .find(|member| member.name == name)
        .ok_or_else(|| format!("no member {name}"))?
        .resource_id)
}

fn updates_of(
    fixture: &Fixture,
    source_id: &UpstreamSourceId,
    resource_id: &ResourceId,
) -> Result<FollowState, Box<dyn Error>> {
    updates_in(&fixture.coordinator, source_id, resource_id)
}

/// How `resource_id` takes its source's updates, read through `coordinator`.
fn updates_in(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    source_id: &UpstreamSourceId,
    resource_id: &ResourceId,
) -> Result<FollowState, Box<dyn Error>> {
    let CommandResult::Upstream { answer } = coordinator.execute(LibraryCommand::ReadUpstream {
        generation: coordinator.current_generation()?,
        query: UpstreamQuery::Source {
            source_id: source_id.clone(),
        },
    })?
    else {
        return Err("upstream read did not complete".into());
    };
    let UpstreamAnswer::Source(status) = *answer else {
        return Err("not a status".into());
    };
    Ok(status
        .members
        .into_iter()
        .find(|member| member.resource_id == *resource_id)
        .ok_or("not a member")?
        .updates)
}

/// The Library of `fixture` opened again, as a new process would.
fn reopen(fixture: &Fixture) -> LibraryCoordinator<SqliteLibraryBackend> {
    LibraryCoordinator::new(
        LibraryId::from_u128(2),
        SqliteLibraryBackend::new(fixture.library.path(), fixture.environment.clone()),
        CoordinatorConfig::default(),
    )
}

/// Every revision of `resource_id`, newest first.
fn revision_ids(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<Vec<RevisionId>, Box<dyn Error>> {
    let CommandResult::Revisions { revisions, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::ReadResourceRevisions {
                generation: fixture.coordinator.current_generation()?,
                resource_id: resource_id.clone(),
                limit: 20,
                include_unpublished: false,
            })?
    else {
        return Err("revisions read did not complete".into());
    };
    Ok(revisions
        .iter()
        .map(|revision| revision.revision_id().clone())
        .collect())
}

fn content(fixture: &Fixture, resource_id: &ResourceId) -> Result<String, Box<dyn Error>> {
    let resource = resource(fixture, resource_id)?;
    Ok(resource.entrypoint_content.clone())
}

/// Going back to an earlier version pauses that skill: the next update leaves it alone while
/// the source's other skill updates and the pin moves. Once resumed, the update after that
/// replaces it.
#[test]
fn going_back_pauses_that_skill_until_updates_resume() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(&fixture, &two_skills('a', NOTES, REVIEW)?, &[])?;
    let notes = member_named(&fixture, &source_id, "release-notes")?;
    let review = member_named(&fixture, &source_id, "code-review")?;
    apply_update(
        &fixture,
        &source_id,
        &two_skills('b', &notes_at("2"), REVIEW)?,
    )?;
    assert!(content(&fixture, &notes)?.ends_with("# Notes 2\n"));
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Following
    );

    // Use this version: the one first installed.
    let revisions = revision_ids(&fixture, &notes)?;
    mutate(
        &fixture,
        LibraryMutation::RestoreRevision {
            resource_id: notes.clone(),
            revision_id: revisions[1].clone(),
            expected_head_revision_id: revisions[0].clone(),
        },
    )?;
    assert!(content(&fixture, &notes)?.ends_with("# Notes\n"));
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Paused(PauseReason::WentBack)
    );

    let third = two_skills('c', &notes_at("3"), &review_at("2"))?;
    apply_update(&fixture, &source_id, &third)?;
    assert!(
        content(&fixture, &notes)?.ends_with("# Notes\n"),
        "a paused skill keeps its content"
    );
    assert!(
        content(&fixture, &review)?.ends_with("# Review 2\n"),
        "the rest of the source updates"
    );
    assert_eq!(status(&fixture, &source_id)?.source.pin, third.pin());
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::WentBack))
    );
    assert_eq!(
        updates_of(&fixture, &source_id, &review)?,
        FollowState::Following
    );

    mutate(
        &fixture,
        LibraryMutation::SetUpstreamUpdates {
            resource_id: notes.clone(),
            updates: FollowUpdates::Following,
        },
    )?;
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Following
    );
    apply_update(
        &fixture,
        &source_id,
        &two_skills('d', &notes_at("4"), &review_at("2"))?,
    )?;
    assert!(
        content(&fixture, &notes)?.ends_with("# Notes 4\n"),
        "once resumed, the next update applies"
    );
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Following
    );
    Ok(())
}

fn clocked_fixture()
-> Result<(Fixture, std::sync::Arc<std::sync::atomic::AtomicU64>), Box<dyn Error>> {
    use crate::edit_flow::EditFlow;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    let library = tempdir()?;
    let home = tempdir()?;
    fs::create_dir_all(home.path().join(".cursor"))?;
    ResourceAuthoring::default()
        .create_resource(library.path(), skill_input("Own skill", "# Own skill\n"))?;
    let environment = HarnessEnvironment::for_home(home.path());
    let clock = Arc::new(AtomicU64::new(0));
    let clock_reader = Arc::clone(&clock);
    let backend = SqliteLibraryBackend::new(library.path(), environment.clone()).with_edit_flow(
        EditFlow::default()
            .with_clock(move || Duration::from_secs(clock_reader.load(Ordering::SeqCst))),
    );
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend,
        CoordinatorConfig::default(),
    );
    Ok((
        Fixture {
            library,
            home,
            coordinator,
            environment,
        },
        clock,
    ))
}

fn deliver_to_cursor(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<(HarnessTarget, std::path::PathBuf), Box<dyn Error>> {
    let mut snapshot = load_test_snapshot(fixture.library.path())?;
    apply_harness_inventory(&mut snapshot, &fixture.environment);
    let cursor = snapshot
        .targets
        .iter()
        .find(|target| target.harness == HarnessId::Cursor && target.scope == Scope::User)
        .cloned()
        .ok_or("Cursor user target missing")?;
    let CommandResult::TargetInstallPlan { plan, .. } =
        fixture
            .coordinator
            .execute(LibraryCommand::PrepareInstallPlan {
                generation: fixture.coordinator.current_generation()?,
                resource_id: resource_id.clone(),
                target_id: cursor.id.to_string(),
                expected_target_root: cursor
                    .install_root(ResourceKind::Skill)
                    .to_string_lossy()
                    .into_owned(),
                precondition: current_precondition(&fixture.coordinator, resource_id)?,
                targets: None,
            })?
    else {
        return Err("install plan missing".into());
    };
    mutate(
        fixture,
        LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
        },
    )?;
    let receipt = load_test_snapshot(fixture.library.path())?
        .installation_receipts
        .into_iter()
        .find(|receipt| receipt.resource_id == *resource_id && receipt.target_id == cursor.id)
        .ok_or("Cursor installation receipt missing")?;
    Ok((
        cursor,
        std::path::PathBuf::from(&receipt.artifact_root).join("SKILL.md"),
    ))
}

fn assert_saved_cursor_copy(
    library: &Path,
    notes: &ResourceId,
    head_before: &domain::lineage::ResourceHead,
    published_before: usize,
) -> Result<(), Box<dyn Error>> {
    let mut store = LibraryStore::open(library)?;
    assert_eq!(store.resource_head(notes)?, Some(head_before.clone()));
    assert_eq!(
        store.resource_revisions(notes.as_str(), 10)?.len(),
        published_before
    );
    let history = store.resource_revision_history(notes.as_str(), 10)?;
    let saved = history
        .iter()
        .filter(|revision| revision.is_saved_copy())
        .collect::<Vec<_>>();
    assert_eq!(saved.len(), 1, "one saved copy row: {history:?}");
    assert_eq!(
        saved[0].parents.as_slice(),
        std::slice::from_ref(&head_before.revision_id)
    );
    assert!(
        matches!(
            saved[0].origin(),
            Some(RevisionOrigin::SavedFromHarness {
                harness: HarnessId::Cursor,
                ..
            })
        ),
        "{:?}",
        saved[0].origin()
    );
    assert!(
        history
            .iter()
            .all(|revision| !matches!(revision.origin(), Some(RevisionOrigin::Restored { .. })))
    );
    let saved_files = store.revision_files(notes, saved[0].revision_id())?;
    assert!(
        matches!(
            &saved_files.files[0].content,
            engine::read_models::RevisionFileContent::Text(text)
                if text.ends_with("# Notes cursor edit\n")
        ),
        "saved copy holds the local edit: {:?}",
        saved_files.files[0].content
    );
    Ok(())
}

/// Using Kitling's version on an edited harness copy of an upstream-tracked skill backs it up as
/// a saved copy without running Restore, so the head never moves and upstream updates stay
/// `Following` (never paused with `PauseReason::WentBack`).
#[test]
fn taking_over_a_harness_copy_does_not_pause_upstream_updates() -> Result<(), Box<dyn Error>> {
    use crate::edit_flow::EDIT_QUIET_PERIOD;
    use std::sync::atomic::Ordering;

    let (fixture, clock) = clocked_fixture()?;
    let (source_id, _) = install(&fixture, &two_skills('a', NOTES, REVIEW)?, &[])?;
    let notes = member_named(&fixture, &source_id, "release-notes")?;
    let (cursor, cursor_copy) = deliver_to_cursor(&fixture, &notes)?;

    // Upstream updates to v2, and Cursor's copy is edited locally -> conflict on both sides.
    apply_update(
        &fixture,
        &source_id,
        &two_skills('b', &notes_at("2"), REVIEW)?,
    )?;
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Following
    );
    fs::write(&cursor_copy, notes_at("cursor edit"))?;
    for advance in [0, EDIT_QUIET_PERIOD.as_secs()] {
        clock.fetch_add(advance, Ordering::SeqCst);
        fixture
            .coordinator
            .execute(LibraryCommand::ObserveSources {
                generation: fixture.coordinator.current_generation()?,
                request: SourceRefreshRequest::full_scan(),
            })?;
    }

    let mut store = LibraryStore::open(fixture.library.path())?;
    let head_before = store
        .resource_head(&notes)?
        .ok_or("head missing before take over")?;
    let published_before = store.resource_revisions(notes.as_str(), 10)?.len();
    drop(store);

    mutate(
        &fixture,
        LibraryMutation::TakeOverCopies {
            resource_id: notes.clone(),
            target_ids: vec![cursor.id.to_string()],
        },
    )?;

    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Following,
        "taking over a harness copy must not set PauseReason::WentBack"
    );
    assert!(
        fs::read_to_string(&cursor_copy)?.ends_with("# Notes 2\n"),
        "{}",
        fs::read_to_string(&cursor_copy)?
    );
    assert_saved_cursor_copy(
        fixture.library.path(),
        &notes,
        &head_before,
        published_before,
    )?;

    // The next upstream update still applies automatically.
    apply_update(
        &fixture,
        &source_id,
        &two_skills('c', &notes_at("3"), REVIEW)?,
    )?;
    assert!(
        content(&fixture, &notes)?.ends_with("# Notes 3\n"),
        "following skill still receives the next upstream update"
    );
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Following
    );
    Ok(())
}

/// An update never overwrites a skill the user edited, and nothing waits for an answer: the
/// rest of the source updates, the edited skill keeps the user's copy with the update
/// available, and using it later takes the update and keeps the edit in its history.
#[test]
fn an_edited_skill_keeps_its_copy_and_can_take_the_update_later() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(&fixture, &two_skills('a', NOTES, REVIEW)?, &[])?;
    let notes = member_named(&fixture, &source_id, "release-notes")?;
    let review = member_named(&fixture, &source_id, "code-review")?;
    mutate(
        &fixture,
        LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                id: notes.clone(),
                name: "release-notes".into(),
                description: "Writes release notes.".into(),
                content: "# Notes, my way\n".into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
            precondition: current_precondition(&fixture.coordinator, &notes)?,
        },
    )?;
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Following
    );
    let edited_revisions = revision_ids(&fixture, &notes)?;

    let next = two_skills('b', &notes_at("2"), &review_at("2"))?;
    apply_update(&fixture, &source_id, &next)?;
    assert!(
        content(&fixture, &notes)?.contains("my way"),
        "the edit stays"
    );
    assert!(content(&fixture, &review)?.ends_with("# Review 2\n"));
    assert_eq!(status(&fixture, &source_id)?.source.pin, next.pin());
    assert!(
        plan(&fixture, &source_id, &next)?
            .members
            .iter()
            .all(|member| !member.changes()),
        "nothing of the update is left to apply"
    );
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::UpdateWaiting(WaitingBecause::Edited)
    );

    let used = mutate(
        &fixture,
        LibraryMutation::UseSourceVersion {
            resource_id: notes.clone(),
        },
    )?;
    assert_eq!(committed(used)?.1, vec![notes.clone()]);
    assert!(content(&fixture, &notes)?.ends_with("# Notes 2\n"));
    assert_eq!(
        latest_origin(&fixture, &notes)?,
        Some(RevisionOrigin::ReceivedFromUpstream {
            source: "acme/skills".to_owned(),
            commit: "b".repeat(40),
        })
    );
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Following
    );
    assert!(
        revision_ids(&fixture, &notes)?.contains(&edited_revisions[0]),
        "the edit stays in the skill's history"
    );
    Ok(())
}

/// Using the available update also resumes a paused skill.
#[test]
fn taking_the_update_resumes_a_paused_skill() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(&fixture, &two_skills('a', NOTES, REVIEW)?, &[])?;
    let notes = member_named(&fixture, &source_id, "release-notes")?;
    mutate(
        &fixture,
        LibraryMutation::SetUpstreamUpdates {
            resource_id: notes.clone(),
            updates: FollowUpdates::Paused,
        },
    )?;
    apply_update(
        &fixture,
        &source_id,
        &two_skills('b', &notes_at("2"), REVIEW)?,
    )?;
    assert!(content(&fixture, &notes)?.ends_with("# Notes\n"));
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::Chosen))
    );
    mutate(
        &fixture,
        LibraryMutation::UseSourceVersion {
            resource_id: notes.clone(),
        },
    )?;
    assert!(content(&fixture, &notes)?.ends_with("# Notes 2\n"));
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Following
    );
    Ok(())
}

/// Pausing and resuming one skill is stored with the Library, so it holds after the Library is
/// opened again; only the app may do either.
#[test]
fn pausing_one_skill_survives_reopening_the_library() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(&fixture, &two_skills('a', NOTES, REVIEW)?, &[])?;
    let notes = member_named(&fixture, &source_id, "release-notes")?;
    let set = |updates: FollowUpdates| LibraryMutation::SetUpstreamUpdates {
        resource_id: notes.clone(),
        updates,
    };
    for actor in [Actor::agent("claude-code")?, Actor::cli("terminal")?] {
        let refused = fixture.coordinator.execute_as(
            LibraryCommand::Mutate {
                generation: fixture.coordinator.current_generation()?,
                mutation: set(FollowUpdates::Paused),
            },
            actor.clone(),
        );
        assert!(refused.is_err(), "{actor:?} paused a skill");
    }
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Following
    );

    mutate(&fixture, set(FollowUpdates::Paused))?;
    let reopened = reopen(&fixture);
    assert_eq!(
        updates_in(&reopened, &source_id, &notes)?,
        FollowState::Paused(PauseReason::Chosen)
    );
    reopened.execute_as(
        LibraryCommand::Mutate {
            generation: reopened.current_generation()?,
            mutation: set(FollowUpdates::Following),
        },
        Actor::app(),
    )?;
    assert_eq!(
        updates_in(&reopen(&fixture), &source_id, &notes)?,
        FollowState::Following
    );
    Ok(())
}

/// A pause set while an update is being reviewed holds: the update's answers were read before
/// the pause, yet the paused skill keeps its content and the rest of the source updates.
#[test]
fn a_pause_set_during_the_review_keeps_that_skill() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(&fixture, &two_skills('a', NOTES, REVIEW)?, &[])?;
    let notes = member_named(&fixture, &source_id, "release-notes")?;
    let review = member_named(&fixture, &source_id, "code-review")?;
    let next = two_skills('b', &notes_at("2"), &review_at("2"))?;
    let plan = plan(&fixture, &source_id, &next)?;
    let answers = engine::source_review::update_answers(&plan);
    let reviewed = reviewed_update(&next, &plan, &[])?;

    mutate(
        &fixture,
        LibraryMutation::SetUpstreamUpdates {
            resource_id: notes.clone(),
            updates: FollowUpdates::Paused,
        },
    )?;
    committed(resolve_as(
        &fixture,
        &source_id,
        &next,
        answers.resolutions,
        reviewed,
        Actor::app(),
    )?)?;

    assert!(
        content(&fixture, &notes)?.ends_with("# Notes\n"),
        "the skill paused during the review keeps its content"
    );
    assert!(content(&fixture, &review)?.ends_with("# Review 2\n"));
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::Chosen))
    );
    Ok(())
}

/// The before-update eval check (docs/evals-plan.md, Phase 5): held updates wait as Checking,
/// the check reads the incoming files without applying them, a regressed update never becomes
/// the head, and using it anyway applies it.
#[test]
fn a_held_update_waits_for_its_check_and_a_regressed_one_never_applies()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(&fixture, &two_skills('a', NOTES, REVIEW)?, &[])?;
    let notes = member_named(&fixture, &source_id, "release-notes")?;
    mutate(
        &fixture,
        LibraryMutation::SetUpstreamUpdates {
            resource_id: notes.clone(),
            updates: FollowUpdates::HeldForCheck,
        },
    )?;
    let head = revision_ids(&fixture, &notes)?;
    apply_update(
        &fixture,
        &source_id,
        &two_skills('b', &notes_at("2"), REVIEW)?,
    )?;
    assert_eq!(
        revision_ids(&fixture, &notes)?,
        head,
        "a held update isn't applied"
    );
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::Checking))
    );

    let CommandResult::EvalIncoming { incoming } =
        fixture
            .coordinator
            .execute(LibraryCommand::ReadEvalIncoming {
                generation: fixture.coordinator.current_generation()?,
                resource_id: notes.clone(),
            })?
    else {
        return Err("incoming read did not complete".into());
    };
    let incoming = incoming.ok_or("an update waits")?;
    assert_eq!(incoming.paused, Some(PauseReason::Checking));
    assert!(
        incoming
            .files
            .iter()
            .any(|file| String::from_utf8_lossy(&file.content).contains("# Notes 2"))
    );

    mutate(
        &fixture,
        LibraryMutation::SetUpstreamUpdates {
            resource_id: notes.clone(),
            updates: FollowUpdates::Regressed,
        },
    )?;
    assert_eq!(
        revision_ids(&fixture, &notes)?,
        head,
        "a regressed update never becomes the head"
    );
    assert!(content(&fixture, &notes)?.ends_with("# Notes\n"));
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::UpdateWaiting(WaitingBecause::Paused(PauseReason::Regressed))
    );

    // Run check again holds it for the check, which then couldn't finish, then moved down too
    // close to call: it still waits each time, and Run check again holds it for the check.
    for (updates, waits) in [
        (FollowUpdates::HeldForCheck, PauseReason::Checking),
        (FollowUpdates::Unfinished, PauseReason::Unfinished),
        (FollowUpdates::HeldForCheck, PauseReason::Checking),
        (FollowUpdates::TooClose, PauseReason::TooClose),
        (FollowUpdates::HeldForCheck, PauseReason::Checking),
    ] {
        mutate(
            &fixture,
            LibraryMutation::SetUpstreamUpdates {
                resource_id: notes.clone(),
                updates,
            },
        )?;
        assert_eq!(
            updates_of(&fixture, &source_id, &notes)?,
            FollowState::UpdateWaiting(WaitingBecause::Paused(waits)),
            "{updates:?}"
        );
        assert_eq!(revision_ids(&fixture, &notes)?, head, "it never applies");
    }

    mutate(
        &fixture,
        LibraryMutation::UseSourceVersion {
            resource_id: notes.clone(),
        },
    )?;
    assert!(
        content(&fixture, &notes)?.ends_with("# Notes 2\n"),
        "Use the update anyway applies it"
    );
    Ok(())
}

/// A pause the person chose stays theirs: the check never takes it over.
#[test]
fn holding_for_a_check_never_replaces_the_persons_own_pause() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (source_id, _) = install(&fixture, &two_skills('a', NOTES, REVIEW)?, &[])?;
    let notes = member_named(&fixture, &source_id, "release-notes")?;
    for updates in [FollowUpdates::Paused, FollowUpdates::HeldForCheck] {
        mutate(
            &fixture,
            LibraryMutation::SetUpstreamUpdates {
                resource_id: notes.clone(),
                updates,
            },
        )?;
    }
    assert_eq!(
        updates_of(&fixture, &source_id, &notes)?,
        FollowState::Paused(PauseReason::Chosen)
    );
    Ok(())
}
