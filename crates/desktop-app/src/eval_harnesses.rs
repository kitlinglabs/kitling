//! Which AI harnesses Set up evals offers (docs/evals-plan.md, "What the person chooses").
//!
//! It lists every harness with a headless mode, each probed for whether it is installed and its
//! version (`runtime::evals::eval_harnesses`).
//!
//! A probe starts each harness's version command, so it runs on a thread of its own, never on
//! the foreground. The verify sandbox and tests install fixed answers, so no process is ever
//! spawned there; with nothing installed, no harness is found.

use std::rc::Rc;

#[cfg(any(test, feature = "test-support", feature = "verify"))]
use domain::harness::HarnessId;
use gpui::{App, AppContext as _, Global, Task};
use runtime::evals::EvalHarness;

/// Probes the harnesses evals can run in.
pub trait HarnessProbe {
    /// Every harness with a headless mode, each installed (with its version) or not.
    fn probe(&self, cx: &App) -> Task<Vec<EvalHarness>>;
}

/// The app's probe.
#[derive(Clone)]
pub struct EvalHarnesses(Rc<dyn HarnessProbe>);

impl Global for EvalHarnesses {}

impl EvalHarnesses {
    /// `probe`, as installed in tests.
    #[must_use]
    pub fn new(probe: Rc<dyn HarnessProbe>) -> Self {
        Self(probe)
    }

    /// Installs the production probe: this process's environment.
    pub fn install(cx: &mut App) {
        cx.set_global(Self::new(Rc::new(ProcessProbe)));
    }

    /// Installs fixed answers for a sandboxed process (`kitling-desktop verify`, scenario
    /// tests): `installed` are installed at their versions, every other harness isn't.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub fn install_fixed(installed: Vec<(HarnessId, &'static str)>, cx: &mut App) {
        cx.set_global(Self::new(Rc::new(FixedProbe(installed))));
    }

    /// Probes the harnesses; none when no probe is installed.
    pub fn probe(cx: &App) -> Task<Vec<EvalHarness>> {
        cx.try_global::<Self>()
            .map_or_else(|| Task::ready(Vec::new()), |probe| probe.0.probe(cx))
    }
}

/// This process's harnesses, on a thread of its own.
struct ProcessProbe;

impl HarnessProbe for ProcessProbe {
    fn probe(&self, cx: &App) -> Task<Vec<EvalHarness>> {
        let (answer, answered) = async_channel::bounded(1);
        let started = std::thread::Builder::new()
            .name("kitling-eval-harnesses".to_owned())
            .spawn(move || {
                let environment = runtime::evals::EvalEnvironment::of_process();
                let _ = answer.send_blocking(runtime::evals::eval_harnesses(&environment));
            });
        if let Err(error) = started {
            tracing::warn!(%error, "the harness probe couldn't start");
            return Task::ready(Vec::new());
        }
        cx.background_spawn(async move { answered.recv().await.unwrap_or_default() })
    }
}

/// Fixed answers: the listed harnesses are installed, the rest aren't.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
struct FixedProbe(Vec<(HarnessId, &'static str)>);

#[cfg(any(test, feature = "test-support", feature = "verify"))]
impl HarnessProbe for FixedProbe {
    fn probe(&self, _: &App) -> Task<Vec<EvalHarness>> {
        Task::ready(fixed_harnesses(&self.0))
    }
}

/// Every harness evals can run in, with `installed` installed at their versions.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
#[must_use]
pub fn fixed_harnesses(installed: &[(HarnessId, &'static str)]) -> Vec<EvalHarness> {
    runtime::evals::headless_harnesses()
        .map(|harness| {
            let version = installed
                .iter()
                .find(|(id, _)| *id == harness)
                .map(|(_, version)| (*version).to_owned());
            EvalHarness::of(harness, version)
        })
        .collect()
}
