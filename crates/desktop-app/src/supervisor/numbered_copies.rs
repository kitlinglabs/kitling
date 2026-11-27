//! The one-time review of copies an older Kitling made by mistake (`<slug>-<n>` folders), read
//! and resolved off the foreground on the registered runtime.

use super::proposals::execute_direct;
use super::{SupervisorHandle, SupervisorRequestError};
use engine::{
    commands::{CommandResult, LibraryCommand},
    ids::LibraryId,
    read_models::NumberedCopy,
};
use gpui::{App, AppContext as _, Task};

impl SupervisorHandle {
    /// Reads the copies the review lists; none once the person decided on them.
    pub fn read_numbered_copies(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<Vec<NumberedCopy>, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadNumberedCopies {
                generation,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::NumberedCopies { copies } => Ok(copies),
                _ => Err(SupervisorRequestError::Mismatched("the numbered copies")),
            }
        })
    }

    /// Removes those copies (`remove`) or keeps them, and records the decision. Returns how
    /// many were removed.
    pub fn resolve_numbered_copies(
        &self,
        library: &LibraryId,
        remove: bool,
        cx: &App,
    ) -> Task<Result<usize, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ResolveNumberedCopies {
                generation,
                remove,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::NumberedCopiesResolved { removed } => Ok(removed),
                _ => Err(SupervisorRequestError::Mismatched(
                    "the numbered copies decision",
                )),
            }
        })
    }
}
