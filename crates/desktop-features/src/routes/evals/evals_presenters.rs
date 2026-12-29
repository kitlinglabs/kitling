//! Every word on the Evals page: pure functions of the overview,
//! so the copy is tested without a window.
//!
//! Two questions, one each: the list answers "Which skills need me?", the inspector "How is it
//! doing, and did my change make it worse?". Ranges, try counts and harness versions appear only
//! under How this was measured; color never carries a meaning alone.

use crate::features::relative_time::{AgoStyle, ago};
use crate::presenters::{counted, join_names};
use desktop_app::eval_runs::{EvalRun, TrialProgress};
use desktop_app::library_session::LibraryMutationSubmissionError;
use domain::eval_result::{CaseCounts, TrialOutcome};
use domain::eval_run::{EvalRunStatus, TryStepKind};
use domain::eval_suite::{CaseId, TrialKind};
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use engine::eval_checks::{HowUnfinished, UnfinishedTrials, finish_run};
use engine::eval_estimate::{self, CaseShape, PlannedWork, RunArms, TrialStats, WithoutSkill};
use engine::eval_overview::{
    EvalOverview, EvalSkillCard, LatestRunState, RecentLoads, RunTook, TryComparison, TryView,
};
use engine::eval_run::RunDepth;
use engine::eval_scoring::{
    MAX_IDLE_TOKENS, MAX_SKILL_LINES, QualityCheck, QualityResult, SCORE_BAND_GOOD,
    SCORE_BAND_GREAT, SCORE_BAND_NEEDS_WORK, ScoreBand, ScoreFrom, SecurityLevel, TASK_WEIGHT,
    TRIGGERS_WEIGHT, Uplift,
};
use engine::eval_statistics::{
    CaseChange, ChangeVerdict, Interval, Measure, MeasureChange, NotComparable, wilson,
};
use engine::eval_summary::{Comparison, Rating, SummaryStatus};
use gpui::SharedString;
use runtime::evals::{EvalRunFailure, EvalRunFailureKind, EvalRunFinished, SkippedHarness};

use super::model_picker::ModelCatalogs;
use super::run_popover::{self, RunSetup, model_refused};
use super::run_strip::{self, RunningStrip};
use runtime::harness_catalog::display_name;
use runtime::outcomes::LibraryMutationError;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::Duration;

pub(super) const PAGE_TITLE: &str = "Evals";
pub(super) const BACK_TO_EVALS: &str = "Back to Evals";
pub(super) const EMPTY_TITLE: &str = "No skills have evals yet";
pub(super) const SEARCH_SKILLS: &str = "Search skills";
pub(super) const PICKER_LABEL: &str = "Skills without an eval";
pub(super) const PICKER_SUGGESTED: &str = "Suggested";
pub(super) const PICKER_ALL: &str = "All skills";
pub(super) const NO_MATCHING_SKILL: &str = "No skill without an eval matches.";
pub(super) const PICKER_NOTE: &str =
    "Skills with cases aren't listed. Open one and choose Edit eval.";
pub(super) const ADD_EVAL: &str = "Add eval";
pub(super) const EDIT_EVAL: &str = "Edit eval";
pub(super) const LOADING: &str = "Reading eval results";
pub(super) const LOAD_FAILED: &str = "Couldn’t load eval results";
pub(super) const RUN: &str = "Run eval";
pub(super) const STOP: &str = "Stop run";
pub(super) const OPEN_IN_LIBRARY: &str = "Open skill";
pub(super) const TRANSCRIPTS_NOTE: &str = "Transcripts stay on this Mac.";
pub(super) const SEE_A_TRY: &str = "See a trial";
pub(super) const SEE_TRIALS: &str = "See trials";
pub(super) const SEE_CHECKS: &str = "See checks";
pub(super) const SEE_SECURITY_FLAGS: &str = "See security flags";
pub(super) const SECURITY_FLAGS_TITLE: &str = "Security flags";
pub(super) const WHAT_FAILED: &str = "What failed";
pub(super) const CHECK_ON_SAVE: &str = "After each save";
pub(super) const CHECK_BEFORE_UPDATE: &str = "Before updates apply";
pub(super) const TURN_ON: &str = "Turn on";
pub(super) const USE_UPDATE_ANYWAY: &str = "Use the update anyway";
pub(super) const RUN_CHECK_AGAIN: &str = "Run check again";
pub(super) const UNFINISHED_COUNTS_AS_FAILED: &str =
    "A trial that never finishes counts as failed, so the update doesn't apply on its own.";
pub(super) const PREVIOUS_TRY: &str = "Previous trial";
pub(super) const NEXT_TRY: &str = "Next trial";
pub(super) const CLOSE: &str = "Close";
pub(super) const PROMPT: &str = "The case asked";
pub(super) const NO_BASELINE_TRY: &str = "No trial this far.";
pub(super) const NO_STEPS: &str = "No steps were recorded for this trial.";
pub(super) const HOW_SCORE_WORKS_TITLE: &str = "How the score works";
pub(super) const DETAILS: &str = "Details";
pub(super) const RUNNING: &str = "Running";

pub(super) const STARTING: &str = "Starting";
pub(super) const STOPPING: &str = "Stopping the run";
pub(super) const BY_HARNESS: &str = "By harness";
pub(super) const MORE: &str = "More";
pub(super) const LESS: &str = "Less";
pub(super) const NO_CASE_FAILED: &str = "Every case passed.";
pub(super) const NO_FAILURES_SO_FAR: &str = "No failures so far.";
pub(super) const CASES: &str = "Cases";

pub(super) fn passed_tab(count: usize) -> String {
    format!("Passed ({count})")
}

pub(super) fn failed_tab(count: usize) -> String {
    format!("Failed ({count})")
}
pub(super) const QUALITY_CHECKS_TO_FIX: &str = "Quality checks to fix";
pub(super) const STATIC_CHECKS: &str = "SKILL.md lint";
pub(super) const OVERVIEW_COL_SKILL: &str = "Skill";
pub(super) const OVERVIEW_COL_STATUS: &str = "Status";
pub(super) const OVERVIEW_COL_RESULT: &str = "Result";
pub(super) const OVERVIEW_COL_LAST_RUN: &str = "Last run";
pub(super) const PICKER_COL_USAGE: &str = "Recent usage";
pub(super) const FILTER_EMPTY: &str = "No skills match this filter.";
pub(super) const QUALITY: &str = "Quality";
pub(super) const TRIGGERS: &str = "Triggers";
pub(super) const TASK: &str = "Task";
pub(super) const SECURITY: &str = "Security";
pub(super) const UNPUBLISHED_VERSIONS: &str = "Unpublished versions";
pub(super) const COMMITTED: &str = "Committed";
pub(super) const HARNESSES: &str = "Harnesses";
/// Said instead of the band, and as the status, when the skill makes results worse.
pub(super) const MAKES_RESULTS_WORSE: &str = "Makes results worse";

pub(super) fn how_score_works() -> [String; 3] {
    [
        format!(
            "Score = {TRIGGERS_WEIGHT}% Triggers + {TASK_WEIGHT}% Task. {} {SCORE_BAND_GREAT}+, \
             {} {SCORE_BAND_GOOD}+, {} {SCORE_BAND_NEEDS_WORK}+.",
            band_word(ScoreBand::Great),
            band_word(ScoreBand::Good),
            band_word(ScoreBand::NeedsWork)
        ),
        "Quality and Security are shown beside it, not averaged in.".to_owned(),
        "Better or worse only when the change is beyond chance.".to_owned(),
    ]
}

/// The band's word, shown with every score so color never carries the meaning alone.
pub(super) const fn band_word(band: ScoreBand) -> &'static str {
    match band {
        ScoreBand::Great => "Great",
        ScoreBand::Good => "Good",
        ScoreBand::NeedsWork => "Needs work",
        ScoreBand::Poor => "Poor",
    }
}

pub(super) const fn rating_word(rating: Rating) -> &'static str {
    match rating {
        Rating::MakesResultsWorse => MAKES_RESULTS_WORSE,
        Rating::Band(band) => band_word(band),
    }
}

pub(super) const fn security_word(level: SecurityLevel) -> &'static str {
    match level {
        SecurityLevel::None => "Clean",
        SecurityLevel::Low => "Low risk",
        SecurityLevel::Medium => "Medium risk",
        SecurityLevel::High => "High risk",
    }
}

pub(super) fn uplift_words(uplift: Uplift) -> String {
    if uplift.makes_worse() {
        return MAKES_RESULTS_WORSE.to_owned();
    }
    match uplift.ratio_tenths() {
        None => "Passes only with the skill".to_owned(),
        Some(10) => "Same as without the skill".to_owned(),
        Some(tenths) => format!(
            "Passes {}.{}× as often as without the skill",
            tenths / 10,
            tenths % 10
        ),
    }
}

pub(super) fn check_label(check: QualityCheck) -> String {
    match check {
        QualityCheck::NameFormat => "Name is lowercase words joined by hyphens".to_owned(),
        QualityCheck::SaysWhat => "Description says what the skill does".to_owned(),
        QualityCheck::SaysWhen => "Description says when to use it".to_owned(),
        QualityCheck::DescriptionFits => "Description fits what every harness loads".to_owned(),
        QualityCheck::ThirdPerson => "Description is in the third person".to_owned(),
        QualityCheck::ShortEnough => format!("SKILL.md is under {MAX_SKILL_LINES} lines"),
        QualityCheck::DetailInReferences => "Long detail lives in linked files".to_owned(),
        QualityCheck::LinksResolve => "Every linked file exists".to_owned(),
        QualityCheck::HasExample => "Has at least one worked example".to_owned(),
        QualityCheck::LowIdleCost => format!("Idle cost is under {MAX_IDLE_TOKENS} tokens"),
    }
}

pub(super) const fn check_fix_hint(check: QualityCheck) -> &'static str {
    match check {
        QualityCheck::NameFormat => "Rename it like `write-haiku`.",
        QualityCheck::SaysWhat => "Start the description with what it does: \"Writes haiku…\".",
        QualityCheck::SaysWhen => "Add when to use it: \"Use when the user asks for …\"",
        QualityCheck::DescriptionFits => "Shorten the description so no harness cuts it off.",
        QualityCheck::ThirdPerson => "Write \"Writes…\" rather than \"I write…\" or \"You can…\".",
        QualityCheck::ShortEnough => "Move detail into reference files and link them.",
        QualityCheck::DetailInReferences => "Split long sections into linked reference files.",
        QualityCheck::LinksResolve => "Fix or remove links to files the skill doesn't have.",
        QualityCheck::HasExample => "Add a short worked example or code block.",
        QualityCheck::LowIdleCost => "Shorten the name and description; they load every session.",
    }
}

/// A failed Quality check in a few words, as the picker gives it as a reason to add an eval
/// first: "Doesn't say when to use it".
pub(super) fn check_failure(check: QualityCheck) -> String {
    match check {
        QualityCheck::NameFormat => "Name isn't lowercase words joined by hyphens".to_owned(),
        QualityCheck::SaysWhat => "Doesn't say what it does".to_owned(),
        QualityCheck::SaysWhen => "Doesn't say when to use it".to_owned(),
        QualityCheck::DescriptionFits => "Description is too long for some AI harnesses".to_owned(),
        QualityCheck::ThirdPerson => "Description isn't in the third person".to_owned(),
        QualityCheck::ShortEnough => format!("SKILL.md is over {MAX_SKILL_LINES} lines"),
        QualityCheck::DetailInReferences => "Long detail isn't in linked files".to_owned(),
        QualityCheck::LinksResolve => "Links to a file it doesn't have".to_owned(),
        QualityCheck::HasExample => "No worked example".to_owned(),
        QualityCheck::LowIdleCost => format!("Idle cost is over {MAX_IDLE_TOKENS} tokens"),
    }
}

pub(super) fn quality_fix(check: QualityCheck) -> String {
    format!("{}. {}", check_failure(check), check_fix_hint(check))
}

pub(super) fn quality_fix_for(card: &EvalSkillCard, check: QualityCheck) -> String {
    match check {
        QualityCheck::ShortEnough => {
            if let Some(lines) = card.entrypoint_lines {
                return format!(
                    "SKILL.md is {lines} lines (target under {MAX_SKILL_LINES}). {}",
                    check_fix_hint(check)
                );
            }
            quality_fix(check)
        }
        QualityCheck::LowIdleCost => {
            if let Some(tokens) = card.idle_tokens {
                return format!(
                    "Idle cost is {tokens} tokens (target under {MAX_IDLE_TOKENS}). {}",
                    check_fix_hint(check)
                );
            }
            quality_fix(check)
        }
        _ => quality_fix(check),
    }
}

