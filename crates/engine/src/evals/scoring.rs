//! A skill's score out of 100, built from parts the user can open.
//!
//! Score = half Triggers + half Task, each the share of graded trials of that kind that passed
//! ("27 of 30 right", "8 of 9 trials"). An eval with only one kind scores on that kind and says
//! so. Quality is advice beside the score, never in it, and Security sits beside it too:
//! good results don't make a risky skill safe. Scores are computed when read, never stored, so
//! a change of weights changes every score consistently.

use domain::trust::TrustFlagKind;

pub const TRIGGERS_WEIGHT: u64 = 50;
/// Task's share of the score, in percent: doing the job once loaded. Half each, because a
/// skill that never loads helps no one and one that loads and fails helps no one either.
pub const TASK_WEIGHT: u64 = 50;

pub const SCORE_BAND_GREAT: u32 = 90;
pub const SCORE_BAND_GOOD: u32 = 75;
pub const SCORE_BAND_NEEDS_WORK: u32 = 50;

pub const MAX_SKILL_LINES: usize = 500;
pub const LONG_SKILL_LINES: usize = 200;
pub const MAX_IDLE_TOKENS: u64 = 150;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ScoreBand {
    Poor,
    NeedsWork,
    Good,
    Great,
}

impl ScoreBand {
    #[must_use]
    pub const fn of(score: u32) -> Self {
        if score >= SCORE_BAND_GREAT {
            Self::Great
        } else if score >= SCORE_BAND_GOOD {
            Self::Good
        } else if score >= SCORE_BAND_NEEDS_WORK {
            Self::NeedsWork
        } else {
            Self::Poor
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SecurityLevel {
    None,
    Low,
    Medium,
    High,
}

impl SecurityLevel {
    #[must_use]
    pub const fn of_flag(flag: TrustFlagKind) -> Self {
        match flag {
            TrustFlagKind::FetchAndRun
            | TrustFlagKind::ShellInjection
            | TrustFlagKind::ReadsPrivateFiles
            | TrustFlagKind::UploadsData
            | TrustFlagKind::EditsAgentSettings
            | TrustFlagKind::ConcealmentPhrase
            | TrustFlagKind::InvisibleCharacters
            | TrustFlagKind::LikelySecret => Self::High,
            TrustFlagKind::Permission
            | TrustFlagKind::SuspiciousUrl
            | TrustFlagKind::LookalikeName => Self::Medium,
            TrustFlagKind::Executable
            | TrustFlagKind::Script
            | TrustFlagKind::HtmlComment
            | TrustFlagKind::EncodedText
            | TrustFlagKind::LongLine => Self::Low,
            // A long description is a Quality check, not a risk.
            TrustFlagKind::LongDescription => Self::None,
        }
    }

    #[must_use]
    pub fn of_flags(flags: impl IntoIterator<Item = TrustFlagKind>) -> Self {
        flags
            .into_iter()
            .map(Self::of_flag)
            .max()
            .unwrap_or(Self::None)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QualityCheck {
    NameFormat,
    SaysWhat,
    SaysWhen,
    DescriptionFits,
    ThirdPerson,
    ShortEnough,
    DetailInReferences,
    LinksResolve,
    HasExample,
    LowIdleCost,
}

impl QualityCheck {
    pub const ALL: [Self; 10] = [
        Self::NameFormat,
        Self::SaysWhat,
        Self::SaysWhen,
        Self::DescriptionFits,
        Self::ThirdPerson,
        Self::ShortEnough,
        Self::DetailInReferences,
        Self::LinksResolve,
        Self::HasExample,
        Self::LowIdleCost,
    ];
}

#[derive(Clone, Copy, Debug)]
pub struct SkillFacts<'a> {
    pub slug: &'a str,
    pub description: &'a str,
    pub entrypoint: &'a str,
    pub files: &'a [&'a str],
    pub long_description: bool,
    pub idle_tokens: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QualityResult {
    pub check: QualityCheck,
    pub passed: bool,
}

#[must_use]
pub fn quality_checks(facts: &SkillFacts<'_>) -> Vec<QualityResult> {
    let description = facts.description.trim();
    let lower = description.to_lowercase();
    let line_count = facts.entrypoint.lines().count();
    let links = markdown_links(facts.entrypoint);
    QualityCheck::ALL
        .into_iter()
        .map(|check| {
            let passed = match check {
                QualityCheck::NameFormat => kebab_case(facts.slug),
                QualityCheck::SaysWhat => description.split_whitespace().count() >= 4,
                QualityCheck::SaysWhen => {
                    lower.starts_with("when ")
                        || [
                            " when ",
                            "whenever",
                            "use for",
                            "use this for",
                            "triggers on",
                            "trigger on",
                        ]
                        .iter()
                        .any(|phrase| lower.contains(phrase))
                }
                QualityCheck::DescriptionFits => !facts.long_description && !description.is_empty(),
                QualityCheck::ThirdPerson => {
                    let first = lower.split_whitespace().next().unwrap_or("");
                    !["i", "i'm", "i'll", "we", "you", "your", "my", "our"].contains(&first)
                        && !lower.contains(" i ")
                        && !lower.contains("you can ")
                }
                QualityCheck::ShortEnough => line_count < MAX_SKILL_LINES,
                QualityCheck::DetailInReferences => {
                    line_count <= LONG_SKILL_LINES
                        || links
                            .iter()
                            .any(|link| facts.files.contains(&link.as_str()))
                }
                QualityCheck::LinksResolve => links
                    .iter()
                    .all(|link| facts.files.contains(&link.as_str())),
                QualityCheck::HasExample => {
                    facts.entrypoint.contains("```")
                        || facts.entrypoint.lines().any(|line| {
                            line.starts_with('#') && line.to_lowercase().contains("example")
                        })
                }
                QualityCheck::LowIdleCost => facts
                    .idle_tokens
                    .is_some_and(|tokens| tokens < MAX_IDLE_TOKENS),
            };
            QualityResult { check, passed }
        })
        .collect()
}

#[must_use]
pub fn quality_pct(results: &[QualityResult]) -> u32 {
    let total = u32::try_from(results.len()).unwrap_or(u32::MAX).max(1);
    let passed = u32::try_from(results.iter().filter(|result| result.passed).count()).unwrap_or(0);
    (passed * 100 + total / 2) / total
}

fn kebab_case(name: &str) -> bool {
    !name.is_empty()
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

fn markdown_links(markdown: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut rest = markdown;
    while let Some(start) = rest.find("](") {
        rest = &rest[start + 2..];
        let Some(end) = rest.find(')') else {
            break;
        };
        let target = rest[..end].split_whitespace().next().unwrap_or("");
        let target = target.split('#').next().unwrap_or("");
        let local = !target.is_empty()
            && !target.contains("://")
            && !target.starts_with("mailto:")
            && !target.starts_with('/');
        if local {
            links.push(target.trim_start_matches("./").to_owned());
        }
        rest = &rest[end..];
    }
    links
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PassRate {
    passes: u32,
    /// Never zero.
    tries: u32,
}

impl PassRate {
    #[must_use]
    pub fn of(passes: u32, tries: u32) -> Option<Self> {
        (tries > 0).then(|| Self {
            passes: passes.min(tries),
            tries,
        })
    }

    #[must_use]
    pub fn pooled(
        counts: impl IntoIterator<Item = domain::eval_result::CaseCounts>,
    ) -> Option<Self> {
        let (passes, tries) = counts
            .into_iter()
            .fold((0_u32, 0_u32), |(passes, tries), counts| {
                (
                    passes.saturating_add(counts.passes()),
                    tries.saturating_add(counts.tries()),
                )
            });
        Self::of(passes, tries)
    }

    #[must_use]
    pub const fn passes(self) -> u32 {
        self.passes
    }

    #[must_use]
    pub const fn tries(self) -> u32 {
        self.tries
    }

    #[must_use]
    pub const fn pct(self) -> u32 {
        let (passes, tries) = (self.passes as u64, self.tries as u64);
        #[expect(clippy::cast_possible_truncation, reason = "0..=100")]
        let pct = ((200 * passes + tries) / (2 * tries)) as u32;
        pct
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScoreFrom {
    Both,
    TriggersOnly,
    TaskOnly,
}

/// `round(0.5 × Triggers + 0.5 × Task)` out of 100, from the exact shares.
///
/// 27 of 30 and 8 of 9 make 89, not the 90 their rounded percentages would; a kind with no
/// graded trial leaves the score to the other. `None` when neither has one.
#[must_use]
pub fn score(triggers: Option<PassRate>, task: Option<PassRate>) -> Option<(u32, ScoreFrom)> {
    let exact = |rate: PassRate| (u64::from(rate.passes), u64::from(rate.tries));
    let (numerator, denominator, from) = match (triggers.map(exact), task.map(exact)) {
        (Some((t_passes, t_tries)), Some((k_passes, k_tries))) => (
            TRIGGERS_WEIGHT * t_passes * k_tries + TASK_WEIGHT * k_passes * t_tries,
            t_tries * k_tries,
            ScoreFrom::Both,
        ),
        (Some((passes, tries)), None) => (100 * passes, tries, ScoreFrom::TriggersOnly),
        (None, Some((passes, tries))) => (100 * passes, tries, ScoreFrom::TaskOnly),
        (None, None) => return None,
    };
    let rounded = (2 * numerator + denominator) / (2 * denominator);
    Some((u32::try_from(rounded).unwrap_or(100).min(100), from))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Uplift {
    NewAbility,
    Ratio {
        hundredths: u32,
        /// Whether the sign test supports that results are worse with the skill, as between two
        /// versions: a lower ratio alone can be one unlucky trial.
        worse: bool,
    },
}

impl Uplift {
    /// `None` when nothing passed either way: that says nothing about the skill.
    #[must_use]
    pub const fn of(with_pct: u32, without_pct: u32, worse: bool) -> Option<Self> {
        match (with_pct * 100 + without_pct / 2).checked_div(without_pct) {
            Some(hundredths) => Some(Self::Ratio { hundredths, worse }),
            None if with_pct == 0 => None,
            None => Some(Self::NewAbility),
        }
    }

    #[must_use]
    pub const fn makes_worse(self) -> bool {
        matches!(self, Self::Ratio { worse: true, .. })
    }

    #[must_use]
    pub const fn ratio_tenths(self) -> Option<u32> {
        match self {
            Self::NewAbility => None,
            Self::Ratio { hundredths, .. } => Some((hundredths + 5) / 10),
        }
    }
}

#[cfg(test)]
#[must_use]
pub fn normalized_gain_pct(with_pct: u32, without_pct: u32) -> Option<i32> {
    if without_pct >= 100 {
        return None;
    }
    let with = i32::try_from(with_pct).ok()?;
    let without = i32::try_from(without_pct).ok()?;
    Some((with - without) * 100 / (100 - without))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionFacts {
    pub quality: Vec<QualityResult>,
    pub security: SecurityLevel,
    pub security_flags: Vec<String>,
    pub entrypoint_lines: Option<usize>,
    pub idle_tokens: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate(passes: u32, tries: u32) -> Option<PassRate> {
        PassRate::of(passes, tries)
    }

    #[test]
    fn the_score_is_triggers_and_task_half_each() {
        let table = [
            (
                "90% and 88.9% make 89.4",
                rate(27, 30),
                rate(8, 9),
                Some((89, ScoreFrom::Both)),
            ),
            (
                "all and none",
                rate(30, 30),
                rate(0, 9),
                Some((50, ScoreFrom::Both)),
            ),
            (
                "1/3 and 2/3 make 50 exactly",
                rate(1, 3),
                rate(2, 3),
                Some((50, ScoreFrom::Both)),
            ),
            (
                "1/2 and 2/3 make 58.33",
                rate(1, 2),
                rate(2, 3),
                Some((58, ScoreFrom::Both)),
            ),
            (
                "1/8 and 0 make 6.25",
                rate(1, 8),
                rate(0, 4),
                Some((6, ScoreFrom::Both)),
            ),
            (
                "triggers only",
                rate(9, 10),
                None,
                Some((90, ScoreFrom::TriggersOnly)),
            ),
            (
                "66.7 rounds up",
                None,
                rate(2, 3),
                Some((67, ScoreFrom::TaskOnly)),
            ),
            ("nothing graded", None, None, None),
        ];
        for (label, triggers, task, want) in table {
            assert_eq!(
                score(triggers, task),
                want,
                "{label}: {triggers:?} {task:?}"
            );
        }
        assert_eq!(PassRate::of(1, 0), None);
        assert_eq!(rate(1, 2).map(PassRate::pct), Some(50));
        assert_eq!(rate(2, 3).map(PassRate::pct), Some(67));
        assert_eq!(rate(1, 8).map(PassRate::pct), Some(13));
        assert_eq!(ScoreBand::of(97), ScoreBand::Great);
        assert_eq!(ScoreBand::of(86), ScoreBand::Good);
        assert_eq!(ScoreBand::of(50), ScoreBand::NeedsWork);
        assert_eq!(ScoreBand::of(49), ScoreBand::Poor);
    }

    #[test]
    fn uplift_is_a_ratio_or_a_new_ability() {
        let tenths = |with, without| Uplift::of(with, without, false).map(Uplift::ratio_tenths);
        assert_eq!(Uplift::of(80, 0, false), Some(Uplift::NewAbility));
        assert_eq!(tenths(80, 0), Some(None));
        assert_eq!(Uplift::of(0, 0, false), None, "nothing passed either way");
        assert_eq!(tenths(96, 40), Some(Some(24)));
        assert_eq!(
            tenths(123, 50),
            Some(Some(25)),
            "2.46× rounds to 2.5×, not down to 2.4×"
        );
        assert_eq!(normalized_gain_pct(80, 50), Some(60));
        assert_eq!(normalized_gain_pct(80, 100), None);
    }

    #[test]
    fn the_highest_flag_sets_security() {
        assert_eq!(SecurityLevel::of_flags([]), SecurityLevel::None);
        assert_eq!(
            SecurityLevel::of_flags([TrustFlagKind::Script, TrustFlagKind::Permission]),
            SecurityLevel::Medium
        );
        assert_eq!(
            SecurityLevel::of_flags([TrustFlagKind::Script, TrustFlagKind::FetchAndRun]),
            SecurityLevel::High
        );
    }

    #[test]
    fn quality_checks_read_the_revision() {
        let entrypoint = "# Haiku\n\nSee [forms](reference/forms.md) and [gone](missing.md).\n\n## Example\n\n```\nold pond\n```\n";
        let files = ["SKILL.md", "reference/forms.md"];
        let facts = SkillFacts {
            slug: "haiku-writer",
            description: "Writes haiku in strict 5-7-5 form. Use when the user asks for a haiku.",
            entrypoint,
            files: &files,
            long_description: false,
            idle_tokens: Some(40),
        };
        let results = quality_checks(&facts);
        let failed: Vec<QualityCheck> = results
            .iter()
            .filter(|result| !result.passed)
            .map(|result| result.check)
            .collect();
        assert_eq!(failed, [QualityCheck::LinksResolve]);
        assert_eq!(quality_pct(&results), 90);

        let weak = SkillFacts {
            slug: "Haiku Writer",
            description: "I write poems",
            entrypoint: "# Haiku\n",
            files: &files,
            long_description: true,
            idle_tokens: None,
        };
        let failed = quality_checks(&weak)
            .iter()
            .filter(|result| !result.passed)
            .count();
        assert_eq!(failed, 7);
    }
}
