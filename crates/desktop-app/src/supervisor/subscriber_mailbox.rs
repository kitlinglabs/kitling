//! One subscriber's pending deliveries behind a single wake channel.
//!
//! Publication merges into the mailbox and signals the wake channel without blocking; the
//! subscriber's one receive loop drains everything pending per wake. Status and source updates are
//! latest-wins slots, watch messages coalesce like the watcher's own mailbox, and changed query
//! keys accumulate as a set, so no invalidation is lost however many land between wake-ups.
//!
//! Both sides live on the GPUI foreground: the registry posts while it publishes, and the
//! subscriber drains from a foreground task, so the pending state needs no lock.

use super::LibrarySubscriptionInterest;
use crate::library_queries::LibraryQueryKey;
use crate::library_watch::{PendingWatch, WatchMessage};
use crate::pending_changes::PendingResources;
use async_channel::{Receiver, Sender, TrySendError};
use runtime::outcomes::{LibrarySourceUpdate, LibraryStatusUpdate};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

#[derive(Default)]
struct PendingDelivery {
    watch: PendingWatch,
    status: Option<Arc<LibraryStatusUpdate>>,
    source: Option<LibrarySourceUpdate>,
    queries: HashSet<LibraryQueryKey>,
    usage_history_reading: Option<Vec<domain::harness::HarnessId>>,
    usage_history_read: bool,
    pending_changes: Option<Arc<PendingResources>>,
}

/// Everything delivered to a subscriber since its previous drain.
#[derive(Debug, Default)]
pub struct SubscriberDelivery {
    /// At most one continuity error followed by one coalesced invalidation.
    pub watch: Vec<WatchMessage>,
    /// Shared with every other subscriber of the same publication.
    pub status: Option<Arc<LibraryStatusUpdate>>,
    pub source: Option<LibrarySourceUpdate>,
    pub queries: HashSet<LibraryQueryKey>,
    /// While usage history is first read: the harnesses a pass still has to read, newest list.
    pub usage_history_reading: Option<Vec<domain::harness::HarnessId>>,
    /// The first read of usage history finished: verdicts that rest on "no use found" hold.
    pub usage_history_read: bool,
    /// The changes to Resources in flight, newest; drained with the reads they wait for, so a
    /// change that settled and the page read after it arrive together.
    pub pending_changes: Option<Arc<PendingResources>>,
}

impl SubscriberDelivery {
    fn is_empty(&self) -> bool {
        self.watch.is_empty()
            && self.status.is_none()
            && self.source.is_none()
            && self.queries.is_empty()
            && self.usage_history_reading.is_none()
            && !self.usage_history_read
            && self.pending_changes.is_none()
    }
}

/// The supervisor's side of one subscription.
pub(super) struct SubscriberMailbox {
    pending: Rc<RefCell<PendingDelivery>>,
    wake: Sender<()>,
    interest: LibrarySubscriptionInterest,
    /// The Resource detail the subscriber's window shows. A stale detail is re-read only while a
    /// window shows it.
    pub(super) shown_resource: Option<domain::identifiers::ResourceId>,
    /// The Resource page the subscriber's window shows. A change settles only once it has been
    /// read again after the change committed.
    pub(super) shown_page: Option<LibraryQueryKey>,
}

/// The subscriber's side: one wake channel and the mailbox it drains.
#[derive(Clone)]
pub struct SubscriberMailboxReceiver {
    pending: Rc<RefCell<PendingDelivery>>,
    wake: Receiver<()>,
}

impl SubscriberMailbox {
    pub(super) fn new(interest: LibrarySubscriptionInterest) -> (Self, SubscriberMailboxReceiver) {
        let pending = Rc::new(RefCell::new(PendingDelivery::default()));
        // One queued wake is enough: the receiver drains everything merged before it runs.
        let (wake, woken) = async_channel::bounded(1);
        (
            Self {
                pending: Rc::clone(&pending),
                wake,
                interest,
                shown_resource: None,
                shown_page: None,
            },
            SubscriberMailboxReceiver {
                pending,
                wake: woken,
            },
        )
    }