pub(super) fn summary_status_words(status: SummaryStatus, baseline: &str) -> String {
    match status {
        SummaryStatus::CouldNotFinish => "Couldn't finish".to_owned(),
        SummaryStatus::NotRunYet => "Not run yet".to_owned(),
        SummaryStatus::OlderTests => format!("Older eval on {baseline}, run again"),
        SummaryStatus::FirstRun => "First run".to_owned(),
        SummaryStatus::Same => format!("Same as {baseline}"),
        SummaryStatus::Up { points } => format!("Up {points} from {baseline}"),
        SummaryStatus::Better => format!("Better than {baseline}"),
        SummaryStatus::Down { points } => format!("Down {points} from {baseline}"),
        SummaryStatus::Worse => format!("Worse than {baseline}"),
        SummaryStatus::TooClose => "Too close to call".to_owned(),
        SummaryStatus::Tradeoff => format!("Tradeoff with {baseline}"),
    }
}

fn interval_words(interval: Interval) -> String {
    format!("{}–{}%", interval.low_pct(), interval.high_pct())
}

fn pass_k_words(counts: CaseCounts) -> String {
    if counts.passed_every_time() {
        "passed every time".to_owned()
    } else {
        format!("failed {} of {}", counts.failures(), counts.tries())
    }
}

pub(super) fn case_name(case_id: &CaseId) -> String {
    case_id.as_str().replace('-', " ")
}

pub(super) fn case_prompt(card: &EvalSkillCard, case_id: &CaseId) -> String {
    card.prompts
        .iter()
        .find(|(id, _)| id == case_id)
        .map_or_else(
            || case_name(case_id),
            |(_, prompt)| prompt.split_whitespace().collect::<Vec<_>>().join(" "),
        )
}

fn case_kind(card: &EvalSkillCard, case_id: &CaseId) -> Option<TrialKind> {
    card.cases
        .iter()
        .find(|shape| &shape.id == case_id)
        .map(|shape| shape.kind)
}

pub(super) const fn kind_tag(kind: Option<TrialKind>) -> &'static str {
    match kind {
        Some(TrialKind::Task) => TASK,
        Some(TrialKind::ShouldLoad | TrialKind::ShouldNotLoad) => "Trigger",
        None => "",
    }
}

pub(super) fn case_tag(card: &EvalSkillCard, case_id: &CaseId) -> &'static str {
    kind_tag(case_kind(card, case_id))
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum EvalGroup {
    Running,
    NeedsYou,
    Stopped,
    QuickChecks,
    Tested,
    NotScored,
    NotTested,
}

impl EvalGroup {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::NeedsYou => "Needs you",
            Self::Stopped => "Stopped",
            Self::QuickChecks => "Quick runs",
            Self::Tested => "Scored",
            Self::NotScored => "Not scored",
            Self::NotTested => "Not run yet",
        }
    }
}

pub(super) fn group_of(card: &EvalSkillCard) -> EvalGroup {
    if card.needs_you() {
        EvalGroup::NeedsYou
    } else if stopped_run(card).is_some() {
        EvalGroup::Stopped
    } else if card.suite_error.is_some() {
        EvalGroup::NotScored
    } else if is_quick_check(card) {
        EvalGroup::QuickChecks
    } else if card.summary.scored.is_some() {
        EvalGroup::Tested
    } else {
        EvalGroup::NotTested
    }
}

/// Whether the head's result is a quick check: one trial per case, finished, so it shows its
/// counts and never a score.
fn is_quick_check(card: &EvalSkillCard) -> bool {
    card.summary.quick_check && card.suite_error.is_none() && stopped_run(card).is_none()
}

fn kind_counts(card: &EvalSkillCard) -> [Option<(u32, u32)>; 2] {
    let (mut triggers, mut task) = ((0, 0), (0, 0));
    for case in &card.summary.cases {
        let counts = if case_kind(card, &case.case_id) == Some(TrialKind::Task) {
            &mut task
        } else {
            &mut triggers
        };
        counts.0 += case.counts.passes();
        counts.1 += case.counts.tries();
    }
    [triggers, task].map(|counts| (counts.1 > 0).then_some(counts))
}

fn measure_counts(card: &EvalSkillCard, measure: Measure) -> Option<(u32, u32)> {
    if let Some(measured) = card.summary.measure(measure) {
        return Some((measured.head.passes(), measured.head.tries()));
    }
    let [triggers, task] = kind_counts(card);
    match measure {
        Measure::Triggers => triggers,
        Measure::Task => task,
    }
}

fn quick_check_counts(card: &EvalSkillCard) -> String {
    let [triggers, task] = kind_counts(card).map(Option::unwrap_or_default);
    let parts: Vec<String> = [("triggers", triggers), ("task", task)]
        .into_iter()
        .filter(|(_, (_, tries))| *tries > 0)
        .map(|(name, (passes, tries))| format!("{name} {passes} of {tries}"))
        .collect();
    let line = parts.join(", ");
    let mut chars = line.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct QuickCheck {
    pub(super) label: SharedString,
    pub(super) run_standard: Option<SharedString>,
}

fn quick_check_headline(card: &EvalSkillCard) -> String {
    let (passes, tries) = kind_counts(card)
        .into_iter()
        .flatten()
        .fold((0u32, 0u32), |acc, (p, t)| (acc.0 + p, acc.1 + t));
    if tries == 0 {
        return "Quick run finished.".to_owned();
    }
    format!("{passes} of {tries} passed.")
}

fn quick_check(card: &EvalSkillCard, setup: &RunSetup, stats: &TrialStats) -> Option<QuickCheck> {
    if !is_quick_check(card) {
        return None;
    }
    Some(QuickCheck {
        label: "Quick run".into(),
        run_standard: run_popover::run_standard(card, &setup.harnesses(), setup, stats),
    })
}

fn not_run(card: &EvalSkillCard) -> bool {
    card.suite_error.is_none()
        && card.summary.scored.is_none()
        && card.summary.infrastructure_failures == 0
        && !is_quick_check(card)
        && stopped_run(card).is_none()
}

pub(super) fn status(card: &EvalSkillCard) -> String {
    if card.suite_error.is_some() {
        return "Eval can't be read".to_owned();
    }
    if let Some(run) = stopped_run(card) {
        return format!("Stopped at {} of {}", run.finished, run.planned);
    }
    if is_quick_check(card) {
        return quick_check_counts(card);
    }
    if card.summary.scored.is_none() && card.summary.infrastructure_failures == 0 {
        return match card.cases.len() {
            0 => "Add an eval for a score".to_owned(),
            1 => "1 case to run".to_owned(),
            count => format!("{count} cases to run"),
        };
    }
    match card.update_waiting {
        Some(engine::upstream::PauseReason::Regressed) => {
            return "Update would be worse".to_owned();
        }
        Some(engine::upstream::PauseReason::Unfinished) => {
            return update_waits_unfinished(card.update_check_unfinished);
        }
        Some(engine::upstream::PauseReason::TooClose) => return UPDATE_WAITS_TOO_CLOSE.to_owned(),
        Some(engine::upstream::PauseReason::Checking) => return "Checking an update".to_owned(),
        _ => {}
    }
    if card.summary.uplift.is_some_and(Uplift::makes_worse) {
        return MAKES_RESULTS_WORSE.to_owned();
    }
    summary_status_words(card.summary.status(), &baseline_label(card))
}

/// A row's status line: the band word first, so a tile's color never says it alone.
#[cfg(test)]
pub(super) fn row_status(card: &EvalSkillCard) -> String {
    // No band while a stopped run has no score yet.
    let rating = card
        .summary
        .rating()
        .filter(|_| stopped_run(card).is_none());
    match rating.map(rating_word) {
        Some(band) if card.suite_error.is_none() => format!("{band}. {}", status(card)),
        _ => status(card),
    }
}

/// What the status's icon means, so color never carries it alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StatusKind {
    Better,
    Worse,
    Neutral,
    Problem,
    Danger,
}

pub(super) fn status_kind(card: &EvalSkillCard) -> StatusKind {
    if (card.suite_error.is_some() && !card.from_source)
        || (card.summary.scored.is_none() && card.summary.infrastructure_failures > 0)
        || matches!(
            card.update_waiting,
            Some(
                engine::upstream::PauseReason::Unfinished | engine::upstream::PauseReason::TooClose
            )
        )
    {
        return StatusKind::Problem;
    }
    match card.summary.comparison.verdict() {
        Some(ChangeVerdict::Worse) => StatusKind::Worse,
        Some(ChangeVerdict::Better) => StatusKind::Better,
        _ if card.summary.uplift.is_some_and(Uplift::makes_worse) => StatusKind::Worse,
        _ => StatusKind::Neutral,
    }
}

pub(super) fn score_tile(card: &EvalSkillCard) -> Option<(String, &'static str)> {
    if stopped_run(card).is_some() {
        return None;
    }
    Some((
        card.summary.score()?.to_string(),
        rating_word(card.summary.rating()?),
    ))
}

pub(super) const NO_SCORE_UNTIL_FINISHED: &str = "No score until the run finishes.";

/// The head's newest run when it stopped (by the person, a quit or a crash) with trials Finish
/// run can still run.
fn stopped_run(card: &EvalSkillCard) -> Option<&LatestRunState> {
    finish_run(card)?;
    card.latest_run.as_ref()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct StoppedStrip {
    pub(super) line: SharedString,
    pub(super) counts: Option<SharedString>,
    pub(super) finish: SharedString,
}

pub(super) fn stopped_strip(card: &EvalSkillCard) -> Option<StoppedStrip> {
    let run = stopped_run(card)?;
    let so_far = |name: &str, counts: CaseCounts| {
        (counts.tries() > 0)
            .then(|| format!("{name} {} of {} so far", counts.passes(), counts.tries()))
    };
    let counts: Vec<String> = [so_far("Triggers", run.triggers), so_far("Task", run.tasks)]
        .into_iter()
        .flatten()
        .collect();
    let missing = run.missing.len();
    Some(StoppedStrip {
        line: format!("Stopped at {} of {} trials.", run.finished, run.planned).into(),
        counts: (!counts.is_empty()).then(|| counts.join(", ").into()),
        finish: format!(
            "Finish run ({missing} {})",
            if missing == 1 { "trial" } else { "trials" }
        )
        .into(),
    })
}

pub(super) fn band(card: &EvalSkillCard) -> Option<ScoreBand> {
    card.summary.band()
}

pub(super) fn headline(card: &EvalSkillCard) -> String {
    if let Some(error) = &card.suite_error {
        if card.from_source {
            // Not the person's to fix, so no alert: the reason names the case, and the
            // reader's own words follow under Details.
            return error.message.clone();
        }
        // What is wrong is said once, in the callout below.
        return "Kitling can't read this skill's eval.".to_owned();
    }
    if is_quick_check(card) {
        return quick_check_headline(card);
    }
    // The run strip below says how far it got and offers to finish it.
    if stopped_run(card).is_some() {
        return NO_SCORE_UNTIL_FINISHED.to_owned();
    }
    if card.summary.scored.is_none() {
        if card.summary.infrastructure_failures > 0 {
            return if card.cases.is_empty() {
                "The last run couldn't finish, and this version has no cases. Add an eval to \
                 score it."
                    .to_owned()
            } else {
                "No trial finished, so there's no score yet. See why below, then run again."
                    .to_owned()
            };
        }
        // Run eval in the toolbar is the next step; planned cases and counts sit below.
        return if card.cases.is_empty() {
            "No eval yet".to_owned()
        } else {
            "No results yet".to_owned()
        };
    }
    // The tile beside it shows the score and band; the headline gives the one verdict, with
    // the measures that decided it.
    let baseline = baseline_label(card);
    match card.summary.comparison.verdict() {
        Some(ChangeVerdict::Worse) => format!(
            "Worse than {baseline}.{}",
            measures_that(card, MeasureChange::Worse)
        ),
        Some(ChangeVerdict::Better) => format!(
            "Better than {baseline}.{}",
            measures_that(card, MeasureChange::Better)
        ),
        Some(ChangeVerdict::Tradeoff(cost)) => format!(
            "Tradeoff with {baseline}. Scores {} {}, and uses {}% {} tokens per task.",
            cost.score_delta.unsigned_abs(),
            if cost.score_delta < 0 {
                "lower"
            } else {
                "higher"
            },
            cost.tokens_per_task_change_pct.unsigned_abs(),
            if cost.tokens_per_task_change_pct < 0 {
                "fewer"
            } else {
                "more"
            },
        ),
        Some(ChangeVerdict::TooClose) => {
            format!("Too close to call against {baseline}: results moved, but not beyond chance.")
        }
        Some(ChangeVerdict::Same) => format!("Same as {baseline}."),
        None => {
            let passed = card
                .summary
                .cases
                .iter()
                .filter(|case| case.counts.passed_every_time())
                .count();
            format!(
                "{passed} of {} passed every time.",
                tests(card.summary.cases.len())
            )
        }
    }
}

fn measures_that(card: &EvalSkillCard, which: MeasureChange) -> String {
    card.summary
        .measures
        .iter()
        .filter(|measure| measure.change == Some(which))
        .filter_map(|measure| {
            let before = measure.baseline?;
            let direction = if which == MeasureChange::Worse {
                "down"
            } else {
                "up"
            };
            let was = if before.tries() == measure.head.tries() {
                before.passes().to_string()
            } else {
                format!("{} of {}", before.passes(), before.tries())
            };
            Some(format!(
                " {} {} of {}, {direction} from {was}.",
                measure_name(measure.measure),
                measure.head.passes(),
                measure.head.tries()
            ))
        })
        .collect()
}

const fn measure_name(measure: Measure) -> &'static str {
    match measure {
        Measure::Triggers => TRIGGERS,
        Measure::Task => TASK,
    }
}

