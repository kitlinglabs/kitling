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
use engine::eval_checks::finish_run;
use engine::eval_estimate::TrialStats;
use engine::eval_overview::{
    EvalOverview, EvalSkillCard, LatestRunState, RunTook, TryComparison, TryView,
};
use engine::eval_scoring::{
    IMPACT_WEIGHT, MAX_IDLE_TOKENS, MAX_SKILL_LINES, QUALITY_WEIGHT, QualityCheck, SCORE_BAND_GOOD,
    SCORE_BAND_GREAT, SCORE_BAND_NEEDS_WORK, ScoreBand, SecurityLevel, Uplift,
};
use engine::eval_statistics::{CaseChange, ChangeVerdict, Interval, wilson};
use engine::eval_summary::{Rating, SummaryStatus};
use gpui::SharedString;
use runtime::evals::{EvalRunFailure, EvalRunFailureKind, EvalRunFinished, SkippedHarness};

use super::run_popover::{
    self, RunChoices, RunSetup, model_refused, more_where_results_disagree, up_to_date,
};
use super::run_strip::{self, RunningStrip};
use runtime::harness_catalog::display_name;
use runtime::outcomes::LibraryMutationError;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::Duration;

pub(super) const PAGE_TITLE: &str = "Evals";
pub(super) const NO_LIBRARY_TITLE: &str = "Choose a Library";
pub(super) const NO_LIBRARY_DESCRIPTION: &str = "Evals score the skills in your Library.";
pub(super) const CHOOSE_LIBRARY: &str = "Choose Library";
pub(super) const EMPTY_TITLE: &str = "No skills have evals yet";
/// No skill at all to add an eval to.
pub(super) const EMPTY_DESCRIPTION: &str =
    "Add a skill to your Library, then Kitling drafts an eval for it here.";
/// The empty state's line over the picker.
pub(super) const PICKER_DESCRIPTION: &str = "Pick a skill. Kitling drafts an eval from its \
     description, and you check its cases before anything runs.";
pub(super) const SEARCH_SKILLS: &str = "Search skills";
/// The picker's list's accessible name.
pub(super) const PICKER_LABEL: &str = "Skills without an eval";
pub(super) const NO_MATCHING_SKILL: &str = "No skill without an eval matches.";
/// Under the header picker: why a skill with an eval is missing from it.
pub(super) const PICKER_NOTE: &str =
    "Skills with cases aren't listed. Open one and choose Edit eval.";
pub(super) const ADD_EVAL: &str = "Add eval";
pub(super) const EDIT_EVAL: &str = "Edit eval";
pub(super) const LOADING: &str = "Reading eval results…";
pub(super) const RUN: &str = "Run eval";
pub(super) const STOP: &str = "Stop";
pub(super) const OPEN_IN_LIBRARY: &str = "Open in Library";
pub(super) const TRANSCRIPTS_NOTE: &str = "Transcripts stay on this Mac.";
pub(super) const SEE_A_TRY: &str = "See a trial";
pub(super) const CHECKS: &str = "Checks";
/// The checks sit in the inspector's footer line, so each says what it does in a few words.
pub(super) const CHECK_ON_SAVE: &str = "Run eval after each save";
pub(super) const CHECK_BEFORE_UPDATE: &str = "Run eval before updates apply";
pub(super) const USE_UPDATE_ANYWAY: &str = "Use the update anyway";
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
pub(super) const ALL_TESTS: &str = "All cases";
pub(super) const QUALITY_CHECKS_TO_FIX: &str = "Quality checks to fix";
pub(super) const QUALITY: &str = "Quality";
pub(super) const IMPACT: &str = "Impact";
pub(super) const SECURITY: &str = "Security";
pub(super) const VERSIONS: &str = "Versions";
pub(super) const COMMITTED: &str = "Committed";
pub(super) const HARNESSES: &str = "Harnesses";
/// Said instead of the band, and as the status, when the skill makes results worse.
pub(super) const MAKES_RESULTS_WORSE: &str = "Makes results worse";

/// The bands' key, which How the score works starts with.
pub(super) fn band_key() -> String {
    format!(
        "Out of 100 · {} {SCORE_BAND_GREAT}+ · {} {SCORE_BAND_GOOD}+ · {} {SCORE_BAND_NEEDS_WORK}+",
        band_word(ScoreBand::Great),
        band_word(ScoreBand::Good),
        band_word(ScoreBand::NeedsWork)
    )
}

/// How the score works, from the weights the engine uses.
pub(super) fn how_score_works() -> String {
    format!(
        "{}. Score = {IMPACT_WEIGHT}% Impact + {QUALITY_WEIGHT}% Quality. Impact is the share of \
         trials that passed, averaged over every case and harness. Quality is the share of {} file \
         checks passed. Security sits beside the score and is never averaged in. A change is \
         called worse only when a case's results differ beyond chance; otherwise it's too close \
         to call.",
        band_key(),
        QualityCheck::ALL.len()
    )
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
        SecurityLevel::None => "No flags",
        SecurityLevel::Low => "Low risk",
        SecurityLevel::Medium => "Medium risk",
        SecurityLevel::High => "High risk",
    }
}

