//! Agent-facing surface: selector resolution, idempotent creates, actors, proposals, and audited
//! Prompt and Context mutations.

use super::*;
use domain::{
    draft::ResourceDraft,
    identifiers::{DraftGeneration, DraftId},
    inputs::CreatePromptInput,
    prompt_context::ContentFormat,
};
use engine::{
    content::ContentPrecondition,
    contexts::{ContextApplication as _, ContextMutation, ContextMutationOutcome},
    errors::{ClassifyFailure as _, FailureClass},
    mutations::IdempotencyKey,
    operation::Actor,
    prompts::{PromptApplication as _, PromptMutation, PromptMutationOutcome},
    queries::ResourceSelector,
    read_models::ResourceResolution,
};

type Coordinator = LibraryCoordinator<SqliteLibraryBackend>;
type CommandOutcome = Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>>;

const STALE_TIMESTAMP: &str = "2000-01-01T00:00:00.000Z";

fn empty_library() -> Result<(tempfile::TempDir, Coordinator), Box<dyn Error>> {
    let root = tempdir()?;
    fs::write(
        root.path().join("state.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION,
            "resources": [],
            "projects": [],
            "targets": [],
            "installations": [],
            "history": [],
            "harnesses": []
        }))?,
    )?;
    let coordinator = LibraryCoordinator::new(
        LibraryId::from_u128(1),
        backend(root.path()),
        CoordinatorConfig::default(),
    );
    Ok((root, coordinator))
}

fn backend(root: &Path) -> SqliteLibraryBackend {
    SqliteLibraryBackend::new(
        root.to_path_buf(),
        HarnessEnvironment::for_home(root.join("home")),
    )
}

fn create(
    coordinator: &Coordinator,
    input: CreateResourceInput,
    idempotency_key: Option<&str>,
    actor: Actor,
) -> Result<CommandOutcome, Box<dyn Error>> {
    let idempotency_key = idempotency_key.map(IdempotencyKey::new).transpose()?;
    Ok(coordinator.execute_as(
        LibraryCommand::Mutate {
            generation: coordinator.current_generation()?,
            mutation: LibraryMutation::CreateResource {
                input,
                project_id: None,
                idempotency_key,
            },
        },
        actor,
    ))
}

fn created_id(result: CommandOutcome) -> Result<ResourceId, Box<dyn Error>> {
    match result? {
        CommandResult::Mutation {
            outcome: MutationOutcome::Resource { resource_id },
            ..
        } => Ok(resource_id),
        other => Err(format!("create did not complete: {other:?}").into()),
    }
}

fn resolve(
    coordinator: &Coordinator,
    kind: ResourceKind,
    value: &str,
) -> Result<ResourceResolution, Box<dyn Error>> {
    match coordinator.execute(LibraryCommand::ResolveResource {
        generation: coordinator.current_generation()?,
        selector: ResourceSelector {
            kind,
            value: value.into(),
        },
    })? {
        CommandResult::ResourceResolution { resolution, .. } => Ok(resolution),
        other => Err(format!("resolution did not complete: {other:?}").into()),
    }
}

#[test]
fn selectors_resolve_by_id_slug_or_name_to_the_current_head() -> Result<(), Box<dyn Error>> {
    let (root, coordinator) = empty_library()?;
    let resource_id = created_id(create(
        &coordinator,
        skill_input("Code Review", "# Review"),
        None,
        Actor::app(),
    )?)?;
    let head = LibraryStore::open(root.path())?
        .resource_head(&resource_id)?
        .ok_or("created resource has no head")?
        .revision_id;

    for selector in [
        resource_id.as_str(),
        "code-review",
        "Code Review",
        "CODE REVIEW",
    ] {
        let ResourceResolution::Resolved(resolved) =
            resolve(&coordinator, ResourceKind::Skill, selector)?
        else {
            return Err(format!("{selector:?} did not resolve").into());
        };
        assert_eq!(resolved.resource_id, resource_id);
        assert_eq!(resolved.head_revision_id, head);
        assert_eq!(resolved.slug, "code-review");
        assert_eq!(resolved.name, "Code Review");
    }
    assert_eq!(
        resolve(&coordinator, ResourceKind::Agent, "code-review")?,
        ResourceResolution::NotFound
    );
    assert_eq!(
        resolve(&coordinator, ResourceKind::Skill, "missing")?,
        ResourceResolution::NotFound
    );
    Ok(())
}

#[test]
fn a_selector_matching_several_resources_is_ambiguous() -> Result<(), Box<dyn Error>> {
    let (root, coordinator) = empty_library()?;
    for name in ["Lint", "Other"] {
        created_id(create(
            &coordinator,
            skill_input(name, "# Lint"),
            None,
            Actor::app(),
        )?)?;
    }
    // Authoring keeps names unique, so collide two index rows directly to exercise the tier.
    rusqlite::Connection::open(root.path().join("workspace.db"))?.execute(
        "UPDATE resources SET name = 'LINT' WHERE name = 'Other'",
        [],
    )?;
    let ResourceResolution::Ambiguous(candidates) =
        resolve(&coordinator, ResourceKind::Skill, "LINT")?
    else {
        return Err("two case-insensitive name matches must be ambiguous".into());
    };
    assert_eq!(candidates.len(), 2);
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.kind == ResourceKind::Skill)
    );
    Ok(())
}

