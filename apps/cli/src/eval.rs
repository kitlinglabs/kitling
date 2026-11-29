//! `kitling eval <folder>`: runs a skill folder's cases in real harnesses and prints its score
//! (docs/evals-plan.md, Teams: "Running evals for a team").
//!
//! It is the same engine as the app: the same suite reader, delivery, transports, grading,
//! statistics and score. Progress goes to stderr, the answer to stdout. With `--baseline` it
//! compares two versions and exits [`REGRESSION_EXIT_CODE`] when Triggers or Task got worse by
//! its test (each measure decided over its cases, paired), so a team's CI can decide what to do.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use domain::eval_result::{Arm, CaseCounts, TrialOutcome};
use domain::eval_suite::{EvalSuite, ModelPins};
use domain::harness::HarnessId;
use engine::eval_checks::{CheckResult, check_result};
use engine::eval_overview::{EvalFailure, first_failures};
use engine::eval_run::{EvalRunReport, RunDepth};
use engine::eval_scoring::{PassRate, QualityCheck, ScoreFrom, Uplift};
use engine::eval_statistics::{CaseChange, Measure, MeasureChange, wilson};
use engine::eval_summary::{CaseSummary, EvalSummary};
use eval_runner::arm::{SkillUnderEval, from_folder, revision_facts};
use eval_runner::probe::HarnessSetup;
use eval_runner::runner::{EvalProgress, EvalRunRequest};
use eval_runner::trial::ArmInput;
use runtime::evals::{EvalEnvironment, EvalError, EvalRunOptions, EvalRunPlan};
use runtime::preferences::eval_setup::{EvalModel, EvalSetup};

use crate::args::EvalArgs;
use crate::eval_words;

/// The exit code when Triggers or Task got worse than the baseline by its test.
pub const REGRESSION_EXIT_CODE: i32 = 9;

pub fn lookup(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

pub fn fail(message: impl std::fmt::Display) -> i32 {
    eprintln!("kitling: {message}");
    2
}

/// A flag Ctrl-C (SIGINT) and SIGTERM set, passed to a run as its `cancel`: the runner then
/// kills each trial's process group, so no agent session keeps running after `kitling` stops.
/// A second signal while the run winds down exits at once.
pub fn interrupt_flag() -> Arc<AtomicBool> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let cancel = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM] {
        // The order matters: the first signal only sets the flag; the conditional shutdown
        // registered first exits on a signal that arrives after the flag is already set.
        let registered =
            signal_hook::flag::register_conditional_shutdown(signal, 130, Arc::clone(&cancel))
                .and_then(|_| signal_hook::flag::register(signal, Arc::clone(&cancel)));
        if let Err(error) = registered {
            eprintln!("kitling: Ctrl-C won't stop the trials cleanly: {error}");
        }
    }
    cancel
}

