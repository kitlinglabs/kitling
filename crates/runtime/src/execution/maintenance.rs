//! Background maintenance: indexed refresh, native-source observation, harness plugin
//! adoption, and usage activity.

use super::{ExecutionOutcome, LaneRuntime, log_rejected_admission};
use crate::outcomes::{LibrarySourceUpdate, LibraryStatusUpdate};
use crate::reconciliation_request::HarnessReconciliationRequest;
use crate::scheduling::LibraryScheduler;
use engine::{
    commands::{CommandResult, LibraryCommand},
    coordinator::LibraryCoordinator,
    errors::{AdmissionError, CoordinatorError, RequestError},
    library_runtime::{BackgroundLibraryMaintenance, ReconcileRequest, SourceRefreshRequest},
    usage::{ActivityScanRequest, UsageSourceChange},
};
use library_backend::plugin_cache::MAX_PLUGIN_OBSERVATION_FAILURES;
use library_backend::{SqliteLibraryBackend, SqliteLibraryBackendError};
use std::sync::Arc;
use std::time::Duration;

pub enum MaintenanceOutcome {
    Reconciled {
        read_model: Option<LibraryStatusUpdate>,
        source: Option<LibrarySourceUpdate>,
        plugin_failed: bool,
    },
    Activity {
        read_model: Option<LibraryStatusUpdate>,
        pending_sources: Vec<UsageSourceChange>,
    },
    /// A write overlapped the scan. What it read is kept, but not which sources still have
    /// history to read, so the same request runs again and goes on from there.
    ActivitySuperseded(ActivityScanRequest),
    SourceObservationSuperseded(SupersededSources),
    PluginObservationSuperseded,
    PluginsAdopted {
        changed: bool,
    },
}

/// The source observation of a stale reconcile, and whether it also asked for the plugins.
///
/// Only a completed source observation reads the plugin records, so the retry asks for both: one
/// that then fails still observes the plugins.
#[derive(Debug)]
pub struct SupersededSources {
    request: SourceRefreshRequest,
    plugins: bool,
}

const fn reconciled(
    read_model: Option<LibraryStatusUpdate>,
    source: Option<LibrarySourceUpdate>,
) -> ExecutionOutcome {
    ExecutionOutcome::Maintenance(MaintenanceOutcome::Reconciled {
        read_model,
        source,
        plugin_failed: false,
    })
}

/// How long to wait before retrying a plugin observation that failed.
///
/// 250 ms after the first failure in a row, doubling with each. `None` once the plugin cache
/// stopped waiting ([`MAX_PLUGIN_OBSERVATION_FAILURES`]), or when nothing failed.
#[must_use]
pub(super) fn plugin_retry(scheduler: &LibraryScheduler) -> Option<Duration> {
    let failures = scheduler.plugin_changes().failures();
    (1..MAX_PLUGIN_OBSERVATION_FAILURES)
        .contains(&failures)
        .then(|| Duration::from_millis(250) * 2_u32.pow(failures - 1))
}

pub const PLUGIN_FALLBACK_RETRY: Duration = Duration::from_secs(45);

/// When to observe the plugins again while their inventory is the fallback.
///
/// Observations kept failing, so a slow retry keeps going until a real observation commits and
/// reconciles. `None` when the plugins were observed, or when a slow retry is already
/// scheduled: a host keeps one going, admitting it with [`requeue_plugin_fallback_retry`].
/// Copies delivered during the fallback stay as Remove copy offers.
#[must_use]
pub(super) fn plugin_fallback_retry(scheduler: &LibraryScheduler) -> Option<Duration> {
    scheduler
        .plugin_changes()
        .claim_fallback_retry()
        .then_some(PLUGIN_FALLBACK_RETRY)
}

pub(super) fn requeue_plugin_fallback_retry(scheduler: &LibraryScheduler) {
    scheduler.plugin_changes().release_fallback_retry();
    requeue_plugin_observation(scheduler);
}

pub(crate) fn execute_maintenance(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    work: BackgroundLibraryMaintenance,
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
) -> ExecutionOutcome {
    match work {
        BackgroundLibraryMaintenance::Reconcile(request) => {
            let mut outcome = execute_reconcile(coordinator, request);
            deliver_adopted_edits(scheduler, runtime, &mut outcome);
            admit_plugin_adoption(scheduler);
            outcome
        }
        BackgroundLibraryMaintenance::Activity(request) => execute_activity(coordinator, request),
        BackgroundLibraryMaintenance::AdoptPlugins => {
            execute_adoption(coordinator, scheduler, runtime)
        }
    }
}

