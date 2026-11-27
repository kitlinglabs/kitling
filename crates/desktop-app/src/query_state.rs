//! Per-key query state for one Library registration, free of GPUI and storage code.
//!
//! The
//! supervisor owns one cache per Library and windows read it by key. Every read runs under an
//! attempt token checked at publication, so an obsolete worker never replaces a newer attempt.

use std::collections::HashMap;

use runtime::errors::SupervisorError;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct QueryAttemptToken(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QueryLoadState {
    NeverLoaded,
    Loading,
    Ready,
    Stale,
    Refreshing,
    RefreshFailed,
    Failed,
}

/// A key's retained value with its load state. A key the cache does not hold reads as
/// `NeverLoaded`, the same as one that was never requested.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuerySnapshot<T> {
    pub data: Option<T>,
    pub state: QueryLoadState,
    pub error: Option<SupervisorError>,
}

impl<T> QuerySnapshot<T> {
    /// Maps the data, keeping the load state; `None` drops data the caller cannot use.
    pub(crate) fn map<U>(self, map: impl FnOnce(T) -> Option<U>) -> QuerySnapshot<U> {
        QuerySnapshot {
            data: self.data.and_then(map),
            state: self.state,
            error: self.error,
        }
    }
}

struct QueryEntry<V> {
    value: Option<V>,
    state: QueryLoadState,
    error: Option<SupervisorError>,
    attempt: Option<QueryAttemptToken>,
}

impl<V> QueryEntry<V> {
    const fn never_loaded() -> Self {
        Self {
            value: None,
            state: QueryLoadState::NeverLoaded,
            error: None,
            attempt: None,
        }
    }

    /// `retained` while the entry holds a value, `empty` otherwise.
    const fn with_value(&self, retained: QueryLoadState, empty: QueryLoadState) -> QueryLoadState {
        if self.value.is_some() {
            retained
        } else {
            empty
        }
    }
}

/// A query cache read by key. Values are `Arc`s, so a snapshot shares the retained value.
pub(crate) struct QueryCache<K, V> {
    entries: HashMap<K, QueryEntry<V>>,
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
        let entry = self.entries.get(key);
        QuerySnapshot {
            data: entry.and_then(|entry| entry.value.clone()),
            state: entry.map_or(QueryLoadState::NeverLoaded, |entry| entry.state),
            error: entry.and_then(|entry| entry.error.clone()),
        }
    }

    /// Starts a read of `key`; `Err` holds the attempt already in flight for it.
    pub(crate) fn begin_attempt(&mut self, key: K) -> Result<QueryAttemptToken, QueryAttemptToken> {
        let entry = self
            .entries
            .entry(key)
            .or_insert(QueryEntry::never_loaded());
        if let Some(in_flight) = entry.attempt {
            return Err(in_flight);
        }
        self.next_attempt = self.next_attempt.wrapping_add(1);
        let attempt = QueryAttemptToken(self.next_attempt);
        entry.attempt = Some(attempt);
        entry.state = entry.with_value(QueryLoadState::Refreshing, QueryLoadState::Loading);
        entry.error = None;
        Ok(attempt)
    }

    /// Holds `key` without starting a read, so the next invalidation reaches it.
    pub(crate) fn retain_key(&mut self, key: K) {
        self.entries
            .entry(key)
            .or_insert(QueryEntry::never_loaded());
    }

    /// The retained value of `key`, so a caller can move it out and extend it in place.
    pub(crate) fn value_mut(&mut self, key: &K) -> Option<&mut Option<V>> {
        Some(&mut self.entries.get_mut(key)?.value)
    }

    /// Whether `key` is retained without current data and no read of it is in flight.
    pub(crate) fn needs_revalidation(&self, key: &K) -> bool {
        self.entries.get(key).is_some_and(|entry| {
            entry.attempt.is_none()
                && matches!(
                    entry.state,
                    QueryLoadState::Stale | QueryLoadState::NeverLoaded
                )
        })
    }

    pub(crate) fn accepts_attempt(&self, key: &K, attempt: QueryAttemptToken) -> bool {
        self.entries
            .get(key)
            .is_some_and(|entry| entry.attempt == Some(attempt))
    }

    /// Settles `attempt` with `value`; `false` when the attempt is no longer current.
    pub(crate) fn publish(&mut self, key: &K, attempt: QueryAttemptToken, value: V) -> bool {
        self.settle(key, attempt, Ok(value))
    }

    /// Settles `attempt` with `error`, keeping any retained value.
    pub(crate) fn fail(
        &mut self,
        key: &K,
        attempt: QueryAttemptToken,
        error: SupervisorError,
    ) -> bool {
        self.settle(key, attempt, Err(error))
    }

    fn settle(
        &mut self,
        key: &K,
        attempt: QueryAttemptToken,
        result: Result<V, SupervisorError>,
    ) -> bool {
        let Some(entry) = self
            .entries
            .get_mut(key)
            .filter(|entry| entry.attempt == Some(attempt))
        else {
            return false;
        };
        entry.attempt = None;
        (entry.state, entry.error) = match result {
            Ok(value) => {
                entry.value = Some(value);
                (QueryLoadState::Ready, None)
            }
            Err(error) => (
                entry.with_value(QueryLoadState::RefreshFailed, QueryLoadState::Failed),
                Some(error),
            ),
        };
        true
    }

    /// Invalidates a key and retires its in-flight attempt. A worker holding the old token can
    /// finish, but publication is rejected because the token is no longer current.
    pub(crate) fn invalidate(&mut self, key: &K) -> bool {
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        entry.attempt = None;
        entry.state = entry.with_value(QueryLoadState::Stale, QueryLoadState::NeverLoaded);
        entry.error = None;
        true
    }

    /// Drops every settled entry `drop` selects. An entry with a read in flight stays, so its
    /// result still reaches the window waiting for it.
    pub(crate) fn drop_settled(&mut self, mut drop: impl FnMut(&K) -> bool) {
        self.entries
            .retain(|key, entry| entry.attempt.is_some() || !drop(key));
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.keys()
    }
}
