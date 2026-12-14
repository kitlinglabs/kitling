//! The Instructions route entity: which global instruction file the page shows in its inline
//! editor. The Resource editor moves it through [`InstructionState`] as it opens, creates, and
//! closes files there; the page reads it to decide what to draw and what to reopen.

use crate::routes::library::library_projection::{
    GlobalInstructionSummary, global_instruction_summaries_from_read_model,
};
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use engine::read_models::LibraryStatusReadModel;
use gpui::Context;

/// Each harness's first global instruction file, from the Library's status, in the Library's
/// order: the file Settings › Harnesses names for the harness, and its link opens.
pub(crate) fn first_instruction_files(
    read_model: Option<&LibraryStatusReadModel>,
) -> Vec<(HarnessId, GlobalInstructionSummary)> {
    let mut files: Vec<(HarnessId, GlobalInstructionSummary)> = Vec::new();
    for entry in global_instruction_summaries_from_read_model(read_model, None) {
        for harness in &entry.harnesses {
            if !files.iter().any(|(listed, _)| listed == harness) {
                files.push((*harness, entry.clone()));
            }
        }
    }
    files
}

/// A global instruction file, and the harness it is opened for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct InstructionFile {
    pub(crate) resource_id: ResourceId,
    pub(crate) harness: HarnessId,
}

/// What the Instructions page's editor holds. Each change replaces the whole state, so a file
/// still opening when New starts is forgotten, and its details landing later open nothing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum InstructionState {
    /// Nothing open: the page opens the file last shown, else the first.
    #[default]
    Closed,
    /// Chosen, and waiting for its details (or for a change still writing to it) before the
    /// editor opens it.
    Opening(InstructionFile),
    /// Open in the editor.
    Open(InstructionFile),
    /// Its details failed to load: the page says so, with Retry.
    Failed(InstructionFile),
    /// A new file for this harness, open in the editor.
    New(HarnessId),
}

impl InstructionState {
    /// The file opening, open, or failed, if the state names one.
    pub(crate) const fn file(&self) -> Option<&InstructionFile> {
        match self {
            Self::Opening(file) | Self::Open(file) | Self::Failed(file) => Some(file),
            Self::Closed | Self::New(_) => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct InstructionsRoute {
    state: InstructionState,
}

impl InstructionsRoute {
    pub(crate) const fn state(&self) -> &InstructionState {
        &self.state
    }

    /// Whether the editor's file belongs to the page: one opening, open, failed, or new.
    pub(crate) const fn is_active(&self) -> bool {
        !matches!(self.state, InstructionState::Closed)
    }

    fn set(&mut self, state: InstructionState, cx: &mut Context<Self>) {
        if self.state != state {
            self.state = state;
            cx.notify();
        }
    }

    /// `file` is chosen; the editor opens it once its details land.
    pub(crate) fn open(&mut self, file: InstructionFile, cx: &mut Context<Self>) {
        self.set(InstructionState::Opening(file), cx);
    }

    /// Retry after a failed load: the failed file is opening again. Returns it, or `None` when
    /// no file failed.
    pub(crate) fn retry(&mut self, cx: &mut Context<Self>) -> Option<InstructionFile> {
        let InstructionState::Failed(file) = &self.state else {
            return None;
        };
        let file = file.clone();
        self.set(InstructionState::Opening(file.clone()), cx);
        Some(file)
    }

    /// The editor opened `file`. Only the file still opening becomes open: anything that
    /// replaced it since (New, another file, a close) stands.
    pub(crate) fn opened(&mut self, file: &InstructionFile, cx: &mut Context<Self>) {
        if matches!(&self.state, InstructionState::Opening(opening) if opening == file) {
            self.set(InstructionState::Open(file.clone()), cx);
        }
    }

    /// The details of the file still opening failed to load.
    pub(crate) fn detail_failed(&mut self, resource_id: &ResourceId, cx: &mut Context<Self>) {
        if let InstructionState::Opening(file) = &self.state
            && file.resource_id == *resource_id
        {
            let file = file.clone();
            self.set(InstructionState::Failed(file), cx);
        }
    }

    /// New instructions for `harness`, in place of whatever was open or opening.
    pub(crate) fn start_new(&mut self, harness: HarnessId, cx: &mut Context<Self>) {
        self.set(InstructionState::New(harness), cx);
    }

    /// The editor closed, or the page went away.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.set(InstructionState::Closed, cx);
    }
}
