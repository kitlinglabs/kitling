//! Agent changes: content applies at once as a new version named for the agent, while tools it
//! asks to run without asking wait on the Resource until the user allows them.

use super::file_approvals::{
    SKILL, SKILL_WITH_TOOLS, answers, approvals, deliver, delivered_dir, detail, fixture,
    import_as, imported_id, preview, write_folder,
};
use super::*;
use domain::content_proposal::{ContentProposal, ProposedChange};
use domain::revision::RevisionOrigin;
use engine::contexts::{ContextApplication as _, ContextMutation};
use engine::operation::Actor;

/// `SKILL` with a changed body and `allowed-tools` added.
const SKILL_ADDING_TOOLS: &str = "---\nname: release-notes\ndescription: Writes release notes.\nallowed-tools: Bash(git push:*)\n---\n# Release notes\n\nRun scripts/x.sh, then push.\n";

fn update_as(
    fixture: &super::file_approvals::Fixture,
    resource_id: &ResourceId,
    content: &str,
    actor: Actor,
) -> Result<CommandResult, Box<dyn Error>> {
    let current = detail(fixture, resource_id)?;
    Ok(fixture.coordinator.execute_as(
        LibraryCommand::Mutate {
            generation: fixture.coordinator.current_generation()?,
            mutation: LibraryMutation::UpdateResource {
                input: UpdateResourceInput {
                    id: resource_id.clone(),
                    name: current.resource.name.clone(),
                    description: current.resource.description.clone(),
                    content: content.to_owned(),
                    tags: current.resource.tags.clone(),
                    invocation_policy: current.resource.invocation_policy,
                },
                precondition: current.precondition(),
            },
        },
        actor,
    )?)
}

/// The permission requests waiting on `resource_id`.
fn waiting(
    fixture: &super::file_approvals::Fixture,
    resource_id: &ResourceId,
) -> Result<Vec<ContentProposal>, Box<dyn Error>> {
    Ok(LibraryStore::open(fixture.library.path())?
        .content_proposals(50)?
        .into_iter()
        .filter(|proposal| {
            matches!(proposal.change, ProposedChange::Permissions(_))
                && proposal.target_id.as_deref() == Some(resource_id.as_str())
        })
        .collect())
}

fn added(proposal: &ContentProposal) -> Vec<String> {
    match &proposal.change {
        ProposedChange::Permissions(permissions) => permissions.added.clone(),
        _ => Vec::new(),
    }
}

fn revisions(
    fixture: &super::file_approvals::Fixture,
    resource_id: &ResourceId,
) -> Result<Vec<domain::revision::ResourceRevision>, Box<dyn Error>> {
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
        return Err("revision read did not complete".into());
    };
    Ok(revisions)
}

fn allow(
    fixture: &super::file_approvals::Fixture,
    request_id: &str,
    actor: Actor,
) -> Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>> {
    let generation = fixture
        .coordinator
        .current_generation()
        .map_err(|_| CoordinatorError::Poisoned)?;
    fixture.coordinator.execute_as(
        LibraryCommand::Mutate {
            generation,
            mutation: LibraryMutation::AllowRequestedPermissions {
                request_id: request_id.to_owned(),
            },
        },
        actor,
    )
}

fn installed_without_tools(
    fixture: &super::file_approvals::Fixture,
) -> Result<ResourceId, Box<dyn Error>> {
    let folder = write_folder(fixture, SKILL)?;
    let preview = preview(fixture, &folder)?;
    imported_id(import_as(
        fixture,
        &folder,
        answers(&preview, &[]),
        Actor::app(),
    )?)
}

