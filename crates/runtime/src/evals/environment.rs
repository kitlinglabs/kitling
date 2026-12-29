//! What an eval run reads from the machine, and the harnesses it can use there.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use domain::eval_suite::EvalEffort;
use domain::harness::HarnessId;
use eval_runner::catalog::{CatalogError, CatalogModel, model_catalog};
use eval_runner::probe::{HarnessSetup, ProbeError, probe};
use harnesses::trial::Env;

use super::waits::{RunBudget, WaitSeams};

type Lookup = dyn Fn(&str) -> Option<OsString> + Send + Sync;

pub(super) type Probe =
    dyn Fn(HarnessId, Env<'_>) -> Result<HarnessSetup, ProbeError> + Send + Sync;

type Catalog =
    dyn Fn(&HarnessSetup, Env<'_>) -> Result<Vec<CatalogModel>, CatalogError> + Send + Sync;

/// What a run reads from the machine.
///
/// Environment variables (the child's allowlist, `PATH` and `HOME` for finding harnesses), how
/// harnesses are probed, where scratch folders go, how a paused run waits ([`WaitSeams`]), and
/// the run's token budget.
#[derive(Clone)]
pub struct EvalEnvironment {
    lookup: Arc<Lookup>,
    pub(super) probe: Arc<Probe>,
    catalog: Arc<Catalog>,
    pub(super) scratch_root: PathBuf,
    pub(super) waits: WaitSeams,
    pub(super) budget: RunBudget,
}

impl EvalEnvironment {
    /// This process's environment, temporary folder and clock, with no token budget. Its
    /// harnesses are probed through this process's [`ProbeCache`], so Set up evals, planning
    /// and the model judge share one answer per harness while it is fresh.
    #[must_use]
    pub fn of_process() -> Self {
        Self {
            lookup: Arc::new(|name| std::env::var_os(name)),
            probe: Arc::new(|harness, env| ProbeCache::of_process().probe(harness, env, probe)),
            catalog: Arc::new(model_catalog),
            scratch_root: std::env::temp_dir(),
            waits: WaitSeams::of_process(),
            budget: RunBudget::default(),
        }
    }

    /// An environment whose harnesses are `setups` (any other is not installed), listing no
    /// models, with no variables but `PATH`, and scratch folders under `scratch_root`: how tests
    /// and embedders run trials against stand-in harnesses.
    #[must_use]
    pub fn with_harnesses(setups: Vec<HarnessSetup>, scratch_root: PathBuf) -> Self {
        Self {
            lookup: Arc::new(|name| (name == "PATH").then(|| "/usr/bin:/bin".into())),
            probe: Arc::new(move |harness, _| {
                setups
                    .iter()
                    .find(|setup| setup.harness == harness)
                    .cloned()
                    .ok_or_else(|| ProbeError::NotInstalled {
                        harness,
                        command: harness.wire_value().to_owned(),
                    })
            }),
            catalog: Arc::new(|_, _| Ok(Vec::new())),
            scratch_root,
            waits: WaitSeams::of_process(),
            budget: RunBudget::default(),
        }
    }

    #[must_use]
    pub fn with_run_budget(mut self, budget: RunBudget) -> Self {
        self.budget = budget;
        self
    }

    #[must_use]
    pub fn with_wait_seams(mut self, waits: WaitSeams) -> Self {
        self.waits = waits;
        self
    }

    pub(super) fn lookup(&self) -> impl Fn(&str) -> Option<OsString> + Sync + '_ {
        |name| (self.lookup)(name)
    }
}

/// How long a harness's probe answer serves before the harness is probed again: an install or
/// upgrade shows within it, or at once with [`forget_harness_probes`] (Settings › Evals'
/// Refresh).
pub const PROBE_FRESH_FOR: Duration = Duration::from_mins(5);

/// Harness probe answers, each kept for [`PROBE_FRESH_FOR`]: a probe starts the harness's
/// version command, which can take seconds, and every run start, judge and Set up evals asked
/// for one before.
#[derive(Default)]
pub struct ProbeCache(Mutex<BTreeMap<HarnessId, HeldProbe>>);

type HeldProbe = (std::time::Instant, Result<HarnessSetup, ProbeError>);

impl ProbeCache {
    pub fn of_process() -> &'static Self {
        static PROCESS: std::sync::OnceLock<ProbeCache> = std::sync::OnceLock::new();
        PROCESS.get_or_init(Self::default)
    }

    /// `harness`'s answer: the one held while it is fresh, else `probe`'s, which is kept. The
    /// lock isn't held while `probe` runs, so two callers may both probe a stale harness; the
    /// later answer is kept.
    pub fn probe(
        &self,
        harness: HarnessId,
        env: Env<'_>,
        probe: impl FnOnce(HarnessId, Env<'_>) -> Result<HarnessSetup, ProbeError>,
    ) -> Result<HarnessSetup, ProbeError> {
        self.probe_at(harness, env, std::time::Instant::now(), probe)
    }

    pub(super) fn probe_at(
        &self,
        harness: HarnessId,
        env: Env<'_>,
        now: std::time::Instant,
        probe: impl FnOnce(HarnessId, Env<'_>) -> Result<HarnessSetup, ProbeError>,
    ) -> Result<HarnessSetup, ProbeError> {
        if let Some((at, answer)) = self.held().get(&harness)
            && now.saturating_duration_since(*at) < PROBE_FRESH_FOR
        {
            return answer.clone();
        }
        let answer = probe(harness, env);
        self.held().insert(harness, (now, answer.clone()));
        answer
    }

    pub fn forget(&self) {
        self.held().clear();
    }

    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<HarnessId, HeldProbe>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub fn forget_harness_probes() {
    ProbeCache::of_process().forget();
}

#[derive(Clone, Debug)]
pub struct EvalHarness {
    pub harness: HarnessId,
    /// The version installed here, or why it can't run evals.
    pub probed: Result<String, ProbeError>,
    pub models: Vec<CatalogModel>,
}

impl EvalHarness {
    #[must_use]
    pub fn of(harness: HarnessId, version: Option<String>) -> Self {
        Self {
            harness,
            probed: version.ok_or_else(|| ProbeError::NotInstalled {
                harness,
                command: harness.wire_value().to_owned(),
            }),
            models: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_models(mut self, models: Vec<CatalogModel>) -> Self {
        self.models = models;
        self
    }

    #[must_use]
    pub fn takes_effort(&self) -> bool {
        headless_spec(self.harness).is_some_and(|headless| !headless.effort_args.is_empty())
    }

    /// The effort levels the harness takes, lowest first (its spec's `effort_levels`): what a
    /// model its catalog doesn't describe, or a typed model id, is offered.
    #[must_use]
    pub fn effort_levels(&self) -> Vec<EvalEffort> {
        headless_spec(self.harness)
            .into_iter()
            .flat_map(|headless| &headless.effort_levels)
            .filter_map(|level| EvalEffort::new(level.as_str()).ok())
            .collect()
    }

    #[must_use]
    pub fn efforts_for(&self, model: &str) -> Vec<EvalEffort> {
        if !self.takes_effort() {
            return Vec::new();
        }
        self.models
            .iter()
            .find(|listed| listed.id == model)
            .and_then(|listed| listed.efforts.clone())
            .unwrap_or_else(|| self.effort_levels())
    }
}

fn headless_spec(harness: HarnessId) -> Option<&'static harnesses::spec::HeadlessSpec> {
    harnesses::spec::spec(harness).headless.as_ref()
}

pub fn headless_harnesses() -> impl Iterator<Item = HarnessId> {
    HarnessId::BUILT_IN
        .into_iter()
        .filter(|harness| harnesses::spec::spec(*harness).headless.is_some())
}

/// Every harness evals can run in, each probed for its version and, once found, its models.
///
/// It starts each harness's version and catalog commands (each bounded by its own timeout, the
/// catalogs side by side), so it runs off the UI thread. A catalog that can't be read lists no
/// models.
#[must_use]
pub fn eval_harnesses(environment: &EvalEnvironment) -> Vec<EvalHarness> {
    let lookup = environment.lookup();
    let probed: Vec<_> = headless_harnesses()
        .map(|harness| (harness, (environment.probe)(harness, &lookup)))
        .collect();
    let listed: Vec<Vec<CatalogModel>> = std::thread::scope(|scope| {
        #[expect(
            clippy::needless_collect,
            reason = "every catalog starts before any is joined, so they run side by side"
        )]
        let listing: Vec<_> = probed
            .iter()
            .map(|(_, setup)| {
                setup.as_ref().ok().map(|setup| {
                    let lookup = &lookup;
                    scope.spawn(move || (environment.catalog)(setup, lookup))
                })
            })
            .collect();
        listing
            .into_iter()
            .zip(&probed)
            .map(
                |(listing, (harness, _))| match listing.map(std::thread::ScopedJoinHandle::join) {
                    None => Vec::new(),
                    Some(Ok(Ok(models))) => models,
                    Some(Ok(Err(error))) => {
                        tracing::warn!(?harness, %error, "the harness's models couldn't be listed");
                        Vec::new()
                    }
                    Some(Err(_)) => {
                        tracing::warn!(?harness, "listing the harness's models panicked");
                        Vec::new()
                    }
                },
            )
            .collect()
    });
    probed
        .into_iter()
        .zip(listed)
        .map(|((harness, setup), models)| EvalHarness {
            harness,
            probed: setup.map(|setup| setup.version),
            models,
        })
        .collect()
}
