//! Per-key query state for one Library registration, free of GPUI and storage code.
//!
//! The supervisor owns one cache per Library and windows read it by key. Asking for a read
//! marks its key requested; the attempt starts only when a worker admits the read, under a token
//! checked at publication, so an obsolete worker never replaces a newer attempt and a request the
//! scheduler drops never leaves a key loading with nothing to finish it. Invalidating an admitted
//! read keeps it pending as `EntryState::InvalidatedInFlight`: windows keep waiting on it, its
//! result is discarded, and its completion ([`ReadCompletion::RerunNeeded`]) is the one trigger for
//! the fresh read.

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
    /// The read was invalidated while in flight; its stale result was discarded and the entry is
    /// now stale. The caller starts, or lets its watchers ask for, the single fresh read.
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
    /// A read is pending: queued, running, or invalidated while running and about to be read
    /// again. Optionally retains the last settled value. Watchers wait rather than ask again.
    Loading { retained: Option<T> },
    /// Invalidated with no read pending; needs a fresh read.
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

    /// Whether a read is pending.
    #[must_use]
    pub const fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    /// Whether the key was invalidated and no read is pending.
    #[must_use]
    pub const fn is_stale(&self) -> bool {
        matches!(self, Self::Stale { .. })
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

/// A key's state without its data: what the supervisor decides reads by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QueryPhase {
    /// Never requested or evicted.
    Unrequested,
    /// A read is pending: queued, running, or invalidated while running.
    Loading,
    /// Invalidated with no read pending: only a new read makes it current.
    Stale,
    /// Settled with current data.
    Ready,
    /// The last read failed.
    Failed,
}

impl QueryPhase {
    /// Whether the key is tracked but not current yet: a read is pending or due.
    pub(crate) const fn awaits_read(self) -> bool {
        matches!(self, Self::Loading | Self::Stale)
    }

    /// Whether a caller asking for the key starts a read: none is pending and nothing current is
    /// held. A failed read is tried again only when asked, never when its failure is delivered.
    pub(crate) const fn starts_read_when_asked(self) -> bool {
        matches!(self, Self::Unrequested | Self::Stale | Self::Failed)
    }
}

