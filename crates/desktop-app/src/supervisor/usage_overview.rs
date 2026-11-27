//! The Usage page's overview read, run off the foreground on the registered runtime. It is an
//! interactive read beside the query store: the Usage view asks again whenever it may have
//! changed.

use super::LibraryRequestHandle;
use super::proposals::execute_direct;
use engine::{
    commands::{CommandResult, LibraryCommand},
    errors::FailureClass,
    insights::usage_overview::{UsageOverview, UsageOverviewRequest},
};
use gpui::{App, AppContext as _, Task};
use runtime::errors::CommandFailure;

impl LibraryRequestHandle {
    /// Reads everything the Usage page shows for `request`'s window. A failure keeps its
    /// class: [`FailureClass::Busy`] is worth asking again.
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
}
