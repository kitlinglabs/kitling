//! Timed steps of a write after its commit, for local performance profiles.
//!
//! The app's Diagnostics port (`desktop_app::diagnostics`) installs the sink, so these steps
//! reach the same performance ledger as its milestones. Without a sink (tests, a headless
//! host) a step is only logged at debug, under `kitling.performance`.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Commit,
    AttentionRecount,
    SourceReferencesAfterCommit,
}

impl Step {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Commit => "mutation_commit",
            Self::AttentionRecount => "attention_recount",
            Self::SourceReferencesAfterCommit => "source_references_after_commit",
        }
    }
}

pub trait StepSink: Send + Sync {
    fn begin(&self, step: Step) -> u64;
    fn end(&self, step: Step, id: u64, elapsed: Duration);
}

static SINK: OnceLock<&'static dyn StepSink> = OnceLock::new();

pub fn install(sink: &'static dyn StepSink) {
    let _ = SINK.set(sink);
}

#[must_use]
pub fn step(step: Step) -> Timed {
    Timed {
        step,
        id: SINK.get().map_or(0, |sink| sink.begin(step)),
        started: Instant::now(),
    }
}

pub struct Timed {
    step: Step,
    id: u64,
    started: Instant,
}

impl Drop for Timed {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        tracing::debug!(
            target: "kitling.performance",
            step = self.step.name(),
            elapsed_us = elapsed.as_micros(),
            "write step finished"
        );
        if let Some(sink) = SINK.get() {
            sink.end(self.step, self.id, elapsed);
        }
    }
}
