//! What a run will take before it starts: its trials, judge calls and confirm bound, and its
//! time and tokens from earlier trials (docs/evals-plan.md, "Estimating time and tokens").
//!
//! Each (harness, model, kind of trial) group is estimated from the skill's own measured
//! trials, else the Library's on the same model, else the Library's on another model of that
//! harness (and the estimate says which), else the plan's defaults. A group measured fewer than
//! [`MEASURED_ENOUGH`] times widens to a range; once every group has enough, the estimate is one
//! figure. Judge calls are not measured (the judge's time and tokens are not recorded), so they
//! always count at [`DEFAULT_JUDGE`] and [`FALLBACK_TOKENS_PER_TRIAL`]. Confirm trials are an
//! upper bound on top, counted but not timed.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU32;
use std::time::Duration;

use domain::eval_result::Arm;
use domain::eval_suite::{CaseId, EvalCase, TrialKind};
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;

use crate::eval_checks::{EvalRunStart, RunSubject};
use crate::eval_run::{EvalCell, PlannedTrial, RunCells, RunDepth};
use crate::eval_statistics::CONFIRM_TRIALS;

/// Tokens one trial or judge call is assumed to use when nothing was measured.
///
/// That is a short harness session that reads a skill and answers one prompt, with its system
/// prompt and tool definitions. Deliberately high, so a first run errs towards asking the user.
pub const FALLBACK_TOKENS_PER_TRIAL: u64 = 30_000;

/// Measured trials a group needs before its estimate is one figure instead of a range.
pub const MEASURED_ENOUGH: u32 = 10;

/// A should-load trial's assumed time.
pub const DEFAULT_SHOULD_LOAD: Duration = Duration::from_secs(15);
/// A shouldn't-load trial's assumed time.
pub const DEFAULT_SHOULD_NOT_LOAD: Duration = Duration::from_secs(20);
/// A task trial's assumed time.
pub const DEFAULT_TASK: Duration = Duration::from_secs(120);
/// One judge call's assumed time.
pub const DEFAULT_JUDGE: Duration = Duration::from_secs(15);

/// The assumed time of a trial of `kind` when nothing was measured.
#[must_use]
pub const fn default_duration(kind: TrialKind) -> Duration {
    match kind {
        TrialKind::ShouldLoad => DEFAULT_SHOULD_LOAD,
        TrialKind::ShouldNotLoad => DEFAULT_SHOULD_NOT_LOAD,
        TrialKind::Task => DEFAULT_TASK,
    }
}

/// A case as a run plans it: its kind and how many judge calls each trial makes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaseShape {
    pub id: CaseId,
    pub kind: TrialKind,
    pub judge_calls: u32,
}

impl CaseShape {
    /// The shape of `case`.
    #[must_use]
    pub fn of(case: &EvalCase) -> Self {
        Self {
            id: case.id.clone(),
            kind: TrialKind::of(case),
            judge_calls: case.judge_calls(),
        }
    }
}

/// The trials one (harness, model, kind) group plans.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedGroup {
    pub harness: HarnessId,
    /// The model the harness runs on; `None` when it runs on its own default.
    pub model: Option<String>,
    pub kind: TrialKind,
    pub trials: u32,
    /// Judge calls those trials make.
    pub judge_calls: u32,
}

/// Everything a run plans, counted: what the estimate is made of.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PlannedWork {
    pub groups: Vec<PlannedGroup>,
    /// Trials the run can add after its first pass, at most: a third trial where a case's
    /// first two disagree ([`RunDepth::Standard`]) and confirm trials for changed cases.
    pub confirm_up_to: u32,
}

/// Which arms a run plans: how many versions of the skill, and whether it runs without it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RunArms {
    /// Versions of the skill: 1, or 2 when the run compares them.
    pub versions: u32,
    pub without_skill: WithoutSkill,
}

/// Whether a run includes the arm without the skill.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WithoutSkill {
    Runs,
    Skipped,
}

impl RunArms {
    /// The arms of a run of `arms`.
    #[must_use]
    pub fn of(arms: &[Arm]) -> Self {
        Self {
            versions: count(arms.iter().filter(|arm| !arm.is_no_skill()).count()),
            without_skill: if arms.iter().any(Arm::is_no_skill) {
                WithoutSkill::Runs
            } else {
                WithoutSkill::Skipped
            },
        }
    }

    /// The arms `start` plans: its head against its baseline, or the waiting update against
    /// its head, and the run without the skill when it measures uplift.
    #[must_use]
    pub fn of_start(start: &EvalRunStart) -> Self {
        Self {
            versions: match start.subject {
                RunSubject::Head => 1 + u32::from(start.baseline.is_some()),
                RunSubject::IncomingUpdate => 2,
            },
            without_skill: if start.uplift {
                WithoutSkill::Runs
            } else {
                WithoutSkill::Skipped
            },
        }
    }
}

