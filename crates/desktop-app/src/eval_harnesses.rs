//! Which AI harnesses Set up evals offers (docs/evals-plan.md, "What the person chooses").
//!
//! It lists every harness with a headless mode, each probed for whether it is installed, its
//! version, and the models it lists itself (`runtime::evals::eval_harnesses`).
//!
//! A probe starts each harness's version and model-list commands, so it runs on a thread of its
//! own, never on the foreground. Its answer is kept ([`PROBE_FRESH_FOR`]): Settings › Evals and
//! the Evals page draw the last answer at once and probe again only once it is stale
//! (stale-while-revalidate), callers asking while a probe runs share it, and the app warms it
//! on start ([`EvalHarnesses::warm`]). Refresh ([`EvalHarnesses::refresh`]) forgets it, and the
//! runtime's own probe answers with it, so an install shows at once. The verify sandbox and
//! tests install fixed answers (`fixed_harnesses`), so no process is ever spawned there; with
//! nothing installed, no harness is found.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

#[cfg(any(test, feature = "test-support", feature = "verify"))]
use domain::harness::HarnessId;
use futures::FutureExt as _;
use futures::future::Shared;
use gpui::{App, AppContext as _, Global, Task};
use runtime::evals::EvalHarness;
pub use runtime::evals::PROBE_FRESH_FOR;

/// Probes the harnesses evals can run in.
pub trait HarnessProbe {
    /// Every harness with a headless mode, each installed (with its version) or not.
    fn probe(&self, cx: &App) -> Task<Vec<EvalHarness>>;

    /// Forgets anything the probe keeps itself, so the next probe asks every harness again.
    fn forget(&self) {}
}

/// The last answer and the probe running now, shared by every caller.
#[derive(Default)]
struct Probed {
    /// The last answer and when it landed.
    answer: Option<(Instant, Vec<EvalHarness>)>,
    /// The probe running now; callers asking meanwhile wait for it rather than start another.
    running: Option<Shared<Task<Vec<EvalHarness>>>>,
    /// Counts probes started, so a probe Refresh replaced never overwrites a newer answer.
    started: u64,
}

/// The app's probe, and its last answer.
#[derive(Clone)]
pub struct EvalHarnesses {
    probe: Rc<dyn HarnessProbe>,
    probed: Rc<RefCell<Probed>>,
}

impl Global for EvalHarnesses {}

impl EvalHarnesses {
    /// `probe`, as installed in tests.
    #[must_use]
    pub fn new(probe: Rc<dyn HarnessProbe>) -> Self {
        Self {
            probe,
            probed: Rc::default(),
        }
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

    /// Starts a probe in the background unless a fresh answer is kept: the app calls it on
    /// start, so Settings › Evals and the first run find the harnesses already probed.
    pub fn warm(cx: &App) {
        Self::probe(cx).detach();
    }

    /// The last answer, however old; `None` before any probe answered.
    #[must_use]
    pub fn cached(cx: &App) -> Option<Vec<EvalHarness>> {
        let this = cx.try_global::<Self>()?;
        let probed = this.probed.borrow();
        probed.answer.as_ref().map(|(_, answer)| answer.clone())
    }

    /// Whether the last answer is still fresh: a probe now would answer with it.
    #[must_use]
    pub fn is_fresh(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|this| this.fresh(cx).is_some())
    }