fn admit_plugin_adoption(scheduler: &LibraryScheduler) {
    if scheduler.plugin_changes().take_adoption() {
        log_rejected_admission(scheduler.enqueue_plugin_adoption(), "plugin_adoption");
    }
}

fn execute_adoption(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
) -> ExecutionOutcome {
    let unchanged =
        ExecutionOutcome::Maintenance(MaintenanceOutcome::PluginsAdopted { changed: false });
    let settings = crate::preferences::adoption_settings(runtime.harness_environment.home_dir());
    if !settings.adopt {
        return unchanged;
    }
    let generation = match coordinator.current_generation() {
        Ok(generation) => generation,
        Err(error) => {
            tracing::warn!(error = %error, "plugin adoption could not read the generation");
            return unchanged;
        }
    };
    let (changed, again) = match coordinator.execute(LibraryCommand::AdoptHarnessPlugins {
        generation,
        update: settings.update_automatically,
    }) {
        Ok(CommandResult::PluginsAdopted { pass }) => {
            (pass.adopted + pass.updated > 0, pass.remaining)
        }
        // A write committed meanwhile, so the run's result is stale, but what it installed
        // stands: deliver it, and run again for whatever it did not reach.
        Ok(CommandResult::Stale) => (true, true),
        Err(CoordinatorError::Admission(AdmissionError::StaleGeneration { .. })) => (false, true),
        Ok(CommandResult::Cancelled) => return ExecutionOutcome::Superseded,
        Ok(_) => {
            tracing::warn!("plugin adoption returned an unexpected result");
            return unchanged;
        }
        Err(error) => {
            tracing::warn!(error = %error, "plugin adoption is unavailable");
            return unchanged;
        }
    };
    if changed {
        log_rejected_admission(
            scheduler.enqueue_all_harness_reconciliation(),
            "plugin_adoption_delivery",
        );
        runtime
            .source_references
            .rewrite(coordinator, &runtime.library_root);
    }
    if again {
        log_rejected_admission(
            scheduler.enqueue_plugin_adoption(),
            "plugin_adoption_continuation",
        );
    }
    ExecutionOutcome::Maintenance(MaintenanceOutcome::PluginsAdopted { changed })
}

fn execute_activity(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: ActivityScanRequest,
) -> ExecutionOutcome {
    let unavailable = || reconciled(Some(LibraryStatusUpdate::ActivityUnavailable), None);
    let generation = match coordinator.current_generation() {
        Ok(generation) => generation,
        Err(error) => {
            tracing::warn!(error = %error, "activity observation could not read the generation");
            return unavailable();
        }
    };
    let result = coordinator.execute(LibraryCommand::ObserveActivity {
        generation,
        request: request.clone(),
    });
    observed_activity(result, request)
}

pub(crate) fn observed_activity(
    result: Result<CommandResult, CoordinatorError<SqliteLibraryBackendError>>,
    request: ActivityScanRequest,
) -> ExecutionOutcome {
    let unavailable = || reconciled(Some(LibraryStatusUpdate::ActivityUnavailable), None);
    match result {
        Ok(CommandResult::ActivityObserved {
            read_model,
            state_changed,
            pending_sources,
            ..
        }) => ExecutionOutcome::Maintenance(MaintenanceOutcome::Activity {
            read_model: state_changed
                .then(|| LibraryStatusUpdate::ActivityUpdated(Arc::new(read_model))),
            pending_sources,
        }),
        Ok(CommandResult::Stale | CommandResult::Cancelled)
        | Err(CoordinatorError::Admission(AdmissionError::StaleGeneration { .. })) => {
            ExecutionOutcome::Maintenance(MaintenanceOutcome::ActivitySuperseded(request))
        }
        Ok(_) => {
            tracing::warn!("activity observation returned an unexpected result");
            unavailable()
        }
        Err(error) => {
            tracing::warn!(error = %error, "activity observation is unavailable");
            unavailable()
        }
    }
}