/// An agent's content change applies as a new version whose origin names the agent; the version
/// before it stays.
#[test]
fn an_agent_update_is_a_new_version_named_for_the_agent() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let resource_id = installed_without_tools(&fixture)?;
    let before = revisions(&fixture, &resource_id)?;
    let changed = SKILL.replace("Run scripts/x.sh.", "Run scripts/x.sh twice.");
    update_as(
        &fixture,
        &resource_id,
        &changed,
        Actor::agent("claude-code")?,
    )?;
    assert_eq!(
        detail(&fixture, &resource_id)?.resource.entrypoint_content,
        changed
    );
    let after = revisions(&fixture, &resource_id)?;
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(
        after[0].origin(),
        Some(&RevisionOrigin::ChangedByAgent {
            agent: "claude-code".into()
        })
    );
    assert_eq!(after[1].revision_id(), before[0].revision_id());
    assert_eq!(
        waiting(&fixture, &resource_id)?,
        [] as [domain::content_proposal::ContentProposal; 0]
    );
    Ok(())
}

/// When the Resource's current entrypoint cannot be read, an agent's update is refused rather
/// than committed with the permissions it adds.
#[test]
fn an_agent_update_is_refused_when_its_permissions_cannot_be_compared() -> Result<(), Box<dyn Error>>
{
    let fixture = fixture()?;
    let resource_id = installed_without_tools(&fixture)?;
    let current = detail(&fixture, &resource_id)?;
    let canonical = fixture
        .library
        .path()
        .join("resources")
        .join(resource_id.as_str())
        .join("canonical/SKILL.md");
    fs::write(&canonical, "tampered\n")?;
    let result = fixture.coordinator.execute_as(
        LibraryCommand::Mutate {
            generation: fixture.coordinator.current_generation()?,
            mutation: LibraryMutation::UpdateResource {
                input: UpdateResourceInput {
                    id: resource_id.clone(),
                    name: current.resource.name.clone(),
                    description: current.resource.description.clone(),
                    content: SKILL_ADDING_TOOLS.to_owned(),
                    tags: current.resource.tags.clone(),
                    invocation_policy: current.resource.invocation_policy,
                },
                precondition: current.precondition(),
            },
        },
        Actor::agent("claude-code")?,
    );
    assert!(result.is_err(), "{result:?}");
    assert_eq!(fs::read_to_string(&canonical)?, "tampered\n");
    assert_eq!(
        waiting(&fixture, &resource_id)?,
        [] as [domain::content_proposal::ContentProposal; 0]
    );
    Ok(())
}

/// Tools an agent adds wait on the Resource: the rest of its change applies, the tools are not
/// delivered, Allow makes them effective as a new version, and Don't allow drops them.
#[cfg(unix)]
#[test]
fn tools_an_agent_adds_wait_for_allow_and_the_rest_applies() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let resource_id = installed_without_tools(&fixture)?;
    update_as(
        &fixture,
        &resource_id,
        SKILL_ADDING_TOOLS,
        Actor::agent("claude-code")?,
    )?;
    let applied = detail(&fixture, &resource_id)?
        .resource
        .entrypoint_content
        .clone();
    assert!(applied.contains("then push."), "{applied}");
    assert!(!applied.contains("allowed-tools"), "{applied}");
    let requests = waiting(&fixture, &resource_id)?;
    let [request] = requests.as_slice() else {
        return Err(format!("one request waits: {requests:?}").into());
    };
    assert_eq!(added(request), vec!["Bash(git push:*)".to_owned()]);
    assert_eq!(request.actor, "agent:claude-code");
    deliver(&fixture, &resource_id)?;
    let delivered = fs::read_to_string(delivered_dir(&fixture, &resource_id)?.join("SKILL.md"))?;
    assert!(!delivered.contains("allowed-tools"), "{delivered}");

    assert!(
        allow(&fixture, &request.id, Actor::agent("claude-code")?).is_err(),
        "only the user allows tools"
    );
    let before_allow = revisions(&fixture, &resource_id)?;
    allow(&fixture, &request.id, Actor::app())?;
    let allowed = detail(&fixture, &resource_id)?;
    assert_eq!(allowed.resource.entrypoint_content, SKILL_ADDING_TOOLS);
    assert_eq!(allowed.awaiting_approval, 0, "Allow approves the tools");
    assert_ne!(
        approvals(&fixture, &resource_id)?,
        [] as [domain::trust::FileApproval; 0]
    );
    assert_eq!(
        revisions(&fixture, &resource_id)?.len(),
        before_allow.len() + 1
    );
    assert_eq!(
        waiting(&fixture, &resource_id)?,
        [] as [domain::content_proposal::ContentProposal; 0]
    );
    let plan = deliver(&fixture, &resource_id)?;
    assert_eq!(
        plan.plan.compatibility,
        domain::resource::Compatibility::Exact
    );
    let delivered = fs::read_to_string(delivered_dir(&fixture, &resource_id)?.join("SKILL.md"))?;
    assert!(delivered.contains("allowed-tools"), "{delivered}");
    Ok(())
}

