//! Suggested Projects, read off the foreground over this process's Harness folders.

use super::SupervisorHandle;
use gpui::{App, AppContext as _, Task};
use runtime::project_suggestions::ProjectSuggestion;
use std::path::PathBuf;
use std::time::SystemTime;

impl SupervisorHandle {
    /// The repositories agents ran in recently that are neither `projects` nor `dismissed`,
    /// read from the agents' session history in the background. The sandboxed supervisor reads
    /// only the sandbox's home.
    pub fn project_suggestions(
        &self,
        projects: Vec<PathBuf>,
        dismissed: Vec<PathBuf>,
        cx: &App,
    ) -> Task<Vec<ProjectSuggestion>> {
        let host = self.state.borrow().harness_host.clone();
        cx.background_spawn(async move {
            host.project_suggestions(&projects, &dismissed, SystemTime::now())
        })
    }

    /// The home folder whose Harness folders this supervisor reads: where a verify seed writes
    /// the agent history it reads back.
    #[must_use]
    pub fn harness_home(&self) -> Option<PathBuf> {
        self.state
            .borrow()
            .harness_host
            .home_dir()
            .map(std::path::Path::to_path_buf)
    }
}
