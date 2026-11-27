//! The Trust project sheet's state (design spec S1): which Project it asks about, whether its
//! summary is loading, ready, or failed, and whether a trust grant is in flight.
//!
//! The sheet's view observes this entity; the session controller drives it and owns the reads
//! and the mutation. Trusting is never optimistic: the sheet stays busy until the mutation
//! answers.

use domain::library::{ReviewedFile, ReviewedResource};
use engine::project_trust::ProjectTrustSummary;
use gpui::Context;

/// The Project the sheet asks about.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TrustProjectRef {
    pub(crate) id: String,
    pub(crate) name: String,
}

/// Where the sheet is in its flow.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum ProjectTrustPhase {
    /// Nothing is asked.
    #[default]
    Closed,
    /// The summary is loading, shown in place.
    Loading { project: TrustProjectRef },
    /// The summary is shown. `failed` reports that the last trust attempt changed nothing.
    Ready {
        summary: ProjectTrustSummary,
        failed: bool,
    },
    /// The summary could not be read.
    Failed(TrustProjectRef),
    /// The trust grant was submitted and has not answered.
    Trusting(ProjectTrustSummary),
}

/// What a trust grant records: the Project, and the Resources and scripts shown. Storage
/// refuses it if any of them changed since.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProjectTrustGrant {
    pub(crate) project_id: String,
    pub(crate) resources: Vec<ReviewedResource>,
    pub(crate) scripts: Vec<ReviewedFile>,
}

/// Whether the shown summary can be trusted: a Project with unreadable files cannot, because
/// the user has not seen what they hold.
pub(crate) const fn can_trust(summary: &ProjectTrustSummary) -> bool {
    summary.unreadable == 0
}

/// The Trust project sheet's state entity.
#[derive(Default)]
pub(crate) struct ProjectTrustSheet {
    phase: ProjectTrustPhase,
    details_open: bool,
    /// A grant was refused because the files changed after they were shown; the reloaded
    /// summary says so until the user acts.
    files_changed: bool,
}

impl ProjectTrustSheet {
    pub(crate) const fn phase(&self) -> &ProjectTrustPhase {
        &self.phase
    }

    pub(crate) const fn details_open(&self) -> bool {
        self.details_open
    }

    pub(crate) const fn files_changed(&self) -> bool {
        self.files_changed
    }

