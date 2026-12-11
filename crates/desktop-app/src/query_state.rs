//! Per-key query state for one Library registration, free of GPUI and storage code.
//!
//! The supervisor owns one cache per Library and windows read it by key. Every read runs under an
//! attempt token checked at publication, so an obsolete worker never replaces a newer attempt.
//! Invalidating an in-flight read preserves it as `EntryState::InvalidatedInFlight` so its
//! stale result is discarded and either an immediate replacement or completion triggers a fresh
//! read rather than stranding the key in an unrequested state.

use std::collections::HashMap;

use runtime::errors::SupervisorError;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct QueryAttemptToken(u64);

/// The outcome of completing an admitted query read against [`QueryCache`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReadCompletion {
    /// The result belonged to an unknown, already-settled, or superseded attempt and was ignored.
    Ignored,
    /// The read settled the current attempt and updated the cache entry.
    Published,
    /// The read was invalidated while in flight; its stale result was discarded and the entry now
    /// needs a fresh read.
    RerunNeeded,
}

/// A key's explicit cache state, carrying only the data and error valid in that state.
///
/// An absent or evicted key reads as [`Self::Unrequested`]; a key invalidated before any read
/// settled reads as [`Self::Stale`] with `retained: None`, so callers cannot confuse an
/// unrequested key with one whose first read was invalidated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuerySnapshot<T> {
    /// Never requested, evicted from the cache, or a page window not covered by the retained
    /// prefix.
    Unrequested,
    /// A read is currently in flight, optionally retaining the last settled value.
    Loading { retained: Option<T> },
    /// Invalidated with no current read running; needs a fresh read.
    Stale { retained: Option<T> },
    /// Settled with current data.
    Ready(T),
    /// The last read failed, optionally retaining the last settled value.
    Failed {
        retained: Option<T>,
        error: SupervisorError,
    },
}

impl<T> QuerySnapshot<T> {
    /// Whether the snapshot holds current settled data.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    /// Whether a read is currently in flight.
    #[must_use]
    pub const fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    /// Whether the key was invalidated and has no current read in flight.
    #[must_use]
    pub const fn is_stale(&self) -> bool {
        matches!(self, Self::Stale { .. })
    }

    /// Whether an active consumer watching this key should request a read.
    ///
    /// Returns `true` for [`Self::Unrequested`] (never read or evicted) and [`Self::Stale`]
    /// (invalidated, with or without retained data), and `false` for [`Self::Loading`],
    /// [`Self::Ready`], and [`Self::Failed`].
    #[must_use]
    pub const fn needs_read(&self) -> bool {
        matches!(self, Self::Unrequested | Self::Stale { .. })
    }

    /// Borrows the current or retained value, if any.
    #[must_use]
    pub const fn data(&self) -> Option<&T> {
        match self {
            Self::Ready(data) => Some(data),
            Self::Loading { retained }
            | Self::Stale { retained }
            | Self::Failed { retained, .. } => retained.as_ref(),
            Self::Unrequested => None,
        }
    }

    /// Extracts the current or retained value, if any.
    #[must_use]
    pub fn into_data(self) -> Option<T> {
        match self {
            Self::Ready(data) => Some(data),
            Self::Loading { retained }
            | Self::Stale { retained }
            | Self::Failed { retained, .. } => retained,
            Self::Unrequested => None,
        }
    }

    /// Extracts the value only when the snapshot is [`Self::Ready`].
    #[must_use]
    pub fn ready_data(self) -> Option<T> {
        match self {
            Self::Ready(data) => Some(data),
            Self::Unrequested | Self::Loading { .. } | Self::Stale { .. } | Self::Failed { .. } => {
                None
            }
        }
    }

    /// Borrows the error when the snapshot is [`Self::Failed`].
    #[must_use]
    pub const fn error(&self) -> Option<&SupervisorError> {
        match self {
            Self::Failed { error, .. } => Some(error),
            Self::Unrequested | Self::Loading { .. } | Self::Stale { .. } | Self::Ready(_) => None,
        }
    }

