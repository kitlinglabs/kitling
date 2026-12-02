//! The harness plugin inventory one Library keeps (sources plan, Phase 8), next to the source
//! inventory.
//!
//! [`PluginCache::read`] reads the plugin records through [`harnesses::plugins::read_plugins`],
//! comparing against the last committed observation so an unchanged one reads only stamps.
//! [`PluginCache::snapshot`] reads nothing, so delivery decisions never touch a record;
//! [`PluginCache::peek`] is its display-only twin.
//! [`PluginCache::read`] and [`PluginCache::commit`] split an observation so a cancelled or failed
//! operation commits nothing and its retry still reports the change.

use engine::plugin_provision::{ObservedPlugins, PluginInventory};
use harnesses::inventory::HarnessEnvironment;
use harnesses::plugins::{PluginRead, PluginReadState, read_plugins};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use domain::{harness::HarnessId, library::Project};

/// Failed plugin observations in a row after which a Library stops waiting for its plugins.
///
/// A Library that has never observed them then records that no plugin provides anything, so
/// every Target is delivered (a duplicate copy rather than none for the whole session).
pub const MAX_PLUGIN_OBSERVATION_FAILURES: u32 = 4;

/// What the plugin cache tells the runtime's scheduler.
///
/// Whether a committed observation changed what plugins provide, not yet reconciled, and how
/// many observations in a row failed. It is shared between the plugin cache, which sets it, and
/// the runtime, which takes the change when it settles any maintenance work (so a change
/// survives an observation whose result was superseded after it committed) and backs off its
/// retries by the failures.
#[derive(Clone, Debug, Default)]
pub struct PluginChanges {
    changed: Arc<AtomicBool>,
    failures: Arc<AtomicU32>,
    /// Whether the inventory is the fallback (no plugin provides anything) rather than one
    /// observed, so a slow retry keeps observing until one commits.
    fallback: Arc<AtomicBool>,
    /// Whether a slow retry of the fallback is already scheduled.
    fallback_retry_pending: Arc<AtomicBool>,
    /// Whether what a display peeked changed though nothing must reconcile: the first
    /// observation found plugins after a list was shown without them.
    display_changed: Arc<AtomicBool>,
    /// Whether a committed observation read plugins Kitling may bring in on its own, or update
    /// from their harness's files, so an adoption run is due.
    adoption_due: Arc<AtomicBool>,
}

impl PluginChanges {
    /// Whether a change waits, clearing it.
    #[must_use]
    pub fn take(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    /// Plugin observations that failed since the last one that committed.
    #[must_use]
    pub fn failures(&self) -> u32 {
        self.failures.load(Ordering::Acquire)
    }

    /// Whether a display must be shown again though nothing reconciles, clearing it.
    #[must_use]
    pub fn take_display(&self) -> bool {
        self.display_changed.swap(false, Ordering::AcqRel)
    }

    /// Whether an adoption run is due, clearing it.
    #[must_use]
    pub fn take_adoption(&self) -> bool {
        self.adoption_due.swap(false, Ordering::AcqRel)
    }

    /// Whether the inventory is the fallback after observations kept failing.
    #[must_use]
    pub fn in_fallback(&self) -> bool {
        self.fallback.load(Ordering::Acquire)
    }

    /// Claims the one slow retry of the fallback: true when the inventory is the fallback and no
    /// slow retry is scheduled yet. [`Self::release_fallback_retry`] ends the claim.
    #[must_use]
    pub fn claim_fallback_retry(&self) -> bool {
        self.in_fallback() && !self.fallback_retry_pending.swap(true, Ordering::AcqRel)
    }

    /// Ends a claim of [`Self::claim_fallback_retry`] once its retry is admitted.
    pub fn release_fallback_retry(&self) {
        self.fallback_retry_pending.store(false, Ordering::Release);
    }

    fn record(&self) {
        self.changed.store(true, Ordering::Release);
    }
}

#[derive(Debug, Default)]
struct CacheState {
    inventory: Arc<PluginInventory>,
    /// Whether a delivery decision consulted the inventory before the first observation, so
    /// that observation must reconcile again what it deferred.
    consulted_unobserved: bool,
    /// Whether a display peeked at the inventory before the first observation, so that
    /// observation shows it again when it finds plugins.
    peeked_unobserved: bool,
    read: PluginReadState,
}

/// What one observation read, not yet committed.
#[derive(Debug)]
pub struct PluginObservation(PluginRead);

/// The plugin inventory one Library keeps, shared by every execution lane.
#[derive(Clone, Debug, Default)]
pub struct PluginCache {
    state: Arc<Mutex<CacheState>>,
    changes: PluginChanges,
}

impl PluginCache {
    /// A cache that records its changes in `changes`.
    #[must_use]
    pub fn with_changes(changes: PluginChanges) -> Self {
        Self {
            state: Arc::default(),
            changes,
        }
    }

