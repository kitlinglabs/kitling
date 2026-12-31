//! What Setup would do, the answers given there, and undoing it, off the foreground on the
//! registered runtime.

use super::proposals::execute_direct;
use super::{SupervisorHandle, SupervisorRequestError};
use domain::harness::HarnessId;
use engine::{
    commands::{CommandResult, LibraryCommand},
    ids::LibraryId,
    setup::{SetupChoice, SetupPreview, SetupUndone, UnsettledChoice},
};
use gpui::{App, AppContext as _, Task};

impl SupervisorHandle {
    /// Works out what turning `chosen` on would do. Nothing is written.
    pub fn preview_setup(
        &self,
        library: &LibraryId,
        chosen: Vec<HarnessId>,
        cx: &App,
    ) -> Task<Result<SetupPreview, SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            runtime
                .preview_setup(&chosen)
                .map_err(|error| SupervisorRequestError::Failed(error.to_string()))
        })
    }

    /// Whether Kitling is writing copies to the harnesses, or has some waiting.
    #[must_use]
    pub fn is_delivering(&self, library: &LibraryId) -> bool {
        self.registered_runtime(library)
            .is_some_and(|runtime| runtime.is_delivering())
    }

    pub fn record_setup_choices(
        &self,
        library: &LibraryId,
        choices: Vec<SetupChoice>,
        cx: &App,
    ) -> Task<Result<(), SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::RecordSetupChoices {
                generation,
                choices,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::SetupChoicesRecorded {} => Ok(()),
                _ => Err(SupervisorRequestError::Mismatched("the Setup choices")),
            }
        })
    }

    /// The choices made in Setup that are not carried out.
    pub fn unsettled_choices(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<Vec<UnsettledChoice>, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadUnsettledChoices {
                generation,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::UnsettledChoices { choices } => Ok(choices),
                _ => Err(SupervisorRequestError::Mismatched("the Setup choices")),
            }
        })
    }

    pub fn setup_undo_available(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<bool, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadSetupUndo {
                generation,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::SetupUndo { available } => Ok(available),
                _ => Err(SupervisorRequestError::Mismatched(
                    "whether Setup can be undone",
                )),
            }
        })
    }

    /// The caller turns every harness off first, so nothing is delivered again meanwhile.
    pub fn undo_setup(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<SetupUndone, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        let undone = cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::UndoSetup {
                generation,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::SetupUndone { undone } => Ok(undone),
                _ => Err(SupervisorRequestError::Mismatched("undoing Setup")),
            }
        });
        let handle = self.clone();
        let library = library.clone();
        cx.spawn(async move |_| {
            let undone = undone.await?;
            if let Some(registration) = handle.state.borrow().libraries.get(&library) {
                let _ = registration.scheduler.enqueue_refresh();
            }
            Ok(undone)
        })
    }
}
