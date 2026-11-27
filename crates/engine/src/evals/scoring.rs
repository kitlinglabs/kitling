//! A skill's score out of 100, built from parts the user can open (docs/evals-plan.md, Scoring).
//!
//! Score = 70% Impact + 30% Quality. Security sits beside it and is never averaged in, because
//! good results don't make a risky skill safe. Scores are computed when read, never stored, so a
//! change of weights changes every score consistently.

use domain::trust::TrustFlagKind;

/// Impact's share of the score, in percent: whether the skill works matters most.
pub const IMPACT_WEIGHT: u32 = 70;
/// Quality's share of the score, in percent: following best practice helps, but less.
pub const QUALITY_WEIGHT: u32 = 30;

/// The lowest score of each band.
pub const SCORE_BAND_GREAT: u32 = 90;
pub const SCORE_BAND_GOOD: u32 = 75;
pub const SCORE_BAND_NEEDS_WORK: u32 = 50;

/// `SKILL.md` longer than this fails the length check.
pub const MAX_SKILL_LINES: usize = 500;
/// `SKILL.md` longer than this should move detail into linked files.
pub const LONG_SKILL_LINES: usize = 200;
/// Idle cost above this fails the idle-cost check (the Usage footprint).
pub const MAX_IDLE_TOKENS: u64 = 150;

/// What a score means.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ScoreBand {
    Poor,
    NeedsWork,
    Good,
    Great,
}

impl ScoreBand {
    /// The band a score falls in.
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

/// Risk from the skill's trust flags.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SecurityLevel {
    None,
    Low,
    Medium,
    High,
}

impl SecurityLevel {
    /// The level one flag carries.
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

    /// The highest level among `flags`.
    #[must_use]
    pub fn of_flags(flags: impl IntoIterator<Item = TrustFlagKind>) -> Self {
        flags
            .into_iter()
            .map(Self::of_flag)
            .max()
            .unwrap_or(Self::None)
    }
}

/// The ten Quality checks.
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
    /// Every check, in the order they're shown.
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

/// The facts the Quality checks read from a Revision.
#[derive(Clone, Copy, Debug)]
pub struct SkillFacts<'a> {
    pub slug: &'a str,
    pub description: &'a str,
    /// `SKILL.md`'s text.
    pub entrypoint: &'a str,
    /// Every file path in the Revision, `/`-separated.
    pub files: &'a [&'a str],
    /// Whether a harness cuts off the description (`TrustFlagKind::LongDescription`).
    pub long_description: bool,
    /// Estimated tokens loaded every session.
    pub idle_tokens: Option<u64>,
}

/// One check's result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QualityResult {
    pub check: QualityCheck,
    pub passed: bool,
}

/// Runs the ten Quality checks: a pure function over the Revision. The eval runner calls it for
/// each arm (`eval-runner/src/arm.rs`); nothing runs it on save.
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

/// Quality as a percentage: the share of checks passed.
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

/// Relative file links in Markdown (`[text](path)`), without anchors, URLs or `./`.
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

/// The share of tries that passed, averaged over (case, harness) pairs, as a percentage.
///
/// `rates` holds `(passes, tries)` for each pair with at least one graded try.
#[must_use]
pub fn impact_pct(rates: &[(u32, u32)]) -> Option<u32> {
    let graded: Vec<(u32, u32)> = rates
        .iter()
        .copied()
        .filter(|(_, tries)| *tries > 0)
        .collect();
    if graded.is_empty() {
        return None;
    }
    let sum: f64 = graded
        .iter()
        .map(|(passes, tries)| f64::from(*passes) / f64::from(*tries))
        .sum();
    let count = f64::from(u32::try_from(graded.len()).unwrap_or(u32::MAX));
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0..=100"
    )]
    let pct = (sum / count * 100.0).round().clamp(0.0, 100.0) as u32;
    Some(pct)
}

/// `round(0.7 × Impact + 0.3 × Quality)`.
#[must_use]
pub const fn score(impact_pct: u32, quality_pct: u32) -> u32 {
    (IMPACT_WEIGHT * impact_pct + QUALITY_WEIGHT * quality_pct + 50) / 100
}

/// Impact with the skill against the same tests with nothing delivered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Uplift {
    /// Nothing passed without the skill.
    NewAbility,
    /// With ÷ without, in hundredths (240 is 2.4×).
    Ratio { hundredths: u32 },
}

impl Uplift {
    /// Uplift from the two impacts: a ratio, or a new ability when nothing passed without.
    #[must_use]
    pub const fn of(with_pct: u32, without_pct: u32) -> Self {
        match (with_pct * 100 + without_pct / 2).checked_div(without_pct) {
            Some(hundredths) => Self::Ratio { hundredths },
            None => Self::NewAbility,
        }
    }

    /// Whether the skill makes results worse (below 1×), which overrides the band.
    #[must_use]
    pub const fn makes_worse(self) -> bool {
        matches!(self, Self::Ratio { hundredths } if hundredths < 100)
    }

    /// The ratio in tenths, rounded (24 is 2.4×), or `None` for a new ability.
    #[must_use]
    pub const fn ratio_tenths(self) -> Option<u32> {
        match self {
            Self::NewAbility => None,
            Self::Ratio { hundredths } => Some((hundredths + 5) / 10),
        }
    }
}

/// Normalized gain `(with − without) / (1 − without)`, in percent, as `SkillsBench` reports it.
#[must_use]
pub fn normalized_gain_pct(with_pct: u32, without_pct: u32) -> Option<i32> {
    if without_pct >= 100 {
        return None;
    }
    let with = i32::try_from(with_pct).ok()?;
    let without = i32::try_from(without_pct).ok()?;
    Some((with - without) * 100 / (100 - without))
}

/// What the score reads from a Revision besides its runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevisionFacts {
    pub quality: Vec<QualityResult>,
    pub security: SecurityLevel,
    /// Estimated tokens the skill costs every session.
    pub idle_tokens: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn score_and_bands_follow_the_weights() {
        assert_eq!(score(100, 90), 97);
        assert_eq!(score(80, 100), 86);
        assert_eq!(ScoreBand::of(97), ScoreBand::Great);
        assert_eq!(ScoreBand::of(86), ScoreBand::Good);
        assert_eq!(ScoreBand::of(50), ScoreBand::NeedsWork);
        assert_eq!(ScoreBand::of(49), ScoreBand::Poor);
    }

    #[test]
    fn impact_averages_pass_shares_over_graded_pairs() {
        assert_eq!(impact_pct(&[(3, 3), (1, 3), (0, 0)]), Some(67));
        assert_eq!(impact_pct(&[(0, 0)]), None);
    }

    #[test]
    fn uplift_is_a_ratio_or_a_new_ability() {
        assert_eq!(Uplift::of(80, 0), Uplift::NewAbility);
        assert_eq!(Uplift::of(80, 0).ratio_tenths(), None);
        assert_eq!(Uplift::of(96, 40).ratio_tenths(), Some(24));
        // 2.46× rounds to 2.5×, not down to 2.4×.
        assert_eq!(Uplift::of(123, 50).ratio_tenths(), Some(25));
        assert!(Uplift::of(30, 60).makes_worse());
        assert!(!Uplift::of(60, 60).makes_worse());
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
