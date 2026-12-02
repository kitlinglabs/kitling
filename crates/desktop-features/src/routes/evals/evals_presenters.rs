//! Every word on the Evals page (docs/evals-plan.md, Desktop): pure functions of the overview,
//! so the copy is tested without a window.
//!
//! Two questions, one each: the list answers "Which skills need me?", the inspector "How is it
//! doing, and did my change make it worse?". Ranges, try counts and harness versions appear only
//! under How this was measured; color never carries a meaning alone.

use crate::features::relative_time::{AgoStyle, ago};
use desktop_app::eval_runs::{EvalRun, TrialProgress};
use desktop_app::library_session::LibraryMutationSubmissionError;
use domain::eval_result::{CaseCounts, TrialOutcome};
use domain::eval_run::{EvalRunStatus, TryStepKind};
use domain::eval_suite::{CaseId, TrialKind};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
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

use super::model_picker::{ModelCatalogs, with_effort};
use super::run_popover::{self, RunSetup, model_refused};
use super::run_strip::{self, RunningStrip};
use runtime::harness_catalog::display_name;
use runtime::outcomes::LibraryMutationError;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::Duration;

pub(super) const PAGE_TITLE: &str = "Evals";
pub(super) const EMPTY_TITLE: &str = "No skills have evals yet";
/// No skill at all to add an eval to.
pub(super) const EMPTY_DESCRIPTION: &str =
    "Add a skill to your Library, then Kitling drafts an eval for it here.";
pub(super) const SEARCH_SKILLS: &str = "Search skills";
/// The header picker's accessible name.
pub(super) const PICKER_LABEL: &str = "Skills without an eval";
/// The picker's group of up to [`MAX_SUGGESTED`] skills worth an eval first; its heading and
/// accessible name.
pub(super) const PICKER_SUGGESTED: &str = "Suggested";
/// The picker's group of every other skill, by name; its heading and accessible name.
pub(super) const PICKER_ALL: &str = "All skills";
pub(super) const NO_MATCHING_SKILL: &str = "No skill without an eval matches.";
/// Under the header picker: why a skill with an eval is missing from it.
pub(super) const PICKER_NOTE: &str =
    "Skills with cases aren't listed. Open one and choose Edit eval.";
pub(super) const ADD_EVAL: &str = "Add eval";
pub(super) const EDIT_EVAL: &str = "Edit eval";
pub(super) const LOADING: &str = "Reading eval results…";
pub(super) const RUN: &str = "Run eval";
pub(super) const STOP: &str = "Stop run";
pub(super) const OPEN_IN_LIBRARY: &str = "Open in Library";
pub(super) const TRANSCRIPTS_NOTE: &str = "Transcripts stay on this Mac.";
pub(super) const SEE_A_TRY: &str = "See a trial";
/// What failed's button on a result: opens the case's trials.
pub(super) const SEE_TRIALS: &str = "See trials";
/// The Quality row's button: opens the checks to fix.
pub(super) const SEE_CHECKS: &str = "See checks";
/// The heading over a result's failing cases.
pub(super) const WHAT_FAILED: &str = "What failed";
/// Each automatic run sits after [`RUN_AUTOMATICALLY`] in the Edit eval sheet, so it says when
/// it runs in a few words.
pub(super) const CHECK_ON_SAVE: &str = "After each save";
pub(super) const CHECK_BEFORE_UPDATE: &str = "Before updates apply";
/// The button in the popover switching an automatic run on asks with.
pub(super) const TURN_ON: &str = "Turn on";
pub(super) const USE_UPDATE_ANYWAY: &str = "Use the update anyway";
pub(super) const RUN_CHECK_AGAIN: &str = "Run check again";
/// Under "Update waits: 3 trials timed out." (E12, couldn't finish).
pub(super) const UNFINISHED_COUNTS_AS_FAILED: &str =
    "A trial that never finishes counts as failed, so the update doesn't apply on its own.";
pub(super) const PREVIOUS_TRY: &str = "Previous trial";
pub(super) const NEXT_TRY: &str = "Next trial";
pub(super) const CLOSE: &str = "Close";
pub(super) const PROMPT: &str = "The case asked";
pub(super) const NO_BASELINE_TRY: &str = "No trial this far.";
pub(super) const NO_STEPS: &str = "No steps were recorded for this trial.";
pub(super) const HOW_SCORE_WORKS_TITLE: &str = "How the score works";
/// The disclosure that holds an unreadable eval's raw error.
pub(super) const DETAILS: &str = "Details";
/// The list's accessible name.
pub(super) const LIST_LABEL: &str = "Skills with evals";
/// A row's status while its skill runs.
pub(super) const RUNNING: &str = "Running…";
/// The run strip before the first try starts, and after Stop.
pub(super) const STARTING: &str = "Starting…";
/// Stop run stops at once: the trials going are cancelled, the finished ones kept.
pub(super) const STOPPING: &str = "Stopping the run…";
pub(super) const BY_HARNESS: &str = "By harness";
/// Beside the earlier versions in the opened versions line.
pub(super) const COMPARE_WITH: &str = "Compare with";
/// Under clamped judge reasoning: show all of it, or two lines again.
pub(super) const MORE: &str = "More";
pub(super) const LESS: &str = "Less";
/// Failed, when no case failed.
pub(super) const NO_CASE_FAILED: &str = "Every case passed.";

/// The cases' segmented control: "Failed (4)".
pub(super) fn failed_tab(count: usize) -> String {
    format!("Failed ({count})")
}

/// The cases' segmented control: "All (13)".
pub(super) fn all_tab(count: usize) -> String {
    format!("All ({count})")
}
pub(super) const QUALITY_CHECKS_TO_FIX: &str = "Quality checks to fix";
pub(super) const QUALITY: &str = "Quality";
pub(super) const TRIGGERS: &str = "Triggers";
pub(super) const TASK: &str = "Task";
pub(super) const SECURITY: &str = "Security";
pub(super) const VERSIONS: &str = "Versions";
pub(super) const COMMITTED: &str = "Committed";
pub(super) const HARNESSES: &str = "Harnesses";
/// Said instead of the band, and as the status, when the skill makes results worse.
pub(super) const MAKES_RESULTS_WORSE: &str = "Makes results worse";

/// How the score works, in three short lines from the weights and bands the engine uses: the
/// score's popover beside its tile.
pub(super) fn how_score_works() -> [String; 3] {
    [
        format!(
            "Score = {TRIGGERS_WEIGHT}% Triggers + {TASK_WEIGHT}% Task. {} {SCORE_BAND_GREAT}+ · \
             {} {SCORE_BAND_GOOD}+ · {} {SCORE_BAND_NEEDS_WORK}+.",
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

/// The band's word, or that the skill makes results worse, which overrides it.
pub(super) const fn rating_word(rating: Rating) -> &'static str {
    match rating {
        Rating::MakesResultsWorse => MAKES_RESULTS_WORSE,
        Rating::Band(band) => band_word(band),
    }
}

/// Security in a word: "Low risk". Never "Safe".
pub(super) const fn security_word(level: SecurityLevel) -> &'static str {
    match level {
        SecurityLevel::None => "Clean",
        SecurityLevel::Low => "Low risk",
        SecurityLevel::Medium => "Medium risk",
        SecurityLevel::High => "High risk",
    }
}

/// What the skill changes against no skill, in plain words: "Same as without the skill",
/// "Passes 2.4× as often as without the skill", "Passes only with the skill" or "Makes results
/// worse".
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

/// A Quality check in plain words.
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

/// How to fix a failed Quality check.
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
        QualityCheck::HasExample => "Add a short example or code block.",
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

/// A failed Quality check as its problem and its fix: "No worked example. Add a short example
/// or code block."
pub(super) fn quality_fix(check: QualityCheck) -> String {
    format!("{}. {}", check_failure(check), check_fix_hint(check))
}

/// The summary's status beside the score, naming the baseline as `baseline` ("v5").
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

/// A 95% interval: "21–94%".
fn interval_words(interval: Interval) -> String {
    format!("{}–{}%", interval.low_pct(), interval.high_pct())
}

/// pass^k in words: "passed every time" or "failed 1 of 8".
fn pass_k_words(counts: CaseCounts) -> String {
    if counts.passed_every_time() {
        "passed every time".to_owned()
    } else {
        format!("failed {} of {}", counts.failures(), counts.tries())
    }
}

/// A test's name in words: `follows-conventional-commits` reads "follows conventional commits".
pub(super) fn case_name(case_id: &CaseId) -> String {
    case_id.as_str().replace('-', " ")
}

/// A case as the page names it: its prompt on one line, or its id in words when the suite's
/// prompts weren't read.
pub(super) fn case_prompt(card: &EvalSkillCard, case_id: &CaseId) -> String {
    card.prompts
        .iter()
        .find(|(id, _)| id == case_id)
        .map_or_else(
            || case_name(case_id),
            |(_, prompt)| prompt.split_whitespace().collect::<Vec<_>>().join(" "),
        )
}

/// A case's kind, when the suite was read.
fn case_kind(card: &EvalSkillCard, case_id: &CaseId) -> Option<TrialKind> {
    card.cases
        .iter()
        .find(|shape| &shape.id == case_id)
        .map(|shape| shape.kind)
}

/// The small tag beside a case: "Trigger" or "Task"; none when the suite wasn't read.
pub(super) const fn kind_tag(kind: Option<TrialKind>) -> &'static str {
    match kind {
        Some(TrialKind::Task) => TASK,
        Some(TrialKind::ShouldLoad | TrialKind::ShouldNotLoad) => "Trigger",
        None => "",
    }
}

/// The tag beside `case_id` of `card`.
pub(super) fn case_tag(card: &EvalSkillCard, case_id: &CaseId) -> &'static str {
    kind_tag(case_kind(card, case_id))
}

/// The list's groups, in order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum EvalGroup {
    /// A run of it goes or waits on a limit.
    Running,
    NeedsYou,
    QuickChecks,
    Tested,
    NotTested,
}

impl EvalGroup {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::NeedsYou => "Needs you",
            Self::QuickChecks => "Quick checks",
            Self::Tested => "Scored",
            Self::NotTested => "Not run yet",
        }
    }

    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::Running => "evals-group-running",
            Self::NeedsYou => "evals-group-needs-you",
            Self::QuickChecks => "evals-group-quick-checks",
            Self::Tested => "evals-group-tested",
            Self::NotTested => "evals-group-not-tested",
        }
    }
}

/// The group a skill's row sits in. A stopped run shows no score until it finishes, so it is
/// not listed under Scored.
pub(super) fn group_of(card: &EvalSkillCard) -> EvalGroup {
    if card.needs_you() {
        EvalGroup::NeedsYou
    } else if is_quick_check(card) {
        EvalGroup::QuickChecks
    } else if card.summary.scored.is_some() && stopped_run(card).is_none() {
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

/// The head's (passes, tries) by kind, triggers then task, each `None` without a graded trial.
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

/// A measure's (passes, tries): its own counts when the summary measured it, else the cases'.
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

/// The result in one short line: "68 Needs work · Triggers 14/20 · Task 4/6", or a quick
/// check's counts alone.
pub(super) fn result_in_short(card: &EvalSkillCard) -> String {
    let mut parts: Vec<String> = score_tile(card)
        .map(|(score, band)| format!("{score} {band}"))
        .into_iter()
        .collect();
    for measure in [Measure::Triggers, Measure::Task] {
        if let Some((passes, tries)) = measure_counts(card, measure) {
            parts.push(format!("{} {passes}/{tries}", measure_name(measure)));
        }
    }
    parts.join(" · ")
}

/// A quick check's counts by kind, joined by `separator`: "Triggers 9 of 10, task 2 of 3".
fn quick_check_counts(card: &EvalSkillCard, separator: &str) -> String {
    let [triggers, task] = kind_counts(card).map(Option::unwrap_or_default);
    let parts: Vec<String> = [("triggers", triggers), ("task", task)]
        .into_iter()
        .filter(|(_, (_, tries))| *tries > 0)
        .map(|(name, (passes, tries))| format!("{name} {passes} of {tries}"))
        .collect();
    let line = parts.join(separator);
    let mut chars = line.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// What a quick check's result shows over its headline, and its next step.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct QuickCheck {
    /// "Quick check": what ran is the result's metadata line.
    pub(super) label: SharedString,
    /// "One trial per case, so this can change."
    pub(super) note: SharedString,
    /// "Run standard · about 35 min", which opens the Run popover set to Standard.
    pub(super) run_standard: Option<SharedString>,
}

/// The note under a quick check's headline.
pub(super) const QUICK_CHECK_NOTE: &str = "One trial per case, so this can change.";

fn quick_check(card: &EvalSkillCard, setup: &RunSetup, stats: &TrialStats) -> Option<QuickCheck> {
    if !is_quick_check(card) {
        return None;
    }
    Some(QuickCheck {
        label: "Quick check".into(),
        note: QUICK_CHECK_NOTE.into(),
        run_standard: run_popover::run_standard(card, &setup.harnesses(), setup, stats),
    })
}

/// A skill whose cases never ran: the inspector's headline starts with it.
pub(super) const NOT_RUN_YET: &str = "Not run yet";

/// Whether `card` has cases and no result yet: no score, no run that couldn't finish, no
/// stopped run.
fn not_run(card: &EvalSkillCard) -> bool {
    card.suite_error.is_none()
        && card.summary.scored.is_none()
        && card.summary.infrastructure_failures == 0
        && !is_quick_check(card)
        && stopped_run(card).is_none()
}

/// The status of a skill from a source whose `evals/` folder Kitling can't read: the source's
/// own format, nothing for the person to fix.
pub(super) const NOT_A_KITLING_EVAL: &str = "Not a Kitling eval";

/// The one status line under a row's name, or beside the inspector's score.
pub(super) fn status(card: &EvalSkillCard) -> String {
    if card.suite_error.is_some() {
        return if card.from_source {
            NOT_A_KITLING_EVAL
        } else {
            "Eval can't be read"
        }
        .to_owned();
    }
    if let Some(run) = stopped_run(card) {
        return format!("Stopped at {} of {}", run.finished, run.planned);
    }
    if is_quick_check(card) {
        return quick_check_counts(card, " · ");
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
pub(super) fn row_status(card: &EvalSkillCard) -> String {
    // No band while a stopped run has no score yet.
    let rating = card
        .summary
        .rating()
        .filter(|_| stopped_run(card).is_none());
    match rating.map(rating_word) {
        Some(band) if card.suite_error.is_none() => format!("{band} · {}", status(card)),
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

/// The score tile: the number and its band word.
///
/// None while the head's newest run stopped short: there's no score until it finishes.
pub(super) fn score_tile(card: &EvalSkillCard) -> Option<(String, &'static str)> {
    if stopped_run(card).is_some() {
        return None;
    }
    Some((
        card.summary.score()?.to_string(),
        rating_word(card.summary.rating()?),
    ))
}

/// The headline of a skill whose newest run stopped short (E7).
pub(super) const NO_SCORE_UNTIL_FINISHED: &str = "No score until the run finishes.";

/// The head's newest run when it stopped (by the person, a quit or a crash) with trials Finish
/// run can still run.
fn stopped_run(card: &EvalSkillCard) -> Option<&LatestRunState> {
    finish_run(card)?;
    card.latest_run.as_ref()
}

/// The run strip of a stopped run: "Stopped at 7 of 13 trials.", its partial counts and
/// Finish run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct StoppedStrip {
    pub(super) line: SharedString,
    /// "Triggers 5 of 6 so far · Task 1 of 1 so far"; `None` before any trial graded.
    pub(super) counts: Option<SharedString>,
    /// "Finish run · 6 trials".
    pub(super) finish: SharedString,
}

/// The stopped state for `card`'s head, when its newest run stopped short.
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
        counts: (!counts.is_empty()).then(|| counts.join(" · ").into()),
        finish: format!(
            "Finish run · {missing} {}",
            if missing == 1 { "trial" } else { "trials" }
        )
        .into(),
    })
}

/// The band's tone, for the tile's tint; the word always shows beside it.
pub(super) fn band(card: &EvalSkillCard) -> Option<ScoreBand> {
    card.summary.band()
}

/// The inspector's one-sentence headline.
pub(super) fn headline(card: &EvalSkillCard) -> String {
    if card.suite_error.is_some() {
        if card.from_source {
            return "Its evals/ folder is its source's own format, so Kitling doesn't score it."
                .to_owned();
        }
        // What is wrong is said once, in the callout below.
        return "Kitling can't read this skill's eval.".to_owned();
    }
    if is_quick_check(card) {
        return format!("{}.", quick_check_counts(card, ", "));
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
        // Run eval in the toolbar is the next step; Quality sits in the stat bar below.
        return if card.cases.is_empty() {
            "Add an eval for a score.".to_owned()
        } else {
            format!("{NOT_RUN_YET} · {}", tests(card.cases.len()))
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

/// " Triggers 21 of 30, down from 28." for each measure that moved `which` way.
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

/// A measure's name on the page: "Triggers" or "Task".
const fn measure_name(measure: Measure) -> &'static str {
    match measure {
        Measure::Triggers => TRIGGERS,
        Measure::Task => TASK,
    }
}

/// Whether the headline says the result's verdict ("Same as v2."), so no status line repeats
/// it: a scored result compared with its baseline, with no update waiting and no "Makes results
/// worse" to say first.
fn verdict_in_headline(card: &EvalSkillCard) -> bool {
    card.suite_error.is_none()
        && card.summary.scored.is_some()
        && !is_quick_check(card)
        && stopped_run(card).is_none()
        && matches!(card.summary.comparison, Comparison::Compared(_))
        && card.update_waiting.is_none()
        && !card.summary.uplift.is_some_and(Uplift::makes_worse)
}

/// What a result ran, each model by its name in `catalogs`: "v3 · Claude Code (Haiku 5.5 ·
/// Medium)"; on another model than the baseline's, "On Opus 5.5 · v3 · not compared with Haiku
/// 5.5 runs". `None` for a stopped run, or no result.
pub(super) fn result_label(card: &EvalSkillCard, catalogs: &ModelCatalogs) -> Option<String> {
    if (card.summary.scored.is_none() && !is_quick_check(card)) || stopped_run(card).is_some() {
        return None;
    }
    let model = |ran: &engine::eval_overview::EvalRanOn| {
        with_effort(catalogs.name(ran.harness, &ran.model), ran.effort.as_ref())
    };
    let version = card.head.as_ref().map(|(_, number)| format!("v{number}"));
    if card.summary.comparison == Comparison::NotComparable(NotComparable::OtherModel)
        && let Some((ran, before)) = card.ran_on.iter().find_map(|ran| {
            card.previous_ran_on
                .iter()
                .find(|before| before.harness == ran.harness && before.model != ran.model)
                .map(|before| (ran, before))
        })
    {
        let mut label = format!("On {}", model(ran));
        if let Some(version) = &version {
            let _ = write!(label, " · {version}");
        }
        let _ = write!(
            label,
            " · not compared with {} runs",
            catalogs.name(before.harness, &before.model)
        );
        return Some(label);
    }
    let mut parts: Vec<String> = version.into_iter().collect();
    parts.extend(
        card.ran_on
            .iter()
            .map(|ran| format!("{} ({})", display_name(ran.harness), model(ran))),
    );
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// What a scored result is built from when it isn't both kinds: "Score from triggers only."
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

fn tests(count: usize) -> String {
    if count == 1 {
        "1 case".to_owned()
    } else {
        format!("{count} cases")
    }
}

/// The Quality row's value: checks passed, as advice beside the score.
pub(super) fn quality_value(card: &EvalSkillCard) -> String {
    // No facts (the files don't make a skill) is not all passing. Facts read from the skill's
    // files stay true while only its eval can't be read.
    if card.quality.is_empty() {
        return "Not measured".to_owned();
    }
    let passed = card.quality.iter().filter(|result| result.passed).count();
    format!("{passed}/{}", card.quality.len())
}

/// The Triggers stat: "27/30"; `None` without graded trigger trials.
pub(super) fn triggers_value(card: &EvalSkillCard) -> Option<String> {
    let (passes, tries) = measure_counts(card, Measure::Triggers)?;
    Some(format!("{passes}/{tries}"))
}

/// The Task stat: "8/9"; `None` without graded task trials.
pub(super) fn task_value(card: &EvalSkillCard) -> Option<String> {
    let (passes, tries) = measure_counts(card, Measure::Task)?;
    Some(format!("{passes}/{tries}"))
}

/// Under the Task stat: what the skill changes against no skill, in plain words. None for a
/// quick check, which runs no no-skill arm.
pub(super) fn task_note(card: &EvalSkillCard) -> Option<String> {
    card.summary
        .uplift
        .filter(|_| !is_quick_check(card))
        .map(uplift_words)
}

/// The Security row's value: a word, never "Safe".
pub(super) const fn security_value(card: &EvalSkillCard) -> &'static str {
    security_word(card.summary.security)
}

pub(super) const fn security_kind(level: SecurityLevel) -> StatusKind {
    match level {
        SecurityLevel::None | SecurityLevel::Low => StatusKind::Neutral,
        SecurityLevel::Medium => StatusKind::Problem,
        SecurityLevel::High => StatusKind::Worse,
    }
}

/// The versions line: each scored version, oldest first, and the verdict against the baseline
/// ("v5 97 → v6 86 · Worse").
pub(super) fn versions_value(card: &EvalSkillCard) -> Option<String> {
    // One version's score is the tile's; the row only adds a trend. Without a tile (a quick
    // check, a stopped run) there's no score to trend from, and a partial run's number would
    // show where the page says there's none.
    if card.history.len() < 2 || score_tile(card).is_none() {
        return None;
    }
    let mut line = card
        .history
        .iter()
        .map(|(version, score)| format!("v{version} {score}"))
        .collect::<Vec<_>>()
        .join(" → ");
    if let Some(verdict) = card.summary.comparison.verdict() {
        let _ = write!(line, " · {}", verdict_word(verdict));
    }
    Some(line)
}

/// A comparison's verdict in a word or two: "Same", "Worse", "Too close to call".
const fn verdict_word(verdict: ChangeVerdict) -> &'static str {
    match verdict {
        ChangeVerdict::Same => "Same",
        ChangeVerdict::Better => "Better",
        ChangeVerdict::Worse => "Worse",
        ChangeVerdict::TooClose => "Too close to call",
        ChangeVerdict::Tradeoff(_) => "Tradeoff",
    }
}

/// The versions line opened: each measure against the baseline ("Triggers 21 of 30, was 28 of
/// 30 on v2").
pub(super) fn version_lines(card: &EvalSkillCard) -> Vec<String> {
    let baseline = baseline_label(card);
    card.summary
        .measures
        .iter()
        .filter_map(|measure| {
            let before = measure.baseline?;
            Some(format!(
                "{} {} of {}, was {} of {} on {baseline}",
                measure_name(measure.measure),
                measure.head.passes(),
                measure.head.tries(),
                before.passes(),
                before.tries()
            ))
        })
        .collect()
}

/// The Quality checks that failed, with their fix.
pub(super) fn failed_checks(card: &EvalSkillCard) -> Vec<(QualityCheck, String, &'static str)> {
    card.quality
        .iter()
        .filter(|result| !result.passed)
        .map(|result| {
            (
                result.check,
                check_label(result.check),
                check_fix_hint(result.check),
            )
        })
        .collect()
}

/// One case's row under All.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TestRow {
    /// The case's prompt on one line.
    pub(super) name: String,
    /// "Trigger" or "Task".
    pub(super) tag: &'static str,
    pub(super) harness: HarnessId,
    /// The trials the row opens, when its case failed.
    pub(super) try_index: Option<usize>,
    /// "2 of 3".
    pub(super) result: String,
    pub(super) passed: bool,
    /// "was 3 of 3 · worse", when compared.
    pub(super) change: Option<String>,
    /// "21–94% · failed 1 of 3", for How this was measured.
    pub(super) detail: String,
    /// The row's right side: the result, and its change when compared.
    pub(super) summary: String,
    /// The row's accessible name: name, summary and detail.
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
                .map(|(before, word)| format!("was {} · {word}", result_words(before)));
            let interval = wilson(case.counts.passes(), case.counts.tries())
                .map_or_else(|| "no graded trials".to_owned(), interval_words);
            let mut detail = format!("{interval} · {}", pass_k_words(case.counts));
            if case.counts.infrastructure() > 0 {
                let _ = write!(
                    detail,
                    " · {} couldn't finish",
                    case.counts.infrastructure()
                );
            }
            let task = card
                .cases
                .iter()
                .any(|shape| shape.id == case.case_id && shape.kind == TrialKind::Task);
            if let Some(undecided) = judge_undecided(case.indicators.judge_undecided) {
                let _ = write!(detail, " · {undecided}");
            }
            let mut summary = change
                .as_ref()
                .map_or_else(|| result.clone(), |change| format!("{result} · {change}"));
            // Shown beside the task, never deciding it.
            if let Some(loaded) = task.then(|| loaded_in(case.indicators)).flatten() {
                let _ = write!(summary, " · {loaded}");
            }
            TestRow {
                label: format!("{name}, {summary}, {detail}"),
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
                summary,
            }
        })
        .collect()
}