    /// Maps the held value, preserving the state. If a [`Self::Ready`] value cannot serve the
    /// mapped view (`None`), the mapped snapshot degrades to [`Self::Unrequested`].
    pub(crate) fn map<U>(self, map: impl FnOnce(T) -> Option<U>) -> QuerySnapshot<U> {
        match self {
            Self::Unrequested => QuerySnapshot::Unrequested,
            Self::Loading { retained } => QuerySnapshot::Loading {
                retained: retained.and_then(map),
            },
            Self::Stale { retained } => QuerySnapshot::Stale {
                retained: retained.and_then(map),
            },
            Self::Ready(data) => map(data).map_or(QuerySnapshot::Unrequested, QuerySnapshot::Ready),
            Self::Failed { retained, error } => QuerySnapshot::Failed {
                retained: retained.and_then(map),
                error,
            },
        }
    }
}

enum EntryState<V> {
    /// A read is in flight and has not been invalidated since it started.
    Loading {
        retained: Option<V>,
        attempt: QueryAttemptToken,
    },
    /// A read was invalidated while in flight and no replacement attempt has started yet.
    InvalidatedInFlight {
        retained: Option<V>,
        retired: QueryAttemptToken,
    },
    /// Invalidated with no in-flight read; needs a fresh read.
    Stale { retained: Option<V> },
    /// Settled with current data.
    Ready(V),
    /// The last read failed.
    Failed {
        retained: Option<V>,
        error: SupervisorError,
    },
}

impl<V> EntryState<V> {
    fn into_retained(self) -> Option<V> {
        match self {
            Self::Ready(value) => Some(value),
            Self::Loading { retained, .. }
            | Self::InvalidatedInFlight { retained, .. }
            | Self::Stale { retained }
            | Self::Failed { retained, .. } => retained,
        }
    }
}

pub(crate) struct QueryCache<K, V> {
    entries: HashMap<K, EntryState<V>>,
    next_attempt: u64,
}

impl<K, V> Default for QueryCache<K, V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            next_attempt: 0,
        }
    }
}