    /// The grant was refused because the Project's files changed since they were shown: the
    /// sheet loads them again and says why. Returns the Project to read.
    pub(crate) fn files_changed_since_review(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<TrustProjectRef> {
        let ProjectTrustPhase::Trusting(summary) = &self.phase else {
            return None;
        };
        let project = TrustProjectRef {
            id: summary.project_id.clone(),
            name: summary.project_name.clone(),
        };
        self.phase = ProjectTrustPhase::Loading {
            project: project.clone(),
        };
        self.files_changed = true;
        cx.notify();
        Some(project)
    }

    /// The Project the sheet is about, while it is about one.
    pub(crate) fn project(&self) -> Option<TrustProjectRef> {
        match &self.phase {
            ProjectTrustPhase::Closed => None,
            ProjectTrustPhase::Loading { project } | ProjectTrustPhase::Failed(project) => {
                Some(project.clone())
            }
            ProjectTrustPhase::Ready { summary, .. } | ProjectTrustPhase::Trusting(summary) => {
                Some(TrustProjectRef {
                    id: summary.project_id.clone(),
                    name: summary.project_name.clone(),
                })
            }
        }
    }

    /// Whether the sheet is on screen.
    pub(crate) const fn is_shown(&self) -> bool {
        match &self.phase {
            ProjectTrustPhase::Closed => false,
            ProjectTrustPhase::Loading { .. }
            | ProjectTrustPhase::Ready { .. }
            | ProjectTrustPhase::Failed(_)
            | ProjectTrustPhase::Trusting(_) => true,
        }
    }

    /// Starts reading `project`'s summary, with the sheet showing it loading in place.
    pub(crate) fn begin_loading(&mut self, project: TrustProjectRef, cx: &mut Context<Self>) {
        self.phase = ProjectTrustPhase::Loading { project };
        self.details_open = false;
        cx.notify();
    }

    /// Accepts the summary read for the loading Project; an answer for another is ignored.
    pub(crate) fn receive(
        &mut self,
        project_id: &str,
        result: Result<ProjectTrustSummary, String>,
        cx: &mut Context<Self>,
    ) {
        let ProjectTrustPhase::Loading { project } = &self.phase else {
            return;
        };
        if project.id != project_id {
            return;
        }
        let project = project.clone();
        self.phase = match result {
            Ok(summary) => ProjectTrustPhase::Ready {
                summary,
                failed: false,
            },
            Err(error) => {
                tracing::warn!(%error, "could not read a Project's harness files for trust");
                ProjectTrustPhase::Failed(project)
            }
        };
        cx.notify();
    }

    /// Starts the trust grant for the shown summary, binding it to the scripts shown. `None`
    /// when nothing is ready to trust or a grant is already in flight.
    pub(crate) fn begin_trust(&mut self, cx: &mut Context<Self>) -> Option<ProjectTrustGrant> {
        let ProjectTrustPhase::Ready { summary, .. } = &self.phase else {
            return None;
        };
        if !can_trust(summary) {
            return None;
        }
        let grant = ProjectTrustGrant {
            project_id: summary.project_id.clone(),
            resources: summary.resources.clone(),
            scripts: summary.scripts.clone(),
        };
        self.phase = ProjectTrustPhase::Trusting(summary.clone());
        self.files_changed = false;
        cx.notify();
        Some(grant)
    }

    /// The trust grant failed: the sheet shows the same summary with a failure line.
    pub(crate) fn trust_failed(&mut self, cx: &mut Context<Self>) {
        if let ProjectTrustPhase::Trusting(summary) = &self.phase {
            self.phase = ProjectTrustPhase::Ready {
                summary: summary.clone(),
                failed: true,
            };
            cx.notify();
        }
    }

    pub(crate) fn toggle_details(&mut self, cx: &mut Context<Self>) {
        self.details_open = !self.details_open;
        cx.notify();
    }

    /// Closes the sheet. A grant in flight keeps the sheet's state until it answers.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, ProjectTrustPhase::Trusting(_)) {
            return;
        }
        self.phase = ProjectTrustPhase::Closed;
        self.details_open = false;
        self.files_changed = false;
        cx.notify();
    }

    /// The trust grant committed, or the sheet's Library left the window: the sheet ends, whatever
    /// it holds.
    pub(crate) fn trusted(&mut self, cx: &mut Context<Self>) {
        self.phase = ProjectTrustPhase::Closed;
        self.details_open = false;
        self.files_changed = false;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};

    fn project() -> TrustProjectRef {
        TrustProjectRef {
            id: "project".into(),
            name: "comfy-app".into(),
        }
    }

    fn summary(skills: usize, trusted: bool) -> ProjectTrustSummary {
        ProjectTrustSummary {
            project_id: "project".into(),
            project_name: "comfy-app".into(),
            trusted,
            needs_trust: !trusted && skills > 0,
            skills,
            scripts: vec![ReviewedFile {
                resource_id: "deploy".into(),
                path: "scripts/run.sh".into(),
                digest: "sha".into(),
                executable: true,
            }],
            new_scripts: usize::from(!trusted),
            ..ProjectTrustSummary::default()
        }
    }

    #[gpui::test]
    fn the_menu_shows_loading_then_an_error_with_retry(cx: &mut TestAppContext) {
        let sheet = cx.new(|_| ProjectTrustSheet::default());
        sheet.update(cx, |sheet, cx| {
            sheet.begin_loading(project(), cx);
            assert!(sheet.is_shown(), "loading is shown in place");
            sheet.receive("other", Ok(summary(1, false)), cx);
            assert!(matches!(sheet.phase(), ProjectTrustPhase::Loading { .. }));
            sheet.receive("project", Err("io".into()), cx);
            assert_eq!(sheet.phase(), &ProjectTrustPhase::Failed(project()));
            sheet.begin_loading(project(), cx);
            sheet.receive("project", Ok(summary(1, false)), cx);
            assert!(matches!(sheet.phase(), ProjectTrustPhase::Ready { .. }));
        });
    }

    #[gpui::test]
    fn trusting_is_never_optimistic_and_binds_to_the_scripts_shown(cx: &mut TestAppContext) {
        let sheet = cx.new(|_| ProjectTrustSheet::default());
        sheet.update(cx, |sheet, cx| {
            assert!(sheet.begin_trust(cx).is_none(), "nothing to trust");
            sheet.begin_loading(project(), cx);
            sheet.receive("project", Ok(summary(1, false)), cx);
            let grant = sheet.begin_trust(cx);
            assert_eq!(
                grant,
                Some(ProjectTrustGrant {
                    project_id: "project".into(),
                    resources: Vec::new(),
                    scripts: summary(1, false).scripts,
                })
            );
            assert!(matches!(sheet.phase(), ProjectTrustPhase::Trusting(_)));
            assert!(sheet.begin_trust(cx).is_none(), "one grant at a time");
            sheet.close(cx);
            assert!(
                matches!(sheet.phase(), ProjectTrustPhase::Trusting(_)),
                "the busy sheet waits for the answer"
            );
            sheet.trust_failed(cx);
            assert!(matches!(
                sheet.phase(),
                ProjectTrustPhase::Ready { failed: true, .. }
            ));
            sheet.begin_trust(cx);
            sheet.trusted(cx);
            assert_eq!(sheet.phase(), &ProjectTrustPhase::Closed);
        });
    }

    #[gpui::test]
    fn a_refused_grant_reloads_and_says_the_files_changed(cx: &mut TestAppContext) {
        let sheet = cx.new(|_| ProjectTrustSheet::default());
        sheet.update(cx, |sheet, cx| {
            sheet.begin_loading(project(), cx);
            sheet.receive("project", Ok(summary(1, false)), cx);
            sheet.begin_trust(cx);
            assert_eq!(sheet.files_changed_since_review(cx), Some(project()));
            sheet.receive("project", Ok(summary(2, false)), cx);
            assert!(matches!(sheet.phase(), ProjectTrustPhase::Ready { .. }));
            assert!(sheet.files_changed(), "the reason survives the reload");
            sheet.begin_trust(cx);
            assert!(!sheet.files_changed());
        });
    }

    #[gpui::test]
    fn a_project_with_unreadable_files_cannot_be_trusted(cx: &mut TestAppContext) {
        let sheet = cx.new(|_| ProjectTrustSheet::default());
        sheet.update(cx, |sheet, cx| {
            sheet.begin_loading(project(), cx);
            let unreadable = ProjectTrustSummary {
                unreadable: 3,
                ..summary(1, false)
            };
            sheet.receive("project", Ok(unreadable), cx);
            assert!(sheet.begin_trust(cx).is_none());
            assert!(matches!(sheet.phase(), ProjectTrustPhase::Ready { .. }));
        });
    }
}
