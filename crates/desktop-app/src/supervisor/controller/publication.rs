//! Foreground publication of runtime outcomes into the process registry.
//!
//! `Publisher::publish` delivers each outcome to the registry's query store and subscribers, then
//! settles the scheduler follow-ups the runtime defines for it. Publication never waits; a
//! reconciliation retry is handed back to the lane task so the wait can race supervisor shutdown.

use super::ControllerLane;
use crate::library_queries::QueryReadAdmission;
use crate::supervisor::registry::LibraryRegistry;
use crate::supervisor::subscriber_delivery::{
    admit_initial_observation, deliver_page, deliver_read_model, deliver_resource, deliver_source,
    deliver_usage_history_read, deliver_usage_history_reading, invalidate_and_deliver,
    invalidate_context_queries, invalidate_mutation_queries, invalidate_prompt_queries,
    invalidate_resource_mutation_queries, invalidate_sources, publish_context_command,
    publish_prompt_command, recount_attention_after_delivery, settle_resource_change,
};
use async_channel::Sender;
use engine::ids::LibraryId;
use runtime::{
    execution::{
        ExecutionOutcome, answer,
        content::ContentOutcome,
        harness_reconciliation::{
            ReconciliationOutcome, continue_reconciliation, resume_after_automatic_failure,
        },
        maintenance::{MaintenanceOutcome, SupersededSources, continue_activity},
        reads::ReadOutcome,
        writes::{WriteOutcome, settle_command, settle_mutation},
    },
    outcomes::{
        LibraryMutationError, LibraryMutationFailureKind, LibraryMutationUpdate,
        LibrarySourceUpdate, LibraryStatusUpdate,
    },
    reconciliation_request::HarnessReconciliationRequest,
    scheduling::{LibraryScheduler, ResourceMutationId},
};
use std::{cell::RefCell, rc::Weak, sync::Arc, time::Duration};

pub(super) enum Publication {
    Delivered,
    /// The supervisor registry was dropped; the lane task must stop.
    RegistryGone,
    /// A transient reconciliation read failed; re-admit `request` after `delay`.
    RetryAfter {
        request: HarnessReconciliationRequest,
        delay: Duration,
    },
    /// Delivered, but a plugin observation failed; observe the plugins again after `delay`.
    PluginRetryAfter {
        delay: Duration,
    },
    /// Delivered, but plugin observations kept failing and the Library fell back to no plugin;
    /// observe the plugins again after `delay` without holding the lane.
    PluginFallbackRetryAfter {
        delay: Duration,
    },
    /// A source observation was superseded; observe the sources again after `delay`, which
    /// grows while observations keep being superseded.
    SourceRetryAfter {
        superseded: SupersededSources,
        delay: Duration,
    },
    /// Delivered, but edits to Kitling's copies are still settling; observe those copies again
    /// after `delay` without holding the lane, so each becomes one version once quiet.
    EditsSettleAfter {
        superseded: SupersededSources,
        delay: Duration,
    },
}

impl Publication {
    const fn unless_registry_gone(alive: bool) -> Self {
        if alive {
            Self::Delivered
        } else {
            Self::RegistryGone
        }
    }
}

/// Borrowed publication context for one job's outcome.
pub(super) struct Publisher<'a> {
    state: &'a Weak<RefCell<LibraryRegistry>>,
    library: &'a LibraryId,
    scheduler: &'a LibraryScheduler,
    /// The query admission the job's result settles, when it publishes through a query key.
    query: Option<&'a QueryReadAdmission>,
}

impl ControllerLane {
    pub(super) fn publisher<'a>(&'a self, query: Option<&'a QueryReadAdmission>) -> Publisher<'a> {
        Publisher {
            state: &self.state,
            library: &self.library,
            scheduler: self.runtime.scheduler(),
            query,
        }
    }
}

