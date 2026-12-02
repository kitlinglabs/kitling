//! The harness probe's kept answer, against a probe that counts how often it ran.

use std::cell::Cell;
use std::rc::Rc;

use domain::harness::HarnessId;
use gpui::{App, Task, TestAppContext};
use runtime::evals::EvalHarness;

use super::{EvalHarnesses, HarnessProbe, PROBE_FRESH_FOR, fixed_harnesses};

/// Answers Claude Code installed, counting each probe and each forget.
#[derive(Default)]
struct Counting {
    probes: Cell<usize>,
    forgets: Cell<usize>,
}

impl HarnessProbe for Rc<Counting> {
    fn probe(&self, _: &App) -> Task<Vec<EvalHarness>> {
        self.probes.set(self.probes.get() + 1);
        Task::ready(fixed_harnesses(&[(HarnessId::ClaudeCode, "2.1.330")]))
    }

    fn forget(&self) {
        self.forgets.set(self.forgets.get() + 1);
    }
}

fn install(cx: &TestAppContext) -> Rc<Counting> {
    let counting = Rc::new(Counting::default());
    let probe: Rc<dyn HarnessProbe> = Rc::new(Rc::clone(&counting));
    cx.update(|cx| cx.set_global(EvalHarnesses::new(probe)));
    counting
}

/// The harnesses installed in the kept answer.
fn cached(cx: &TestAppContext) -> Option<Vec<HarnessId>> {
    cx.update(|cx| EvalHarnesses::cached(cx)).map(|harnesses| {
        harnesses
            .iter()
            .filter(|harness| harness.probed.is_ok())
            .map(|harness| harness.harness)
            .collect()
    })
}

/// Asks for the harnesses and lets the answer land.
fn ask(cx: &TestAppContext) {
    cx.update(|cx| EvalHarnesses::probe(cx).detach());
    cx.run_until_parked();
}

/// The first probe runs; every ask while its answer is fresh gets that answer without probing,
/// and the kept answer shows at once to a page opening later.
#[gpui::test]
fn a_fresh_answer_serves_every_ask_without_probing_again(cx: &TestAppContext) {
    let counting = install(cx);
    assert_eq!(cached(cx), None);
    // Two asks before the first answer lands share one probe.
    cx.update(|cx| {
        EvalHarnesses::probe(cx).detach();
        EvalHarnesses::probe(cx).detach();
    });
    cx.run_until_parked();
    assert_eq!(counting.probes.get(), 1, "one probe for both asks");
    assert_eq!(cached(cx), Some(vec![HarnessId::ClaudeCode]));
    assert!(cx.update(|cx| EvalHarnesses::is_fresh(cx)));
    for _ in 0..3 {
        ask(cx);
    }
    assert_eq!(counting.probes.get(), 1, "fresh: never probed again");
}

/// A stale answer still shows at once, and the next ask probes again; Refresh forgets the
/// answer (and the runtime's probes) and probes at once.
#[gpui::test]
fn a_stale_answer_is_probed_again_and_refresh_probes_at_once(cx: &TestAppContext) {
    let counting = install(cx);
    cx.update(|cx| EvalHarnesses::warm(cx));
    cx.run_until_parked();
    assert_eq!(counting.probes.get(), 1, "warmed on start");
    cx.executor().advance_clock(PROBE_FRESH_FOR);
    assert!(!cx.update(|cx| EvalHarnesses::is_fresh(cx)));
    assert_eq!(
        cached(cx),
        Some(vec![HarnessId::ClaudeCode]),
        "the stale answer still shows while the probe runs"
    );
    ask(cx);
    assert_eq!(counting.probes.get(), 2);
    cx.update(|cx| EvalHarnesses::refresh(cx).detach());
    cx.run_until_parked();
    assert_eq!((counting.probes.get(), counting.forgets.get()), (3, 1));
    assert!(cx.update(|cx| EvalHarnesses::is_fresh(cx)));
}
