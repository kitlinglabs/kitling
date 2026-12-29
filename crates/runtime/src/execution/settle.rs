//! What a background outcome leaves to do, decided once for every host.
//!
//! A host shows an outcome its own way and admits its [`FollowUp`]s once their delays pass: the
//! desktop app waits off the lane, so other work runs meanwhile; a command line sleeps.

use super::harness_reconciliation::{
    ReconciliationOutcome, continue_reconciliation, resume_after_automatic_failure,
};
use super::log_rejected_admission;
use super::maintenance::{
    MaintenanceOutcome, SupersededSources, continue_activity, plugin_display_changed,
    plugin_fallback_retry, plugin_retry, reconcile_after_plugin_change, requeue_activity,
    requeue_plugin_fallback_retry, requeue_plugin_observation, requeue_source_observation,
    settling_edits_observation, source_observation_completed, source_observation_retry,
};
use crate::outcomes::{LibraryMutationUpdate, LibrarySourceUpdate, LibraryStatusUpdate};
use crate::reconciliation_request::HarnessReconciliationRequest;
use crate::scheduling::LibraryScheduler;
use domain::harness::HarnessId;
use std::time::Duration;

/// How long a host keeps the Library open for work that isn't due yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostStay {
    /// The desktop app. It takes in edits to Kitling's copies once their quiet period is over,
    /// and slowly retries plugins that keep failing to be observed.
    WhileOpen,
    /// A command line, which ends once nothing waits: only the bounded retries run. The next
    /// observation, by any host, takes in what it leaves.
    UntilIdle,
}

/// Work to [admit](Self::admit) once its delay has passed.
#[must_use]
#[derive(Debug)]
pub struct FollowUp {
    delay: Duration,
    work: FollowUpWork,
}

#[derive(Debug)]
enum FollowUpWork {
    Reconciliation(HarnessReconciliationRequest),
    Plugins,
    PluginsFallback,
    Sources(SupersededSources),
}

impl FollowUp {
    #[must_use]
    pub const fn delay(&self) -> Duration {
        self.delay
    }

    pub fn admit(self, scheduler: &LibraryScheduler) {
        match self.work {
            FollowUpWork::Reconciliation(request) => log_rejected_admission(
                scheduler.queue_reconciliation_retry(request),
                "reconciliation_retry",
            ),
            FollowUpWork::Plugins => requeue_plugin_observation(scheduler),
            FollowUpWork::PluginsFallback => requeue_plugin_fallback_retry(scheduler),
            FollowUpWork::Sources(superseded) => requeue_source_observation(scheduler, superseded),
        }
    }
}

/// What a settled maintenance outcome changed, for the host to show.
#[derive(Default)]
pub struct SettledMaintenance {
    pub read_model: Option<LibraryStatusUpdate>,
    pub source: Option<LibrarySourceUpdate>,
    /// What any list of Resources or sources shows may have changed.
    pub lists_changed: bool,
    /// After an activity scan, the harnesses whose history is still to be read.
    pub still_to_read: Option<Vec<HarnessId>>,
    pub follow_ups: Vec<FollowUp>,
}

#[must_use]
pub fn settle_maintenance(
    scheduler: &LibraryScheduler,
    outcome: MaintenanceOutcome,
    stay: HostStay,
) -> SettledMaintenance {
    // Changed harness plugins change which Targets any Resource is provided to, and plugins
    // brought in add sources and Resources. Each check clears what it reports, so both run.
    let plugins_changed = reconcile_after_plugin_change(scheduler);
    let display_changed = plugin_display_changed(scheduler);
    let mut settled = SettledMaintenance {
        lists_changed: plugins_changed || display_changed,
        ..SettledMaintenance::default()
    };
    match outcome {
        MaintenanceOutcome::Reconciled {
            read_model,
            source,
            plugin_failed,
        } => {
            if source.is_some() {
                source_observation_completed(scheduler);
            }
            if stay == HostStay::WhileOpen
                && let Some((superseded, delay)) = settling_edits_observation(source.as_ref())
            {
                settled.follow_ups.push(FollowUp {
                    delay,
                    work: FollowUpWork::Sources(superseded),
                });
            }
            if plugin_failed {
                settled.follow_ups.extend(plugins_again(scheduler, stay));
            }
            settled.read_model = read_model;
            settled.source = source;
        }
        MaintenanceOutcome::Activity {
            read_model,
            pending_sources,
        } => {
            settled.read_model = read_model;
            settled.still_to_read = Some(
                pending_sources
                    .iter()
                    .map(|change| change.source.harness)
                    .collect(),
            );
            continue_activity(scheduler, pending_sources);
        }
        MaintenanceOutcome::ActivitySuperseded(request) => requeue_activity(scheduler, request),
        MaintenanceOutcome::SourceObservationSuperseded(superseded) => {
            settled.follow_ups.push(FollowUp {
                delay: source_observation_retry(scheduler),
                work: FollowUpWork::Sources(superseded),
            });
        }
        MaintenanceOutcome::PluginObservationSuperseded => requeue_plugin_observation(scheduler),
        // Its delivery and any further run were admitted as it ran.
        MaintenanceOutcome::PluginsAdopted { changed } => settled.lists_changed |= changed,
    }
    if matches!(settled.read_model, Some(LibraryStatusUpdate::Updated(_))) {
        scheduler.mark_initial_indexed_ready();
    }
    settled
}