fn result_words(counts: CaseCounts) -> String {
    if counts.tries() == 0 {
        "didn't finish".to_owned()
    } else {
        format!("{} of {}", counts.passes(), counts.tries())
    }
}

/// How a compared test changed; `None` when it wasn't compared.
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

/// Where and on what the latest run ran, with its age: "Ran on Claude Code 2.1.330 · Haiku 5.5
/// · High, 3 minutes ago.", each model named as `catalogs` name it. When the result's label
/// already names the harness and model, only the age: "Ran 3 minutes ago.".
pub(super) fn ran_on(
    card: &EvalSkillCard,
    now_ms: i64,
    catalogs: &ModelCatalogs,
) -> Option<String> {
    let ran_at = card.ran_at_ms?;
    let age = ago(ran_at, now_ms, AgoStyle::Words);
    if result_label(card, catalogs).is_some() {
        return Some(format!("Ran {age}."));
    }
    let harnesses = card
        .ran_on
        .iter()
        .map(|ran| {
            format!(
                "{} {} · {}",
                display_name(ran.harness),
                ran.version,
                with_effort(catalogs.name(ran.harness, &ran.model), ran.effort.as_ref())
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("Ran on {harnesses}, {age}."))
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
    /// A line that wraps anywhere.
    fn whole(text: impl Into<SharedString>) -> Self {
        let text = text.into();
        Self {
            parts: vec![text.clone()],
            text,
        }
    }
}

/// "1 trial", "13 trials".
pub(super) fn trials(count: u32) -> String {
    if count == 1 {
        "1 trial".to_owned()
    } else {
        format!("{count} trials")
    }
}

/// A time as an estimate says it: "under 1 min", "4 min", "25 min" (to 5 minutes from 10),
/// "1 h 15 min" (to 15 minutes from an hour).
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

/// "under 1 min", said bare: "about under 1 min" reads as a mistake.
const UNDER_A_MINUTE: &str = "under 1 min";

/// An estimated time as a phrase: "about 10–15 min", "about 10 min" when both ends round the
/// same, "under 1 min", or "up to 3 min" when only the low end is under a minute.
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

/// `count` to two significant figures, as an estimate says it: "470k", "1.2M", "18k".
const fn rounded_tokens(count: u64) -> u64 {
    let mut scale = 1;
    while count / scale >= 100 {
        scale *= 10;
    }
    (count + scale / 2) / scale * scale
}

/// "480k–680k", or one figure when both ends round the same.
pub(super) fn token_range(low: u64, high: u64) -> String {
    crate::routes::usage::usage_presenters::range_label(rounded_tokens(low), rounded_tokens(high))
}

/// What the latest run took: "Took 9 min · 130k tokens".
pub(super) fn took(took: RunTook) -> String {
    format!(
        "Took {} · {} tokens",
        took_time(took),
        crate::routes::usage::usage_presenters::short_count(took.tokens)
    )
}

/// How long a run took: "40 s", "9 min", "1 h 10 min".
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

/// The run strip's progress: "Trial 7 of 20 · Codex".
pub(super) fn progress(progress: &TrialProgress) -> String {
    format!(
        "Trial {} of {} · {} · {}",
        progress.number,
        progress.total,
        display_name(progress.harness),
        case_name(&progress.case_id)
    )
}

/// The run strip's line for a run in flight: stopping, its try, or starting.
pub(super) fn run_line(run: &EvalRun) -> String {
    if run.stopping {
        STOPPING.to_owned()
    } else {
        run.progress
            .as_ref()
            .map_or_else(|| STARTING.to_owned(), progress)
    }
}

/// Who started a run, from its `agent:<name>` actor: "Started by Claude".
pub(super) fn started_by(actor: &str) -> String {
    let agent = actor.strip_prefix("agent:").unwrap_or(actor);
    format!("Started by {}", domain::revision::agent_display_name(agent))
}

/// The footer's line for a head an agent's run tested: "Started by Claude · 412k tokens."
pub(super) fn started_by_line(actor: &str, tokens: u64) -> String {
    format!(
        "{} · {} tokens.",
        started_by(actor),
        crate::routes::usage::usage_presenters::short_count(tokens)
    )
}

/// A harness the run left out, and why.
pub(super) fn skipped(skipped: &SkippedHarness) -> String {
    format!(
        "Skipped {}: {}",
        display_name(skipped.harness),
        skipped.reason
    )
}

/// The row's accessible name: the name, score and status in one phrase.
pub(super) fn row_label(card: &EvalSkillCard) -> String {
    match score_tile(card) {
        Some((score, band)) => format!("{}, {score} {band}, {}", card.name, status(card)),
        None => format!("{}, {}", card.name, status(card)),
    }
}

/// One failing case under What failed, with what went wrong in each harness.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FailureGroup {
    pub(super) case_id: CaseId,
    /// The case's prompt on one line.
    pub(super) name: String,
    /// "Trigger" or "Task".
    pub(super) tag: &'static str,
    pub(super) reasons: Vec<String>,
    /// The tries See a try opens: the first failing harness's tries of this test.
    pub(super) try_index: Option<usize>,
}

impl FailureGroup {
    /// The group's accessible name: the case and every reason.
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

    /// Its button's accessible name for `word`: "See trials of follows conventional commits",
    /// or "See a trial of …" while a run goes.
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

/// Why a case failed, as What failed groups it.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum FailReason {
    DidntLoad,
    Loaded,
    TaskNotMet,
    TaskPartlyMet,
    CouldntFinish,
    /// Its kind isn't known: the suite wasn't read.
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

    /// Whether its rows show what each grader saw: a trigger's reason is its group's title.
    const fn shows_reasons(self) -> bool {
        !matches!(self, Self::DidntLoad | Self::Loaded)
    }
}

/// One reason's failing cases: "Didn't load when it should · 3 cases" over its rows.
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

/// The failing cases grouped by why they failed, in [`FailReason`] order; a trigger's rows
/// leave out its reason, which the group's title says.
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
            title: format!("{} · {}", reason.words(), tests(rows.len())).into(),
            rows,
        })
        .collect()
}

/// Why a test failed, in sentences: what each grader saw, or why the try couldn't finish.
pub(super) fn failure_reason(outcome: &domain::eval_result::TrialOutcome) -> String {
    use domain::eval_result::TrialOutcome;
    match outcome {
        TrialOutcome::Fail { failed } => failed
            .iter()
            .map(|failure| sentence(&failure.observed))
            .collect::<Vec<_>>()
            .join(" "),
        TrialOutcome::Infrastructure { reason } => format!("Couldn't finish: {reason}."),
        TrialOutcome::Pass => String::new(),
    }
}

/// `text` as a sentence: capitalised, ending in a full stop.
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

/// The baseline's label, "v5", or "the last version" before there is one.
pub(super) fn baseline_label(card: &EvalSkillCard) -> String {
    card.previous.as_ref().map_or_else(
        || "the last version".to_owned(),
        |(_, number)| format!("v{number}"),
    )
}

/// The trial sheet's title: "Trials in Codex". The case's prompt shows in full under it.
pub(super) fn try_title(harness: HarnessId) -> String {
    format!("Trials in {}", display_name(harness))
}

/// A try's outcome in words.
pub(super) fn try_outcome(outcome: &domain::eval_result::TrialOutcome) -> String {
    use domain::eval_result::TrialOutcome;
    match outcome {
        TrialOutcome::Pass => "Passed".to_owned(),
        TrialOutcome::Fail { failed } => format!(
            "Failed: {}",
            failed
                .iter()
                .map(|failure| failure.observed.clone())
                .collect::<Vec<_>>()
                .join("; ")
        ),
        TrialOutcome::Infrastructure { reason } => format!("Couldn't finish: {reason}"),
    }
}

/// How a trial step is drawn: a line, what the harness said, or a command it ran.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StepStyle {
    Line,
    Said,
    Ran,
}

/// One step of a trial: its muted label ("Said", "Ran") and its text, the trial's temporary
/// workspace named as such.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct StepLine {
    pub(super) style: StepStyle,
    pub(super) label: &'static str,
    pub(super) text: SharedString,
}

/// What a trial's temporary workspace is called in its steps.
pub(super) const WORKSPACE: &str = "<workspace>";

/// `text` with each path into a trial's temporary workspace
/// (`/private/var/folders/…/trial-a52o3j/workspace`) shortened to [`WORKSPACE`].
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

/// One step of a trial: what kind, then what.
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

/// "Trial 2 of 3".
pub(super) fn try_position(index: usize, total: usize) -> String {
    format!("Trial {} of {total}", index + 1)
}

/// The callout's actions after a check found the head worse: "Go back to v5" and "Keep v6".
pub(super) fn go_back_and_keep(card: &EvalSkillCard) -> Option<(String, String)> {
    let ((_, head), (_, previous)) = (card.head.as_ref()?, card.previous.as_ref()?);
    card.awaiting_decision()
        .then(|| (format!("Go back to v{previous}"), format!("Keep v{head}")))
}

/// The versions line before there is a trend: the baseline the inspector compares with.
pub(super) fn compare_label(card: &EvalSkillCard) -> Option<String> {
    let (_, number) = card.previous.as_ref()?;
    Some(format!("Compared with v{number}"))
}

/// The Compare with menu's choices: every earlier version, with its score when it has one.
pub(super) fn compare_options(
    card: &EvalSkillCard,
) -> Vec<(domain::identifiers::RevisionId, String)> {
    card.versions
        .iter()
        .skip(1)
        .map(|(revision_id, number)| {
            let score = card
                .history
                .iter()
                .find(|(version, _)| version == number)
                .map_or_default(|(_, score)| format!(" · {score}"));
            (revision_id.clone(), format!("v{number}{score}"))
        })
        .collect()
}

/// Results committed to the skill's repository, each on its own line, never blended in.
pub(super) fn repository_lines(card: &EvalSkillCard) -> Vec<String> {
    card.repository
        .iter()
        .map(|result| {
            let score = result.score.map_or_default(|score| format!(": {score}"));
            format!(
                "v{} ran in the repository on {} {} · {}{score} ({})",
                result.version,
                display_name(result.harness),
                result.harness_version,
                result.model,
                result.path
            )
        })
        .collect()
}

/// The tests × harness grid: one column per harness that ran, one row per test.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HarnessGrid {
    pub(super) harnesses: Vec<HarnessId>,
    pub(super) rows: Vec<GridRow>,
    /// Whether two harnesses' results differ on some test, so the grid says something.
    pub(super) disagree: bool,
}

/// One test of the grid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct GridRow {
    pub(super) name: String,
    /// One per harness, in the grid's order: "1 of 3", or empty when it didn't run the test.
    pub(super) cells: Vec<String>,
    /// "asks: Claude Code 0 of 3, Codex not run".
    pub(super) label: String,
}

/// The tests × harness grid when more than one harness ran. Harnesses disagree on a test when
/// their pass and try counts differ.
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

/// The one notification a run that ends in the background posts (docs/evals-plan.md, E8),
/// leading with the result, never "Run finished": "commit-message: triggers 9 of 10, task 2 of
/// 3" over "Quick check on v3. Took 9 min.", or "frontend-design: 86, Good. Down 11 from v5."
/// over "Standard on v6. Took 9 min.". A before-update check that held its update says why
/// (E12): "release-notes: the update didn't apply" over "v6 fails 2 cases v5 passed.".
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
        let counts = quick_check_counts(card, ", ");
        let mut chars = counts.chars();
        let counts: String = chars.next().map_or_else(String::new, |first| {
            first.to_lowercase().chain(chars).collect()
        });
        return (
            format!("{}: {counts}", card.name),
            format!("Quick check{on}.{took}"),
        );
    }
    let title = match score_tile(card) {
        Some((score, band)) => format!("{}: {score}, {band}. {}.", card.name, status(card)),
        None => format!("{}: no score. {}.", card.name, status(card)),
    };
    (title, format!("Standard{on}.{took}"))
}

