//! The one-time notice about Kitling's copies removed beside a harness's own plugin, read and
//! dismissed off the foreground on the registered runtime.

use super::proposals::execute_direct;
use super::{SupervisorHandle, SupervisorRequestError};
use engine::{
    commands::{CommandResult, LibraryCommand},
    ids::LibraryId,
    read_models::PluginDuplicateCleanup,
};
use gpui::{App, AppContext as _, Task};

impl SupervisorHandle {
    pub fn read_plugin_duplicate_cleanup(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<Option<PluginDuplicateCleanup>, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| {
                LibraryCommand::ReadPluginDuplicateCleanup { generation }
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::PluginDuplicateCleanup { cleanup } => Ok(cleanup),
                _ => Err(SupervisorRequestError::Mismatched(
                    "the plugin duplicate cleanup",
                )),
            }
        })
    }

    pub fn dismiss_plugin_duplicate_cleanup(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<(), SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| {
                LibraryCommand::DismissPluginDuplicateCleanup { generation }
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::PluginDuplicateCleanupDismissed {} => Ok(()),
                _ => Err(SupervisorRequestError::Mismatched(
                    "the plugin duplicate cleanup dismissal",
                )),
            }
        })
    }
}
