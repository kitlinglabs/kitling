//! Requests waiting for the user (tools an agent's change asked for, proposed sources,
//! command-line trust requests) and the changes agents applied.
//!
//! Request writes arrive through the
//! CLI host, outside the write FIFO, so the host's draft observer wakes every window watching the
//! Library; its agent change observer feeds [`SupervisorHandle::watch_agent_changes`].
//!
//! The daily
//! pass's automatic updates reach windows through [`SupervisorHandle::watch_applied_updates`].

use super::{LibraryRequestHandle, SupervisorHandle, SupervisorRequestError};
use async_channel::{Receiver, Sender};
use domain::content_proposal::ContentProposal;
use engine::ids::LibraryId;
use engine::{
    commands::{CommandResult, LibraryCommand},
    contexts::{ContextCommand, ContextCommandResult},
    operation::Actor,
    queries::MAX_RESOURCE_DRAFT_PAGE_SIZE,
};
use gpui::{App, AppContext as _, Task};
use runtime::errors::CommandFailure;
use runtime::library::LibraryRuntime;
use runtime::outcomes::AgentChange;
use std::rc::Weak;
use std::{cell::RefCell, sync::Arc};

/// Id prefix of the drafts the app's own editors autosave.
pub const APP_DRAFT_ID_PREFIX: &str = "draft:";

/// The requests waiting for the user.
#[derive(Clone, Debug, Default)]
pub struct Proposals {
    pub content: Vec<ContentProposal>,
}

/// Most agent changes one subscriber may have unread; later ones are dropped for it.
const MAX_UNREAD_AGENT_CHANGES: usize = 32;

/// Per-registration proposal plumbing: the runtime to read drafts from, the windows to wake, and
/// the subscribers to agent changes.
pub(super) struct ProposalSource {
    runtime: Arc<LibraryRuntime>,
    watchers: Vec<Sender<()>>,
    agent_change_watchers: Vec<Sender<AgentChange>>,
    applied_update_watchers: Vec<Sender<Vec<super::sources::AppliedUpdate>>>,
    /// Woken whenever the Library's status is published or its sources changed, for app-level
    /// models that follow the Library without a window (`crate::eval_runs`).
    change_watchers: Vec<Sender<()>>,
    _forward: Task<()>,
    _forward_agent_changes: Task<()>,
}

/// The observers a registered Library's CLI host calls: after a draft or proposal write, and
/// after an agent's change applied.
pub(super) struct HostObservers<D, A> {
    pub(super) drafts: D,
    pub(super) agent_changes: A,
}

impl ProposalSource {
    /// Returns the source and the observers the CLI host calls.
    pub(super) fn new(
        cx: &App,
        state: Weak<RefCell<super::registry::LibraryRegistry>>,
        library: LibraryId,
        runtime: Arc<LibraryRuntime>,
    ) -> (
        Self,
        HostObservers<
            impl Fn() + Send + Sync + 'static,
            impl Fn(&AgentChange) + Send + Sync + 'static,
        >,
    ) {
        let (wake, wakes) = async_channel::bounded::<()>(1);
        let forward = {
            let state = state.clone();
            let library = library.clone();
            cx.spawn(async move |_| {
                while wakes.recv().await.is_ok() {
                    let Some(state) = state.upgrade() else {
                        return;
                    };
                    notify_watchers(&mut state.borrow_mut(), &library);
                }
            })
        };
        // The host calls its observer off the foreground; changes cross to it here, where each
        // goes to every subscriber and wakes the proposal watchers (a change may leave tools
        // waiting on its Resource).
        let (report, reports) = async_channel::unbounded::<AgentChange>();
        let forward_agent_changes = cx.spawn(async move |_| {
            while let Ok(change) = reports.recv().await {
                let Some(state) = state.upgrade() else {
                    return;
                };
                let mut state = state.borrow_mut();
                if let Some(source) = state
                    .libraries
                    .get_mut(&library)
                    .and_then(|registration| registration.proposals.as_mut())
                {
                    source.agent_change_watchers.retain(|watcher| {
                        let _ = watcher.try_send(change.clone());
                        !watcher.is_closed()
                    });
                }
                notify_watchers(&mut state, &library);
            }
        });
        let source = Self {
            runtime,
            watchers: Vec::new(),
            agent_change_watchers: Vec::new(),
            applied_update_watchers: Vec::new(),
            change_watchers: Vec::new(),
            _forward: forward,
            _forward_agent_changes: forward_agent_changes,
        };
        (
            source,
            HostObservers {
                drafts: move || {
                    let _ = wake.try_send(());
                },
                agent_changes: move |change: &AgentChange| {
                    let _ = report.try_send(change.clone());
                },
            },
        )
    }
}