/// A line under the inspector's result about the last run or change, with the raw error kept
/// for its Details disclosure when there is one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunNotice {
    pub(super) message: SharedString,
    /// The error as Kitling got it, under Details.
    pub(super) detail: Option<SharedString>,
    /// Whether it only says what a finished run took, which the result's metadata says once
    /// the stored run is read.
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

/// "No AI harness can run this eval: Codex isn't installed." from each harness's reason.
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

/// A finished run's notice, until the next run starts: what a finished run took ("Took 9 min ·
/// 130k tokens") or, in words, why it couldn't run or stopped, with the raw error under
/// Details. A stopped run has none: its card's stopped state says how far it got.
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

/// The overview couldn't be read.
pub(super) fn read_failed(error: &str) -> String {
    format!("Kitling couldn't read eval results: {error}")
}

/// A check's follow-up (using or holding back the waiting update) failed in the Library.
pub(super) fn follow_up_failed(error: &LibraryMutationError) -> String {
    format!("Kitling couldn't act on the check's result: {error}")
}

/// A change (Go back, Use the update anyway) couldn't be submitted.
pub(super) fn change_failed(error: LibraryMutationSubmissionError) -> String {
    format!(
        "Kitling couldn't make that change. {}",
        crate::presenters::submission_error_message(error)
    )
}

/// The run strip's line after Save made a version: "Saved v3 with 13 cases. Run the eval for a
/// score."
pub(super) fn saved_notice(version: u32, cases: usize) -> String {
    format!(
        "Saved v{version} with {}. Run the eval for a score.",
        tests(cases)
    )
}

/// A check couldn't be saved.
pub(super) fn check_failed(error: &str) -> String {
    format!("Kitling couldn't save that: {error}")
}

/// The callout over the breakdown when the skill needs the person: what happened, what to do,
/// and the buttons that do it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Callout {
    /// The warning box; none when the headline already says what happened (E10, a worse
    /// version shows only its two buttons).
    pub(super) alert: Option<CalloutAlert>,
    pub(super) actions: Vec<CalloutAction>,
    /// The reader's raw text, behind a Details disclosure.
    pub(super) details: Option<String>,
}

/// A callout's warning box: its title and message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CalloutAlert {
    pub(super) title: String,
    pub(super) message: String,
}

/// A callout's button.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum CalloutAction {
    UseUpdateAnyway,
    /// Holds the waiting update for its check again, which runs it again.
    RunCheckAgain,
    /// Opens All cases, where the cases that now fail are marked.
    SeeCases,
    /// "Go back to v5".
    GoBack(String),
    /// "Keep v6".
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
/// The callout's button that opens the cases.
pub(super) const SEE_CASES: &str = "See cases";

/// Why a too-close update waits: "1 case v5 passed every time now fails." Without the count
/// (the check is no longer the skill's newest run), it says the update scored lower.
pub(super) fn too_close_cases(card: &EvalSkillCard) -> String {
    too_close_line(&card_version(card), card.update_check_failing)
}

/// "v5", or "this version" for a card with no head.
fn card_version(card: &EvalSkillCard) -> String {
    card.head.as_ref().map_or_else(
        || "this version".to_owned(),
        |(_, number)| format!("v{number}"),
    )
}

/// [`too_close_cases`] for `failing` of the cases `version` passed every time.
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

/// Why an update its check found worse waits (E12): "v6 fails 2 cases v5 passed.", from the
/// `failing` of the cases `head` (the version in use) passed every time; without a count, that
/// it did worse.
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

/// Why a waiting update's check couldn't finish (E12): "Update waits: 3 trials timed out", the
/// row's status and the callout's title (the callout reads it as a sentence before
/// [`UNFINISHED_COUNTS_AS_FAILED`]). Without the count (the check is no longer the skill's
/// newest run), it says the check couldn't finish.
pub(super) fn update_waits_unfinished(trials: Option<UnfinishedTrials>) -> String {
    let Some(UnfinishedTrials { count, how }) = trials else {
        return "Update waits: its check couldn't finish".to_owned();
    };
    let trials = if count == 1 { "trial" } else { "trials" };
    match how {
        HowUnfinished::TimedOut => format!("Update waits: {count} {trials} timed out"),
        HowUnfinished::Stopped => format!("Update waits: {count} {trials} didn't finish"),
    }
}

/// Said of an update whose check was stopped, or couldn't start, and isn't running.
pub(super) const CHECK_STOPPED: &str = "Check stopped";

/// "The update to v6 waits. Its check stopped before it finished.": why a stopped check's
/// update hasn't applied, under [`CHECK_STOPPED`].
pub(super) fn check_stopped_line(head: u32) -> String {
    format!(
        "The update to v{} waits. Its check stopped before it finished.",
        head + 1
    )
}

/// The callout for an update whose check was stopped: run it again, or take the update.
fn check_stopped_callout(card: &EvalSkillCard) -> Callout {
    Callout {
        alert: Some(CalloutAlert {
            title: CHECK_STOPPED.to_owned(),
            message: check_stopped_line(card.head.as_ref().map_or(0, |(_, number)| *number)),
        }),
        actions: vec![CalloutAction::RunCheckAgain, CalloutAction::UseUpdateAnyway],
        details: None,
    }
}

/// The callout for a skill that needs the person, in the order [`EvalSkillCard::needs_you`]
/// weighs it: tests that can't be read, an update held as worse or whose check couldn't
/// finish, then a version found worse. A run that couldn't finish has none: the headline says
/// so and the reasons follow.
pub(super) fn callout(card: &EvalSkillCard) -> Option<Callout> {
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
    if card.update_waiting == Some(engine::upstream::PauseReason::Regressed) {
        return Some(Callout {
            alert: Some(CalloutAlert {
                title: update_regressed(
                    card.head.as_ref().map_or(0, |(_, number)| *number),
                    card.update_check_failing,
                ),
                message: UPDATE_DIDNT_APPLY.to_owned(),
            }),
            actions: vec![CalloutAction::SeeCases, CalloutAction::UseUpdateAnyway],
            details: None,
        });
    }
    if card.update_waiting == Some(engine::upstream::PauseReason::Unfinished) {
        return Some(Callout {
            alert: Some(CalloutAlert {
                title: update_waits_unfinished(card.update_check_unfinished),
                message: UNFINISHED_COUNTS_AS_FAILED.to_owned(),
            }),
            actions: vec![CalloutAction::RunCheckAgain, CalloutAction::UseUpdateAnyway],
            details: None,
        });
    }
    if card.update_waiting == Some(engine::upstream::PauseReason::TooClose) {
        return Some(Callout {
            alert: Some(CalloutAlert {
                title: UPDATE_WAITS_TOO_CLOSE.to_owned(),
                message: too_close_cases(card),
            }),
            actions: vec![CalloutAction::SeeCases, CalloutAction::UseUpdateAnyway],
            details: None,
        });
    }
    card.summary.scored?;
    // A version found worse, or one that moved down too close to call: the person decides. The
    // headline already says the verdict, so only the two buttons show (E10).
    Some(Callout {
        alert: None,
        actions: go_back_and_keep(card).map_or_default(|(back, keep)| {
            vec![CalloutAction::GoBack(back), CalloutAction::Keep(keep)]
        }),
        details: None,
    })
}

/// A score tile: the number, its band's word and tint, and its accessible name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ScoreTile {
    pub(super) score: SharedString,
    pub(super) word: &'static str,
    pub(super) band: Option<ScoreBand>,
    /// "Score 86 out of 100, Good".
    pub(super) label: SharedString,
}

fn score_tile_model(card: &EvalSkillCard) -> Option<ScoreTile> {
    let (score, word) = score_tile(card)?;
    Some(ScoreTile {
        label: format!("Score {score} out of 100, {word}").into(),
        score: score.into(),
        word,
        band: band(card),
    })
}

/// One skill's row in the list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct EvalRow {
    pub(super) resource_id: ResourceId,
    pub(super) name: SharedString,
    pub(super) status: SharedString,
    pub(super) kind: StatusKind,
    pub(super) label: SharedString,
    pub(super) tile: Option<ScoreTile>,
    /// Its status while a run of it goes, waits, or is queued ("Running · 4 min left"), with
    /// the mark it's drawn with.
    pub(super) running: Option<(RowRunMark, SharedString)>,
}

/// The mark beside a row's run status, so going, paused and queued never look alike.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RowRunMark {
    /// A spinner: trials are running.
    Going,
    /// A pause glyph: the run waits on a limit, a sign-in or its budget.
    Paused,
    /// A clock: the run waits behind another.
    Queued,
}

/// One group of the list, with its heading ("Needs you · 2").
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RowGroup {
    pub(super) group: EvalGroup,
    pub(super) title: SharedString,
    pub(super) rows: Vec<EvalRow>,
}

/// One item of the stat bar: "Triggers" over "14/20".
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Stat {
    pub(super) id: &'static str,
    pub(super) label: &'static str,
    pub(super) value: SharedString,
    /// Its accessible name: "Triggers 14 of 20".
    pub(super) spoken: SharedString,
    /// Under the value: "Same as without the skill".
    pub(super) note: Option<SharedString>,
    pub(super) kind: StatusKind,
}

/// The stat bar under the headline, and what sits under it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Breakdown {
    /// Triggers, Task, Quality and Security, those the result has.
    pub(super) stats: Vec<Stat>,
    /// Whether Quality opens its checks to fix: some check failed.
    pub(super) see_checks: bool,
    pub(super) versions: Option<Versions>,
    pub(super) committed: Vec<String>,
    /// The harnesses that ran, only when two or more did.
    pub(super) harnesses: Vec<HarnessId>,
}

/// The versions line ("v1 68 → v2 68 · Same") and what it opens: each measure against the
/// baseline, and the earlier versions to compare with when there is more than one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Versions {
    pub(super) label: SharedString,
    pub(super) lines: Vec<SharedString>,
    /// Each earlier version with its score, and whether it is the baseline.
    pub(super) options: Rc<[(RevisionId, SharedString, bool)]>,
}

impl Versions {
    /// Whether the line opens: it has a comparison or a choice of baseline to show.
    pub(super) fn opens(&self) -> bool {
        !self.lines.is_empty() || self.options.len() > 1
    }
}

/// Every case, under All beside Failed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Tests {
    pub(super) rows: Vec<TestRow>,
    /// A harness mark says something only when more than one harness ran.
    pub(super) marks: bool,
    /// "2 trials the judge couldn't decide", counted as not passed.
    pub(super) undecided: Option<SharedString>,
}

/// Whether the skill loaded in a task's trials, beside it and never deciding it: "loaded in 2
/// of 3"; `None` before a graded trial.
pub(super) fn loaded_in(indicators: engine::eval_summary::CaseIndicators) -> Option<String> {
    (indicators.graded > 0)
        .then(|| format!("loaded in {} of {}", indicators.loaded, indicators.graded))
}

/// The trials a model judge couldn't decide, counted as not passed: "2 trials the judge
/// couldn't decide"; `None` when there were none.
pub(super) fn judge_undecided(count: u32) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 trial the judge couldn't decide".to_owned()),
        count => Some(format!("{count} trials the judge couldn't decide")),
    }
}

/// One column of the try viewer: a version's try.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TryColumn {
    pub(super) passed: bool,
    pub(super) outcome: String,
    pub(super) steps: Vec<StepLine>,
}

/// A failing test's tries, as the try viewer shows them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TryModel {
    pub(super) title: SharedString,
    pub(super) prompt: Option<SharedString>,
    /// "Passes when the skill loads.", under the prompt.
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

/// Which of the skill's checks are on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Checks {
    pub(super) on_save: bool,
    pub(super) before_update: bool,
    /// Why they can't be changed, shown under them: while the eval they run can't be read.
    pub(super) blocked: Option<&'static str>,
}

/// The pill beside a result's metadata while an automatic run is on.
pub(super) const fn auto_pill(checks: Checks) -> Option<&'static str> {
    match (checks.on_save, checks.before_update) {
        (true, true) => Some("Auto: after save, before updates"),
        (true, false) => Some("Auto: after save"),
        (false, true) => Some("Auto: before updates"),
        (false, false) => None,
    }
}

/// The Edit eval sheet's group of automatic runs.
pub(super) const RUN_AUTOMATICALLY: &str = "Run automatically";

/// Why a skill's automatic runs can't be turned on or off.
pub(super) const CHECKS_BLOCKED: &str = "Can't run until Kitling can read this eval.";

/// One of a skill's automatic runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CheckKind {
    /// After each save of the skill.
    OnSave,
    /// Before an update from its source applies.
    BeforeUpdate,
}

/// What switching an automatic run on asks, once (E11): what each run does and costs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct AutomaticRunAsk {
    pub(super) check: CheckKind,
    /// "Run after each save": the popover's title and accessible name.
    pub(super) title: &'static str,
    /// "Runs the cases v3 passed every time, as a quick check in Claude Code, sonnet."
    pub(super) does: String,
    /// "About 3 min and 40k tokens each time"; `None` when the eval has no case to run.
    pub(super) costs: Option<String>,
}

/// What switching `check` on for `card` asks: an automatic run is a quick check of the cases
/// the version in use passed every time (every case when none did), on the eval's models else
/// `setup`'s, its baseline's trials reused, estimated from `stats`.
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
        .map(|(harness, model)| format!("{}, {model}", display_name(*harness)))
        .collect::<Vec<_>>()
        .join(" and ");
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

/// The selected skill's inspector, every line already in words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Inspector {
    pub(super) resource_id: ResourceId,
    pub(super) name: SharedString,
    /// The region's accessible name, "frontend-design evals".
    pub(super) region_label: SharedString,
    /// Whether it has tests to run; without, the toolbar offers no Run.
    pub(super) has_tests: bool,
    /// Whether Run can start it: it has tests and a version to test.
    pub(super) runnable: bool,
    /// Add eval or Edit eval in the toolbar; `None` while its eval can't be read.
    pub(super) sheet_action: Option<SheetAction>,
    pub(super) tile: Option<ScoreTile>,
    /// The status beside the score; `None` while stopped (the run strip says how far it got).
    pub(super) status: Option<SharedString>,
    pub(super) kind: StatusKind,
    pub(super) headline: SharedString,
    /// The mark beside the headline when it carries the verdict ("Worse than v2. …") in the
    /// status's place, so the change never rests on color alone.
    pub(super) headline_mark: Option<StatusKind>,
    pub(super) callout: Option<Callout>,
    pub(super) breakdown: Breakdown,
    /// "What failed" or "Why it couldn't finish", and the failing cases by reason.
    pub(super) failures: Option<(&'static str, Vec<ReasonGroup>)>,
    /// Offered only when the harnesses disagree on a test.
    pub(super) grid: Option<HarnessGrid>,
    pub(super) tests: Option<Tests>,
    /// Each failed Quality check as its problem and its fix.
    pub(super) quality_fixes: Vec<String>,
    pub(super) checks: Checks,
    /// "Auto: after save" beside the result's metadata while an automatic run is on.
    pub(super) auto: Option<&'static str>,
    /// What the latest run of this version took: "Took 9 min · 130k tokens", in the metadata.
    pub(super) took: Option<SharedString>,
    /// The result ran on another harness version or model than a run would now: the line and
    /// its Run again button ("Run again · about 10 min", which opens the Run popover).
    pub(super) stale: Option<(SharedString, SharedString)>,
    /// The run strip while its newest run stopped short.
    pub(super) stopped: Option<StoppedStrip>,
    /// The run strip while the person's run of it goes; `None` otherwise (an agent's run shows
    /// its progress line).
    pub(super) running: Option<RunningStrip>,
    /// "Last result 3 days ago: Triggers 7/10 · Task 2/3" under the run going.
    pub(super) last_result: Option<SharedString>,
    /// While a run of it waits behind another: "Queued · starts in about 6 min" and Cancel.
    pub(super) queued: Option<QueuedLine>,
    /// A quick check's label, note and Run standard; `None` for any other result.
    pub(super) quick: Option<QuickCheck>,
    /// What a result ran and took: "v3 · Claude Code (Haiku 5.5 · Medium) · Took 9 min · 130k
    /// tokens", or on another model "On Opus 5.5 · v3 · not compared with Haiku 5.5 runs".
    pub(super) result_label: Option<SharedString>,
    /// "Score from triggers only." when the eval has one kind of case.
    pub(super) score_from: Option<SharedString>,
    /// "2 trials timed out and count as failed."
    pub(super) unfinished: Option<SharedString>,
    pub(super) footer: Vec<FooterLine>,
    /// The failing tests' tries, then those of the run going (See a trial in its strip).
    pub(super) tries: Vec<TryModel>,
    /// "This version (v6)" over the try viewer's own column; the baseline's is its label.
    pub(super) this_version: SharedString,
    pub(super) baseline: SharedString,
}

/// What the toolbar's sheet button does for the selected skill.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SheetAction {
    /// No cases: Add eval drafts them, and takes Run eval's place.
    Add,
    /// Edit eval opens its cases.
    Edit,
}

impl SheetAction {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Add => ADD_EVAL,
            Self::Edit => EDIT_EVAL,
        }
    }

    /// The button's accessible name, which names the skill: the header's Add eval offers every
    /// skill without one.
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

/// A skill the picker offers an eval for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PickerRow {
    pub(super) resource_id: ResourceId,
    pub(super) name: SharedString,
    /// Under the name: "Used 41 times this week", and on a suggested row why it is suggested:
    /// "Used 41 times this week · Doesn't say when to use it".
    pub(super) line: SharedString,
    /// Its accessible name: "commit-message, Used 41 times this week, Doesn't say when to use
    /// it".
    pub(super) label: SharedString,
}

/// The picker: a line over it, then the skills an eval can be added to in two groups,
/// Suggested and All skills ([`picker_of`]). Shared, so the header's popover takes it uncopied.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Picker {
    /// "Pick a skill. Kitling drafts its cases, … in about 10 minutes."
    pub(super) lead: SharedString,
    /// Up to [`MAX_SUGGESTED`] skills, most used first.
    pub(super) suggested: Vec<PickerRow>,
    /// Every other skill, by name.
    pub(super) all: Vec<PickerRow>,
}

impl Picker {
    /// No skill to add an eval to.
    pub(super) const fn is_empty(&self) -> bool {
        self.suggested.is_empty() && self.all.is_empty()
    }
}

/// The picker's rows whose name holds `query`, ignoring case; every row for a blank query.
pub(super) fn matching_rows<'a>(rows: &'a [PickerRow], query: &str) -> Vec<&'a PickerRow> {
    let query = query.trim().to_lowercase();
    rows.iter()
        .filter(|row| query.is_empty() || row.name.to_lowercase().contains(&query))
        .collect()
}

