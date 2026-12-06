//! Install previews and permission reviews, read off the foreground on the registered runtime.

use super::proposals::execute_direct;
use super::{SupervisorHandle, SupervisorRequestError};
use crate::catalog::{CatalogService, PickPreview, ReadFailure};
use crate::diagnostics::Milestone;
use domain::catalog::CatalogEntry;
use domain::identifiers::ResourceId;
use engine::{
    commands::{CommandResult, LibraryCommand},
    ids::LibraryId,
    install_preview::{
        ApprovalReview, InstallPreview, InstallRefusal, InstallSource, WaitingApprovals,
    },
};
use gpui::{App, AppContext as _, Task};
use runtime::catalog::{FetchError, PickError};
use std::sync::Arc;

/// What the sheet says when a pick holds more than one skill: picks install one at a time.
const PICK_HOLDS_SEVERAL: &str = "This pick holds more than one skill";

impl SupervisorHandle {
    /// Reads what installing the folder at `path` into `project_id` (user scope when `None`)
    /// would do, or why it holds nothing to install.
    pub fn preview_install(
        &self,
        library: &LibraryId,
        path: String,
        project_id: Option<String>,
        cx: &App,
    ) -> Task<Result<Result<InstallPreview, InstallRefusal>, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::PreviewInstall {
                generation,
                source: InstallSource::Folder { path },
                project_id,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::InstallPreview { preview } => Ok(*preview),
                _ => Err(SupervisorRequestError::Mismatched("a preview")),
            }
        })
    }

    /// Downloads a Kitling pick (an HTTPS archive, never `git`) and reads what installing it
    /// would do, or why it cannot be installed. A download that fails or does not match the
    /// reviewed digest is a refusal: nothing is installed.
    pub fn preview_pick(
        &self,
        library: &LibraryId,
        service: CatalogService,
        entry: CatalogEntry,
        project_id: Option<String>,
        cx: &App,
    ) -> Task<Result<Result<PickPreview, InstallRefusal>, ReadFailure>> {
        let Some(runtime) = self.registered_runtime(library) else {
            return Task::ready(Err(ReadFailure::Failed(
                SupervisorRequestError::NotOpen.to_string(),
            )));
        };
        cx.background_spawn(async move {
            let snapshot = match runtime::catalog::download_pick(service.transport(), &entry) {
                Ok(snapshot) => Arc::new(snapshot),
                Err(PickError::Fetch(FetchError::Offline(_))) => return Err(ReadFailure::Offline),
                Err(PickError::Fetch(error)) => {
                    return Err(ReadFailure::Failed(domain::trust::remote_text(
                        &error.to_string(),
                    )));
                }
                Err(error) => {
                    return Ok(Err(InstallRefusal::Refused(domain::trust::remote_text(
                        &error.to_string(),
                    ))));
                }
            };
            let preview = runtime::sources::preview_install(
                &runtime,
                &entry.source_kind(),
                &snapshot,
                project_id.as_deref(),
            )
            .map_err(|failure| ReadFailure::Failed(failure.detail))?;
            let mut members = preview.members.into_iter();
            let (Some(member), None) = (members.next(), members.next()) else {
                return Ok(Err(InstallRefusal::Refused(PICK_HOLDS_SEVERAL.to_owned())));
            };
            Ok(member.preview.map(|preview| PickPreview {
                entry,
                snapshot,
                upstream_path: member.upstream_path,
                preview,
            }))
        })
    }

    /// Reads the files of one Resource that wait for the user's approval.
    pub fn read_approval_review(
        &self,
        library: &LibraryId,
        resource_id: ResourceId,
        cx: &App,
    ) -> Task<Result<ApprovalReview, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadApprovalReview {
                generation,
                resource_id,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::ApprovalReview { review } => Ok(*review),
                _ => Err(SupervisorRequestError::Mismatched("a review")),
            }
        })
    }

    /// Reads every Resource whose current files' permissions wait for the user, for the
    /// "Wants more tools" marker and banner on each.
    pub fn read_waiting_approvals(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<WaitingApprovals, SupervisorRequestError>> {
        let Some(reads) = self.direct_reads(library, cx) else {
            return SupervisorRequestError::not_open();
        };
        cx.background_spawn(async move {
            let _interval = crate::diagnostics::interval(Milestone::WaitingApprovalsRead);
            match execute_direct(&reads, |generation| LibraryCommand::ReadWaitingApprovals {
                generation,
            })
            .await
            .map_err(SupervisorRequestError::Command)?
            {
                CommandResult::WaitingApprovals { approvals } => Ok(*approvals),
                _ => Err(SupervisorRequestError::Mismatched("the approvals")),
            }
        })
    }
}
