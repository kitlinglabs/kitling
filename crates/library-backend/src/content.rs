//! Context collection, context document, and native prompt ports.
//!
//! Every Prompt and Context mutation is admitted through the durable operation ledger with its
//! own kind and actor, exactly like Library mutations, so it is auditable and never runs while
//! interrupted-operation recovery is pending. A precondition conflict writes nothing and closes
//! its ledger row as failed.

use super::{SqliteLibraryBackend, SqliteLibraryBackendError, operation_kinds};
use engine::{
    content::ContentPageRequest,
    contexts::{
        ContextApplication, ContextCollectionPage, ContextDocumentPage, ContextDocumentPageRequest,
        ContextMutation, ContextMutationOutcome,
    },
    operation::Actor,
    prompts::{PromptApplication, PromptMutation, PromptMutationOutcome},
};
use storage::library_store::{OperationLedgerState, OptimisticDelete, OptimisticUpdate};
use storage::{LibraryError, library_store::LibraryStore};

/// Ledger message recorded when a guarded mutation found newer durable state.
const PRECONDITION_CONFLICT: &str = "precondition conflict: the entity changed after it was read";

impl SqliteLibraryBackend {
    /// Runs one content mutation inside its own admitted ledger operation.
    fn audited_content_mutation<T>(
        &self,
        kind: &'static str,
        subject: Option<&str>,
        actor: &Actor,
        apply: impl FnOnce(&mut LibraryStore) -> Result<T, LibraryError>,
        is_conflict: impl FnOnce(&T) -> bool,
    ) -> Result<T, SqliteLibraryBackendError> {
        let ledger_id = uuid::Uuid::new_v4().to_string();
        let details = serde_json::json!({"mutation": kind, "subject": subject}).to_string();
        let _admission = self.admit_operation(&ledger_id, kind, 0, &details, actor)?;
        let outcome = match self.with_authoritative_index_store(apply) {
            Ok(outcome) => outcome,
            Err(error) => {
                self.fail_operation_ledger(&ledger_id, &error.to_string());
                return Err(error);
            }
        };
        if is_conflict(&outcome) {
            self.fail_operation_ledger(&ledger_id, PRECONDITION_CONFLICT);
            return Ok(outcome);
        }
        if let Err(error) = self.complete_non_delivery_ledger(&ledger_id) {
            let message = error.to_string();
            self.fail_operation_ledger(&ledger_id, &message);
            return Err(SqliteLibraryBackendError::RecoveryRequired {
                operation_id: ledger_id,
                message,
            });
        }
        self.with_index_store(|store| {
            store
                .update_operation(&ledger_id, OperationLedgerState::Complete, None)
                .map(|_| ())
        })?;
        Ok(outcome)
    }
}

const fn context_mutation_kind(mutation: &ContextMutation) -> &'static str {
    match mutation {
        ContextMutation::CreateCollection { .. } => operation_kinds::CREATE_CONTEXT_COLLECTION,
        ContextMutation::UpdateCollection { .. } => operation_kinds::UPDATE_CONTEXT_COLLECTION,
        ContextMutation::DeleteCollection { .. } => operation_kinds::DELETE_CONTEXT_COLLECTION,
        ContextMutation::CreateDocumentFromName { .. } | ContextMutation::CreateDocument { .. } => {
            operation_kinds::CREATE_CONTEXT_DOCUMENT
        }
        ContextMutation::UpdateDocument { .. } => operation_kinds::UPDATE_CONTEXT_DOCUMENT,
        ContextMutation::DeleteDocument { .. } => operation_kinds::DELETE_CONTEXT_DOCUMENT,
        ContextMutation::AddFile { .. } => operation_kinds::ADD_CONTEXT_FILE,
        ContextMutation::RemoveFile { .. } => operation_kinds::REMOVE_CONTEXT_FILE,
        ContextMutation::MarkFileCurrent { .. } => operation_kinds::REFRESH_CONTEXT_FILE,
        ContextMutation::Save { .. } => operation_kinds::SAVE_CONTEXT,
        ContextMutation::Propose { .. } => operation_kinds::PROPOSE_CONTEXT,
        ContextMutation::DismissProposal { .. } => operation_kinds::DISMISS_PROPOSAL,
        ContextMutation::ProposeTrust { .. } => operation_kinds::PROPOSE_TRUST,
        ContextMutation::ProposeSource { .. } => operation_kinds::PROPOSE_SOURCE,
    }
}