fn verdict_in_headline(card: &EvalSkillCard) -> bool {
    card.suite_error.is_none()
        && card.summary.scored.is_some()
        && !is_quick_check(card)
        && stopped_run(card).is_none()
        && matches!(card.summary.comparison, Comparison::Compared(_))
        && card.update_waiting.is_none()
        && !card.summary.uplift.is_some_and(Uplift::makes_worse)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunEnvItem {
    pub(super) harness: HarnessId,
    pub(super) model: SharedString,
    pub(super) effort: Option<SharedString>,
    pub(super) label: SharedString,
}

fn run_env_item(
    harness: HarnessId,
    model_id: &str,
    effort: Option<&str>,
    catalogs: &ModelCatalogs,
) -> RunEnvItem {
    let name = catalogs.name(harness, model_id);
    let label = effort.map_or_else(
        || format!("{}, {name}", display_name(harness)),
        |effort| format!("{}, {name}, {effort}", display_name(harness)),
    );
    RunEnvItem {
        harness,
        model: name.to_owned().into(),
        effort: effort.map(|effort| effort.to_owned().into()),
        label: label.into(),
    }
}

pub(super) fn run_env(card: &EvalSkillCard, catalogs: &ModelCatalogs) -> Vec<RunEnvItem> {
    if not_run(card) && !card.cases.is_empty() {
        return card
            .run_on
            .iter()
            .filter_map(|(harness, run)| {
                let model = run
                    .model
                    .as_deref()
                    .filter(|model| !model.trim().is_empty())?;
                Some(run_env_item(
                    *harness,
                    model,
                    run.effort
                        .as_ref()
                        .map(domain::eval_suite::EvalEffort::label),
                    catalogs,
                ))
            })
            .collect();
    }
    if (card.summary.scored.is_none() && !is_quick_check(card)) || stopped_run(card).is_some() {
        return Vec::new();
    }
    card.ran_on
        .iter()
        .map(|ran| {
            run_env_item(
                ran.harness,
                &ran.model,
                ran.effort
                    .as_ref()
                    .map(domain::eval_suite::EvalEffort::label),
                catalogs,
            )
        })
        .collect()
}

pub(super) fn result_label(card: &EvalSkillCard, catalogs: &ModelCatalogs) -> Option<String> {
    if (card.summary.scored.is_none() && !is_quick_check(card)) || stopped_run(card).is_some() {
        return None;
    }
    if card.summary.comparison == Comparison::NotComparable(NotComparable::OtherModel)
        && let Some((_ran, before)) = card.ran_on.iter().find_map(|ran| {
            card.previous_ran_on
                .iter()
                .find(|before| before.harness == ran.harness && before.model != ran.model)
                .map(|before| (ran, before))
        })
    {
        let before_name = catalogs.name(before.harness, &before.model);
        return Some(format!("Not compared with {before_name} runs"));
    }
    None
}

pub(super) fn score_from(card: &EvalSkillCard) -> Option<&'static str> {
    match card.summary.scored?.from {
        ScoreFrom::Both => None,
        ScoreFrom::TriggersOnly => Some("Score from triggers only."),
        ScoreFrom::TaskOnly => Some("Score from tasks only."),
    }
}

/// The head's trials that never finished, which count as failed: "2 trials timed out and count
/// as failed."
pub(super) fn unfinished_line(card: &EvalSkillCard) -> Option<String> {
    let UnfinishedTrials { count, how } = card.summary.unfinished?;
    let (trials, count_as) = if count == 1 {
        ("trial", "counts")
    } else {
        ("trials", "count")
    };
    Some(match how {
        HowUnfinished::TimedOut => {
            format!("{count} {trials} timed out and {count_as} as failed.")
        }
        HowUnfinished::Stopped => {
            format!("{count} {trials} didn't finish and {count_as} as failed.")
        }
    })
}

pub(super) fn tests(count: usize) -> String {
    counted(count, "case", "cases")
}

pub(super) fn quality_value(card: &EvalSkillCard) -> String {
    // No facts (the files don't make a skill) is not all passing. Facts read from the skill's
    // files stay true while only its eval can't be read.
    if card.quality.is_empty() {
        return "Not measured".to_owned();
    }
    let passed = card.quality.iter().filter(|result| result.passed).count();
    format!("{passed}/{}", card.quality.len())
}

pub(super) fn triggers_value(card: &EvalSkillCard) -> Option<String> {
    let (passes, tries) = measure_counts(card, Measure::Triggers)?;
    Some(format!("{passes}/{tries}"))
}

pub(super) fn task_value(card: &EvalSkillCard) -> Option<String> {
    let (passes, tries) = measure_counts(card, Measure::Task)?;
    Some(format!("{passes}/{tries}"))
}

pub(super) fn task_note(card: &EvalSkillCard) -> Option<String> {
    card.summary
        .uplift
        .filter(|_| !is_quick_check(card))
        .map(uplift_words)
}

pub(super) const fn security_value(card: &EvalSkillCard) -> &'static str {
    security_word(card.summary.security)
}

pub(super) const fn security_kind(level: SecurityLevel) -> StatusKind {
    match level {
        SecurityLevel::None | SecurityLevel::Low => StatusKind::Neutral,
        SecurityLevel::Medium => StatusKind::Problem,
        SecurityLevel::High => StatusKind::Danger,
    }
}

pub(super) fn failed_checks(card: &EvalSkillCard) -> Vec<(QualityCheck, String, &'static str)> {
    let short_enough_failed = card
        .quality
        .iter()
        .any(|result| result.check == QualityCheck::ShortEnough && !result.passed);
    card.quality
        .iter()
        .filter(|result| {
            !(result.passed
                || short_enough_failed && result.check == QualityCheck::DetailInReferences)
        })
        .map(|result| {
            (
                result.check,
                check_label(result.check),
                check_fix_hint(result.check),
            )
        })
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TestRow {
    pub(super) name: String,
    pub(super) tag: &'static str,
    pub(super) harness: HarnessId,
    pub(super) try_index: Option<usize>,
    pub(super) result: String,
    pub(super) passed: bool,
    pub(super) change: Option<String>,
    pub(super) detail: String,
    pub(super) label: String,
}

pub(super) fn test_rows(card: &EvalSkillCard) -> Vec<TestRow> {
    card.summary
        .cases
        .iter()
        .map(|case| {
            let name = case_prompt(card, &case.case_id);
            let result = result_words(case.counts);
            let change = case
                .baseline
                .zip(change_word(case.change))
                .map(|(before, word)| format!("was {}, {word}", result_words(before)));
            let interval = wilson(case.counts.passes(), case.counts.tries())
                .map_or_else(|| "no graded trials".to_owned(), interval_words);
            let mut detail = format!("{interval}, {}", pass_k_words(case.counts));
            if case.counts.infrastructure() > 0 {
                let _ = write!(detail, ", {} couldn't finish", case.counts.infrastructure());
            }
            let task = card
                .cases
                .iter()
                .any(|shape| shape.id == case.case_id && shape.kind == TrialKind::Task);
            if let Some(undecided) = judge_undecided(case.indicators.judge_undecided) {
                let _ = write!(detail, ", {undecided}");
            }
            let single_trial = case.counts.tries() == 1;
            let mut summary = if single_trial && change.is_none() {
                String::new()
            } else {
                change
                    .as_ref()
                    .map_or_else(|| result.clone(), |change| format!("{result} ({change})"))
            };
            // Shown beside the task, never deciding it. On a single trial, omit "loaded in 1 of 1"
            // when it loaded normally and only flag when the skill wasn't loaded.
            if task {
                if single_trial {
                    if case.indicators.graded > 0 && case.indicators.loaded == 0 {
                        if !summary.is_empty() {
                            summary.push_str(", ");
                        }
                        summary.push_str("not loaded");
                    }
                } else if let Some(loaded) = loaded_in(case.indicators) {
                    if !summary.is_empty() {
                        summary.push_str(", ");
                    }
                    summary.push_str(&loaded);
                }
            }
            let spoken_summary = if summary.is_empty() {
                if case.counts.passed_every_time() {
                    "passed".to_owned()
                } else {
                    "failed".to_owned()
                }
            } else {
                summary
            };
            TestRow {
                label: format!("{name}, {spoken_summary}, {detail}"),
                tag: case_tag(card, &case.case_id),
                try_index: card.tries.iter().position(|tries| {
                    tries.case_id == case.case_id
                        && tries.harness == case.harness
                        && !tries.current.is_empty()
                }),
                name,
                harness: case.harness,
                result,
                passed: case.counts.passed_every_time(),
                change,
                detail,
            }
        })
        .collect()
}

fn result_words(counts: CaseCounts) -> String {
    if counts.tries() == 0 {
        "didn't finish".to_owned()
    } else if counts.tries() == 1 {
        format!("{} of {}", counts.passes(), counts.tries())
    } else {
        format!("{}/{} trials", counts.passes(), counts.tries())
    }
}

const fn change_word(change: CaseChange) -> Option<&'static str> {
    match change {
        CaseChange::Regressed => Some("worse"),
        CaseChange::Improved => Some("better"),
        CaseChange::Same => Some("same"),
        CaseChange::ChangedNotCertain { .. } => Some("too close to call"),
        CaseChange::NotEnoughData => Some("not enough data"),
        CaseChange::NoBaseline => None,
    }
}

/// One line of the inspector's footer, read as one label (`text`) and drawn as `parts` that wrap
/// as units, so a narrow footer breaks "Next run: …" between its figures and never inside one
/// ("2.8M–3.5M").
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FooterLine {
    pub(super) text: SharedString,
    pub(super) parts: Vec<SharedString>,
}

impl FooterLine {
    fn whole(text: impl Into<SharedString>) -> Self {
        let text = text.into();
        Self {
            parts: vec![text.clone()],
            text,
        }
    }
}

pub(super) fn trials(count: u32) -> String {
    counted(count, "trial", "trials")
}

fn rounded_duration(duration: Duration) -> String {
    let minutes = (duration.as_secs() + 30) / 60;
    match minutes {
        0 => UNDER_A_MINUTE.to_owned(),
        1..=9 => format!("{minutes} min"),
        10..=57 => format!("{} min", (minutes + 2) / 5 * 5),
        _ => {
            let quarters = (minutes + 7) / 15;
            let (hours, rest) = (quarters / 4, quarters % 4 * 15);
            if rest == 0 {
                format!("{hours} h")
            } else {
                format!("{hours} h {rest} min")
            }
        }
    }
}

const UNDER_A_MINUTE: &str = "under 1 min";

pub(super) fn about_duration(low: Duration, high: Duration) -> String {
    let (low, high) = (rounded_duration(low), rounded_duration(high));
    if low == high {
        return if low == UNDER_A_MINUTE {
            low
        } else {
            format!("about {low}")
        };
    }
    if low == UNDER_A_MINUTE {
        return format!("up to {high}");
    }
    // "10 min–15 min" reads as "10–15 min" when both ends are whole minutes under an hour.
    match (low.strip_suffix(" min"), high.strip_suffix(" min")) {
        (Some(bare), Some(upper))
            if bare.parse::<u64>().is_ok() && upper.parse::<u64>().is_ok() =>
        {
            format!("about {bare}–{high}")
        }
        _ => format!("about {low}–{high}"),
    }
}

const fn rounded_tokens(count: u64) -> u64 {
    let mut scale = 1;
    while count / scale >= 100 {
        scale *= 10;
    }
    (count + scale / 2) / scale * scale
}

pub(super) fn token_range(low: u64, high: u64) -> String {
    crate::routes::usage::usage_presenters::range_label(rounded_tokens(low), rounded_tokens(high))
}

pub(super) fn took(took: RunTook) -> String {
    format!(
        "Took {}, {} tokens",
        took_time(took),
        crate::routes::usage::usage_presenters::short_count(took.tokens)
    )
}

fn took_time(took: RunTook) -> String {
    let seconds = took.duration_ms / 1_000;
    if seconds < 60 {
        return format!("{seconds} s");
    }
    let minutes = (seconds + 30) / 60;
    if minutes < 60 {
        format!("{minutes} min")
    } else if minutes.is_multiple_of(60) {
        format!("{} h", minutes / 60)
    } else {
        format!("{} h {} min", minutes / 60, minutes % 60)
    }
}

pub(super) fn progress(progress: &TrialProgress) -> String {
    format!(
        "Trial {} of {} on {}: {}",
        progress.number,
        progress.total,
        display_name(progress.harness),
        case_name(&progress.case_id)
    )
}