    /// Locks the cache. A panic while holding it may have left its stamps ahead of its
    /// inventory, so a poisoned cache forgets the stamps (the next observation reads every record
    /// again) and keeps the inventory, which is only ever replaced whole.
    fn lock(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(|poisoned| {
            let mut state = poisoned.into_inner();
            state.read = PluginReadState::default();
            self.state.clear_poison();
            state
        })
    }

    /// The inventory as last observed. Reads no file.
    #[must_use]
    pub fn snapshot(&self) -> Arc<PluginInventory> {
        let mut state = self.lock();
        if *state.inventory == PluginInventory::NotObserved {
            state.consulted_unobserved = true;
        }
        Arc::clone(&state.inventory)
    }

    /// The inventory as last observed, for a display that does not decide delivery: unlike
    /// [`Self::snapshot`], consulting it before the first observation does not make that
    /// observation reconcile again. Reads no file.
    #[must_use]
    pub fn peek(&self) -> Arc<PluginInventory> {
        let mut state = self.lock();
        if *state.inventory == PluginInventory::NotObserved {
            state.peeked_unobserved = true;
        }
        Arc::clone(&state.inventory)
    }

    /// Whether an observation has committed. Unlike [`Self::snapshot`], it records no
    /// consultation and reads no file.
    #[must_use]
    pub fn is_observed(&self) -> bool {
        *self.lock().inventory != PluginInventory::NotObserved
    }

    /// Reads the plugin records of every harness in `active`, with the settings of `projects`
    /// (only trusted Projects), unless nothing they name changed since the last committed
    /// observation (`None`). Changes nothing until [`Self::commit`]. The lock is held only to
    /// copy the last observation's state, never while the filesystem is read.
    #[must_use]
    pub fn read(
        &self,
        environment: &HarnessEnvironment,
        active: &[HarnessId],
        projects: &[Project],
    ) -> Option<PluginObservation> {
        let previous = {
            let state = self.lock();
            (*state.inventory != PluginInventory::NotObserved).then(|| state.read.clone())
        };
        read_plugins(environment, active, projects, previous.as_ref()).map(PluginObservation)
    }

    /// Commits an observation [`Self::read`] returned. Returns whether Resources must reconcile
    /// again (and records it in this cache's [`PluginChanges`]): the inventory changed, or this
    /// is the first observation and a delivery decision already waited for it.
    #[must_use]
    pub fn commit(&self, observation: Option<PluginObservation>) -> bool {
        self.changes.failures.store(0, Ordering::Release);
        self.changes.fallback.store(false, Ordering::Release);
        let Some(PluginObservation(read)) = observation else {
            return false;
        };
        // Only an observation that read the records finds something new to bring in or update:
        // every candidate an earlier run left is followed, declined, or failed on the same files.
        let inventory = PluginInventory::Observed(read.plugins);
        if engine::plugin_provision::user_plugins(&inventory)
            .iter()
            .any(|plugin| plugin.repository.is_some())
        {
            self.changes.adoption_due.store(true, Ordering::Release);
        }
        self.install(inventory, read.state)
    }

    fn install(&self, inventory: PluginInventory, read: PluginReadState) -> bool {
        let finds_plugins = !inventory.members().is_empty();
        let inventory = Arc::new(inventory);
        let mut state = self.lock();
        state.read = read;
        let (changed, display_changed) = match &*state.inventory {
            PluginInventory::NotObserved => (
                std::mem::take(&mut state.consulted_unobserved),
                std::mem::take(&mut state.peeked_unobserved) && finds_plugins,
            ),
            current @ PluginInventory::Observed(_) => (*current != *inventory, false),
        };
        state.inventory = inventory;
        drop(state);
        if changed {
            self.changes.record();
        } else if display_changed {
            self.changes.display_changed.store(true, Ordering::Release);
        }
        changed
    }

