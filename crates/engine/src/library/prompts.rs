//! Native Prompt commands and storage ports.
//!
//! Prompts are Kitling composition objects. They are not `Resource`s, are not discovered from
//! harnesses, and are not part of the Library installation lifecycle.

use std::error::Error;

use crate::content::{ContentPageRequest, ContentPrecondition};
use crate::operation::Actor;
use domain::{
    content_proposal::{ContentProposal, ProposedPrompt},
    identifiers::PromptId,
    inputs::{CreatePromptInput, UpdatePromptInput},
    prompt_context::{Prompt, PromptSummary},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromptPage {
    pub offset: usize,
    pub limit: usize,
    pub query: String,
    pub total_count: usize,
    pub entries: Vec<PromptSummary>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptCommand {
    ReadPage(ContentPageRequest),
    Read { id: PromptId },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptMutation {
    Create {
        input: CreatePromptInput,
    },
    Update {
        input: UpdatePromptInput,
        expected: ContentPrecondition,
    },
    Delete {
        id: PromptId,
        expected: ContentPrecondition,
    },
    Propose {
        proposal: ProposedPrompt,
        if_match: Option<String>,
        proposal_id: Option<String>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptCommandResult {
    Page(PromptPage),
    Prompt(Prompt),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptMutationOutcome {
    Prompt(Box<Prompt>),
    Conflict(Box<Prompt>),
    Proposed(Box<ContentProposal>),
    Deleted,
}

pub trait PromptApplication: Send {
    type Error: Error + Send + Sync + 'static;

    fn read_prompt_page(&mut self, request: &ContentPageRequest)
    -> Result<PromptPage, Self::Error>;

    fn read_prompt(&mut self, id: &PromptId) -> Result<Prompt, Self::Error>;

    /// Applies one mutation, recording it in the durable operation ledger as `actor`.
    fn mutate_prompt(
        &mut self,
        mutation: &PromptMutation,
        actor: &Actor,
    ) -> Result<PromptMutationOutcome, Self::Error>;
}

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