enum EntryState<V> {
    /// A read was asked for and waits to be admitted; no worker holds an attempt yet. Evictable,
    /// since a queued read that is later admitted starts its own attempt.
    Requested { retained: Option<V> },
    /// A worker admitted a read under `attempt` and will settle it.
    Loading {
        retained: Option<V>,
        attempt: QueryAttemptToken,
    },
    /// The admitted read was invalidated while running; its completion is discarded and starts
    /// the fresh read, unless a newer attempt replaced it first.
    InvalidatedInFlight {
        retained: Option<V>,
        retired: QueryAttemptToken,
    },
    /// Invalidated with no read pending; needs a fresh read.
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
            Self::Requested { retained }
            | Self::Loading { retained, .. }
            | Self::InvalidatedInFlight { retained, .. }
            | Self::Stale { retained }
            | Self::Failed { retained, .. } => retained,
        }
    }

    /// Replaces the entry with `next` built from its retained value.
    fn replace_retaining(&mut self, next: impl FnOnce(Option<V>) -> Self) {
        let retained = std::mem::replace(self, Self::Stale { retained: None }).into_retained();
        *self = next(retained);
    }

    /// Moves the entry to [`Self::Stale`], keeping its current or retained value.
    fn become_stale(&mut self) {
        self.replace_retaining(|retained| Self::Stale { retained });
    }

    const fn phase(&self) -> QueryPhase {
        match self {
            Self::Requested { .. } | Self::Loading { .. } | Self::InvalidatedInFlight { .. } => {
                QueryPhase::Loading
            }
            Self::Stale { .. } => QueryPhase::Stale,
            Self::Ready(_) => QueryPhase::Ready,
            Self::Failed { .. } => QueryPhase::Failed,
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
            Some(
                EntryState::Requested { retained }
                | EntryState::Loading { retained, .. }
                | EntryState::InvalidatedInFlight { retained, .. },
            ) => QuerySnapshot::Loading {
                retained: retained.clone(),
            },
            Some(EntryState::Stale { retained }) => QuerySnapshot::Stale {
                retained: retained.clone(),
            },
            Some(EntryState::Ready(value)) => QuerySnapshot::Ready(value.clone()),
            Some(EntryState::Failed { retained, error }) => QuerySnapshot::Failed {
                retained: retained.clone(),
                error: error.clone(),
            },
        }
    }

    /// The key's state without its data; the same state [`Self::snapshot`] reports.
    pub(crate) fn phase(&self, key: &K) -> QueryPhase {
        self.entries
            .get(key)
            .map_or(QueryPhase::Unrequested, EntryState::phase)
    }

    /// Marks `key` requested for a read that waits to be admitted. `false` when a read is already
    /// pending for it, so the caller's request joins that one.
    pub(crate) fn request(&mut self, key: K) -> bool {
        let entry = self
            .entries
            .entry(key)
            .or_insert(EntryState::Stale { retained: None });
        if entry.phase() == QueryPhase::Loading {
            return false;
        }
        entry.replace_retaining(|retained| EntryState::Requested { retained });
        true
    }

    /// Starts an attempt for a read a worker is about to run, or `Err` with the attempt already
    /// running for `key`, which the worker then shares.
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
            EntryState::Requested { .. }
            | EntryState::InvalidatedInFlight { .. }
            | EntryState::Stale { .. }
            | EntryState::Ready(_)
            | EntryState::Failed { .. } => None,
        }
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
        entry.become_stale();
        true
    }

    /// Retires an invalidated in-flight attempt once it finishes, moving the entry to
    /// [`EntryState::Stale`] so the caller can trigger the fresh read.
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
        entry.become_stale();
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
        if self.retire_invalidated(key, attempt) {
            return ReadCompletion::RerunNeeded;
        }
        if !self.accepts_attempt(key, attempt) {
            return ReadCompletion::Ignored;
        }
        let Some(entry) = self.entries.get_mut(key) else {
            return ReadCompletion::Ignored;
        };
        entry.replace_retaining(|retained| match result {
            Ok(value) => EntryState::Ready(value),
            Err(error) => EntryState::Failed { retained, error },
        });
        ReadCompletion::Published
    }

    /// Invalidates a key and retires any current in-flight attempt into
    /// [`EntryState::InvalidatedInFlight`]. A worker holding the old token can finish, but its
    /// result is rejected and signals [`ReadCompletion::RerunNeeded`] unless a newer attempt has
    /// already replaced it. A requested read stays requested: it has not run yet, so it reads
    /// after this change.
    pub(crate) fn invalidate(&mut self, key: &K) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        match *entry {
            EntryState::Loading {
                attempt: retired, ..
            } => entry.replace_retaining(|retained| EntryState::InvalidatedInFlight {
                retained,
                retired,
            }),
            EntryState::Requested { .. } | EntryState::InvalidatedInFlight { .. } => {}
            EntryState::Stale { .. } | EntryState::Ready(_) | EntryState::Failed { .. } => {
                entry.become_stale();
            }
        }
        true
    }

    /// Evicts every entry `drop` selects except a read that is requested or running, both of
    /// which still land.
    pub(crate) fn drop_settled(&mut self, mut drop: impl FnMut(&K) -> bool) {
        self.entries.retain(|key, entry| {
            matches!(
                entry,
                EntryState::Requested { .. } | EntryState::Loading { .. }
            ) || !drop(key)
        });
    }

    /// Evicts every entry `drop` selects except a read a worker is running, whose result still
    /// lands. A requested entry goes too: a read still queued for it starts its own attempt when
    /// admitted, and one the scheduler dropped leaves nothing behind.
    pub(crate) fn drop_unadmitted(&mut self, mut drop: impl FnMut(&K) -> bool) {
        self.entries
            .retain(|key, entry| matches!(entry, EntryState::Loading { .. }) || !drop(key));
    }

    /// Takes back the request for `key` whose queued read the scheduler dropped unrun, moving it
    /// to [`EntryState::Stale`] so whoever still watches it asks again. `false` when the key is not
    /// requested.
    pub(crate) fn withdraw(&mut self, key: &K) -> bool {
        let Some(entry @ EntryState::Requested { .. }) = self.entries.get_mut(key) else {
            return false;
        };
        entry.become_stale();
        true
    }

    pub(crate) fn remove(&mut self, key: &K) -> bool {
        self.entries.remove(key).is_some()
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.keys()
    }
}