impl PlannedWork {
    /// What `start` plans on `cases` (the head's), each harness on its model in `models`: the
    /// same count the runtime plans once every harness probes. A run of only some trials
    /// ([`RunCells::Only`]) counts those it plans, with no confirm trials.
    #[must_use]
    pub fn of_start(
        start: &EvalRunStart,
        cases: &[CaseShape],
        models: &BTreeMap<HarnessId, String>,
    ) -> Self {
        let selected: Vec<CaseShape> = cases
            .iter()
            .filter(|case| start.cases.is_empty() || start.cases.contains(&case.id))
            .cloned()
            .collect();
        let harnesses: Vec<(HarnessId, Option<String>)> = start
            .harnesses
            .iter()
            .map(|harness| (*harness, models.get(harness).cloned()))
            .collect();
        if let RunCells::Only(cells) = &start.cells {
            return Self::of_cells(&harnesses, &selected, cells);
        }
        Self::new(&harnesses, RunArms::of_start(start), &selected, start.depth)
    }

    /// What `start` plans on `cases` when only `to_run` of its cells run (the rest reused,
    /// [`crate::eval_reuse`]): those trials, plus the confirm trials a comparison can still
    /// add. A run of only some trials ([`RunCells::Only`]) adds none.
    #[must_use]
    pub fn reusing(
        start: &EvalRunStart,
        cases: &[CaseShape],
        models: &BTreeMap<HarnessId, String>,
        to_run: &BTreeSet<EvalCell>,
    ) -> Self {
        let harnesses: Vec<(HarnessId, Option<String>)> = start
            .harnesses
            .iter()
            .map(|harness| (*harness, models.get(harness).cloned()))
            .collect();
        let confirm_up_to = if start.cells == RunCells::All && !to_run.is_empty() {
            Self::of_start(start, cases, models).confirm_up_to
        } else {
            0
        };
        Self {
            confirm_up_to,
            ..Self::of_cells(&harnesses, cases, to_run)
        }
    }

    /// The trials of `cells` on `harnesses` (with the model each runs on) and `cases` that a
    /// plan makes (a trigger case never runs without the skill), one each, with no confirm
    /// trials: a run of only some trials, such as Finish run.
    #[must_use]
    pub fn of_cells(
        harnesses: &[(HarnessId, Option<String>)],
        cases: &[CaseShape],
        cells: &BTreeSet<EvalCell>,
    ) -> Self {
        let groups = harnesses
            .iter()
            .flat_map(|(harness, model)| {
                [
                    TrialKind::ShouldLoad,
                    TrialKind::ShouldNotLoad,
                    TrialKind::Task,
                ]
                .into_iter()
                .filter_map(move |kind| {
                    let (trials, judge_calls) = cells
                        .iter()
                        .filter(|cell| cell.harness == *harness)
                        .filter_map(|cell| {
                            let case = cases.iter().find(|case| case.id == cell.case_id)?;
                            let runs = case.kind == TrialKind::Task || !cell.arm.is_no_skill();
                            (runs && case.kind == kind).then_some(case.judge_calls)
                        })
                        .fold((0_u32, 0_u32), |(trials, judged), calls| {
                            (trials.saturating_add(1), judged.saturating_add(calls))
                        });
                    (trials > 0).then(|| PlannedGroup {
                        harness: *harness,
                        model: model.clone(),
                        kind,
                        trials,
                        judge_calls,
                    })
                })
            })
            .collect();
        Self {
            groups,
            confirm_up_to: 0,
        }
    }

    /// Counts the first pass of `depth` per case of `cases` in `arms` on each of `harnesses`
    /// (with the model each runs on), as [`crate::eval_run::plan`] plans it: a trigger case
    /// never runs without the skill. A [`RunDepth::Standard`] run can add a third trial per
    /// case and arm on every harness, and a run comparing two versions up to
    /// [`CONFIRM_TRIALS`] more.
    #[must_use]
    pub fn new(
        harnesses: &[(HarnessId, Option<String>)],
        arms: RunArms,
        cases: &[CaseShape],
        depth: RunDepth,
    ) -> Self {
        let trials = depth.first_pass();
        let revisions = arms.versions;
        let no_skill = match arms.without_skill {
            WithoutSkill::Runs => 1,
            WithoutSkill::Skipped => 0,
        };
        // (kind, trials, judge calls) per trial kind, in the order the estimate lists them.
        let mut per_kind = [
            (TrialKind::ShouldLoad, 0_u32, 0_u32),
            (TrialKind::ShouldNotLoad, 0, 0),
            (TrialKind::Task, 0, 0),
        ];
        let mut per_trial_no = 0_u32;
        for case in cases {
            let arms_run = match case.kind {
                TrialKind::Task => revisions.saturating_add(no_skill),
                TrialKind::ShouldLoad | TrialKind::ShouldNotLoad => revisions,
            };
            if let Some(entry) = per_kind.iter_mut().find(|(kind, ..)| *kind == case.kind) {
                entry.1 = entry.1.saturating_add(arms_run.saturating_mul(trials));
                entry.2 = entry.2.saturating_add(
                    arms_run
                        .saturating_mul(trials)
                        .saturating_mul(case.judge_calls),
                );
            }
            per_trial_no = per_trial_no.saturating_add(arms_run);
        }
        let groups = harnesses
            .iter()
            .flat_map(|(harness, model)| {
                per_kind.iter().filter(|(_, trials, _)| *trials > 0).map(
                    |&(kind, trials, judge_calls)| PlannedGroup {
                        harness: *harness,
                        model: model.clone(),
                        kind,
                        trials,
                        judge_calls,
                    },
                )
            })
            .collect();
        let added_per_case = u32::from(depth.breaks_ties())
            + if arms.versions >= 2 {
                CONFIRM_TRIALS
            } else {
                0
            };
        let confirm_up_to = per_trial_no
            .saturating_mul(added_per_case)
            .saturating_mul(count(harnesses.len()));
        Self {
            groups,
            confirm_up_to,
        }
    }