impl<K, V> QueryCache<K, V>
where
    K: Eq + std::hash::Hash + Clone,
    V: Clone,
{
    pub(crate) fn snapshot(&self, key: &K) -> QuerySnapshot<V> {
        match self.entries.get(key) {
            None => QuerySnapshot::Unrequested,
            Some(EntryState::Loading { retained, .. }) => QuerySnapshot::Loading {
                retained: retained.clone(),
            },
            Some(
                EntryState::InvalidatedInFlight { retained, .. } | EntryState::Stale { retained },
            ) => QuerySnapshot::Stale {
                retained: retained.clone(),
            },
            Some(EntryState::Ready(value)) => QuerySnapshot::Ready(value.clone()),
            Some(EntryState::Failed { retained, error }) => QuerySnapshot::Failed {
                retained: retained.clone(),
                error: error.clone(),
            },
        }
    }

    pub(crate) fn begin_attempt(&mut self, key: K) -> Result<QueryAttemptToken, QueryAttemptToken> {
        if let Some(EntryState::Loading { attempt, .. }) = self.entries.get(&key) {
            return Err(*attempt);
        }
        self.next_attempt = self.next_attempt.wrapping_add(1);
        let attempt = QueryAttemptToken(self.next_attempt);
        let retained = self
            .entries
            .remove(&key)
            .and_then(EntryState::into_retained);
        self.entries
            .insert(key, EntryState::Loading { retained, attempt });
        Ok(attempt)
    }

    pub(crate) fn value_mut(&mut self, key: &K) -> Option<&mut Option<V>> {
        match self.entries.get_mut(key)? {
            EntryState::Loading { retained, .. } => Some(retained),
            EntryState::InvalidatedInFlight { .. }
            | EntryState::Stale { .. }
            | EntryState::Ready(_)
            | EntryState::Failed { .. } => None,
        }
    }

    /// Whether an already-tracked key has been invalidated and needs a fresh read.
    ///
    /// Absent (unrequested) keys return `false`.
    pub(crate) fn needs_revalidation(&self, key: &K) -> bool {
        matches!(
            self.entries.get(key),
            Some(EntryState::Stale { .. } | EntryState::InvalidatedInFlight { .. })
        )
    }

    /// Whether an already-tracked key still awaits a fresh read (in flight or invalidated).
    pub(crate) fn awaits_read(&self, key: &K) -> bool {
        matches!(
            self.entries.get(key),
            Some(
                EntryState::Loading { .. }
                    | EntryState::InvalidatedInFlight { .. }
                    | EntryState::Stale { .. }
            )
        )
    }

    pub(crate) fn accepts_attempt(&self, key: &K, attempt: QueryAttemptToken) -> bool {
        matches!(
            self.entries.get(key),
            Some(EntryState::Loading { attempt: current, .. }) if *current == attempt
        )
    }

    /// Retires a current in-flight attempt (for example when a lane read is superseded or a write
    /// starts), moving the entry to [`EntryState::Stale`].
    pub(crate) fn retire_current(&mut self, key: &K, attempt: QueryAttemptToken) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        if !matches!(entry, EntryState::Loading { attempt: current, .. } if *current == attempt) {
            return false;
        }
        let retained =
            std::mem::replace(entry, EntryState::Stale { retained: None }).into_retained();
        *entry = EntryState::Stale { retained };
        true
    }

    /// Retires an invalidated in-flight attempt once it finishes, moving the entry to
    /// [`EntryState::Stale`] so the caller can trigger a fresh read.
    pub(crate) fn retire_invalidated(&mut self, key: &K, attempt: QueryAttemptToken) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        if !matches!(
            entry,
            EntryState::InvalidatedInFlight { retired, .. } if *retired == attempt
        ) {
            return false;
        }
        let retained =
            std::mem::replace(entry, EntryState::Stale { retained: None }).into_retained();
        *entry = EntryState::Stale { retained };
        true
    }

    pub(crate) fn publish(
        &mut self,
        key: &K,
        attempt: QueryAttemptToken,
        value: V,
    ) -> ReadCompletion {
        self.settle(key, attempt, Ok(value))
    }

    pub(crate) fn fail(
        &mut self,
        key: &K,
        attempt: QueryAttemptToken,
        error: SupervisorError,
    ) -> ReadCompletion {
        self.settle(key, attempt, Err(error))
    }

    fn settle(
        &mut self,
        key: &K,
        attempt: QueryAttemptToken,
        result: Result<V, SupervisorError>,
    ) -> ReadCompletion {
        let Some(entry) = self.entries.get_mut(key) else {
            return ReadCompletion::Ignored;
        };
        match entry {
            EntryState::Loading {
                attempt: current, ..
            } if *current == attempt => {
                let retained =
                    std::mem::replace(entry, EntryState::Stale { retained: None }).into_retained();
                *entry = match result {
                    Ok(value) => EntryState::Ready(value),
                    Err(error) => EntryState::Failed { retained, error },
                };
                ReadCompletion::Published
            }
            EntryState::InvalidatedInFlight { retired, .. } if *retired == attempt => {
                let retained =
                    std::mem::replace(entry, EntryState::Stale { retained: None }).into_retained();
                *entry = EntryState::Stale { retained };
                ReadCompletion::RerunNeeded
            }
            EntryState::Loading { .. }
            | EntryState::InvalidatedInFlight { .. }
            | EntryState::Stale { .. }
            | EntryState::Ready(_)
            | EntryState::Failed { .. } => ReadCompletion::Ignored,
        }
    }

    /// Invalidates a key and retires any current in-flight attempt into
    /// [`EntryState::InvalidatedInFlight`]. A worker holding the old token can finish, but its
    /// result is rejected and signals [`ReadCompletion::RerunNeeded`] unless a newer attempt has
    /// already replaced it.
    pub(crate) fn invalidate(&mut self, key: &K) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        let current = std::mem::replace(entry, EntryState::Stale { retained: None });
        *entry = match current {
            EntryState::Loading { retained, attempt } => EntryState::InvalidatedInFlight {
                retained,
                retired: attempt,
            },
            EntryState::InvalidatedInFlight { retained, retired } => {
                EntryState::InvalidatedInFlight { retained, retired }
            }
            EntryState::Stale { retained } | EntryState::Failed { retained, .. } => {
                EntryState::Stale { retained }
            }
            EntryState::Ready(value) => EntryState::Stale {
                retained: Some(value),
            },
        };
        true
    }

    pub(crate) fn drop_settled(&mut self, mut drop: impl FnMut(&K) -> bool) {
        self.entries
            .retain(|key, entry| matches!(entry, EntryState::Loading { .. }) || !drop(key));
    }

    pub(crate) fn remove(&mut self, key: &K) -> bool {
        self.entries.remove(key).is_some()
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.keys()
    }
}
