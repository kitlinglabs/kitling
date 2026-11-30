//! Source-check progress and telemetry for reconciles that observe native sources.

use super::{ExecutionOutcome, MaintenanceOutcome};
use crate::outcomes::LibrarySourceUpdate;
use crate::scheduling::{LibraryScheduler, ScheduledLibraryWork, SourceCheckOutcome};
use domain::discovery::DiscoveryDiagnostic;
use engine::library_runtime::BackgroundLibraryMaintenance;
use engine::read_models::SourceRefreshResult;

/// One running source check, begun when a source-observing reconcile is taken from the queue.
pub struct SourceCheck(u64);

impl SourceCheck {
    #[must_use]
    pub fn begin(scheduler: &LibraryScheduler, work: &ScheduledLibraryWork) -> Option<Self> {
        matches!(
            work,
            ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Reconcile(request))
                if request.sources
        )
        .then(|| Self(scheduler.begin_source_check()))
    }

    pub fn record_on(&self, span: &tracing::Span) {
        span.record("source_check_id", self.0);
    }

    /// Logs how the check ended and publishes its progress outcome.
    pub fn finish(
        self,
        scheduler: &LibraryScheduler,
        span: &tracing::Span,
        outcome: &ExecutionOutcome,
    ) {
        span.in_scope(|| log_finished(outcome));
        scheduler.finish_source_check(self.0, progress_outcome(outcome));
    }
}

const fn observed_source(outcome: &ExecutionOutcome) -> Option<&LibrarySourceUpdate> {
    match outcome {
        ExecutionOutcome::Maintenance(MaintenanceOutcome::Reconciled {
            source: Some(source),
            ..
        }) => Some(source),
        _ => None,
    }
}

/// Whether every Harness was scanned. Skipped entries (an untracked broken link, a special
/// file) still leave a completed check; only a Harness that could not be scanned is partial.
fn observed_everything(result: &SourceRefreshResult) -> bool {
    !result
        .report
        .diagnostics
        .iter()
        .any(DiscoveryDiagnostic::is_incomplete_observation)
}

fn log_finished(outcome: &ExecutionOutcome) {
    match observed_source(outcome) {
        Some(LibrarySourceUpdate::Updated(result)) if observed_everything(result) => {
            tracing::debug!(
                outcome = "completed",
                diagnostic_count = result.report.diagnostics.len(),
                "source check finished"
            );
        }
        Some(LibrarySourceUpdate::Updated(result)) => tracing::warn!(
            outcome = "partial",
            diagnostic_count = result.report.diagnostics.len(),
            "source check finished"
        ),
        Some(LibrarySourceUpdate::Error(error)) => {
            tracing::warn!(outcome = "failed", %error, "source check finished");
        }
        None if matches!(
            outcome,
            ExecutionOutcome::Superseded
                | ExecutionOutcome::Maintenance(MaintenanceOutcome::SourceObservationSuperseded(_))
        ) =>
        {
            tracing::debug!(outcome = "superseded", "source check finished");
        }
        None => tracing::debug!(outcome = "discarded", "source check finished"),
    }
}

fn progress_outcome(outcome: &ExecutionOutcome) -> SourceCheckOutcome {
    match observed_source(outcome) {
        Some(LibrarySourceUpdate::Updated(result)) if observed_everything(result) => {
            SourceCheckOutcome::Completed
        }
        Some(LibrarySourceUpdate::Updated(_) | LibrarySourceUpdate::Error(_)) => {
            SourceCheckOutcome::Failed
        }
        None => SourceCheckOutcome::Discarded,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::discovery::{DiscoveryDiagnosticKind, DiscoveryReport};

    fn observed(kinds: Vec<DiscoveryDiagnosticKind>) -> ExecutionOutcome {
        ExecutionOutcome::Maintenance(MaintenanceOutcome::Reconciled {
            read_model: None,
            source: Some(LibrarySourceUpdate::Updated(std::sync::Arc::new(
                SourceRefreshResult {
                    report: DiscoveryReport {
                        scanned_at: "2026-09-28T00:00:00.000Z".to_owned(),
                        items: Vec::new(),
                        diagnostics: kinds.into_iter().map(DiscoveryDiagnostic::new).collect(),
                        excluded_surfaces: Vec::new(),
                    },
                    candidates: Vec::new(),
                    missing_sources: Vec::new(),
                    watch_roots: Vec::new(),
                    settling_edits: None,
                },
            ))),
            plugin_failed: false,
        })
    }

    #[test]
    fn a_check_that_only_skipped_entries_completed() {
        assert_eq!(
            progress_outcome(&observed(vec![DiscoveryDiagnosticKind::BrokenSymlink])),
            SourceCheckOutcome::Completed
        );
    }

    #[test]
    fn a_check_that_could_not_scan_a_harness_failed() {
        assert_eq!(
            progress_outcome(&observed(vec![
                DiscoveryDiagnosticKind::BrokenSymlink,
                DiscoveryDiagnosticKind::DiscoveryUnavailable {
                    scope: domain::resource::Scope::User,
                    harness_name: "Codex".to_owned(),
                },
            ])),
            SourceCheckOutcome::Failed
        );
    }
}