    /// Trials in the first pass.
    #[must_use]
    pub fn trials(&self) -> u32 {
        self.groups
            .iter()
            .fold(0, |sum, group| sum.saturating_add(group.trials))
    }

    /// Judge calls in the first pass.
    #[must_use]
    pub fn judge_calls(&self) -> u32 {
        self.groups
            .iter()
            .fold(0, |sum, group| sum.saturating_add(group.judge_calls))
    }

    /// The harnesses it runs in, in plan order.
    #[must_use]
    pub fn harnesses(&self) -> Vec<HarnessId> {
        let mut harnesses = Vec::new();
        for group in &self.groups {
            if !harnesses.contains(&group.harness) {
                harnesses.push(group.harness);
            }
        }
        harnesses
    }

    /// The trials of `planned` (one pass of a run on `harnesses`, each harness on its model in
    /// `models`), counted per (harness, kind), with no confirm bound: what a running run
    /// announces as it plans each pass.
    #[must_use]
    pub fn of_trials(
        planned: &[PlannedTrial<'_>],
        harnesses: &[HarnessId],
        models: &BTreeMap<HarnessId, String>,
    ) -> Self {
        let mut groups: Vec<PlannedGroup> = Vec::new();
        for trial in planned {
            let harness = harnesses[trial.harness];
            let kind = TrialKind::of(trial.case);
            let calls = trial.case.judge_calls();
            match groups
                .iter_mut()
                .find(|group| group.harness == harness && group.kind == kind)
            {
                Some(group) => {
                    group.trials = group.trials.saturating_add(1);
                    group.judge_calls = group.judge_calls.saturating_add(calls);
                }
                None => groups.push(PlannedGroup {
                    harness,
                    model: models.get(&harness).cloned(),
                    kind,
                    trials: 1,
                    judge_calls: calls,
                }),
            }
        }
        Self {
            groups,
            confirm_up_to: 0,
        }
    }

    /// Adds `more`'s trials (a later pass of the same run) to these.
    pub fn extend(&mut self, more: Self) {
        for added in more.groups {
            match self.groups.iter_mut().find(|group| {
                (group.harness, &group.model, group.kind)
                    == (added.harness, &added.model, added.kind)
            }) {
                Some(group) => {
                    group.trials = group.trials.saturating_add(added.trials);
                    group.judge_calls = group.judge_calls.saturating_add(added.judge_calls);
                }
                None => self.groups.push(added),
            }
        }
        self.confirm_up_to = self.confirm_up_to.saturating_add(more.confirm_up_to);
    }

    /// The trials left once `finished` ended, each group's judge calls in proportion, with no
    /// confirm bound.
    #[must_use]
    pub fn after(&self, finished: &[FinishedTime]) -> Self {
        // Finished trials not yet taken off a group, per (harness, kind): earlier groups take
        // theirs first.
        let mut done: Vec<(HarnessId, TrialKind, u32)> = Vec::new();
        for trial in finished {
            match done
                .iter_mut()
                .find(|(harness, kind, _)| (*harness, *kind) == (trial.harness, trial.kind))
            {
                Some(entry) => entry.2 = entry.2.saturating_add(1),
                None => done.push((trial.harness, trial.kind, 1)),
            }
        }
        let mut groups = Vec::new();
        for group in &self.groups {
            let taken = done
                .iter_mut()
                .find(|(harness, kind, _)| (*harness, *kind) == (group.harness, group.kind))
                .map_or(0, |entry| {
                    let taken = entry.2.min(group.trials);
                    entry.2 -= taken;
                    taken
                });
            let left = group.trials - taken;
            if left > 0 {
                groups.push(PlannedGroup {
                    trials: left,
                    judge_calls: u32::try_from(
                        u64::from(group.judge_calls) * u64::from(left) / u64::from(group.trials),
                    )
                    .unwrap_or(u32::MAX),
                    ..group.clone()
                });
            }
        }
        Self {
            groups,
            confirm_up_to: 0,
        }
    }
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Measured trials of one group, summed: infrastructure failures are never in them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TrialSums {
    pub trials: u32,
    pub duration_ms: u64,
    /// Trials that reported tokens; `tokens` sums theirs.
    pub token_trials: u32,
    pub tokens: u64,
}

impl TrialSums {
    const fn add(&mut self, other: Self) {
        self.trials = self.trials.saturating_add(other.trials);
        self.duration_ms = self.duration_ms.saturating_add(other.duration_ms);
        self.token_trials = self.token_trials.saturating_add(other.token_trials);
        self.tokens = self.tokens.saturating_add(other.tokens);
    }

    fn mean_duration(self) -> Option<Duration> {
        (self.trials > 0).then(|| Duration::from_millis(self.duration_ms / u64::from(self.trials)))
    }

    fn mean_tokens(self) -> Option<u64> {
        (self.token_trials > 0).then(|| self.tokens.div_ceil(u64::from(self.token_trials)))
    }
}

/// One skill's measured trials on one (harness, model, kind).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrialStatsRow {
    pub resource_id: ResourceId,
    pub harness: HarnessId,
    /// The model the trials ran on, as recorded.
    pub model: String,
    pub kind: TrialKind,
    pub sums: TrialSums,
}

/// Every skill's measured trials, grouped (`ReadEvalTrialStats`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TrialStats {
    pub rows: Vec<TrialStatsRow>,
}

