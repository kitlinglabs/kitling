//! One eval trial's side of a harness (docs/evals-plan.md, Runner).
//!
//! The skill is delivered into a temporary home, and a transport talks to the harness and turns
//! its output into normalized [`TrialEvent`]s.
//!
//! - `delivery`: the Revision delivered into the trial home by the normal gateway.
//! - `events`: the event plumbing every transport shares, and the print-mode parsers.
//! - `acp`: the Agent Client Protocol client.
//!
//! The runner (the `eval-runner` crate) spawns the harness; it only feeds each output line to the
//! [`TrialTransport`] [`transport`] built from the spec and writes back what it asks.

pub mod acp;
pub mod delivery;
pub mod events;

use std::ffi::OsString;
use std::path::Path;

use engine::eval_trial::TrialEvent;

use crate::spec::HeadlessTransport;
use acp::AcpClient;
use events::{EventSink, PrintParser, SkillUnderTest};

/// Reads one variable of the app's environment. `Sync`, so a run's trials in several harnesses
/// read it from their own threads.
pub type Env<'a> = &'a (dyn Fn(&str) -> Option<OsString> + Sync);

/// Whether the harness should run on after a line.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Next {
    #[default]
    Continue,
    /// The transport has what it needs: the turn ended or failed.
    Stop,
}

/// What a transport made of one line of the harness's output.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Step {
    /// Events for grading.
    pub events: Vec<TrialEvent>,
    /// Lines to write to the harness's stdin.
    pub send: Vec<String>,
    pub next: Next,
}

/// A trial's conversation with one harness, a line at a time.
pub trait TrialTransport {
    /// Lines to write before the harness says anything (ACP's `initialize`); none in print mode.
    fn start(&mut self) -> Vec<String>;
    /// Handles one line of the harness's output.
    fn on_line(&mut self, line: &str) -> Step;
}

/// The transport `spec` names.
///
/// The trial sends `prompt` in `workspace` with `skill` delivered (`None` in the no-skill arm).
/// A print-mode prompt is passed by the runner as the spec says; an ACP prompt goes in the
/// protocol's own message.
#[must_use]
pub fn transport(
    spec: &HeadlessTransport,
    prompt: &str,
    workspace: &Path,
    skill: Option<SkillUnderTest>,
) -> Box<dyn TrialTransport> {
    let sink = EventSink::new(workspace, skill);
    match spec {
        HeadlessTransport::Print { format, .. } => Box::new(PrintParser::new(*format, sink)),
        HeadlessTransport::Acp { auth_method } => {
            Box::new(AcpClient::new(prompt, auth_method.clone(), sink))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{PrintFormat, PromptPlacement};

    #[test]
    fn the_spec_picks_the_transport() {
        let workspace = Path::new("/trial/ws");
        let mut acp = transport(
            &HeadlessTransport::Acp { auth_method: None },
            "p",
            workspace,
            None,
        );
        assert!(acp.start()[0].contains("\"initialize\""));
        let mut print = transport(
            &HeadlessTransport::Print {
                format: PrintFormat::CodexExecJsonl,
                prompt: PromptPlacement::Argument,
            },
            "p",
            workspace,
            None,
        );
        assert!(print.start().is_empty());
        let step = print.on_line(r#"{"type":"turn.completed"}"#);
        assert_eq!(
            (step.events, step.next),
            (vec![TrialEvent::TurnEnded], Next::Continue)
        );
    }
}