    /// Whether a probe is running now.
    #[must_use]
    pub fn is_probing(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|this| this.probed.borrow().running.is_some())
    }

    /// The harnesses: the last answer while it is fresh, else a probe's (the one running, or a
    /// new one). None when no probe is installed.
    pub fn probe(cx: &App) -> Task<Vec<EvalHarness>> {
        let Some(this) = cx.try_global::<Self>().cloned() else {
            return Task::ready(Vec::new());
        };
        if let Some(answer) = this.fresh(cx) {
            return Task::ready(answer);
        }
        let running = this.running(cx);
        cx.spawn(async move |_| running.await)
    }

    /// Refresh: forgets the last answer (and the runtime's own probes) and probes again.
    pub fn refresh(cx: &App) -> Task<Vec<EvalHarness>> {
        let Some(this) = cx.try_global::<Self>().cloned() else {
            return Task::ready(Vec::new());
        };
        this.probe.forget();
        {
            let mut probed = this.probed.borrow_mut();
            probed.answer = None;
            probed.running = None;
        }
        let running = this.running(cx);
        cx.spawn(async move |_| running.await)
    }

    /// The last answer while it is fresh.
    fn fresh(&self, cx: &App) -> Option<Vec<EvalHarness>> {
        let now = cx.background_executor().now();
        let probed = self.probed.borrow();
        let (at, answer) = probed.answer.as_ref()?;
        (now.saturating_duration_since(*at) < PROBE_FRESH_FOR).then(|| answer.clone())
    }

    /// The probe running now, or a new one, whose answer is kept when it lands.
    fn running(&self, cx: &App) -> Shared<Task<Vec<EvalHarness>>> {
        if let Some(running) = self.probed.borrow().running.clone() {
            return running;
        }
        let running = self.probe.probe(cx).shared();
        let started = {
            let mut probed = self.probed.borrow_mut();
            probed.started += 1;
            probed.running = Some(running.clone());
            probed.started
        };
        let (probed, landed) = (Rc::clone(&self.probed), running.clone());
        cx.spawn(async move |cx| {
            let answer = landed.await;
            let now = cx.background_executor().now();
            let mut probed = probed.borrow_mut();
            // Refresh started another probe meanwhile: its answer is the one kept.
            if probed.started == started {
                probed.answer = Some((now, answer));
                probed.running = None;
            }
        })
        .detach();
        running
    }
}

/// This process's harnesses, on a thread of its own. The runtime keeps each harness's version
/// probe too ([`runtime::evals::ProbeCache`]), which planning and the model judge share.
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

    fn forget(&self) {
        runtime::evals::forget_harness_probes();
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

/// Every harness evals can run in, with `installed` installed at their versions, each listing
/// [`fixed_models`].
#[cfg(any(test, feature = "test-support", feature = "verify"))]
#[must_use]
pub fn fixed_harnesses(installed: &[(HarnessId, &'static str)]) -> Vec<EvalHarness> {
    runtime::evals::headless_harnesses()
        .map(|harness| {
            let version = installed
                .iter()
                .find(|(id, _)| *id == harness)
                .map(|(_, version)| (*version).to_owned());
            EvalHarness::of(harness, version).with_models(fixed_models(harness))
        })
        .collect()
}

/// The models a sandbox's `harness` lists: Claude Code's Opus, Sonnet and Haiku 5.5 (efforts
/// low to max) and Codex's GPT-5.6-Terra and Luna (low to xhigh); none for the others.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
#[must_use]
pub fn fixed_models(harness: HarnessId) -> Vec<runtime::evals::CatalogModel> {
    use domain::eval_suite::EvalEffort;
    let efforts = |words: &[&str]| {
        words
            .iter()
            .filter_map(|word| EvalEffort::new(*word).ok())
            .collect::<Vec<_>>()
    };
    let model =
        |id: &str, name: &str, description: &str, levels: &[&str], default: Option<&str>| {
            runtime::evals::CatalogModel {
                id: id.to_owned(),
                name: name.to_owned(),
                description: description.to_owned(),
                efforts: Some(efforts(levels)),
                default_effort: default.and_then(|word| EvalEffort::new(word).ok()),
            }
        };
    let claude = ["low", "medium", "high", "xhigh", "max"];
    let codex = ["low", "medium", "high", "xhigh"];
    match harness {
        HarnessId::ClaudeCode => vec![
            model(
                "opus",
                "Opus 5.5",
                "For complex work and everyday tasks",
                &claude,
                None,
            ),
            model(
                "sonnet",
                "Sonnet 5.5",
                "Most efficient for simpler tasks",
                &claude,
                None,
            ),
            model(
                "haiku",
                "Haiku 5.5",
                "Fastest for quick answers",
                &claude,
                None,
            ),
        ],
        HarnessId::Codex => vec![
            model(
                "gpt-5.6-terra",
                "GPT-5.6-Terra",
                "Frontier agentic coding model.",
                &codex,
                Some("medium"),
            ),
            model(
                "gpt-5.6-luna",
                "GPT-5.6-Luna",
                "Fast and affordable agentic coding model.",
                &codex,
                Some("medium"),
            ),
        ],
        _ => Vec::new(),
    }
}

#[cfg(test)]
#[path = "eval_harnesses_tests.rs"]
mod tests;