fn context_mutation_subject(mutation: &ContextMutation) -> Option<&str> {
    match mutation {
        ContextMutation::CreateCollection { .. }
        | ContextMutation::ProposeTrust { .. }
        | ContextMutation::ProposeSource { .. } => None,
        ContextMutation::UpdateCollection { id, .. }
        | ContextMutation::DeleteCollection { id, .. }
        | ContextMutation::UpdateDocument { id, .. }
        | ContextMutation::DeleteDocument { id, .. }
        | ContextMutation::RemoveFile { id }
        | ContextMutation::MarkFileCurrent { id }
        | ContextMutation::DismissProposal { id } => Some(id),
        ContextMutation::Save { save, .. } | ContextMutation::Propose { save, .. } => {
            save.context.as_deref()
        }
        ContextMutation::CreateDocumentFromName { collection_id, .. }
        | ContextMutation::CreateDocument { collection_id, .. }
        | ContextMutation::AddFile { collection_id, .. } => Some(collection_id),
    }
}

const fn prompt_mutation_kind(mutation: &PromptMutation) -> &'static str {
    match mutation {
        PromptMutation::Create { .. } => operation_kinds::CREATE_PROMPT,
        PromptMutation::Update { .. } => operation_kinds::UPDATE_PROMPT,
        PromptMutation::Delete { .. } => operation_kinds::DELETE_PROMPT,
        PromptMutation::Propose { .. } => operation_kinds::PROPOSE_PROMPT,
    }
}

fn prompt_mutation_subject(mutation: &PromptMutation) -> Option<&str> {
    match mutation {
        PromptMutation::Create { .. } => None,
        PromptMutation::Update { input, .. } => Some(input.id.as_str()),
        PromptMutation::Delete { id, .. } => Some(id.as_str()),
        PromptMutation::Propose { proposal, .. } => proposal.prompt.as_deref(),
    }
}

#[allow(clippy::too_many_lines)] // One flat arm per mutation reads best in one place.
fn apply_context_mutation(
    store: &mut LibraryStore,
    mutation: &ContextMutation,
    actor: &Actor,
) -> Result<ContextMutationOutcome, LibraryError> {
    match mutation {
        ContextMutation::CreateCollection {
            title,
            description,
            project_id,
        } => store
            .create_context_collection(title.clone(), description.clone(), project_id.clone())
            .map(ContextMutationOutcome::Collection),
        ContextMutation::UpdateCollection {
            id,
            title,
            description,
            project_id,
            expected_updated_at,
        } => store
            .update_context_collection_if(
                id,
                title.clone(),
                description.clone(),
                project_id.clone(),
                expected_updated_at,
            )
            .map(|outcome| match outcome {
                OptimisticUpdate::Updated(collection) => {
                    ContextMutationOutcome::Collection(collection)
                }
                OptimisticUpdate::Conflict(collection) => {
                    ContextMutationOutcome::CollectionConflict(collection)
                }
            }),
        ContextMutation::DeleteCollection {
            id,
            expected_updated_at,
        } => store
            .delete_context_collection_if(id, expected_updated_at)
            .map(|outcome| match outcome {
                OptimisticDelete::Deleted => ContextMutationOutcome::Deleted,
                OptimisticDelete::Conflict(collection) => {
                    ContextMutationOutcome::CollectionConflict(collection)
                }
            }),
        ContextMutation::CreateDocumentFromName {
            collection_id,
            name,
        } => store
            .create_context_document_from_name(collection_id, name.clone())
            .map(ContextMutationOutcome::Document),
        ContextMutation::CreateDocument {
            collection_id,
            relative_path,
            name,
            description,
            content_format,
            body,
        } => store
            .create_context_document(
                collection_id,
                relative_path.clone(),
                name.clone(),
                description.clone(),
                *content_format,
                body.clone(),
            )
            .map(ContextMutationOutcome::Document),
        ContextMutation::UpdateDocument {
            id,
            relative_path,
            name,
            description,
            content_format,
            body,
            expected,
        } => store
            .update_context_document_if(
                id,
                relative_path.clone(),
                name.clone(),
                description.clone(),
                *content_format,
                body.clone(),
                &expected.digest,
                &expected.updated_at,
            )
            .map(|outcome| match outcome {
                OptimisticUpdate::Updated(document) => ContextMutationOutcome::Document(document),
                OptimisticUpdate::Conflict(document) => {
                    ContextMutationOutcome::DocumentConflict(document)
                }
            }),
        ContextMutation::DeleteDocument { id, expected } => store
            .delete_context_document_if(id, &expected.digest, &expected.updated_at)
            .map(|outcome| match outcome {
                OptimisticDelete::Deleted => ContextMutationOutcome::Deleted,
                OptimisticDelete::Conflict(document) => {
                    ContextMutationOutcome::DocumentConflict(document)
                }
            }),
        ContextMutation::AddFile {
            collection_id,
            path,
        } => store
            .add_context_file(collection_id, path.clone())
            .map(ContextMutationOutcome::Collection),
        ContextMutation::RemoveFile { id } => store
            .remove_context_file(id)
            .map(ContextMutationOutcome::Collection),
        ContextMutation::MarkFileCurrent { id } => store
            .mark_context_file_current(id)
            .map(ContextMutationOutcome::Collection),
        ContextMutation::Save {
            save,
            expected_updated_at,
        } => store
            .apply_context_save(save, expected_updated_at.as_deref())
            .map(|outcome| match outcome {
                OptimisticUpdate::Updated(collection) => {
                    ContextMutationOutcome::Collection(collection)
                }
                OptimisticUpdate::Conflict(collection) => {
                    ContextMutationOutcome::CollectionConflict(collection)
                }
            }),
        // A proposal applies the save, as `context_save` does: agents change Contexts directly.
        ContextMutation::Propose { save, if_match, .. } => store
            .apply_context_save(save, if_match.as_deref())
            .map(|outcome| match outcome {
                OptimisticUpdate::Updated(collection) => {
                    ContextMutationOutcome::Collection(collection)
                }
                OptimisticUpdate::Conflict(collection) => {
                    ContextMutationOutcome::CollectionConflict(collection)
                }
            }),
        ContextMutation::DismissProposal { id } => {
            // Declining a command-line trust request is the user's decision, made in the app.
            if actor != &Actor::app()
                && matches!(
                    store
                        .read_content_proposal(id)
                        .map(|proposal| proposal.change),
                    Ok(domain::content_proposal::ProposedChange::Trust(_))
                )
            {
                return Err(LibraryError::Invalid(
                    "only the user can decline a command-line request, in Kitling".into(),
                ));
            }
            store
                .delete_content_proposal(id)
                .map(|()| ContextMutationOutcome::Deleted)
        }
        ContextMutation::ProposeTrust { title, request } => store
            .propose_trust(title, request, actor.as_str())
            .map(|proposal| ContextMutationOutcome::Proposed(Box::new(proposal))),
        ContextMutation::ProposeSource { source } => store
            .propose_source(source, actor.as_str())
            .map(|proposal| ContextMutationOutcome::Proposed(Box::new(proposal))),
    }
}

