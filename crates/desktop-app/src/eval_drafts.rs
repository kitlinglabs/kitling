//! Who drafts an eval's cases: one [`EvalDrafts`] per
//! app, beside [`crate::eval_runs::EvalRuns`].
//!
//! A draft is a read-only harness run with no tools (`runtime::evals::draft_cases`), on the
//! harness and model Evals setup drafts with or the person switched to, that reads the skill's
//! description, `SKILL.md` body and invocation policy. It blocks for up to a
//! few minutes, so it runs on a thread of its own, never on an executor worker, and dropping its
//! [`DraftCancel`] stops it. The verify sandbox and tests install another [`EvalDrafter`], so no
//! process is ever spawned there.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use domain::eval_drafting::DraftSource;
use domain::eval_suite_reader::DraftCase;
use gpui::{App, AppContext as _, Global, Task};

pub type DraftResult = Result<Vec<DraftCase>, String>;

pub const NOT_SET_UP: &str = "evals aren't set up yet";

/// The harness, model and effort a draft runs on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DraftTarget {
    pub harness: domain::harness::HarnessId,
    pub model: runtime::preferences::eval_setup::EvalModel,
    pub effort: Option<domain::eval_suite::EvalEffort>,
}

impl DraftTarget {
    /// The harness, model and effort Evals setup drafts with.
    #[must_use]
    pub fn of_setup(setup: &runtime::preferences::eval_setup::EvalSetup) -> Self {
        Self {
            harness: setup.drafting_harness(),
            model: setup.drafting_model().clone(),
            effort: setup.drafting_effort().cloned(),
        }
    }
}

pub trait EvalDrafter {
    fn draft(
        &self,
        source: DraftSource,
        target: Option<DraftTarget>,
        cancel: Arc<AtomicBool>,
        cx: &App,
    ) -> Task<DraftResult>;
}

#[derive(Debug)]
pub struct DraftCancel(Arc<AtomicBool>);

impl Drop for DraftCancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[derive(Clone)]
pub struct EvalDrafts(Rc<dyn EvalDrafter>);

impl Global for EvalDrafts {}

impl EvalDrafts {
    #[must_use]
    pub fn new(drafter: Rc<dyn EvalDrafter>) -> Self {
        Self(drafter)
    }

    pub fn install(cx: &mut App) {
        cx.set_global(Self::new(Rc::new(HarnessDrafter)));
    }

    /// Installs the drafter a sandboxed process uses (`kitling-desktop verify`, the scenario
    /// tests): it answers [`sandbox_cases`] without running anything, or the frame's
    /// `draft_eval` fault.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub fn install_sandbox(cx: &mut App) {
        cx.set_global(Self::new(Rc::new(SandboxDrafter)));
    }

    /// Drafts `source`'s cases on `target`, or on Evals setup's drafter when `None`. `None` when
    /// no drafter is installed.
    pub fn start(
        source: &DraftSource,
        target: Option<DraftTarget>,
        cx: &App,
    ) -> Option<(Task<DraftResult>, DraftCancel)> {
        let drafts = cx.try_global::<Self>()?.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let task = drafts
            .0
            .draft(source.clone(), target, Arc::clone(&cancel), cx);
        Some((task, DraftCancel(cancel)))
    }
}

struct HarnessDrafter;

impl EvalDrafter for HarnessDrafter {
    fn draft(
        &self,
        source: DraftSource,
        target: Option<DraftTarget>,
        cancel: Arc<AtomicBool>,
        cx: &App,
    ) -> Task<DraftResult> {
        let DraftTarget {
            harness,
            model,
            effort,
        } = if let Some(target) = target {
            target
        } else {
            let Some(setup) = crate::preference_writer::current_eval_setup(cx).0 else {
                return Task::ready(Err(NOT_SET_UP.to_owned()));
            };
            DraftTarget::of_setup(&setup)
        };
        let (answer, answered) = async_channel::bounded(1);
        let started = std::thread::Builder::new()
            .name("kitling-eval-draft".to_owned())
            .spawn(move || {
                let environment = runtime::evals::EvalEnvironment::of_process();
                let drafted = runtime::evals::draft_cases(
                    &environment,
                    harness,
                    &model,
                    effort.as_ref(),
                    &source,
                    &cancel,
                )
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

#[cfg(any(test, feature = "test-support", feature = "verify"))]
struct SandboxDrafter;

#[cfg(any(test, feature = "test-support", feature = "verify"))]
impl EvalDrafter for SandboxDrafter {
    fn draft(
        &self,
        source: DraftSource,
        _: Option<DraftTarget>,
        _: Arc<AtomicBool>,
        cx: &App,
    ) -> Task<DraftResult> {
        let fault = crate::verify_faults::VerifyFaults::current(cx)
            .and_then(|faults| faults.answer(crate::verify_faults::Read::DraftEval));
        fault.map_or_else(
            || Task::ready(Ok(sandbox_cases(&source.name))),
            |answer| cx.background_spawn(async move { Err(answer.failure().await.detail) }),
        )
    }
}

/// The cases the sandbox drafts for `name`, as Claude Code drafts them.
///
/// Five that should load it, five near misses and three tasks, each task with the files it
/// starts from and a check on the files it leaves.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
#[must_use]
pub fn sandbox_cases(name: &str) -> Vec<DraftCase> {
    use domain::eval_suite::{CaseFixture, WorkspacePath};
    use domain::eval_suite_reader::{DraftKind, FileCheck};
    let case = |prompt: String, kind| DraftCase {
        id: None,
        prompt,
        kind,
    };
    // Fixed, valid paths and patterns: a sandbox draft can't fail to build them.
    let path = |path: &str| WorkspacePath::try_new(path).ok();
    let fixture = |file: &str, content: &str| {
        path(file).map(|path| CaseFixture {
            path,
            content: content.as_bytes().to_vec(),
        })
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
    let tasks = [
        (
            format!("Do a {subject} of notes.md and write what you find to findings.md"),
            "findings.md lists at least one finding about notes.md",
            fixture(
                "notes.md",
                "# Release notes\n\nFixed the retry bug in fetch.ts.\nTODO: say which version.\n",
            ),
            path("findings.md").map(FileCheck::Exists),
        ),
        (
            format!("Do a {subject} of the empty file blank.txt"),
            "The reply says there is nothing to review",
            fixture("blank.txt", ""),
            None,
        ),
        (
            format!("Summarise your {subject} of main.py in one paragraph"),
            "The reply is one paragraph about main.py",
            fixture("main.py", "def main():\n    print(\"hello\")\n"),
            None,
        ),
    ];
    cases.extend(
        tasks
            .into_iter()
            .map(|(prompt, passes_when, fixture, check)| {
                case(
                    prompt,
                    DraftKind::Task {
                        passes_when: Some(passes_when.to_owned()),
                        fixtures: fixture.into_iter().collect(),
                        checks: check.into_iter().collect(),
                    },
                )
            }),
    );
    cases
}