    pub(super) fn post_watch(&self, message: WatchMessage) -> Option<bool> {
        self.post_window(|pending| pending.watch.merge(message))
    }

    /// Status is the one kind every interest receives.
    pub(super) fn post_status(&self, update: Arc<LibraryStatusUpdate>) -> bool {
        self.post(|pending| pending.status = Some(update))
    }

    pub(super) fn post_source(&self, update: LibrarySourceUpdate) -> Option<bool> {
        self.post_window(|pending| pending.source = Some(update))
    }

    pub(super) fn post_query(&self, key: LibraryQueryKey) -> Option<bool> {
        self.post_window(|pending| {
            pending.queries.insert(key);
        })
    }

    /// The harnesses usage history is still being read from; only windows show usage.
    pub(super) fn post_usage_history_reading(
        &self,
        harnesses: Vec<domain::harness::HarnessId>,
    ) -> Option<bool> {
        self.post_window(|pending| pending.usage_history_reading = Some(harnesses))
    }

    /// Usage history has been read once through; only windows show usage.
    pub(super) fn post_usage_history_read(&self) -> Option<bool> {
        self.post_window(|pending| pending.usage_history_read = true)
    }

    /// The changes to Resources in flight; only windows show them.
    pub(super) fn post_pending_changes(&self, pending: Arc<PendingResources>) -> Option<bool> {
        self.post_window(|delivery| delivery.pending_changes = Some(pending))
    }

    /// Posts a kind only Library windows receive. `None` when the subscription is not
    /// interested; `Some(false)` once the subscriber dropped its receiver.
    fn post_window(&self, merge: impl FnOnce(&mut PendingDelivery)) -> Option<bool> {
        (self.interest == LibrarySubscriptionInterest::WINDOW).then(|| self.post(merge))
    }

    /// Merges into the mailbox, then wakes the receiver. A full wake channel already guarantees
    /// a drain that will see this merge. `false` once the subscriber dropped its receiver.
    fn post(&self, merge: impl FnOnce(&mut PendingDelivery)) -> bool {
        if self.wake.is_closed() {
            return false;
        }
        merge(&mut self.pending.borrow_mut());
        !matches!(self.wake.try_send(()), Err(TrySendError::Closed(())))
    }
}

impl SubscriberMailboxReceiver {
    /// Waits for the next non-empty delivery; `None` once the supervisor dropped the
    /// subscription and nothing remains pending.
    // The mailbox is foreground-only (`Rc<RefCell>`); the receive task runs on the GPUI
    // foreground executor, so the future need not be `Send`.
    #[allow(clippy::future_not_send)]
    pub async fn recv(&self) -> Option<SubscriberDelivery> {
        loop {
            self.wake.recv().await.ok()?;
            let delivery = self.drain();
            if !delivery.is_empty() {
                return Some(delivery);
            }
        }
    }

