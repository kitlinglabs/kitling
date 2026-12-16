//! The Usage page's reads, run off the foreground on the registered runtime: the overview, an
//! interactive read beside the query store the Usage view asks again whenever it may have
//! changed, and one Resource's details, which a change made from the page starts from.

use super::LibraryRequestHandle;
use super::proposals::execute_direct;
use domain::identifiers::ResourceId;
use engine::{
    commands::{CommandResult, LibraryCommand},
    errors::FailureClass,
    insights::usage_overview::{UsageOverview, UsageOverviewRequest},
    read_models::ResourceDetail,
};
use gpui::{App, AppContext as _, Task};
use runtime::errors::CommandFailure;

impl LibraryRequestHandle {
    pub fn read_usage_overview(
        &self,
        request: UsageOverviewRequest,
        cx: &App,
    ) -> Task<Result<UsageOverview, CommandFailure>> {
        let Some(reads) = self.handle.direct_reads(&self.library, cx) else {
            return Task::ready(Err(CommandFailure {
                class: FailureClass::NotFound,
                detail: super::SupervisorRequestError::NotOpen.to_string(),
            }));
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadUsageOverview {
                generation,
                request,
            })
            .await?
            {
                CommandResult::UsageOverview { overview } => Ok(*overview),
                _ => Err(CommandFailure {
                    class: FailureClass::Unexpected,
                    detail: "the Library answered a usage read with another result".to_owned(),
                }),
            }
        })
    }

    pub fn read_resource_detail(
        &self,
        resource_id: ResourceId,
        cx: &App,
    ) -> Task<Result<ResourceDetail, CommandFailure>> {
        let Some(reads) = self.handle.direct_reads(&self.library, cx) else {
            return Task::ready(Err(CommandFailure {
                class: FailureClass::NotFound,
                detail: super::SupervisorRequestError::NotOpen.to_string(),
            }));
        };
        cx.background_spawn(async move {
            match execute_direct(&reads, |generation| LibraryCommand::ReadResource {
                generation,
                resource_id: resource_id.clone(),
            })
            .await?
            {
                CommandResult::Resource { detail } => Ok(*detail),
                _ => Err(CommandFailure {
                    class: FailureClass::Unexpected,
                    detail: "the Library answered a Resource read with another result".to_owned(),
                }),
            }
        })
    }
}
