//! Remembered declines and the Library-wide approvals query: Don't allow is stored per file and
//! digest, a declined file stops waiting until it changes, and only the user records one.

use super::file_approvals::{
    Fixture, SKILL_WITH_TOOLS, answers, approvals, approve, deliver, delivered_dir, detail,
    fixture, import_as, imported_id, mode, preview, write_folder,
};
use super::*;
use domain::trust::{ApprovalKind, FileApproval};
use engine::install_preview::{InstallDecision, WaitingApprovals};
use engine::operation::Actor;

/// The declines recorded for one Resource.
fn declines(
    fixture: &Fixture,
    resource_id: &ResourceId,
) -> Result<Vec<FileApproval>, Box<dyn Error>> {
    Ok(LibraryStore::open(fixture.library.path())?.file_declines(resource_id.as_str())?)
}

fn decline_as(
    fixture: &Fixture,
    resource_id: &ResourceId,
    declines: Vec<FileApproval>,
    actor: Actor,
) -> Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>> {
    let generation = fixture
        .coordinator
        .current_generation()
        .map_err(|_| CoordinatorError::Poisoned)?;
    fixture.coordinator.execute_as(
        LibraryCommand::Mutate {
            generation,
            mutation: LibraryMutation::DeclineFiles {
                resource_id: resource_id.clone(),
                declines,
            },
        },
        actor,
    )
}

fn waiting(fixture: &Fixture) -> Result<WaitingApprovals, Box<dyn Error>> {
    let CommandResult::WaitingApprovals { approvals } =
        fixture
            .coordinator
            .execute(LibraryCommand::ReadWaitingApprovals {
                generation: fixture.coordinator.current_generation()?,
            })?
    else {
        return Err("the approvals query did not complete".into());
    };
    Ok(*approvals)
}

/// Installs the folder (a script and permission fields) from the command line, which may not
/// answer for the user: its question is left waiting. Returns the Resource and its questions.
fn install_waiting(fixture: &Fixture) -> Result<(ResourceId, Vec<FileApproval>), Box<dyn Error>> {
    let folder = write_folder(fixture, SKILL_WITH_TOOLS)?;
    let preview = preview(fixture, &folder)?;
    let resource_id = imported_id(import_as(
        fixture,
        &folder,
        answers(&preview, &[]),
        Actor::cli("terminal")?,
    )?)?;
    let questions = preview
        .decisions
        .iter()
        .flat_map(InstallDecision::approvals)
        .collect::<Vec<_>>();
    assert_eq!(
        questions.len(),
        1,
        "one permissions question; the script asks nothing"
    );
    Ok((resource_id, questions))
}

fn question(
    questions: &[FileApproval],
    kind: ApprovalKind,
) -> Result<FileApproval, Box<dyn Error>> {
    Ok(questions
        .iter()
        .find(|question| question.kind == kind)
        .cloned()
        .ok_or("no such question")?)
}

/// An agent edit of the entrypoint, which changes its digest.
fn agent_edit(fixture: &Fixture, resource_id: &ResourceId) -> Result<(), Box<dyn Error>> {
    let current = detail(fixture, resource_id)?;
    fixture.coordinator.execute_as(
        LibraryCommand::Mutate {
            generation: fixture.coordinator.current_generation()?,
            mutation: LibraryMutation::UpdateResource {
                input: UpdateResourceInput {
                    id: resource_id.clone(),
                    name: current.resource.name.clone(),
                    description: current.resource.description.clone(),
                    content: format!("{}\nOne more line.\n", current.resource.entrypoint_content),
                    tags: current.resource.tags.clone(),
                    invocation_policy: current.resource.invocation_policy,
                },
                precondition: current.precondition(),
            },
        },
        Actor::agent("claude-code")?,
    )?;
    Ok(())
}

#[test]
fn a_declined_file_stops_waiting_until_it_changes() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (resource_id, questions) = install_waiting(&fixture)?;
    assert_eq!(
        declines(&fixture, &resource_id)?,
        [] as [domain::trust::FileApproval; 0]
    );
    assert_eq!(detail(&fixture, &resource_id)?.awaiting_approval, 1);
    let listed = waiting(&fixture)?;
    assert_eq!(listed.count(), 1);
    assert_eq!(listed.resources[0].resource_id, resource_id);
    let decisions = &listed.resources[0].decisions;
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].path, "SKILL.md");

    let permissions = question(&questions, ApprovalKind::Permissions)?;
    decline_as(
        &fixture,
        &resource_id,
        vec![permissions.clone()],
        Actor::app(),
    )?;
    assert_eq!(declines(&fixture, &resource_id)?, vec![permissions]);
    assert_eq!(detail(&fixture, &resource_id)?.awaiting_approval, 0);
    assert_eq!(waiting(&fixture)?.count(), 0);

    // A changed entrypoint is other bytes: its permissions wait again.
    agent_edit(&fixture, &resource_id)?;
    assert_eq!(detail(&fixture, &resource_id)?.awaiting_approval, 1);
    let listed = waiting(&fixture)?;
    assert_eq!(listed.count(), 1);
    assert!(
        listed.resources[0]
            .decisions
            .iter()
            .all(|decision| decision.permissions.is_some())
    );
    Ok(())
}