fn apply_prompt_mutation(
    store: &mut LibraryStore,
    mutation: &PromptMutation,
) -> Result<PromptMutationOutcome, LibraryError> {
    let prompt = |prompt| PromptMutationOutcome::Prompt(Box::new(prompt));
    match mutation {
        PromptMutation::Create { input } => store.create_prompt(input.clone()).map(prompt),
        PromptMutation::Update { input, expected } => store
            .update_prompt_if(input.clone(), &expected.digest, &expected.updated_at)
            .map(|outcome| match outcome {
                OptimisticUpdate::Updated(updated) => prompt(updated),
                OptimisticUpdate::Conflict(current) => {
                    PromptMutationOutcome::Conflict(Box::new(current))
                }
            }),
        PromptMutation::Delete { id, expected } => store
            .delete_prompt_if(id, &expected.digest, &expected.updated_at)
            .map(|outcome| match outcome {
                OptimisticDelete::Deleted => PromptMutationOutcome::Deleted,
                OptimisticDelete::Conflict(current) => {
                    PromptMutationOutcome::Conflict(Box::new(current))
                }
            }),
        PromptMutation::Propose {
            proposal, if_match, ..
        } => apply_proposed_prompt(store, proposal, if_match.as_deref()),
    }
}

/// Applies a proposed Prompt as `prompt_create` or `prompt_update` would: agents change Prompts
/// directly. A change is checked against `if_match` (`<digest>@<updated_at>`, as `prompt_get`
/// gives it), by default the Prompt as it is now.
fn apply_proposed_prompt(
    store: &mut LibraryStore,
    proposal: &domain::content_proposal::ProposedPrompt,
    if_match: Option<&str>,
) -> Result<PromptMutationOutcome, LibraryError> {
    let Some(key) = proposal.prompt.as_deref() else {
        return store
            .create_prompt(domain::inputs::CreatePromptInput {
                name: proposal.name.clone(),
                description: proposal.description.clone(),
                content: proposal.content.clone(),
                content_format: proposal.content_format,
            })
            .map(|prompt| PromptMutationOutcome::Prompt(Box::new(prompt)));
    };
    let key = domain::identifiers::PromptId::try_new(key)
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let current = store.read_prompt_by_id_or_slug(&key)?;
    let (digest, updated_at) = match if_match {
        Some(etag) => etag
            .split_once('@')
            .map(|(digest, updated_at)| (digest.to_owned(), updated_at.to_owned()))
            .ok_or_else(|| {
                LibraryError::Invalid("if_match must be the etag prompt_get returned".into())
            })?,
        None => (current.digest.to_string(), current.updated_at.clone()),
    };
    store
        .update_prompt_if(
            domain::inputs::UpdatePromptInput {
                id: current.id,
                name: proposal.name.clone(),
                description: proposal.description.clone(),
                content: proposal.content.clone(),
                content_format: proposal.content_format,
            },
            &digest,
            &updated_at,
        )
        .map(|outcome| match outcome {
            OptimisticUpdate::Updated(updated) => PromptMutationOutcome::Prompt(Box::new(updated)),
            OptimisticUpdate::Conflict(current) => {
                PromptMutationOutcome::Conflict(Box::new(current))
            }
        })
}