impl TrialStats {
    fn sums(&self, matches: impl Fn(&TrialStatsRow) -> bool) -> TrialSums {
        let mut sums = TrialSums::default();
        for row in self.rows.iter().filter(|row| matches(row)) {
            sums.add(row.sums);
        }
        sums
    }

    /// Where `group` of `resource_id`'s run is estimated from, and from which other model when
    /// none of its own model's trials were measured.
    fn source(
        &self,
        resource_id: &ResourceId,
        group: &PlannedGroup,
    ) -> (TrialSums, Option<String>) {
        let same = |row: &TrialStatsRow| row.harness == group.harness && row.kind == group.kind;
        let same_model =
            |row: &TrialStatsRow| group.model.as_ref().is_none_or(|model| *model == row.model);
        let skill =
            self.sums(|row| same(row) && same_model(row) && row.resource_id == *resource_id);
        if skill.trials >= MEASURED_ENOUGH {
            return (skill, None);
        }
        let library = self.sums(|row| same(row) && same_model(row));
        if library.trials > 0 {
            return (library, None);
        }
        // Another model of the same harness: the one with the most measured trials.
        let mut models: BTreeMap<&str, TrialSums> = BTreeMap::new();
        for row in self.rows.iter().filter(|row| same(row)) {
            models.entry(&row.model).or_default().add(row.sums);
        }
        models
            .into_iter()
            .max_by_key(|(model, sums)| (sums.trials, std::cmp::Reverse(*model)))
            .map_or_else(
                || (TrialSums::default(), None),
                |(model, sums)| (sums, Some(model.to_owned())),
            )
    }
}

/// How many trials a run has going at once (docs/evals-plan.md, Engine: time 2).
///
/// Its harnesses run side by side (separate vendors, separate rate limits), each with up to
/// `workers_per_harness` trials at once (Set up evals' "trials at once, per harness", 1 to 4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Parallelism {
    /// Trials at once in each harness.
    pub workers_per_harness: NonZeroU32,
}

impl Parallelism {
    /// One trial at a time in each harness: the default, and the command line's.
    pub const ONE_PER_HARNESS: Self = Self {
        workers_per_harness: NonZeroU32::MIN,
    };
}

/// A low and a high figure; equal when the estimate is one figure.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Bounds<T> {
    pub low: T,
    pub high: T,
}

/// How much of an estimate was measured.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Measured {
    /// Every group has [`MEASURED_ENOUGH`] trials: one figure.
    Enough,
    /// Some trials were measured, not enough of each group: a range.
    Range,
    /// Nothing was measured: the defaults, as a range.
    None,
}

/// A harness whose model has no measured trials, estimated from another model's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelBasis {
    pub harness: HarnessId,
    /// The model the run uses.
    pub model: String,
    /// The model whose trials the estimate used.
    pub from: String,
}

/// What a run will take.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunEstimate {
    pub trials: u32,
    pub judge_calls: u32,
    /// Trials a run can add after its first pass, at most (a third where two disagree, confirm
    /// trials); not in the time or tokens.
    pub confirm_up_to: u32,
    pub duration: Bounds<Duration>,
    pub tokens: Bounds<u64>,
    pub measured: Measured,
    /// The first harness estimated from another model, when one was.
    pub basis: Option<ModelBasis>,
}

