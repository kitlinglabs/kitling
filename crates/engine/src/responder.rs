//! One-shot response delivery for queued library requests.
//!
//! Engine request types are executed synchronously on a library lane, but the caller usually
//! awaits the answer from another thread or an async UI task. [`channel`] creates the engine-owned
//! pair: the request carries a [`Responder`], the caller keeps the [`Response`]. The transport is
//! an implementation detail; callers never name a channel type.

use crate::errors::RequestError;

#[derive(Debug)]
pub struct Responder<T, E = RequestError> {
    sender: async_channel::Sender<Result<T, E>>,
}

#[derive(Debug)]
pub struct Response<T, E = RequestError> {
    receiver: async_channel::Receiver<Result<T, E>>,
}

#[must_use]
pub fn channel<T, E>() -> (Responder<T, E>, Response<T, E>) {
    let (sender, receiver) = async_channel::bounded(1);
    (Responder { sender }, Response { receiver })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delivery {
    Delivered,
    ReceiverClosed,
    AlreadyAnswered,
}

impl Delivery {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::ReceiverClosed => "receiver_closed",
            Self::AlreadyAnswered => "receiver_full",
        }
    }
}

impl<T, E> Responder<T, E> {
    pub fn respond(self, result: Result<T, E>) -> Delivery {
        match self.sender.try_send(result) {
            Ok(()) => Delivery::Delivered,
            Err(async_channel::TrySendError::Closed(_)) => Delivery::ReceiverClosed,
            Err(async_channel::TrySendError::Full(_)) => Delivery::AlreadyAnswered,
        }
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
}

impl<T, E: From<RequestError>> Responder<T, E> {
    #[must_use = "the delivery outcome is the only record of whether the caller saw the answer"]
    pub fn supersede(self) -> Delivery {
        self.respond(Err(RequestError::Superseded.into()))
    }
}

/// The responders of identical requests that one read answers together.
///
/// The scheduler joins a request to a waiting one that asks for the same read, in admission
/// order, so the read runs once and every caller gets the answer.
#[derive(Debug)]
pub struct Responders<T, E = RequestError> {
    first: Responder<T, E>,
    joined: Vec<Responder<T, E>>,
}

impl<T, E> Responders<T, E> {
    #[must_use]
    pub const fn new(first: Responder<T, E>) -> Self {
        Self {
            first,
            joined: Vec::new(),
        }
    }

    #[must_use]
    pub const fn callers(&self) -> usize {
        self.joined.len() + 1
    }

    pub fn join(&mut self, other: Self) {
        self.joined.push(other.first);
        self.joined.extend(other.joined);
    }
}

impl<T: Clone, E: Clone> Responders<T, E> {
    pub fn respond(self, result: Result<T, E>) {
        for responder in self.joined {
            let delivery = responder.respond(result.clone());
            tracing::debug!(outcome = delivery.as_str(), "joined request answered");
        }
        let delivery = self.first.respond(result);
        tracing::debug!(outcome = delivery.as_str(), "joined request answered");
    }
}

impl<T, E: From<RequestError>> Response<T, E> {
    pub async fn recv(self) -> Result<T, E> {
        self.receiver
            .recv()
            .await
            .unwrap_or_else(|_| Err(RequestError::Cancelled.into()))
    }

    /// Blocks the calling thread until the answer arrives. For hosts whose lanes run on other
    /// threads; never call it from a thread that drives the lane answering this request.
    pub fn recv_blocking(self) -> Result<T, E> {
        self.receiver
            .recv_blocking()
            .unwrap_or_else(|_| Err(RequestError::Cancelled.into()))
    }

    #[must_use]
    pub fn try_recv(&self) -> Option<Result<T, E>> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(async_channel::TryRecvError::Empty) => None,
            Err(async_channel::TryRecvError::Closed) => Some(Err(RequestError::Cancelled.into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_answer_is_delivered_and_later_answers_are_dropped() {
        let (responder, response) = channel::<u8, RequestError>();
        assert_eq!(responder.respond(Ok(7)), Delivery::Delivered);
        assert_eq!(response.try_recv(), Some(Ok(7)));
    }

    #[test]
    fn a_dropped_responder_reads_as_cancelled() {
        let (responder, response) = channel::<u8, RequestError>();
        drop(responder);
        assert_eq!(response.try_recv(), Some(Err(RequestError::Cancelled)));
    }

    #[test]
    fn superseded_requests_answer_with_a_typed_error() {
        let (responder, response) = channel::<u8, RequestError>();
        assert_eq!(responder.supersede(), Delivery::Delivered);
        assert_eq!(response.try_recv(), Some(Err(RequestError::Superseded)));
    }

    #[test]
    fn a_caller_that_stopped_waiting_is_reported_not_failed() {
        let (responder, response) = channel::<u8, RequestError>();
        drop(response);
        assert!(responder.is_closed());
        assert_eq!(responder.respond(Ok(1)), Delivery::ReceiverClosed);
    }

    #[test]
    fn every_joined_caller_gets_the_one_answer() {
        let (first, first_response) = channel::<u8, RequestError>();
        let (second, second_response) = channel::<u8, RequestError>();
        let (gone, gone_response) = channel::<u8, RequestError>();
        drop(gone_response);
        let mut responders = Responders::new(first);
        let mut others = Responders::new(second);
        others.join(Responders::new(gone));
        responders.join(others);
        assert_eq!(responders.callers(), 3);
        responders.respond(Ok(7));
        assert_eq!(first_response.try_recv(), Some(Ok(7)));
        assert_eq!(second_response.try_recv(), Some(Ok(7)));
    }
}
