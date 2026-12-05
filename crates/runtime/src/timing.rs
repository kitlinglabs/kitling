//! Timed steps of a write after its commit, for local performance profiles.
//!
//! The app's Diagnostics port (`desktop_app::diagnostics`) installs the sink, so these steps
//! reach the same performance ledger as its milestones. Without a sink (tests, a headless
//! host) a step is only logged at debug, under `kitling.performance`.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// A timed step of the write lane.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    /// The mutation's own commit: the coordinator's command, from admission to the published
    /// read model.
    Commit,
    /// Counting the committed status's attention again without the copies the delivery it
    /// queued will update.
    AttentionRecount,
    /// `SourceReferences::after_commit`: the git sources cache told what the commit changed.
    SourceReferencesAfterCommit,
}

impl Step {
    /// The step's log and ledger name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Commit => "mutation_commit",
            Self::AttentionRecount => "attention_recount",
            Self::SourceReferencesAfterCommit => "source_references_after_commit",
        }
    }
}

/// Where timed steps go.
pub trait StepSink: Send + Sync {
    /// A step started; returns the id its [`StepSink::end`] carries.
    fn begin(&self, step: Step) -> u64;
    /// The step `begin` returned `id` for ended after `elapsed`.
    fn end(&self, step: Step, id: u64, elapsed: Duration);
}

static SINK: OnceLock<&'static dyn StepSink> = OnceLock::new();

/// Installs the process's sink. Only the first install takes effect.
pub fn install(sink: &'static dyn StepSink) {
    let _ = SINK.set(sink);
}

/// Times `step` until the returned guard drops.
#[must_use]
pub fn step(step: Step) -> Timed {
    Timed {
        step,
        id: SINK.get().map_or(0, |sink| sink.begin(step)),
        started: Instant::now(),
    }
}

/// A step being timed; dropping it ends the step.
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