#[test]
fn a_retried_create_with_the_same_key_returns_the_original_resource() -> Result<(), Box<dyn Error>>
{
    let (_root, coordinator) = empty_library()?;
    let input = skill_input("Idempotent", "# Once");
    let first = created_id(create(
        &coordinator,
        input.clone(),
        Some("req-1"),
        Actor::app(),
    )?)?;
    let retried = created_id(create(&coordinator, input, Some("req-1"), Actor::app())?)?;
    assert_eq!(retried, first);
    assert_eq!(coordinator.read_model()?.resource_count, 1);

    let reused = create(
        &coordinator,
        skill_input("Different", "# Other"),
        Some("req-1"),
        Actor::app(),
    )?;
    let Err(error) = reused else {
        return Err("a reused key with another payload must not create".into());
    };
    assert_eq!(
        FailureClass::from_coordinator(&error),
        FailureClass::Conflict
    );

    let unkeyed = created_id(create(
        &coordinator,
        skill_input("Unkeyed", "# Twice"),
        None,
        Actor::app(),
    )?)?;
    assert_ne!(unkeyed, first);
    assert_eq!(coordinator.read_model()?.resource_count, 2);
    Ok(())
}

#[test]
fn mutation_actors_are_recorded_in_the_operation_ledger() -> Result<(), Box<dyn Error>> {
    let (root, coordinator) = empty_library()?;
    created_id(create(
        &coordinator,
        skill_input("By the app", "# App"),
        None,
        Actor::app(),
    )?)?;
    created_id(create(
        &coordinator,
        skill_input("By the cli", "# Cli"),
        None,
        Actor::cli("kitling")?,
    )?)?;
    let actors = LibraryStore::open(root.path())?
        .operations(None)?
        .into_iter()
        .filter(|operation| operation.kind == "create-resource")
        .map(|operation| operation.actor)
        .collect::<Vec<_>>();
    assert_eq!(actors.len(), 2);
    assert!(actors.iter().any(|actor| actor == "app"));
    assert!(actors.iter().any(|actor| actor == "cli:kitling"));
    Ok(())
}

#[test]
fn a_proposal_is_persisted_as_a_draft_and_listed_for_review() -> Result<(), Box<dyn Error>> {
    let (_root, coordinator) = empty_library()?;
    let resource_id = created_id(create(
        &coordinator,
        skill_input("Proposed", "# Before"),
        None,
        Actor::app(),
    )?)?;
    let ResourceResolution::Resolved(resolved) =
        resolve(&coordinator, ResourceKind::Skill, "proposed")?
    else {
        return Err("proposal target did not resolve".into());
    };
    let draft = ResourceDraft::try_new(
        DraftId::try_new("draft-agent-proposal")?,
        resource_id.clone(),
        Some(resolved.head_revision_id.clone()),
        resolved.bundle_digest.clone(),
        ResourceKind::Skill,
        "Proposed".into(),
        String::new(),
        Vec::new(),
        "# After\n".into(),
        DraftGeneration::try_new(1)?,
        "2026-09-26T00:00:00.000Z".into(),
    )?;
    let persisted = coordinator.execute_as(
        LibraryCommand::PersistResourceDraft {
            generation: coordinator.current_generation()?,
            draft: Box::new(draft.clone()),
        },
        Actor::agent("codex")?,
    )?;
    assert!(matches!(
        persisted,
        CommandResult::ResourceDraftPersisted {
            outcome: domain::draft::ResourceDraftWriteOutcome::Persisted { .. },
            ..
        }
    ));

    for filter in [None, Some(resource_id.clone())] {
        let CommandResult::ResourceDrafts { drafts, .. } =
            coordinator.execute(LibraryCommand::ReadResourceDrafts {
                generation: coordinator.current_generation()?,
                resource_id: filter,
                limit: 10,
            })?
        else {
            return Err("draft listing did not complete".into());
        };
        assert_eq!(drafts, vec![draft.clone()]);
    }
    let CommandResult::ResourceDraft { draft: read, .. } =
        coordinator.execute(LibraryCommand::ReadResourceDraft {
            generation: coordinator.current_generation()?,
            resource_id,
        })?
    else {
        return Err("draft read did not complete".into());
    };
    assert_eq!(read, Some(draft));
    Ok(())
}