/// Queues delivery to the other harnesses of each edit an observation took in from one, also when
/// what the observation returned was superseded: the edit is the Library's version by then.
fn deliver_adopted_edits(
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
    outcome: &mut ExecutionOutcome,
) {
    let Some(delivery) = HarnessReconciliationRequest::resources(scheduler.adopted_edits().take())
    else {
        return;
    };
    log_rejected_admission(
        scheduler.enqueue_harness_reconciliation_request(delivery),
        "adopted_edit_delivery",
    );
    if let ExecutionOutcome::Maintenance(MaintenanceOutcome::Reconciled {
        read_model: Some(LibraryStatusUpdate::Updated(read_model)),
        ..
    }) = outcome
    {
        // Not yet shared: the update was built just above.
        super::writes::leave_out_awaited_copies(scheduler, runtime, Arc::make_mut(read_model));
    }
}

fn execute_reconcile(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: ReconcileRequest,
) -> ExecutionOutcome {
    // A source-only pass observes the current indexed snapshot. Advancing the generation here
    // would needlessly make the first-page path wait for another indexed refresh.
    let generation = match if request.refresh {
        coordinator.request_refresh()
    } else {
        coordinator.current_generation()
    } {
        Ok(generation) => generation,
        Err(error) => {
            return reconciled(Some(LibraryStatusUpdate::Error(error.into())), None);
        }
    };
    let mut read_model = None;
    let mut source = None;
    // Whether a source observation completed, which reads the plugin records too.
    let mut sources_observed = false;
    if request.refresh {
        match coordinator.execute(LibraryCommand::Refresh { generation }) {
            Ok(CommandResult::Completed {
                read_model: updated,
                ..
            }) => read_model = Some(LibraryStatusUpdate::Updated(Arc::new(updated))),
            Ok(CommandResult::Stale | CommandResult::Cancelled)
            | Err(CoordinatorError::Admission(AdmissionError::StaleGeneration { .. })) => {
                return superseded_reconcile(&request);
            }
            Ok(_) => {
                read_model = Some(LibraryStatusUpdate::Error(RequestError::Unexpected {
                    detail: "library refresh returned an unexpected result".to_owned(),
                }));
            }
            Err(error) => {
                read_model = Some(LibraryStatusUpdate::Error(RequestError::from_coordinator(
                    &error,
                )));
            }
        }
    }
    if let Some(source_request) = request.sources {
        let retry_source = source_request.clone();
        match coordinator.execute(LibraryCommand::ObserveSources {
            generation,
            request: source_request,
        }) {
            Ok(CommandResult::SourceRefresh {
                read_model: updated,
                result,
                ..
            }) => {
                read_model = Some(LibraryStatusUpdate::Updated(Arc::new(updated)));
                source = Some(LibrarySourceUpdate::Updated(Arc::new(result)));
                sources_observed = true;
            }
            Ok(CommandResult::Stale | CommandResult::Cancelled)
            | Err(CoordinatorError::Admission(AdmissionError::StaleGeneration { .. })) => {
                return ExecutionOutcome::Maintenance(
                    MaintenanceOutcome::SourceObservationSuperseded(SupersededSources {
                        request: retry_source,
                        plugins: request.plugins,
                    }),
                );
            }
            Ok(_) => {
                source = Some(LibrarySourceUpdate::Error(RequestError::Unexpected {
                    detail: "native-source reconciliation returned an unexpected result".to_owned(),
                }));
            }
            Err(error) => {
                source = Some(LibrarySourceUpdate::Error(RequestError::from_coordinator(
                    &error,
                )));
            }
        }
    }
    // A completed source observation read the plugin records too. One that failed did not, so
    // the plugin observation still runs: deferred delivery never waits on a source scan.
    let mut plugin_failed = false;
    if request.plugins && !sources_observed {
        match coordinator.execute(LibraryCommand::ObservePlugins { generation }) {
            Ok(CommandResult::PluginsObserved { .. }) => {}
            Ok(CommandResult::Stale | CommandResult::Cancelled)
            | Err(CoordinatorError::Admission(AdmissionError::StaleGeneration { .. })) => {
                // The observation commits nothing until it completes; ask for it again.
                return ExecutionOutcome::Maintenance(
                    MaintenanceOutcome::PluginObservationSuperseded,
                );
            }
            Ok(_) => {
                tracing::warn!("plugin observation returned an unexpected result");
                plugin_failed = true;
            }
            Err(error) => {
                tracing::warn!(error = %error, "plugin observation is unavailable");
                plugin_failed = true;
            }
        }
    }
    ExecutionOutcome::Maintenance(MaintenanceOutcome::Reconciled {
        read_model,
        source,
        plugin_failed,
    })
}