/// Reads the sources of `library` again in every window, after they or their checks changed
/// outside a commit (the daily update check, an update check's record), and wakes the models
/// following the Library.
pub(super) fn sources_changed(state: &mut super::registry::LibraryRegistry, library: &LibraryId) {
    super::subscriber_delivery::invalidate_sources(state, library);
    library_changed(state, library);
}

/// Wakes the models following `library`'s changes; a full channel already holds a wake-up.
pub(super) fn library_changed(state: &mut super::registry::LibraryRegistry, library: &LibraryId) {
    if let Some(source) = state
        .libraries
        .get_mut(library)
        .and_then(|registration| registration.proposals.as_mut())
    {
        source.change_watchers.retain(|watcher| {
            let _ = watcher.try_send(());
            !watcher.is_closed()
        });
    }
}

/// Tells every window watching `library` which skills the daily pass updated on its own.
pub(super) fn updates_applied(
    state: &mut super::registry::LibraryRegistry,
    library: &LibraryId,
    applied: &[super::sources::AppliedUpdate],
) {
    if applied.is_empty() {
        return;
    }
    if let Some(source) = state
        .libraries
        .get_mut(library)
        .and_then(|registration| registration.proposals.as_mut())
    {
        source.applied_update_watchers.retain(|watcher| {
            let _ = watcher.try_send(applied.to_vec());
            !watcher.is_closed()
        });
    }
}

fn notify_watchers(state: &mut super::registry::LibraryRegistry, library: &LibraryId) {
    if let Some(source) = state
        .libraries
        .get_mut(library)
        .and_then(|registration| registration.proposals.as_mut())
    {
        // A full channel already holds a pending wake-up; closed ones belong to gone windows.
        source.watchers.retain(|watcher| {
            let _ = watcher.try_send(());
            !watcher.is_closed()
        });
    }
}

/// A registered Library's runtime for one-off reads beside the query store, with the read
/// faults a verify scenario injects into them ([`crate::verify_faults`]). Taken on the
/// foreground, it carries everything [`execute_direct`] needs off it.
pub(super) struct DirectReads {
    runtime: Arc<LibraryRuntime>,
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    faults: Option<crate::verify_faults::VerifyFaults>,
}

/// Runs one command at the runtime's current generation, as the app, outside the query store.
/// The failure keeps its class, so a caller can tell a busy Library from a broken one.
///
/// Every direct read of the desktop goes through here, so it is where a verify scenario's read
/// faults apply: a faulted read answers busy or fails without running, or never answers.
pub(super) async fn execute_direct(
    reads: &DirectReads,
    command: impl FnOnce(engine::ids::Generation) -> LibraryCommand,
) -> Result<CommandResult, CommandFailure> {
    let generation = reads.runtime.coordinator().current_generation()?;
    let command = command(generation);
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    if let Some(answer) = reads
        .faults
        .as_ref()
        .and_then(|faults| faults.answer(command.execution_descriptor().1))
    {
        return Err(answer.failure().await);
    }
    reads.runtime.execute_direct(command, Actor::app())
}

impl SupervisorHandle {
    /// What [`execute_direct`] needs to read the registered Library off the foreground; `None`
    /// when it is not registered.
    pub(super) fn direct_reads(&self, library: &LibraryId, cx: &App) -> Option<DirectReads> {
        #[cfg(not(any(test, feature = "test-support", feature = "verify")))]
        let _ = cx;
        Some(DirectReads {
            runtime: self.registered_runtime(library)?,
            #[cfg(any(test, feature = "test-support", feature = "verify"))]
            faults: crate::verify_faults::VerifyFaults::current(cx),
        })
    }