/// Runs `kitling eval`; returns the exit code.
pub fn run(arguments: &EvalArgs, json: bool) -> i32 {
    let current = match from_folder(arguments.folder()) {
        Ok(skill) => skill,
        Err(error) => return fail(format!("{}: {error}", arguments.folder().display())),
    };
    if arguments.draft_tests {
        return draft(arguments, &current);
    }
    let baseline: Option<SkillUnderEval> = match &arguments.baseline {
        Some(folder) => match from_folder(folder) {
            Ok(skill) => Some(skill),
            Err(error) => return fail(format!("{}: {error}", folder.display())),
        },
        None => None,
    };
    let judge_model = drafting_model();
    let options = match options(
        arguments,
        current.suite.as_ref().map(EvalSuite::pins),
        judge_model,
    ) {
        Ok(options) => options,
        Err(refusal) => return fail(refusal),
    };
    let environment = EvalEnvironment::of_process();
    let plan = match runtime::evals::plan_folder(
        &current,
        baseline.as_ref(),
        arguments.uplift,
        &options,
        &environment,
    ) {
        Ok(plan) => plan,
        Err(EvalError::NoHarness { skipped }) => {
            print_skipped(&skipped);
            return fail("no harness can run the tests");
        }
        Err(EvalError::NoTests) => {
            return fail("the skill has no tests: add cases under evals/ (see docs/evals-plan.md)");
        }
        Err(error) => return fail(error),
    };
    print_skipped(&plan.skipped);
    print_running(&plan.request);
    let cancel = interrupt_flag();
    // Nobody may be there to sign a harness back in: a sign-out keeps its trial instead.
    let outcome = runtime::evals::run(
        &plan,
        &environment,
        runtime::evals::waits::SignedOutRuns::KeepTrial,
        &cancel,
        &mut |progress| print_progress(&progress),
    );
    eprintln!("\r\x1b[2K");
    let report = &outcome.report;
    let summary = plan.summary(report);
    if arguments.write_results {
        match runtime::evals::write_results(arguments.folder(), &plan, report) {
            Ok(written) => {
                for path in written {
                    eprintln!("Wrote {}", path.display());
                }
            }
            Err(error) => return fail(format!("couldn't write the results: {error}")),
        }
    }
    let subject = plan.subject().unwrap_or(&current.arm);
    if json {
        crate::output::stdout(&format!("{}\n", json_report(&summary, report, subject)));
    } else {
        crate::output::stdout(&text_report(
            &summary,
            report,
            subject,
            &plan,
            baseline.is_some(),
        ));
    }
    if check_result(&summary) == CheckResult::Regressed {
        REGRESSION_EXIT_CODE
    } else {
        0
    }
}

/// Says what the run does: how many tests, tries and versions, on which harnesses.
fn print_running(request: &EvalRunRequest) {
    let selected = if request.cases.is_empty() {
        request.suite.cases().len()
    } else {
        request.cases.len()
    };
    eprintln!(
        "Running {selected} tests × {} × {} versions on {}. Uses your own harness logins.",
        match request.depth {
            RunDepth::QuickCheck => "1 try".to_owned(),
            RunDepth::Standard => "2 to 3 tries".to_owned(),
            RunDepth::Trials(trials) => format!("{trials} tries"),
        },
        request.arms.len(),
        request
            .harnesses
            .iter()
            .map(|setup| format!(
                "{} {}",
                harnesses::spec::display_name(setup.harness),
                setup.version
            ))
            .collect::<Vec<_>>()
            .join(", ")
    );
}

fn print_skipped(skipped: &[runtime::evals::SkippedHarness]) {
    for skipped in skipped {
        eprintln!(
            "kitling: skipping {}: {}",
            harnesses::spec::display_name(skipped.harness),
            skipped.reason
        );
    }
}

/// Progress on stderr, one line rewritten in place.
fn print_progress(progress: &EvalProgress<'_>) {
    match progress {
        EvalProgress::TrialStarted {
            number,
            total,
            case_id,
            harness,
        } => eprint!(
            "\r\x1b[2KTry {number} of {total} · {} · {case_id}",
            harnesses::spec::display_name(*harness)
        ),
        EvalProgress::TrialFinished { record, .. } => {
            if let TrialOutcome::Infrastructure { reason } = &record.outcome {
                eprintln!("\r\x1b[2K{}: {reason}", record.case_id);
            }
        }
        // The next trial's count says how many are planned so far.
        EvalProgress::Planned { .. } | EvalProgress::Resumed => {}
        EvalProgress::Paused(pause) => eprintln!("\r\x1b[2K{}", pause_line(pause)),
    }
}

/// What a pause says on stderr: why the run waits.
fn pause_line(pause: &engine::eval_run::RunPause) -> String {
    match pause {
        engine::eval_run::RunPause::UsageLimit { harness, .. } => format!(
            "Paused: {} hit its usage limit. The run goes on when it resets.",
            harnesses::spec::display_name(*harness)
        ),
        engine::eval_run::RunPause::SignedOut { harness } => format!(
            "Paused: {} is signed out. The run goes on once it is signed in again.",
            harnesses::spec::display_name(*harness)
        ),
        engine::eval_run::RunPause::Budget { used } => {
            format!("Paused: the run used its token budget ({used} tokens).")
        }
    }
}