/// "2.4× with the skill", "New ability" or "Makes results worse".
pub(super) fn uplift_words(uplift: Uplift) -> String {
    if uplift.makes_worse() {
        return MAKES_RESULTS_WORSE.to_owned();
    }
    uplift.ratio_tenths().map_or_else(
        || "New ability".to_owned(),
        |tenths| format!("{}.{}× with the skill", tenths / 10, tenths % 10),
    )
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
        QualityCheck::HasExample => "Add a short worked example or code block.",
        QualityCheck::LowIdleCost => "Shorten the name and description; they load every session.",
    }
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

/// The list's groups, in order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum EvalGroup {
    NeedsYou,
    QuickChecks,
    Tested,
    NotTested,
}

impl EvalGroup {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::NeedsYou => "Needs you",
            Self::QuickChecks => "Quick checks",
            Self::Tested => "Scored",
            Self::NotTested => "Not run yet",
        }
    }

    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::NeedsYou => "evals-group-needs-you",
            Self::QuickChecks => "evals-group-quick-checks",
            Self::Tested => "evals-group-tested",
            Self::NotTested => "evals-group-not-tested",
        }
    }
}

/// The group a skill's row sits in.
pub(super) fn group_of(card: &EvalSkillCard) -> EvalGroup {
    if card.needs_you() {
        EvalGroup::NeedsYou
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

/// A quick check's counts by kind, joined by `separator`: "Triggers 9 of 10, task 2 of 3".
fn quick_check_counts(card: &EvalSkillCard, separator: &str) -> String {
    let (mut triggers, mut task) = ((0, 0), (0, 0));
    for case in &card.summary.cases {
        let kind = card
            .cases
            .iter()
            .find(|shape| shape.id == case.case_id)
            .map(|shape| shape.kind);
        let counts = if kind == Some(TrialKind::Task) {
            &mut task
        } else {
            &mut triggers
        };
        counts.0 += case.counts.passes();
        counts.1 += case.counts.tries();
    }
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
    /// "Quick check · v3 · Claude Code, sonnet".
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
    let mut label = "Quick check".to_owned();
    if let Some((_, number)) = &card.head {
        let _ = write!(label, " · v{number}");
    }
    for ran in &card.ran_on {
        let _ = write!(label, " · {}, {}", display_name(ran.harness), ran.model);
    }
    Some(QuickCheck {
        label: label.into(),
        note: QUICK_CHECK_NOTE.into(),
        run_standard: run_popover::run_standard(card, &setup.harnesses(), setup, stats),
    })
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
        return if card.cases.is_empty() {
            format!(
                "Quality {}%. Add an eval for a score.",
                card.summary.quality_pct
            )
        } else {
            format!(
                "Quality {}%. Run the {} for a score.",
                card.summary.quality_pct,
                tests(card.cases.len())
            )
        };
    }
    // The tile beside it shows the score and band; the headline says why.
    let changes = card.summary.change_counts();
    let baseline = baseline_label(card);
    match card.summary.comparison.verdict() {
        Some(ChangeVerdict::Worse) => {
            format!("{} got worse than in {baseline}.", tests(changes.worse))
        }
        Some(ChangeVerdict::Better) => {
            format!("{} got better than in {baseline}.", tests(changes.better))
        }
        Some(ChangeVerdict::Tradeoff(cost)) => format!(
            "Scores {} {}, and uses {}% {} tokens per task.",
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
            format!("Results moved since {baseline}, but not beyond chance. Run more to be sure.")
        }
        Some(ChangeVerdict::Same) => "Every case passed as often as before.".to_owned(),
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

fn tests(count: usize) -> String {
    if count == 1 {
        "1 case".to_owned()
    } else {
        format!("{count} cases")
    }
}

/// The Quality row's value.
pub(super) fn quality_value(card: &EvalSkillCard) -> String {
    // No facts (the files don't make a skill) is not all passing. Facts read from the skill's
    // files stay true while only its eval can't be read.
    if card.quality.is_empty() {
        return "Not measured".to_owned();
    }
    let failed = card.quality.iter().filter(|result| !result.passed).count();
    match failed {
        0 => format!("{}%, every check passes", card.summary.quality_pct),
        // The checks to fix are listed by name right below, so the row gives only the share.
        _ => format!("{}%", card.summary.quality_pct),
    }
}

/// The Impact row's value: the share, and uplift when the no-skill arm ran.
pub(super) fn impact_value(card: &EvalSkillCard) -> Option<String> {
    let impact = card.summary.scored?.impact_pct;
    Some(card.summary.uplift.map_or_else(
        || format!("{impact}% of trials passed"),
        |uplift| format!("{impact}% · {}", uplift_words(uplift)),
    ))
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

/// The Versions row's value: each scored version, oldest first ("v5 97 · v6 86").
pub(super) fn versions_value(card: &EvalSkillCard) -> Option<String> {
    // One version's score is the tile's; the row only adds a trend.
    if card.history.len() < 2 {
        return None;
    }
    Some(
        card.history
            .iter()
            .map(|(version, score)| format!("v{version} {score}"))
            .collect::<Vec<_>>()
            .join(" · "),
    )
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

/// One test's row under Tests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TestRow {
    pub(super) name: String,
    pub(super) harness: HarnessId,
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
            let name = case_name(&case.case_id);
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
            let summary = change
                .as_ref()
                .map_or_else(|| result.clone(), |change| format!("{result} · {change}"));
            TestRow {
                label: format!("{name}, {summary}, {detail}"),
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

/// Where and on what the latest run ran, with its age: "Claude Code 2.1.330 · haiku".
pub(super) fn ran_on(card: &EvalSkillCard, now_ms: i64) -> Option<String> {
    let ran_at = card.ran_at_ms?;
    let harnesses = card
        .ran_on
        .iter()
        .map(|ran| {
            format!(
                "{} {} · {}",
                display_name(ran.harness),
                ran.version,
                ran.model
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "Ran on {harnesses}, {}.",
        ago(ran_at, now_ms, AgoStyle::Words)
    ))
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

    /// A line of `parts`, read with a space between them.
    fn in_parts(parts: Vec<String>) -> Self {
        Self {
            text: parts.join(" ").into(),
            parts: parts.into_iter().map(SharedString::from).collect(),
        }
    }
}

/// The footer's lines on the next run (the one the Run popover opens with): what it runs and
/// what it takes, where it runs, and, when a harness's model has no trials yet, which model the
/// estimate came from. Only the trials that will run count; with none, it's up to date.
///
/// "Next run: 13 trials · about 10–15 min · about 480k–680k tokens.", then "In Claude Code
/// (sonnet), with v1 to compare, and up to 65 more where results disagree. Uses your own
/// logins and plan limits.", then "No trials on opus yet: estimated from sonnet."
pub(super) fn estimate(
    card: &EvalSkillCard,
    setup: &RunSetup,
    stats: &TrialStats,
) -> Vec<FooterLine> {
    let offered = setup.harnesses();
    let Some(start) = RunChoices::opening(card, &offered).start(card) else {
        return Vec::new();
    };
    let planned = run_popover::plan(card, start, setup, stats);
    if planned.is_up_to_date() {
        return vec![FooterLine::whole(up_to_date(card, &planned.start))];
    }
    let estimate = &planned.estimate;
    let mut lines = vec![FooterLine::in_parts(vec![
        format!("Next run: {} ·", trials(estimate.trials)),
        format!(
            "about {} ·",
            duration_range(estimate.duration.low, estimate.duration.high)
        ),
        format!(
            "about {} tokens.",
            token_range(estimate.tokens.low, estimate.tokens.high)
        ),
    ])];
    let names = planned
        .start
        .harnesses
        .iter()
        .map(|harness| {
            planned.models.get(harness).map_or_else(
                || display_name(*harness).to_owned(),
                |model| format!("{} ({model})", display_name(*harness)),
            )
        })
        .collect::<Vec<_>>()
        .join(" and ");
    let compared = card
        .previous
        .as_ref()
        .filter(|_| planned.start.baseline.is_some())
        .map(|(_, number)| {
            if planned.baseline_reused() {
                format!(", with v{number} to compare (its results reused)")
            } else {
                format!(", with v{number} to compare")
            }
        })
        .unwrap_or_default();
    let more = more_where_results_disagree(estimate.confirm_up_to)
        .map(|more| format!(", and {more}"))
        .unwrap_or_default();
    lines.push(FooterLine::whole(format!(
        "In {names}{compared}{more}. Uses your own logins and plan limits."
    )));
    if let Some(basis) = &estimate.basis {
        lines.push(FooterLine::whole(format!(
            "No trials on {} yet: estimated from {}.",
            basis.model, basis.from
        )));
    }
    lines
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
        0 => "under 1 min".to_owned(),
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

/// "10–15 min", or one figure when both ends round the same: "10 min".
pub(super) fn duration_range(low: Duration, high: Duration) -> String {
    let (low, high) = (rounded_duration(low), rounded_duration(high));
    if low == high {
        return low;
    }
    // "10 min–15 min" reads as "10–15 min" when both ends are whole minutes under an hour.
    match (low.strip_suffix(" min"), high.strip_suffix(" min")) {
        (Some(bare), Some(upper))
            if bare.parse::<u64>().is_ok() && upper.parse::<u64>().is_ok() =>
        {
            format!("{bare}–{high}")
        }
        _ => format!("{low}–{high}"),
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

/// One failing test under Why it isn't higher, with what went wrong in each harness.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FailureGroup {
    pub(super) case_id: CaseId,
    pub(super) name: String,
    pub(super) reasons: Vec<String>,
    /// The tries See a try opens: the first failing harness's tries of this test.
    pub(super) try_index: Option<usize>,
}

impl FailureGroup {
    /// The group's accessible name: the test and every reason.
    pub(super) fn label(&self) -> String {
        format!("{}: {}", self.name, self.reasons.join(" "))
    }

    /// See a trial's accessible name: "See a trial of follows conventional commits".
    pub(super) fn see_a_try_label(&self) -> String {
        format!("{SEE_A_TRY} of {}", self.name)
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
                    name: case_name(&failure.case_id),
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
        .map(|first| first.to_uppercase().chain(characters).collect())
        .unwrap_or_default();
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

/// The try viewer's title: "follows conventional commits · Codex".
pub(super) fn try_title(comparison: &TryComparison) -> String {
    format!(
        "{} · {}",
        case_name(&comparison.case_id),
        display_name(comparison.harness)
    )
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

/// One step of a try, as a line: what kind, then what.
pub(super) fn step_line(step: &engine::eval_trial::TryStep) -> String {
    match step.kind {
        TryStepKind::SkillLoaded => format!("Loaded the skill {}", step.text),
        TryStepKind::Read => format!("Read {}", step.text),
        TryStepKind::Command => match step.exit_code {
            Some(0) | None => format!("Ran {}", step.text),
            Some(code) => format!("Ran {} (exit {code})", step.text),
        },
        TryStepKind::FileChanged => format!("Changed {}", step.text),
        TryStepKind::Reply => format!("Said \u{201c}{}\u{201d}", step.text),
        TryStepKind::Error => format!("Error: {}", step.text),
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

/// The Compare with menu's label: the baseline the inspector compares with.
pub(super) fn compare_label(card: &EvalSkillCard) -> Option<String> {
    let (_, number) = card.previous.as_ref()?;
    Some(format!("Compare with v{number}"))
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
                .map(|(_, score)| format!(" · {score}"))
                .unwrap_or_default();
            (revision_id.clone(), format!("v{number}{score}"))
        })
        .collect()
}

/// Results committed to the skill's repository, each on its own line, never blended in.
pub(super) fn repository_lines(card: &EvalSkillCard) -> Vec<String> {
    card.repository
        .iter()
        .map(|result| {
            let score = result
                .score
                .map(|score| format!(": {score}"))
                .unwrap_or_default();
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
            .map(|counts| counts.map(result_words).unwrap_or_default())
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
/// over "Standard on v6. Took 9 min.".
pub(super) fn finish_notification(card: &EvalSkillCard) -> (String, String) {
    let on = card
        .head
        .as_ref()
        .map(|(_, number)| format!(" on v{number}"))
        .unwrap_or_default();
    let took = card
        .took
        .map(|run_took| format!(" Took {}.", took_time(run_took)))
        .unwrap_or_default();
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

/// A finished run's notice, until the next run starts: what a finished run took ("Took 9 min ·
/// 130k tokens") or why it couldn't run. A stopped run has none: its card's stopped state says
/// how far it got.
pub(super) fn finish_notice(finished: &Result<EvalRunFinished, EvalRunFailure>) -> Option<String> {
    match finished {
        Ok(EvalRunFinished {
            status: EvalRunStatus::Done,
            took: run_took,
            ..
        }) => Some(took(*run_took)),
        // A run's end is never `Running` or `Interrupted` (storage refuses them); were one
        // reported, it stopped like a cancelled run.
        Ok(EvalRunFinished {
            status: EvalRunStatus::Cancelled | EvalRunStatus::Interrupted | EvalRunStatus::Running,
            ..
        }) => None,
        Ok(EvalRunFinished {
            status: EvalRunStatus::Failed,
            ..
        }) => Some("No trial could finish. See why below.".to_owned()),
        // The run strip offers Change model beside it.
        Err(EvalRunFailure {
            kind: EvalRunFailureKind::ModelRefused(refusal),
            ..
        }) => Some(model_refused(refusal)),
        // The page read before the last results landed: say so, not that it failed.
        Err(EvalRunFailure {
            kind: EvalRunFailureKind::UpToDate,
            ..
        }) => Some("Up to date: every case already ran on this version.".to_owned()),
        Err(error) => Some(format!("The run couldn't start: {error}.")),
    }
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
    pub(super) title: String,
    pub(super) message: String,
    pub(super) actions: Vec<CalloutAction>,
    /// The reader's raw text, behind a Details disclosure.
    pub(super) details: Option<String>,
}

/// A callout's button.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum CalloutAction {
    UseUpdateAnyway,
    /// "Go back to v5".
    GoBack(String),
    /// "Keep v6".
    Keep(String),
}

impl CalloutAction {
    pub(super) fn label(&self) -> &str {
        match self {
            Self::UseUpdateAnyway => USE_UPDATE_ANYWAY,
            Self::GoBack(label) | Self::Keep(label) => label,
        }
    }
}

/// The callout for a skill that needs the person, in the order [`EvalSkillCard::needs_you`]
/// weighs it: tests that can't be read, an update held as worse, then a version found worse.
/// A run that couldn't finish has none: the headline says so and the reasons follow.
pub(super) fn callout(card: &EvalSkillCard) -> Option<Callout> {
    if !card.needs_you() {
        return None;
    }
    if let Some(error) = &card.suite_error {
        return Some(Callout {
            title: "Fix the eval".to_owned(),
            message: format!("{} Open the skill to fix its evals/ folder.", error.message),
            actions: Vec::new(),
            details: Some(error.detail.clone()),
        });
    }
    if card.update_waiting == Some(engine::upstream::PauseReason::Regressed) {
        return Some(Callout {
            title: "The update would be worse".to_owned(),
            message: "A case this version passes every time failed with the update, so it waits."
                .to_owned(),
            actions: vec![CalloutAction::UseUpdateAnyway],
            details: None,
        });
    }
    card.summary.scored?;
    Some(Callout {
        title: "Did this change make it worse?".to_owned(),
        message: format!(
            "Compare the failing cases below with {}, then go back to it or keep this version.",
            baseline_label(card)
        ),
        actions: go_back_and_keep(card)
            .map(|(back, keep)| vec![CalloutAction::GoBack(back), CalloutAction::Keep(keep)])
            .unwrap_or_default(),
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
    /// Its status while a run of it goes ("Running · 4 min left"), drawn with a spinner.
    pub(super) running: Option<SharedString>,
}

/// One group of the list, with its heading ("Needs you · 2").
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RowGroup {
    pub(super) group: EvalGroup,
    pub(super) title: SharedString,
    pub(super) rows: Vec<EvalRow>,
}

/// The inspector's label/value rows under the headline.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Breakdown {
    pub(super) quality: String,
    pub(super) impact: Option<String>,
    pub(super) security: &'static str,
    pub(super) security_kind: StatusKind,
    pub(super) versions: Option<String>,
    pub(super) compare: Option<Compare>,
    pub(super) committed: Vec<String>,
    pub(super) harnesses: Vec<HarnessId>,
}

/// Compare with: its label and the earlier versions it offers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Compare {
    pub(super) label: SharedString,
    pub(super) options: Rc<[(RevisionId, SharedString)]>,
}

/// Every test, behind its disclosure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Tests {
    /// "All cases": the headline above already gives the answer, and each row its own.
    pub(super) toggle: SharedString,
    pub(super) rows: Vec<TestRow>,
    /// A harness mark says something only when more than one harness ran.
    pub(super) marks: bool,
}

/// One column of the try viewer: a version's try.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TryColumn {
    pub(super) passed: bool,
    pub(super) outcome: String,
    pub(super) steps: Vec<String>,
}

/// A failing test's tries, as the try viewer shows them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TryModel {
    pub(super) title: SharedString,
    pub(super) prompt: Option<SharedString>,
    pub(super) current: Vec<TryColumn>,
    pub(super) baseline: Vec<TryColumn>,
}

pub(super) fn try_column(view: &TryView) -> TryColumn {
    TryColumn {
        passed: view.outcome == TrialOutcome::Pass,
        outcome: try_outcome(&view.outcome),
        steps: view.steps.iter().map(step_line).collect(),
    }
}

/// Which of the skill's checks are on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Checks {
    pub(super) on_save: bool,
    pub(super) before_update: bool,
    /// Whether they can be changed: not while the eval they run can't be read.
    pub(super) enabled: bool,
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
    pub(super) callout: Option<Callout>,
    pub(super) breakdown: Breakdown,
    /// "Why it isn't higher" or "Why it couldn't finish", and the failing tests.
    pub(super) failures: Option<(&'static str, Vec<FailureGroup>)>,
    /// Offered only when the harnesses disagree on a test.
    pub(super) grid: Option<HarnessGrid>,
    pub(super) tests: Option<Tests>,
    /// Each failed Quality check and how to fix it.
    pub(super) quality_fixes: Vec<(String, &'static str)>,
    pub(super) checks: Checks,
    /// What the latest run of this version took, under the result: "Took 9 min · 130k tokens".
    pub(super) took: Option<SharedString>,
    /// The result ran on another harness version or model than a run would now: the line and
    /// its Run again button ("Run again · about 10 min", which opens the Run popover).
    pub(super) stale: Option<(SharedString, SharedString)>,
    /// The run strip while its newest run stopped short.
    pub(super) stopped: Option<StoppedStrip>,
    /// The run strip while the person's run of it goes; `None` otherwise (an agent's run shows
    /// its progress line).
    pub(super) running: Option<RunningStrip>,
    /// "Last result · v2, 3 days ago" over the previous result, dimmed while a run goes.
    pub(super) last_result: Option<SharedString>,
    /// While a run of it waits behind another: "Queued · starts in about 6 min" and Cancel.
    pub(super) queued: Option<QueuedLine>,
    /// A quick check's label, note and Run standard; `None` for any other result.
    pub(super) quick: Option<QuickCheck>,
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
}

/// The picker's rows whose name holds `query`, ignoring case; every row for a blank query.
pub(super) fn matching_rows<'a>(rows: &'a [PickerRow], query: &str) -> Vec<&'a PickerRow> {
    let query = query.trim().to_lowercase();
    rows.iter()
        .filter(|row| query.is_empty() || row.name.to_lowercase().contains(&query))
        .collect()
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
    pub(super) zone: chrono::FixedOffset,
}

impl PageRuns<'_> {
    /// No run in flight or queued.
    #[cfg(test)]
    pub(super) fn idle() -> Self {
        use chrono::Offset as _;
        PageRuns {
            current: None,
            queued: &[],
            zone: chrono::Utc.fix(),
        }
    }

    /// How long until the queued run of `resource_id` starts; the outer `None` when none waits.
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
    /// The skills with no eval, by name; shared, so the header's popover takes them uncopied.
    pub(super) picker: std::rc::Rc<[PickerRow]>,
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
/// left", "Queued · starts in about 6 min").
fn row(card: &EvalSkillCard, running: Option<&str>) -> EvalRow {
    EvalRow {
        resource_id: card.resource_id.clone(),
        name: card.name.clone().into(),
        status: row_status(card).into(),
        kind: status_kind(card),
        label: running.map_or_else(
            || row_label(card).into(),
            |running| format!("{}, {running}", card.name).into(),
        ),
        tile: score_tile_model(card),
        running: running.map(|running| running.to_owned().into()),
    }
}

/// The list's groups in order, each sorted by name, empty groups left out; the skill `runs`
/// has in flight or queued says so as of `now_ms`.
fn row_groups(overview: &EvalOverview, runs: &PageRuns<'_>, now_ms: i64) -> Vec<RowGroup> {
    let running = runs.current.map(|run| {
        (
            &run.resource_id,
            run_strip::running_row(run, now_ms, runs.zone),
        )
    });
    let row_of = |card: &EvalSkillCard| {
        let status = running
            .as_ref()
            .filter(|(resource_id, _)| **resource_id == card.resource_id)
            .map(|(_, status)| status.clone())
            .or_else(|| runs.starts_in(&card.resource_id).map(run_strip::queued_row));
        row(card, status.as_deref())
    };
    let mut cards: Vec<(EvalGroup, String, &EvalSkillCard)> = overview
        .skills
        .iter()
        .map(|card| (group_of(card), card.name.to_lowercase(), card))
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

/// The footer's lines: where and when it last ran (and which agent ran it, with its spend),
/// and what the next run on `setup`'s harnesses takes, from `stats`.
fn footer(
    card: &EvalSkillCard,
    now_ms: i64,
    setup: &RunSetup,
    stats: &TrialStats,
) -> Vec<FooterLine> {
    let mut lines = Vec::new();
    if let Some(ran) = ran_on(card, now_ms) {
        lines.push(FooterLine::whole(format!("{ran} {TRANSCRIPTS_NOTE}")));
    }
    if let Some((actor, tokens)) = &card.started_by_agent {
        lines.push(FooterLine::whole(started_by_line(actor, *tokens)));
    }
    lines.extend(estimate(card, setup, stats));
    lines
}

fn breakdown(card: &EvalSkillCard) -> Breakdown {
    Breakdown {
        quality: quality_value(card),
        // A stopped run's partial pass rate isn't a result: its strip's counts say "so far".
        impact: impact_value(card).filter(|_| stopped_run(card).is_none()),
        security: security_value(card),
        security_kind: security_kind(card.summary.security),
        versions: versions_value(card),
        compare: compare_label(card).map(|label| Compare {
            label: label.into(),
            options: compare_options(card)
                .into_iter()
                .map(|(revision, label)| (revision, label.into()))
                .collect(),
        }),
        committed: repository_lines(card),
        harnesses: card.ran_on.iter().map(|ran| ran.harness).collect(),
    }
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
            title: try_title(comparison).into(),
            prompt: comparison.prompt.clone().map(SharedString::from),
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
    let failures = failure_groups(card);
    let failures = (!failures.is_empty()).then(|| {
        let heading = if is_quick_check(card) {
            "What failed"
        } else if card.summary.scored.is_some() {
            "Why it isn't higher"
        } else {
            "Why it couldn't finish"
        };
        (heading, failures)
    });
    let rows = test_rows(card);
    let tests = (!rows.is_empty()).then(|| Tests {
        toggle: ALL_TESTS.into(),
        rows,
        marks: card.ran_on.len() > 1,
    });
    Inspector {
        resource_id: card.resource_id.clone(),
        name: card.name.clone().into(),
        region_label: format!("{} evals", card.name).into(),
        has_tests: !card.cases.is_empty(),
        runnable: !card.cases.is_empty() && card.head.is_some(),
        sheet_action: sheet_action(card),
        tile: score_tile_model(card),
        // A quick check's label and note say what the status would.
        status: (stopped_run(card).is_none() && !is_quick_check(card)).then(|| status(card).into()),
        quick: quick_check(card, setup, stats),
        kind: status_kind(card),
        headline: headline(card).into(),
        callout: callout(card),
        breakdown: breakdown(card),
        failures,
        grid: harness_grid(card).filter(|grid| grid.disagree),
        tests,
        quality_fixes: failed_checks(card)
            .into_iter()
            .map(|(_, label, hint)| (label, hint))
            .collect(),
        checks: Checks {
            on_save: card.checks.on_save.is_on(),
            before_update: card.checks.before_update.is_on(),
            enabled: card.suite_error.is_none(),
        },
        // A stopped run took nothing yet: its strip says how far it got.
        took: card
            .took
            .filter(|_| stopped_run(card).is_none())
            .map(|run_took| took(run_took).into()),
        stopped: stopped_strip(card),
        running,
        last_result: run
            .and_then(|_| run_strip::last_result(card, now_ms))
            .map(SharedString::from),
        queued,
        stale: run_popover::stale(card, &setup.harnesses(), setup, stats),
        footer: footer(card, now_ms, setup, stats),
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
    let mut picker: Vec<PickerRow> = overview
        .untested
        .iter()
        .filter(|skill| skill.head.is_some())
        .map(|skill| PickerRow {
            resource_id: skill.resource_id.clone(),
            name: skill.name.clone().into(),
        })
        // A listed skill whose version has no cases takes an eval too, as its page offers.
        .chain(
            overview
                .skills
                .iter()
                .filter(|card| sheet_action(card) == Some(SheetAction::Add))
                .map(|card| PickerRow {
                    resource_id: card.resource_id.clone(),
                    name: card.name.clone().into(),
                }),
        )
        .collect();
    picker.sort_by_cached_key(|row| row.name.to_lowercase());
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
            parallelism: engine::eval_estimate::Parallelism::ONE_PER_HARNESS,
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

    pub(in crate::routes::evals) fn summary(
        score: Option<u32>,
        verdict: Option<ChangeVerdict>,
        cases: Vec<CaseSummary>,
    ) -> EvalSummary {
        EvalSummary {
            quality_pct: 90,
            security: SecurityLevel::None,
            scored: score.map(|score| Scored {
                impact_pct: 87,
                score,
            }),
            quick_check: false,
            uplift: None,
            baseline_score: Some(97),
            comparison: verdict.map_or(Comparison::NoBaseline, Comparison::Compared),
            cases,
            infrastructure_failures: 0,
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
                harness: HarnessId::ClaudeCode,
                version: "2.1.330".to_owned(),
                model: "haiku".to_owned(),
            }],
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
            assert_eq!(row_label(&card), "frontend-design, Stopped at 7 of 13");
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
            (shown.took, shown.tile, shown.status, shown.breakdown.impact),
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
            (
                "Quick check · v6 · Claude Code, haiku",
                "One trial per case, so this can change."
            )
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

        let mut triggers_only = card.clone();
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
                reasons: vec![
                    "The skill didn't load. It wrote four lines.".to_owned(),
                    "Couldn't finish: the harness isn't logged in.".to_owned(),
                ],
                try_index: None,
            }]
        );
        assert_eq!(
            failure_groups(&card)[0].see_a_try_label(),
            "See a trial of asks for a haiku"
        );
        card.ran_on.push(EvalRanOn {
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
        assert_eq!(headline(&worse), "1 case got worse than in v5.");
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
        assert_eq!(versions_value(&worse).as_deref(), Some("v5 97 · v6 86"));
        assert_eq!(quality_value(&worse), "90%");
    }

    #[test]
    fn untested_skills_say_their_next_step() {
        let mut untested = card(summary(None, None, Vec::new()), false);
        assert_eq!(status(&untested), "2 cases to run");
        assert_eq!(group_of(&untested), EvalGroup::NotTested);
        assert_eq!(
            headline(&untested),
            "Quality 90%. Run the 2 cases for a score."
        );
        assert_eq!(
            texts(&estimate(
                &untested,
                &setup(&[
                    (HarnessId::ClaudeCode, "sonnet"),
                    (HarnessId::Codex, "gpt-5")
                ]),
                &TrialStats::default()
            )),
            [
                "Next run: 16 trials · about 15–25 min · about 480k–720k tokens.",
                "In Claude Code (sonnet) and Codex (gpt-5), and up to 8 more where results \
                 disagree. Uses your own logins and plan limits.",
            ],
            "2 tasks, with and without the skill, 2 trials each (a third where they disagree), \
             in both harnesses, at the defaults"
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
        assert_eq!(headline(&untested), "Quality 90%. Add an eval for a score.");
        assert_eq!(
            estimate(
                &untested,
                &setup(&[(HarnessId::ClaudeCode, "sonnet")]),
                &TrialStats::default()
            ),
            Vec::new()
        );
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
        assert_eq!(
            ran_on(&first, 3 * 60_000).as_deref(),
            Some("Ran on Claude Code 2.1.330 · haiku, 3 minutes ago.")
        );
        assert_eq!(headline(&first), "1 of 1 case passed every time.");
        assert_eq!(versions_value(&first).as_deref(), Some("v5 97 · v6 86"));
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
        assert_eq!(compare_label(&worse).as_deref(), Some("Compare with v5"));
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
            band_key(),
            "Out of 100 · Great 90+ · Good 75+ · Needs work 50+"
        );
        assert_eq!(
            how_score_works(),
            "Out of 100 · Great 90+ · Good 75+ · Needs work 50+. Score = 70% Impact + 30% \
             Quality. Impact is the share of trials that passed, averaged over every case and \
             harness. Quality is the share of 10 file checks \
             passed. Security sits beside the score and is never averaged in. A change is called \
             worse only when a case's results differ beyond chance; otherwise it's too close to \
             call."
        );
        assert_eq!(
            check_label(QualityCheck::ShortEnough),
            "SKILL.md is under 500 lines"
        );
        assert_eq!(
            check_label(QualityCheck::LowIdleCost),
            "Idle cost is under 150 tokens"
        );
        assert_eq!(uplift_words(Uplift::of(96, 40)), "2.4× with the skill");
        assert_eq!(uplift_words(Uplift::of(67, 33)), "2.0× with the skill");
        assert_eq!(uplift_words(Uplift::of(80, 0)), "New ability");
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
            "Ran npm test (exit 1)"
        );
        assert_eq!(
            step_line(&step(TryStepKind::Reply, "Done.", None)),
            "Said \u{201c}Done.\u{201d}"
        );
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
        let callout_of = |card: &EvalSkillCard| {
            callout(card).map(|callout| {
                let labels: Vec<String> = callout
                    .actions
                    .iter()
                    .map(|action| action.label().to_owned())
                    .collect();
                (callout.title, labels)
            })
        };
        assert_eq!(
            callout_of(&worse),
            Some((
                "Did this change make it worse?".to_owned(),
                vec!["Go back to v5".to_owned(), "Keep v6".to_owned()]
            ))
        );
        let mut held = worse.clone();
        held.update_waiting = Some(engine::upstream::PauseReason::Regressed);
        assert_eq!(
            callout_of(&held),
            Some((
                "The update would be worse".to_owned(),
                vec![USE_UPDATE_ANYWAY.to_owned()]
            ))
        );
        let mut unreadable = held;
        unreadable.suite_error = Some(unreadable_suite());
        assert_eq!(
            callout(&unreadable).map(|callout| (callout.title, callout.message, callout.details)),
            Some((
                "Fix the eval".to_owned(),
                "The tests under evals/ can't be read. Open the skill to fix its evals/ folder."
                    .to_owned(),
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
            "90%",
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

    /// While the eval can't be read its checks can't run, so they show but can't be turned on
    /// or off; Quality, read from the skill's files, still shows. In a skill from a source the
    /// eval is the source's own format: a quiet "Not a Kitling eval", nothing to fix.
    #[test]
    fn an_unreadable_eval_disables_its_checks() {
        let readable = card(summary(Some(86), None, Vec::new()), true);
        let (none, stats) = (RunSetup::default(), TrialStats::default());
        let idle = PageRuns::idle();
        assert!(inspector(&readable, 0, &none, &stats, &idle).checks.enabled);
        let mut unreadable = readable;
        unreadable.suite_error = Some(unreadable_suite());
        assert!(
            !inspector(&unreadable, 0, &none, &stats, &idle)
                .checks
                .enabled
        );
        assert_eq!(quality_value(&unreadable), "90%");
        assert_eq!(status(&unreadable), "Eval can't be read");
        let mut sourced = unreadable;
        sourced.from_source = true;
        assert!(!inspector(&sourced, 0, &none, &stats, &idle).checks.enabled);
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
                })
                .collect(),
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
        let picker: Vec<&str> = page.picker.iter().map(|row| row.name.as_ref()).collect();
        assert_eq!(
            picker,
            ["Docx", "pdf", "seo-audit", "zeta"],
            "by name, ignoring case; a listed skill whose version has no cases is offered too; a \
             skill with no version has nothing to build on"
        );
        let matched = |query: &str| -> Vec<String> {
            matching_rows(&page.picker, query)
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
            texts(&inspector.footer),
            [
                "Ran on Claude Code 2.1.330 · haiku, 3 minutes ago. Transcripts stay on this Mac.",
                "Next run: 12 trials · about 10 min · about 240k tokens.",
                "In Claude Code (haiku), with v5 to compare, and up to 36 more where results \
                 disagree. Uses your own logins and plan limits.",
            ]
        );
        assert_eq!(inspector.region_label.as_ref(), "frontend-design evals");
        assert_eq!(inspector.this_version.as_ref(), "This version (v6)");
        assert_eq!(inspector.baseline.as_ref(), "v5");
        assert_eq!(
            inspector.tests.map(|tests| tests.toggle),
            Some(SharedString::from("All cases"))
        );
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
        assert_eq!(
            finish_notice(&finished(EvalRunStatus::Done, 39)).as_deref(),
            Some("Took 24 min · 410k tokens")
        );
        assert_eq!(finish_notice(&finished(EvalRunStatus::Cancelled, 7)), None);
        assert_eq!(
            finish_notice(&Err(EvalRunFailure {
                kind: runtime::evals::EvalRunFailureKind::Plan,
                detail: "no harness can run".to_owned(),
            }))
            .as_deref(),
            Some("The run couldn't start: no harness can run.")
        );
        assert_eq!(
            finish_notice(&Err(EvalRunFailure {
                kind: runtime::evals::EvalRunFailureKind::ModelRefused(
                    engine::eval_run::ModelRefusal {
                        harness: HarnessId::ClaudeCode,
                        model: "sonet".to_owned(),
                    }
                ),
                detail: "Claude Code doesn't know the model sonet".to_owned(),
            }))
            .as_deref(),
            Some("Claude Code doesn't know the model “sonet”.")
        );
        assert_eq!(
            finish_notice(&Err(EvalRunFailure {
                kind: runtime::evals::EvalRunFailureKind::UpToDate,
                detail: "up to date: every case already ran on this version".to_owned(),
            }))
            .as_deref(),
            Some("Up to date: every case already ran on this version.")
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
            duration_range(
                Duration::from_secs(low * 60),
                Duration::from_secs(high * 60),
            )
        };
        assert_eq!(
            duration_range(Duration::from_secs(20), Duration::from_secs(29)),
            "under 1 min"
        );
        assert_eq!(minutes(4, 6), "4–6 min");
        assert_eq!(minutes(9, 14), "9–15 min");
        assert_eq!(minutes(10, 12), "10 min");
        assert_eq!(minutes(44, 66), "45 min–1 h");
        assert_eq!(minutes(80, 120), "1 h 15 min–2 h");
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
        let lines = estimate(&card, &setup(&[(HarnessId::ClaudeCode, "sonnet")]), &stats);
        assert_eq!(
            texts(&lines),
            [
                "Next run: 8 trials · about 10–20 min · about 200k–300k tokens.",
                "In Claude Code (sonnet), and up to 4 more where results disagree. Uses your \
                 own logins and plan limits.",
                "No trials on sonnet yet: estimated from opus.",
            ]
        );
        assert_eq!(
            lines[0].parts,
            [
                "Next run: 8 trials ·",
                "about 10–20 min ·",
                "about 200k–300k tokens."
            ],
            "a narrow footer wraps between the figures, never inside a range"
        );
        assert_eq!(lines[1].parts, [lines[1].text.clone()]);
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
        let (claude, stats) = (
            setup(&[(HarnessId::ClaudeCode, "haiku")]),
            TrialStats::default(),
        );
        let own = footer(&card, 60_000, &claude, &stats);
        assert!(own.iter().all(|line| !line.text.contains("Started by")));
        card.started_by_agent = Some(("agent:claude-code".to_owned(), 1_250_000));
        let lines = footer(&card, 60_000, &claude, &stats);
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
            Some(Duration::from_secs(6 * 60)),
        )];
        let runs = PageRuns {
            current: None,
            queued: &queued,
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
}