/// Most skills the picker suggests.
pub(super) const MAX_SUGGESTED: usize = 3;

/// The eval drafting writes (eval-runner `draft`), as the picker's lead line times it: 5
/// prompts that should load the skill, 5 near misses, and 3 tasks judged once each.
const DRAFTED_CASES: [(TrialKind, usize, u32); 3] = [
    (TrialKind::ShouldLoad, 5, 0),
    (TrialKind::ShouldNotLoad, 5, 0),
    (TrialKind::Task, 3, 1),
];

/// The picker's lead line: what happens, and how long a quick check of a drafted eval takes
/// on `setup`'s harnesses and models, estimated from `stats` as a run of `resource_id` (a
/// skill without an eval, so in practice from the Library's trials or the defaults). The time
/// is the middle of the estimate's range in whole minutes, from 10 minutes to the nearest 5 as
/// every estimate rounds: "in about 10 minutes". Before evals are set up, nothing says what a
/// run takes, so the line names no time.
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

/// How often a skill was loaded lately: "Used 41 times this week", "Used once this week",
/// "Used 3 times this month" (only before this week), or "Not used this month".
pub(super) fn usage_line(loads: RecentLoads) -> String {
    match loads {
        RecentLoads { week: 1, .. } => "Used once this week".to_owned(),
        RecentLoads { week: 2.., .. } => format!("Used {} times this week", loads.week),
        RecentLoads { month: 0, .. } => "Not used this month".to_owned(),
        RecentLoads { month: 1, .. } => "Used once this month".to_owned(),
        RecentLoads { month, .. } => format!("Used {month} times this month"),
    }
}

/// A skill an eval can be added to, before it is placed in a group.
struct PickerSkill<'a> {
    resource_id: &'a ResourceId,
    name: &'a str,
    loads: RecentLoads,
    /// The first Quality check its head fails, in [`QualityCheck::ALL`] order.
    failing: Option<QualityCheck>,
}

impl PickerSkill<'_> {
    /// Its row, giving `failing` as the reason when there is one.
    fn row(&self, reason: Option<QualityCheck>) -> PickerRow {
        let usage = usage_line(self.loads);
        let (line, label) = reason.map_or_else(
            || (usage.clone(), format!("{}, {usage}", self.name)),
            |check| {
                let reason = check_failure(check);
                (
                    format!("{usage} · {reason}"),
                    format!("{}, {usage}, {reason}", self.name),
                )
            },
        );
        PickerRow {
            resource_id: self.resource_id.clone(),
            name: self.name.to_owned().into(),
            line: line.into(),
            label: label.into(),
        }
    }
}

/// The first of `quality` that failed, in [`QualityCheck::ALL`] order.
fn first_failed(quality: &[QualityResult]) -> Option<QualityCheck> {
    QualityCheck::ALL.into_iter().find(|check| {
        quality
            .iter()
            .any(|result| result.check == *check && !result.passed)
    })
}

/// The picker for `overview`, timed on `setup`: every skill without an eval that has a version
/// to build on (and every listed skill whose version has no cases, as its page offers Add
/// eval). Suggested holds up to [`MAX_SUGGESTED`] skills used this month: the most used (this
/// week, then this month) that fail a Quality check, filled with the most used others when
/// fewer do, shown most used first, each failing one with its first failed check as the
/// reason. All skills holds the rest, by name, ignoring case.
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
    let (suggested, mut rest): (Vec<&PickerSkill<'_>>, Vec<&PickerSkill<'_>>) = skills
        .iter()
        .partition(|skill| chosen.contains(&skill.resource_id));
    rest.sort_by_cached_key(|skill| skill.name.to_lowercase());
    Picker {
        lead,
        suggested: suggested
            .into_iter()
            .map(|skill| skill.row(skill.failing))
            .collect(),
        all: rest.into_iter().map(|skill| skill.row(None)).collect(),
    }
}

/// A queued run in the inspector: its line, and the button that takes it out of the queue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct QueuedLine {
    /// "Queued · starts in about 6 min".
    pub(super) line: SharedString,
    /// "Cancel".
    pub(super) cancel: SharedString,
    /// "Cancel the queued run of commit-message".
    pub(super) cancel_label: SharedString,
}

/// The Library's runs as the page reads them: the run in flight, the runs queued behind it
/// (each with about how long until it starts), and the zone a resume time is read in.
#[derive(Clone, Copy)]
pub(super) struct PageRuns<'a> {
    pub(super) current: Option<&'a EvalRun>,
    pub(super) queued: &'a [(ResourceId, Option<Duration>)],
    /// Skills whose before-update check was stopped, or couldn't start, while their update
    /// waits on it.
    pub(super) checks_stopped: &'a BTreeSet<ResourceId>,
    pub(super) zone: chrono::FixedOffset,
}

/// No check stopped.
pub(super) static NO_CHECK_STOPPED: BTreeSet<ResourceId> = BTreeSet::new();

impl PageRuns<'_> {
    /// No run in flight or queued.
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

    /// Whether `card`'s update waits on a check that was stopped and isn't running or queued.
    fn check_stopped(&self, card: &EvalSkillCard) -> bool {
        card.update_waiting == Some(engine::upstream::PauseReason::Checking)
            && self.checks_stopped.contains(&card.resource_id)
            && self
                .current
                .is_none_or(|run| run.resource_id != card.resource_id)
            && self.starts_in(&card.resource_id).is_none()
    }

    /// How long until the queued run of `resource_id` starts; the outer `None` when none waits.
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

/// The Evals page as words: the list's groups, the selected skill's inspector, and the skills
/// an eval can be added to. Built once per overview read or selection, so drawing a frame
/// formats nothing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct EvalsPage {
    pub(super) groups: Vec<RowGroup>,
    pub(super) inspector: Option<Inspector>,
    /// The skills an eval can be added to; shared, so the header's popover takes them uncopied.
    pub(super) picker: Rc<Picker>,
}

impl EvalsPage {
    /// The rows in the page's order: by group, then by name.
    pub(super) fn rows(&self) -> impl Iterator<Item = &EvalRow> {
        self.groups.iter().flat_map(|group| &group.rows)
    }

    /// The skill the inspector shows.
    pub(super) fn selected(&self) -> Option<&ResourceId> {
        self.inspector
            .as_ref()
            .map(|inspector| &inspector.resource_id)
    }
}

/// `card`'s row; `running` is its status while a run of it goes or waits ("Running · 4 min
/// left", "Queued · starts in about 6 min"), with its mark.
fn row(card: &EvalSkillCard, running: Option<(RowRunMark, String)>) -> EvalRow {
    EvalRow {
        resource_id: card.resource_id.clone(),
        name: card.name.clone().into(),
        status: row_status(card).into(),
        kind: status_kind(card),
        label: running.as_ref().map_or_else(
            || row_label(card).into(),
            |(_, running)| format!("{}, {running}", card.name).into(),
        ),
        tile: score_tile_model(card),
        running: running.map(|(mark, running)| (mark, running.into())),
    }
}

/// The version an automatic `run` of `card` checks: the version a save made (the head), or the
/// update waiting to become the next one; `None` for the person's or an agent's run.
fn checked_version(card: &EvalSkillCard, run: &EvalRun) -> Option<u32> {
    let (_, head) = card.head.as_ref()?;
    match run.trigger {
        domain::eval_run::EvalTrigger::OnSave => Some(*head),
        domain::eval_run::EvalTrigger::BeforeUpdate => Some(head + 1),
        domain::eval_run::EvalTrigger::Manual | domain::eval_run::EvalTrigger::Agent => None,
    }
}

/// The list's groups in order, each sorted by name, empty groups left out; the skill `runs`
/// has in flight or queued says so as of `now_ms`, an automatic run as the version it checks.
fn row_groups(overview: &EvalOverview, runs: &PageRuns<'_>, now_ms: i64) -> Vec<RowGroup> {
    let row_of = |card: &EvalSkillCard| {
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
        let mut row = row(card, status);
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
            let group = if running(card) {
                EvalGroup::Running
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
            Some(last) if last.group == group => last.rows.push(row_of(card)),
            _ => groups.push(RowGroup {
                group,
                title: SharedString::default(),
                rows: vec![row_of(card)],
            }),
        }
    }
    for group in &mut groups {
        group.title = format!("{} · {}", group.group.label(), group.rows.len()).into();
    }
    groups
}

/// The footer's lines: where and when it last ran, and which agent ran it, with its spend. The
/// next run's estimate is the Run popover's.
fn footer(card: &EvalSkillCard, now_ms: i64, setup: &RunSetup) -> Vec<FooterLine> {
    let mut lines = Vec::new();
    if let Some(ran) = ran_on(card, now_ms, &setup.catalogs) {
        lines.push(FooterLine::whole(format!("{ran} {TRANSCRIPTS_NOTE}")));
    }
    if let Some((actor, tokens)) = &card.started_by_agent {
        lines.push(FooterLine::whole(started_by_line(actor, *tokens)));
    }
    lines
}

fn breakdown(card: &EvalSkillCard) -> Breakdown {
    // A stopped run's partial pass rates aren't a result: its strip's counts say "so far".
    let result = stopped_run(card).is_none();
    let spoken = |label: &str, value: &str| {
        let words = value.replacen('/', " of ", 1);
        format!("{label} {words}")
    };
    let mut stats = Vec::new();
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
    let label = versions_value(card).or_else(|| compare_label(card));
    let versions = label.map(|label| Versions {
        label: label.into(),
        lines: version_lines(card).into_iter().map(Into::into).collect(),
        options: compare_options(card)
            .into_iter()
            .map(|(revision, label)| {
                let baseline = card
                    .previous
                    .as_ref()
                    .is_some_and(|(previous, _)| *previous == revision);
                (revision, label.into(), baseline)
            })
            .collect(),
    });
    Breakdown {
        stats,
        see_checks: card.quality.iter().any(|result| !result.passed),
        versions,
        committed: repository_lines(card),
        harnesses: if card.ran_on.len() > 1 {
            card.ran_on.iter().map(|ran| ran.harness).collect()
        } else {
            Vec::new()
        },
    }
}

/// Whether something else says the status: a quick check's label and note, a compared result's
/// headline (its verdict), another model's label (why it isn't compared), or a stopped run's
/// strip.
fn status_elsewhere(card: &EvalSkillCard) -> bool {
    not_run(card)
        || stopped_run(card).is_some()
        || is_quick_check(card)
        || verdict_in_headline(card)
        || card.summary.comparison == Comparison::NotComparable(NotComparable::OtherModel)
}

/// The status line over the headline: none when something else says it, or when a callout
/// titled with it says it once, with what to do.
fn inspector_status(card: &EvalSkillCard, callout: Option<&Callout>) -> Option<SharedString> {
    (!status_elsewhere(card))
        .then(|| status(card))
        .filter(|status| {
            callout
                .and_then(|callout| callout.alert.as_ref())
                .is_none_or(|alert| alert.title != *status)
        })
        .map(Into::into)
}

/// The inspector's callout and the status beside its score: a stopped check's callout says
/// what its status would ("Checking an update"), so it has none.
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

/// What a result ran and took, said once ("v3 · Claude Code (Haiku 5.5) · Took 9 min · 130k
/// tokens"), and what it took alone. A stopped run took nothing yet: its strip says how far it
/// got.
fn result_and_took(
    card: &EvalSkillCard,
    catalogs: &ModelCatalogs,
) -> (Option<SharedString>, Option<SharedString>) {
    let took = card.took.filter(|_| stopped_run(card).is_none()).map(took);
    let label = result_label(card, catalogs).map(|label| {
        took.as_ref()
            .map_or_else(|| label.clone(), |took| format!("{label} · {took}"))
            .into()
    });
    (label, took.map(Into::into))
}

