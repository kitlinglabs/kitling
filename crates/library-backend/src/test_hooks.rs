//! Test-only faults another crate's tests can inject into the Adapter, and counts of its work.

use std::cell::{Cell, RefCell};

type ReadHook = Box<dyn FnOnce()>;

thread_local! {
    /// How many of this thread's next mutations panic inside the Adapter.
    static PANICKING_MUTATIONS: Cell<usize> = const { Cell::new(0) };
    /// Runs inside this thread's next Resource id read, Resource read or install plan.
    static READ_HOOK: RefCell<Option<ReadHook>> = const { RefCell::new(None) };
    /// How many times this thread's Adapter discovered the harness Targets.
    static TARGET_DISCOVERIES: Cell<usize> = const { Cell::new(0) };
}

/// How many times this thread's Adapter discovered the harness Targets since the last call.
#[must_use]
pub fn take_target_discoveries() -> usize {
    TARGET_DISCOVERIES.replace(0)
}

pub(super) fn note_target_discovery() {
    TARGET_DISCOVERIES.set(TARGET_DISCOVERIES.get() + 1);
}

/// Makes this thread's next `count` mutations panic inside the Adapter, as a storage bug would,
/// while the coordinator holds the lane's Adapter.
pub fn panic_next_mutations(count: usize) {
    PANICKING_MUTATIONS.set(count);
}

/// Runs `hook` inside this thread's next reconciliation read.
///
/// The reads are a Resource id scan, a Resource read and an install plan. The coordinator holds
/// the read as admitted, so a write the hook runs on another thread overlaps it.
pub fn during_next_read(hook: impl FnOnce() + 'static) {
    READ_HOOK.with_borrow_mut(|slot| *slot = Some(Box::new(hook)));
}

pub(super) fn panic_if_armed() {
    let armed = PANICKING_MUTATIONS.get();
    if armed > 0 {
        PANICKING_MUTATIONS.set(armed - 1);
        panic!("injected Adapter panic");
    }
}

pub(super) fn run_read_hook() {
    if let Some(hook) = READ_HOOK.with_borrow_mut(Option::take) {
        hook();
    }
}