/// The next observation of plugins that just failed to be observed.
fn plugins_again(scheduler: &LibraryScheduler, stay: HostStay) -> Option<FollowUp> {
    if let Some(delay) = plugin_retry(scheduler) {
        return Some(FollowUp {
            delay,
            work: FollowUpWork::Plugins,
        });
    }
    if stay == HostStay::UntilIdle {
        return None;
    }
    plugin_fallback_retry(scheduler).map(|delay| FollowUp {
        delay,
        work: FollowUpWork::PluginsFallback,
    })
}

/// Continues the pass after one of its outcomes. Its retries are bounded per position:
/// `MAX_STALE_READS` stale reads, then the transient budget's backoffs, then it is skipped.
#[must_use]
pub fn settle_reconciliation(
    scheduler: &LibraryScheduler,
    outcome: ReconciliationOutcome,
) -> Option<FollowUp> {
    let lane = outcome.lane();
    let mut follow_up = None;
    match outcome {
        ReconciliationOutcome::Step { next } => {
            if let Some(next) = next {
                continue_reconciliation(scheduler, next);
            }
        }
        ReconciliationOutcome::Retry { request, delay } => {
            scheduler.hold_reconciliation_retry(&request);
            follow_up = Some(FollowUp {
                delay,
                work: FollowUpWork::Reconciliation(request),
            });
        }
        ReconciliationOutcome::AutomaticMutation {
            update,
            resume,
            target_id,
        } => {
            let next = match *update {
                LibraryMutationUpdate::Completed { .. } => resume.after_automatic_target(target_id),
                LibraryMutationUpdate::Error(error) => {
                    resume_after_automatic_failure(&error, &resume, target_id)
                }
            };
            continue_reconciliation(scheduler, next);
        }
    }
    // After any continuation is queued or held, so the pass ends (and logs its summary) only
    // once nothing of it remains.
    scheduler.settle_harness_reconciliation(lane);
    follow_up
}

#[cfg(test)]
mod tests {
    use super::super::maintenance::PLUGIN_FALLBACK_RETRY;
    use super::*;
    use domain::discovery::DiscoveryReport;
    use engine::read_models::{SettlingEdits, SourceRefreshResult};
    use library_backend::plugin_cache::{MAX_PLUGIN_OBSERVATION_FAILURES, PluginCache};

    const QUIET_PERIOD: Duration = Duration::from_secs(3);

    /// An observation that found an edit still settling, and could not read the plugins.
    fn edits_settling_and_plugins_failed() -> MaintenanceOutcome {
        MaintenanceOutcome::Reconciled {
            read_model: None,
            source: Some(LibrarySourceUpdate::Updated(std::sync::Arc::new(
                SourceRefreshResult {
                    report: DiscoveryReport {
                        scanned_at: "2026-09-28T00:00:00.000Z".to_owned(),
                        items: Vec::new(),
                        diagnostics: Vec::new(),
                        excluded_surfaces: Vec::new(),
                    },
                    candidates: Vec::new(),
                    missing_sources: Vec::new(),
                    watch_roots: Vec::new(),
                    settling_edits: Some(SettlingEdits {
                        due_in: QUIET_PERIOD,
                        paths: vec!["/home/.claude/skills/edited".into()],
                    }),
                },
            ))),
            plugin_failed: true,
        }
    }

    #[test]
    fn only_a_host_that_stays_open_waits_for_edits_and_slow_plugin_retries() {
        for stay in [HostStay::WhileOpen, HostStay::UntilIdle] {
            let (scheduler, _interactive, _writes, _maintenance) = LibraryScheduler::new();
            let plugins = PluginCache::with_changes(scheduler.plugin_changes());
            let delays = || {
                settle_maintenance(&scheduler, edits_settling_and_plugins_failed(), stay)
                    .follow_ups
                    .iter()
                    .map(FollowUp::delay)
                    .collect::<Vec<_>>()
            };

            let _ = plugins.record_failure();
            let soon = Duration::from_millis(250);
            assert_eq!(
                delays(),
                match stay {
                    HostStay::WhileOpen => vec![QUIET_PERIOD, soon],
                    HostStay::UntilIdle => vec![soon],
                }
            );

            for _ in 1..MAX_PLUGIN_OBSERVATION_FAILURES {
                let _ = plugins.record_failure();
            }
            assert_eq!(
                delays(),
                match stay {
                    HostStay::WhileOpen => vec![QUIET_PERIOD, PLUGIN_FALLBACK_RETRY],
                    HostStay::UntilIdle => Vec::new(),
                }
            );
        }
    }
}
