//! Publishing Skills into marketplace clones, off the foreground
//! (docs/marketplace-publishing-plan.md, Runtime and supervisor). States are read on demand:
//! when a Skill's details open and after each publish. Nothing polls git.

use super::{SupervisorHandle, SupervisorRequestError};
use domain::identifiers::ResourceId;
use engine::ids::LibraryId;
use engine::publication::OnChangedThere;
use gpui::{App, AppContext as _, Task};
use runtime::marketplace_publish::{
    Candidate, CandidateStatus, Destination, PublicationStatus, PublishFailure, Published,
};
use std::path::PathBuf;
use std::time::SystemTime;

fn not_open() -> PublishFailure {
    PublishFailure::Library(SupervisorRequestError::NotOpen.to_string())
}

impl SupervisorHandle {
    /// The folders the Add to a marketplace sheet offers, most recent first: clones with a
    /// publication, Projects (added, or suggested from agent history) with a plugin catalog,
    /// and Projects whose `origin` is a followed marketplace.
    pub fn publish_candidates(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<Vec<Candidate>, SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        let host = self.state.borrow().harness_host.clone();
        cx.background_spawn(async move {
            let suggested = host.project_suggestions(&[], &[], SystemTime::now());
            runtime::marketplace_publish::candidates(&runtime, &suggested)
                .map_err(SupervisorRequestError::Command)
        })
    }

    /// Publishes the Skill's head into `destination` and records the publication. A folder
    /// changed outside Kitling is refused ([`PublishFailure::ChangedThere`]) unless
    /// `on_changed` is Replace with yours.
    pub fn publish_skill(
        &self,
        library: &LibraryId,
        resource_id: ResourceId,
        destination: Destination,
        on_changed: OnChangedThere,
        cx: &App,
    ) -> Task<Result<Published, PublishFailure>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return Task::ready(Err(not_open()));
        };
        let host = self.state.borrow().harness_host.clone();
        cx.background_spawn(async move {
            let suggested = match &destination {
                Destination::Candidate(_) => host.project_suggestions(&[], &[], SystemTime::now()),
                Destination::Chosen(_) => Vec::new(),
            };
            runtime::marketplace_publish::publish(
                &runtime,
                &resource_id,
                &destination,
                on_changed,
                &suggested,
            )
        })
    }

    /// Make it a marketplace (or Start a new marketplace): makes `folder` a marketplace in the
    /// bundle layout, then publishes the Skill into it.
    pub fn make_marketplace(
        &self,
        library: &LibraryId,
        resource_id: ResourceId,
        folder: PathBuf,
        cx: &App,
    ) -> Task<Result<Published, PublishFailure>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return Task::ready(Err(not_open()));
        };
        cx.background_spawn(async move {
            runtime::marketplace_publish::create(&runtime, &resource_id, &folder)
        })
    }

    /// Every publication of the Skill with its state now.
    pub fn publication_states(
        &self,
        library: &LibraryId,
        resource_id: ResourceId,
        cx: &App,
    ) -> Task<Result<Vec<PublicationStatus>, SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            runtime::marketplace_publish::state(&runtime, &resource_id)
                .map_err(SupervisorRequestError::Command)
        })
    }

    /// What the sheet can do with a folder the user chose (Choose another folder, Start a new
    /// marketplace…). Reads its catalogs and, without one, what else it holds.
    pub fn folder_status(&self, folder: PathBuf, cx: &App) -> Task<CandidateStatus> {
        cx.background_spawn(async move { runtime::marketplace_publish::status_of(&folder) })
    }

    /// The files a publish into `folder` would write or remove, relative to the clone, without
    /// writing: the sheet's "N files to add", and with Replace with yours, what differs.
    pub fn publish_preview(
        &self,
        library: &LibraryId,
        resource_id: ResourceId,
        folder: PathBuf,
        on_changed: OnChangedThere,
        cx: &App,
    ) -> Task<Result<Vec<PathBuf>, PublishFailure>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return Task::ready(Err(not_open()));
        };
        cx.background_spawn(async move {
            runtime::marketplace_publish::preview(&runtime, &resource_id, &folder, on_changed)
        })
    }

    /// Export a copy: saves the Skill's folder at `destination` as one gzip tarball.
    pub fn export_skill_copy(
        &self,
        library: &LibraryId,
        resource_id: ResourceId,
        destination: PathBuf,
        cx: &App,
    ) -> Task<Result<(), PublishFailure>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return Task::ready(Err(not_open()));
        };
        cx.background_spawn(async move {
            runtime::marketplace_publish::export_copy(&runtime, &resource_id, &destination)
        })
    }

    /// Forgets a publication whose folder is gone. The clone is never touched.
    pub fn forget_publication(
        &self,
        library: &LibraryId,
        resource_id: ResourceId,
        clone_path: PathBuf,
        cx: &App,
    ) -> Task<Result<(), SupervisorRequestError>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            runtime::marketplace_publish::forget(&runtime, &resource_id, &clone_path)
                .map_err(SupervisorRequestError::Command)
        })
    }
}
