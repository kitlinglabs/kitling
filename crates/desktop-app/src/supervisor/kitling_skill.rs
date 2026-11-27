//! The Kitling skill's switch in Settings › Agents, and bringing an unedited copy up to date when
//! a Library opens (`runtime::kitling_skill`).
//!
//! The runtime reads the Library and plans the create, update or delete off the foreground; the
//! plan is submitted here through the Library's write lane like any other app change, so it is
//! journaled and delivered to every harness.

use super::{LibraryRequestHandle, SupervisorHandle, SupervisorRequestError};
use engine::ids::LibraryId;
use engine::mutations::LibraryMutation;
use gpui::{App, AppContext as _, AsyncApp, Task};
use runtime::kitling_skill::{self, KitlingSkillState};
use runtime::library::LibraryRuntime;
use runtime::outcomes::LibraryMutationUpdate;
use std::sync::Arc;

impl LibraryRequestHandle {
    /// What the Library holds under the Kitling skill's name.
    pub fn read_kitling_skill(
        &self,
        cx: &App,
    ) -> Task<Result<KitlingSkillState, SupervisorRequestError>> {
        let Some(runtime) = self.handle.registered_runtime(&self.library) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move { read_state(&runtime) })
    }

    /// Adds the Kitling skill (`on`) or deletes Kitling's copy, then reads it again.
    pub fn set_kitling_skill(
        &self,
        on: bool,
        cx: &App,
    ) -> Task<Result<KitlingSkillState, SupervisorRequestError>> {
        let Some(runtime) = self.handle.registered_runtime(&self.library) else {
            return SupervisorRequestError::not_open();
        };
        let (handle, library) = (self.handle.clone(), self.library.clone());
        cx.spawn(async move |cx| {
            let plan = Arc::clone(&runtime);
            let mutation = cx
                .background_spawn(async move {
                    let status =
                        kitling_skill::read(&plan).map_err(SupervisorRequestError::Failed)?;
                    if on {
                        status.enable()
                    } else {
                        kitling_skill::plan_disable(&plan, &status)
                    }
                    .map_err(SupervisorRequestError::Failed)
                })
                .await?;
            if let Some(mutation) = mutation {
                submit(&handle, &library, mutation, cx).await?;
            }
            cx.background_spawn(async move { read_state(&runtime) })
                .await
        })
    }
}

fn read_state(runtime: &LibraryRuntime) -> Result<KitlingSkillState, SupervisorRequestError> {
    kitling_skill::read(runtime)
        .map(|status| status.state)
        .map_err(SupervisorRequestError::Failed)
}

/// Brings an unedited copy of an earlier release's Kitling skill up to date once the Library
/// is registered. An edited copy, or none, is left as it is.
pub(super) fn bring_up_to_date(
    handle: SupervisorHandle,
    library: LibraryId,
    runtime: Arc<LibraryRuntime>,
    cx: &App,
) -> Task<()> {
    cx.spawn(async move |cx| {
        let update = cx
            .background_spawn(async move {
                kitling_skill::read(&runtime).map(|status| status.bring_up_to_date())
            })
            .await
            .map_err(SupervisorRequestError::Failed);
        let result = match update {
            Ok(Some(update)) => submit(&handle, &library, update, cx).await,
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            tracing::warn!(%error, "could not bring the Kitling skill up to date");
        }
    })
}

/// Submits `mutation` through the Library's write lane and waits for its answer. It runs on the
/// foreground, where the supervisor's state lives, so its future is not `Send`.
#[allow(clippy::future_not_send)]
async fn submit(
    handle: &SupervisorHandle,
    library: &LibraryId,
    mutation: LibraryMutation,
    cx: &AsyncApp,
) -> Result<(), SupervisorRequestError> {
    let updates = cx
        .update(|_| handle.submit_mutation(library, mutation))
        .ok_or(SupervisorRequestError::NotOpen)?;
    match updates.recv().await {
        Ok(LibraryMutationUpdate::Completed { .. }) => Ok(()),
        Ok(LibraryMutationUpdate::Error(error)) => {
            Err(SupervisorRequestError::Failed(error.to_string()))
        }
        Err(_) => Err(SupervisorRequestError::Failed(
            "the Library closed before the change finished".to_owned(),
        )),
    }
}