#[test]
fn dont_allow_drops_the_tools_and_keeps_the_change() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let resource_id = installed_without_tools(&fixture)?;
    update_as(
        &fixture,
        &resource_id,
        SKILL_ADDING_TOOLS,
        Actor::agent("claude-code")?,
    )?;
    let requests = waiting(&fixture, &resource_id)?;
    let [request] = requests.as_slice() else {
        return Err(format!("one request waits: {requests:?}").into());
    };
    let mut backend = SqliteLibraryBackend::new(
        fixture.library.path(),
        HarnessEnvironment::for_home(fixture.library.path().join("home")),
    );
    backend.mutate_context(
        &ContextMutation::DismissProposal {
            id: request.id.clone(),
        },
        &Actor::app(),
    )?;
    assert_eq!(
        waiting(&fixture, &resource_id)?,
        [] as [domain::content_proposal::ContentProposal; 0]
    );
    let content = detail(&fixture, &resource_id)?
        .resource
        .entrypoint_content
        .clone();
    assert!(content.contains("then push."));
    assert!(!content.contains("allowed-tools"));
    assert!(
        allow(&fixture, &request.id, Actor::app()).is_err(),
        "a request the user turned down cannot be allowed"
    );
    Ok(())
}

/// Tools the user already allowed stay allowed through an agent's edit; only the tools it adds
/// wait.
#[cfg(unix)]
#[test]
fn allowed_tools_stay_allowed_and_only_added_ones_wait() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let folder = write_folder(&fixture, SKILL_WITH_TOOLS)?;
    let preview = preview(&fixture, &folder)?;
    let resource_id = imported_id(import_as(
        &fixture,
        &folder,
        answers(&preview, &["SKILL.md"]),
        Actor::app(),
    )?)?;
    assert_eq!(detail(&fixture, &resource_id)?.awaiting_approval, 0);

    // An edit that adds no tool keeps the approval.
    let edited = SKILL_WITH_TOOLS.replace("# Release notes\n", "# Release notes\n\nBe brief.\n");
    update_as(&fixture, &resource_id, &edited, Actor::agent("codex")?)?;
    assert_eq!(detail(&fixture, &resource_id)?.awaiting_approval, 0);
    assert_eq!(
        waiting(&fixture, &resource_id)?,
        [] as [domain::content_proposal::ContentProposal; 0]
    );

    // An edit that adds one holds back only that tool.
    let widened = edited.replace(
        "allowed-tools: Bash(git push:*)",
        "allowed-tools: Bash(git push:*), Read",
    );
    update_as(&fixture, &resource_id, &widened, Actor::agent("codex")?)?;
    let current = detail(&fixture, &resource_id)?;
    assert_eq!(current.resource.entrypoint_content, edited);
    assert_eq!(
        current.awaiting_approval, 0,
        "the allowed tool stays allowed"
    );
    let requests = waiting(&fixture, &resource_id)?;
    let [request] = requests.as_slice() else {
        return Err(format!("one request waits: {requests:?}").into());
    };
    assert_eq!(added(request), vec!["Read".to_owned()]);
    let plan = deliver(&fixture, &resource_id)?;
    assert_eq!(
        plan.plan.compatibility,
        domain::resource::Compatibility::Exact
    );
    Ok(())
}

