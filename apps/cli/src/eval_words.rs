//! Every word `kitling eval` prints about a score: the engine classifies, this module words it
//! for the terminal and the JSON report.

use std::fmt::Write as _;

use domain::eval_result::CaseCounts;
use engine::eval_scoring::{
    MAX_IDLE_TOKENS, MAX_SKILL_LINES, PassRate, QualityCheck, ScoreBand, ScoreFrom, SecurityLevel,
    Uplift,
};
use engine::eval_statistics::{CaseChange, Interval, Measure, MeasureChange};
use engine::eval_summary::{MeasureSummary, Rating, SummaryStatus};

/// Said instead of the band when the skill makes results worse.
const MAKES_RESULTS_WORSE: &str = "Makes results worse";

/// The summary's status, naming the baseline as `baseline`.
pub fn status(status: SummaryStatus, baseline: &str) -> String {
    match status {
        SummaryStatus::CouldNotFinish => "Couldn't finish".to_owned(),
        SummaryStatus::NotRunYet => "Not run yet".to_owned(),
        SummaryStatus::OlderTests => format!("Older tests on {baseline}, run again"),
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

/// The band's word, or that the skill makes results worse, which overrides it.
pub const fn rating(rating: Rating) -> &'static str {
    match rating {
        Rating::MakesResultsWorse => MAKES_RESULTS_WORSE,
        Rating::Band(ScoreBand::Great) => "Great",
        Rating::Band(ScoreBand::Good) => "Good",
        Rating::Band(ScoreBand::NeedsWork) => "Needs work",
        Rating::Band(ScoreBand::Poor) => "Poor",
    }
}

/// "2.4× with the skill", "New ability" or "Makes results worse".
pub fn uplift(uplift: Uplift) -> String {
    if uplift.makes_worse() {
        return MAKES_RESULTS_WORSE.to_owned();
    }
    uplift.ratio_tenths().map_or_else(
        || "New ability".to_owned(),
        |tenths| format!("{}.{}× with the skill", tenths / 10, tenths % 10),
    )
}

/// Security in a word. Never "Safe".
pub const fn security(level: SecurityLevel) -> &'static str {
    match level {
        SecurityLevel::None => "No flags",
        SecurityLevel::Low => "Low risk",
        SecurityLevel::Medium => "Medium risk",
        SecurityLevel::High => "High risk",
    }
}

/// "21–94%".
pub fn interval(interval: Interval) -> String {
    format!("{}–{}%", interval.low_pct(), interval.high_pct())
}

/// "2 of 3".
pub fn counts(counts: CaseCounts) -> String {
    format!("{} of {}", counts.passes(), counts.tries())
}

/// pass^k: "passed every time" or "failed 1 of 8".
pub fn pass_k(counts: CaseCounts) -> String {
    if counts.passed_every_time() {
        "passed every time".to_owned()
    } else {
        format!("failed {} of {}", counts.failures(), counts.tries())
    }
}

/// How a compared case changed; `None` when it wasn't compared.
pub const fn change(change: CaseChange) -> Option<&'static str> {
    match change {
        CaseChange::Regressed => Some("regressed"),
        CaseChange::Improved => Some("improved"),
        CaseChange::Same => Some("same"),
        CaseChange::ChangedNotCertain { .. } => Some("too close to call"),
        CaseChange::NotEnoughData => Some("not enough data"),
        CaseChange::NoBaseline => None,
    }
}

/// A measure's name: "Triggers" or "Task".
pub const fn measure(measure: Measure) -> &'static str {
    match measure {
        Measure::Triggers => "Triggers",
        Measure::Task => "Task",
    }
}

/// How a measure moved by its test.
pub const fn measure_change(change: MeasureChange) -> &'static str {
    match change {
        MeasureChange::Same => "same",
        MeasureChange::Better => "better",
        MeasureChange::Worse => "worse",
        MeasureChange::TooClose => "too close to call",
    }
}

/// "27 of 30".
pub fn rate(rate: PassRate) -> String {
    format!("{} of {}", rate.passes(), rate.tries())
}

/// One measure: "Triggers 27 of 30 (90%)", then against the baseline when compared: ", was 28
/// of 30, worse".
pub fn measure_line(summary: &MeasureSummary) -> String {
    let mut line = format!(
        "{} {} ({}%)",
        measure(summary.measure),
        rate(summary.head),
        summary.head.pct()
    );
    if let (Some(before), Some(change)) = (summary.baseline, summary.change) {
        let _ = write!(line, ", was {}, {}", rate(before), measure_change(change));
    }
    line
}

/// What the score is built from, when only one kind of case was graded.
pub const fn score_from(from: ScoreFrom) -> Option<&'static str> {
    match from {
        ScoreFrom::Both => None,
        ScoreFrom::TriggersOnly => Some("Score from triggers only."),
        ScoreFrom::TaskOnly => Some("Score from tasks only."),
    }
}

/// A Quality check in plain words.
pub fn check_label(check: QualityCheck) -> String {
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
pub const fn check_fix_hint(check: QualityCheck) -> &'static str {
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

#[cfg(test)]
mod tests {
    use super::*;
    use engine::eval_statistics::wilson;

    fn counts_of(passes: u32, tries: u32) -> CaseCounts {
        CaseCounts::try_new(passes, tries, 0).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn statuses_name_the_baseline() {
        let table = [
            (SummaryStatus::CouldNotFinish, "Couldn't finish"),
            (SummaryStatus::NotRunYet, "Not run yet"),
            (
                SummaryStatus::OlderTests,
                "Older tests on the baseline, run again",
            ),
            (SummaryStatus::FirstRun, "First run"),
            (SummaryStatus::Same, "Same as the baseline"),
            (SummaryStatus::Up { points: 4 }, "Up 4 from the baseline"),
            (SummaryStatus::Better, "Better than the baseline"),
            (
                SummaryStatus::Down { points: 11 },
                "Down 11 from the baseline",
            ),
            (SummaryStatus::Worse, "Worse than the baseline"),
            (SummaryStatus::TooClose, "Too close to call"),
            (SummaryStatus::Tradeoff, "Tradeoff with the baseline"),
        ];
        for (summary_status, words) in table {
            assert_eq!(status(summary_status, "the baseline"), words);
        }
    }

    #[test]
    fn numbers_read_as_words() {
        assert_eq!(rating(Rating::Band(ScoreBand::NeedsWork)), "Needs work");
        assert_eq!(rating(Rating::MakesResultsWorse), "Makes results worse");
        assert_eq!(uplift(Uplift::of(96, 40)), "2.4× with the skill");
        assert_eq!(uplift(Uplift::of(80, 0)), "New ability");
        assert_eq!(uplift(Uplift::of(30, 60)), "Makes results worse");
        assert_eq!(security(SecurityLevel::High), "High risk");
        assert_eq!(wilson(2, 3).map(interval).as_deref(), Some("21–94%"));
        assert_eq!(counts(counts_of(2, 3)), "2 of 3");
        assert_eq!(pass_k(counts_of(8, 8)), "passed every time");
        assert_eq!(pass_k(counts_of(7, 8)), "failed 1 of 8");
        assert_eq!(change(CaseChange::NoBaseline), None);
        assert_eq!(
            check_label(QualityCheck::ShortEnough),
            "SKILL.md is under 500 lines"
        );
        assert_eq!(
            check_label(QualityCheck::LowIdleCost),
            "Idle cost is under 150 tokens"
        );
    }
}