/// The inspector for `card`, as of `now_ms`, offering runs on `setup`'s harnesses and models,
/// estimated from `stats`; `runs` says whether a run of it goes or waits.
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
    let mut tries: Vec<TryModel> = card
        .tries
        .iter()
        .map(|comparison| TryModel {
            title: try_title(comparison.harness).into(),
            prompt: comparison.prompt.clone().map(SharedString::from),
            criterion: comparison.criterion.clone().map(SharedString::from),
            current: comparison.current.iter().map(try_column).collect(),
            baseline: comparison.baseline.iter().map(try_column).collect(),
        })
        .collect();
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
    let failures = reason_groups(card);
    let failures = (!failures.is_empty()).then(|| {
        let heading = if card.summary.scored.is_some() || is_quick_check(card) {
            WHAT_FAILED
        } else {
            "Why it couldn't finish"
        };
        (heading, failures)
    });
    let rows = test_rows(card);
    let tests = (!rows.is_empty()).then(|| Tests {
        rows,
        marks: card.ran_on.len() > 1,
        undecided: judge_undecided(card.summary.judge_undecided).map(Into::into),
    });
    let (callout, inspector_line) = callout_and_status(card, runs);
    let status_elsewhere = status_elsewhere(card);
    let (result_label, took) = result_and_took(card, &setup.catalogs);
    let kind = status_kind(card);
    let checks = Checks {
        on_save: card.checks.on_save.is_on(),
        before_update: card.checks.before_update.is_on(),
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
        quick: quick_check(card, setup, stats),
        headline_mark: (status_elsewhere && result_label.is_some())
            .then_some(kind)
            .filter(|kind| *kind != StatusKind::Neutral),
        result_label,
        score_from: score_from(card).map(Into::into),
        unfinished: unfinished_line(card).map(Into::into),
        kind,
        headline: headline(card).into(),
        callout,
        breakdown: breakdown(card),
        failures,
        grid: harness_grid(card).filter(|grid| grid.disagree),
        tests,
        quality_fixes: failed_checks(card)
            .into_iter()
            .map(|(check, _, _)| quality_fix(check))
            .collect(),
        auto: auto_pill(checks),
        checks,
        took,
        stopped: stopped_strip(card),
        running,
        last_result: run
            .and_then(|_| run_strip::last_result(card, now_ms))
            .map(SharedString::from),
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

/// The page for `overview` with `selected` in the inspector, or the first row when `selected`
/// isn't listed; runs go on `setup`'s harnesses and models (Set up evals). `runs` are the run in
/// flight, whichever skill it tests, and those queued, as of `now_ms`.
pub(super) fn evals_page(
    overview: &EvalOverview,
    selected: Option<&ResourceId>,
    now_ms: i64,
    setup: &RunSetup,
    runs: &PageRuns<'_>,
) -> EvalsPage {
    let groups = row_groups(overview, runs, now_ms);
    let card = selected
        .and_then(|selected| {
            overview
                .skills
                .iter()
                .find(|card| &card.resource_id == selected)
        })
        .or_else(|| {
            let first = groups.first()?.rows.first()?;
            overview
                .skills
                .iter()
                .find(|card| card.resource_id == first.resource_id)
        });
    let picker = picker_of(overview, setup);
    EvalsPage {
        inspector: card.map(|card| inspector(card, now_ms, setup, &overview.trial_stats, runs)),
        groups,
        picker: picker.into(),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use domain::eval_suite::CaseId;
    use domain::identifiers::{ResourceId, RevisionId};
    use engine::eval_overview::{EvalRanOn, EvalSkillCard};
    use engine::eval_scoring::QualityResult;
    use engine::eval_summary::{CaseSummary, Comparison, EvalSummary, Scored};

    /// Set up evals' harnesses, each on its model.
    pub(in crate::routes::evals) fn setup(harnesses: &[(HarnessId, &str)]) -> RunSetup {
        RunSetup {
            models: harnesses
                .iter()
                .map(|(harness, model)| {
                    (
                        *harness,
                        runtime::preferences::eval_setup::EvalModel::new(model)
                            .unwrap_or_else(|error| panic!("{error}")),
                    )
                })
                .collect(),
            ..RunSetup::default()
        }
    }

    /// What each footer line reads as.
    fn texts(lines: &[FooterLine]) -> Vec<&str> {
        lines.iter().map(|line| line.text.as_ref()).collect()
    }

    /// `count` task cases, none judged.
    pub(in crate::routes::evals) fn tasks(count: usize) -> Vec<engine::eval_estimate::CaseShape> {
        (0..count)
            .map(|index| engine::eval_estimate::CaseShape {
                id: CaseId::try_new(format!("task-{index}"))
                    .unwrap_or_else(|error| panic!("{error:?}")),
                kind: domain::eval_suite::TrialKind::Task,
                judge_calls: 0,
            })
            .collect()
    }

    /// A task-only summary: its Task measure pools `cases`, moving as `verdict` says.
    pub(in crate::routes::evals) fn summary(
        score: Option<u32>,
        verdict: Option<ChangeVerdict>,
        cases: Vec<CaseSummary>,
    ) -> EvalSummary {
        let change = verdict.map(|verdict| match verdict {
            ChangeVerdict::Better => MeasureChange::Better,
            ChangeVerdict::Worse | ChangeVerdict::Tradeoff(_) => MeasureChange::Worse,
            ChangeVerdict::Same => MeasureChange::Same,
            ChangeVerdict::TooClose => MeasureChange::TooClose,
        });
        let measures = engine::eval_scoring::PassRate::pooled(cases.iter().map(|case| case.counts))
            .map(|head| engine::eval_summary::MeasureSummary {
                measure: Measure::Task,
                head,
                baseline: engine::eval_scoring::PassRate::pooled(
                    cases.iter().filter_map(|case| case.baseline),
                ),
                change,
            })
            .into_iter()
            .collect();
        EvalSummary {
            quality_pct: 90,
            security: SecurityLevel::None,
            scored: score.map(|score| Scored {
                score,
                from: ScoreFrom::Both,
            }),
            quick_check: false,
            uplift: None,
            baseline_score: Some(97),
            comparison: verdict.map_or(Comparison::NoBaseline, Comparison::Compared),
            cases,
            measures,
            infrastructure_failures: 0,
            judge_undecided: 0,
            unfinished: None,
        }
    }

    pub(in crate::routes::evals) fn counts(passes: u32, tries: u32) -> CaseCounts {
        CaseCounts::try_new(passes, tries, 0)
            .unwrap_or_else(|error| panic!("{error:?}: {}", "valid"))
    }

    pub(in crate::routes::evals) fn case(
        id: &str,
        passes: u32,
        before: Option<u32>,
        change: CaseChange,
    ) -> CaseSummary {
        CaseSummary {
            case_id: CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
            harness: HarnessId::ClaudeCode,
            counts: counts(passes, 3),
            baseline: before.map(|passes| counts(passes, 3)),
            change,
            indicators: engine::eval_summary::CaseIndicators::default(),
        }
    }

    pub(in crate::routes::evals) fn card(summary: EvalSummary, previous: bool) -> EvalSkillCard {
        let revision = |letter: char| {
            RevisionId::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}: {}", "valid"))
        };
        EvalSkillCard {
            resource_id: ResourceId::try_new("frontend-design")
                .unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
            name: "frontend-design".to_owned(),
            head: Some((revision('b'), 6)),
            previous: previous.then(|| (revision('a'), 5)),
            cases: tasks(2),
            prompts: Vec::new(),
            models: domain::eval_suite::ModelPins::default(),
            suite_error: None,
            from_source: false,
            summary,
            quality: vec![QualityResult {
                check: QualityCheck::HasExample,
                passed: false,
            }],
            history: vec![(5, 97), (6, 86)],
            ran_on: vec![EvalRanOn {
                effort: None,
                harness: HarnessId::ClaudeCode,
                version: "2.1.330".to_owned(),
                model: "haiku".to_owned(),
            }],
            previous_ran_on: Vec::new(),
            ran_at_ms: Some(0),
            failures: Vec::new(),
            versions: Vec::new(),
            repository: Vec::new(),
            tries: Vec::new(),
            checks: engine::eval_records::EvalChecks::default(),
            update_waiting: None,
            head_tested: true,
            baseline_regression_cases: Vec::new(),
            head_regression_cases: Vec::new(),
            started_by_agent: None,
            took: None,
            latest_run: None,
            update_check_unfinished: None,
            update_check_failing: None,
            delivered: None,
            previous_delivered: None,
            run_on: BTreeMap::new(),
            reusable: engine::eval_reuse::Reusable::default(),
            stale: Vec::new(),
            failed_cases: Vec::new(),
            changed_cases: Vec::new(),
        }
    }

    /// The trials a run of [`card`] stopped at 7 of 13 never ran: five of v6's on `task-1` and
    /// v5's one on `task-0`, all in Claude Code.
    pub(in crate::routes::evals) fn stopped_cells() -> Vec<engine::eval_run::EvalCell> {
        let cell = |letter: char, case: &str, trial_no| engine::eval_run::EvalCell {
            arm: domain::eval_result::Arm::Revision(
                RevisionId::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
                    .unwrap_or_else(|error| panic!("{error:?}")),
            ),
            harness: HarnessId::ClaudeCode,
            case_id: CaseId::try_new(case).unwrap_or_else(|error| panic!("{error:?}")),
            trial_no,
        };
        let mut cells = vec![cell('a', "task-0", 1)];
        cells.extend((1..=5).map(|trial_no| cell('b', "task-1", trial_no)));
        cells
    }

    /// [`card`] (with v5) whose newest run ended `status` at 7 of 13 trials, missing
    /// [`stopped_cells`]: triggers 5 of 6 and task 1 of 1 so far.
    pub(in crate::routes::evals) fn stopped(status: EvalRunStatus) -> EvalSkillCard {
        let counts = |passes, tries| {
            CaseCounts::try_new(passes, tries, 0).unwrap_or_else(|error| panic!("{error:?}"))
        };
        let mut stopped = card(summary(Some(86), None, Vec::new()), true);
        stopped.latest_run = Some(LatestRunState {
            run_id: domain::eval_run::EvalRunId::try_new("stopped")
                .unwrap_or_else(|error| panic!("{error:?}")),
            status,
            finished: 7,
            planned: 13,
            missing: stopped_cells(),
            triggers: counts(5, 6),
            tasks: counts(1, 1),
        });
        stopped
    }

    /// A run stopped by the person, a quit or a crash reads the same: how far it got, its counts
    /// so far, Finish run for exactly what's missing, and no score until it finishes.
    #[test]
    fn a_stopped_run_offers_to_finish_and_shows_no_score() {
        for status in [EvalRunStatus::Cancelled, EvalRunStatus::Interrupted] {
            let card = stopped(status);
            assert_eq!(
                stopped_strip(&card),
                Some(StoppedStrip {
                    line: "Stopped at 7 of 13 trials.".into(),
                    counts: Some("Triggers 5 of 6 so far · Task 1 of 1 so far".into()),
                    finish: "Finish run · 6 trials".into(),
                })
            );
            assert_eq!(row_status(&card), "Stopped at 7 of 13");
            assert_eq!(score_tile(&card), None);
            assert_eq!(headline(&card), "No score until the run finishes.");
            assert_eq!(
                versions_value(&card),
                None,
                "a partial run's score never shows as a trend"
            );
            assert_eq!(row_label(&card), "frontend-design, Stopped at 7 of 13");
            assert_eq!(
                group_of(&card),
                EvalGroup::NotTested,
                "with no score shown, it isn't listed under Scored"
            );
        }

        let mut one_left = stopped(EvalRunStatus::Interrupted);
        if let Some(run) = one_left.latest_run.as_mut() {
            run.missing.truncate(1);
            run.triggers = CaseCounts::default();
        }
        assert_eq!(
            stopped_strip(&one_left).map(|strip| (strip.counts, strip.finish)),
            Some((
                Some("Task 1 of 1 so far".into()),
                "Finish run · 1 trial".into()
            ))
        );

        let mut finished = stopped(EvalRunStatus::Done);
        if let Some(run) = finished.latest_run.as_mut() {
            run.missing.clear();
        }
        assert_eq!(stopped_strip(&finished), None);
        assert!(
            score_tile(&finished).is_some(),
            "a finished run shows its score"
        );
        assert_eq!(group_of(&finished), EvalGroup::Tested);

        let mut took_so_far = stopped(EvalRunStatus::Cancelled);
        took_so_far.took = Some(RunTook {
            duration_ms: 180_000,
            tokens: 129_000,
        });
        let shown = inspector(
            &took_so_far,
            0,
            &RunSetup::default(),
            &TrialStats::default(),
            &PageRuns::idle(),
        );
        assert_eq!(
            (
                shown.took,
                shown.tile,
                shown.status,
                shown
                    .breakdown
                    .stats
                    .iter()
                    .find(|stat| stat.id == "evals-task")
            ),
            (None, None, None, None),
            "a stopped run neither took nor scored, and the strip says how far it got"
        );
    }

    /// A quick check (E9): its counts by kind, labelled as a quick check with what it ran on,
    /// no score tile, Run standard with its cost, and its row under Quick checks.
    #[test]
    fn a_quick_check_shows_its_counts_and_no_score() {
        use domain::eval_suite::TrialKind;
        let one = |id: &str, passes| CaseSummary {
            case_id: CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}")),
            harness: HarnessId::ClaudeCode,
            counts: counts(passes, 1),
            baseline: None,
            change: CaseChange::NoBaseline,
            indicators: engine::eval_summary::CaseIndicators::default(),
        };
        let mut quick = summary(None, None, vec![one("loads", 1), one("skips", 0)]);
        quick.cases.push(one("task-0", 1));
        quick.quick_check = true;
        let mut card = card(quick, false);
        card.cases = [
            ("loads", TrialKind::ShouldLoad),
            ("skips", TrialKind::ShouldNotLoad),
            ("task-0", TrialKind::Task),
        ]
        .into_iter()
        .map(|(id, kind)| engine::eval_estimate::CaseShape {
            id: CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}")),
            kind,
            judge_calls: 0,
        })
        .collect();
        card.took = Some(RunTook {
            duration_ms: 540_000,
            tokens: 130_000,
        });
        assert_eq!(group_of(&card), EvalGroup::QuickChecks);
        assert_eq!(EvalGroup::QuickChecks.label(), "Quick checks");
        assert_eq!(row_status(&card), "Triggers 1 of 2 · task 1 of 1");
        assert_eq!(
            row_label(&card),
            "frontend-design, Triggers 1 of 2 · task 1 of 1"
        );
        assert_eq!(headline(&card), "Triggers 1 of 2, task 1 of 1.");
        let shown = inspector(
            &card,
            0,
            &setup(&[(HarnessId::ClaudeCode, "haiku")]),
            &TrialStats::default(),
            &PageRuns::idle(),
        );
        let quick = shown
            .quick
            .unwrap_or_else(|| panic!("a quick check shows as one"));
        assert_eq!(
            (quick.label.as_ref(), quick.note.as_ref()),
            ("Quick check", "One trial per case, so this can change.")
        );
        assert!(
            quick
                .run_standard
                .as_deref()
                .is_some_and(|label| label.starts_with("Run standard · about ")),
            "{:?}",
            quick.run_standard
        );
        assert_eq!((shown.tile, shown.status), (None, None));
        assert_eq!(shown.took.as_deref(), Some("Took 9 min · 130k tokens"));

        let mut triggers_only = card;
        triggers_only.summary.cases.pop();
        assert_eq!(headline(&triggers_only), "Triggers 1 of 2.");
    }

    /// A suite the reader couldn't read: the plain sentence and the raw text runtime gives.
    pub(in crate::routes::evals) fn unreadable_suite() -> engine::eval_overview::SuiteError {
        engine::eval_overview::SuiteError {
            message: "The tests under evals/ can't be read.".to_owned(),
            detail: "the tests can't be read: case 2 has no prompt".to_owned(),
        }
    }

    /// What failed (E10): one list grouped by why each case failed, each case named by its
    /// prompt on one line with its tag; a trigger's rows leave the reason to the group's title.
    #[test]
    fn what_failed_groups_cases_by_reason_with_their_prompts() {
        use domain::eval_result::{GraderFailure, TrialOutcome};
        use engine::eval_overview::EvalFailure;
        let id = |id: &str| CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}"));
        let shape = |name: &str, kind| engine::eval_estimate::CaseShape {
            id: id(name),
            kind,
            judge_calls: 0,
        };
        let fail = |observed: &str| TrialOutcome::Fail {
            failed: vec![GraderFailure {
                check: "check".to_owned(),
                observed: observed.to_owned(),
            }],
        };
        let mut card = card(
            summary(
                Some(68),
                None,
                vec![
                    case("dont-rush", 0, None, CaseChange::NoBaseline),
                    case("reason-deeply", 0, None, CaseChange::NoBaseline),
                    case("plan-a-trip", 1, None, CaseChange::NoBaseline),
                ],
            ),
            false,
        );
        card.cases = vec![
            shape("dont-rush", TrialKind::ShouldLoad),
            shape("reason-deeply", TrialKind::ShouldLoad),
            shape("plan-a-trip", TrialKind::Task),
        ];
        card.prompts = vec![
            (
                id("dont-rush"),
                "Don't give me a quick answer,\n think really hard about it".to_owned(),
            ),
            (id("plan-a-trip"), "Plan a trip to Lisbon".to_owned()),
        ];
        card.failures = ["dont-rush", "reason-deeply"]
            .into_iter()
            .map(|case| EvalFailure {
                case_id: id(case),
                harness: HarnessId::ClaudeCode,
                outcome: fail("the skill didn't load"),
            })
            .chain(std::iter::once(EvalFailure {
                case_id: id("plan-a-trip"),
                harness: HarnessId::ClaudeCode,
                outcome: fail("it named no dates"),
            }))
            .collect();
        let groups = reason_groups(&card);
        assert_eq!(
            groups
                .iter()
                .map(|group| group.title.as_ref())
                .collect::<Vec<_>>(),
            [
                "Didn't load when it should · 2 cases",
                "Task partly met · 1 case"
            ]
        );
        assert_eq!(
            groups[0]
                .rows
                .iter()
                .map(|row| (row.name.as_str(), row.tag, row.reasons.len()))
                .collect::<Vec<_>>(),
            [
                (
                    "Don't give me a quick answer, think really hard about it",
                    "Trigger",
                    0
                ),
                ("reason deeply", "Trigger", 0),
            ],
            "the prompt on one line, its id in words without one; the title says why"
        );
        assert_eq!(
            (groups[1].rows[0].tag, groups[1].rows[0].reasons.clone()),
            ("Task", vec!["It named no dates.".to_owned()])
        );
        assert_eq!(
            test_rows(&card)[2].name,
            "Plan a trip to Lisbon",
            "All names each case by its prompt too"
        );
        assert_eq!(
            result_in_short(&card),
            "68 Needs work · Triggers 0/6 · Task 1/9",
            "the last result in one line"
        );
    }

    /// The result's metadata says an automatic run is on, in a pill; a run going groups its
    /// row under Running.
    #[test]
    fn automatic_runs_show_as_a_pill_and_a_run_groups_under_running() {
        let off = Checks {
            on_save: false,
            before_update: false,
            blocked: None,
        };
        assert_eq!(auto_pill(off), None);
        assert_eq!(
            auto_pill(Checks {
                on_save: true,
                ..off
            }),
            Some("Auto: after save")
        );
        assert_eq!(
            auto_pill(Checks {
                before_update: true,
                ..off
            }),
            Some("Auto: before updates")
        );
        assert_eq!(EvalGroup::Running.label(), "Running");
        assert!(
            EvalGroup::Running < EvalGroup::NeedsYou,
            "a run going lists first"
        );
    }

    #[test]
    fn failures_read_as_sentences_and_name_the_harness_when_several_ran() {
        use domain::eval_result::{GraderFailure, InfrastructureReason, TrialOutcome};
        use engine::eval_overview::EvalFailure;
        let mut card = card(summary(Some(86), None, Vec::new()), true);
        let failure = |id: &str, harness, outcome| EvalFailure {
            case_id: CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid")),
            harness,
            outcome,
        };
        card.failures = vec![
            failure(
                "asks-for-a-haiku",
                HarnessId::ClaudeCode,
                TrialOutcome::Fail {
                    failed: vec![
                        GraderFailure {
                            check: "the skill loads".to_owned(),
                            observed: "the skill didn't load".to_owned(),
                        },
                        GraderFailure {
                            check: "three lines".to_owned(),
                            observed: "it wrote four lines.".to_owned(),
                        },
                    ],
                },
            ),
            failure(
                "asks-for-a-haiku",
                HarnessId::Codex,
                TrialOutcome::Infrastructure {
                    reason: InfrastructureReason::NotLoggedIn,
                },
            ),
        ];
        assert_eq!(
            failure_groups(&card),
            [FailureGroup {
                case_id: CaseId::try_new("asks-for-a-haiku")
                    .unwrap_or_else(|error| panic!("{error:?}: valid")),
                name: "asks for a haiku".to_owned(),
                tag: case_tag(
                    &card,
                    &CaseId::try_new("asks-for-a-haiku")
                        .unwrap_or_else(|error| panic!("{error:?}: valid"))
                ),
                reasons: vec![
                    "The skill didn't load. It wrote four lines.".to_owned(),
                    "Couldn't finish: the harness isn't logged in.".to_owned(),
                ],
                try_index: None,
            }]
        );
        assert_eq!(
            failure_groups(&card)[0].see_label(SEE_TRIALS),
            "See trials of asks for a haiku"
        );
        card.ran_on.push(EvalRanOn {
            effort: None,
            harness: HarnessId::Codex,
            version: "0.140.0".to_owned(),
            model: "gpt".to_owned(),
        });
        assert_eq!(
            failure_groups(&card)[0].reasons[1],
            format!(
                "{}: Couldn't finish: the harness isn't logged in.",
                display_name(HarnessId::Codex)
            )
        );
    }

    #[test]
    fn a_worse_version_reads_as_a_number_and_needs_you() {
        let worse = card(
            summary(
                Some(86),
                Some(ChangeVerdict::Worse),
                vec![
                    case("asks", 0, Some(3), CaseChange::Regressed),
                    case("other", 3, Some(3), CaseChange::Same),
                ],
            ),
            true,
        );
        assert_eq!(status(&worse), "Down 11 from v5");
        assert_eq!(group_of(&worse), EvalGroup::NeedsYou);
        assert_eq!(status_kind(&worse), StatusKind::Worse);
        assert_eq!(headline(&worse), "Worse than v5. Task 3 of 6, down from 6.");
        assert_eq!(
            row_label(&worse),
            "frontend-design, 86 Good, Down 11 from v5"
        );
        assert_eq!(row_status(&worse), "Good · Down 11 from v5");
        assert_eq!(
            go_back_and_keep(&worse),
            Some(("Go back to v5".to_owned(), "Keep v6".to_owned()))
        );
        let mut kept = worse.clone();
        kept.checks.kept_revision = kept.head.as_ref().map(|(head, _)| head.clone());
        assert_eq!(go_back_and_keep(&kept), None);
        assert_eq!(
            group_of(&kept),
            EvalGroup::Tested,
            "a kept version stops asking"
        );
        let mut held = worse.clone();
        held.update_waiting = Some(engine::upstream::PauseReason::Regressed);
        assert_eq!(status(&held), "Update would be worse");
        let rows = test_rows(&worse);
        assert_eq!(rows[0].name, "asks");
        assert_eq!(rows[0].change.as_deref(), Some("was 3 of 3 · worse"));
        assert_eq!(rows[0].detail, "0–56% · failed 3 of 3");
        assert_eq!(
            versions_value(&worse).as_deref(),
            Some("v5 97 → v6 86 · Worse")
        );
        assert_eq!(quality_value(&worse), "0/1");
    }

    /// A v6 result the same as v5's: two cases, Triggers 27 of 30 and Task 8 of 9 in both, and
    /// 2.4× with the skill.
    fn same_as_before() -> EvalSkillCard {
        use engine::eval_scoring::PassRate;
        use engine::eval_summary::MeasureSummary;
        let rate = |passes, tries| PassRate::of(passes, tries).unwrap_or_else(|| panic!("graded"));
        let mut same = card(
            summary(Some(89), Some(ChangeVerdict::Same), Vec::new()),
            true,
        );
        same.cases = vec![
            engine::eval_estimate::CaseShape {
                id: CaseId::try_new("loads").unwrap_or_else(|error| panic!("{error:?}")),
                kind: TrialKind::ShouldLoad,
                judge_calls: 0,
            },
            engine::eval_estimate::CaseShape {
                id: CaseId::try_new("ignores").unwrap_or_else(|error| panic!("{error:?}")),
                kind: TrialKind::ShouldNotLoad,
                judge_calls: 0,
            },
        ];
        same.summary.cases = vec![
            case("loads", 3, Some(3), CaseChange::Same),
            case("ignores", 2, Some(2), CaseChange::Same),
        ];
        same.summary.measures = vec![
            MeasureSummary {
                measure: Measure::Triggers,
                head: rate(27, 30),
                baseline: Some(rate(27, 30)),
                change: Some(MeasureChange::Same),
            },
            MeasureSummary {
                measure: Measure::Task,
                head: rate(8, 9),
                baseline: Some(rate(8, 9)),
                change: Some(MeasureChange::Same),
            },
        ];
        same.summary.uplift = Some(Uplift::Ratio { hundredths: 240 });
        same
    }

    /// The stat bar under a result: Triggers, Task, Quality and Security, each a short value
    /// read aloud in words.
    #[test]
    fn the_stat_bar_reads_four_short_items() {
        let shown = inspector(
            &same_as_before(),
            0,
            &RunSetup::default(),
            &TrialStats::default(),
            &PageRuns::idle(),
        );
        assert_eq!(
            shown
                .breakdown
                .stats
                .iter()
                .map(|stat| (stat.spoken.as_ref(), stat.value.as_ref()))
                .collect::<Vec<_>>(),
            [
                ("Triggers 27 of 30", "27/30"),
                ("Task 8 of 9", "8/9"),
                ("Quality 0 of 1", "0/1"),
                ("Security Clean", "Clean"),
            ],
            "the stat bar: four short items"
        );
    }

    /// The result page (E10): what it ran on over one verdict line that names the measure that
    /// decided it, Triggers and Task rows under the tile, Quality as checks, no status line
    /// repeating the verdict, and the states it can be in.
    #[test]
    fn a_result_reads_its_measures_under_one_verdict() {
        use engine::eval_scoring::PassRate;
        let rate = |passes, tries| PassRate::of(passes, tries).unwrap_or_else(|| panic!("graded"));
        let same = same_as_before();
        assert_eq!(
            result_label(&same, &ModelCatalogs::default()).as_deref(),
            Some("v6 · Claude Code (haiku)")
        );
        assert_eq!(headline(&same), "Same as v5.");
        assert_eq!(triggers_value(&same).as_deref(), Some("27/30"));
        assert_eq!(task_value(&same).as_deref(), Some("8/9"));
        assert_eq!(
            task_note(&same).as_deref(),
            Some("Passes 2.4× as often as without the skill")
        );
        assert_eq!(quality_value(&same), "0/1");
        assert_eq!(score_from(&same), None);
        let shown = inspector(
            &same,
            0,
            &RunSetup::default(),
            &TrialStats::default(),
            &PageRuns::idle(),
        );
        assert_eq!(shown.status, None, "the headline says the verdict once");
        assert!(shown.breakdown.see_checks);
        assert_eq!(
            shown.result_label.as_deref(),
            Some("v6 · Claude Code (haiku)")
        );

        // Worse: the measure that decided it, with Go back and Keep.
        let mut worse = same.clone();
        worse.summary.comparison = Comparison::Compared(ChangeVerdict::Worse);
        worse.summary.measures[0].head = rate(21, 30);
        worse.summary.measures[0].baseline = Some(rate(28, 30));
        worse.summary.measures[0].change = Some(MeasureChange::Worse);
        assert_eq!(
            headline(&worse),
            "Worse than v5. Triggers 21 of 30, down from 28."
        );
        assert_eq!(
            go_back_and_keep(&worse),
            Some(("Go back to v5".to_owned(), "Keep v6".to_owned()))
        );

        // One kind of case: the score says what it's from.
        let mut triggers_only = same.clone();
        triggers_only.summary.scored = Some(Scored {
            score: 90,
            from: ScoreFrom::TriggersOnly,
        });
        assert_eq!(
            score_from(&triggers_only),
            Some("Score from triggers only.")
        );

        // Trials that never finished count as failed, and say so.
        let mut timed_out = same.clone();
        timed_out.summary.unfinished = Some(UnfinishedTrials {
            count: 2,
            how: HowUnfinished::TimedOut,
        });
        assert_eq!(
            unfinished_line(&timed_out).as_deref(),
            Some("2 trials timed out and count as failed.")
        );
        timed_out.summary.unfinished = Some(UnfinishedTrials {
            count: 1,
            how: HowUnfinished::Stopped,
        });
        assert_eq!(
            unfinished_line(&timed_out).as_deref(),
            Some("1 trial didn't finish and counts as failed.")
        );

        // On another model than the baseline's: not compared, and the label says why.
        let mut other = same;
        other.summary.comparison = Comparison::NotComparable(NotComparable::OtherModel);
        other.ran_on[0].model = "opus".to_owned();
        other.previous_ran_on = vec![EvalRanOn {
            effort: None,
            harness: HarnessId::ClaudeCode,
            version: "2.1.330".to_owned(),
            model: "sonnet".to_owned(),
        }];
        assert_eq!(
            result_label(&other, &ModelCatalogs::default()).as_deref(),
            Some("On opus · v6 · not compared with sonnet runs")
        );
        let shown = inspector(
            &other,
            0,
            &RunSetup::default(),
            &TrialStats::default(),
            &PageRuns::idle(),
        );
        assert_eq!(shown.status, None, "the label says why it isn't compared");
    }

    /// Whether the skill loaded sits beside a task, never deciding it; trials the judge
    /// couldn't decide are counted and shown.
    #[test]
    fn a_task_reads_where_the_skill_loaded_and_the_judge_undecided_count() {
        let indicators = engine::eval_summary::CaseIndicators {
            loaded: 2,
            graded: 3,
            judge_undecided: 2,
            ..engine::eval_summary::CaseIndicators::default()
        };
        let task = CaseSummary {
            indicators,
            ..case("writes", 1, None, CaseChange::NoBaseline)
        };
        let trigger = CaseSummary {
            indicators,
            ..case("asks", 3, None, CaseChange::NoBaseline)
        };
        let mut with = summary(Some(80), None, vec![trigger, task]);
        with.judge_undecided = 2;
        let mut card = card(with, false);
        card.cases = [("asks", TrialKind::ShouldLoad), ("writes", TrialKind::Task)]
            .into_iter()
            .map(|(id, kind)| engine::eval_estimate::CaseShape {
                id: CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}")),
                kind,
                judge_calls: 0,
            })
            .collect();
        let rows = test_rows(&card);
        assert_eq!(rows[0].summary, "3 of 3");
        assert_eq!(rows[1].summary, "1 of 3 · loaded in 2 of 3");
        assert!(
            rows[1]
                .detail
                .ends_with(" · 2 trials the judge couldn't decide"),
            "{}",
            rows[1].detail
        );
        assert_eq!(
            judge_undecided(1).as_deref(),
            Some("1 trial the judge couldn't decide")
        );
        assert_eq!(judge_undecided(0), None);
    }

    #[test]
    fn untested_skills_say_their_next_step() {
        let mut untested = card(summary(None, None, Vec::new()), false);
        assert_eq!(status(&untested), "2 cases to run");
        assert_eq!(group_of(&untested), EvalGroup::NotTested);
        assert_eq!(
            headline(&untested),
            "Not run yet · 2 cases",
            "Run eval is the next step; Quality sits in the stat bar"
        );
        let shown = inspector(
            &untested,
            0,
            &RunSetup::default(),
            &TrialStats::default(),
            &PageRuns::idle(),
        );
        assert_eq!(shown.status, None, "the headline says it isn't run, once");
        assert!(
            shown
                .footer
                .iter()
                .all(|line| !line.text.starts_with("Next run")),
            "the Run popover owns the next run's estimate"
        );
        assert_eq!(sheet_action(&untested), Some(SheetAction::Edit));
        assert_eq!(
            saved_notice(7, 13),
            "Saved v7 with 13 cases. Run the eval for a score."
        );
        assert_eq!(
            saved_notice(2, 1),
            "Saved v2 with 1 case. Run the eval for a score."
        );
        untested.cases.clear();
        assert_eq!(status(&untested), "Add an eval for a score");
        assert_eq!(headline(&untested), "Add an eval for a score.");
        assert_eq!(sheet_action(&untested), Some(SheetAction::Add));
        assert_eq!(SheetAction::Add.label(), "Add eval");
        assert_eq!(SheetAction::Edit.label(), "Edit eval");
        assert_eq!(
            SheetAction::Add.accessible_name("frontend-design"),
            "Add eval for frontend-design"
        );
        untested.summary.infrastructure_failures = 1;
        assert_eq!(
            headline(&untested),
            "The last run couldn't finish, and this version has no cases. Add an eval to score \
             it."
        );
        untested.suite_error = Some(unreadable_suite());
        assert_eq!(sheet_action(&untested), None, "its eval can't be read");
    }

    #[test]
    fn a_run_reads_its_age_and_progress() {
        let first = card(
            summary(
                Some(92),
                None,
                vec![case("asks", 3, None, CaseChange::NoBaseline)],
            ),
            false,
        );
        // The result's label names the harness and model, so the footer says only the age.
        assert_eq!(
            result_label(&first, &ModelCatalogs::default()).as_deref(),
            Some("v6 · Claude Code (haiku)")
        );
        assert_eq!(
            ran_on(&first, 3 * 60_000, &ModelCatalogs::default()).as_deref(),
            Some("Ran 3 minutes ago.")
        );
        let mut unscored = first.clone();
        unscored.summary.scored = None;
        assert_eq!(
            ran_on(&unscored, 3 * 60_000, &ModelCatalogs::default()).as_deref(),
            Some("Ran on Claude Code 2.1.330 · haiku, 3 minutes ago."),
            "with no label to name them, the footer does"
        );
        assert_eq!(headline(&first), "1 of 1 case passed every time.");
        assert_eq!(versions_value(&first).as_deref(), Some("v5 97 → v6 86"));
        assert_eq!(
            progress(&TrialProgress {
                number: 7,
                total: 20,
                harness: HarnessId::Codex,
                case_id: CaseId::try_new("writes-a-poem")
                    .unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
            }),
            "Trial 7 of 20 · Codex · writes a poem"
        );
    }

    #[test]
    fn compare_grid_repository_and_notification_read_as_words() {
        let mut worse = card(
            summary(
                Some(86),
                Some(ChangeVerdict::Worse),
                vec![
                    case("asks", 0, Some(3), CaseChange::Regressed),
                    CaseSummary {
                        harness: HarnessId::Codex,
                        ..case("asks", 3, Some(3), CaseChange::Same)
                    },
                ],
            ),
            true,
        );
        let revision = |letter: char| {
            domain::identifiers::RevisionId::try_new(format!(
                "sha256:{}",
                letter.to_string().repeat(64)
            ))
            .unwrap_or_else(|error| panic!("{error}"))
        };
        worse.versions = vec![(revision('b'), 6), (revision('a'), 5)];
        assert_eq!(compare_label(&worse).as_deref(), Some("Compared with v5"));
        assert_eq!(compare_options(&worse)[0].1, "v5 · 97");
        let grid = harness_grid(&worse).unwrap_or_else(|| panic!("two harnesses ran"));
        assert_eq!(
            grid,
            HarnessGrid {
                harnesses: vec![HarnessId::ClaudeCode, HarnessId::Codex],
                rows: vec![GridRow {
                    name: "asks".to_owned(),
                    cells: vec!["0 of 3".to_owned(), "3 of 3".to_owned()],
                    label: "asks: Claude Code 0 of 3, Codex 3 of 3".to_owned(),
                }],
                disagree: true,
            }
        );
        assert_eq!(
            finish_notification(&worse),
            (
                "frontend-design: 86, Good. Down 11 from v5.".to_owned(),
                "Standard on v6.".to_owned()
            )
        );
        worse.repository = vec![engine::eval_overview::RepositoryResult {
            version: 5,
            harness: HarnessId::ClaudeCode,
            harness_version: "2.1.330".to_owned(),
            model: "haiku".to_owned(),
            score: Some(92),
            path: "evals/results/v5.json".to_owned(),
            ran_at: "2026-11-20T00:00:00Z".to_owned(),
        }];
        assert_eq!(
            repository_lines(&worse),
            ["v5 ran in the repository on Claude Code 2.1.330 · haiku: 92 (evals/results/v5.json)"]
        );
    }

    #[test]
    fn the_engine_s_numbers_read_as_words() {
        assert_eq!(
            how_score_works(),
            [
                "Score = 50% Triggers + 50% Task. Great 90+ · Good 75+ · Needs work 50+.",
                "Quality and Security are shown beside it, not averaged in.",
                "Better or worse only when the change is beyond chance.",
            ]
        );
        assert_eq!(
            quality_fix(QualityCheck::HasExample),
            "No worked example. Add a short example or code block.",
            "a failed check states the problem, then its fix"
        );
        assert_eq!(
            uplift_words(Uplift::Ratio { hundredths: 100 }),
            "Same as without the skill"
        );
        assert_eq!(
            uplift_words(Uplift::NewAbility),
            "Passes only with the skill"
        );
        assert_eq!(
            check_label(QualityCheck::ShortEnough),
            "SKILL.md is under 500 lines"
        );
        assert_eq!(
            check_label(QualityCheck::LowIdleCost),
            "Idle cost is under 150 tokens"
        );
        assert_eq!(
            uplift_words(Uplift::of(96, 40)),
            "Passes 2.4× as often as without the skill"
        );
        assert_eq!(
            uplift_words(Uplift::of(67, 33)),
            "Passes 2.0× as often as without the skill"
        );
        assert_eq!(
            uplift_words(Uplift::of(80, 0)),
            "Passes only with the skill"
        );
        assert_eq!(uplift_words(Uplift::of(30, 60)), MAKES_RESULTS_WORSE);
        assert_eq!(security_word(SecurityLevel::Low), "Low risk");
        let interval = |passes, tries| wilson(passes, tries).map(interval_words);
        assert_eq!(interval(3, 3).as_deref(), Some("44–100%"));
        assert_eq!(interval(0, 3).as_deref(), Some("0–56%"));
        assert_eq!(interval(2, 3).as_deref(), Some("21–94%"));
        assert_eq!(pass_k_words(counts(8, 8)), "passed every time");
        assert_eq!(pass_k_words(counts(7, 8)), "failed 1 of 8");
    }

    #[test]
    fn every_summary_status_names_the_baseline() {
        let table = [
            (SummaryStatus::CouldNotFinish, "Couldn't finish"),
            (SummaryStatus::NotRunYet, "Not run yet"),
            (SummaryStatus::OlderTests, "Older eval on v5, run again"),
            (SummaryStatus::FirstRun, "First run"),
            (SummaryStatus::Same, "Same as v5"),
            (SummaryStatus::Up { points: 4 }, "Up 4 from v5"),
            (SummaryStatus::Better, "Better than v5"),
            (SummaryStatus::Down { points: 11 }, "Down 11 from v5"),
            (SummaryStatus::Worse, "Worse than v5"),
            (SummaryStatus::TooClose, "Too close to call"),
            (SummaryStatus::Tradeoff, "Tradeoff with v5"),
        ];
        for (status, words) in table {
            assert_eq!(summary_status_words(status, "v5"), words, "{status:?}");
        }
    }

    #[test]
    fn a_skill_that_makes_results_worse_says_so_in_place_of_its_band() {
        let mut worse = card(
            summary(
                Some(86),
                None,
                vec![case("asks", 1, None, CaseChange::NoBaseline)],
            ),
            false,
        );
        worse.summary.uplift = Some(Uplift::of(30, 60));
        assert_eq!(
            score_tile(&worse),
            Some(("86".to_owned(), MAKES_RESULTS_WORSE))
        );
        assert_eq!(status(&worse), MAKES_RESULTS_WORSE);
        assert_eq!(status_kind(&worse), StatusKind::Worse);
    }

    #[test]
    fn a_try_reads_step_by_step() {
        use engine::eval_trial::TryStep;
        let step = |kind, text: &str, exit_code| TryStep {
            kind,
            text: text.to_owned(),
            exit_code,
        };
        assert_eq!(
            step_line(&step(TryStepKind::Command, "npm test", Some(1))),
            StepLine {
                style: StepStyle::Ran,
                label: "Ran",
                text: "npm test  (exit 1)".into(),
            }
        );
        assert_eq!(
            step_line(&step(TryStepKind::Reply, "Done.", None)),
            StepLine {
                style: StepStyle::Said,
                label: "Said",
                text: "Done.".into(),
            }
        );
        assert_eq!(
            step_line(&step(
                TryStepKind::Command,
                "ls /private/var/folders/x1/abc/T/trial-a52o3j/workspace/src",
                None
            ))
            .text,
            "ls <workspace>/src",
            "a trial's temporary workspace is named, never its path"
        );
        assert_eq!(
            shorten_workspace(
                "cd /var/folders/x1/T/trial-1/workspace && cat '/private/var/folders/q/trial-2/workspace'"
            ),
            "cd <workspace> && cat '<workspace>'"
        );
        assert_eq!(
            shorten_workspace("/var/folders/x1/cache.db stays"),
            "/var/folders/x1/cache.db stays",
            "a path outside a trial's workspace stays as it is"
        );
        assert_eq!(try_title(HarnessId::Codex), "Trials in Codex");
        assert_eq!(
            try_outcome(&domain::eval_result::TrialOutcome::Fail {
                failed: vec![domain::eval_result::GraderFailure {
                    check: "the skill loads".to_owned(),
                    observed: "the skill didn't load".to_owned(),
                }],
            }),
            "Failed: the skill didn't load"
        );
        assert_eq!(try_position(1, 3), "Trial 2 of 3");
    }

    fn case_id(id: &str) -> CaseId {
        CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn comparison(id: &str, harness: HarnessId, tries: usize) -> TryComparison {
        TryComparison {
            case_id: case_id(id),
            harness,
            prompt: None,
            criterion: None,
            current: (0..tries)
                .map(|_| TryView {
                    trial_no: 1,
                    outcome: TrialOutcome::Pass,
                    steps: Vec::new(),
                })
                .collect(),
            baseline: Vec::new(),
        }
    }

    #[test]
    fn a_test_s_name_is_its_id_in_words() {
        assert_eq!(
            case_name(&case_id("follows-conventional-commits")),
            "follows conventional commits"
        );
        assert_eq!(case_name(&case_id("writes_a-poem")), "writes_a poem");
    }

    /// See a try opens the failing harness's tries of the test, matched by id; another
    /// harness's tries of it stand in when that harness kept none, and a test without tries
    /// offers none.
    #[test]
    fn see_a_try_finds_the_failing_harness_s_tries_by_id() {
        use engine::eval_overview::EvalFailure;
        let mut card = card(summary(Some(86), None, Vec::new()), true);
        card.failures = vec![EvalFailure {
            case_id: case_id("asks"),
            harness: HarnessId::Codex,
            outcome: TrialOutcome::Infrastructure {
                reason: domain::eval_result::InfrastructureReason::NotLoggedIn,
            },
        }];
        let table = [
            (
                vec![
                    comparison("other", HarnessId::Codex, 1),
                    comparison("asks", HarnessId::ClaudeCode, 2),
                    comparison("asks", HarnessId::Codex, 2),
                ],
                Some(2),
            ),
            (
                vec![
                    comparison("asks", HarnessId::ClaudeCode, 2),
                    comparison("asks", HarnessId::Codex, 0),
                ],
                Some(0),
            ),
            (vec![comparison("other", HarnessId::Codex, 1)], None),
        ];
        for (tries, expected) in table {
            card.tries = tries;
            assert_eq!(
                failure_groups(&card)[0].try_index,
                expected,
                "{:?}",
                card.tries
            );
        }
    }

    /// Harnesses disagree when their pass or try counts differ on a test both ran; a test one
    /// harness didn't run says nothing, and one harness alone has no grid.
    #[test]
    fn harnesses_disagree_by_their_counts() {
        let on = |harness, case: CaseSummary| CaseSummary { harness, ..case };
        let grid = |cases: Vec<CaseSummary>| {
            harness_grid(&card(summary(Some(80), None, cases), false))
                .map(|grid| (grid.disagree, grid.rows[0].cells.clone()))
        };
        let both = |codex: CaseCounts| {
            vec![
                case("asks", 2, None, CaseChange::NoBaseline),
                CaseSummary {
                    counts: codex,
                    ..on(
                        HarnessId::Codex,
                        case("asks", 2, None, CaseChange::NoBaseline),
                    )
                },
            ]
        };
        assert_eq!(
            grid(both(counts(2, 3))),
            Some((false, vec!["2 of 3".to_owned(), "2 of 3".to_owned()]))
        );
        assert_eq!(
            grid(both(counts(2, 4))),
            Some((true, vec!["2 of 3".to_owned(), "2 of 4".to_owned()]))
        );
        assert_eq!(
            grid(both(counts(0, 0))),
            Some((true, vec!["2 of 3".to_owned(), "didn't finish".to_owned()]))
        );
        assert_eq!(
            grid(vec![
                case("asks", 2, None, CaseChange::NoBaseline),
                on(
                    HarnessId::Codex,
                    case("other", 0, None, CaseChange::NoBaseline)
                ),
            ]),
            Some((false, vec!["2 of 3".to_owned(), String::new()]))
        );
        assert_eq!(
            grid(vec![case("asks", 2, None, CaseChange::NoBaseline)]),
            None
        );
    }

    /// Only a skill that needs the person has a callout, and it says what to do: fix the tests,
    /// take or leave a held update, or go back or keep a worse version.
    #[test]
    fn the_callout_says_what_to_do_about_what_needs_you() {
        let worse = card(
            summary(
                Some(86),
                Some(ChangeVerdict::Worse),
                vec![case("asks", 0, Some(3), CaseChange::Regressed)],
            ),
            true,
        );
        let labels_of = |card: &EvalSkillCard| {
            callout(card).map(|callout| {
                let labels: Vec<String> = callout
                    .actions
                    .iter()
                    .map(|action| action.label().to_owned())
                    .collect();
                (callout.alert, labels)
            })
        };
        assert_eq!(
            labels_of(&worse),
            Some((None, vec!["Go back to v5".to_owned(), "Keep v6".to_owned()])),
            "the headline says the verdict; the box holds only the two buttons"
        );
        let mut held = worse.clone();
        held.update_waiting = Some(engine::upstream::PauseReason::Regressed);
        held.update_check_failing = Some(2);
        assert_eq!(
            callout(&held)
                .and_then(|callout| callout.alert)
                .map(|alert| (alert.title, alert.message)),
            Some((
                "v7 fails 2 cases v6 passed.".to_owned(),
                "The update didn't apply.".to_owned()
            ))
        );
        assert_eq!(
            labels_of(&held).map(|(_, labels)| labels),
            Some(vec![SEE_CASES.to_owned(), USE_UPDATE_ANYWAY.to_owned()])
        );
        let mut unreadable = held;
        unreadable.suite_error = Some(unreadable_suite());
        assert_eq!(
            callout(&unreadable).map(|callout| (callout.alert, callout.details)),
            Some((
                Some(CalloutAlert {
                    title: "Fix the eval".to_owned(),
                    message:
                        "The tests under evals/ can't be read. Open the skill to fix its evals/ \
                         folder."
                            .to_owned(),
                }),
                Some("the tests can't be read: case 2 has no prompt".to_owned())
            ))
        );
        assert_eq!(
            headline(&unreadable),
            "Kitling can't read this skill's eval.",
            "the detail is said once, in the callout"
        );
        assert_eq!(
            quality_value(&unreadable),
            "0/1",
            "Quality stays when the eval fails"
        );
        let mut unfinished = card(summary(None, None, Vec::new()), true);
        unfinished.summary.infrastructure_failures = 2;
        assert!(unfinished.needs_you());
        assert_eq!(callout(&unfinished), None, "the headline says it");
        let mut kept = worse;
        kept.checks.kept_revision = kept.head.as_ref().map(|(head, _)| head.clone());
        assert_eq!(callout(&kept), None);
    }

    /// Updates stay safe: a check that moved a measure down without a certain answer keeps the
    /// update waiting (E12, too close to call), with See cases and Use the update anyway.
    #[test]
    fn an_update_too_close_to_call_waits_and_says_which_cases_now_fail() {
        let mut waits = card(
            summary(Some(86), Some(ChangeVerdict::Same), Vec::new()),
            true,
        );
        waits.update_waiting = Some(engine::upstream::PauseReason::TooClose);
        waits.update_check_failing = Some(1);
        assert!(waits.needs_you());
        let shown = callout(&waits).unwrap_or_else(|| panic!("the update waits for the person"));
        assert_eq!(
            shown
                .alert
                .clone()
                .map(|alert| format!("{}. {}", alert.title, alert.message)),
            Some(
                "Update waits: too close to call. 1 case v6 passed every time now fails."
                    .to_owned()
            )
        );
        assert_eq!(
            shown
                .actions
                .iter()
                .map(CalloutAction::label)
                .collect::<Vec<_>>(),
            ["See cases", "Use the update anyway"]
        );
        assert_eq!(status(&waits), "Update waits: too close to call");
        assert_eq!(status_kind(&waits), StatusKind::Problem);
        waits.update_check_failing = Some(2);
        assert_eq!(
            too_close_cases(&waits),
            "2 cases v6 passed every time now fail."
        );
        waits.update_check_failing = None;
        assert_eq!(
            too_close_cases(&waits),
            "The update scored lower than v6, but not beyond chance, so it doesn't apply on its \
             own."
        );
    }

    /// E12 "Couldn't finish": an update whose check's trials never finished waits for the
    /// person, says how many timed out and why that holds it, and offers Run check again and
    /// Use the update anyway. The row says the same in a few words, as a problem.
    #[test]
    fn an_update_whose_check_couldnt_finish_waits_and_says_why() {
        let mut waits = card(
            summary(Some(86), Some(ChangeVerdict::Same), Vec::new()),
            true,
        );
        waits.update_waiting = Some(engine::upstream::PauseReason::Unfinished);
        waits.update_check_unfinished = Some(UnfinishedTrials {
            count: 3,
            how: HowUnfinished::TimedOut,
        });
        assert!(waits.needs_you());
        let shown = callout(&waits).unwrap_or_else(|| panic!("the update waits for the person"));
        // The callout reads its title and message as one sentence each.
        assert_eq!(
            shown
                .alert
                .clone()
                .map(|alert| format!("{}. {}", alert.title, alert.message)),
            Some(
                "Update waits: 3 trials timed out. A trial that never finishes counts as failed, \
                 so the update doesn't apply on its own."
                    .to_owned()
            )
        );
        assert_eq!(
            shown
                .actions
                .iter()
                .map(CalloutAction::label)
                .collect::<Vec<_>>(),
            ["Run check again", "Use the update anyway"]
        );
        assert_eq!(status(&waits), "Update waits: 3 trials timed out");
        assert_eq!(status_kind(&waits), StatusKind::Problem);
        assert_eq!(
            update_waits_unfinished(Some(UnfinishedTrials {
                count: 1,
                how: HowUnfinished::Stopped,
            })),
            "Update waits: 1 trial didn't finish"
        );
        assert_eq!(
            update_waits_unfinished(None),
            "Update waits: its check couldn't finish",
            "the check is no longer the newest run"
        );
    }

    /// While the eval can't be read its checks can't run, so they show but can't be turned on
    /// or off; Quality, read from the skill's files, still shows. In a skill from a source the
    /// eval is the source's own format: a quiet "Not a Kitling eval", nothing to fix.
    #[test]
    fn an_unreadable_eval_disables_its_checks() {
        let readable = card(summary(Some(86), None, Vec::new()), true);
        let (none, stats) = (RunSetup::default(), TrialStats::default());
        let idle = PageRuns::idle();
        assert_eq!(
            inspector(&readable, 0, &none, &stats, &idle).checks.blocked,
            None
        );
        let mut unreadable = readable;
        unreadable.suite_error = Some(unreadable_suite());
        assert_eq!(
            inspector(&unreadable, 0, &none, &stats, &idle)
                .checks
                .blocked,
            Some("Can't run until Kitling can read this eval.")
        );
        assert_eq!(quality_value(&unreadable), "0/1");
        assert_eq!(status(&unreadable), "Eval can't be read");
        let mut sourced = unreadable;
        sourced.from_source = true;
        assert_eq!(
            inspector(&sourced, 0, &none, &stats, &idle).checks.blocked,
            Some(CHECKS_BLOCKED),
            "the same reason, whoever's eval it is"
        );
        assert_eq!(status(&sourced), NOT_A_KITLING_EVAL);
        assert_eq!(status_kind(&sourced), StatusKind::Neutral);
        assert_ne!(group_of(&sourced), EvalGroup::NeedsYou);
        assert_eq!(callout(&sourced), None);
    }

    /// The page lists Needs you, then Tested, then Not tested yet, each by name ignoring case,
    /// and inspects the chosen skill or, when it is gone, the first row.
    #[test]
    fn the_page_orders_its_groups_and_inspects_the_selection() {
        let named = |name: &str, card: EvalSkillCard| EvalSkillCard {
            resource_id: ResourceId::try_new(name).unwrap_or_else(|error| panic!("{error:?}")),
            name: name.to_owned(),
            ..card
        };
        let tested = summary(
            Some(92),
            None,
            vec![case("asks", 3, None, CaseChange::NoBaseline)],
        );
        let worse = summary(
            Some(86),
            Some(ChangeVerdict::Worse),
            vec![case("asks", 0, Some(3), CaseChange::Regressed)],
        );
        let overview = EvalOverview {
            skills: vec![
                named(
                    "zeta",
                    EvalSkillCard {
                        cases: Vec::new(),
                        ..card(summary(None, None, Vec::new()), false)
                    },
                ),
                named("beta", card(tested.clone(), false)),
                named("Alpha", card(tested, false)),
                named("gamma", card(worse, true)),
            ],
            untested: ["seo-audit", "Docx", "pdf", "no-head"]
                .iter()
                .map(|name| engine::eval_overview::UntestedSkill {
                    resource_id: ResourceId::try_new(*name)
                        .unwrap_or_else(|error| panic!("{error:?}")),
                    name: (*name).to_owned(),
                    head: (*name != "no-head").then(|| {
                        (
                            RevisionId::try_new(format!("sha256:{}", "c".repeat(64)))
                                .unwrap_or_else(|error| panic!("{error:?}")),
                            1,
                        )
                    }),
                    quality: Vec::new(),
                })
                .collect(),
            loads: BTreeMap::new(),
            trial_stats: TrialStats::default(),
            context: engine::eval_reuse::RunContext::default(),
        };
        let claude = setup(&[(HarnessId::ClaudeCode, "haiku")]);
        let page = evals_page(&overview, None, 0, &claude, &PageRuns::idle());
        let headings: Vec<&str> = page
            .groups
            .iter()
            .map(|group| group.title.as_ref())
            .collect();
        assert_eq!(headings, ["Needs you · 1", "Scored · 2", "Not run yet · 1"]);
        let order: Vec<&str> = page.rows().map(|row| row.name.as_ref()).collect();
        assert_eq!(order, ["gamma", "Alpha", "beta", "zeta"]);
        assert_eq!(page.selected().map(ResourceId::as_str), Some("gamma"));
        assert_eq!(page.picker.suggested, [], "no skill was used this month");
        let picker: Vec<&str> = page
            .picker
            .all
            .iter()
            .map(|row| row.name.as_ref())
            .collect();
        assert_eq!(
            picker,
            ["Docx", "pdf", "seo-audit", "zeta"],
            "by name, ignoring case; a listed skill whose version has no cases is offered too; a \
             skill with no version has nothing to build on"
        );
        let matched = |query: &str| -> Vec<String> {
            matching_rows(&page.picker.all, query)
                .iter()
                .map(|row| row.name.to_string())
                .collect()
        };
        assert_eq!(matched(" D"), ["Docx", "pdf", "seo-audit"]);
        assert_eq!(matched("zet"), ["zeta"]);
        assert_eq!(matched("DOC"), ["Docx"]);
        assert_eq!(matched("zzz"), Vec::<String>::new());
        let beta = ResourceId::try_new("beta").unwrap_or_else(|error| panic!("{error:?}"));
        let page = evals_page(&overview, Some(&beta), 0, &claude, &PageRuns::idle());
        assert_eq!(page.selected(), Some(&beta));
        let gone = ResourceId::try_new("gone").unwrap_or_else(|error| panic!("{error:?}"));
        let page = evals_page(&overview, Some(&gone), 0, &claude, &PageRuns::idle());
        assert_eq!(page.selected().map(ResourceId::as_str), Some("gamma"));
        assert_eq!(
            evals_page(
                &EvalOverview::default(),
                None,
                0,
                &RunSetup::default(),
                &PageRuns::idle()
            ),
            EvalsPage::default()
        );
    }

    /// A skill without an eval whose head failed `failing` and passed every other check.
    fn untested_skill(
        name: &str,
        failing: &[QualityCheck],
    ) -> engine::eval_overview::UntestedSkill {
        engine::eval_overview::UntestedSkill {
            resource_id: ResourceId::try_new(name).unwrap_or_else(|error| panic!("{error:?}")),
            name: name.to_owned(),
            head: Some((
                RevisionId::try_new(format!("sha256:{}", "c".repeat(64)))
                    .unwrap_or_else(|error| panic!("{error:?}")),
                1,
            )),
            quality: QualityCheck::ALL
                .into_iter()
                .map(|check| QualityResult {
                    check,
                    passed: !failing.contains(&check),
                })
                .collect(),
        }
    }

    /// The picker for skills without an eval, each (name, loads this week and month, failed
    /// checks), with Claude Code on haiku set up.
    fn picker_for(skills: &[(&str, (u32, u32), &[QualityCheck])]) -> Picker {
        let overview = EvalOverview {
            untested: skills
                .iter()
                .map(|(name, _, failing)| untested_skill(name, failing))
                .collect(),
            loads: skills
                .iter()
                .filter(|(_, (_, month), _)| *month > 0)
                .map(|(name, (week, month), _)| {
                    (
                        ResourceId::try_new(*name).unwrap_or_else(|error| panic!("{error:?}")),
                        RecentLoads {
                            week: *week,
                            month: *month,
                        },
                    )
                })
                .collect(),
            ..EvalOverview::default()
        };
        let claude = setup(&[(HarnessId::ClaudeCode, "haiku")]);
        Rc::unwrap_or_clone(evals_page(&overview, None, 0, &claude, &PageRuns::idle()).picker)
    }

    fn lines(rows: &[PickerRow]) -> Vec<(&str, &str)> {
        rows.iter()
            .map(|row| (row.name.as_ref(), row.line.as_ref()))
            .collect()
    }

    /// The lead line times a quick check of a drafted eval (5 + 5 + 3 cases) on the setup's
    /// harnesses: the middle of the estimate's range, in whole minutes, to the nearest 5 from
    /// 10. Before evals are set up it names no time.
    #[test]
    fn the_picker_lead_says_how_long_a_first_quick_check_takes() {
        let skill = ResourceId::try_new("haiku").unwrap_or_else(|error| panic!("{error:?}"));
        let claude = setup(&[(HarnessId::ClaudeCode, "haiku")]);
        let none = TrialStats::default();
        // Defaults: 580 s to 847.5 s, about 12 min in the middle.
        assert_eq!(
            picker_lead(&claude, &none, &skill),
            "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a \
             first result in about 10 minutes."
        );
        let four_at_once = RunSetup {
            parallelism: engine::eval_estimate::Parallelism {
                workers_per_harness: std::num::NonZeroU32::new(4)
                    .unwrap_or_else(|| panic!("4 is not zero")),
            },
            ..setup(&[
                (HarnessId::ClaudeCode, "haiku"),
                (HarnessId::Codex, "gpt-5"),
            ])
        };
        assert_eq!(
            picker_lead(&four_at_once, &none, &skill),
            "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a \
             first result in about 3 minutes.",
            "harnesses run side by side, four trials at once each"
        );
        let quick = TrialStats {
            rows: [
                TrialKind::ShouldLoad,
                TrialKind::ShouldNotLoad,
                TrialKind::Task,
            ]
            .into_iter()
            .map(|kind| engine::eval_estimate::TrialStatsRow {
                resource_id: ResourceId::try_new("other")
                    .unwrap_or_else(|error| panic!("{error:?}")),
                harness: HarnessId::ClaudeCode,
                model: "haiku".to_owned(),
                kind,
                sums: engine::eval_estimate::TrialSums {
                    trials: 10,
                    duration_ms: 10_000,
                    token_trials: 10,
                    tokens: 10_000,
                },
            })
            .collect(),
        };
        assert_eq!(
            picker_lead(
                &RunSetup {
                    parallelism: four_at_once.parallelism,
                    ..claude
                },
                &quick,
                &skill
            ),
            "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a \
             first result in about 1 minute.",
            "measured in the Library; never under a minute"
        );
        assert_eq!(
            picker_lead(&RunSetup::default(), &none, &skill),
            "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a \
             first result."
        );
    }

    #[test]
    fn usage_lines_say_how_often_a_skill_was_used_lately() {
        let line = |week, month| usage_line(RecentLoads { week, month });
        assert_eq!(line(41, 60), "Used 41 times this week");
        assert_eq!(line(1, 4), "Used once this week");
        assert_eq!(line(0, 7), "Used 7 times this month");
        assert_eq!(line(0, 1), "Used once this month");
        assert_eq!(line(0, 0), "Not used this month");
    }

    #[test]
    fn a_failed_quality_check_reads_as_a_reason() {
        assert_eq!(
            QualityCheck::ALL.map(check_failure),
            [
                "Name isn't lowercase words joined by hyphens".to_owned(),
                "Doesn't say what it does".to_owned(),
                "Doesn't say when to use it".to_owned(),
                "Description is too long for some AI harnesses".to_owned(),
                "Description isn't in the third person".to_owned(),
                format!("SKILL.md is over {MAX_SKILL_LINES} lines"),
                "Long detail isn't in linked files".to_owned(),
                "Links to a file it doesn't have".to_owned(),
                "No worked example".to_owned(),
                format!("Idle cost is over {MAX_IDLE_TOKENS} tokens"),
            ]
        );
    }

    /// Suggested: up to 3 skills used this month, the most used that fail a Quality check
    /// first, filled with the most used others, shown most used first, each failing one with
    /// its first failed check. All skills: the rest by name. Search filters both.
    #[test]
    fn the_picker_suggests_the_most_used_skills_that_fail_a_quality_check() {
        let picker = picker_for(&[
            ("api-design", (0, 0), &[QualityCheck::SaysWhen]),
            ("agents-sdk", (3, 3), &[]),
            (
                "commit-message",
                (41, 60),
                &[QualityCheck::HasExample, QualityCheck::SaysWhen],
            ),
            ("sql-review", (9, 12), &[QualityCheck::HasExample]),
            ("code-review", (27, 30), &[]),
        ]);
        assert_eq!(
            lines(&picker.suggested),
            [
                (
                    "commit-message",
                    "Used 41 times this week · Doesn't say when to use it"
                ),
                ("code-review", "Used 27 times this week"),
                ("sql-review", "Used 9 times this week · No worked example"),
            ],
            "two fail a check; the most used other fills the third place"
        );
        assert_eq!(
            picker.suggested[0].label,
            "commit-message, Used 41 times this week, Doesn't say when to use it"
        );
        assert_eq!(
            lines(&picker.all),
            [
                ("agents-sdk", "Used 3 times this week"),
                ("api-design", "Not used this month"),
            ],
            "a skill not used this month is never suggested, even when it fails a check"
        );
        assert_eq!(picker.all[1].label, "api-design, Not used this month");
        assert_eq!(
            picker.lead,
            "Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a \
             first result in about 10 minutes."
        );
        let names = |rows: Vec<&PickerRow>| -> Vec<String> {
            rows.iter().map(|row| row.name.to_string()).collect()
        };
        assert_eq!(
            names(matching_rows(&picker.suggested, "REVIEW")),
            ["code-review", "sql-review"]
        );
        assert_eq!(
            names(matching_rows(&picker.all, "review")),
            Vec::<String>::new()
        );

        let failing_first = picker_for(&[
            ("most-used", (50, 50), &[]),
            ("says-what", (5, 5), &[QualityCheck::SaysWhat]),
            ("bad-name", (0, 9), &[QualityCheck::NameFormat]),
            ("first-person", (0, 2), &[QualityCheck::ThirdPerson]),
            ("no-example", (0, 1), &[QualityCheck::HasExample]),
        ]);
        assert_eq!(
            lines(&failing_first.suggested),
            [
                (
                    "says-what",
                    "Used 5 times this week · Doesn't say what it does"
                ),
                (
                    "bad-name",
                    "Used 9 times this month · Name isn't lowercase words joined by hyphens"
                ),
                (
                    "first-person",
                    "Used 2 times this month · Description isn't in the third person"
                ),
            ],
            "at most 3, failing a check before used more"
        );
        assert_eq!(
            names(failing_first.all.iter().collect()),
            ["most-used", "no-example"]
        );

        let unused = picker_for(&[("quiet", (0, 0), &[QualityCheck::SaysWhen])]);
        assert_eq!(unused.suggested, []);
        assert_eq!(lines(&unused.all), [("quiet", "Not used this month")]);
    }

    /// The inspector's footer and labels, read from the card once.
    #[test]
    fn the_inspector_reads_its_footer_and_try_columns() {
        let mut first = card(
            summary(
                Some(92),
                None,
                vec![case("asks", 3, None, CaseChange::NoBaseline)],
            ),
            true,
        );
        first.tries = vec![comparison("asks", HarnessId::ClaudeCode, 1)];
        first.took = Some(RunTook {
            duration_ms: 540_000,
            tokens: 130_400,
        });
        // 20 measured tasks of a minute and 20k tokens each: enough for one figure.
        let stats = TrialStats {
            rows: vec![engine::eval_estimate::TrialStatsRow {
                resource_id: first.resource_id.clone(),
                harness: HarnessId::ClaudeCode,
                model: "haiku".to_owned(),
                kind: domain::eval_suite::TrialKind::Task,
                sums: engine::eval_estimate::TrialSums {
                    trials: 20,
                    duration_ms: 20 * 60_000,
                    token_trials: 20,
                    tokens: 20 * 20_000,
                },
            }],
        };
        let inspector = inspector(
            &first,
            3 * 60_000,
            &setup(&[(HarnessId::ClaudeCode, "haiku")]),
            &stats,
            &PageRuns::idle(),
        );
        assert_eq!(
            inspector.took,
            Some(SharedString::from("Took 9 min · 130k tokens"))
        );
        assert_eq!(
            inspector.result_label.as_deref(),
            Some("v6 · Claude Code (haiku) · Took 9 min · 130k tokens"),
            "what it ran and took, said once"
        );
        assert_eq!(
            texts(&inspector.footer),
            ["Ran 3 minutes ago. Transcripts stay on this Mac."],
            "the Run popover owns the next run's estimate"
        );
        assert_eq!(inspector.region_label.as_ref(), "frontend-design evals");
        assert_eq!(inspector.this_version.as_ref(), "This version (v6)");
        assert_eq!(inspector.baseline.as_ref(), "v5");
        assert_eq!(
            inspector.tries[0].current,
            [TryColumn {
                passed: true,
                outcome: "Passed".to_owned(),
                steps: Vec::new(),
            }]
        );
        assert_eq!(
            inspector.tile.map(|tile| tile.label),
            Some(SharedString::from("Score 92 out of 100, Great"))
        );
    }

    #[test]
    fn a_run_s_end_and_a_failed_change_read_as_notices() {
        let finished = |status, trials| {
            Ok(EvalRunFinished {
                status,
                trials,
                check: engine::eval_checks::CheckResult::NotCompared,
                subject: engine::eval_checks::RunSubject::Head,
                took: RunTook {
                    duration_ms: 1_425_000,
                    tokens: 410_000,
                },
            })
        };
        let said = |finished: &Result<EvalRunFinished, EvalRunFailure>| {
            finish_notice(finished).map(|notice| {
                (
                    notice.message.to_string(),
                    notice.detail.map(|detail| detail.to_string()),
                )
            })
        };
        let plain = |message: &str| Some((message.to_owned(), None));
        assert_eq!(
            said(&finished(EvalRunStatus::Done, 39)),
            plain("Took 24 min · 410k tokens")
        );
        assert_eq!(finish_notice(&finished(EvalRunStatus::Cancelled, 7)), None);
        assert_eq!(
            said(&Err(EvalRunFailure {
                kind: runtime::evals::EvalRunFailureKind::Plan,
                detail: "this version has no cases: add them under evals/".to_owned(),
            })),
            plain("The run couldn't start: this version has no cases: add them under evals/.")
        );
        // No harness names why each can't run.
        assert_eq!(
            said(&Err(EvalRunFailure {
                kind: runtime::evals::EvalRunFailureKind::NoHarness {
                    reasons: vec![
                        "Codex isn't installed".to_owned(),
                        "Claude Code 2.0.1 is older than 2.1.0, the oldest version it runs on"
                            .to_owned(),
                    ],
                },
                detail: "no harness here can run the cases".to_owned(),
            })),
            plain(
                "No AI harness can run this eval: Codex isn't installed, and Claude Code 2.0.1 \
                 is older than 2.1.0, the oldest version it runs on."
            )
        );
        // A run that began and then couldn't save says it stopped, not that it couldn't
        // start; the Library's own words stay under Details.
        assert_eq!(
            said(&Err(EvalRunFailure {
                kind: runtime::evals::EvalRunFailureKind::NotSaved,
                detail: "the run's results couldn't be saved: eval run 3f2 is interrupted"
                    .to_owned(),
            })),
            Some((
                "The run stopped: Kitling couldn't save its results.".to_owned(),
                Some("the run's results couldn't be saved: eval run 3f2 is interrupted".to_owned())
            ))
        );
        assert_eq!(
            said(&Err(EvalRunFailure {
                kind: runtime::evals::EvalRunFailureKind::Skill,
                detail: "evals/asks/prompt.md is empty".to_owned(),
            }))
            .map(|(message, _)| message),
            Some("Kitling can't read this eval.".to_owned())
        );
        assert_eq!(
            said(&Err(EvalRunFailure {
                kind: runtime::evals::EvalRunFailureKind::ModelRefused(
                    engine::eval_run::ModelRefusal {
                        harness: HarnessId::ClaudeCode,
                        model: "sonet".to_owned(),
                    }
                ),
                detail: "Claude Code doesn't know the model sonet".to_owned(),
            })),
            plain("Claude Code doesn't know the model “sonet”.")
        );
        assert_eq!(
            said(&Err(EvalRunFailure {
                kind: runtime::evals::EvalRunFailureKind::UpToDate,
                detail: "up to date: every case already ran on this version".to_owned(),
            })),
            plain("Up to date: every case already ran on this version.")
        );
        assert_eq!(
            change_failed(LibraryMutationSubmissionError::LibraryBusy),
            "Kitling couldn't make that change. Your Library is busy. Try again in a moment."
        );
    }

    /// Estimates round: minutes to 5 from 10 and to a quarter hour from an hour, tokens to two
    /// figures; a range whose ends round the same is one figure. "Took" says what it measured.
    #[test]
    fn estimates_round_and_took_says_what_it_measured() {
        let minutes = |low: u64, high: u64| {
            about_duration(
                Duration::from_secs(low * 60),
                Duration::from_secs(high * 60),
            )
        };
        assert_eq!(
            about_duration(Duration::from_secs(20), Duration::from_secs(29)),
            "under 1 min",
            "never \"about under 1 min\""
        );
        assert_eq!(
            about_duration(Duration::from_secs(20), Duration::from_secs(150)),
            "up to 3 min"
        );
        assert_eq!(minutes(4, 6), "about 4–6 min");
        assert_eq!(minutes(9, 14), "about 9–15 min");
        assert_eq!(minutes(10, 12), "about 10 min");
        assert_eq!(minutes(44, 66), "about 45 min–1 h");
        assert_eq!(minutes(80, 120), "about 1 h 15 min–2 h");
        assert_eq!(token_range(466_000, 699_000), "470k–700k");
        assert_eq!(token_range(18_400, 18_400), "18k");
        assert_eq!(token_range(1_234_567, 1_851_000), "1.2M–1.9M");
        assert_eq!(
            took(RunTook {
                duration_ms: 42_000,
                tokens: 18_400,
            }),
            "Took 42 s · 18.4k tokens"
        );
        assert_eq!(
            took(RunTook {
                duration_ms: 3_900_000,
                tokens: 1_250_000,
            }),
            "Took 1 h 5 min · 1.3M tokens"
        );
    }

    /// A model with no measured trials is estimated from another model of its harness, and says
    /// so.
    #[test]
    fn an_unmeasured_model_names_the_model_it_was_estimated_from() {
        let card = card(summary(Some(86), None, Vec::new()), false);
        let stats = TrialStats {
            rows: vec![engine::eval_estimate::TrialStatsRow {
                resource_id: card.resource_id.clone(),
                harness: HarnessId::ClaudeCode,
                model: "opus".to_owned(),
                kind: domain::eval_suite::TrialKind::Task,
                sums: engine::eval_estimate::TrialSums {
                    trials: 4,
                    duration_ms: 4 * 90_000,
                    token_trials: 4,
                    tokens: 4 * 25_000,
                },
            }],
        };
        let popover = run_popover::run_popover(
            &card,
            &run_popover::RunChoices::opening(&card, &[HarnessId::ClaudeCode]),
            &setup(&[(HarnessId::ClaudeCode, "sonnet")]),
            &stats,
            None,
        );
        assert_eq!(
            popover.estimate.as_deref(),
            Some("About 10–20 min · about 200k–300k tokens")
        );
        assert!(
            popover
                .notes
                .iter()
                .any(|note| note == "No trials on sonnet yet: estimated from opus."),
            "{:?}",
            popover.notes
        );
    }

    /// A run an agent started says so, with its spend, below where it ran; the person's own
    /// runs name no one.
    #[test]
    fn a_run_an_agent_started_names_the_agent_and_its_spend() {
        assert_eq!(started_by("agent:claude-code"), "Started by Claude");
        assert_eq!(started_by("agent:codex-mcp-client"), "Started by Codex");
        assert_eq!(
            started_by_line("agent:claude-code", 412_300),
            "Started by Claude · 412k tokens."
        );
        let mut card = card(summary(Some(86), None, Vec::new()), true);
        let claude = setup(&[(HarnessId::ClaudeCode, "haiku")]);
        let own = footer(&card, 60_000, &claude);
        assert!(own.iter().all(|line| !line.text.contains("Started by")));
        card.started_by_agent = Some(("agent:claude-code".to_owned(), 1_250_000));
        let lines = footer(&card, 60_000, &claude);
        assert_eq!(lines.len(), own.len() + 1);
        assert_eq!(lines[1].text.as_ref(), "Started by Claude · 1.3M tokens.");
    }

    /// A queued run reads in its row and inspector with a way out of the queue (E5).
    #[test]
    fn a_queued_run_reads_when_it_starts_and_can_be_cancelled() {
        use chrono::Offset as _;
        let queued_card = card(summary(Some(86), None, Vec::new()), true);
        let queued = [(
            queued_card.resource_id.clone(),
            Some(Duration::from_mins(6)),
        )];
        let runs = PageRuns {
            current: None,
            queued: &queued,
            checks_stopped: &NO_CHECK_STOPPED,
            zone: chrono::Utc.fix(),
        };
        let inspector = inspector(
            &queued_card,
            0,
            &RunSetup::default(),
            &TrialStats::default(),
            &runs,
        );
        assert_eq!(
            inspector.queued,
            Some(QueuedLine {
                line: "Queued · starts in about 6 min".into(),
                cancel: "Cancel".into(),
                cancel_label: format!("Cancel the queued run of {}", queued_card.name).into(),
            })
        );
    }

    /// Turning an automatic run on asks once what each run does and costs (E11): a quick check
    /// of the cases the version in use passed every time, on the setup's models.
    #[test]
    fn turning_an_automatic_run_on_says_what_each_run_does_and_costs() {
        let mut tested = card(summary(Some(86), None, Vec::new()), true);
        tested.head_regression_cases = tested.cases.iter().map(|case| case.id.clone()).collect();
        let claude = setup(&[(HarnessId::ClaudeCode, "sonnet")]);
        let stats = TrialStats::default();
        let on_save = automatic_run_ask(&tested, CheckKind::OnSave, &claude, &stats);
        assert_eq!(on_save.title, "Run after each save");
        assert_eq!(
            on_save.does,
            "Runs the cases v6 passed every time, as a quick check in Claude Code, sonnet."
        );
        assert_eq!(on_save.costs.as_deref(), Some(AUTOMATIC_RUN_COSTS));
        let before = automatic_run_ask(&tested, CheckKind::BeforeUpdate, &claude, &stats);
        assert_eq!(before.title, "Run before updates apply");
        assert_eq!(
            before.does,
            "Runs the cases v6 passed every time on each incoming update, as a quick check in \
             Claude Code, sonnet."
        );
        tested.head_regression_cases.clear();
        assert_eq!(
            automatic_run_ask(&tested, CheckKind::OnSave, &claude, &stats).does,
            "Runs every case, as a quick check in Claude Code, sonnet."
        );
        assert_eq!(TURN_ON, "Turn on");
    }

    /// What [`automatic_run_ask`] estimates for [`card`]'s two cases with no trials timed yet.
    const AUTOMATIC_RUN_COSTS: &str = "About 5 min and 75k tokens each time";

    /// A run Kitling starts on its own says which version it checks: the save's (the head), or
    /// the update's (the next one); the person's runs say Running.
    #[gpui::test]
    fn an_automatic_run_says_which_version_it_checks(cx: &mut gpui::TestAppContext) {
        use crate::routes::evals::run_strip::tests::{live_run, shown};
        use domain::eval_run::EvalTrigger;
        let tested = card(summary(Some(86), None, Vec::new()), true);
        let checked = |trigger, cx: &mut gpui::TestAppContext| {
            let runs = shown(&tested, live_run(false), trigger, cx);
            runs.read_with(cx, |runs, _| {
                let run = runs.current().unwrap_or_else(|| panic!("a run is shown"));
                let version = checked_version(&tested, run);
                (
                    version,
                    crate::routes::evals::run_strip::running_row(
                        run,
                        version,
                        4 * 60_000,
                        chrono::FixedOffset::east_opt(0).unwrap_or_else(|| panic!("UTC")),
                    ),
                )
            })
        };
        assert_eq!(
            checked(EvalTrigger::OnSave, cx),
            (Some(6), "Checking v6 · 4 min left".to_owned())
        );
        assert_eq!(
            checked(EvalTrigger::BeforeUpdate, cx),
            (Some(7), "Checking v7 · 4 min left".to_owned())
        );
        assert_eq!(
            checked(EvalTrigger::Manual, cx),
            (None, "Running · 4 min left".to_owned())
        );
    }

    /// A before-update check that held its update says so in its one notification (E12).
    #[test]
    fn a_held_update_notifies_that_it_didnt_apply() {
        let mut held = card(summary(Some(86), None, Vec::new()), true);
        held.update_waiting = Some(engine::upstream::PauseReason::Regressed);
        held.update_check_failing = Some(2);
        assert_eq!(
            finish_notification(&held),
            (
                "frontend-design: the update didn't apply".to_owned(),
                "v7 fails 2 cases v6 passed.".to_owned()
            )
        );
        held.update_waiting = Some(engine::upstream::PauseReason::TooClose);
        let (title, body) = finish_notification(&held);
        assert_eq!(title, "frontend-design: the update didn't apply");
        assert!(body.starts_with("Too close to call. "), "{body}");
    }
}
