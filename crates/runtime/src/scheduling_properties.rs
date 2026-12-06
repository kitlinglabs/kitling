//! The scheduler against a model: any order of requests, turns and a close.

use std::collections::{BTreeSet, VecDeque};

use proptest::prelude::*;
use storage::test_support::test_id;

use super::*;

#[derive(Clone, Copy, Debug)]
enum UserWrite {
    Library,
    Prompt,
    Context,
}

#[derive(Clone, Debug)]
enum Step {
    User(UserWrite),
    Automatic,
    Reconcile(Pass),
    TakeWrite,
    TakeMaintenance,
    Close,
}

#[derive(Clone, Debug)]
enum Pass {
    All,
    Codex,
    One(u8),
    Selected(BTreeSet<u8>),
}

const RESOURCES: u8 = 4;

fn passes() -> impl Strategy<Value = Pass> {
    prop_oneof![
        1 => Just(Pass::All),
        1 => Just(Pass::Codex),
        4 => (0..RESOURCES).prop_map(Pass::One),
        4 => proptest::collection::btree_set(0..RESOURCES, 1..3).prop_map(Pass::Selected),
    ]
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let user = prop_oneof![
        Just(UserWrite::Library),
        Just(UserWrite::Prompt),
        Just(UserWrite::Context)
    ];
    // Too few to fill a lane, so every request before the close is admitted.
    proptest::collection::vec(
        prop_oneof![
            20 => user.prop_map(Step::User),
            8 => Just(Step::Automatic),
            15 => passes().prop_map(Step::Reconcile),
            20 => Just(Step::TakeWrite),
            8 => Just(Step::TakeMaintenance),
            1 => Just(Step::Close),
        ],
        0..MAX_PENDING_MUTATIONS,
    )
}

fn resource(index: u8) -> ResourceId {
    test_id::<ResourceId>(&format!("resource-{index}"))
}

impl Pass {
    fn request(&self) -> HarnessReconciliationRequest {
        match self {
            Self::All => HarnessReconciliationRequest::all_active(),
            Self::Codex => HarnessReconciliationRequest::harness(domain::harness::HarnessId::Codex),
            Self::One(index) => HarnessReconciliationRequest::resource(resource(*index)),
            Self::Selected(indexes) => HarnessReconciliationRequest::resources(
                indexes.iter().copied().map(resource).collect(),
            )
            .unwrap_or_else(|| panic!("an empty selection was generated")),
        }
    }

    fn done_by(&self, scope: &HarnessReconciliationScope) -> bool {
        match scope {
            HarnessReconciliationScope::AllActive => true,
            HarnessReconciliationScope::Harness(_) => matches!(self, Self::Codex),
            HarnessReconciliationScope::Resource(done) => {
                matches!(self, Self::One(index) if resource(*index) == *done)
            }
            HarnessReconciliationScope::SelectedResources(done) => match self {
                Self::One(index) => done.contains(&resource(*index)),
                Self::Selected(indexes) => {
                    indexes.iter().all(|index| done.contains(&resource(*index)))
                }
                Self::All | Self::Codex => false,
            },
        }
    }
}

/// A user's write of any kind, named `name`.
fn user_write(kind: UserWrite, name: String) -> MutationRequest {
    match kind {
        UserWrite::Library => MutationRequest::Library {
            mutation: LibraryMutation::ExportPortablePackage {
                destination: name.into(),
            },
            result_sender: async_channel::bounded(1).0,
            journal_id: None,
        },
        UserWrite::Prompt => MutationRequest::Prompt {
            mutation: PromptMutation::Create {
                input: domain::inputs::CreatePromptInput {
                    name,
                    description: String::new(),
                    content: "Body".into(),
                    content_format: domain::prompt_context::ContentFormat::Markdown,
                },
            },
            actor: Actor::app(),
            result_sender: engine::responder::channel().0,
        },
        UserWrite::Context => MutationRequest::Context {
            mutation: ContextMutation::CreateCollection {
                title: name,
                description: String::new(),
                project_id: None,
            },
            actor: Actor::app(),
            result_sender: engine::responder::channel().0,
        },
    }
}