/// Why `kitling eval` won't run on the harnesses and models it was given.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ModelRefusal {
    /// A bare `--model` while several harnesses run.
    #[error("--model {0} names no harness and several run: use --model <harness>=<model>")]
    BareWithSeveral(String),
    /// `--model` named a harness twice, or gave the only harness two models.
    #[error("--model gives {} two models", display_name(*.0))]
    Twice(HarnessId),
    /// `--model` named a harness that doesn't run.
    #[error("--model names {}, which doesn't run: add --harness {}", display_name(*.0), .0.wire_value())]
    NotRunning(HarnessId),
    /// A harness with neither a `--model` nor a model in the eval.
    #[error(
        "{} has no model: pass --model {}=<model>, or name one under [models] in evals/config.toml",
        display_name(*.0),
        .0.wire_value()
    )]
    NoModel(HarnessId),
    /// A bare `--effort` while several harnesses run.
    #[error("--effort {0} names no harness and several run: use --effort <harness>=<level>")]
    EffortBareWithSeveral(String),
    /// `--effort` named a harness twice, or gave the only harness two efforts.
    #[error("--effort gives {} two efforts", display_name(*.0))]
    EffortTwice(HarnessId),
    /// `--effort` named a harness that doesn't run.
    #[error("--effort names {}, which doesn't run: add --harness {}", display_name(*.0), .0.wire_value())]
    EffortNotRunning(HarnessId),
}

fn display_name(harness: HarnessId) -> &'static str {
    harnesses::spec::display_name(harness)
}

/// The model drafting and judging run on: the one Set up evals chose in the app on this Mac,
/// else the default.
fn drafting_model() -> EvalModel {
    drafting_model_of(runtime::preferences::eval_setup::load_eval_setup().as_ref())
}

/// The model drafting and judging run on for `setup`; the default when evals aren't set up.
fn drafting_model_of(setup: Option<&EvalSetup>) -> EvalModel {
    setup.map_or_else(EvalModel::default_drafting, |setup| {
        setup.drafting_model().clone()
    })
}

/// The run's options from the arguments and the eval's own models (`pins`; `None` when the
/// folder has no eval). The harnesses are `--harness`, else the ones `--model` names, else
/// Claude Code; each needs a model from `--model` or the eval.
///
/// # Errors
///
/// Returns why the harnesses and models given can't run.
fn options(
    arguments: &EvalArgs,
    pins: Option<&ModelPins>,
    judge_model: EvalModel,
) -> Result<EvalRunOptions, ModelRefusal> {
    let named: Vec<HarnessId> = arguments
        .models
        .iter()
        .filter_map(|choice| choice.harness)
        .chain(arguments.efforts.iter().filter_map(|choice| choice.harness))
        .fold(Vec::new(), |mut named, harness| {
            if !named.contains(&harness) {
                named.push(harness);
            }
            named
        });
    let harnesses = if !arguments.harnesses.is_empty() {
        arguments.harnesses.clone()
    } else if named.is_empty() {
        vec![HarnessId::ClaudeCode]
    } else {
        named
    };
    let mut models = BTreeMap::new();
    for choice in &arguments.models {
        let harness = match (choice.harness, harnesses.as_slice()) {
            (Some(harness), _) if !harnesses.contains(&harness) => {
                return Err(ModelRefusal::NotRunning(harness));
            }
            (Some(harness), _) | (None, &[harness]) => harness,
            (None, _) => return Err(ModelRefusal::BareWithSeveral(choice.model.to_string())),
        };
        if models.insert(harness, choice.model.clone()).is_some() {
            return Err(ModelRefusal::Twice(harness));
        }
    }
    let mut efforts = BTreeMap::new();
    for choice in &arguments.efforts {
        let harness = match (choice.harness, harnesses.as_slice()) {
            (Some(harness), _) if !harnesses.contains(&harness) => {
                return Err(ModelRefusal::EffortNotRunning(harness));
            }
            (Some(harness), _) | (None, &[harness]) => harness,
            (None, _) => {
                return Err(ModelRefusal::EffortBareWithSeveral(
                    choice.effort.to_string(),
                ));
            }
        };
        if efforts.insert(harness, choice.effort.clone()).is_some() {
            return Err(ModelRefusal::EffortTwice(harness));
        }
    }
    if let Some(pins) = pins
        && let Some(&missing) = harnesses
            .iter()
            .find(|harness| !models.contains_key(harness) && pins.model_for(**harness).is_none())
    {
        return Err(ModelRefusal::NoModel(missing));
    }
    Ok(EvalRunOptions {
        harnesses,
        models,
        efforts,
        this_run: domain::eval_suite::ModelPins::default(),
        judge_model,
        cases: arguments.cases.clone(),
        depth: arguments
            .trials
            .and_then(NonZeroU32::new)
            .map_or(RunDepth::Standard, RunDepth::Trials),
        timeout: Duration::from_secs(arguments.timeout),
        budget_usd: arguments.budget_usd.clone(),
        parallelism: engine::eval_estimate::Parallelism::ONE_PER_HARNESS,
    })
}

