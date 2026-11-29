//! Who drafts an eval's cases (docs/evals-plan.md, the Add eval sheet): one [`EvalDrafts`] per
//! app, beside [`crate::eval_runs::EvalRuns`].
//!
//! A draft is a read-only Claude Code run with no tools (`runtime::evals::draft_cases`). It
//! blocks for up to a few minutes, so it runs on a thread of its own, never on an executor
//! worker, and dropping its [`DraftCancel`] stops it. The verify sandbox and tests install
//! another [`EvalDrafter`], so no process is ever spawned there.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use domain::eval_suite_reader::DraftCase;
use gpui::{App, AppContext as _, Global, Task};

/// What a draft answers: the drafted cases, or why there are none, in words.
pub type DraftResult = Result<Vec<DraftCase>, String>;

/// Why nothing drafts or runs before Set up evals is saved.
pub const NOT_SET_UP: &str = "evals aren't set up yet";

/// Drafts cases for a skill from its description.
pub trait EvalDrafter {
    /// Drafts cases for the skill `name` described by `description`; `cancel` is set once the
    /// person no longer wants them.
    fn draft(
        &self,
        name: String,
        description: String,
        cancel: Arc<AtomicBool>,
        cx: &App,
    ) -> Task<DraftResult>;
}

/// Stops its draft when dropped: Cancel, or closing the sheet.
#[derive(Debug)]
pub struct DraftCancel(Arc<AtomicBool>);

impl Drop for DraftCancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The app's drafter.
#[derive(Clone)]
pub struct EvalDrafts(Rc<dyn EvalDrafter>);

impl Global for EvalDrafts {}

impl EvalDrafts {
    /// `drafter`, as installed in tests.
    #[must_use]
    pub fn new(drafter: Rc<dyn EvalDrafter>) -> Self {
        Self(drafter)
    }

    /// Installs the production drafter: Claude Code with this process's environment.
    pub fn install(cx: &mut App) {
        cx.set_global(Self::new(Rc::new(ClaudeDrafter)));
    }

    /// Installs the drafter a sandboxed process uses (`kitling-desktop verify`, the scenario
    /// tests): it answers [`sandbox_cases`] without running anything, or the frame's
    /// `draft_eval` fault.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub fn install_sandbox(cx: &mut App) {
        cx.set_global(Self::new(Rc::new(SandboxDrafter)));
    }

    /// Starts drafting cases for `name` from `description`, or `None` when no drafter is
    /// installed. The draft stops once the returned [`DraftCancel`] is dropped.
    pub fn start(
        name: &str,
        description: &str,
        cx: &App,
    ) -> Option<(Task<DraftResult>, DraftCancel)> {
        let drafts = cx.try_global::<Self>()?.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let task = drafts.0.draft(
            name.to_owned(),
            description.to_owned(),
            Arc::clone(&cancel),
            cx,
        );
        Some((task, DraftCancel(cancel)))
    }
}

/// Claude Code on Set up evals' drafting model, on a thread of its own.
struct ClaudeDrafter;

impl EvalDrafter for ClaudeDrafter {
    fn draft(
        &self,
        name: String,
        description: String,
        cancel: Arc<AtomicBool>,
        cx: &App,
    ) -> Task<DraftResult> {
        let Some(setup) = crate::preference_writer::current_eval_setup(cx).0 else {
            return Task::ready(Err(NOT_SET_UP.to_owned()));
        };
        let model = setup.drafting_model().clone();
        let (answer, answered) = async_channel::bounded(1);
        let started = std::thread::Builder::new()
            .name("kitling-eval-draft".to_owned())
            .spawn(move || {
                let environment = runtime::evals::EvalEnvironment::of_process();
                let drafted =
                    runtime::evals::draft_cases(&environment, &model, &name, &description, &cancel)
                        .map_err(|error| error.to_string());
                let _ = answer.send_blocking(drafted);
            });
        if let Err(error) = started {
            return Task::ready(Err(format!("the draft couldn't start: {error}")));
        }
        cx.background_spawn(async move {
            answered
                .recv()
                .await
                .unwrap_or_else(|_| Err("the draft ended without an answer".to_owned()))
        })
    }
}

/// The sandbox's drafter: fixed cases, or the frame's `draft_eval` fault.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
struct SandboxDrafter;

#[cfg(any(test, feature = "test-support", feature = "verify"))]
impl EvalDrafter for SandboxDrafter {
    fn draft(&self, name: String, _: String, _: Arc<AtomicBool>, cx: &App) -> Task<DraftResult> {
        let fault = crate::verify_faults::VerifyFaults::current(cx)
            .and_then(|faults| faults.answer(crate::verify_faults::Read::DraftEval));
        fault.map_or_else(
            || Task::ready(Ok(sandbox_cases(&name))),
            |answer| cx.background_spawn(async move { Err(answer.failure().await.detail) }),
        )
    }
}

/// The cases the sandbox drafts for `name`: five that should load it, five near misses and
/// three tasks, as Claude Code drafts them.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
#[must_use]
pub fn sandbox_cases(name: &str) -> Vec<DraftCase> {
    use domain::eval_suite_reader::DraftKind;
    let case = |prompt: String, kind| DraftCase {
        id: None,
        prompt,
        kind,
    };
    let subject = name.to_lowercase();
    let mut cases: Vec<DraftCase> = [
        format!("Do a {subject} of the change I just staged"),
        format!("Can you run a {subject} before I merge this?"),
        format!("I need a {subject} for the files in src/"),
        format!("Give this pull request a {subject}"),
        format!("Start a {subject} of yesterday's commits"),
    ]
    .into_iter()
    .map(|prompt| case(prompt, DraftKind::ShouldLoad))
    .collect();
    cases.extend(
        [
            "What's the capital of Portugal?",
            "Rename this variable to something clearer",
            "Explain what a mutex is",
            "Write a haiku about autumn",
            "Fix the typo in the README title",
        ]
        .into_iter()
        .map(|prompt| case(prompt.to_owned(), DraftKind::ShouldNotLoad)),
    );
    cases.extend(
        [
            (
                format!("Do a {subject} of notes.md and write what you find to findings.md"),
                "findings.md lists at least one finding about notes.md",
            ),
            (
                format!("Do a {subject} of the empty file blank.txt"),
                "The reply says there is nothing to review",
            ),
            (
                format!("Summarise your {subject} of main.py in one paragraph"),
                "The reply is one paragraph about main.py",
            ),
        ]
        .into_iter()
        .map(|(prompt, passes_when)| {
            case(
                prompt,
                DraftKind::Task {
                    passes_when: Some(passes_when.to_owned()),
                },
            )
        }),
    );
    cases
}
