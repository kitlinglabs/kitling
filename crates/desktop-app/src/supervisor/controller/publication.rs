//! Foreground publication of runtime outcomes into the process registry.
//!
//! Publication never waits: work due later is handed back to the lane task, whose wait races
//! supervisor shutdown.

use super::ControllerLane;
use crate::library_queries::QueryReadAdmission;
use crate::supervisor::registry::LibraryRegistry;
use crate::supervisor::subscriber_delivery::{
    admit_initial_observation, deliver_page, deliver_read_model, deliver_resource, deliver_source,
    deliver_usage_history_read, deliver_usage_history_reading, invalidate_and_deliver,
    invalidate_context_queries, invalidate_mutation_queries, invalidate_prompt_queries,
    invalidate_resource_mutation_queries, invalidate_sources, publish_context_command,
    publish_prompt_command, recount_attention_after_delivery, settle_resource_change,
    show_taken_names_again,
};
use async_channel::Sender;
use engine::ids::LibraryId;
use runtime::{
    execution::{
        ExecutionOutcome, answer,
        content::ContentOutcome,
        harness_reconciliation::ReconciliationOutcome,
        maintenance::MaintenanceOutcome,
        reads::ReadOutcome,
        settle::{FollowUp, HostStay, settle_maintenance, settle_reconciliation},
        writes::{WriteOutcome, settle_command, settle_mutation},
    },
    outcomes::{
        LibraryMutationError, LibraryMutationFailureKind, LibraryMutationUpdate,
        LibrarySourceUpdate, LibraryStatusUpdate,
    },
    scheduling::{LibraryScheduler, ResourceMutationId},
};
use std::{cell::RefCell, rc::Weak, sync::Arc};

pub(super) enum Publication {
    /// Shown, with the work the lane task admits once its delays pass.
    Delivered(Vec<FollowUp>),
    RegistryGone,
}

impl Publication {
    const fn unless_registry_gone(alive: bool) -> Self {
        if alive {
            Self::Delivered(Vec::new())
        } else {
            Self::RegistryGone
        }
    }
}

pub(super) struct Publisher<'a> {
    state: &'a Weak<RefCell<LibraryRegistry>>,
    library: &'a LibraryId,
    scheduler: &'a LibraryScheduler,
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
            ExecutionOutcome::Superseded | ExecutionOutcome::Panicked => {
                Publication::Delivered(Vec::new())
            }
        };
        if !matches!(publication, Publication::RegistryGone) {
            tracing::debug!("work publication finished");
        }
        publication
    }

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
        Publication::Delivered(Vec::new())
    }

    fn publish_write(&self, outcome: WriteOutcome) -> Publication {
        match outcome {
            WriteOutcome::Response(response) => {
                response.deliver();
                return Publication::Delivered(Vec::new());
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
        Publication::Delivered(Vec::new())
    }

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
        let settled = settle_maintenance(self.scheduler, outcome, HostStay::WhileOpen);
        let alive = self.with_registry(|state, library| {
            if settled.lists_changed {
                invalidate_and_deliver(state, library, None, invalidate_resource_mutation_queries);
                invalidate_sources(state, library);
            }
            deliver_reconciled(state, library, settled.read_model, settled.source);
            if let Some(still_to_read) = settled.still_to_read {
                // Nothing left to read and no other scan waiting: verdicts resting on "no use
                // found" now hold. Until then, the windows hear which harnesses are still to go.
                if still_to_read.is_empty() && self.scheduler.usage_history_settled() {
                    deliver_usage_history_read(state, library);
                } else {
                    deliver_usage_history_reading(state, library, still_to_read);
                }
            }
        });
        if alive {
            Publication::Delivered(settled.follow_ups)
        } else {
            Publication::RegistryGone
        }
    }

    fn publish_reconciliation(&self, outcome: ReconciliationOutcome) -> Publication {
        let retry = matches!(outcome, ReconciliationOutcome::Retry { .. });
        let alive = match &outcome {
            ReconciliationOutcome::AutomaticMutation { update, .. } => {
                self.publish_automatic_mutation(update)
            }
            ReconciliationOutcome::Step { .. } | ReconciliationOutcome::Retry { .. } => {
                self.state.upgrade().is_some()
            }
        };
        let follow_up = settle_reconciliation(self.scheduler, outcome);
        if !alive {
            return Publication::RegistryGone;
        }
        if !retry {
            // A pass that ended with a copy still not in sync makes a status that waited on it
            // stale.
            self.with_registry(recount_attention_after_delivery);
        }
        if self.scheduler.taken_names().take_changed() {
            self.with_registry(show_taken_names_again);
        }
        Publication::Delivered(follow_up.into_iter().collect())
    }

    fn publish_automatic_mutation(&self, update: &LibraryMutationUpdate) -> bool {
        match update {
            LibraryMutationUpdate::Completed {
                read_model,
                outcome,
                ..
            } => self.with_registry(|state, library| {
                let read_model = Some(Arc::clone(read_model));
                invalidate_and_deliver(state, library, read_model, |registration| {
                    invalidate_mutation_queries(registration, outcome)
                });
            }),
            LibraryMutationUpdate::Error(error) => {
                self.publish_automatic_mutation_failure(error);
                self.state.upgrade().is_some()
            }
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

fn deliver_reconciled(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    read_model: Option<LibraryStatusUpdate>,
    source: Option<LibrarySourceUpdate>,
) {
    let indexed_ready = matches!(&read_model, Some(LibraryStatusUpdate::Updated(_)));
    if let Some(read_model) = read_model {
        deliver_read_model(state, library, read_model);
    }
    if let Some(source) = source {
        deliver_source(state, library, &source);
    }
    if indexed_ready {
        let _ = admit_initial_observation(state, library);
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
            assert_eq!(
                queries.complete_read(
                    &admission,
                    Ok(CachedQueryValue::ResourcePage(Arc::new(
                        ResourcePage::empty(
                            library.clone(),
                            engine::ids::Generation::default(),
                            &resource_page,
                        )
                    )))
                ),
                crate::query_state::ReadCompletion::Published
            );
        }
        let list_is_stale = || {
            state.borrow().libraries[&library].queries.phase(&list)
                == crate::query_state::QueryPhase::Stale
        };
        assert!(scheduler.enqueue_harness_reconciliation_request(
            runtime::reconciliation_request::HarnessReconciliationRequest::resource(
                crate::test_id("resource")
            )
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