/// Estimates `work`, a run of `resource_id`, from `stats` with `parallelism` workers.
#[must_use]
pub fn estimate(
    work: &PlannedWork,
    stats: &TrialStats,
    resource_id: &ResourceId,
    parallelism: Parallelism,
) -> RunEstimate {
    let mut per_harness: BTreeMap<HarnessId, Bounds<Duration>> = BTreeMap::new();
    let mut tokens = Bounds::<u64>::default();
    let mut measured_groups = 0_usize;
    let mut enough_groups = 0_usize;
    let mut basis = None;
    for group in &work.groups {
        let (sums, from) = stats.source(resource_id, group);
        if sums.trials > 0 {
            measured_groups += 1;
        }
        let enough = sums.trials >= MEASURED_ENOUGH;
        if enough {
            enough_groups += 1;
        }
        if let (Some(from), Some(model), None) = (from, &group.model, &basis) {
            basis = Some(ModelBasis {
                harness: group.harness,
                model: model.clone(),
                from,
            });
        }
        let trials = group.trials;
        let duration = sums
            .mean_duration()
            .unwrap_or_else(|| default_duration(group.kind))
            .saturating_mul(trials);
        let group_tokens = sums
            .mean_tokens()
            .unwrap_or(FALLBACK_TOKENS_PER_TRIAL)
            .saturating_mul(u64::from(trials));
        let judges = u64::from(group.judge_calls);
        let judge_time = DEFAULT_JUDGE.saturating_mul(group.judge_calls);
        let judge_tokens = FALLBACK_TOKENS_PER_TRIAL.saturating_mul(judges);
        let widen = |value: Duration| {
            if enough {
                value
            } else {
                value.saturating_add(value / 2)
            }
        };
        let harness = per_harness.entry(group.harness).or_default();
        harness.low = harness
            .low
            .saturating_add(duration)
            .saturating_add(judge_time);
        harness.high = harness
            .high
            .saturating_add(widen(duration))
            .saturating_add(judge_time);
        tokens.low = tokens
            .low
            .saturating_add(group_tokens)
            .saturating_add(judge_tokens);
        tokens.high = tokens
            .high
            .saturating_add(if enough {
                group_tokens
            } else {
                group_tokens.saturating_add(group_tokens / 2)
            })
            .saturating_add(judge_tokens);
    }
    // Harnesses run side by side, so the run takes as long as its longest harness.
    let workers = parallelism.workers_per_harness.get();
    let duration =
        per_harness
            .values()
            .fold(Bounds::default(), |longest: Bounds<Duration>, time| {
                Bounds {
                    low: longest.low.max(time.low / workers),
                    high: longest.high.max(time.high / workers),
                }
            });
    let measured = if !work.groups.is_empty() && enough_groups == work.groups.len() {
        Measured::Enough
    } else if measured_groups > 0 {
        Measured::Range
    } else {
        Measured::None
    };
    RunEstimate {
        trials: work.trials(),
        judge_calls: work.judge_calls(),
        confirm_up_to: work.confirm_up_to,
        duration,
        tokens,
        measured,
        basis,
    }
}

/// One finished trial of a running run, as its time left counts it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FinishedTime {
    pub harness: HarnessId,
    pub kind: TrialKind,
    /// How long it took; `None` for an infrastructure failure, whose time says nothing about
    /// the next trial's.
    pub took: Option<Duration>,
}

/// What is left of a running run (docs/evals-plan.md, "Estimating time and tokens").
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimeLeft {
    /// About this long, as one figure.
    About(Duration),
    /// The run went past 1.5 times its estimate: a time left would be wrong, so none is given.
    LongerThanUsual,
}

