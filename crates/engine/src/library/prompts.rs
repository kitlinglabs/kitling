//! Native Prompt commands and storage ports.
//!
//! Prompts are Kitling composition objects. They are not `Resource`s, are not discovered from
//! harnesses, and are not part of the Library installation lifecycle.

#![allow(clippy::missing_errors_doc)]

use std::error::Error;

use crate::content::{ContentPageRequest, ContentPrecondition};
use crate::operation::Actor;
use domain::{
    content_proposal::{ContentProposal, ProposedPrompt},
    identifiers::PromptId,
    inputs::{CreatePromptInput, UpdatePromptInput},
    prompt_context::{Prompt, PromptSummary},
};

/// A bounded native Prompt list response.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromptPage {
    pub offset: usize,
    pub limit: usize,
    pub query: String,
    pub total_count: usize,
    pub entries: Vec<PromptSummary>,
}

/// Commands understood by the native Prompt application port.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptCommand {
    ReadPage(ContentPageRequest),
    /// Reads one Prompt by its id or, failing that, its slug.
    Read {
        id: PromptId,
    },
}

/// Mutations understood by the native Prompt application port.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptMutation {
    /// Creates a Prompt.
    Create { input: CreatePromptInput },
    /// Updates a Prompt that still has `expected`.
    Update {
        input: UpdatePromptInput,
        expected: ContentPrecondition,
    },
    /// Deletes a Prompt only while it still matches the caller's observed digest and timestamp.
    Delete {
        id: PromptId,
        expected: ContentPrecondition,
    },
    /// Applies a proposed new or changed Prompt, as `Create` or `Update` would: agents change
    /// Prompts directly. `if_match` is the etag the agent read; by default the Prompt's current
    /// one. `proposal_id` is ignored; it is kept so earlier callers still parse.
    Propose {
        proposal: ProposedPrompt,
        if_match: Option<String>,
        proposal_id: Option<String>,
    },
}

/// Result of one native Prompt command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptCommandResult {
    Page(PromptPage),
    Prompt(Prompt),
}

/// Result of one native Prompt mutation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptMutationOutcome {
    Prompt(Box<Prompt>),
    Conflict(Box<Prompt>),
    Proposed(Box<ContentProposal>),
    Deleted,
}

/// Storage/application port for native Prompts.
pub trait PromptApplication: Send {
    type Error: Error + Send + Sync + 'static;

    fn read_prompt_page(&mut self, request: &ContentPageRequest)
    -> Result<PromptPage, Self::Error>;

    /// Reads one Prompt by its id or, failing that, its slug.
    fn read_prompt(&mut self, id: &PromptId) -> Result<Prompt, Self::Error>;

    /// Applies one mutation, recording it in the durable operation ledger as `actor`.
    fn mutate_prompt(
        &mut self,
        mutation: &PromptMutation,
        actor: &Actor,
    ) -> Result<PromptMutationOutcome, Self::Error>;
}

/// Executes a native Prompt read command.
pub fn execute_prompt_command<B: PromptApplication>(
    backend: &mut B,
    command: PromptCommand,
) -> Result<PromptCommandResult, B::Error> {
    match command {
        PromptCommand::ReadPage(request) => backend
            .read_prompt_page(&request)
            .map(PromptCommandResult::Page),
        PromptCommand::Read { id } => backend.read_prompt(&id).map(PromptCommandResult::Prompt),
    }
}
