//! Folders from before Kitling: moved to the Trash when Setup finishes, off the foreground on the
//! registered runtime. Each move is followed by a reconciliation of every harness, which writes
//! Kitling's copies under their delivered names.

use super::proposals::execute_direct;
use super::{SupervisorHandle, SupervisorRequestError};
use engine::{
    commands::{CommandResult, LibraryCommand},
    ids::LibraryId,
    read_models::OldFolders,
};
use gpui::{App, AppContext as _, Task};

impl SupervisorHandle {
    /// Moves the folders from before Kitling whose delivered name differs to the Trash (Try
    /// again moves those that could not move before).
    pub fn move_old_folders(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<OldFolders, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        let changed = cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::MoveOldFolders {
                generation,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::OldFolders { folders } => Ok(folders),
                _ => Err(SupervisorRequestError::Mismatched("the old folders")),
            }
        });
        let handle = self.clone();
        let library = library.clone();
        cx.spawn(async move |_| {
            let folders = changed.await?;
            if let Some(registration) = handle.state.borrow().libraries.get(&library) {
                let _ = registration.scheduler.enqueue_all_harness_reconciliation();
            }
            Ok(folders)
        })
    }
}