/// The first failure per (harness, case) in the current arm.
fn current_failures(report: &EvalRunReport, current: &Arm) -> Vec<EvalFailure> {
    first_failures(
        report
            .trials
            .iter()
            .filter(|trial| &trial.arm == current)
            .map(|trial| (trial.harness, &trial.case_id, &trial.outcome)),
    )
}

/// A failure in plain words: what each grader expected and saw, or why the try couldn't finish.
fn failure_words(outcome: &TrialOutcome) -> String {
    match outcome {
        TrialOutcome::Fail { failed } => failed
            .iter()
            .map(|failure| format!("expected {}; {}", failure.check, failure.observed))
            .collect::<Vec<_>>()
            .join("; "),
        TrialOutcome::Infrastructure { reason } => format!("couldn't finish: {reason}"),
        TrialOutcome::Pass => String::new(),
    }
}

#[expect(clippy::too_many_lines, reason = "the report, top to bottom")]
fn text_report(
    summary: &EvalSummary,
    report: &EvalRunReport,
    current: &ArmInput,
    plan: &EvalRunPlan,
    with_baseline: bool,
) -> String {
    let harnesses: &[HarnessSetup] = &plan.request.harnesses;
    let mut out = String::new();
    let name = match current {
        ArmInput::Revision { resource, .. } => resource.slug.as_str().to_owned(),
        ArmInput::NoSkill => String::new(),
    };
    let status = eval_words::status(summary.status(), "the baseline");
    match (summary.score(), summary.rating().map(eval_words::rating)) {
        (Some(score), Some(band)) => {
            let _ = writeln!(out, "{name}: {score}, {band}. {status}.");
        }
        _ => {
            let _ = writeln!(out, "{name}: no score. {status}.");
        }
    }
    let mut parts: Vec<String> = summary
        .measures
        .iter()
        .map(eval_words::measure_line)
        .collect();
    parts.push(format!(
        "Quality {}% (advice, not in the score)",
        summary.quality_pct
    ));
    if let Some(uplift) = summary.uplift {
        parts.push(format!("Uplift {}", eval_words::uplift(uplift)));
    }
    parts.push(format!(
        "Security: {}",
        eval_words::security(summary.security)
    ));
    if with_baseline && let Some(before) = summary.baseline_score {
        parts.push(format!("Baseline {before}"));
    }
    let _ = writeln!(out, "  {}", parts.join(" · "));
    if let Some(from) = summary
        .scored
        .and_then(|scored| eval_words::score_from(scored.from))
    {
        let _ = writeln!(out, "  {from}");
    }
    if with_baseline {
        let changes = summary.change_counts();
        let _ = writeln!(
            out,
            "  {} worse · {} better · {} same · {} too close to call",
            changes.worse, changes.better, changes.same, changes.too_close
        );
    }
    let failures = current_failures(report, &current.arm());
    for setup in harnesses {
        let model = report
            .trials
            .iter()
            .find(|trial| trial.harness == setup.harness)
            .and_then(|trial| trial.ran_on.as_deref())
            .unwrap_or("default");
        let _ = writeln!(
            out,
            "\n  {} {} · {model}",
            harnesses::spec::display_name(setup.harness),
            setup.version
        );
        for case in summary
            .cases
            .iter()
            .filter(|case| case.harness == setup.harness)
        {
            let mark = if case.counts.passed_every_time() {
                "✓"
            } else {
                "✗"
            };
            let interval = wilson(case.counts.passes(), case.counts.tries())
                .map(|interval| format!(" ({})", eval_words::interval(interval)))
                .unwrap_or_default();
            let mut line = format!(
                "    {mark} {:<28} {}{interval}",
                case.case_id.as_str(),
                eval_words::counts(case.counts)
            );
            if case.counts.infrastructure() > 0 {
                let _ = write!(line, ", {} couldn't finish", case.counts.infrastructure());
            }
            if let (Some(before), Some(word)) = (case.baseline, eval_words::change(case.change)) {
                let _ = write!(
                    line,
                    "  was {} ({}), {word}",
                    eval_words::counts(before),
                    eval_words::pass_k(before)
                );
            }
            let _ = writeln!(out, "{line}");
            if !case.counts.passed_every_time()
                && let Some(failure) = failures.iter().find(|failure| {
                    failure.harness == case.harness && failure.case_id == case.case_id
                })
            {
                let _ = writeln!(out, "        {}", failure_words(&failure.outcome));
            }
        }
    }
    if let Some(facts) = revision_facts(current) {
        let failed: Vec<QualityCheck> = facts
            .quality
            .iter()
            .filter(|result| !result.passed)
            .map(|result| result.check)
            .collect();
        if !failed.is_empty() {
            let _ = writeln!(out, "\n  Quality checks to fix:");
            for check in failed {
                let _ = writeln!(
                    out,
                    "    ✗ {}. {}",
                    eval_words::check_label(check),
                    eval_words::check_fix_hint(check)
                );
            }
        }
    }
    if summary.uplift == Some(Uplift::NewAbility) {
        let _ = writeln!(
            out,
            "\n  Nothing passed without the skill: it's a new ability."
        );
    }
    out
}

