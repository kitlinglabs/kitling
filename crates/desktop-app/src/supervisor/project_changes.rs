//! Asks git, off the lanes, what is left to commit in the Projects where that can have changed.
//!
//! That is after Kitling writes into a Project, when the watcher reports a change there, and when
//! a window becomes active, since a commit made elsewhere changes no watched folder. The answers
//! are kept for every status (`ProjectChanges`), which is read again when one changes.

use super::SupervisorHandle;
use super::registry::LibraryRegistry;
use engine::ids::LibraryId;
use engine::library_runtime::SourceRefreshRequest;
use gpui::{App, AppContext as _, Task};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
};

#[derive(Default)]
pub(super) struct ProjectChangeReads {
    wanted: BTreeSet<String>,
    reading: Option<Task<()>>,
}

enum Changed<'a> {
    Everywhere,
    Under(&'a [PathBuf]),
}

impl Changed<'_> {
    fn reaches(&self, project: &str) -> bool {
        match self {
            Self::Everywhere => true,
            Self::Under(paths) => {
                let project = Path::new(project);
                paths
                    .iter()
                    .any(|path| path.starts_with(project) || project.starts_with(path))
            }
        }
    }
}

impl SupervisorHandle {
    /// After work that can have written into a Project, or added one.
    pub(super) fn read_written_project_changes(&self, library: &LibraryId, cx: &App) {
        let written = self
            .state
            .borrow()
            .libraries
            .get(library)
            .map_or_default(|registration| {
                registration.scheduler.own_harness_writes().take_written()
            });
        self.want_project_changes(library, &Changed::Under(&written));
        self.read_wanted_project_changes(library, cx);
    }

    /// After the watcher reported `sources` changed. Paused automatic work leaves them wanted.
    pub(super) fn read_observed_project_changes(
        &self,
        library: &LibraryId,
        sources: &SourceRefreshRequest,
        cx: &App,
    ) {
        let changed = if sources.full_scan {
            Changed::Everywhere
        } else {
            Changed::Under(sources.changed_paths())
        };
        self.want_project_changes(library, &changed);
        if !self.state.borrow().energy_constrained {
            self.read_wanted_project_changes(library, cx);
        }
    }

    pub(super) fn read_all_project_changes(&self, library: &LibraryId, cx: &App) {
        self.want_project_changes(library, &Changed::Everywhere);
        self.read_wanted_project_changes(library, cx);
    }

    fn want_project_changes(&self, library: &LibraryId, changed: &Changed<'_>) {
        let mut state = self.state.borrow_mut();
        let Some(registration) = state.libraries.get_mut(library) else {
            return;
        };
        let wanted = &mut registration.project_change_reads.wanted;
        let answers = registration.scheduler.project_changes();
        let _ = registration
            .runtime
            .coordinator()
            .with_read_model(|read_model| {
                let present = || {
                    read_model
                        .projects
                        .iter()
                        .filter(|project| project.folder.is_present())
                };
                answers.retain(
                    &present()
                        .map(|project| project.path.as_str())
                        .collect::<Vec<_>>(),
                );
                wanted.extend(
                    present()
                        .filter(|project| {
                            project.changes_to_commit.is_none() || changed.reaches(&project.path)
                        })
                        .map(|project| project.path.clone()),
                );
            });
    }

    /// One read runs at a time, so a burst of changes asks git once more, not once each.
    fn read_wanted_project_changes(&self, library: &LibraryId, cx: &App) {
        let mut state = self.state.borrow_mut();
        if state.shutting_down {
            return;
        }
        let Some(registration) = state.libraries.get_mut(library) else {
            return;
        };
        let reads = &mut registration.project_change_reads;
        if reads.reading.is_some() || reads.wanted.is_empty() {
            return;
        }
        let wanted = std::mem::take(&mut reads.wanted);
        let answers = registration.scheduler.project_changes();
        let weak = Rc::downgrade(&self.state);
        let library = library.clone();
        reads.reading = Some(cx.spawn(async move |cx| {
            let changed = cx
                .background_spawn(async move {
                    let mut changed = false;
                    for path in &wanted {
                        changed |= answers.read_again(path);
                    }
                    changed
                })
                .await;
            cx.update(|cx| {
                if let Some(state) = weak.upgrade() {
                    finish_read(&mut state.borrow_mut(), &library, changed);
                    Self { state }.read_wanted_project_changes(&library, cx);
                }
            });
        }));
    }
}

fn finish_read(state: &mut LibraryRegistry, library: &LibraryId, changed: bool) {
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    registration.project_change_reads.reading = None;
    if changed && !registration.scheduler.enqueue_refresh() {
        tracing::warn!(%library, "the status could not be read again for changes to commit");
    }
}