/// Allow and Don't allow decide only the capability fields; the script is delivered `0755`
/// whatever the answer.
#[test]
fn allowing_after_declining_delivers_and_declining_after_allowing_restricts()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (resource_id, questions) = install_waiting(&fixture)?;
    decline_as(&fixture, &resource_id, questions.clone(), Actor::app())?;
    let plan = deliver(&fixture, &resource_id)?;
    assert_eq!(
        plan.plan.compatibility,
        domain::resource::Compatibility::Lossy
    );
    let delivered = delivered_dir(&fixture, &resource_id)?;
    assert_eq!(mode(&delivered.join("scripts/x.sh"))?, 0o755);

    approve(&fixture, &resource_id, questions.clone(), None)?;
    assert!(
        declines(&fixture, &resource_id)?.is_empty(),
        "allowing removes the decline"
    );
    let plan = deliver(&fixture, &resource_id)?;
    assert_eq!(
        plan.plan.compatibility,
        domain::resource::Compatibility::Exact
    );
    assert_eq!(mode(&delivered.join("scripts/x.sh"))?, 0o755);
    assert!(fs::read_to_string(delivered.join("SKILL.md"))?.contains("allowed-tools"));

    decline_as(&fixture, &resource_id, questions, Actor::app())?;
    assert!(
        approvals(&fixture, &resource_id)?.is_empty(),
        "Don't allow takes the approval back"
    );
    assert_eq!(declines(&fixture, &resource_id)?.len(), 1);
    let plan = deliver(&fixture, &resource_id)?;
    assert_eq!(
        plan.plan.compatibility,
        domain::resource::Compatibility::Lossy
    );
    assert_eq!(mode(&delivered.join("scripts/x.sh"))?, 0o755);
    assert!(!fs::read_to_string(delivered.join("SKILL.md"))?.contains("allowed-tools"));
    assert_eq!(detail(&fixture, &resource_id)?.awaiting_approval, 0);
    Ok(())
}

#[test]
fn only_the_user_declines_and_only_current_files() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (resource_id, questions) = install_waiting(&fixture)?;
    for actor in [Actor::cli("terminal")?, Actor::agent("claude-code")?] {
        let refused = decline_as(&fixture, &resource_id, questions.clone(), actor.clone());
        assert!(refused.is_err(), "{actor:?} declined a file");
    }
    assert_eq!(
        declines(&fixture, &resource_id)?,
        [] as [domain::trust::FileApproval; 0]
    );

    let stale = FileApproval {
        digest: harnesses::fingerprint::sha256(b"other bytes"),
        ..question(&questions, ApprovalKind::Permissions)?
    };
    assert!(
        decline_as(&fixture, &resource_id, vec![stale], Actor::app()).is_err(),
        "a decline of other bytes is refused"
    );
    assert_eq!(
        declines(&fixture, &resource_id)?,
        [] as [domain::trust::FileApproval; 0]
    );
    assert_eq!(detail(&fixture, &resource_id)?.awaiting_approval, 1);
    Ok(())
}

#[test]
fn an_installs_declined_answers_are_remembered() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let folder = write_folder(&fixture, SKILL_WITH_TOOLS)?;
    let preview = preview(&fixture, &folder)?;
    let resource_id = imported_id(import_as(
        &fixture,
        &folder,
        answers(&preview, &[]),
        Actor::app(),
    )?)?;
    let declined = declines(&fixture, &resource_id)?;
    assert_eq!(declined.len(), 1);
    assert_eq!(declined[0].kind, ApprovalKind::Permissions);
    assert_eq!(
        approvals(&fixture, &resource_id)?,
        [] as [domain::trust::FileApproval; 0]
    );
    assert_eq!(detail(&fixture, &resource_id)?.awaiting_approval, 0);
    assert_eq!(waiting(&fixture)?.count(), 0);
    Ok(())
}

/// A command-line install may decline nothing for the user: its answers are not remembered.
#[test]
fn a_command_line_install_records_no_declines() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (resource_id, _) = install_waiting(&fixture)?;
    assert_eq!(
        declines(&fixture, &resource_id)?,
        [] as [domain::trust::FileApproval; 0]
    );
    assert_eq!(detail(&fixture, &resource_id)?.awaiting_approval, 1);
    Ok(())
}