pub(super) fn run_line(run: &EvalRun) -> String {
    if run.stopping {
        STOPPING.to_owned()
    } else {
        run.progress
            .as_ref()
            .map_or_else(|| STARTING.to_owned(), progress)
    }
}

pub(super) fn started_by(actor: &str) -> String {
    let agent = actor.strip_prefix("agent:").unwrap_or(actor);
    format!("Started by {}", domain::revision::agent_display_name(agent))
}

pub(super) fn started_by_line(actor: &str, tokens: u64) -> String {
    format!(
        "{}, {} tokens.",
        started_by(actor),
        crate::routes::usage::usage_presenters::short_count(tokens)
    )
}

pub(super) fn skipped(skipped: &SkippedHarness) -> String {
    format!(
        "Skipped {}: {}",
        display_name(skipped.harness),
        skipped.reason
    )
}

pub(super) fn row_label(card: &EvalSkillCard) -> String {
    match score_tile(card) {
        Some((score, band)) => format!("{}, {score} {band}, {}", card.name, status(card)),
        None => format!("{}, {}", card.name, status(card)),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FailureGroup {
    pub(super) case_id: CaseId,
    pub(super) name: String,
    pub(super) tag: &'static str,
    pub(super) reasons: Vec<String>,
    pub(super) try_index: Option<usize>,
}

impl FailureGroup {
    pub(super) fn label(&self) -> String {
        let name = if self.tag.is_empty() {
            self.name.clone()
        } else {
            format!("{}, {}", self.name, self.tag)
        };
        if self.reasons.is_empty() {
            return name;
        }
        format!("{name}: {}", self.reasons.join(" "))
    }

    pub(super) fn see_label(&self, word: &str) -> String {
        format!("{word} of {}", self.name)
    }
}

/// The failing tests, each once, with what went wrong; the harness is named when more than one
/// ran, since the same test can fail differently in each. See a try opens the tries of the
/// test in the harness that failed first, matched by id, never by its words.
pub(super) fn failure_groups(card: &EvalSkillCard) -> Vec<FailureGroup> {
    let several = card.ran_on.len() > 1;
    let mut groups: Vec<(FailureGroup, HarnessId)> = Vec::new();
    for failure in &card.failures {
        let reason = failure_reason(&failure.outcome);
        let reason = if several {
            format!("{}: {reason}", display_name(failure.harness))
        } else {
            reason
        };
        match groups
            .iter_mut()
            .find(|(group, _)| group.case_id == failure.case_id)
        {
            Some((group, _)) => group.reasons.push(reason),
            None => groups.push((
                FailureGroup {
                    case_id: failure.case_id.clone(),
                    name: case_prompt(card, &failure.case_id),
                    tag: case_tag(card, &failure.case_id),
                    reasons: vec![reason],
                    try_index: None,
                },
                failure.harness,
            )),
        }
    }
    groups
        .into_iter()
        .map(|(mut group, harness)| {
            let has_tries = |tries: &&TryComparison| !tries.current.is_empty();
            let of_case = |tries: &&TryComparison| tries.case_id == group.case_id;
            group.try_index = card
                .tries
                .iter()
                .position(|tries| of_case(&tries) && tries.harness == harness && has_tries(&tries))
                .or_else(|| {
                    card.tries
                        .iter()
                        .position(|tries| of_case(&tries) && has_tries(&tries))
                });
            group
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum FailReason {
    DidntLoad,
    Loaded,
    TaskNotMet,
    TaskPartlyMet,
    CouldntFinish,
    Failed,
}

impl FailReason {
    pub(super) const fn words(self) -> &'static str {
        match self {
            Self::DidntLoad => "Didn't load when it should",
            Self::Loaded => "Loaded when it shouldn't",
            Self::TaskNotMet => "Task not met",
            Self::TaskPartlyMet => "Task partly met",
            Self::CouldntFinish => "Couldn't finish",
            Self::Failed => "Failed",
        }
    }

    const fn shows_reasons(self) -> bool {
        !matches!(self, Self::DidntLoad | Self::Loaded)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ReasonGroup {
    pub(super) reason: FailReason,
    pub(super) title: SharedString,
    pub(super) rows: Vec<FailureGroup>,
}

/// Why `case_id` of `card` failed: never really ran, or by its kind; a task that passed some
/// trials is partly met.
fn fail_reason(card: &EvalSkillCard, case_id: &CaseId) -> FailReason {
    let mut outcomes = card
        .failures
        .iter()
        .filter(|failure| &failure.case_id == case_id)
        .peekable();
    if outcomes.peek().is_some()
        && outcomes.all(|failure| matches!(failure.outcome, TrialOutcome::Infrastructure { .. }))
    {
        return FailReason::CouldntFinish;
    }
    match case_kind(card, case_id) {
        Some(TrialKind::ShouldNotLoad) => FailReason::Loaded,
        Some(TrialKind::Task) => {
            let passed: u32 = card
                .summary
                .cases
                .iter()
                .filter(|case| &case.case_id == case_id)
                .map(|case| case.counts.passes())
                .sum();
            if passed > 0 {
                FailReason::TaskPartlyMet
            } else {
                FailReason::TaskNotMet
            }
        }
        Some(TrialKind::ShouldLoad) => FailReason::DidntLoad,
        None => FailReason::Failed,
    }
}

pub(super) fn reason_groups(card: &EvalSkillCard) -> Vec<ReasonGroup> {
    let mut groups: BTreeMap<FailReason, Vec<FailureGroup>> = BTreeMap::new();
    for mut group in failure_groups(card) {
        let reason = fail_reason(card, &group.case_id);
        if !reason.shows_reasons() {
            group.reasons.clear();
        }
        groups.entry(reason).or_default().push(group);
    }
    groups
        .into_iter()
        .map(|(reason, rows)| ReasonGroup {
            reason,
            title: format!("{} ({})", reason.words(), tests(rows.len())).into(),
            rows,
        })
        .collect()
}

pub(super) fn failure_reason(outcome: &domain::eval_result::TrialOutcome) -> String {
    use domain::eval_result::TrialOutcome;
    match outcome {
        TrialOutcome::Fail { failed } => {
            let mut unique: Vec<String> = Vec::new();
            for failure in failed {
                let text = sentence(&failure.observed);
                if !unique.contains(&text) {
                    unique.push(text);
                }
            }
            unique.join(" ")
        }
        TrialOutcome::Infrastructure { reason } => format!("Couldn't finish: {reason}."),
        TrialOutcome::Pass => String::new(),
    }
}

fn sentence(text: &str) -> String {
    let mut characters = text.chars();
    let mut sentence: String = characters
        .next()
        .map_or_default(|first| first.to_uppercase().chain(characters).collect());
    if !sentence.ends_with('.') {
        sentence.push('.');
    }
    sentence
}

pub(super) fn baseline_label(card: &EvalSkillCard) -> String {
    card.previous.as_ref().map_or_else(
        || "the last version".to_owned(),
        |(_, number)| format!("v{number}"),
    )
}

pub(super) fn try_title(harness: HarnessId) -> String {
    format!("Trials in {}", display_name(harness))
}

pub(super) fn try_outcome(outcome: &domain::eval_result::TrialOutcome) -> String {
    use domain::eval_result::TrialOutcome;
    match outcome {
        TrialOutcome::Pass => "Passed".to_owned(),
        TrialOutcome::Fail { failed } => {
            let mut unique: Vec<&str> = Vec::new();
            for failure in failed {
                let text = failure.observed.as_str();
                if !unique.contains(&text) {
                    unique.push(text);
                }
            }
            format!("Failed: {}", unique.join("; "))
        }
        TrialOutcome::Infrastructure { reason } => format!("Couldn't finish: {reason}"),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StepStyle {
    Line,
    Said,
    Ran,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct StepLine {
    pub(super) style: StepStyle,
    pub(super) label: &'static str,
    pub(super) text: SharedString,
}

pub(super) const WORKSPACE: &str = "<workspace>";

pub(super) fn shorten_workspace(text: &str) -> String {
    const MARKER: &str = "/var/folders/";
    const END: &str = "/workspace";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(MARKER) {
        let start = if rest[..at].ends_with("/private") {
            at - "/private".len()
        } else {
            at
        };
        let token_end = rest[at..]
            .find(|character: char| character.is_whitespace() || "'\"`".contains(character))
            .map_or(rest.len(), |end| at + end);
        let Some(workspace) = rest[at..token_end]
            .find(END)
            .map(|found| at + found + END.len())
        else {
            out.push_str(&rest[..token_end]);
            rest = &rest[token_end..];
            continue;
        };
        out.push_str(&rest[..start]);
        out.push_str(WORKSPACE);
        rest = &rest[workspace..];
    }
    out.push_str(rest);
    out
}

pub(super) fn step_line(step: &engine::eval_trial::TryStep) -> StepLine {
    let text = shorten_workspace(&step.text);
    let (style, label, text) = match step.kind {
        TryStepKind::SkillLoaded => (StepStyle::Line, "", format!("Loaded the skill {text}")),
        TryStepKind::Read => (StepStyle::Line, "", format!("Read {text}")),
        TryStepKind::Command => (
            StepStyle::Ran,
            "Ran",
            match step.exit_code {
                Some(0) | None => text,
                Some(code) => format!("{text}  (exit {code})"),
            },
        ),
        TryStepKind::FileChanged => (StepStyle::Line, "", format!("Changed {text}")),
        TryStepKind::Reply => (StepStyle::Said, "Said", text),
        TryStepKind::Error => (StepStyle::Line, "", format!("Error: {text}")),
    };
    StepLine {
        style,
        label,
        text: text.into(),
    }
}

pub(super) fn try_position(index: usize, total: usize) -> String {
    format!("Trial {} of {total}", index + 1)
}

pub(super) fn go_back_and_keep(card: &EvalSkillCard) -> Option<(String, String)> {
    let ((_, head), (_, previous)) = (card.head.as_ref()?, card.previous.as_ref()?);
    card.awaiting_decision()
        .then(|| (format!("Go back to v{previous}"), format!("Keep v{head}")))
}

/// Results committed to the skill's repository, each on its own line, never blended in.
pub(super) fn repository_lines(card: &EvalSkillCard) -> Vec<String> {
    card.repository
        .iter()
        .map(|result| {
            let score = result.score.map_or_default(|score| format!(": {score}"));
            format!(
                "v{} ran in the repository on {} {} with {}{score} ({})",
                result.version,
                display_name(result.harness),
                result.harness_version,
                result.model,
                result.path
            )
        })
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HarnessGrid {
    pub(super) harnesses: Vec<HarnessId>,
    pub(super) rows: Vec<GridRow>,
    pub(super) disagree: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct GridRow {
    pub(super) name: String,
    pub(super) cells: Vec<String>,
    pub(super) label: String,
}

pub(super) fn harness_grid(card: &EvalSkillCard) -> Option<HarnessGrid> {
    let counts: BTreeMap<(&CaseId, HarnessId), CaseCounts> = card
        .summary
        .cases
        .iter()
        .map(|case| ((&case.case_id, case.harness), case.counts))
        .collect();
    let mut harnesses: Vec<HarnessId> = counts.keys().map(|(_, harness)| *harness).collect();
    harnesses.sort();
    harnesses.dedup();
    if harnesses.len() < 2 {
        return None;
    }
    let mut disagree = false;
    let mut rows = Vec::new();
    let mut case_ids: Vec<&CaseId> = counts.keys().map(|(case_id, _)| *case_id).collect();
    case_ids.dedup();
    for case_id in case_ids {
        let ran: Vec<Option<CaseCounts>> = harnesses
            .iter()
            .map(|harness| counts.get(&(case_id, *harness)).copied())
            .collect();
        let mut outcomes = ran
            .iter()
            .flatten()
            .map(|counts| (counts.passes(), counts.tries()));
        if let Some(first) = outcomes.next() {
            disagree |= outcomes.any(|other| other != first);
        }
        let cells: Vec<String> = ran
            .iter()
            .map(|counts| counts.map_or_default(result_words))
            .collect();
        let name = case_name(case_id);
        let label = format!(
            "{name}: {}",
            harnesses
                .iter()
                .zip(&cells)
                .map(|(harness, cell)| format!(
                    "{} {}",
                    display_name(*harness),
                    if cell.is_empty() { "not run" } else { cell }
                ))
                .collect::<Vec<_>>()
                .join(", ")
        );
        rows.push(GridRow { name, cells, label });
    }
    Some(HarnessGrid {
        harnesses,
        rows,
        disagree,
    })
}

pub(super) fn finish_notification(card: &EvalSkillCard) -> (String, String) {
    match card.update_waiting {
        Some(engine::upstream::PauseReason::Regressed) => {
            return (
                format!("{}: the update didn't apply", card.name),
                update_regressed(
                    card.head.as_ref().map_or(0, |(_, number)| *number),
                    card.update_check_failing,
                ),
            );
        }
        Some(engine::upstream::PauseReason::TooClose) => {
            return (
                format!("{}: the update didn't apply", card.name),
                format!("Too close to call. {}", too_close_cases(card)),
            );
        }
        _ => {}
    }
    let on = card
        .head
        .as_ref()
        .map_or_default(|(_, number)| format!(" on v{number}"));
    let took = card
        .took
        .map_or_default(|run_took| format!(" Took {}.", took_time(run_took)));
    if is_quick_check(card) {
        let counts = quick_check_counts(card);
        let mut chars = counts.chars();
        let counts: String = chars.next().map_or_else(String::new, |first| {
            first.to_lowercase().chain(chars).collect()
        });
        return (
            format!("{}: {counts}", card.name),
            format!("Quick run{on}.{took}"),
        );
    }
    let title = match score_tile(card) {
        Some((score, band)) => format!("{}: {score}, {band}. {}.", card.name, status(card)),
        None => format!("{}: no score. {}.", card.name, status(card)),
    };
    (title, format!("Standard{on}.{took}"))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunNotice {
    pub(super) message: SharedString,
    pub(super) detail: Option<SharedString>,
    pub(super) took: bool,
}

impl From<String> for RunNotice {
    fn from(message: String) -> Self {
        Self {
            message: message.into(),
            detail: None,
            took: false,
        }
    }
}

impl RunNotice {
    fn with_detail(message: &str, detail: &str) -> Self {
        Self {
            message: message.to_owned().into(),
            detail: Some(detail.to_owned().into()),
            took: false,
        }
    }
}

fn no_harness(reasons: &[String]) -> String {
    if reasons.is_empty() {
        return "No AI harness can run this eval.".to_owned();
    }
    let mut reasons: Vec<&str> = reasons.iter().map(String::as_str).collect();
    let last = reasons.pop().unwrap_or_default();
    let listed = if reasons.is_empty() {
        last.to_owned()
    } else {
        format!("{}, and {last}", reasons.join(", "))
    };
    format!("No AI harness can run this eval: {listed}.")
}

pub(super) fn finish_notice(
    finished: &Result<EvalRunFinished, EvalRunFailure>,
) -> Option<RunNotice> {
    let notice = match finished {
        Ok(EvalRunFinished {
            status: EvalRunStatus::Done,
            took: run_took,
            ..
        }) => RunNotice {
            took: true,
            ..took(*run_took).into()
        },
        // A run's end is never `Running` or `Interrupted` (storage refuses them); were one
        // reported, it stopped like a cancelled run.
        Ok(EvalRunFinished {
            status: EvalRunStatus::Cancelled | EvalRunStatus::Interrupted | EvalRunStatus::Running,
            ..
        }) => return None,
        Ok(EvalRunFinished {
            status: EvalRunStatus::Failed,
            ..
        }) => "No trial could finish. See why below.".to_owned().into(),
        Err(EvalRunFailure { kind, detail }) => match kind {
            // The run strip offers Change model beside it.
            EvalRunFailureKind::ModelRefused(refusal) => model_refused(refusal).into(),
            // The page read before the last results landed: say so, not that it failed.
            EvalRunFailureKind::UpToDate => "Up to date: every case already ran on this version."
                .to_owned()
                .into(),
            EvalRunFailureKind::NoHarness { reasons } => no_harness(reasons).into(),
            // What can't run is already said in words ("this version has no cases: …").
            EvalRunFailureKind::Plan => format!("The run couldn't start: {detail}.").into(),
            EvalRunFailureKind::NotSaved => RunNotice::with_detail(
                "The run stopped: Kitling couldn't save its results.",
                detail,
            ),
            EvalRunFailureKind::Skill => {
                RunNotice::with_detail("Kitling can't read this eval.", detail)
            }
            EvalRunFailureKind::Library => RunNotice::with_detail(
                "The run couldn't start: Kitling couldn't read this skill from your Library.",
                detail,
            ),
            EvalRunFailureKind::Busy => RunNotice::with_detail(
                "The run didn't start: your Library is busy or closing.",
                detail,
            ),
            EvalRunFailureKind::Stopped => {
                RunNotice::with_detail("The run stopped before it finished.", detail)
            }
        },
    };
    Some(notice)
}

pub(super) fn follow_up_failed(error: &LibraryMutationError) -> String {
    format!("Kitling couldn't act on the check's result: {error}")
}

pub(super) fn change_failed(error: LibraryMutationSubmissionError) -> String {
    format!(
        "Kitling couldn't make that change. {}",
        crate::presenters::submission_error_message(error)
    )
}

pub(super) fn check_failed(error: &str) -> String {
    format!("Kitling couldn't save that: {error}")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Callout {
    pub(super) alert: Option<CalloutAlert>,
    pub(super) actions: Vec<CalloutAction>,
    pub(super) details: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CalloutAlert {
    pub(super) title: String,
    pub(super) message: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum CalloutAction {
    UseUpdateAnyway,
    RunCheckAgain,
    SeeCases,
    GoBack(String),
    Keep(String),
}

impl CalloutAction {
    pub(super) fn label(&self) -> &str {
        match self {
            Self::UseUpdateAnyway => USE_UPDATE_ANYWAY,
            Self::RunCheckAgain => RUN_CHECK_AGAIN,
            Self::SeeCases => SEE_CASES,
            Self::GoBack(label) | Self::Keep(label) => label,
        }
    }
}

/// A waiting update whose check moved a measure down without a certain answer: the row's
/// status and the callout's title. Updates stay safe, so it waits for the person.
pub(super) const UPDATE_WAITS_TOO_CLOSE: &str = "Update waits: too close to call";
pub(super) const SEE_CASES: &str = "See cases";

pub(super) fn too_close_cases(card: &EvalSkillCard) -> String {
    too_close_line(&card_version(card), card.update_check_failing)
}

fn card_version(card: &EvalSkillCard) -> String {
    card.head.as_ref().map_or_else(
        || "this version".to_owned(),
        |(_, number)| format!("v{number}"),
    )
}

pub(super) fn too_close_line(version: &str, failing: Option<u32>) -> String {
    match failing {
        Some(0) | None => format!(
            "The update scored lower than {version}, but not beyond chance, so it doesn't \
             apply on its own."
        ),
        Some(1) => format!("1 case {version} passed every time now fails."),
        Some(count) => format!("{count} cases {version} passed every time now fail."),
    }
}

pub(super) fn update_regressed(head: u32, failing: Option<u32>) -> String {
    let update = head + 1;
    match failing {
        Some(0) | None => format!("v{update} did worse than v{head}."),
        Some(1) => format!("v{update} fails 1 case v{head} passed."),
        Some(count) => format!("v{update} fails {count} cases v{head} passed."),
    }
}

/// Under [`update_regressed`]: the held update never applied on its own.
pub(super) const UPDATE_DIDNT_APPLY: &str = "The update didn't apply.";

pub(super) fn update_waits_unfinished(trials: Option<UnfinishedTrials>) -> String {
    let Some(UnfinishedTrials { count, how }) = trials else {
        return "Update waits: its check couldn't finish".to_owned();
    };
    let count = counted(count, "trial", "trials");
    match how {
        HowUnfinished::TimedOut => format!("Update waits: {count} timed out"),
        HowUnfinished::Stopped => format!("Update waits: {count} didn't finish"),
    }
}

pub(super) const CHECK_STOPPED: &str = "Check stopped";

pub(super) fn check_stopped_line(head: u32) -> String {
    format!(
        "The update to v{} waits. Its check stopped before it finished.",
        head + 1
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HeldReason {
    CheckStopped,
    Regressed,
    Unfinished,
    TooClose,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HeldAction {
    SeeCases,
    RunCheckAgain,
    UseUpdateAnyway,
}

pub(super) struct HeldUpdate {
    pub(super) title: String,
    pub(super) body: String,
    pub(super) actions: [HeldAction; 2],
}

pub(super) fn held_update(
    reason: HeldReason,
    head: u32,
    head_label: &str,
    failing: Option<u32>,
    unfinished: Option<UnfinishedTrials>,
) -> HeldUpdate {
    match reason {
        HeldReason::CheckStopped => HeldUpdate {
            title: CHECK_STOPPED.to_owned(),
            body: check_stopped_line(head),
            actions: [HeldAction::RunCheckAgain, HeldAction::UseUpdateAnyway],
        },
        HeldReason::Regressed => HeldUpdate {
            title: update_regressed(head, failing),
            body: UPDATE_DIDNT_APPLY.to_owned(),
            actions: [HeldAction::SeeCases, HeldAction::UseUpdateAnyway],
        },
        HeldReason::Unfinished => HeldUpdate {
            title: update_waits_unfinished(unfinished),
            body: UNFINISHED_COUNTS_AS_FAILED.to_owned(),
            actions: [HeldAction::RunCheckAgain, HeldAction::UseUpdateAnyway],
        },
        HeldReason::TooClose => HeldUpdate {
            title: UPDATE_WAITS_TOO_CLOSE.to_owned(),
            body: too_close_line(head_label, failing),
            actions: [HeldAction::SeeCases, HeldAction::UseUpdateAnyway],
        },
    }
}

fn held_callout(reason: HeldReason, card: &EvalSkillCard) -> Callout {
    let head = card.head.as_ref().map_or(0, |(_, number)| *number);
    let update = held_update(
        reason,
        head,
        &card_version(card),
        card.update_check_failing,
        card.update_check_unfinished,
    );
    Callout {
        alert: Some(CalloutAlert {
            title: update.title,
            message: update.body,
        }),
        actions: update
            .actions
            .into_iter()
            .map(|action| match action {
                HeldAction::SeeCases => CalloutAction::SeeCases,
                HeldAction::RunCheckAgain => CalloutAction::RunCheckAgain,
                HeldAction::UseUpdateAnyway => CalloutAction::UseUpdateAnyway,
            })
            .collect(),
        details: None,
    }
}

fn check_stopped_callout(card: &EvalSkillCard) -> Callout {
    held_callout(HeldReason::CheckStopped, card)
}

/// The callout for a skill that needs the person, in the order [`EvalSkillCard::needs_you`]
/// weighs it: tests that can't be read, an update held as worse or whose check couldn't
/// finish, then a version found worse. A run that couldn't finish has none: the headline says
/// so and the reasons follow. A source's eval Kitling can't read needs no one, so it has only
/// the reader's words under Details.
pub(super) fn callout(card: &EvalSkillCard) -> Option<Callout> {
    if let Some(error) = &card.suite_error
        && card.from_source
    {
        // A source's eval Kitling can't read: nothing to fix here, but the reason is shown.
        return Some(Callout {
            alert: None,
            actions: Vec::new(),
            details: Some(error.detail.clone()),
        });
    }
    if !card.needs_you() {
        return None;
    }
    if let Some(error) = &card.suite_error {
        return Some(Callout {
            alert: Some(CalloutAlert {
                title: "Fix the eval".to_owned(),
                message: format!("{} Open the skill to fix its evals/ folder.", error.message),
            }),
            actions: Vec::new(),
            details: Some(error.detail.clone()),
        });
    }
    if let Some(reason) = match card.update_waiting {
        Some(engine::upstream::PauseReason::Regressed) => Some(HeldReason::Regressed),
        Some(engine::upstream::PauseReason::Unfinished) => Some(HeldReason::Unfinished),
        Some(engine::upstream::PauseReason::TooClose) => Some(HeldReason::TooClose),
        _ => None,
    } {
        return Some(held_callout(reason, card));
    }
    card.summary.scored?;
    // A version found worse, or one that moved down too close to call: the person decides. The
    // headline already says the verdict, so only the two buttons show.
    Some(Callout {
        alert: None,
        actions: go_back_and_keep(card).map_or_default(|(back, keep)| {
            vec![CalloutAction::GoBack(back), CalloutAction::Keep(keep)]
        }),
        details: None,
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ScoreTile {
    pub(super) score: SharedString,
    pub(super) word: &'static str,
    /// How far the score moved since the newest earlier version with a score ("+8 on v5"),
    /// said in the tile in place of the word.
    pub(super) change: Option<SharedString>,
    pub(super) band: Option<ScoreBand>,
    pub(super) label: SharedString,
}

fn score_tile_model(card: &EvalSkillCard) -> Option<ScoreTile> {
    let (score, word) = score_tile(card)?;
    let change = score_change(card);
    let label = change.as_ref().map_or_else(
        || format!("Score {score} out of 100, {word}"),
        |change| format!("Score {score} out of 100, {word}, {change}"),
    );
    Some(ScoreTile {
        label: label.into(),
        score: score.into(),
        word,
        change: change.map(Into::into),
        band: band(card),
    })
}

/// The score's move since the newest earlier version with a score: "+8 on v5", "−3 on v2".
///
/// Only when it moved, and only when the status line doesn't already compare with that
/// version. A version that delivers what the one after it does has no point of its own in
/// the history, so the move is never against the same skill.
pub(super) fn score_change(card: &EvalSkillCard) -> Option<String> {
    if stopped_run(card).is_some() {
        return None;
    }
    let (_, head) = card.head.as_ref()?;
    let score = card.summary.score()?;
    let &(version, before) = card
        .history
        .iter()
        .rev()
        .find(|(version, _)| version < head)?;
    let status_compares = matches!(
        card.summary.status(),
        SummaryStatus::OlderTests
            | SummaryStatus::Same
            | SummaryStatus::Up { .. }
            | SummaryStatus::Better
            | SummaryStatus::Down { .. }
            | SummaryStatus::Worse
            | SummaryStatus::Tradeoff
    );
    if status_compares
        && card
            .previous
            .as_ref()
            .is_some_and(|(_, number)| *number == version)
    {
        return None;
    }
    match score.cmp(&before) {
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(format!("+{} on v{version}", score - before)),
        std::cmp::Ordering::Less => Some(format!("\u{2212}{} on v{version}", before - score)),
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum OverviewFilter {
    #[default]
    All,
    NeedsAttention,
    Passed,
    NotRun,
}

impl OverviewFilter {
    pub(super) const ALL: [Self; 4] = [Self::All, Self::NeedsAttention, Self::Passed, Self::NotRun];

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::NeedsAttention => "Needs attention",
            Self::Passed => "Passed",
            Self::NotRun => "Not run",
        }
    }

    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::All => "evals-filter-all",
            Self::NeedsAttention => "evals-filter-needs-attention",
            Self::Passed => "evals-filter-passed",
            Self::NotRun => "evals-filter-not-run",
        }
    }

    pub(super) const fn matches(self, row: &EvalRow) -> bool {
        match self {
            Self::All => true,
            Self::NeedsAttention => {
                matches!(
                    row.group,
                    EvalGroup::NeedsYou | EvalGroup::Stopped | EvalGroup::NotScored
                ) || matches!(
                    row.kind,
                    StatusKind::Worse | StatusKind::Problem | StatusKind::Danger
                )
            }
            Self::Passed => {
                row.passed
                    && matches!(row.group, EvalGroup::Tested | EvalGroup::QuickChecks)
                    && !matches!(
                        row.kind,
                        StatusKind::Worse | StatusKind::Problem | StatusKind::Danger
                    )
            }
            Self::NotRun => matches!(row.group, EvalGroup::NotTested),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct EvalRow {
    pub(super) resource_id: ResourceId,
    pub(super) name: SharedString,
    pub(super) group: EvalGroup,
    pub(super) status: SharedString,
    pub(super) result: SharedString,
    pub(super) last_run: SharedString,
    pub(super) kind: StatusKind,
    /// A score that is good or better, or a quick check with every trial passed.
    pub(super) passed: bool,
    pub(super) label: SharedString,
    pub(super) tile: Option<ScoreTile>,
    pub(super) running: Option<(RowRunMark, SharedString)>,
}

/// The mark beside a row's run status, so going, paused and queued never look alike.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RowRunMark {
    Going,
    Paused,
    Queued,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RowGroup {
    pub(super) group: EvalGroup,
    pub(super) title: SharedString,
    pub(super) rows: Vec<EvalRow>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Stat {
    pub(super) id: &'static str,
    pub(super) label: &'static str,
    pub(super) value: SharedString,
    pub(super) spoken: SharedString,
    pub(super) note: Option<SharedString>,
    pub(super) kind: StatusKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Breakdown {
    pub(super) stats: Vec<Stat>,
    pub(super) see_checks: bool,
    pub(super) see_security: bool,
    pub(super) committed: Vec<String>,
    /// The harnesses that ran, only when two or more did.
    pub(super) harnesses: Vec<HarnessId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Tests {
    pub(super) rows: Vec<TestRow>,
    /// A harness mark says something only when more than one harness ran.
    pub(super) marks: bool,
    pub(super) undecided: Option<SharedString>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PlannedCase {
    pub(super) name: SharedString,
    pub(super) tag: &'static str,
    pub(super) label: SharedString,
}

/// Whether the skill loaded in a task's trials, beside it and never deciding it: "loaded in 2
/// of 3"; `None` before a graded trial.
pub(super) fn loaded_in(indicators: engine::eval_summary::CaseIndicators) -> Option<String> {
    (indicators.graded > 0)
        .then(|| format!("loaded in {} of {}", indicators.loaded, indicators.graded))
}

pub(super) fn judge_undecided(count: u32) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 trial the judge couldn't decide".to_owned()),
        count => Some(format!("{count} trials the judge couldn't decide")),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TryColumn {
    pub(super) passed: bool,
    pub(super) outcome: String,
    pub(super) steps: Vec<StepLine>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TryModel {
    pub(super) title: SharedString,
    pub(super) prompt: Option<SharedString>,
    pub(super) criterion: Option<SharedString>,
    pub(super) current: Vec<TryColumn>,
    pub(super) baseline: Vec<TryColumn>,
}

pub(super) fn try_column(view: &TryView) -> TryColumn {
    TryColumn {
        passed: view.outcome == TrialOutcome::Pass,
        outcome: shorten_workspace(&try_outcome(&view.outcome)),
        steps: view.steps.iter().map(step_line).collect(),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Checks {
    pub(super) on_save: bool,
    pub(super) before_update: bool,
    /// Whether it follows a source, so it has updates to check.
    pub(super) follows_source: bool,
    /// Why they can't be changed, shown under them: while the eval they run can't be read.
    pub(super) blocked: Option<&'static str>,
}

pub(super) const fn auto_pill(checks: Checks) -> Option<&'static str> {
    match (checks.on_save, checks.before_update) {
        (true, true) => Some("Auto: after save, before updates"),
        (true, false) => Some("Auto: after save"),
        (false, true) => Some("Auto: before updates"),
        (false, false) => None,
    }
}

pub(super) const RUN_AUTOMATICALLY: &str = "Run automatically";

/// Why a skill's automatic runs can't be turned on or off.
pub(super) const CHECKS_BLOCKED: &str = "Can't run until Kitling can read this eval.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CheckKind {
    OnSave,
    BeforeUpdate,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct AutomaticRunAsk {
    pub(super) check: CheckKind,
    pub(super) title: &'static str,
    pub(super) does: String,
    pub(super) costs: Option<String>,
}

pub(super) fn automatic_run_ask(
    card: &EvalSkillCard,
    check: CheckKind,
    setup: &RunSetup,
    stats: &TrialStats,
) -> AutomaticRunAsk {
    let version = card_version(card);
    let cases = if card.head_regression_cases.is_empty() {
        "every case".to_owned()
    } else {
        format!("the cases {version} passed every time")
    };
    let models = runtime::evals::chosen_models(&runtime::evals::run_models(
        &card.models,
        &setup.harnesses(),
        &setup.models,
        &BTreeMap::new(),
    ));
    let on = models
        .iter()
        .map(|(harness, model)| {
            let model = setup.catalogs.name(*harness, model);
            format!("{} ({model})", display_name(*harness))
        })
        .collect::<Vec<_>>();
    let on = join_names(&on);
    let (title, when) = match check {
        CheckKind::OnSave => ("Run after each save", ""),
        CheckKind::BeforeUpdate => ("Run before updates apply", " on each incoming update"),
    };
    let checked: Vec<CaseShape> = card
        .cases
        .iter()
        .filter(|case| {
            card.head_regression_cases.is_empty() || card.head_regression_cases.contains(&case.id)
        })
        .cloned()
        .collect();
    let harnesses: Vec<(HarnessId, Option<String>)> = models
        .iter()
        .map(|(harness, model)| (*harness, Some(model.clone())))
        .collect();
    // The version it compares with already ran: only the checked version's trials run.
    let work = PlannedWork::new(
        &harnesses,
        RunArms {
            versions: 1,
            without_skill: WithoutSkill::Skipped,
        },
        &checked,
        RunDepth::QuickCheck,
    );
    let estimate = eval_estimate::estimate(&work, stats, &card.resource_id, setup.parallelism);
    let costs = (estimate.trials > 0).then(|| {
        let time = (estimate.duration.low + estimate.duration.high) / 2;
        let tokens = estimate.tokens.low.midpoint(estimate.tokens.high);
        let time = rounded_duration(time);
        let time = time
            .strip_prefix("under ")
            .map_or_else(|| format!("About {time}"), |under| format!("Under {under}"));
        format!(
            "{time} and {} tokens each time",
            token_range(tokens, tokens)
        )
    });
    AutomaticRunAsk {
        check,
        title,
        does: format!("Runs {cases}{when}, as a quick check in {on}."),
        costs,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Inspector {
    pub(super) resource_id: ResourceId,
    pub(super) name: SharedString,
    pub(super) region_label: SharedString,
    pub(super) has_tests: bool,
    pub(super) runnable: bool,
    /// Add eval or Edit eval in the toolbar; `None` while its eval can't be read.
    pub(super) sheet_action: Option<SheetAction>,
    pub(super) tile: Option<ScoreTile>,
    pub(super) status: Option<SharedString>,
    pub(super) kicker: Option<SharedString>,
    pub(super) kind: StatusKind,
    pub(super) headline: SharedString,
    pub(super) headline_detail: Option<SharedString>,
    /// The mark beside the headline when it carries the verdict ("Worse than v2. …") in the
    /// status's place, so the change never rests on color alone.
    pub(super) headline_mark: Option<StatusKind>,
    pub(super) callout: Option<Callout>,
    pub(super) breakdown: Breakdown,
    pub(super) failures: Option<(&'static str, Vec<ReasonGroup>)>,
    /// Offered only when the harnesses disagree on a test.
    pub(super) grid: Option<HarnessGrid>,
    pub(super) tests: Option<Tests>,
    /// Suite cases shown before the first run so the person can see what will be tested.
    pub(super) planned_cases: Vec<PlannedCase>,
    pub(super) quality_fixes: Vec<String>,
    pub(super) security_flags: Vec<String>,
    pub(super) checks: Checks,
    pub(super) auto: Option<&'static str>,
    pub(super) took: Option<SharedString>,
    pub(super) version: Option<SharedString>,
    pub(super) ran_at: Option<SharedString>,
    pub(super) duration: Option<SharedString>,
    pub(super) tokens: Option<SharedString>,
    pub(super) stale: Option<(SharedString, SharedString)>,
    pub(super) stopped: Option<StoppedStrip>,
    /// The run strip while the person's run of it goes; `None` otherwise (an agent's run shows
    /// its progress line).
    pub(super) running: Option<RunningStrip>,
    pub(super) queued: Option<QueuedLine>,
    pub(super) quick: Option<QuickCheck>,
    pub(super) run_env: Vec<RunEnvItem>,
    pub(super) result_label: Option<SharedString>,
    pub(super) score_from: Option<SharedString>,
    pub(super) unfinished: Option<SharedString>,
    pub(super) footer: Vec<FooterLine>,
    pub(super) tries: Vec<TryModel>,
    pub(super) this_version: SharedString,
    pub(super) baseline: SharedString,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SheetAction {
    Add,
    Edit,
}

impl SheetAction {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Add => ADD_EVAL,
            Self::Edit => EDIT_EVAL,
        }
    }

    pub(super) fn accessible_name(self, skill: &str) -> String {
        format!("{} for {skill}", self.label())
    }
}

/// Add eval or Edit eval for `card`: none while its eval can't be read (the callout says to fix
/// it) or it has no version to build on.
pub(super) const fn sheet_action(card: &EvalSkillCard) -> Option<SheetAction> {
    if card.suite_error.is_some() || card.head.is_none() {
        return None;
    }
    Some(if card.cases.is_empty() {
        SheetAction::Add
    } else {
        SheetAction::Edit
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PickerRow {
    pub(super) resource_id: ResourceId,
    pub(super) name: SharedString,
    /// Usage summary: "Used 41 times this week" or "Not used this month".
    pub(super) usage: SharedString,
    /// On a suggested row with a failing quality check, why it is suggested:
    /// "No worked example", "Idle cost is over 150 tokens".
    pub(super) reason: Option<SharedString>,
    /// Under the name in the compact Add eval popover: "Used 41 times this week", and on a
    /// suggested row why it is suggested: "Used 41 times this week. Doesn't say when to use it".
    pub(super) line: SharedString,
    /// Accessible name for the full-page picker card or row.
    pub(super) label: SharedString,
}

/// Which rows the picker's list shows, each a place in one of its lists.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct PickerMatches {
    /// Suggested skills, first, and only while searching: they have cards of their own.
    pub(super) suggested: Vec<usize>,
    pub(super) all: Vec<usize>,
}

impl PickerMatches {
    pub(super) const fn is_empty(&self) -> bool {
        self.suggested.is_empty() && self.all.is_empty()
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Picker {
    pub(super) lead: SharedString,
    pub(super) suggested: Vec<PickerRow>,
    pub(super) all: Vec<PickerRow>,
}

impl Picker {
    pub(super) const fn is_empty(&self) -> bool {
        self.suggested.is_empty() && self.all.is_empty()
    }

    /// The rows for `query`, matched against names in any case; without one, every skill that
    /// is not suggested.
    pub(super) fn matches(&self, query: &str) -> PickerMatches {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return PickerMatches {
                suggested: Vec::new(),
                all: (0..self.all.len()).collect(),
            };
        }
        let places = |rows: &[PickerRow]| {
            rows.iter()
                .enumerate()
                .filter(|(_, row)| row.name.to_lowercase().contains(&query))
                .map(|(place, _)| place)
                .collect()
        };
        PickerMatches {
            suggested: places(&self.suggested),
            all: places(&self.all),
        }
    }

    /// The skill Return opens for `query`: the first that matches, else the first of all.
    pub(super) fn first_for(&self, query: &str) -> Option<&PickerRow> {
        if query.trim().is_empty() {
            return self.suggested.first().or_else(|| self.all.first());
        }
        let matches = self.matches(query);
        let suggested = matches
            .suggested
            .first()
            .map(|place| &self.suggested[*place]);
        suggested.or_else(|| matches.all.first().map(|place| &self.all[*place]))
    }
}

pub(super) const MAX_SUGGESTED: usize = 3;

const DRAFTED_CASES: [(TrialKind, usize, u32); 3] = [
    (TrialKind::ShouldLoad, 5, 0),
    (TrialKind::ShouldNotLoad, 5, 0),
    (TrialKind::Task, 3, 1),
];

pub(super) fn picker_lead(
    setup: &RunSetup,
    stats: &TrialStats,
    resource_id: &ResourceId,
) -> String {
    const LEAD: &str = "Pick a skill. Kitling drafts its cases, you check them, and a quick \
                        check gives a first result";
    if setup.models.is_empty() {
        return format!("{LEAD}.");
    }
    let cases: Vec<CaseShape> = DRAFTED_CASES
        .iter()
        .flat_map(|&(kind, count, judge_calls)| std::iter::repeat_n((kind, judge_calls), count))
        .enumerate()
        .filter_map(|(index, (kind, judge_calls))| {
            Some(CaseShape {
                id: CaseId::try_new(format!("case-{}", index + 1)).ok()?,
                kind,
                judge_calls,
            })
        })
        .collect();
    let harnesses: Vec<(HarnessId, Option<String>)> = setup
        .models
        .iter()
        .map(|(harness, model)| (*harness, Some(model.as_str().to_owned())))
        .collect();
    let work = PlannedWork::new(
        &harnesses,
        RunArms {
            versions: 1,
            without_skill: WithoutSkill::Skipped,
        },
        &cases,
        RunDepth::QuickCheck,
    );
    let estimate = eval_estimate::estimate(&work, stats, resource_id, setup.parallelism);
    let middle = (estimate.duration.low + estimate.duration.high) / 2;
    let minutes = ((middle.as_secs() + 30) / 60).max(1);
    let minutes = if minutes >= 10 {
        (minutes + 2) / 5 * 5
    } else {
        minutes
    };
    if minutes == 1 {
        format!("{LEAD} in about 1 minute.")
    } else {
        format!("{LEAD} in about {minutes} minutes.")
    }
}

pub(super) fn usage_line(loads: RecentLoads) -> String {
    match loads {
        RecentLoads { week: 1, .. } => "Used once this week".to_owned(),
        RecentLoads { week: 2.., .. } => format!("Used {} times this week", loads.week),
        RecentLoads { month: 0, .. } => "Not used this month".to_owned(),
        RecentLoads { month: 1, .. } => "Used once this month".to_owned(),
        RecentLoads { month, .. } => format!("Used {month} times this month"),
    }
}

struct PickerSkill<'a> {
    resource_id: &'a ResourceId,
    name: &'a str,
    loads: RecentLoads,
    failing: Option<QualityCheck>,
}

impl PickerSkill<'_> {
    fn row(&self, reason: Option<QualityCheck>) -> PickerRow {
        let usage = usage_line(self.loads);
        let reason_text = reason.map(check_failure);
        let line = reason_text
            .as_deref()
            .map_or_else(|| usage.clone(), |reason| format!("{usage}. {reason}"));
        let label = reason_text.as_deref().map_or_else(
            || format!("{}, {usage}", self.name),
            |reason| format!("{}, {reason}, {usage}", self.name),
        );
        PickerRow {
            resource_id: self.resource_id.clone(),
            name: self.name.to_owned().into(),
            usage: usage.into(),
            reason: reason_text.map(SharedString::from),
            line: line.into(),
            label: label.into(),
        }
    }
}

fn first_failed(quality: &[QualityResult]) -> Option<QualityCheck> {
    QualityCheck::ALL.into_iter().find(|check| {
        quality
            .iter()
            .any(|result| result.check == *check && !result.passed)
    })
}

fn picker_of(overview: &EvalOverview, setup: &RunSetup) -> Picker {
    let loads =
        |resource_id: &ResourceId| overview.loads.get(resource_id).copied().unwrap_or_default();
    let mut skills: Vec<PickerSkill<'_>> = overview
        .untested
        .iter()
        .filter(|skill| skill.head.is_some())
        .map(|skill| PickerSkill {
            resource_id: &skill.resource_id,
            name: &skill.name,
            loads: loads(&skill.resource_id),
            failing: first_failed(&skill.quality),
        })
        .chain(
            overview
                .skills
                .iter()
                .filter(|card| sheet_action(card) == Some(SheetAction::Add))
                .map(|card| PickerSkill {
                    resource_id: &card.resource_id,
                    name: &card.name,
                    loads: loads(&card.resource_id),
                    failing: first_failed(&card.quality),
                }),
        )
        .collect();
    let Some(first) = skills.first() else {
        return Picker::default();
    };
    let lead = picker_lead(setup, &overview.trial_stats, first.resource_id).into();
    skills.sort_by_cached_key(|skill| {
        (
            std::cmp::Reverse(skill.loads.week),
            std::cmp::Reverse(skill.loads.month),
            skill.name.to_lowercase(),
        )
    });
    let used = || skills.iter().filter(|skill| skill.loads.month > 0);
    let mut chosen: Vec<&ResourceId> = used()
        .filter(|skill| skill.failing.is_some())
        .take(MAX_SUGGESTED)
        .map(|skill| skill.resource_id)
        .collect();
    let room = MAX_SUGGESTED - chosen.len();
    let fill: Vec<&ResourceId> = used()
        .filter(|skill| skill.failing.is_none())
        .take(room)
        .map(|skill| skill.resource_id)
        .collect();
    chosen.extend(fill);
    let (suggested, rest): (Vec<&PickerSkill<'_>>, Vec<&PickerSkill<'_>>) = skills
        .iter()
        .partition(|skill| chosen.contains(&skill.resource_id));
    Picker {
        lead,
        suggested: suggested
            .into_iter()
            .map(|skill| skill.row(skill.failing))
            .collect(),
        all: rest.into_iter().map(|skill| skill.row(None)).collect(),
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct QueuedLine {
    pub(super) line: SharedString,
    pub(super) cancel: SharedString,
    pub(super) cancel_label: SharedString,
}

#[derive(Clone, Copy)]
pub(super) struct PageRuns<'a> {
    pub(super) current: Option<&'a EvalRun>,
    pub(super) queued: &'a [(ResourceId, Option<Duration>)],
    pub(super) checks_stopped: &'a BTreeSet<ResourceId>,
    pub(super) zone: chrono::FixedOffset,
}

pub(super) static NO_CHECK_STOPPED: BTreeSet<ResourceId> = BTreeSet::new();

impl PageRuns<'_> {
    #[cfg(test)]
    pub(super) fn idle() -> Self {
        use chrono::Offset as _;
        PageRuns {
            current: None,
            queued: &[],
            checks_stopped: &NO_CHECK_STOPPED,
            zone: chrono::Utc.fix(),
        }
    }

    fn check_stopped(&self, card: &EvalSkillCard) -> bool {
        card.update_waiting == Some(engine::upstream::PauseReason::Checking)
            && self.checks_stopped.contains(&card.resource_id)
            && self
                .current
                .is_none_or(|run| run.resource_id != card.resource_id)
            && self.starts_in(&card.resource_id).is_none()
    }

    #[expect(
        clippy::option_option,
        reason = "whether the skill's run is queued, then whether its start is known"
    )]
    fn starts_in(&self, resource_id: &ResourceId) -> Option<Option<Duration>> {
        self.queued
            .iter()
            .find(|(queued, _)| queued == resource_id)
            .map(|(_, wait)| *wait)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct EvalsPage {
    pub(super) groups: Vec<RowGroup>,
    pub(super) inspector: Option<Inspector>,
    pub(super) picker: Rc<Picker>,
}

impl EvalsPage {
    pub(super) fn rows(&self) -> impl Iterator<Item = &EvalRow> {
        self.groups.iter().flat_map(|group| &group.rows)
    }

    pub(super) fn selected(&self) -> Option<&ResourceId> {
        self.inspector
            .as_ref()
            .map(|inspector| &inspector.resource_id)
    }
}

fn row_result_text(card: &EvalSkillCard) -> String {
    if let Some(run) = stopped_run(card) {
        return format!("{} of {} trials", run.finished, run.planned);
    }
    if is_quick_check(card) {
        let (passes, tries) = kind_counts(card)
            .into_iter()
            .flatten()
            .fold((0u32, 0u32), |acc, (p, t)| (acc.0 + p, acc.1 + t));
        return if tries > 0 {
            format!("{passes}/{tries} passed")
        } else {
            "—".to_owned()
        };
    }
    if card.summary.scored.is_some() {
        return card
            .summary
            .rating()
            .map_or_else(|| "—".to_owned(), |rating| rating_word(rating).to_owned());
    }
    if not_run(card) {
        return match card.cases.len() {
            0 => "No cases".to_owned(),
            1 => "1 case".to_owned(),
            count => format!("{count} cases"),
        };
    }
    "—".to_owned()
}

fn row_concise_status(card: &EvalSkillCard) -> String {
    if card.suite_error.is_some() {
        return "Eval can't be read".to_owned();
    }
    if stopped_run(card).is_some() {
        return "Stopped".to_owned();
    }
    if is_quick_check(card) {
        return "Quick run".to_owned();
    }
    if not_run(card) {
        return "Not run".to_owned();
    }
    status(card)
}

fn row(
    card: &EvalSkillCard,
    group: EvalGroup,
    now_ms: i64,
    running: Option<(RowRunMark, String)>,
) -> EvalRow {
    let last_run = card.ran_at_ms.map_or_else(
        || "—".to_owned(),
        |ran_at| ago(ran_at, now_ms, AgoStyle::Words),
    );
    EvalRow {
        resource_id: card.resource_id.clone(),
        name: card.name.clone().into(),
        group,
        status: row_concise_status(card).into(),
        result: row_result_text(card).into(),
        last_run: last_run.into(),
        kind: status_kind(card),
        passed: card.summary.scored.is_some_and(|scored| {
            if card.summary.quick_check {
                scored.score == 100
            } else {
                matches!(scored.band(), ScoreBand::Good | ScoreBand::Great)
            }
        }),
        label: running.as_ref().map_or_else(
            || row_label(card).into(),
            |(_, running)| format!("{}, {running}", card.name).into(),
        ),
        tile: score_tile_model(card),
        running: running.map(|(mark, running)| (mark, running.into())),
    }
}

fn checked_version(card: &EvalSkillCard, run: &EvalRun) -> Option<u32> {
    let (_, head) = card.head.as_ref()?;
    match run.trigger {
        domain::eval_run::EvalTrigger::OnSave => Some(*head),
        domain::eval_run::EvalTrigger::BeforeUpdate => Some(head + 1),
        domain::eval_run::EvalTrigger::Manual | domain::eval_run::EvalTrigger::Agent => None,
    }
}

fn row_groups(overview: &EvalOverview, runs: &PageRuns<'_>, now_ms: i64) -> Vec<RowGroup> {
    let row_of = |card: &EvalSkillCard, group: EvalGroup| {
        let status = runs
            .current
            .filter(|run| run.resource_id == card.resource_id)
            .map(|run| {
                let mark = if run.paused.is_some() {
                    RowRunMark::Paused
                } else {
                    RowRunMark::Going
                };
                let line =
                    run_strip::running_row(run, checked_version(card, run), now_ms, runs.zone);
                (mark, line)
            })
            .or_else(|| {
                runs.starts_in(&card.resource_id)
                    .map(|wait| (RowRunMark::Queued, run_strip::queued_row(wait)))
            });
        let mut row = row(card, group, now_ms, status);
        // Nothing checks the update: the row says so in "Checking an update"'s place.
        if runs.check_stopped(card) {
            let checking = self::status(card);
            row.label = row.label.replace(&checking, CHECK_STOPPED).into();
            row.status = row.status.replace(&checking, CHECK_STOPPED).into();
        }
        row
    };
    let running = |card: &EvalSkillCard| {
        runs.current
            .is_some_and(|run| run.resource_id == card.resource_id)
    };
    let mut cards: Vec<(EvalGroup, String, &EvalSkillCard)> = overview
        .skills
        .iter()
        .map(|card| {
            let queued = runs
                .queued
                .iter()
                .any(|(resource_id, _)| *resource_id == card.resource_id);
            let group = if running(card) {
                EvalGroup::Running
            } else if card.update_waiting == Some(engine::upstream::PauseReason::Checking)
                && !queued
            {
                EvalGroup::NeedsYou
            } else {
                group_of(card)
            };
            (group, card.name.to_lowercase(), card)
        })
        .collect();
    cards.sort_by(|left, right| (left.0, &left.1).cmp(&(right.0, &right.1)));
    let mut groups: Vec<RowGroup> = Vec::new();
    for (group, _, card) in cards {
        match groups.last_mut() {
            Some(last) if last.group == group => last.rows.push(row_of(card, group)),
            _ => groups.push(RowGroup {
                group,
                title: SharedString::default(),
                rows: vec![row_of(card, group)],
            }),
        }
    }
    for group in &mut groups {
        group.title = format!("{} ({})", group.group.label(), group.rows.len()).into();
    }
    groups
}

fn footer(card: &EvalSkillCard, _now_ms: i64, _setup: &RunSetup) -> Vec<FooterLine> {
    let mut lines = Vec::new();
    if let Some((actor, tokens)) = &card.started_by_agent {
        lines.push(FooterLine::whole(started_by_line(actor, *tokens)));
    }
    lines
}

fn planned_measure_stats(card: &EvalSkillCard) -> Vec<Stat> {
    let triggers = card
        .cases
        .iter()
        .filter(|case| matches!(case.kind, TrialKind::ShouldLoad | TrialKind::ShouldNotLoad))
        .count();
    let tasks = card
        .cases
        .iter()
        .filter(|case| case.kind == TrialKind::Task)
        .count();
    let mut stats = Vec::new();
    for (id, label, count) in [
        ("evals-triggers", TRIGGERS, triggers),
        ("evals-task", TASK, tasks),
    ] {
        if count > 0 {
            let value = count.to_string();
            stats.push(Stat {
                id,
                label,
                spoken: format!("{label} {value}").into(),
                value: value.into(),
                note: None,
                kind: StatusKind::Neutral,
            });
        }
    }
    stats
}

fn breakdown(card: &EvalSkillCard) -> Breakdown {
    // A stopped run's partial pass rates aren't a result: its strip's counts say "so far".
    let result = stopped_run(card).is_none();
    let spoken = |label: &str, value: &str| {
        let words = value.replacen('/', " of ", 1);
        format!("{label} {words}")
    };
    let mut stats = if not_run(card) && !card.cases.is_empty() {
        planned_measure_stats(card)
    } else {
        Vec::new()
    };
    if !not_run(card) || card.cases.is_empty() {
        if let Some(value) = triggers_value(card).filter(|_| result) {
            stats.push(Stat {
                id: "evals-triggers",
                label: TRIGGERS,
                spoken: spoken(TRIGGERS, &value).into(),
                value: value.into(),
                note: None,
                kind: StatusKind::Neutral,
            });
        }
        if let Some(value) = task_value(card).filter(|_| result) {
            stats.push(Stat {
                id: "evals-task",
                label: TASK,
                spoken: spoken(TASK, &value).into(),
                value: value.into(),
                note: task_note(card).map(Into::into),
                kind: StatusKind::Neutral,
            });
        }
    }
    let quality = quality_value(card);
    stats.push(Stat {
        id: "evals-quality",
        label: QUALITY,
        spoken: spoken(QUALITY, &quality).into(),
        value: quality.into(),
        note: None,
        kind: StatusKind::Neutral,
    });
    let security = security_value(card);
    stats.push(Stat {
        id: "evals-security",
        label: SECURITY,
        spoken: format!("{SECURITY} {security}").into(),
        value: security.into(),
        note: None,
        kind: security_kind(card.summary.security),
    });
    Breakdown {
        stats,
        see_checks: card.quality.iter().any(|result| !result.passed),
        see_security: !card.security_flags.is_empty(),
        committed: repository_lines(card),
        harnesses: if card.ran_on.len() > 1 {
            card.ran_on.iter().map(|ran| ran.harness).collect()
        } else {
            Vec::new()
        },
    }
}

fn status_elsewhere(card: &EvalSkillCard) -> bool {
    not_run(card)
        || stopped_run(card).is_some()
        || is_quick_check(card)
        || verdict_in_headline(card)
        || card.summary.comparison == Comparison::NotComparable(NotComparable::OtherModel)
}

fn inspector_status(card: &EvalSkillCard, callout: Option<&Callout>) -> Option<SharedString> {
    if card.suite_error.is_some() && card.from_source {
        return None;
    }
    (!status_elsewhere(card))
        .then(|| status(card))
        .filter(|status| {
            callout
                .and_then(|callout| callout.alert.as_ref())
                .is_none_or(|alert| alert.title != *status)
        })
        .map(Into::into)
}

fn callout_and_status(
    card: &EvalSkillCard,
    runs: &PageRuns<'_>,
) -> (Option<Callout>, Option<SharedString>) {
    if runs.check_stopped(card) {
        return (Some(check_stopped_callout(card)), None);
    }
    let callout = callout(card);
    let status = inspector_status(card, callout.as_ref());
    (callout, status)
}

struct RunMeta {
    has_result: bool,
    label: Option<SharedString>,
    took: Option<SharedString>,
    version: Option<SharedString>,
    ran_at: Option<SharedString>,
    duration: Option<SharedString>,
    tokens: Option<SharedString>,
}

fn result_and_took(card: &EvalSkillCard, now_ms: i64, catalogs: &ModelCatalogs) -> RunMeta {
    let took_raw = card.took.filter(|_| stopped_run(card).is_none());
    let took_text = took_raw.map(took).map(Into::into);
    let duration = took_raw.map(|run| took_time(run).into());
    let tokens =
        took_raw.map(|run| crate::routes::usage::usage_presenters::short_count(run.tokens).into());
    let has_result =
        (card.summary.scored.is_some() || is_quick_check(card)) && stopped_run(card).is_none();
    let unrun_with_cases = not_run(card) && !card.cases.is_empty();
    let version = (has_result || unrun_with_cases)
        .then(|| {
            card.head
                .as_ref()
                .map(|(_, number)| format!("v{number}").into())
        })
        .flatten();
    let ran_at = if has_result {
        card.ran_at_ms
            .map(|ms| ago(ms, now_ms, AgoStyle::Words).into())
    } else if unrun_with_cases {
        Some("Not run".into())
    } else {
        None
    };
    let label = result_label(card, catalogs).map(Into::into);
    RunMeta {
        has_result,
        label,
        took: took_text,
        version,
        ran_at,
        duration,
        tokens,
    }
}

fn planned_cases_of(card: &EvalSkillCard) -> Vec<PlannedCase> {
    card.cases
        .iter()
        .map(|case| {
            let name = case_prompt(card, &case.id);
            let tag = case_tag(card, &case.id);
            let label = format!("{name}, {tag}, not run yet");
            PlannedCase {
                name: name.into(),
                tag,
                label: label.into(),
            }
        })
        .collect()
}

fn unrun_copy(card: &EvalSkillCard) -> (Option<SharedString>, Option<SharedString>) {
    if !not_run(card) {
        return (None, None);
    }
    if card.cases.is_empty() {
        (
            None,
            Some(
                "Add cases to test when this skill triggers and how well it completes tasks."
                    .into(),
            ),
        )
    } else {
        (
            Some("Ready to run".into()),
            Some("Run the eval to measure trigger accuracy and task quality.".into()),
        )
    }
}

fn tries_of(card: &EvalSkillCard) -> Vec<TryModel> {
    card.tries
        .iter()
        .map(|comparison| TryModel {
            title: try_title(comparison.harness).into(),
            prompt: comparison.prompt.clone().map(SharedString::from),
            criterion: comparison.criterion.clone().map(SharedString::from),
            current: comparison.current.iter().map(try_column).collect(),
            baseline: comparison.baseline.iter().map(try_column).collect(),
        })
        .collect()
}

fn inspector_failures(card: &EvalSkillCard) -> Option<(&'static str, Vec<ReasonGroup>)> {
    let failures = reason_groups(card);
    (!failures.is_empty()).then(|| {
        let heading = if card.summary.scored.is_some() || is_quick_check(card) {
            WHAT_FAILED
        } else {
            "Why it couldn't finish"
        };
        (heading, failures)
    })
}

pub(super) fn inspector(
    card: &EvalSkillCard,
    now_ms: i64,
    setup: &RunSetup,
    stats: &TrialStats,
    runs: &PageRuns<'_>,
) -> Inspector {
    let run = runs
        .current
        .filter(|run| run.resource_id == card.resource_id);
    let mut tries = tries_of(card);
    let running = run
        .and_then(|run| run_strip::running_strip(card, run, now_ms, runs.zone, tries.len()))
        .map(|(strip, live_tries)| {
            tries.extend(live_tries);
            strip
        });
    let queued = runs.starts_in(&card.resource_id).map(|wait| QueuedLine {
        line: run_strip::queued_row(wait).into(),
        cancel: run_strip::CANCEL_QUEUED.into(),
        cancel_label: format!("Cancel the queued run of {}", card.name).into(),
    });
    let failures = inspector_failures(card);
    let rows = test_rows(card);
    let tests = (!rows.is_empty()).then(|| Tests {
        rows,
        marks: card.ran_on.len() > 1,
        undecided: judge_undecided(card.summary.judge_undecided).map(Into::into),
    });
    let planned_cases = if tests.is_none() && failures.is_none() && card.suite_error.is_none() {
        planned_cases_of(card)
    } else {
        Vec::new()
    };
    let (kicker, headline_detail) = unrun_copy(card);
    let (callout, inspector_line) = callout_and_status(card, runs);
    let status_elsewhere = status_elsewhere(card);
    let meta = result_and_took(card, now_ms, &setup.catalogs);
    let kind = status_kind(card);
    let checks = Checks {
        on_save: card.checks.on_save.is_on(),
        before_update: card.checks.before_update.is_on(),
        follows_source: card.from_source,
        blocked: card.suite_error.is_some().then_some(CHECKS_BLOCKED),
    };
    Inspector {
        resource_id: card.resource_id.clone(),
        name: card.name.clone().into(),
        region_label: format!("{} evals", card.name).into(),
        has_tests: !card.cases.is_empty(),
        runnable: !card.cases.is_empty() && card.head.is_some(),
        sheet_action: sheet_action(card),
        tile: score_tile_model(card),
        status: inspector_line,
        kicker,
        quick: quick_check(card, setup, stats),
        run_env: run_env(card, &setup.catalogs),
        headline_mark: (status_elsewhere && meta.has_result)
            .then_some(kind)
            .filter(|kind| *kind != StatusKind::Neutral),
        result_label: meta.label,
        score_from: score_from(card).map(Into::into),
        unfinished: unfinished_line(card).map(Into::into),
        kind,
        headline: headline(card).into(),
        headline_detail,
        callout,
        breakdown: breakdown(card),
        failures,
        grid: harness_grid(card).filter(|grid| grid.disagree),
        tests,
        planned_cases,
        quality_fixes: failed_checks(card)
            .into_iter()
            .map(|(check, _, _)| quality_fix_for(card, check))
            .collect(),
        security_flags: card.security_flags.clone(),
        auto: auto_pill(checks),
        checks,
        took: meta.took,
        version: meta.version,
        ran_at: meta.ran_at,
        duration: meta.duration,
        tokens: meta.tokens,
        stopped: stopped_strip(card),
        running,
        queued,
        stale: run_popover::stale(card, &setup.harnesses(), setup, stats),
        footer: footer(card, now_ms, setup),
        tries,
        this_version: card
            .head
            .as_ref()
            .map_or_else(
                || "This version".to_owned(),
                |(_, number)| format!("This version (v{number})"),
            )
            .into(),
        baseline: baseline_label(card).into(),
    }
}

pub(super) fn evals_page(
    overview: &EvalOverview,
    selected: Option<&ResourceId>,
    now_ms: i64,
    setup: &RunSetup,
    runs: &PageRuns<'_>,
) -> EvalsPage {
    let groups = row_groups(overview, runs, now_ms);
    let card = selected.and_then(|selected| {
        overview
            .skills
            .iter()
            .find(|card| &card.resource_id == selected)
    });
    // Only build the Add eval picker when on the overview (or empty picker page), not on
    // every skill detail selection.
    let picker = if card.is_some() {
        Picker::default()
    } else {
        picker_of(overview, setup)
    };

    EvalsPage {
        inspector: card.map(|card| inspector(card, now_ms, setup, &overview.trial_stats, runs)),
        groups,
        picker: picker.into(),
    }
}

#[cfg(test)]
#[path = "evals_presenters_tests.rs"]
pub(crate) mod tests;