fn case_json(case: &CaseSummary) -> serde_json::Value {
    serde_json::json!({
        "case": case.case_id.as_str(),
        "harness": case.harness.wire_value(),
        "passes": case.counts.passes(),
        "tries": case.counts.tries(),
        "infrastructure": case.counts.infrastructure(),
        // Indicators beside the result, never deciding it.
        "skillLoaded": case.indicators.loaded,
        "judgeUndecided": case.indicators.judge_undecided,
        "baselinePasses": case.baseline.map(CaseCounts::passes),
        "baselineTries": case.baseline.map(CaseCounts::tries),
        // An uncompared case has always reported `null` here.
        "change": (case.change != CaseChange::NoBaseline).then(|| case.change.wire_value()),
    })
}

fn json_report(summary: &EvalSummary, report: &EvalRunReport, current: &ArmInput) -> String {
    let cases: Vec<serde_json::Value> = summary.cases.iter().map(case_json).collect();
    let failures: Vec<serde_json::Value> = current_failures(report, &current.arm())
        .iter()
        .map(|failure| {
            serde_json::json!({
                "harness": failure.harness.wire_value(),
                "case": failure.case_id.as_str(),
                "reason": failure_words(&failure.outcome),
            })
        })
        .collect();
    let measure = |measure: Measure| {
        summary.measure(measure).map(|part| {
            serde_json::json!({
                "passes": part.head.passes(),
                "tries": part.head.tries(),
                "pct": part.head.pct(),
                "baselinePasses": part.baseline.map(PassRate::passes),
                "baselineTries": part.baseline.map(PassRate::tries),
                // How the measure moved by its test; `null` when not compared.
                "change": part.change.map(MeasureChange::wire_value),
            })
        })
    };
    serde_json::json!({
        "score": summary.score(),
        "scoreFrom": summary.scored.map(|scored| match scored.from {
            ScoreFrom::Both => "triggers-and-task",
            ScoreFrom::TriggersOnly => "triggers",
            ScoreFrom::TaskOnly => "task",
        }),
        "band": summary.rating().map(eval_words::rating),
        "status": eval_words::status(summary.status(), "the baseline"),
        "qualityPct": summary.quality_pct,
        "triggers": measure(Measure::Triggers),
        "task": measure(Measure::Task),
        "uplift": summary.uplift.map(eval_words::uplift),
        "security": eval_words::security(summary.security),
        "baselineScore": summary.baseline_score,
        "cases": cases,
        "failures": failures,
    })
    .to_string()
}