#[test]
fn the_query_lists_one_entry_per_waiting_resource() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let (first, _) = install_waiting(&fixture)?;
    let folder = fixture.folders.path().join("deploy");
    fs::create_dir_all(&folder)?;
    fs::write(
        folder.join("SKILL.md"),
        "---\nname: deploy\ndescription: Deploys.\nallowed-tools: Bash(*)\n---\n# Deploy\n",
    )?;
    let second_preview = preview(&fixture, &folder)?;
    let second = imported_id(import_as(
        &fixture,
        &folder,
        answers(&second_preview, &[]),
        Actor::cli("terminal")?,
    )?)?;

    let listed = waiting(&fixture)?;
    assert_eq!(listed.count(), 2, "one entry per Resource, not per file");
    assert_eq!(listed.resources.len(), listed.count());
    let entry = |id: &ResourceId| {
        listed
            .resources
            .iter()
            .find(|entry| entry.resource_id == *id)
            .ok_or("missing entry")
    };
    let first_entry = entry(&first)?;
    assert_eq!(first_entry.name, "release-notes");
    assert_eq!(first_entry.kind, ResourceKind::Skill);
    assert_eq!(
        first_entry
            .decisions
            .iter()
            .map(|decision| decision.approvals().len())
            .sum::<usize>(),
        detail(&fixture, &first)?.awaiting_approval
    );
    assert_eq!(entry(&second)?.name, "deploy");
    assert!(
        listed
            .resources
            .iter()
            .all(|entry| entry.resource_id == first || entry.resource_id == second),
        "a Resource with nothing to approve is not listed"
    );
    Ok(())
}

/// The Resource read model lists the permissions declined at its current digests, which is
/// what Allow on its page approves: approving exactly those delivers the fields and clears the
/// list. A decline of other bytes is not listed.
#[test]
fn the_detail_lists_declined_permissions_until_they_are_allowed() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let folder = write_folder(&fixture, SKILL_WITH_TOOLS)?;
    let preview = preview(&fixture, &folder)?;
    let resource_id = imported_id(import_as(
        &fixture,
        &folder,
        answers(&preview, &[]),
        Actor::app(),
    )?)?;
    let declined = detail(&fixture, &resource_id)?.declined_permissions;
    assert_eq!(declined, declines(&fixture, &resource_id)?);
    assert_eq!(declined.len(), 1);
    assert_eq!(declined[0].kind, ApprovalKind::Permissions);
    deliver(&fixture, &resource_id)?;
    let delivered = delivered_dir(&fixture, &resource_id)?;
    assert!(!fs::read_to_string(delivered.join("SKILL.md"))?.contains("allowed-tools"));

    approve(&fixture, &resource_id, declined, None)?;
    let after = detail(&fixture, &resource_id)?;
    assert_eq!(
        after.declined_permissions,
        [] as [domain::trust::FileApproval; 0]
    );
    assert_eq!(after.awaiting_approval, 0);
    deliver(&fixture, &resource_id)?;
    assert!(fs::read_to_string(delivered.join("SKILL.md"))?.contains("allowed-tools"));

    // Declined again, then the entrypoint changes: the decline names other bytes, so it is not
    // listed, and the new bytes wait.
    let fixture = super::file_approvals::fixture()?;
    let (other, questions) = install_waiting(&fixture)?;
    decline_as(&fixture, &other, questions, Actor::app())?;
    assert_eq!(detail(&fixture, &other)?.declined_permissions.len(), 1);
    agent_edit(&fixture, &other)?;
    let edited = detail(&fixture, &other)?;
    assert_eq!(
        edited.declined_permissions,
        [] as [domain::trust::FileApproval; 0]
    );
    assert_eq!(edited.awaiting_approval, 1);
    Ok(())
}

/// Unreadable declined permissions surface via `permissions_unreadable` on the detail rather than
/// emitting per-harness `TakenCopyReason::CouldntUpdate` rows; approving them clears the state
/// and delivers normally.
#[test]
fn unreadable_declined_permissions_surface_cleanly_without_per_harness_errors()
-> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let folder = write_folder(
        &fixture,
        "---\ndescription: Generate AI daily news report\nargument-hint: [day|week|month] [--save [path]]\n---\n# AI Daily\n",
    )?;
    let preview = preview(&fixture, &folder)?;
    let resource_id = imported_id(import_as(
        &fixture,
        &folder,
        answers(&preview, &[]),
        Actor::app(),
    )?)?;

    // Use `ReadResourceReview` (the app detail read that populates `taken_copies`).
    let CommandResult::Resource {
        detail: review_detail,
        ..
    } = fixture
        .coordinator
        .execute(LibraryCommand::ReadResourceReview {
            generation: fixture.coordinator.current_generation()?,
            resource_id: resource_id.clone(),
        })?
    else {
        return Err("expected detail".into());
    };
    assert!(
        review_detail.permissions_unreadable,
        "unapproved unreadable permissions must flag permissions_unreadable"
    );
    assert_eq!(review_detail.declined_permissions.len(), 1);
    assert_eq!(review_detail.awaiting_approval, 0);
    assert!(
        review_detail.taken_copies.is_empty(),
        "must not emit per-harness CouldntUpdate rows for unreadable permissions: {:?}",
        review_detail.taken_copies
    );

    // Approving the declined permission clears `permissions_unreadable` and allows delivery.
    approve(
        &fixture,
        &resource_id,
        review_detail.declined_permissions,
        None,
    )?;
    let after = detail(&fixture, &resource_id)?;
    assert!(!after.permissions_unreadable);
    assert!(after.declined_permissions.is_empty());
    deliver(&fixture, &resource_id)?;
    let delivered = delivered_dir(&fixture, &resource_id)?;
    assert!(fs::read_to_string(delivered.join("SKILL.md"))?.contains("# AI Daily"));
    Ok(())
}