pub(crate) fn superseded_reconcile(request: &ReconcileRequest) -> ExecutionOutcome {
    match (&request.sources, request.plugins) {
        (Some(source_request), plugins) => ExecutionOutcome::Maintenance(
            MaintenanceOutcome::SourceObservationSuperseded(SupersededSources {
                request: source_request.clone(),
                plugins,
            }),
        ),
        (None, true) => {
            ExecutionOutcome::Maintenance(MaintenanceOutcome::PluginObservationSuperseded)
        }
        (None, false) => ExecutionOutcome::Superseded,
    }
}

/// Reconciles every Resource again when a committed plugin observation changed what plugins
/// provide.
///
/// A newly enabled plugin's Targets stop receiving copies,
/// a disabled or removed one's get them again, and Targets that waited for the first
/// observation are decided. Settling any maintenance outcome calls this, so a change found by
/// an observation whose result was superseded is not lost. Returns whether the change can alter
/// what a list shows, so a host refreshes it: a first observation that finds no plugin only
/// decides the Targets that waited for it, and their delivery reports itself.
#[must_use]
pub(super) fn reconcile_after_plugin_change(scheduler: &LibraryScheduler) -> bool {
    if !scheduler.plugin_changes().take() {
        return false;
    }
    log_rejected_admission(
        scheduler.enqueue_all_harness_reconciliation(),
        "plugin_reconciliation",
    );
    scheduler.plugin_changes().take_lists()
}

/// Whether a list that showed the plugin inventory before the first observation must be shown
/// again, though nothing reconciles (see [`reconcile_after_plugin_change`]). Clears it.
#[must_use]
pub(super) fn plugin_display_changed(scheduler: &LibraryScheduler) -> bool {
    scheduler.plugin_changes().take_display()
}

pub(super) fn requeue_plugin_observation(scheduler: &LibraryScheduler) {
    log_rejected_admission(
        scheduler.enqueue_plugin_observation(),
        "plugin_observation_retry",
    );
}

pub(super) fn requeue_source_observation(
    scheduler: &LibraryScheduler,
    superseded: SupersededSources,
) {
    let SupersededSources { request, plugins } = superseded;
    log_rejected_admission(
        scheduler.enqueue_automatic_observation(false, Some(request), None),
        "source_observation_replay",
    );
    if plugins {
        requeue_plugin_observation(scheduler);
    }
}

/// The observation that takes in the edits `source` found still settling, and its wait.
///
/// It observes the edited copies' own paths once their quiet period is over
/// (`requeue_source_observation`). `None` when no edit settles.
#[must_use]
pub(super) fn settling_edits_observation(
    source: Option<&LibrarySourceUpdate>,
) -> Option<(SupersededSources, Duration)> {
    let Some(LibrarySourceUpdate::Updated(result)) = source else {
        return None;
    };
    let settling = result.settling_edits.as_ref()?;
    Some((
        SupersededSources {
            request: SourceRefreshRequest::dirty_roots(settling.paths.iter().cloned()),
            plugins: false,
        },
        settling.due_in,
    ))
}

pub const SOURCE_OBSERVATION_RETRY_MIN: Duration = Duration::from_millis(250);
pub const SOURCE_OBSERVATION_RETRY_MAX: Duration = Duration::from_secs(2);

/// How long to wait before re-admitting a superseded source observation.
///
/// 250 ms, doubling for each one superseded in a row up to 2 s, so a burst of writes (each
/// delivery fires the watcher) does not keep rescanning the harness folders. A completed
/// observation starts over ([`source_observation_completed`]).
#[must_use]
pub(super) fn source_observation_retry(scheduler: &LibraryScheduler) -> Duration {
    let superseded = scheduler.record_superseded_source_observation();
    SOURCE_OBSERVATION_RETRY_MIN
        .saturating_mul(1_u32 << superseded.saturating_sub(1).min(8))
        .min(SOURCE_OBSERVATION_RETRY_MAX)
}

pub(super) fn source_observation_completed(scheduler: &LibraryScheduler) {
    scheduler.reset_superseded_source_observations();
}

pub(super) fn continue_activity(
    scheduler: &LibraryScheduler,
    pending_sources: Vec<UsageSourceChange>,
) {
    if pending_sources.is_empty() {
        return;
    }
    requeue_activity(
        scheduler,
        ActivityScanRequest::dirty_sources(pending_sources),
    );
}

pub(super) fn requeue_activity(scheduler: &LibraryScheduler, request: ActivityScanRequest) {
    log_rejected_admission(
        scheduler.enqueue_automatic_observation(false, None, Some(request)),
        "activity_continuation",
    );
}