/// What is left of a run of `planned` (every pass planned so far) on `resource_id` after
/// `finished` trials and `elapsed` time, with `parallelism` workers.
///
/// The trials left are estimated from `stats` and the run's own finished trials, so the figure
/// follows the trials as they end. Past 1.5 times the run's estimate from `stats` alone (its
/// high figure) it is [`TimeLeft::LongerThanUsual`].
#[must_use]
pub fn time_left(
    planned: &PlannedWork,
    finished: &[FinishedTime],
    stats: &TrialStats,
    resource_id: &ResourceId,
    parallelism: Parallelism,
    elapsed: Duration,
) -> TimeLeft {
    let expected = estimate(planned, stats, resource_id, parallelism)
        .duration
        .high;
    if elapsed.saturating_mul(2) > expected.saturating_mul(3) {
        return TimeLeft::LongerThanUsual;
    }
    let mut measured = stats.clone();
    for trial in finished {
        let Some(took) = trial.took else { continue };
        let model = planned
            .groups
            .iter()
            .find(|group| group.harness == trial.harness && group.kind == trial.kind)
            .and_then(|group| group.model.clone())
            .unwrap_or_default();
        measured.rows.push(TrialStatsRow {
            resource_id: resource_id.clone(),
            harness: trial.harness,
            model,
            kind: trial.kind,
            sums: TrialSums {
                trials: 1,
                duration_ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
                token_trials: 0,
                tokens: 0,
            },
        });
    }
    let left = estimate(
        &planned.after(finished),
        &measured,
        resource_id,
        parallelism,
    )
    .duration;
    TimeLeft::About(left.low + (left.high.saturating_sub(left.low)) / 2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::eval_suite::{CaseKind, CaseSplit, TriggerExpectation};
    use domain::identifiers::RevisionId;

    fn revision(letter: char) -> Arm {
        Arm::Revision(
            RevisionId::try_new(format!("sha256:{}", letter.to_string().repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}: valid")),
        )
    }

    fn resource(id: &str) -> ResourceId {
        ResourceId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    fn shape(index: usize, kind: TrialKind, judge_calls: u32) -> CaseShape {
        CaseShape {
            id: CaseId::try_new(format!("case-{index}"))
                .unwrap_or_else(|error| panic!("{error:?}: valid")),
            kind,
            judge_calls,
        }
    }

    /// The plan's 13-case eval: 5 should load, 5 shouldn't, 3 judged tasks.
    fn thirteen() -> Vec<CaseShape> {
        (0..13)
            .map(|index| match index {
                0..5 => shape(index, TrialKind::ShouldLoad, 0),
                5..10 => shape(index, TrialKind::ShouldNotLoad, 0),
                _ => shape(index, TrialKind::Task, 1),
            })
            .collect()
    }

    fn on(harnesses: &[HarnessId]) -> Vec<(HarnessId, Option<String>)> {
        harnesses
            .iter()
            .map(|harness| (*harness, Some("sonnet".to_owned())))
            .collect()
    }

    fn row(skill: &str, model: &str, kind: TrialKind, trials: u32, seconds: u64) -> TrialStatsRow {
        TrialStatsRow {
            resource_id: resource(skill),
            harness: HarnessId::ClaudeCode,
            model: model.to_owned(),
            kind,
            sums: TrialSums {
                trials,
                duration_ms: u64::from(trials) * seconds * 1_000,
                token_trials: trials,
                tokens: u64::from(trials) * 1_000,
            },
        }
    }

    fn secs(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn exactly(trials: u32) -> RunDepth {
        RunDepth::Trials(NonZeroU32::new(trials).unwrap_or_else(|| panic!("{trials} > 0")))
    }

    #[test]
    fn planned_work_counts_every_arm_judge_and_confirm_bound() {
        // (name, arms, harnesses, depth, (trials, judge calls, added at most))
        type Row<'a> = (
            &'a str,
            Vec<Arm>,
            &'a [HarnessId],
            RunDepth,
            (u32, u32, u32),
        );
        let both = [HarnessId::ClaudeCode, HarnessId::Codex];
        let head = revision('b');
        let table: [Row<'_>; 7] = [
            (
                "quick check",
                vec![head.clone()],
                &both[..1],
                RunDepth::QuickCheck,
                (13, 3, 0),
            ),
            (
                "standard, head only: 2 each, a third where they disagree",
                vec![head.clone()],
                &both[..1],
                RunDepth::Standard,
                (26, 6, 13),
            ),
            (
                "head without a baseline, three trials",
                vec![head.clone()],
                &both[..1],
                exactly(3),
                (39, 9, 0),
            ),
            (
                "with the run without the skill",
                vec![head.clone(), Arm::NoSkill],
                &both[..1],
                exactly(3),
                (48, 18, 0),
            ),
            (
                "baseline, no-skill, both harnesses (the plan's 174 and 54, up to 290 more)",
                vec![revision('a'), head.clone(), Arm::NoSkill],
                &both,
                exactly(3),
                (174, 54, 290),
            ),
            (
                "standard, baseline, no-skill, both harnesses: tie breaks and confirm trials",
                vec![revision('a'), head.clone(), Arm::NoSkill],
                &both,
                RunDepth::Standard,
                (116, 36, 29 * (1 + CONFIRM_TRIALS) * 2),
            ),
            (
                "a quick check with a baseline (a due check) can confirm",
                vec![revision('a'), head],
                &both[..1],
                RunDepth::QuickCheck,
                (26, 6, 26 * CONFIRM_TRIALS),
            ),
        ];
        for (name, arms, harnesses, depth, (want_trials, judges, confirm)) in table {
            let work = PlannedWork::new(&on(harnesses), RunArms::of(&arms), &thirteen(), depth);
            assert_eq!(
                (work.trials(), work.judge_calls(), work.confirm_up_to),
                (want_trials, judges, confirm),
                "{name}"
            );
        }
    }

    #[test]
    fn planned_work_counts_what_the_runner_plans() {
        let cases: Vec<EvalCase> = thirteen()
            .iter()
            .map(|shape| EvalCase {
                id: shape.id.clone(),
                prompt: "p".to_owned(),
                kind: match shape.kind {
                    TrialKind::ShouldLoad => CaseKind::Trigger {
                        expect: TriggerExpectation::ShouldLoad,
                    },
                    TrialKind::ShouldNotLoad => CaseKind::Trigger {
                        expect: TriggerExpectation::ShouldNotLoad,
                    },
                    TrialKind::Task => CaseKind::Task {
                        graders: Vec::new(),
                    },
                },
                fixtures: Vec::new(),
                stand_ins: Vec::new(),
                split: CaseSplit::Tuning,
            })
            .collect();
        let refs: Vec<&EvalCase> = cases.iter().collect();
        let shapes: Vec<CaseShape> = cases.iter().map(CaseShape::of).collect();
        let arms = vec![revision('a'), revision('b'), Arm::NoSkill];
        let work = PlannedWork::new(
            &on(&[HarnessId::ClaudeCode, HarnessId::Codex]),
            RunArms::of(&arms),
            &shapes,
            exactly(3),
        );
        let harnesses = [HarnessId::ClaudeCode, HarnessId::Codex];
        let all = RunCells::All;
        let first_pass = crate::eval_run::plan(&harnesses, &arms, &refs, 1, 3, &all);
        let confirm =
            crate::eval_run::plan(&harnesses, &arms, &refs, 4, 3 + CONFIRM_TRIALS, &all).len();
        assert_eq!(work.trials(), count(first_pass.len()));
        assert_eq!(work.confirm_up_to, count(confirm));

        // Every other planned trial, as Finish run would ask for.
        let only: BTreeSet<EvalCell> = first_pass
            .iter()
            .step_by(2)
            .map(|trial| trial.cell(&arms, &harnesses))
            .collect();
        let Arm::Revision(head) = arms[1].clone() else {
            panic!("the second arm is a version");
        };
        let start = EvalRunStart {
            resource_id: resource("skill"),
            head,
            baseline: None,
            harnesses: harnesses.to_vec(),
            uplift: true,
            depth: exactly(3),
            trigger: domain::eval_run::EvalTrigger::Manual,
            cases: Vec::new(),
            subject: RunSubject::Head,
            cells: RunCells::Only(only.clone()),
            models: domain::eval_suite::ModelPins::default(),
            stored: crate::eval_checks::StoredResults::Reuse,
        };
        let finishing = PlannedWork::of_start(&start, &shapes, &BTreeMap::new());
        let planned = crate::eval_run::plan(&harnesses, &arms, &refs, 1, 3, &start.cells);
        assert_eq!(planned.len(), only.len());
        assert_eq!(finishing.trials(), count(only.len()));
        assert_eq!(finishing.confirm_up_to, 0);
    }

    #[test]
    fn with_nothing_measured_the_defaults_give_a_range() {
        let work = PlannedWork::new(
            &on(&[HarnessId::ClaudeCode]),
            RunArms::of(&[revision('b')]),
            &thirteen(),
            RunDepth::QuickCheck,
        );
        let estimate = estimate(
            &work,
            &TrialStats::default(),
            &resource("skill"),
            Parallelism::ONE_PER_HARNESS,
        );
        // 5 × 15 s + 5 × 20 s + 3 × 120 s, plus 3 judge calls of 15 s; the trials widen by half.
        assert_eq!(
            estimate,
            RunEstimate {
                trials: 13,
                judge_calls: 3,
                confirm_up_to: 0,
                duration: Bounds {
                    low: secs(535 + 45),
                    high: secs(802 + 45) + Duration::from_millis(500),
                },
                tokens: Bounds {
                    low: 16 * FALLBACK_TOKENS_PER_TRIAL,
                    high: 13 * 45_000 + 3 * FALLBACK_TOKENS_PER_TRIAL,
                },
                measured: Measured::None,
                basis: None,
            }
        );
    }

    #[test]
    fn ten_measured_trials_make_one_figure() {
        let work = PlannedWork::new(
            &on(&[HarnessId::ClaudeCode]),
            RunArms::of(&[revision('b')]),
            &[shape(0, TrialKind::ShouldLoad, 0)],
            RunDepth::Standard,
        );
        let table = [
            (9, Measured::Range, secs(16), secs(24)),
            (10, Measured::Enough, secs(16), secs(16)),
        ];
        for (trials, measured, low, high) in table {
            let stats = TrialStats {
                rows: vec![row("skill", "sonnet", TrialKind::ShouldLoad, trials, 8)],
            };
            let estimate = estimate(
                &work,
                &stats,
                &resource("skill"),
                Parallelism::ONE_PER_HARNESS,
            );
            assert_eq!(
                (estimate.measured, estimate.duration),
                (measured, Bounds { low, high }),
                "{trials} measured"
            );
            assert_eq!(estimate.tokens.low, 2_000, "{trials} measured");
        }
    }

    #[test]
    fn a_skill_without_trials_falls_back_to_the_library_then_another_model() {
        let work = PlannedWork::new(
            &on(&[HarnessId::ClaudeCode]),
            RunArms::of(&[revision('b')]),
            &[shape(0, TrialKind::Task, 0)],
            RunDepth::QuickCheck,
        );
        let table = [
            (
                "the Library's trials on the same model",
                vec![
                    row("other", "sonnet", TrialKind::Task, 4, 60),
                    row("other", "opus", TrialKind::Task, 40, 90),
                ],
                secs(60),
                None,
            ),
            (
                "another model's, said so",
                vec![
                    row("other", "opus", TrialKind::Task, 40, 90),
                    row("other", "haiku", TrialKind::Task, 2, 30),
                ],
                secs(90),
                Some(ModelBasis {
                    harness: HarnessId::ClaudeCode,
                    model: "sonnet".to_owned(),
                    from: "opus".to_owned(),
                }),
            ),
            (
                "the skill's own once it has enough",
                vec![
                    row("skill", "sonnet", TrialKind::Task, 10, 100),
                    row("other", "sonnet", TrialKind::Task, 90, 10),
                ],
                secs(100),
                None,
            ),
        ];
        for (name, rows, low, basis) in table {
            let estimate = estimate(
                &work,
                &TrialStats { rows },
                &resource("skill"),
                Parallelism::ONE_PER_HARNESS,
            );
            assert_eq!(
                (estimate.duration.low, estimate.basis),
                (low, basis),
                "{name}"
            );
        }
    }

    #[test]
    fn harnesses_run_side_by_side_so_the_longest_harness_decides() {
        let work = PlannedWork::new(
            &on(&[HarnessId::ClaudeCode, HarnessId::Codex]),
            RunArms::of(&[revision('b')]),
            &[shape(0, TrialKind::ShouldLoad, 0)],
            exactly(4),
        );
        let table = [
            (Parallelism::ONE_PER_HARNESS, secs(60)),
            (
                Parallelism {
                    workers_per_harness: NonZeroU32::new(2).unwrap_or(NonZeroU32::MIN),
                },
                secs(30),
            ),
        ];
        for (parallelism, low) in table {
            let estimate = estimate(&work, &TrialStats::default(), &resource("s"), parallelism);
            assert_eq!(estimate.duration.low, low, "{parallelism:?}");
        }
    }

    #[test]
    fn time_left_follows_the_trials_that_ended_and_gives_up_past_one_and_a_half_times() {
        // Four should-load trials, measured at 10 s each: the run's estimate is 40 s.
        let work = PlannedWork::new(
            &on(&[HarnessId::ClaudeCode]),
            RunArms::of(&[revision('b')]),
            &[shape(0, TrialKind::ShouldLoad, 0)],
            exactly(4),
        );
        let stats = TrialStats {
            rows: vec![row("skill", "sonnet", TrialKind::ShouldLoad, 10, 10)],
        };
        let ended = |took: Option<u64>| FinishedTime {
            harness: HarnessId::ClaudeCode,
            kind: TrialKind::ShouldLoad,
            took: took.map(secs),
        };
        let two = Parallelism {
            workers_per_harness: NonZeroU32::new(2).unwrap_or(NonZeroU32::MIN),
        };
        let one = Parallelism::ONE_PER_HARNESS;
        let table = [
            ("nothing ended", vec![], one, 0, TimeLeft::About(secs(40))),
            (
                // 12 measured trials, 160 s: 13.333 s each for the 2 left.
                "two slow trials ended",
                vec![ended(Some(30)), ended(Some(30))],
                one,
                20,
                TimeLeft::About(Duration::from_millis(26_666)),
            ),
            (
                "an infrastructure failure ends a trial but measures nothing",
                vec![ended(None)],
                one,
                5,
                TimeLeft::About(secs(30)),
            ),
            ("two at once", vec![], two, 0, TimeLeft::About(secs(20))),
            (
                "exactly 1.5 times",
                vec![ended(Some(10))],
                one,
                60,
                TimeLeft::About(secs(30)),
            ),
            (
                "past 1.5 times",
                vec![ended(Some(10))],
                one,
                61,
                TimeLeft::LongerThanUsual,
            ),
        ];
        for (name, finished, parallelism, elapsed, left) in table {
            assert_eq!(
                time_left(
                    &work,
                    &finished,
                    &stats,
                    &resource("skill"),
                    parallelism,
                    secs(elapsed),
                ),
                left,
                "{name}"
            );
        }
    }

    #[test]
    fn a_later_pass_adds_to_the_run_and_ended_trials_leave_it() {
        let mut work = PlannedWork::new(
            &on(&[HarnessId::ClaudeCode]),
            RunArms::of(&[revision('b')]),
            &[
                shape(0, TrialKind::Task, 1),
                shape(1, TrialKind::ShouldLoad, 0),
            ],
            exactly(2),
        );
        work.extend(PlannedWork::new(
            &on(&[HarnessId::ClaudeCode]),
            RunArms::of(&[revision('b')]),
            &[shape(0, TrialKind::Task, 1)],
            exactly(1),
        ));
        let count = |work: &PlannedWork| -> Vec<(TrialKind, u32, u32)> {
            work.groups
                .iter()
                .map(|group| (group.kind, group.trials, group.judge_calls))
                .collect()
        };
        assert_eq!(
            count(&work),
            [(TrialKind::ShouldLoad, 2, 0), (TrialKind::Task, 3, 3)]
        );
        let task = FinishedTime {
            harness: HarnessId::ClaudeCode,
            kind: TrialKind::Task,
            took: Some(secs(100)),
        };
        assert_eq!(
            count(&work.after(&[task, task])),
            [(TrialKind::ShouldLoad, 2, 0), (TrialKind::Task, 1, 1)]
        );
    }
}