    /// Takes whatever is pending without waiting.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn try_recv(&self) -> Option<SubscriberDelivery> {
        let _ = self.wake.try_recv();
        let delivery = self.drain();
        (!delivery.is_empty()).then_some(delivery)
    }

    /// Wake-ups queued for the receive loop.
    #[cfg(test)]
    pub(crate) fn pending_wakes(&self) -> usize {
        self.wake.len()
    }

    fn drain(&self) -> SubscriberDelivery {
        let mut pending = self.pending.borrow_mut();
        SubscriberDelivery {
            watch: pending.watch.take_messages(),
            status: pending.status.take(),
            source: pending.source.take(),
            queries: std::mem::take(&mut pending.queries),
            usage_history_reading: pending.usage_history_reading.take(),
            usage_history_read: std::mem::take(&mut pending.usage_history_read),
            pending_changes: pending.pending_changes.take(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::ids::LibraryId;
    use engine::read_models::LibraryStatusReadModel;

    /// Usage history being read is a window's concern: a status-only subscriber never hears it.
    #[test]
    fn usage_history_read_reaches_only_window_subscribers() {
        let (window, receiver) = SubscriberMailbox::new(LibrarySubscriptionInterest::WINDOW);
        assert_eq!(window.post_usage_history_read(), Some(true));
        assert!(
            receiver
                .try_recv()
                .is_some_and(|delivery| delivery.usage_history_read)
        );
        let (status, receiver) = SubscriberMailbox::new(LibrarySubscriptionInterest::STATUS);
        assert_eq!(status.post_usage_history_read(), None);
        assert!(receiver.try_recv().is_none());
    }

    /// The harnesses still to read are latest-wins: a window only needs the newest list.
    #[test]
    fn usage_history_reading_is_latest_wins_for_windows() {
        use domain::harness::HarnessId;
        let (window, receiver) = SubscriberMailbox::new(LibrarySubscriptionInterest::WINDOW);
        assert_eq!(
            window.post_usage_history_reading(vec![HarnessId::Codex, HarnessId::Cursor]),
            Some(true)
        );
        assert_eq!(
            window.post_usage_history_reading(vec![HarnessId::Cursor]),
            Some(true)
        );
        assert_eq!(
            receiver
                .try_recv()
                .and_then(|delivery| delivery.usage_history_reading),
            Some(vec![HarnessId::Cursor])
        );
        let (status, _receiver) = SubscriberMailbox::new(LibrarySubscriptionInterest::STATUS);
        assert_eq!(status.post_usage_history_reading(Vec::new()), None);
    }

    #[test]
    fn status_only_interest_receives_only_status() {
        let (mailbox, receiver) = SubscriberMailbox::new(LibrarySubscriptionInterest::STATUS);
        assert_eq!(mailbox.post_query(LibraryQueryKey::Status), None);
        assert_eq!(
            mailbox.post_source(LibrarySourceUpdate::Error(
                engine::errors::RequestError::Cancelled
            )),
            None
        );
        assert_eq!(
            mailbox.post_watch(WatchMessage::Error("watcher failed".to_owned())),
            None
        );
        assert_eq!(receiver.pending_wakes(), 0);
        assert!(receiver.try_recv().is_none());

        let update = LibraryStatusUpdate::Updated(Arc::new(LibraryStatusReadModel::empty(
            LibraryId::from_u128(1),
        )));
        assert!(mailbox.post_status(Arc::new(update.clone())));
        let delivery = receiver
            .try_recv()
            .unwrap_or_else(|| panic!("status delivery"));
        assert_eq!(delivery.status.as_deref(), Some(&update));
        assert!(delivery.queries.is_empty() && delivery.source.is_none());
        assert!(delivery.watch.is_empty());
    }

    #[test]
    fn status_is_latest_wins_and_a_dropped_receiver_closes_the_mailbox() {
        let (mailbox, receiver) = SubscriberMailbox::new(LibrarySubscriptionInterest::WINDOW);
        let latest = LibraryStatusUpdate::Updated(Arc::new(LibraryStatusReadModel::empty(
            LibraryId::from_u128(1),
        )));
        assert!(mailbox.post_status(Arc::new(LibraryStatusUpdate::Error(
            engine::errors::RequestError::Cancelled
        ))));
        assert!(mailbox.post_status(Arc::new(latest.clone())));
        assert_eq!(mailbox.post_query(LibraryQueryKey::Status), Some(true));
        assert_eq!(mailbox.post_query(LibraryQueryKey::Status), Some(true));
        // A saturated subscriber holds one wake and one coalesced delivery, never a backlog.
        assert_eq!(receiver.pending_wakes(), 1);
        let delivery = receiver
            .try_recv()
            .unwrap_or_else(|| panic!("coalesced delivery"));
        assert_eq!(delivery.status.as_deref(), Some(&latest));
        assert_eq!(delivery.queries.len(), 1);
        assert_eq!(receiver.pending_wakes(), 0);
        assert!(receiver.try_recv().is_none());
        drop(receiver);
        assert_eq!(mailbox.post_query(LibraryQueryKey::Status), Some(false));
        assert!(!mailbox.post_status(Arc::new(LibraryStatusUpdate::ActivityUnavailable)));
    }
}