#[test]
fn prompt_mutations_are_audited_and_deletes_require_a_matching_precondition()
-> Result<(), Box<dyn Error>> {
    let (root, _coordinator) = empty_library()?;
    let mut backend = backend(root.path());
    let agent = Actor::agent("codex")?;
    let PromptMutationOutcome::Prompt(prompt) = backend.mutate_prompt(
        &PromptMutation::Create {
            input: CreatePromptInput {
                name: "Release notes".into(),
                description: String::new(),
                content: "Summarize the release.".into(),
                content_format: ContentFormat::Markdown,
            },
        },
        &agent,
    )?
    else {
        return Err("prompt create did not return the prompt".into());
    };

    let stale = PromptMutation::Delete {
        id: prompt.id.clone(),
        expected: ContentPrecondition {
            digest: prompt.digest.to_string(),
            updated_at: STALE_TIMESTAMP.into(),
        },
    };
    let PromptMutationOutcome::Conflict(current) = backend.mutate_prompt(&stale, &agent)? else {
        return Err("a stale delete must report the current prompt".into());
    };
    assert_eq!(*current, *prompt);

    let deleted = backend.mutate_prompt(
        &PromptMutation::Delete {
            id: prompt.id.clone(),
            expected: ContentPrecondition::from_prompt(&prompt),
        },
        &agent,
    )?;
    assert_eq!(deleted, PromptMutationOutcome::Deleted);

    let missing = backend.mutate_prompt(
        &PromptMutation::Delete {
            id: prompt.id.clone(),
            expected: ContentPrecondition::from_prompt(&prompt),
        },
        &agent,
    );
    let Err(error) = missing else {
        return Err("deleting a missing prompt must fail".into());
    };
    assert_eq!(error.failure_class(), FailureClass::NotFound);

    let operations = LibraryStore::open(root.path())?.operations(None)?;
    let states = |kind: &str| {
        operations
            .iter()
            .filter(|operation| operation.kind == kind)
            .map(|operation| (operation.state, operation.actor.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        states("create-prompt"),
        vec![(OperationLedgerState::Complete, "agent:codex".to_owned())]
    );
    let delete_states = states("delete-prompt");
    assert_eq!(delete_states.len(), 3);
    assert_eq!(
        delete_states
            .iter()
            .filter(|(state, _)| *state == OperationLedgerState::Complete)
            .count(),
        1
    );
    assert_eq!(
        delete_states
            .iter()
            .filter(|(state, _)| *state == OperationLedgerState::Failed)
            .count(),
        2
    );
    Ok(())
}

#[test]
fn context_deletes_require_a_matching_precondition_and_are_audited() -> Result<(), Box<dyn Error>> {
    let (root, _coordinator) = empty_library()?;
    let mut backend = backend(root.path());
    let cli = Actor::cli("kitling")?;
    let ContextMutationOutcome::Collection(collection) = backend.mutate_context(
        &ContextMutation::CreateCollection {
            title: "Handbook".into(),
            description: String::new(),
            project_id: None,
        },
        &cli,
    )?
    else {
        return Err("collection create did not return the collection".into());
    };
    let ContextMutationOutcome::Document(document) = backend.mutate_context(
        &ContextMutation::CreateDocumentFromName {
            collection_id: collection.id.to_string(),
            name: "Onboarding".into(),
        },
        &cli,
    )?
    else {
        return Err("document create did not return the document".into());
    };

    let stale_document = backend.mutate_context(
        &ContextMutation::DeleteDocument {
            id: document.id.to_string(),
            expected: ContentPrecondition {
                digest: document.digest.to_string(),
                updated_at: STALE_TIMESTAMP.into(),
            },
        },
        &cli,
    )?;
    assert_eq!(
        stale_document,
        ContextMutationOutcome::DocumentConflict(document.clone())
    );
    assert_eq!(
        backend.mutate_context(
            &ContextMutation::DeleteDocument {
                id: document.id.to_string(),
                expected: ContentPrecondition::from_document(&document),
            },
            &cli,
        )?,
        ContextMutationOutcome::Deleted
    );

    let ContextMutationOutcome::CollectionConflict(current) = backend.mutate_context(
        &ContextMutation::DeleteCollection {
            id: collection.id.to_string(),
            expected_updated_at: STALE_TIMESTAMP.into(),
        },
        &cli,
    )?
    else {
        return Err("a stale collection delete must report the current collection".into());
    };
    assert_eq!(
        backend.mutate_context(
            &ContextMutation::DeleteCollection {
                id: collection.id.to_string(),
                expected_updated_at: current.updated_at,
            },
            &cli,
        )?,
        ContextMutationOutcome::Deleted
    );

    let operations = LibraryStore::open(root.path())?.operations(None)?;
    for kind in [
        "create-context-collection",
        "create-context-document",
        "delete-context-document",
        "delete-context-collection",
    ] {
        assert!(
            operations.iter().any(|operation| operation.kind == kind
                && operation.state == OperationLedgerState::Complete
                && operation.actor == "cli:kitling"),
            "{kind} was not audited"
        );
    }
    assert_eq!(
        operations
            .iter()
            .filter(|operation| operation.state == OperationLedgerState::Failed)
            .count(),
        2
    );
    Ok(())
}
