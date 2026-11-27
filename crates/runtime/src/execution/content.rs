//! Prompt and Context commands and mutations, executed on the lane's shared content backend.

use super::{ExecutionOutcome, LaneRuntime};
use crate::errors::SupervisorError;
use crate::scheduling::ContentReadRequest;
use engine::{
    contexts::{
        ContextApplication as _, ContextCommandResult, ContextMutation, ContextMutationOutcome,
        execute_context_command,
    },
    operation::Actor,
    prompts::{
        PromptApplication as _, PromptCommandResult, PromptMutation, PromptMutationOutcome,
        execute_prompt_command,
    },
    responder::Responder,
};
use library_backend::SqliteLibraryBackend;
use std::sync::{MutexGuard, PoisonError};

pub enum ContentOutcome {
    /// Publishes through the Prompt query admission.
    PromptCommand(Result<PromptCommandResult, SupervisorError>),
    /// Publishes through the Context query admission.
    ContextCommand(Result<ContextCommandResult, SupervisorError>),
    PromptMutation {
        result_sender: Responder<PromptMutationOutcome, SupervisorError>,
        result: Result<PromptMutationOutcome, SupervisorError>,
    },
    ContextMutation {
        result_sender: Responder<ContextMutationOutcome, SupervisorError>,
        result: Result<ContextMutationOutcome, SupervisorError>,
    },
}

fn content_backend(runtime: &LaneRuntime) -> MutexGuard<'_, SqliteLibraryBackend> {
    runtime
        .content_backend
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn execute_content_read(
    runtime: &LaneRuntime,
    request: ContentReadRequest,
) -> ExecutionOutcome {
    let mut backend = content_backend(runtime);
    ExecutionOutcome::Content(match request {
        ContentReadRequest::Prompt { command, .. } => ContentOutcome::PromptCommand(
            execute_prompt_command(&mut *backend, command)
                .map_err(|error| SupervisorError::content(&error)),
        ),
        ContentReadRequest::Context { command, .. } => ContentOutcome::ContextCommand(
            execute_context_command(&mut *backend, command)
                .map_err(|error| SupervisorError::content(&error)),
        ),
    })
}

pub(crate) fn execute_prompt_mutation_request(
    runtime: &LaneRuntime,
    mutation: &PromptMutation,
    actor: &Actor,
    result_sender: Responder<PromptMutationOutcome, SupervisorError>,
) -> ExecutionOutcome {
    let result = content_backend(runtime)
        .mutate_prompt(mutation, actor)
        .map_err(|error| SupervisorError::content(&error));
    ExecutionOutcome::Content(ContentOutcome::PromptMutation {
        result_sender,
        result,
    })
}

pub(crate) fn execute_context_mutation_request(
    runtime: &LaneRuntime,
    mutation: &ContextMutation,
    actor: &Actor,
    result_sender: Responder<ContextMutationOutcome, SupervisorError>,
) -> ExecutionOutcome {
    let result = content_backend(runtime)
        .mutate_context(mutation, actor)
        .map_err(|error| SupervisorError::content(&error));
    ExecutionOutcome::Content(ContentOutcome::ContextMutation {
        result_sender,
        result,
    })
}