impl ContextApplication for SqliteLibraryBackend {
    type Error = SqliteLibraryBackendError;

    fn read_context_collections(
        &mut self,
        request: &ContentPageRequest,
    ) -> Result<ContextCollectionPage, Self::Error> {
        self.with_index_store(|store| store.context_collection_page(request))
    }

    fn read_context_documents(
        &mut self,
        request: &ContextDocumentPageRequest,
    ) -> Result<ContextDocumentPage, Self::Error> {
        self.with_index_store(|store| store.context_document_page(request))
    }

    fn read_context_collection(
        &mut self,
        id: &str,
    ) -> Result<domain::prompt_context::ContextCollection, Self::Error> {
        self.with_index_store(|store| store.read_context_collection(id))
    }

    fn read_context_document(
        &mut self,
        id: &str,
    ) -> Result<domain::prompt_context::ContextDocument, Self::Error> {
        self.with_index_store(|store| store.read_context_document(id))
    }

    fn render_context(
        &mut self,
        id: &str,
    ) -> Result<engine::contexts::RenderedContext, Self::Error> {
        self.with_index_store(|store| store.render_context_collection(id))
    }

    fn read_content_proposals(
        &mut self,
        limit: usize,
    ) -> Result<Vec<domain::content_proposal::ContentProposal>, Self::Error> {
        self.with_index_store(|store| store.content_proposals(limit))
    }

    fn read_content_proposal(
        &mut self,
        id: &str,
    ) -> Result<domain::content_proposal::ContentProposal, Self::Error> {
        self.with_index_store(|store| store.read_content_proposal(id))
    }

    fn mutate_context(
        &mut self,
        mutation: &ContextMutation,
        actor: &Actor,
    ) -> Result<ContextMutationOutcome, Self::Error> {
        self.audited_content_mutation(
            context_mutation_kind(mutation),
            context_mutation_subject(mutation),
            actor,
            |store| apply_context_mutation(store, mutation, actor),
            |outcome| {
                matches!(
                    outcome,
                    ContextMutationOutcome::CollectionConflict(_)
                        | ContextMutationOutcome::DocumentConflict(_)
                )
            },
        )
    }
}

impl PromptApplication for SqliteLibraryBackend {
    type Error = SqliteLibraryBackendError;

    fn read_prompt_page(
        &mut self,
        request: &ContentPageRequest,
    ) -> Result<engine::prompts::PromptPage, Self::Error> {
        self.with_index_store(|store| store.prompt_page(request))
    }

    fn read_prompt(
        &mut self,
        id: &domain::identifiers::PromptId,
    ) -> Result<domain::prompt_context::Prompt, Self::Error> {
        self.with_index_store(|store| store.read_prompt_by_id_or_slug(id))
    }

    fn mutate_prompt(
        &mut self,
        mutation: &PromptMutation,
        actor: &Actor,
    ) -> Result<PromptMutationOutcome, Self::Error> {
        self.audited_content_mutation(
            prompt_mutation_kind(mutation),
            prompt_mutation_subject(mutation),
            actor,
            |store| apply_prompt_mutation(store, mutation),
            |outcome| matches!(outcome, PromptMutationOutcome::Conflict(_)),
        )
    }
}