/// The name a write was queued under.
fn written_name(work: &ScheduledLibraryWork) -> Option<String> {
    match work {
        ScheduledLibraryWork::AutomaticHarnessMutation(automatic) => {
            Some(automatic.target_id.clone())
        }
        ScheduledLibraryWork::SerializedWrite(SerializedLibraryWrite::Mutation(request)) => {
            match request {
                MutationRequest::Library {
                    mutation: LibraryMutation::ExportPortablePackage { destination },
                    ..
                } => Some(destination.display().to_string()),
                MutationRequest::Prompt {
                    mutation: PromptMutation::Create { input },
                    ..
                } => Some(input.name.clone()),
                MutationRequest::Context {
                    mutation: ContextMutation::CreateCollection { title, .. },
                    ..
                } => Some(title.clone()),
                _ => None,
            }
        }
        _ => None,
    }
}

/// What is waiting, as the callers see it.
#[derive(Default)]
struct Model {
    user: VecDeque<String>,
    automatic: VecDeque<String>,
    user_turns_in_a_row: usize,
    /// Passes asked for that no pass taken since covers.
    owed: Vec<Pass>,
    closed: bool,
}

impl Model {
    /// User writes go first, but a waiting automatic one takes the turn after four in a row.
    fn next_write(&mut self) -> Option<String> {
        let automatic_turn = self.user.is_empty()
            || self.user_turns_in_a_row >= pending::MAX_CONSECUTIVE_PRIMARY_TURNS;
        if automatic_turn && let Some(name) = self.automatic.pop_front() {
            self.user_turns_in_a_row = 0;
            return Some(name);
        }
        let name = self.user.pop_front()?;
        self.user_turns_in_a_row += 1;
        Some(name)
    }
}

proptest! {
    /// Each lane hands out its requests in order, each once; every pass asked for is done by a
    /// later one and no pass is done for nothing; and a closed scheduler takes and gives nothing.
    #[test]
    fn the_scheduler_serves_every_request_in_order(steps in steps()) {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        let mut model = Model::default();
        for (index, step) in steps.into_iter().enumerate() {
            match step {
                Step::User(kind) => {
                    let name = format!("user-{index}");
                    let admitted = scheduler.enqueue_mutation(user_write(kind, name.clone()));
                    prop_assert_eq!(admitted, !model.closed);
                    model.user.push_back(name);
                }
                Step::Automatic => {
                    let name = format!("automatic-{index}");
                    let admitted = scheduler.enqueue_automatic_harness_mutation(
                        LibraryMutation::ExportPortablePackage { destination: "install".into() },
                        HarnessReconciliationRequest::all_active(),
                        name.clone(),
                    );
                    prop_assert_eq!(admitted, !model.closed);
                    model.automatic.push_back(name);
                }
                Step::Reconcile(pass) => {
                    let admitted =
                        scheduler.enqueue_harness_reconciliation_request(pass.request());
                    prop_assert_eq!(admitted, !model.closed);
                    model.owed.push(pass);
                }
                Step::TakeWrite => {
                    let taken = scheduler
                        .take_next_scheduled(LibraryExecutionClass::SerializedWrite);
                    let expected = if model.closed { None } else { model.next_write() };
                    prop_assert_eq!(taken.as_ref().and_then(written_name), expected);
                }
                Step::TakeMaintenance => take_pass(&scheduler, &mut model)?,
                Step::Close => {
                    scheduler.close();
                    model.closed = true;
                }
            }
        }
        while !model.closed && !model.owed.is_empty() {
            take_pass(&scheduler, &mut model)?;
        }
        prop_assert!(
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance).is_none(),
            "a pass was left that nobody is owed"
        );
    }
}

fn take_pass(scheduler: &LibraryScheduler, model: &mut Model) -> Result<(), TestCaseError> {
    let taken = scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance);
    if model.closed || model.owed.is_empty() {
        prop_assert!(taken.is_none());
        return Ok(());
    }
    let Some(ScheduledLibraryWork::HarnessReconciliation(request)) = taken else {
        return Err(TestCaseError::fail("a pass asked for was lost"));
    };
    let owed = model.owed.len();
    model.owed.retain(|pass| !pass.done_by(&request.scope));
    prop_assert!(model.owed.len() < owed, "a pass was done for nothing");
    Ok(())
}
