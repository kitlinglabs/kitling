//! Per-key query state for one Library registration, free of GPUI and storage code.
//!
//! An attempt starts only when a worker admits a read, under a token checked at publication, so
//! an obsolete worker never replaces a newer attempt and a request the scheduler drops never
//! leaves a key loading. An admitted read invalidated in flight stays pending; its completion
//! ([`ReadCompletion::RerunNeeded`]) is the one trigger for the fresh read.

use std::collections::HashMap;

use runtime::errors::SupervisorError;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct QueryAttemptToken(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReadCompletion {
    /// An unknown, already-settled, or superseded attempt.
    Ignored,
    Published,
    /// Invalidated in flight: the result was discarded and the entry is stale. The caller starts,
    /// or lets its watchers ask for, the single fresh read.
    RerunNeeded,
}

/// A key invalidated before any read settled is [`Self::Stale`] with `retained: None`, never
/// [`Self::Unrequested`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuerySnapshot<T> {
    /// Also a page window not covered by the retained prefix.
    Unrequested,
    /// Queued, running, or invalidated while running and about to be read again. Watchers wait
    /// rather than ask again.
    Loading {
        retained: Option<T>,
    },
    /// Invalidated with no read pending.
    Stale {
        retained: Option<T>,
    },
    Ready(T),
    Failed {
        retained: Option<T>,
        error: SupervisorError,
    },
}

impl<T> QuerySnapshot<T> {
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Ready(_))
    }

    #[must_use]
    pub const fn is_loading(&self) -> bool {
        matches!(self, Self::Loading { .. })
    }

    #[must_use]
    pub const fn is_stale(&self) -> bool {
        matches!(self, Self::Stale { .. })
    }

    /// The current or retained value.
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

    #[must_use]
    pub fn ready_data(self) -> Option<T> {
        match self {
            Self::Ready(data) => Some(data),
            Self::Unrequested | Self::Loading { .. } | Self::Stale { .. } | Self::Failed { .. } => {
                None
            }
        }
    }

    #[must_use]
    pub const fn error(&self) -> Option<&SupervisorError> {
        match self {
            Self::Failed { error, .. } => Some(error),
            Self::Unrequested | Self::Loading { .. } | Self::Stale { .. } | Self::Ready(_) => None,
        }
    }

    /// A [`Self::Ready`] value the mapped view cannot serve (`None`) degrades to
    /// [`Self::Unrequested`].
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QueryPhase {
    Unrequested,
    Loading,
    Stale,
    Ready,
    Failed,
}

impl QueryPhase {
    pub(crate) const fn awaits_read(self) -> bool {
        matches!(self, Self::Loading | Self::Stale)
    }

    /// A failed read is tried again only when asked, never when its failure is delivered.
    pub(crate) const fn starts_read_when_asked(self) -> bool {
        matches!(self, Self::Unrequested | Self::Stale | Self::Failed)
    }
}

enum EntryState<V> {
    /// Not admitted yet. Evictable, since a queued read admitted later starts its own attempt.
    Requested {
        retained: Option<V>,
    },
    Loading {
        retained: Option<V>,
        attempt: QueryAttemptToken,
    },
    /// Its completion is discarded and starts the fresh read, unless a newer attempt replaced it
    /// first.
    InvalidatedInFlight {
        retained: Option<V>,
        retired: QueryAttemptToken,
    },
    Stale {
        retained: Option<V>,
    },
    Ready(V),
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

    fn replace_retaining(&mut self, next: impl FnOnce(Option<V>) -> Self) {
        let retained = std::mem::replace(self, Self::Stale { retained: None }).into_retained();
        *self = next(retained);
    }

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

    pub(crate) fn phase(&self, key: &K) -> QueryPhase {
        self.entries
            .get(key)
            .map_or(QueryPhase::Unrequested, EntryState::phase)
    }

    /// `false` when a read is already pending, so the caller's request joins that one.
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

    /// `Err` carries the attempt already running for `key`, which the worker then shares.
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

    /// A requested read stays requested: it has not run yet, so it reads after this change.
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

    /// Keeps requested and running reads, which still land.
    pub(crate) fn drop_settled(&mut self, mut drop: impl FnMut(&K) -> bool) {
        self.entries.retain(|key, entry| {
            matches!(
                entry,
                EntryState::Requested { .. } | EntryState::Loading { .. }
            ) || !drop(key)
        });
    }

    /// Keeps running reads only: a requested read still queued starts its own attempt when
    /// admitted.
    pub(crate) fn drop_unadmitted(&mut self, mut drop: impl FnMut(&K) -> bool) {
        self.entries
            .retain(|key, entry| matches!(entry, EntryState::Loading { .. }) || !drop(key));
    }

    /// For a read the scheduler dropped unrun: whoever still watches the key asks again.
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
