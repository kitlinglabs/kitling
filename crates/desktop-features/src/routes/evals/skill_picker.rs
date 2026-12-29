//! The skills an eval can be added to: Suggested first (used lately, and failing a check where any
//! do), then the rest by use.

use super::evals_presenters::{SheetAction, check_failure, sheet_action};
use super::run_popover::RunSetup;
use domain::eval_suite::{CaseId, TrialKind};
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use engine::eval_estimate::{self, CaseShape, PlannedWork, RunArms, TrialStats, WithoutSkill};
use engine::eval_overview::{EvalOverview, RecentLoads};
use engine::eval_run::RunDepth;
use engine::eval_scoring::{QualityCheck, QualityResult};
use gpui::SharedString;

pub(super) const SEARCH_SKILLS: &str = "Search skills";
pub(super) const PICKER_LABEL: &str = "Skills without an eval";
pub(super) const PICKER_SUGGESTED: &str = "Suggested";
pub(super) const PICKER_ALL: &str = "All skills";
pub(super) const NO_MATCHING_SKILL: &str = "No skill without an eval matches.";
pub(super) const PICKER_NOTE: &str =
    "Skills with cases aren't listed. Open one and choose Edit eval.";
pub(super) const PICKER_COL_USAGE: &str = "Recent usage";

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

pub(super) fn picker_of(overview: &EvalOverview, setup: &RunSetup) -> Picker {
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