    /// Records an observation that failed before it could read the records. After
    /// [`MAX_PLUGIN_OBSERVATION_FAILURES`] in a row with nothing ever observed, it commits that
    /// no plugin provides anything, so what waited is delivered. Returns whether it did.
    #[must_use]
    pub fn record_failure(&self) -> bool {
        let failures = self.changes.failures.fetch_add(1, Ordering::AcqRel) + 1;
        failures >= MAX_PLUGIN_OBSERVATION_FAILURES && !self.is_observed() && {
            // Nothing was read, so the next observation compares against no stamps and
            // reads everything again.
            let _ = self.install(
                PluginInventory::Observed(ObservedPlugins::default()),
                PluginReadState::default(),
            );
            self.changes.fallback.store(true, Ordering::Release);
            true
        }
    }

    /// [`Self::read`] then [`Self::commit`].
    #[must_use]
    pub fn observe(
        &self,
        environment: &HarnessEnvironment,
        active: &[HarnessId],
        projects: &[Project],
    ) -> bool {
        let observation = self.read(environment, active, projects);
        self.commit(observation)
    }
}

#[cfg(test)]
mod tests {
    //! Cache semantics over a fixture harness home (never the real `~/.claude`).

    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Fixture {
        _dir: tempfile::TempDir,
        home: PathBuf,
        environment: HarnessEnvironment,
    }

    fn write(path: &Path, text: &str) -> TestResult {
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        fs::write(path, text)?;
        Ok(())
    }

    /// A Claude Code home with `acme-tools@acme` installed for the user and enabled.
    fn fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().canonicalize()?.join("home");
        let folder = home.join(".claude/plugins/cache/acme/acme-tools/1.0.0");
        write(
            &folder.join("skills/release-notes/SKILL.md"),
            "---\nname: release-notes\ndescription: Notes\n---\n\n# Notes\n",
        )?;
        write(
            &home.join(".claude/plugins/installed_plugins.json"),
            &format!(
                "{{\"version\": 2, \"plugins\": {{\"acme-tools@acme\": [{{\"scope\": \"user\", \
                 \"installPath\": {:?}}}]}}}}",
                folder.display().to_string()
            ),
        )?;
        let fixture = Fixture {
            environment: HarnessEnvironment::for_home(&home),
            home,
            _dir: dir,
        };
        fixture.enable(true)?;
        Ok(fixture)
    }

    impl Fixture {
        fn enable(&self, enabled: bool) -> TestResult {
            write(
                &self.home.join(".claude/settings.json"),
                &format!("{{\"enabledPlugins\": {{\"acme-tools@acme\": {enabled}}}}}"),
            )
        }
    }

    const ACTIVE: [HarnessId; 1] = [HarnessId::ClaudeCode];

    #[test]
    fn an_unchanged_observation_reports_no_change() -> TestResult {
        let fixture = fixture()?;
        let cache = PluginCache::default();
        // A delivery decision waited for the first observation, so it reports a change.
        assert_eq!(*cache.snapshot(), PluginInventory::NotObserved);
        assert!(cache.observe(&fixture.environment, &ACTIVE, &[]));
        assert!(cache.read(&fixture.environment, &ACTIVE, &[]).is_none());
        assert!(!cache.observe(&fixture.environment, &ACTIVE, &[]));

        // The snapshot is what was observed, whatever the records say since.
        fixture.enable(false)?;
        assert!(
            !cache.snapshot().members().is_empty(),
            "the snapshot reads no record"
        );
        assert!(cache.observe(&fixture.environment, &ACTIVE, &[]));
        assert_eq!(cache.snapshot().members(), []);
        Ok(())
    }