/// `--draft-tests`: drafts tests from the skill (its description, `SKILL.md` and invocation
/// policy) and writes them beside any already there.
fn draft(arguments: &EvalArgs, current: &SkillUnderEval) -> i32 {
    let ArmInput::Revision {
        resource, bundle, ..
    } = &current.arm
    else {
        return fail("not a skill");
    };
    let helper = match eval_runner::helper::ClaudeHelper::probe(drafting_model().as_str(), &lookup)
    {
        Ok(helper) => helper,
        Err(error) => return fail(format!("drafting needs Claude Code: {error}")),
    };
    eprintln!("Drafting tests from SKILL.md…");
    let drafts = match eval_runner::draft::draft_tests(
        &helper,
        &domain::eval_drafting::DraftSource::of(resource),
        &lookup,
        &interrupt_flag(),
    ) {
        Ok(drafted) => drafted,
        Err(error) => return fail(error),
    };
    let count = |kind: fn(&domain::eval_suite_reader::DraftKind) -> bool| {
        drafts.iter().filter(|draft| kind(&draft.kind)).count()
    };
    let (should, should_not, tasks) = (
        count(|kind| matches!(kind, domain::eval_suite_reader::DraftKind::ShouldLoad)),
        count(|kind| matches!(kind, domain::eval_suite_reader::DraftKind::ShouldNotLoad)),
        count(|kind| matches!(kind, domain::eval_suite_reader::DraftKind::Task { .. })),
    );
    let original: Vec<domain::eval_suite_reader::SuiteFile<'_>> = bundle
        .files()
        .iter()
        .map(|file| domain::eval_suite_reader::SuiteFile {
            relative_path: &file.relative_path,
            content: &file.content,
        })
        .collect();
    let mut kept: Vec<domain::eval_suite_reader::DraftCase> = current
        .suite
        .iter()
        .flat_map(domain::eval_suite::EvalSuite::cases)
        .map(|case| domain::eval_suite_reader::DraftCase {
            id: Some(case.id.clone()),
            prompt: case.prompt.clone(),
            kind: domain::eval_suite_reader::DraftKind::ShouldLoad,
        })
        .collect();
    kept.extend(drafts);
    let files = match domain::eval_suite_reader::suite_files(&original, &kept) {
        Ok(files) => files,
        Err(error) => return fail(error),
    };
    let mut written = 0;
    for (path, content) in files {
        let target = arguments.folder().join(&path);
        if let Some(parent) = target.parent()
            && std::fs::create_dir_all(parent).is_err()
        {
            return fail(format!("couldn't write {}", target.display()));
        }
        if std::fs::read(&target).ok().as_deref() != Some(content.as_slice()) {
            if std::fs::write(&target, &content).is_err() {
                return fail(format!("couldn't write {}", target.display()));
            }
            written += 1;
        }
    }
    crate::output::stdout(&format!(
        "Drafted {should} should, {should_not} shouldn't and {tasks} task tests ({written} files). Read and edit them before you run them.\n",
    ));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;
    use domain::eval_suite::CaseId;
    use engine::eval_statistics::Confirmation;

    fn parse(arguments: &[&str]) -> Result<EvalArgs, clap::Error> {
        let cli =
            crate::args::Cli::try_parse_from(["kitling", "eval", "skill"].iter().chain(arguments))?;
        match cli.command {
            crate::args::Verb::Eval(arguments) => Ok(arguments),
            _ => panic!("parsed another command"),
        }
    }

    #[test]
    fn arguments_are_validated_when_parsed_never_clamped() {
        let defaults = parse(&[]).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            (defaults.trials, defaults.timeout),
            (None, eval_runner::runner::DEFAULT_TRIAL_TIMEOUT.as_secs())
        );
        let parsed = parse(&[
            "--harness",
            "codex",
            "--case",
            "asks",
            "--budget-usd",
            "0.50",
        ])
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(parsed.harnesses, [HarnessId::Codex]);
        assert_eq!(parsed.budget_usd.as_deref(), Some("0.50"));
        for refused in [
            ["--trials", "0"],
            ["--timeout", "0"],
            ["--harness", "Not a harness!"],
            ["--case", "../escape"],
            ["--budget-usd", "five"],
            ["--budget-usd", "1e3"],
            ["--budget-usd", "1."],
        ] {
            assert_eq!(
                parse(&refused).map_err(|error| error.kind()).err(),
                Some(clap::error::ErrorKind::ValueValidation),
                "{refused:?}"
            );
        }
    }

    fn pins(pinned: &[(HarnessId, &str)]) -> ModelPins {
        let mut pins = ModelPins::default();
        for (harness, model) in pinned {
            pins.pin(*harness, *model);
        }
        pins
    }

    fn models_of(
        arguments: &[&str],
        pinned: &[(HarnessId, &str)],
    ) -> Result<Vec<(HarnessId, String)>, ModelRefusal> {
        let parsed = parse(arguments).unwrap_or_else(|error| panic!("{error}"));
        let options = options(&parsed, Some(&pins(pinned)), EvalModel::default_drafting())?;
        Ok(options
            .harnesses
            .iter()
            .map(|harness| {
                let model = options.models.get(harness).map_or_else(
                    || "(the eval's)".to_owned(),
                    |model| model.as_str().to_owned(),
                );
                (*harness, model)
            })
            .collect())
    }

    /// `kitling eval` runs on `--harness` and `--model` or the eval's models, and refuses a
    /// harness with neither (docs/evals-plan.md, "Agents over MCP and the CLI").
    /// Drafting and judging run on Set up evals' drafting model, else haiku.
    #[test]
    fn drafting_runs_on_the_setup_drafting_model() {
        let model = |name: &str| EvalModel::new(name).unwrap_or_else(|error| panic!("{error}"));
        let setup = EvalSetup::new(
            BTreeMap::from([(HarnessId::ClaudeCode, model("sonnet"))]),
            model("opus"),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(drafting_model_of(Some(&setup)), model("opus"));
        assert_eq!(drafting_model_of(None), model("haiku"));
    }

    #[test]
    fn a_run_needs_a_model_for_every_harness() {
        use HarnessId::{ClaudeCode, Codex};
        let claude = |model: &str| vec![(ClaudeCode, model.to_owned())];
        assert_eq!(models_of(&["--model", "sonnet"], &[]), Ok(claude("sonnet")));
        assert_eq!(
            models_of(&["--model", "claude-code=opus"], &[]),
            Ok(claude("opus"))
        );
        assert_eq!(
            models_of(&["--model", "codex=gpt-5-codex"], &[]),
            Ok(vec![(Codex, "gpt-5-codex".to_owned())])
        );
        assert_eq!(
            models_of(&[], &[(ClaudeCode, "haiku")]),
            Ok(claude("(the eval's)"))
        );
        assert_eq!(
            models_of(&["--harness", "codex", "--model", "o3"], &[]),
            Ok(vec![(Codex, "o3".to_owned())])
        );
        let both = ["--harness", "claude-code", "--harness", "codex"];
        for (arguments, pinned, refusal) in [
            (vec![], vec![], ModelRefusal::NoModel(ClaudeCode)),
            (
                [&both[..], &["--model", "claude-code=sonnet"]].concat(),
                vec![],
                ModelRefusal::NoModel(Codex),
            ),
            (
                [&both[..], &["--model", "sonnet"]].concat(),
                vec![(Codex, "o3")],
                ModelRefusal::BareWithSeveral("sonnet".to_owned()),
            ),
            (
                vec!["--harness", "claude-code", "--model", "codex=o3"],
                vec![],
                ModelRefusal::NotRunning(Codex),
            ),
            (
                vec!["--model", "sonnet", "--model", "claude-code=opus"],
                vec![],
                ModelRefusal::Twice(ClaudeCode),
            ),
        ] {
            assert_eq!(
                models_of(&arguments, &pinned),
                Err(refusal),
                "{arguments:?}"
            );
        }
        assert_eq!(
            ModelRefusal::NoModel(Codex).to_string(),
            "Codex has no model: pass --model codex=<model>, or name one under [models] in \
             evals/config.toml"
        );
        for refused in ["not-a-harness=x", "claude-code= ", "two words"] {
            assert_eq!(
                parse(&["--model", refused])
                    .map_err(|error| error.kind())
                    .err(),
                Some(clap::error::ErrorKind::ValueValidation),
                "{refused}"
            );
        }
    }

    /// `--effort` reads like `--model`: per harness, or bare for the only one.
    #[test]
    fn efforts_are_read_like_models() {
        use HarnessId::{ClaudeCode, Codex};
        let efforts_of = |arguments: &[&str]| {
            let parsed = parse(arguments).unwrap_or_else(|error| panic!("{error}"));
            options(&parsed, None, EvalModel::default_drafting()).map(|options| {
                options
                    .efforts
                    .iter()
                    .map(|(harness, effort)| (*harness, effort.as_str().to_owned()))
                    .collect::<Vec<_>>()
            })
        };
        assert_eq!(
            efforts_of(&["--model", "sonnet", "--effort", "high"]),
            Ok(vec![(ClaudeCode, "high".to_owned())])
        );
        assert_eq!(
            efforts_of(&["--model", "codex=o3", "--effort", "codex=xhigh"]),
            Ok(vec![(Codex, "xhigh".to_owned())])
        );
        let both = ["--harness", "claude-code", "--harness", "codex"];
        assert_eq!(
            efforts_of(&[&both[..], &["--effort", "high"]].concat()),
            Err(ModelRefusal::EffortBareWithSeveral("high".to_owned()))
        );
        assert_eq!(
            efforts_of(&["--harness", "claude-code", "--effort", "codex=low"]),
            Err(ModelRefusal::EffortNotRunning(Codex))
        );
        assert_eq!(
            efforts_of(&["--effort", "low", "--effort", "claude-code=high"]),
            Err(ModelRefusal::EffortTwice(ClaudeCode))
        );
        for refused in ["not-a-harness=high", "High", "very high"] {
            assert_eq!(
                parse(&["--effort", refused])
                    .map_err(|error| error.kind())
                    .err(),
                Some(clap::error::ErrorKind::ValueValidation),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_case_reports_its_change_as_a_stable_word() {
        let counts = CaseCounts::try_new(2, 3, 0).unwrap_or_else(|error| panic!("{error}"));
        let case = CaseSummary {
            case_id: CaseId::try_new("asks").unwrap_or_else(|error| panic!("{error}")),
            harness: HarnessId::ClaudeCode,
            counts,
            baseline: Some(counts),
            change: CaseChange::ChangedNotCertain {
                confirmed: Confirmation::Pending,
            },
            indicators: engine::eval_summary::CaseIndicators::default(),
        };
        assert_eq!(case_json(&case)["change"], "changed-not-certain");
        let uncompared = CaseSummary {
            baseline: None,
            change: CaseChange::NoBaseline,
            ..case
        };
        assert_eq!(case_json(&uncompared)["change"], serde_json::Value::Null);
    }
}
