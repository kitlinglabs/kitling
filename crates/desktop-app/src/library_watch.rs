//! The Library watch port: what a running watch reports and how the supervisor starts one.
//!
//! The supervisor drives a [`LibraryWatch`] (native `FSEvents` in the app, inert in the verify
//! sandbox) that the composition root's [`LibraryWatcher`] starts. The invalidation vocabulary is
//! the application's: an adapter translates its platform events into [`WatchInvalidation`]s.

use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use async_channel::Receiver;
use engine::{library_runtime::SourceRefreshRequest, usage::ActivityScanRequest};
use runtime::harness_host::HarnessHost;

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct LibraryWatchError(pub String);

pub struct WatchRoots<'a> {
    pub root: &'a std::path::Path,
    pub sources: &'a [PathBuf],
    pub plugins: &'a [PathBuf],
    pub host: &'a HarnessHost,
}

pub trait LibraryWatcher: Send + Sync {
    fn start(
        &self,
        roots: &WatchRoots<'_>,
    ) -> Result<Option<Box<dyn LibraryWatch>>, LibraryWatchError>;
}

pub trait LibraryWatch: Send {
    fn receiver(&self) -> Receiver<()>;
    fn drain_messages(&self) -> Vec<WatchMessage>;
    fn rearm(&mut self) -> Result<(), LibraryWatchError>;
    fn catch_up_invalidation(&self) -> WatchInvalidation;
    fn poll_presence(&mut self) -> Option<WatchInvalidation>;
}

pub struct ManualWatcher;