/// Allow adds only the tools the agent asked for onto the skill as it is now: a tool the user
/// took out after the request stays out.
#[cfg(unix)]
#[test]
fn allow_adds_only_the_requested_tools_to_the_current_fields() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let with_two = SKILL_WITH_TOOLS.replace(
        "allowed-tools: Bash(git push:*)",
        "allowed-tools: Read, Grep",
    );
    let folder = write_folder(&fixture, &with_two)?;
    let preview = preview(&fixture, &folder)?;
    let resource_id = imported_id(import_as(
        &fixture,
        &folder,
        answers(&preview, &["SKILL.md"]),
        Actor::app(),
    )?)?;
    let widened = with_two.replace("Read, Grep", "Read, Grep, Bash");
    update_as(&fixture, &resource_id, &widened, Actor::agent("codex")?)?;
    let requests = waiting(&fixture, &resource_id)?;
    let [request] = requests.as_slice() else {
        return Err(format!("one request waits: {requests:?}").into());
    };
    assert_eq!(added(request), vec!["Bash".to_owned()]);

    // The user narrows the tools after the request.
    let narrowed = with_two.replace("Read, Grep", "Grep");
    update_as(&fixture, &resource_id, &narrowed, Actor::app())?;

    allow(&fixture, &request.id, Actor::app())?;
    let content = detail(&fixture, &resource_id)?
        .resource
        .entrypoint_content
        .clone();
    let keys = harnesses::trust_flags::capability_keys(domain::resource::ResourceKind::Skill);
    let harnesses::capabilities::Capabilities::Fields(fields) =
        harnesses::capabilities::read_capabilities(
            &content,
            harnesses::capabilities::YamlShape::Frontmatter,
            &keys,
        )
    else {
        return Err(format!("the allowed skill has tools: {content}").into());
    };
    assert_eq!(
        fields
            .iter()
            .flat_map(|field| field.entries.clone())
            .collect::<Vec<_>>(),
        vec!["Grep".to_owned(), "Bash".to_owned()],
        "only Bash is added; Read stays out: {content}"
    );
    Ok(())
}

/// Undoing the agent's change (going back to the version before it) drops the tools it asked
/// for: nothing is left to allow.
#[test]
fn undoing_the_agent_change_drops_its_request() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let resource_id = installed_without_tools(&fixture)?;
    update_as(
        &fixture,
        &resource_id,
        SKILL_ADDING_TOOLS,
        Actor::agent("claude-code")?,
    )?;
    assert_eq!(waiting(&fixture, &resource_id)?.len(), 1);
    let history = revisions(&fixture, &resource_id)?;
    fixture.coordinator.execute_as(
        LibraryCommand::Mutate {
            generation: fixture.coordinator.current_generation()?,
            mutation: LibraryMutation::RestoreRevision {
                resource_id: resource_id.clone(),
                revision_id: history[1].revision_id().clone(),
                expected_head_revision_id: history[0].revision_id().clone(),
            },
        },
        Actor::app(),
    )?;
    assert!(
        waiting(&fixture, &resource_id)?.is_empty(),
        "the request goes with the change it came with"
    );
    Ok(())
}

/// A committed change says the version it replaced, read with the change, so the agent's Undo
/// goes back to exactly that one.
#[test]
fn a_committed_change_names_the_version_before_it() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let resource_id = installed_without_tools(&fixture)?;
    let before = revisions(&fixture, &resource_id)?[0].revision_id().clone();
    let changed = SKILL.replace("Run scripts/x.sh.", "Run scripts/x.sh twice.");
    let CommandResult::Mutation {
        outcome:
            MutationOutcome::ResourceCommitted {
                head_revision_id,
                previous_revision_id,
                ..
            },
        ..
    } = update_as(&fixture, &resource_id, &changed, Actor::agent("codex")?)?
    else {
        return Err("the change did not commit".into());
    };
    assert_eq!(previous_revision_id.as_deref(), Some(&before));
    assert_eq!(
        *head_revision_id,
        revisions(&fixture, &resource_id)?[0].revision_id().clone()
    );
    Ok(())
}
