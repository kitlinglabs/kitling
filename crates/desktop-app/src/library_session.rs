use async_channel::Receiver;

use crate::library_queries::{LibraryQueryKey, LibraryQueryStore};
use crate::query_state::QuerySnapshot;
use crate::supervisor::subscriber_mailbox::SubscriberMailboxReceiver;
use crate::supervisor::{LibraryRegistrationHandle, LibrarySubscription};
use engine::mutations::LibraryMutation;
use runtime::errors::SupervisorError;
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};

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
    /// Waits for the change to end.
    pub async fn answer(self) -> LibraryAnswer {
        LibraryAnswer {
            sent_to: self.admission,
            result: self
                .receiver
                .recv()
                .await
                .map_err(|_| LibraryMutationError::rejected("This action was cancelled")),
        }
    }
}

/// How a change ended. Only [`LibrarySession::accept`] opens it, so no caller can apply an answer
/// from one Library to a window that has moved to another.
#[must_use]
pub struct LibraryAnswer {
    sent_to: LibraryOperationAdmission,
    result: Result<LibraryMutationUpdate, LibraryMutationError>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryMutationSubmissionError {
    LibraryUnavailable,
    LibraryBusy,
}

/// `LibraryRoute` owns the one GPUI task draining it, so cancellation and reset ordering stay
/// explicit.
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
    Pending,
    Error(LibraryWatchStatusError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryWatchStatusError {
    MissingLibraryPath,
    RegistrationFailed,
    RefreshFailed,
    Unusable,
}

/// The error page, the startup progress, the data-error banner and what Refresh does all derive
/// from it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryOpen(OpenPhase);

#[derive(Clone, Debug, Eq, PartialEq)]
enum OpenPhase {
    NoLibrary,
    Closed,
    Registering,
    Failed(SupervisorError),
    AwaitingFirstPage,
    Attached,
    Unusable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReloadAction {
    Register,
    Refresh,
    Nothing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryErrorCause<'a> {
    NoLibrary,
    Registration(&'a SupervisorError),
}

/// Registration is the only open, so such a Library shows the error page.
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
    #[must_use]
    pub const fn no_library() -> Self {
        Self(OpenPhase::NoLibrary)
    }

    pub fn close(&mut self) {
        self.0 = OpenPhase::Closed;
    }

    pub fn begin_registration(&mut self) {
        self.0 = OpenPhase::Registering;
    }

    pub fn registration_failed(&mut self, error: SupervisorError) {
        if self.0 == OpenPhase::Registering {
            self.0 = OpenPhase::Failed(error);
        }
    }

    pub fn attached(&mut self) {
        self.0 = OpenPhase::AwaitingFirstPage;
    }

    pub fn first_page_received(&mut self) {
        if self.0 == OpenPhase::AwaitingFirstPage {
            self.0 = OpenPhase::Attached;
        }
    }

    pub fn unusable(&mut self) {
        self.0 = OpenPhase::Unusable;
    }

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

    #[must_use]
    pub const fn is_opening(&self) -> bool {
        matches!(
            self.0,
            OpenPhase::Closed | OpenPhase::Registering | OpenPhase::AwaitingFirstPage
        )
    }

    #[must_use]
    pub const fn has_first_page(&self) -> bool {
        matches!(self.0, OpenPhase::Attached | OpenPhase::Unusable)
    }

    #[must_use]
    pub const fn is_registering(&self) -> bool {
        matches!(self.0, OpenPhase::Registering)
    }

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
    library: u64,
    subscription: Option<LibrarySubscription>,
    process_registration: Option<LibraryRegistrationHandle>,
    resource_query: Option<LibraryQueryKey>,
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
    /// The previous lease is dropped before the new subscription is exposed. The returned epoch
    /// must accompany the receive task spawned for its mailbox.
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

    pub fn detach_window(&mut self) {
        self.detach_subscription();
        self.next_epoch();
    }

    pub fn switch_library(&mut self) {
        self.detach_subscription();
        if let Some(registration) = self.process_registration.take() {
            registration.unregister();
        }
        self.library = self.library.wrapping_add(1);
        self.reset_for_library();
    }

    pub fn reset_for_library(&mut self) {
        self.detach_subscription();
        self.status = LibraryWatchStatus::Starting;
        self.open.close();
        self.next_epoch();
        self.generation.start();
    }

    pub fn bind_resource_query(&mut self, request: &engine::queries::ResourcePageRequest) {
        let key = LibraryQueryStore::resource_key(request);
        if let Some(subscription) = self.subscription.as_ref() {
            subscription.show_resource_page(key.clone());
        }
        self.resource_query = Some(key);
    }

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

    pub fn unbind_resource_detail_query(&mut self) {
        if let Some(subscription) = self.subscription.as_ref() {
            subscription.clear_resource_detail();
        }
        self.resource_detail = None;
    }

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

    #[must_use]
    pub const fn same_library(&self, operation: LibraryOperationAdmission) -> bool {
        self.library == operation.library
    }

    /// How a change ended, or `None` when the window shows another Library than the one it was
    /// sent to.
    #[must_use]
    pub fn accept(
        &self,
        answer: LibraryAnswer,
    ) -> Option<Result<LibraryMutationUpdate, LibraryMutationError>> {
        self.same_library(answer.sent_to).then_some(answer.result)
    }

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

    pub const fn set_status(&mut self, status: LibraryWatchStatus) {
        if !self.open.is_unusable() {
            self.status = status;
        }
    }

    pub fn library_unusable(&mut self) {
        self.status = LibraryWatchStatus::Error(LibraryWatchStatusError::Unusable);
        self.open.unusable();
    }

    #[must_use]
    pub const fn open(&self) -> &LibraryOpen {
        &self.open
    }

    pub const fn open_mut(&mut self) -> &mut LibraryOpen {
        &mut self.open
    }

    #[must_use]
    pub const fn has_received_initial_resource_page(&self) -> bool {
        self.open.has_first_page()
    }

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