    /// The registered Library's runtime, for one-off reads beside the query store.
    pub(super) fn registered_runtime(&self, library: &LibraryId) -> Option<Arc<LibraryRuntime>> {
        self.state
            .borrow()
            .libraries
            .get(library)
            .map(|registration| Arc::clone(&registration.runtime))
    }

    /// A wake-up whenever the Library's proposals may have changed; `None` when unregistered.
    #[must_use]
    pub fn watch_proposals(&self, library: &LibraryId) -> Option<Receiver<()>> {
        let mut state = self.state.borrow_mut();
        let source = state.libraries.get_mut(library)?.proposals.as_mut()?;
        let (watcher, changes) = async_channel::bounded(1);
        source.watchers.push(watcher);
        Some(changes)
    }

    /// Every change an agent applies to one of the Library's Resources from now on, with the
    /// version before it, so a window can say "Claude changed <name>" and offer Undo (restore
    /// `previous_revision_id`). `None` when unregistered.
    #[must_use]
    pub fn watch_agent_changes(&self, library: &LibraryId) -> Option<Receiver<AgentChange>> {
        let mut state = self.state.borrow_mut();
        let source = state.libraries.get_mut(library)?.proposals.as_mut()?;
        let (watcher, changes) = async_channel::bounded(MAX_UNREAD_AGENT_CHANGES);
        source.agent_change_watchers.push(watcher);
        Some(changes)
    }

    /// Every batch of skills the daily pass updates on its own from now on (Update
    /// automatically), each with the version it had just before, so a window can say "<name>
    /// updated from <source>" and offer Undo. `None` when unregistered.
    #[must_use]
    pub fn watch_applied_updates(
        &self,
        library: &LibraryId,
    ) -> Option<Receiver<Vec<super::sources::AppliedUpdate>>> {
        let mut state = self.state.borrow_mut();
        let source = state.libraries.get_mut(library)?.proposals.as_mut()?;
        let (watcher, batches) = async_channel::bounded(MAX_UNREAD_AGENT_CHANGES);
        source.applied_update_watchers.push(watcher);
        Some(batches)
    }

    /// A wake-up whenever the Library's status is published or its sources changed; it closes
    /// when the Library is no longer registered. `None` when unregistered.
    #[must_use]
    pub fn watch_library_changes(&self, library: &LibraryId) -> Option<Receiver<()>> {
        let mut state = self.state.borrow_mut();
        let source = state.libraries.get_mut(library)?.proposals.as_mut()?;
        let (watcher, changes) = async_channel::bounded(1);
        source.change_watchers.push(watcher);
        Some(changes)
    }

    /// Wakes the Library's proposal watchers, e.g. after the app accepted or discarded one.
    pub fn proposals_changed(&self, library: &LibraryId) {
        notify_watchers(&mut self.state.borrow_mut(), library);
    }

    /// Reads the Library's requests waiting for the user (tools an agent asked for, proposed
    /// sources, command-line trust requests), newest first, off the foreground.
    pub fn read_proposals(
        &self,
        library: &LibraryId,
        cx: &App,
    ) -> Task<Result<Proposals, SupervisorRequestError>> {
        let runtime = self
            .state
            .borrow()
            .libraries
            .get(library)
            .and_then(|registration| registration.proposals.as_ref())
            .map(|source| Arc::clone(&source.runtime));
        let Some(runtime) = runtime else {
            return Task::ready(Ok(Proposals::default()));
        };
        cx.background_spawn(async move {
            match runtime.read_contexts(ContextCommand::ReadProposals {
                limit: MAX_RESOURCE_DRAFT_PAGE_SIZE,
            }) {
                Ok(ContextCommandResult::Proposals(content)) => Ok(Proposals { content }),
                Ok(_) => Err(SupervisorRequestError::Mismatched("a proposal list")),
                Err(error) => Err(SupervisorRequestError::Failed(error.to_string())),
            }
        })
    }
}

impl LibraryRequestHandle {
    /// See [`SupervisorHandle::proposals_changed`].
    pub fn proposals_changed(&self) {
        self.handle.proposals_changed(&self.library);
    }
}