impl LibraryWatcher for ManualWatcher {
    fn start(
        &self,
        _: &WatchRoots<'_>,
    ) -> Result<Option<Box<dyn LibraryWatch>>, LibraryWatchError> {
        Ok(None)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WatchMessage {
    Event(WatchInvalidation),
    Error(String),
}

#[derive(Debug, Default)]
pub struct PendingWatch {
    trigger: Option<WatchInvalidation>,
    error: Option<String>,
}

impl PendingWatch {
    pub fn merge(&mut self, message: WatchMessage) {
        match message {
            WatchMessage::Error(error) => self.error = Some(error),
            WatchMessage::Event(trigger) => {
                self.trigger =
                    WatchInvalidation::coalesce(self.trigger.take().into_iter().chain([trigger]));
            }
        }
    }

    pub fn take_messages(&mut self) -> Vec<WatchMessage> {
        let mut messages = Vec::with_capacity(2);
        if let Some(error) = self.error.take() {
            messages.push(WatchMessage::Error(error));
        }
        if let Some(trigger) = self.trigger.take() {
            messages.push(WatchMessage::Event(trigger));
        }
        messages
    }
}

/// Locks `mutex`, recovering the guard when a panicking holder poisoned it. Pending watch and
/// delivery state stays consistent across a panic because every holder only replaces fields.
pub fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How often watch-root presence is re-checked.
///
/// Missing source, plugin, activity, and detection
/// roots are detected this way instead of by a parent watch: `FSEvents` streams are always
/// recursive, so a "non-recursive" watch on `~` or a project root still wakes the process for
/// every write anywhere under it.
pub const PRESENCE_POLL_INTERVAL: Duration = Duration::from_secs(30);

/// When the next presence poll is due.
///
/// While automatic work is energy constrained a due check
/// skips the filesystem poll, so presence polling pauses; the first check after the constraint
/// lifts (or after the machine wakes, when the deadline has long passed) polls again.
#[derive(Clone, Copy, Debug)]
pub struct PresencePollSchedule {
    next: Instant,
}

impl PresencePollSchedule {
    #[must_use]
    pub fn starting_at(now: Instant) -> Self {
        Self {
            next: now + PRESENCE_POLL_INTERVAL,
        }
    }

    #[must_use]
    pub const fn deadline(&self) -> Instant {
        self.next
    }

    pub fn take_due(&mut self, now: Instant, energy_constrained: bool) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + PRESENCE_POLL_INTERVAL;
        !energy_constrained
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WatchInvalidation {
    pub library: Option<LibraryWatchChange>,
    pub sources: Option<RootedRequest<SourceRefreshRequest>>,
    pub activity: Option<RootedRequest<ActivityScanRequest>>,
    pub harness_detection_changed: bool,
    /// A harness plugin record, settings file, or the plugin cache changed: only a plugin
    /// observation (stamp-cached, so cheap when nothing it reads changed) follows, never a source
    /// scan.
    pub plugins: bool,
    pub plugin_root_changed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryWatchChange {
    /// None means the affected Resources cannot be bounded safely.
    pub resource_ids: Option<Vec<domain::identifiers::ResourceId>>,
    pub root_changed: bool,
    pub rescan: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RootedRequest<R> {
    pub root_changed: bool,
    pub request: R,
}

impl RootedRequest<SourceRefreshRequest> {
    /// A changed source root cannot be localized, so it always scans every source.
    #[must_use]
    pub const fn sources_root_changed() -> Self {
        Self {
            root_changed: true,
            request: SourceRefreshRequest::full_scan(),
        }
    }

    #[must_use]
    pub const fn source_rescan() -> Self {
        Self {
            root_changed: false,
            request: SourceRefreshRequest::full_scan(),
        }
    }
}

impl RootedRequest<ActivityScanRequest> {
    #[must_use]
    pub const fn activity_rescan(root_changed: bool) -> Self {
        Self {
            root_changed,
            request: ActivityScanRequest::full_scan(),
        }
    }
}

impl WatchInvalidation {
    #[must_use]
    pub const fn continuity_lost() -> Self {
        Self {
            library: Some(LibraryWatchChange {
                resource_ids: None,
                root_changed: true,
                rescan: true,
            }),
            sources: Some(RootedRequest::sources_root_changed()),
            activity: Some(RootedRequest::activity_rescan(true)),
            harness_detection_changed: true,
            plugins: true,
            plugin_root_changed: true,
        }
    }

    #[must_use]
    pub fn coalesce<I>(invalidations: I) -> Option<Self>
    where
        I: IntoIterator<Item = Self>,
    {
        invalidations.into_iter().fold(None, |current, next| {
            let mut current = current.unwrap_or_default();
            current.merge(next);
            Some(current)
        })
    }

    pub fn merge(&mut self, other: Self) {
        merge_library(&mut self.library, other.library);
        merge_rooted(
            &mut self.sources,
            other.sources,
            SourceRefreshRequest::merge,
        );
        merge_rooted(
            &mut self.activity,
            other.activity,
            ActivityScanRequest::merge,
        );
        self.harness_detection_changed |= other.harness_detection_changed;
        self.plugins |= other.plugins;
        self.plugin_root_changed |= other.plugin_root_changed;
    }

    #[must_use]
    pub const fn library_refresh(&self) -> bool {
        self.library.is_some()
    }

    #[must_use]
    pub const fn source_refresh(&self) -> bool {
        self.sources.is_some()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn activity_refresh(&self) -> bool {
        self.activity.is_some()
    }

    #[must_use]
    pub const fn plugin_observation(&self) -> bool {
        self.plugins
    }

    #[must_use]
    pub const fn harness_detection_refresh(&self) -> bool {
        self.harness_detection_changed
    }

    #[must_use]
    pub fn root_changed(&self) -> bool {
        self.library
            .as_ref()
            .is_some_and(|change| change.root_changed)
    }

    #[must_use]
    pub fn needs_source_rearm(&self) -> bool {
        self.root_changed()
            || self
                .sources
                .as_ref()
                .is_some_and(|change| change.root_changed)
    }

    #[must_use]
    pub const fn needs_plugin_rearm(&self) -> bool {
        self.plugin_root_changed
    }

    #[must_use]
    pub fn needs_activity_rearm(&self) -> bool {
        self.activity
            .as_ref()
            .is_some_and(|change| change.root_changed)
    }

    #[must_use]
    pub fn source_refresh_request(&self) -> Option<SourceRefreshRequest> {
        self.sources.as_ref().map(|change| change.request.clone())
    }

    #[must_use]
    pub fn activity_scan_request(&self) -> Option<ActivityScanRequest> {
        self.activity.as_ref().map(|change| change.request.clone())
    }
}

fn merge_library(current: &mut Option<LibraryWatchChange>, incoming: Option<LibraryWatchChange>) {
    let Some(incoming) = incoming else {
        return;
    };
    if let Some(current) = current {
        current.root_changed |= incoming.root_changed;
        current.rescan |= incoming.rescan;
        current.resource_ids = match (current.resource_ids.take(), incoming.resource_ids) {
            (Some(mut ids), Some(incoming)) if !current.root_changed && !current.rescan => {
                ids.extend(incoming);
                ids.sort();
                ids.dedup();
                (ids.len() <= 256).then_some(ids)
            }
            _ => None,
        };
    } else {
        *current = Some(incoming);
    }
}

/// Merges two rooted requests with the engine's own merge. A source request never loses its
/// full scan once a root changed, because [`RootedRequest::sources_root_changed`] carries one.
fn merge_rooted<R>(
    current: &mut Option<RootedRequest<R>>,
    incoming: Option<RootedRequest<R>>,
    merge: impl FnOnce(&mut R, R),
) {
    let Some(incoming) = incoming else {
        return;
    };
    if let Some(current) = current {
        current.root_changed |= incoming.root_changed;
        merge(&mut current.request, incoming.request);
    } else {
        *current = Some(incoming);
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use std::path::{Path, PathBuf};

    use engine::library_runtime::SourceRefreshRequest;

    use super::{LibraryWatchChange, RootedRequest, WatchInvalidation};

    pub fn canonical_write(id: &str) -> WatchInvalidation {
        WatchInvalidation {
            library: Some(LibraryWatchChange {
                resource_ids: Some(vec![crate::test_id(id)]),
                root_changed: false,
                rescan: false,
            }),
            ..WatchInvalidation::default()
        }
    }

    pub fn library_root_replaced() -> WatchInvalidation {
        WatchInvalidation {
            library: Some(LibraryWatchChange {
                resource_ids: None,
                root_changed: true,
                rescan: false,
            }),
            ..WatchInvalidation::default()
        }
    }

    pub fn source_change(root: &Path, edited: &[PathBuf]) -> WatchInvalidation {
        WatchInvalidation {
            sources: Some(RootedRequest {
                root_changed: false,
                request: SourceRefreshRequest::paths([root.to_path_buf()], edited.to_vec()),
            }),
            ..WatchInvalidation::default()
        }
    }

    pub fn plugin_record_change() -> WatchInvalidation {
        WatchInvalidation {
            plugins: true,
            ..WatchInvalidation::default()
        }
    }
}