    /// A panic while holding the cache may leave its stamps ahead of its inventory, so a poisoned
    /// cache forgets its stamps and the next observation reads every record again.
    #[test]
    fn a_poisoned_cache_reads_every_record_again() -> TestResult {
        let fixture = fixture()?;
        let cache = PluginCache::default();
        let _ = cache.observe(&fixture.environment, &ACTIVE, &[]);
        assert!(cache.read(&fixture.environment, &ACTIVE, &[]).is_none());
        let panicked = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _state = cache.lock();
                    panic!("panic mid-update");
                })
                .join()
        });
        assert!(panicked.is_err());

        assert!(
            cache.read(&fixture.environment, &ACTIVE, &[]).is_some(),
            "a poisoned cache trusted its stamps"
        );
        assert!(!cache.state.is_poisoned());
        Ok(())
    }

    #[test]
    fn an_observation_that_is_not_committed_is_reported_again() -> TestResult {
        let fixture = fixture()?;
        let cache = PluginCache::default();
        let _ = cache.snapshot();
        assert!(cache.observe(&fixture.environment, &ACTIVE, &[]));

        // The operation was cancelled after reading: nothing is committed, so the retry still
        // sees the change.
        fixture.enable(false)?;
        let cancelled = cache.read(&fixture.environment, &ACTIVE, &[]);
        assert!(cancelled.is_some());
        drop(cancelled);
        assert_ne!(cache.snapshot().members(), []);
        assert!(cache.observe(&fixture.environment, &ACTIVE, &[]));
        assert_eq!(cache.snapshot().members(), []);
        Ok(())
    }

    #[test]
    fn a_first_observation_reports_a_change_only_when_a_decision_waited_for_it() -> TestResult {
        let fixture = fixture()?;
        let unconsulted = PluginCache::default();
        assert!(!unconsulted.observe(&fixture.environment, &ACTIVE, &[]));
        assert_ne!(unconsulted.snapshot().members(), []);

        let consulted = PluginCache::default();
        assert_eq!(*consulted.snapshot(), PluginInventory::NotObserved);
        assert!(
            consulted.observe(&fixture.environment, &[], &[]),
            "observed none"
        );
        assert_eq!(
            *consulted.snapshot(),
            PluginInventory::Observed(ObservedPlugins::default())
        );
        Ok(())
    }

    /// A list that peeked before the first observation is shown again when that observation
    /// finds plugins, without reconciling: no delivery decision waited for it.
    #[test]
    fn a_first_observation_after_a_peek_refreshes_the_display_only() -> TestResult {
        let fixture = fixture()?;
        let changes = PluginChanges::default();
        let cache = PluginCache::with_changes(changes.clone());
        assert_eq!(*cache.peek(), PluginInventory::NotObserved);
        assert!(
            !cache.observe(&fixture.environment, &ACTIVE, &[]),
            "nothing reconciles"
        );
        assert!(!changes.take());
        assert!(changes.take_display(), "the peeked list is shown again");
        assert!(!changes.take_display());

        // A first observation that finds no plugin leaves the peeked list as it was.
        let empty = PluginCache::with_changes(PluginChanges::default());
        let _ = empty.peek();
        assert!(!empty.observe(&fixture.environment, &[], &[]));
        assert!(!empty.changes.take_display());

        // Unpeeked, nothing asks for a refresh.
        let unpeeked = PluginCache::with_changes(PluginChanges::default());
        assert!(!unpeeked.observe(&fixture.environment, &ACTIVE, &[]));
        assert!(!unpeeked.changes.take_display());
        Ok(())
    }

    /// Observations that keep failing stop deferral: after the bound, nothing counts as
    /// provided and the change is reported so what waited is delivered.
    #[test]
    fn repeated_failures_fall_back_to_no_plugin() -> TestResult {
        let fixture = fixture()?;
        let changes = PluginChanges::default();
        let cache = PluginCache::with_changes(changes.clone());
        let _ = cache.snapshot();
        for failure in 1..MAX_PLUGIN_OBSERVATION_FAILURES {
            assert!(!cache.record_failure());
            assert_eq!(changes.failures(), failure);
            assert!(!cache.is_observed(), "still waiting after {failure}");
        }
        assert!(cache.record_failure());
        assert_eq!(
            *cache.snapshot(),
            PluginInventory::Observed(ObservedPlugins::default())
        );
        assert!(changes.take(), "what waited reconciles");
        assert!(changes.in_fallback());
        assert!(changes.claim_fallback_retry());
        assert!(!changes.claim_fallback_retry(), "one slow retry at a time");
        changes.release_fallback_retry();

        // A later observation reads everything and resets the count.
        assert!(cache.observe(&fixture.environment, &ACTIVE, &[]));
        assert_eq!(changes.failures(), 0);
        assert!(!changes.in_fallback());
        assert!(!changes.claim_fallback_retry());
        assert_ne!(cache.snapshot().members(), []);

        // Once observed, failures keep the last inventory.
        for _ in 0..MAX_PLUGIN_OBSERVATION_FAILURES {
            assert!(!cache.record_failure());
        }
        assert_ne!(cache.snapshot().members(), []);
        Ok(())
    }
}
