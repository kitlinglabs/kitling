//! Project trust reads for the trust sheet, run off the foreground on the registered runtime.

use super::proposals::execute_direct;
use super::{SupervisorHandle, SupervisorRequestError};
use engine::{
    commands::{CommandResult, LibraryCommand},
    ids::LibraryId,
    project_trust::ProjectTrustSummary,
};
use gpui::{App, AppContext as _, Task};

impl SupervisorHandle {
    /// Reads what `project_id`'s harness folders hold and whether it needs trust.
    pub fn read_project_trust(
        &self,
        library: &LibraryId,
        project_id: String,
        cx: &App,
    ) -> Task<Result<ProjectTrustSummary, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadProjectTrust {
                generation,
                project_id,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::ProjectTrust { summary } => Ok(summary),
                _ => Err(SupervisorRequestError::Mismatched("a trust read")),
            }
        })
    }
}