impl Publisher<'_> {
    pub(super) fn publish(&self, outcome: ExecutionOutcome) -> Publication {
        let publication = match outcome {
            ExecutionOutcome::Read(outcome) => self.publish_read(outcome),
            ExecutionOutcome::Content(outcome) => self.publish_content(outcome),
            ExecutionOutcome::Write(outcome) => self.publish_write(outcome),
            ExecutionOutcome::Maintenance(outcome) => self.publish_maintenance(outcome),
            ExecutionOutcome::Reconciliation(outcome) => self.publish_reconciliation(outcome),
            ExecutionOutcome::Superseded | ExecutionOutcome::Panicked => Publication::Delivered,
        };
        if !matches!(publication, Publication::RegistryGone) {
            tracing::debug!("work publication finished");
        }
        publication
    }

    /// Runs `publish` against the live registry. Returns `false` once the registry is gone.
    fn with_registry(&self, publish: impl FnOnce(&mut LibraryRegistry, &LibraryId)) -> bool {
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        publish(&mut state.borrow_mut(), self.library);
        true
    }

    fn publish_read(&self, outcome: ReadOutcome) -> Publication {
        let alive = match outcome {
            ReadOutcome::Page(update) => self.with_registry(|state, library| {
                if let Some(admission) = self.query {
                    deliver_page(state, library, admission, *update);
                }
            }),
            ReadOutcome::Resource(update) => self.with_registry(|state, library| {
                if let Some(admission) = self.query {
                    deliver_resource(state, library, admission, update);
                }
            }),
            ReadOutcome::Response(response) => {
                response.deliver();
                true
            }
        };
        Publication::unless_registry_gone(alive)
    }

    fn publish_content(&self, outcome: ContentOutcome) -> Publication {
        match outcome {
            ContentOutcome::PromptCommand(result) => {
                if let Some(admission) = self.query {
                    self.with_registry(|state, library| {
                        publish_prompt_command(state, library, admission, result);
                    });
                }
            }
            ContentOutcome::ContextCommand(result) => {
                if let Some(admission) = self.query {
                    self.with_registry(|state, library| {
                        publish_context_command(state, library, admission, result);
                    });
                }
            }
            ContentOutcome::PromptMutation {
                result_sender,
                result,
            } => {
                if result.is_ok() {
                    self.with_registry(invalidate_prompt_queries);
                }
                answer(result_sender, result);
            }
            ContentOutcome::ContextMutation {
                result_sender,
                result,
            } => {
                if result.is_ok() {
                    self.with_registry(invalidate_context_queries);
                }
                answer(result_sender, result);
            }
        }
        // Content publication never stops the lane, even when the registry is gone.
        Publication::Delivered
    }

    fn publish_write(&self, outcome: WriteOutcome) -> Publication {
        match outcome {
            WriteOutcome::Response(response) => {
                response.deliver();
                return Publication::Delivered;
            }
            WriteOutcome::Mutation {
                result_sender,
                update,
                journal_id,
                inline_delivery,
            } => self.publish_mutation(&result_sender, update, journal_id, inline_delivery),
            WriteOutcome::Command {
                responder,
                result,
                delivery,
                reconciliation,
            } => {
                if let Ok(engine::commands::CommandResult::Mutation {
                    read_model,
                    outcome,
                    ..
                }) = result.as_ref()
                {
                    self.with_registry(|state, library| {
                        let read_model = Arc::new(read_model.clone());
                        invalidate_and_deliver(state, library, Some(read_model), |registration| {
                            invalidate_mutation_queries(registration, outcome)
                        });
                    });
                }
                settle_command(self.scheduler, responder, result, delivery, reconciliation);
            }
        }
        // A commit whose delivery could not be queued leaves nothing for its status to wait on.
        self.with_registry(recount_attention_after_delivery);
        // Write publication never stops the lane, even when the registry is gone.
        Publication::Delivered
    }

    /// Settles the Resource journal, advances query fences, publishes the committed read model,
    /// then answers the submitter and queues the Harness reconciliation a commit implies.
    fn publish_mutation(
        &self,
        result_sender: &Sender<LibraryMutationUpdate>,
        update: LibraryMutationUpdate,
        journal_id: Option<ResourceMutationId>,
        inline_delivery: bool,
    ) {
        let _publication =
            crate::diagnostics::interval(crate::diagnostics::Milestone::MutationPublication);
        self.with_registry(|state, library| {
            // A settled Resource journal already advanced the query fences.
            if let Some(journal_id) = journal_id {
                settle_resource_change(state, library, journal_id, &update);
            }
            let journal_settled = journal_id.is_some();
            match &update {
                LibraryMutationUpdate::Completed {
                    read_model,
                    outcome,
                    ..
                } => {
                    let read_model = Arc::clone(read_model);
                    invalidate_and_deliver(state, library, Some(read_model), |registration| {
                        if journal_settled {
                            Vec::new()
                        } else {
                            invalidate_mutation_queries(registration, outcome)
                        }
                    });
                }
                // A rejected mutation applied no effect.
                LibraryMutationUpdate::Error(error)
                    if !journal_settled && error.kind() != LibraryMutationFailureKind::Rejected =>
                {
                    invalidate_and_deliver(
                        state,
                        library,
                        None,
                        invalidate_resource_mutation_queries,
                    );
                }
                LibraryMutationUpdate::Error(_) => {}
            }
        });
        settle_mutation(self.scheduler, result_sender, update, inline_delivery);
    }

    fn publish_maintenance(&self, outcome: MaintenanceOutcome) -> Publication {
        // Changed harness plugins change which Targets any Resource is provided to; the first
        // observation can also change what a list shown before it says, and plugins brought in
        // add sources and Resources. What the harnesses' plugins came to is read again with the
        // sources.
        let reconciled =
            runtime::execution::maintenance::reconcile_after_plugin_change(self.scheduler);
        let display_changed =
            runtime::execution::maintenance::plugin_display_changed(self.scheduler);
        let adopted = matches!(
            outcome,
            MaintenanceOutcome::PluginsAdopted { changed: true }
        );
        if (reconciled || display_changed || adopted)
            && !self.with_registry(|state, library| {
                invalidate_and_deliver(state, library, None, invalidate_resource_mutation_queries);
                invalidate_sources(state, library);
            })
        {
            return Publication::RegistryGone;
        }
        match outcome {
            MaintenanceOutcome::Reconciled {
                read_model,
                source,
                plugin_failed,
            } => {
                if source.is_some() {
                    runtime::execution::maintenance::source_observation_completed(self.scheduler);
                }
                let settling =
                    runtime::execution::maintenance::settling_edits_observation(source.as_ref());
                if !self.deliver_reconciled(read_model, source) {
                    return Publication::RegistryGone;
                }
                if !plugin_failed {
                    return settling.map_or(Publication::Delivered, |(superseded, delay)| {
                        Publication::EditsSettleAfter { superseded, delay }
                    });
                }
                if let Some(delay) = runtime::execution::maintenance::plugin_retry(self.scheduler) {
                    return Publication::PluginRetryAfter { delay };
                }
                runtime::execution::maintenance::plugin_fallback_retry(self.scheduler)
                    .map_or(Publication::Delivered, |delay| {
                        Publication::PluginFallbackRetryAfter { delay }
                    })
            }
            MaintenanceOutcome::Activity {
                read_model,
                pending_sources,
            } => {
                if !self.deliver_reconciled(read_model, None) {
                    return Publication::RegistryGone;
                }
                let still_to_read = pending_sources
                    .iter()
                    .map(|change| change.source.harness)
                    .collect::<Vec<_>>();
                let read_through = pending_sources.is_empty();
                continue_activity(self.scheduler, pending_sources);
                // Nothing left to read and no other scan waiting: verdicts resting on "no use
                // found" now hold. Until then, the windows hear which harnesses are still to go.
                let delivered = if read_through && self.scheduler.usage_history_settled() {
                    self.with_registry(deliver_usage_history_read)
                } else {
                    self.with_registry(|state, library| {
                        deliver_usage_history_reading(state, library, still_to_read);
                    })
                };
                if !delivered {
                    return Publication::RegistryGone;
                }
                Publication::Delivered
            }
            MaintenanceOutcome::SourceObservationSuperseded(superseded) => {
                Publication::SourceRetryAfter {
                    superseded,
                    delay: runtime::execution::maintenance::source_observation_retry(
                        self.scheduler,
                    ),
                }
            }
            MaintenanceOutcome::PluginObservationSuperseded => {
                runtime::execution::maintenance::requeue_plugin_observation(self.scheduler);
                Publication::Delivered
            }
            // Its delivery and any further run were admitted as it ran.
            MaintenanceOutcome::PluginsAdopted { .. } => Publication::Delivered,
        }
    }

    /// Publishes a read model and source result. The first indexed read model also releases the
    /// initial background observation. Returns `false` once the registry is gone.
    fn deliver_reconciled(
        &self,
        read_model: Option<LibraryStatusUpdate>,
        source: Option<LibrarySourceUpdate>,
    ) -> bool {
        let indexed_ready = matches!(&read_model, Some(LibraryStatusUpdate::Updated(_)));
        self.with_registry(|state, library| {
            if let Some(read_model) = read_model {
                deliver_read_model(state, library, read_model);
            }
            if let Some(source) = source {
                deliver_source(state, library, &source);
            }
            if indexed_ready && let Some(registration) = state.libraries.get(library) {
                registration.scheduler.mark_initial_indexed_ready();
                let _ = admit_initial_observation(state, library);
            }
        })
    }

    fn publish_reconciliation(&self, outcome: ReconciliationOutcome) -> Publication {
        let retry = matches!(outcome, ReconciliationOutcome::Retry { .. });
        let lane = outcome.lane();
        let publication = self.publish_reconciliation_outcome(outcome);
        // After any continuation is queued, so the pass ends (and logs its summary) only once
        // nothing of it remains. A retry is queued again after its delay and stays running.
        if !retry {
            self.scheduler.settle_harness_reconciliation(lane);
            // A pass that ended with a copy still not in sync makes a status that waited on it
            // stale.
            self.with_registry(recount_attention_after_delivery);
        }
        publication
    }

    fn publish_reconciliation_outcome(&self, outcome: ReconciliationOutcome) -> Publication {
        match outcome {
            ReconciliationOutcome::Step { next } => {
                if self.state.upgrade().is_none() {
                    return Publication::RegistryGone;
                }
                if let Some(next) = next {
                    continue_reconciliation(self.scheduler, next);
                }
                Publication::Delivered
            }
            ReconciliationOutcome::Retry { request, delay } => {
                Publication::RetryAfter { request, delay }
            }
            ReconciliationOutcome::AutomaticMutation {
                update,
                resume,
                target_id,
            } => match *update {
                LibraryMutationUpdate::Completed {
                    read_model,
                    outcome,
                    ..
                } => {
                    let published = self.with_registry(|state, library| {
                        invalidate_and_deliver(state, library, Some(read_model), |registration| {
                            invalidate_mutation_queries(registration, &outcome)
                        });
                    });
                    if !published {
                        return Publication::RegistryGone;
                    }
                    continue_reconciliation(
                        self.scheduler,
                        resume.after_automatic_target(target_id),
                    );
                    Publication::Delivered
                }
                LibraryMutationUpdate::Error(error) => {
                    self.publish_automatic_mutation_failure(&error);
                    continue_reconciliation(
                        self.scheduler,
                        resume_after_automatic_failure(&error, &resume, target_id),
                    );
                    Publication::Delivered
                }
            },
        }
    }

    fn publish_automatic_mutation_failure(&self, error: &LibraryMutationError) {
        if error.kind() != LibraryMutationFailureKind::Rejected {
            self.with_registry(|state, library| {
                invalidate_and_deliver(state, library, None, invalidate_resource_mutation_queries);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library_queries::{CachedQueryValue, LibraryQueryStore};
    use crate::supervisor::tests::{subscribed_delivery_registry, test_library};
    use engine::library_runtime::BackgroundLibraryMaintenance;
    use engine::queries::ResourcePageRequest;
    use engine::read_models::{LibraryStatusReadModel, ResourcePage};
    use runtime::scheduling::{LibraryExecutionClass, ScheduledLibraryWork};
    use std::{cell::RefCell, rc::Rc};

    /// A status that left a copy out of attention while its delivery was queued is read again
    /// once that delivery has ended, with the Resource list: a copy the delivery could
    /// not update must reach the menu bar and the list, though no install published a status.
    #[test]
    fn a_status_that_waited_on_delivery_is_read_again_once_the_delivery_ends() {
        let library = test_library();
        let (registry, _receiver) = subscribed_delivery_registry();
        let state = Rc::new(RefCell::new(registry));
        let scheduler = state.borrow().libraries[&library].scheduler.clone();
        let resource_page = ResourcePageRequest::new(0, 25, "", None);
        let list = LibraryQueryStore::resource_key(&resource_page);
        {
            let mut registry = state.borrow_mut();
            let queries = &mut registry
                .libraries
                .get_mut(&library)
                .unwrap_or_else(|| panic!("registration"))
                .queries;
            queries.publish_status(Arc::new(LibraryStatusReadModel {
                awaiting_delivery_count: 1,
                ..LibraryStatusReadModel::empty(library.clone())
            }));
            let admission = queries.admit_read(list.clone());
            assert!(queries.complete_read(
                &admission,
                Ok(CachedQueryValue::ResourcePage(Arc::new(
                    ResourcePage::empty(
                        library.clone(),
                        engine::ids::Generation::default(),
                        &resource_page,
                    )
                )))
            ));
        }
        let list_is_stale = || {
            state.borrow().libraries[&library]
                .queries
                .needs_revalidation(&list)
        };
        assert!(scheduler.enqueue_harness_reconciliation_request(
            HarnessReconciliationRequest::resource(crate::test_id("resource"))
        ));
        let Some(ScheduledLibraryWork::HarnessReconciliation(step)) =
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance)
        else {
            panic!("the delivery was not queued");
        };
        let weak = Rc::downgrade(&state);
        let publisher = Publisher {
            state: &weak,
            library: &library,
            scheduler: &scheduler,
            query: None,
        };

        // The pass goes on: the status still waits on it.
        let _ = publisher.publish(ExecutionOutcome::Reconciliation(
            ReconciliationOutcome::Step {
                next: Some(step.after_automatic_target("codex".to_owned())),
            },
        ));
        assert!(!list_is_stale());
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
            Some(ScheduledLibraryWork::HarnessReconciliation(_))
        ));

        // The pass ends with nothing else to deliver.
        let _ = publisher.publish(ExecutionOutcome::Reconciliation(
            ReconciliationOutcome::Step { next: None },
        ));
        assert!(list_is_stale(), "the Resource list is read again");
        assert!(
            matches!(
                scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
                Some(ScheduledLibraryWork::Maintenance(
                    BackgroundLibraryMaintenance::Reconcile(request)
                )) if request.refresh
            ),
            "the status is read again"
        );
    }

    /// A status that left nothing out waits on no delivery: a pass ending reads nothing again.
    #[test]
    fn a_status_that_waited_on_nothing_is_not_read_again_when_delivery_ends() {
        let library = test_library();
        let (registry, _receiver) = subscribed_delivery_registry();
        let state = Rc::new(RefCell::new(registry));
        let scheduler = state.borrow().libraries[&library].scheduler.clone();
        state
            .borrow_mut()
            .libraries
            .get_mut(&library)
            .unwrap_or_else(|| panic!("registration"))
            .queries
            .publish_status(Arc::new(LibraryStatusReadModel::empty(library.clone())));
        assert!(scheduler.enqueue_all_harness_reconciliation());
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_some()
        );
        let weak = Rc::downgrade(&state);
        let publisher = Publisher {
            state: &weak,
            library: &library,
            scheduler: &scheduler,
            query: None,
        };

        let _ = publisher.publish(ExecutionOutcome::Reconciliation(
            ReconciliationOutcome::Step { next: None },
        ));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
    }
}
