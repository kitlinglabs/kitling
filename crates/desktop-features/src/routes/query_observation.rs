//! How a route reads one Library query snapshot: what it can show, and whether it asks for a
//! read, decided once here instead of in every route.

use crate::busy_backoff::is_busy;
use desktop_app::query_state::QuerySnapshot;
use runtime::errors::SupervisorError;

/// A query snapshot classified by what a route does with it. Every variant but
/// [`Self::Ready`] carries the last settled value, if any, for the route to keep showing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Observed<T> {
    /// Settled with current data.
    Ready(T),
    /// A read is pending; wait for its answer rather than asking again.
    Waiting(Option<T>),
    /// Nothing current is held and no read is pending: never read, dropped for a newer key of
    /// its family, or made stale by a change. Ask for a read.
    NeedsRead(Option<T>),
    /// The Library was busy or its queue refused the read: ask again quietly
    /// ([`crate::busy_backoff::BusyRetry`]), and show it as a failure only once that gives up.
    Busy {
        retained: Option<T>,
        error: SupervisorError,
    },
    /// The read failed. A failed read is never asked again on its own.
    Failed {
        retained: Option<T>,
        error: SupervisorError,
    },
}

/// Classifies `snapshot` for a route.
pub(crate) fn observe<T>(snapshot: QuerySnapshot<T>) -> Observed<T> {
    match snapshot {
        QuerySnapshot::Ready(data) => Observed::Ready(data),
        QuerySnapshot::Loading { retained } => Observed::Waiting(retained),
        QuerySnapshot::Unrequested => Observed::NeedsRead(None),
        QuerySnapshot::Stale { retained } => Observed::NeedsRead(retained),
        QuerySnapshot::Failed { retained, error } if is_busy(&error) => {
            Observed::Busy { retained, error }
        }
        QuerySnapshot::Failed { retained, error } => Observed::Failed { retained, error },
    }
}

impl<T> Observed<T> {
    /// Whether the route asks for a read.
    pub(crate) const fn needs_read(&self) -> bool {
        matches!(self, Self::NeedsRead(_))
    }

    /// The error of a busy or failed read.
    pub(crate) const fn error(&self) -> Option<&SupervisorError> {
        match self {
            Self::Busy { error, .. } | Self::Failed { error, .. } => Some(error),
            Self::Ready(_) | Self::Waiting(_) | Self::NeedsRead(_) => None,
        }
    }

    /// The current or retained value, if any.
    pub(crate) fn into_data(self) -> Option<T> {
        match self {
            Self::Ready(data) => Some(data),
            Self::Waiting(retained)
            | Self::NeedsRead(retained)
            | Self::Busy { retained, .. }
            | Self::Failed { retained, .. } => retained,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::errors::RequestError;
    use runtime::errors::RequestQueue;

    #[test]
    fn only_a_snapshot_with_nothing_current_and_no_read_pending_asks_for_one() {
        let busy = SupervisorError::Request(RequestError::Busy {
            reason: "a write runs".to_owned(),
        });
        let cases = [
            (QuerySnapshot::Unrequested, Observed::NeedsRead(None)),
            (
                QuerySnapshot::Stale { retained: None },
                Observed::NeedsRead(None),
            ),
            (
                QuerySnapshot::Stale { retained: Some(1) },
                Observed::NeedsRead(Some(1)),
            ),
            (
                QuerySnapshot::Loading { retained: None },
                Observed::Waiting(None),
            ),
            (
                QuerySnapshot::Loading { retained: Some(1) },
                Observed::Waiting(Some(1)),
            ),
            (QuerySnapshot::Ready(1), Observed::Ready(1)),
            (
                QuerySnapshot::Failed {
                    retained: Some(1),
                    error: busy.clone(),
                },
                Observed::Busy {
                    retained: Some(1),
                    error: busy,
                },
            ),
            (
                QuerySnapshot::Failed {
                    retained: None,
                    error: SupervisorError::QueueFull(RequestQueue::Prompt),
                },
                Observed::Busy {
                    retained: None,
                    error: SupervisorError::QueueFull(RequestQueue::Prompt),
                },
            ),
            // A failed read, with or without what it last showed, is not asked again on its own.
            (
                QuerySnapshot::Failed {
                    retained: None,
                    error: SupervisorError::MismatchedQuery,
                },
                Observed::Failed {
                    retained: None,
                    error: SupervisorError::MismatchedQuery,
                },
            ),
            (
                QuerySnapshot::Failed {
                    retained: Some(1),
                    error: SupervisorError::MismatchedQuery,
                },
                Observed::Failed {
                    retained: Some(1),
                    error: SupervisorError::MismatchedQuery,
                },
            ),
        ];
        for (snapshot, expected) in cases {
            assert_eq!(observe(snapshot.clone()), expected, "{snapshot:?}");
        }
    }
}
