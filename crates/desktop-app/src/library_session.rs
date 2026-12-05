use async_channel::Receiver;

use crate::library_queries::{LibraryQueryKey, LibraryQueryStore};
use crate::query_state::QuerySnapshot;
use crate::supervisor::subscriber_mailbox::SubscriberMailboxReceiver;
use crate::supervisor::{LibraryRegistrationHandle, LibrarySubscription};
use engine::mutations::LibraryMutation;
use runtime::errors::SupervisorError;
use runtime::outcomes::LibraryMutationUpdate;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LibrarySessionEpoch(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LibraryOperationAdmission {
    library: u64,
}

pub struct AdmittedLibraryMutation {
    admission: LibraryOperationAdmission,
    receiver: Receiver<LibraryMutationUpdate>,
}

impl AdmittedLibraryMutation {
    #[must_use]
    pub fn into_parts(self) -> (LibraryOperationAdmission, Receiver<LibraryMutationUpdate>) {
        (self.admission, self.receiver)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryMutationSubmissionError {
    LibraryUnavailable,
    LibraryBusy,
}

/// A window's claim on one subscription: its epoch and the mailbox delivered to the window.
///
/// The process supervisor keeps the sending side and owns the watcher/controller. A window only
/// owns this receiver; `LibraryRoute` owns the one GPUI task draining it, so cancellation and
/// reset ordering stay explicit.
pub struct LibrarySubscriptionLease {
    epoch: LibrarySessionEpoch,
    mailbox: SubscriberMailboxReceiver,
}

impl LibrarySubscriptionLease {
    #[must_use]
    pub const fn epoch(&self) -> LibrarySessionEpoch {
        self.epoch
    }

    #[must_use]
    pub fn mailbox(self) -> SubscriberMailboxReceiver {
        self.mailbox
    }
}

pub const DEBOUNCE_DELAY: std::time::Duration = std::time::Duration::from_millis(300);
pub const MUTATION_RECHECK_DELAY: std::time::Duration = std::time::Duration::from_millis(300);
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryWatchStatus {
    Starting,
    WaitingForLibrary,
    Watching,
    /// A refresh is waiting to run or running.
    Pending,
    Error(LibraryWatchStatusError),
}

/// Why automatic Library refresh is not running. Presentation decides the copy; the underlying
/// supervisor failure is logged where it is observed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryWatchStatusError {
    /// The window has no Library path to watch.
    MissingLibraryPath,
    /// The supervisor could not register the Library for change checking.
    RegistrationFailed,
    /// A Library refresh failed; the last good snapshot is kept.
    RefreshFailed,
    /// The Library stopped serving after an internal error; only quitting and reopening helps.
    Unusable,
}

/// Where the window's open of its Library stands.
///
/// The error page, the startup progress, the
/// data-error banner and what Refresh does all derive from it, and every registration result
/// moves it ([`Self::registration_failed`] or [`Self::attached`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryOpen(OpenPhase);

#[derive(Clone, Debug, Eq, PartialEq)]
enum OpenPhase {
    /// No Library folder is chosen.
    NoLibrary,
    /// A folder is chosen and no registration has started: at startup, or after a switch until
    /// the new Library opens.
    Closed,
    /// A registration is in flight.
    Registering,
    /// The registration failed. A blocking failure ([`blocks_the_library`]) shows the Library
    /// error page; any other shows the refresh banner. Refresh registers again either way.
    Failed(SupervisorError),
    /// Attached, before the first Resource page.
    AwaitingFirstPage,
    /// Attached and showing the Library. [`LibraryWatchStatus`] says whether it is watching,
    /// waiting to refresh, refreshing, or failed to refresh.
    Attached,
    /// The Library stopped serving after an internal error (`RequestError::Unusable`). A refresh
    /// can only fail the same way, so nothing reloads it.
    Unusable,
}

/// What Refresh does for a [`LibraryOpen`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReloadAction {
    /// Register the Library again: no registration is attached.
    Register,
    /// Refresh the attached registration.
    Refresh,
    /// Nothing can help (no folder, or an unusable Library).
    Nothing,
}

/// Why the Library error page shows in place of the Library. Presentation decides the copy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryErrorCause<'a> {
    /// No Library folder is chosen.
    NoLibrary,
    /// The Library could not be opened, owned or watched.
    Registration(&'a SupervisorError),
}

/// Whether a registration failure keeps the Library from showing at all.
///
/// It cannot be opened, owned or watched, a newer Kitling has used it, or it sits in a synced
/// folder. Registration is the only open, so such a Library shows the error page.
#[must_use]
pub const fn blocks_the_library(error: &SupervisorError) -> bool {
    matches!(
        error,
        SupervisorError::LibraryUnavailable(_)
            | SupervisorError::LibraryInUse(_)
            | SupervisorError::NewerLibrary(_)
            | SupervisorError::SyncedFolder(_)
            | SupervisorError::CopiedLibrary { .. }
            | SupervisorError::WatchUnavailable(_)
    )
}

impl Default for LibraryOpen {
    fn default() -> Self {
        Self(OpenPhase::Closed)
    }
}

impl LibraryOpen {
    /// No Library folder is chosen.
    #[must_use]
    pub const fn no_library() -> Self {
        Self(OpenPhase::NoLibrary)
    }

    /// The window let go of its Library; the next one has not started opening.
    pub fn close(&mut self) {
        self.0 = OpenPhase::Closed;
    }

    /// A registration started: whatever came before it ends.
    pub fn begin_registration(&mut self) {
        self.0 = OpenPhase::Registering;
    }

    /// The registration failed with `error`. Only an open while registering fails.
    pub fn registration_failed(&mut self, error: SupervisorError) {
        if self.0 == OpenPhase::Registering {
            self.0 = OpenPhase::Failed(error);
        }
    }

    /// A registration attached.
    pub fn attached(&mut self) {
        self.0 = OpenPhase::AwaitingFirstPage;
    }

    /// The attached Library showed its first Resource page.
    pub fn first_page_received(&mut self) {
        if self.0 == OpenPhase::AwaitingFirstPage {
            self.0 = OpenPhase::Attached;
        }
    }

    /// The Library stopped serving after an internal error. Only a new registration leaves this.
    pub fn unusable(&mut self) {
        self.0 = OpenPhase::Unusable;
    }

    /// Why the Library error page shows in place of the Library: no folder, or a blocking
    /// registration failure.
    #[must_use]
    pub const fn error_page(&self) -> Option<LibraryErrorCause<'_>> {
        match &self.0 {
            OpenPhase::NoLibrary => Some(LibraryErrorCause::NoLibrary),
            OpenPhase::Failed(error) if blocks_the_library(error) => {
                Some(LibraryErrorCause::Registration(error))
            }
            _ => None,
        }
    }

    /// Whether the Library is still opening: about to register, registering, or attached
    /// before its first page.
    #[must_use]
    pub const fn is_opening(&self) -> bool {
        matches!(
            self.0,
            OpenPhase::Closed | OpenPhase::Registering | OpenPhase::AwaitingFirstPage
        )
    }

    /// Whether the attached Library has shown its first Resource page.
    #[must_use]
    pub const fn has_first_page(&self) -> bool {
        matches!(self.0, OpenPhase::Attached | OpenPhase::Unusable)
    }

    /// Whether a registration is in flight and has not answered yet.
    #[must_use]
    pub const fn is_registering(&self) -> bool {
        matches!(self.0, OpenPhase::Registering)
    }

    /// Whether the last registration failed.
    #[must_use]
    pub const fn registration_has_failed(&self) -> bool {
        matches!(self.0, OpenPhase::Failed(_))
    }

    #[must_use]
    pub const fn is_unusable(&self) -> bool {
        matches!(self.0, OpenPhase::Unusable)
    }

    #[must_use]
    pub const fn reload_action(&self) -> ReloadAction {
        match self.0 {
            OpenPhase::NoLibrary | OpenPhase::Unusable => ReloadAction::Nothing,
            OpenPhase::Closed | OpenPhase::Failed(_) => ReloadAction::Register,
            OpenPhase::Registering | OpenPhase::AwaitingFirstPage | OpenPhase::Attached => {
                ReloadAction::Refresh
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RefreshGeneration(u64);

impl RefreshGeneration {
    pub const fn start(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(1);
        self.0
    }

    #[must_use]
    pub const fn is_current(self, generation: u64) -> bool {
        self.0 == generation
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshGate {
    Stale,
    WaitForMutation,
    Ready,
}

#[must_use]
pub const fn refresh_gate(
    current: RefreshGeneration,
    generation: u64,
    mutation_busy: bool,
) -> RefreshGate {
    if !current.is_current(generation) {
        RefreshGate::Stale
    } else if mutation_busy {
        RefreshGate::WaitForMutation
    } else {
        RefreshGate::Ready
    }
}

pub struct LibrarySession {
    status: LibraryWatchStatus,
    open: LibraryOpen,
    generation: RefreshGeneration,
    epoch: LibrarySessionEpoch,
    /// Counts switches to another Library. Re-opening the same Library moves only the epoch.
    library: u64,
    subscription: Option<LibrarySubscription>,
    process_registration: Option<LibraryRegistrationHandle>,
    /// The Resource page query the Library route shows.
    resource_query: Option<LibraryQueryKey>,
    /// The Resource whose detail the window shows.
    resource_detail: Option<domain::identifiers::ResourceId>,
}

impl Default for LibrarySession {
    fn default() -> Self {
        Self {
            status: LibraryWatchStatus::Starting,
            open: LibraryOpen::default(),
            generation: RefreshGeneration::default(),
            epoch: LibrarySessionEpoch(0),
            library: 0,
            subscription: None,
            process_registration: None,
            resource_query: None,
            resource_detail: None,
        }
    }
}

impl LibrarySession {
    /// Attaches one process-owned Library subscription to this window.
    ///
    /// The previous receiver lease is dropped before the new subscription is exposed. The
    /// returned epoch must accompany the receive task spawned for its mailbox.
    pub fn attach_subscription(
        &mut self,
        subscription: LibrarySubscription,
    ) -> LibrarySubscriptionLease {
        let registration = subscription.registration_handle();
        if self
            .process_registration
            .as_ref()
            .is_some_and(|current| current.library() != registration.library())
            && let Some(current) = self.process_registration.take()
        {
            current.unregister();
        }
        self.detach_subscription();
        self.open.attached();
        let epoch = self.next_epoch();
        let mailbox = subscription.mailbox();
        self.process_registration.get_or_insert(registration);
        self.subscription = Some(subscription);
        LibrarySubscriptionLease { epoch, mailbox }
    }

    /// Detaches this window while leaving the process-owned Library registration alive.
    pub fn detach_window(&mut self) {
        self.detach_subscription();
        self.next_epoch();
    }

    /// Stops the process-owned registration when the window changes libraries.
    pub fn switch_library(&mut self) {
        self.detach_subscription();
        if let Some(registration) = self.process_registration.take() {
            registration.unregister();
        }
        self.library = self.library.wrapping_add(1);
        self.reset_for_library();
    }

    /// Resets this window's Library epoch while retaining process ownership decisions with the
    /// caller. The current window subscription, if any, is dropped without unregistering it.
    pub fn reset_for_library(&mut self) {
        self.detach_subscription();
        self.status = LibraryWatchStatus::Starting;
        self.open.close();
        self.next_epoch();
        self.generation.start();
    }

    /// Records the Resource page the window shows, here and with the supervisor: a change to
    /// Resources settles once that page was read again after it.
    pub fn bind_resource_query(&mut self, request: &engine::queries::ResourcePageRequest) {
        let key = LibraryQueryStore::resource_key(request);
        if let Some(subscription) = self.subscription.as_ref() {
            subscription.show_resource_page(key.clone());
        }
        self.resource_query = Some(key);
    }

    /// The retained page for `request` when it is the query the route shows.
    #[must_use]
    pub fn resource_collection_snapshot(
        &self,
        request: &engine::queries::ResourcePageRequest,
    ) -> Option<QuerySnapshot<std::sync::Arc<engine::read_models::ResourcePage>>> {
        let key = self.resource_query.as_ref()?;
        if key != &LibraryQueryStore::resource_key(request) {
            return None;
        }
        self.subscription
            .as_ref()?
            .request_handle()
            .snapshot::<engine::read_models::ResourcePage>(key)
    }

    pub fn bind_resource_detail_query(&mut self, resource_id: &domain::identifiers::ResourceId) {
        if let Some(subscription) = self.subscription.as_ref() {
            subscription.show_resource_detail(resource_id.clone());
            self.resource_detail = Some(resource_id.clone());
        }
    }

    /// The retained detail of the Resource the window shows.
    #[must_use]
    pub fn resource_detail_snapshot(
        &self,
    ) -> Option<QuerySnapshot<std::sync::Arc<engine::read_models::ResourceDetail>>> {
        self.subscription
            .as_ref()?
            .resource_detail_snapshot(self.resource_detail.as_ref()?)
    }

    #[must_use]
    pub const fn subscription(&self) -> Option<&LibrarySubscription> {
        self.subscription.as_ref()
    }

    #[must_use]
    pub const fn current_epoch(&self) -> LibrarySessionEpoch {
        self.epoch
    }

    #[must_use]
    pub const fn begin_operation(&self) -> LibraryOperationAdmission {
        LibraryOperationAdmission {
            library: self.library,
        }
    }

    /// Whether the window is still on the Library `operation` was admitted in, however often it
    /// re-opened since. A re-open resets nothing, so an answer that alone ends a phase applies.
    #[must_use]
    pub const fn same_library(&self, operation: LibraryOperationAdmission) -> bool {
        self.library == operation.library
    }

    /// Admits `mutation` to the Library's write lane.
    ///
    /// # Errors
    ///
    /// Returns why the mutation was not admitted.
    pub fn submit_mutation(
        &self,
        mutation: LibraryMutation,
    ) -> Result<AdmittedLibraryMutation, LibraryMutationSubmissionError> {
        let subscription = self
            .subscription
            .as_ref()
            .ok_or(LibraryMutationSubmissionError::LibraryUnavailable)?;
        let receiver = subscription
            .submit_mutation(mutation)
            .ok_or(LibraryMutationSubmissionError::LibraryBusy)?;
        Ok(AdmittedLibraryMutation {
            admission: self.begin_operation(),
            receiver,
        })
    }

    #[must_use]
    pub const fn status(&self) -> &LibraryWatchStatus {
        &self.status
    }

    /// Sets the watch status. An unusable Library keeps its own: nothing it watches can run.
    pub const fn set_status(&mut self, status: LibraryWatchStatus) {
        if !self.open.is_unusable() {
            self.status = status;
        }
    }

    /// The Library stopped serving after an internal error (`RequestError::Unusable`).
    pub fn library_unusable(&mut self) {
        self.status = LibraryWatchStatus::Error(LibraryWatchStatusError::Unusable);
        self.open.unusable();
    }

    /// Where the window's open of its Library stands.
    #[must_use]
    pub const fn open(&self) -> &LibraryOpen {
        &self.open
    }

    pub const fn open_mut(&mut self) -> &mut LibraryOpen {
        &mut self.open
    }

    /// Returns whether the current Library open has received its matching offset-zero resource
    /// page. The caller must validate the page query before finishing the initial page.
    #[must_use]
    pub const fn has_received_initial_resource_page(&self) -> bool {
        self.open.has_first_page()
    }

    /// Finishes the current matching offset-zero resource-page request.
    pub fn finish_initial_resource_page(&mut self) {
        self.open.first_page_received();
    }

    fn detach_subscription(&mut self) {
        self.resource_query = None;
        self.resource_detail = None;
        self.subscription = None;
    }

    const fn next_epoch(&mut self) -> LibrarySessionEpoch {
        self.epoch = LibrarySessionEpoch(self.epoch.0.wrapping_add(1));
        self.epoch
    }

    #[must_use]
    pub fn is_current_epoch(&self, epoch: LibrarySessionEpoch) -> bool {
        self.epoch == epoch
    }

    /// Starts a refresh generation, superseding any earlier one, and returns it.
    pub const fn request_refresh(&mut self) -> u64 {
        self.set_status(LibraryWatchStatus::Pending);
        self.generation.start()
    }

    #[must_use]
    pub const fn accept_refresh(&self, generation: u64) -> bool {
        self.generation.is_current(generation)
    }

    #[must_use]
    pub const fn generation(&self) -> RefreshGeneration {
        self.generation
    }
}

#[cfg(test)]
#[path = "library_session_tests.rs"]
mod tests;
