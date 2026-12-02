//! The Run popover (E5; docs/evals-plan.md, "Run popover"): what the person chooses before a
//! run, every word the popover shows, and the run its choices start, as pure functions of the
//! card, so the copy is tested without a window.
//!
//! Run eval and ⌘R open it; it never starts a run alone. The footer's "Next run" and the
//! result page's stale line estimate the run the popover opens with, so every estimate on the
//! page counts what Run N trials would start.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use domain::eval_result::Arm;
use domain::eval_suite::{EvalEffort, ModelChoice};
use domain::harness::HarnessId;
use engine::eval_checks::{EvalRunStart, StoredResults, finish_run, manual_run};
use engine::eval_estimate::{self, Parallelism, PlannedWork, RunEstimate, TrialStats};
use engine::eval_overview::EvalSkillCard;
use engine::eval_reuse::cells_to_run;
use engine::eval_run::{EvalCell, ModelRefusal, RunDepth};
use gpui::SharedString;
use runtime::evals::{EvalHarness, run_models};
use runtime::harness_catalog::display_name;
use runtime::preferences::eval_setup::{EvalModel, EvalSetup};

use super::eval_setup::ModelPick;
use super::eval_sheet::capitalised;
use super::evals_presenters::{about_duration, token_range, trials};
use super::model_picker::{ModelCatalog, ModelCatalogs, ModelValue, with_effort};

pub(super) const TRIALS_ROW: &str = "How thorough";
pub(super) const CASES_ROW: &str = "Cases";
pub(super) const RUN_IN_ROW: &str = "Run in";
pub(super) const COMPARE_ROW: &str = "Compare";
pub(super) const CANCEL: &str = "Cancel";
pub(super) const DONE: &str = "Done";
pub(super) const CHANGE_MODEL: &str = "Change model";
/// A harness's button when no layer names a model: it runs on its own default.
pub(super) const OWN_MODEL: &str = "Its own model";
/// A run longer than this is never the default: the popover leads with its time.
const LONG_RUN: Duration = Duration::from_mins(30);

/// What runs go on, from Set up evals: each harness's model and effort, and how many trials go
/// at once (every harness side by side, each with its trials at once); and the models each
/// harness offers, to name them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunSetup {
    pub(super) models: BTreeMap<HarnessId, EvalModel>,
    pub(super) efforts: BTreeMap<HarnessId, EvalEffort>,
    pub(super) parallelism: Parallelism,
    pub(super) catalogs: ModelCatalogs,
}

impl RunSetup {
    /// `setup`'s choices, with `probed`'s models; no harness, one trial at a time, before
    /// evals are set up.
    pub(super) fn of(setup: Option<&EvalSetup>, probed: &[EvalHarness]) -> Self {
        let catalogs = ModelCatalogs::of(probed);
        match setup {
            Some(setup) => Self {
                models: setup.models().clone(),
                efforts: setup.efforts().clone(),
                parallelism: setup.parallelism(),
                catalogs,
            },
            None => Self {
                catalogs,
                ..Self::default()
            },
        }
    }

    /// The harnesses runs are offered in, in order.
    pub(super) fn harnesses(&self) -> Vec<HarnessId> {
        self.models.keys().copied().collect()
    }
}

impl Default for RunSetup {
    fn default() -> Self {
        Self {
            models: BTreeMap::new(),
            efforts: BTreeMap::new(),
            parallelism: Parallelism::ONE_PER_HARNESS,
            catalogs: ModelCatalogs::default(),
        }
    }
}

/// How many trials each case gets, as the popover offers it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Depth {
    QuickCheck,
    Standard,
}

impl Depth {
    const fn run_depth(self) -> RunDepth {
        match self {
            Self::QuickCheck => RunDepth::QuickCheck,
            Self::Standard => RunDepth::Standard,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::QuickCheck => "Quick check · 1 per case",
            Self::Standard => "Standard · 2 to 3 per case",
        }
    }
}

/// Which of the head's cases run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CaseChoice {
    All,
    /// The cases that failed in the latest result.
    Failed,
    /// The cases new or changed since the baseline.
    Changed,
}

/// One harness Set up evals chose, as the popover offers it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HarnessChoice {
    pub(super) harness: HarnessId,
    pub(super) ticked: bool,
    /// The model and effort for this run only; `None` runs on the eval's own.
    pub(super) choice: Option<ModelChoice>,
}

/// What the person chose in the open popover.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunChoices {
    pub(super) depth: Depth,
    pub(super) cases: CaseChoice,
    pub(super) harnesses: Vec<HarnessChoice>,
    /// Run again: every planned trial runs, stored results or not.
    pub(super) stored: StoredResults,
    /// Finish run: exactly the trials the stopped run is missing; the other rows don't apply.
    pub(super) finish: Option<EvalRunStart>,
}

impl RunChoices {
    /// What the popover opens with for `card`, offering `offered` (Set up evals' harnesses):
    /// a quick check until the skill has a result, then standard; every case; the harnesses
    /// the eval names a model or effort for (all of them when it names none), each on the
    /// eval's model and effort.
    #[must_use]
    pub(super) fn opening(card: &EvalSkillCard, offered: &[HarnessId]) -> Self {
        let named: Vec<HarnessId> = offered
            .iter()
            .copied()
            .filter(|harness| card.models.chooses(*harness))
            .collect();
        Self {
            depth: if card.ran_at_ms.is_none() && card.history.is_empty() {
                Depth::QuickCheck
            } else {
                Depth::Standard
            },
            cases: CaseChoice::All,
            harnesses: offered
                .iter()
                .map(|&harness| HarnessChoice {
                    harness,
                    ticked: named.is_empty() || named.contains(&harness),
                    choice: None,
                })
                .collect(),
            stored: StoredResults::Reuse,
            finish: None,
        }
    }

    /// Finish run: the popover set to the trials `card`'s stopped run is missing.
    #[must_use]
    pub(super) fn finishing(card: &EvalSkillCard, offered: &[HarnessId]) -> Option<Self> {
        Some(Self {
            finish: Some(finish_run(card)?),
            ..Self::opening(card, offered)
        })
    }

    /// Run standard under a quick check's result: the popover as it opens, set to Standard.
    #[must_use]
    pub(super) fn standard(card: &EvalSkillCard, offered: &[HarnessId]) -> Self {
        Self {
            depth: Depth::Standard,
            ..Self::opening(card, offered)
        }
    }

    /// Save and run quick check: the popover's opening choices set to a quick check, which
    /// starts without the popover (the sheet's footer already said what it takes).
    #[must_use]
    pub(super) fn quick_check(card: &EvalSkillCard, offered: &[HarnessId]) -> Self {
        Self {
            depth: Depth::QuickCheck,
            ..Self::opening(card, offered)
        }
    }

    /// The run these choices start on `card`; `None` with no harness ticked or no head.
    #[must_use]
    pub(super) fn start(&self, card: &EvalSkillCard) -> Option<EvalRunStart> {
        if let Some(finish) = &self.finish {
            return Some(finish.clone());
        }
        let ticked: Vec<HarnessId> = self
            .harnesses
            .iter()
            .filter(|choice| choice.ticked)
            .map(|choice| choice.harness)
            .collect();
        if ticked.is_empty() || card.cases.is_empty() {
            return None;
        }
        let mut start = manual_run(card, &ticked, self.depth.run_depth())?;
        start.cases = match self.cases {
            CaseChoice::All => Vec::new(),
            CaseChoice::Failed => card.failed_cases.clone(),
            CaseChoice::Changed => card.changed_cases.clone(),
        };
        for choice in self.harnesses.iter().filter(|choice| choice.ticked) {
            let Some(run_only) = &choice.choice else {
                continue;
            };
            if let Some(model) = &run_only.model {
                start.models.pin(choice.harness, model.clone());
            }
            if let Some(effort) = &run_only.effort {
                start.models.pin_effort(choice.harness, effort.clone());
            }
        }
        start.stored = self.stored;
        Some(start)
    }

    /// The row of `harness`, ticked, so the person can change its model (Change model).
    pub(super) fn tick(&mut self, harness: HarnessId) {
        if let Some(choice) = self
            .harnesses
            .iter_mut()
            .find(|choice| choice.harness == harness)
        {
            choice.ticked = true;
        }
    }

    /// `harness` runs on what its picker now holds (`value`). The model and effort go as one
    /// unit: changing only the effort pins the model shown too, so the harness doesn't fall
    /// back to its own model. A choice equal to what `card` and `setup` would run on is no
    /// run-only choice at all.
    pub(super) fn choose(
        &mut self,
        card: &EvalSkillCard,
        setup: &RunSetup,
        harness: HarnessId,
        value: &ModelValue,
    ) {
        let chosen = ModelChoice {
            model: match &value.pick {
                ModelPick::Chosen(model) => Some(model.clone()),
                ModelPick::Other | ModelPick::Unchosen => None,
            },
            effort: value.effort.clone(),
        };
        let default = default_choice(card, harness, setup).map_or_default(|(choice, _)| choice);
        if let Some(choice) = self
            .harnesses
            .iter_mut()
            .find(|choice| choice.harness == harness)
        {
            choice.choice = (chosen != default).then_some(chosen);
        }
    }
}

/// A run's start, the cells it runs (the rest reused) and what it takes.
#[derive(Clone, Debug)]
pub(super) struct PlannedRun {
    pub(super) start: EvalRunStart,
    pub(super) to_run: BTreeSet<EvalCell>,
    pub(super) estimate: RunEstimate,
}

/// Plans `start` on `card` as the runtime will: only the cells nothing stored fills, each
/// harness on its model and effort (`setup`'s when neither the run nor the eval names one),
/// estimated from `stats` with `setup`'s trials at once.
#[must_use]
pub(super) fn plan(
    card: &EvalSkillCard,
    start: EvalRunStart,
    setup: &RunSetup,
    stats: &TrialStats,
) -> PlannedRun {
    let to_run = cells_to_run(card, &start);
    let models = run_models(
        &card.models.overridden_by(&start.models),
        &start.harnesses,
        &setup.models,
        &setup.efforts,
    );
    let work = PlannedWork::reusing(
        &start,
        &card.cases,
        &runtime::evals::chosen_models(&models),
        &to_run,
    );
    let estimate = eval_estimate::estimate(&work, stats, &card.resource_id, setup.parallelism);
    PlannedRun {
        start,
        to_run,
        estimate,
    }
}

impl PlannedRun {
    /// Whether the run would run nothing: every cell is already stored.
    pub(super) fn is_up_to_date(&self) -> bool {
        self.to_run.is_empty() && self.start.stored == StoredResults::Reuse
    }

    /// Whether the baseline's trials are all reused, when the run has a baseline.
    pub(super) fn baseline_reused(&self) -> bool {
        self.start.baseline.as_ref().is_some_and(|baseline| {
            let arm = Arm::Revision(baseline.clone());
            self.to_run.iter().all(|cell| cell.arm != arm)
        })
    }

    /// "About 10–15 min · about 480k–680k tokens"; with nothing measured to go on, "First run:
    /// rough estimate · about 10–15 min · about 480k–680k tokens".
    fn time_and_tokens(&self) -> String {
        if self.estimate.measured == eval_estimate::Measured::None {
            return format!(
                "First run: rough estimate · {} · about {} tokens",
                about_duration(self.estimate.duration.low, self.estimate.duration.high),
                token_range(self.estimate.tokens.low, self.estimate.tokens.high)
            );
        }
        format!(
            "{} · about {} tokens",
            capitalised(&about_duration(
                self.estimate.duration.low,
                self.estimate.duration.high
            )),
            token_range(self.estimate.tokens.low, self.estimate.tokens.high)
        )
    }
}

/// "Up to date: every case ran on v3 in Claude Code 2.1.330."
#[must_use]
pub(super) fn up_to_date(card: &EvalSkillCard, start: &EvalRunStart) -> String {
    let version = card
        .head
        .as_ref()
        .map_or_else(String::new, |(_, number)| format!(" on v{number}"));
    let harnesses = start
        .harnesses
        .iter()
        .map(|harness| {
            card.run_on.get(harness).map_or_else(
                || display_name(*harness).to_owned(),
                |on| format!("{} {}", display_name(*harness), on.harness_version),
            )
        })
        .collect::<Vec<_>>()
        .join(" and ");
    format!("Up to date: every case ran{version} in {harnesses}.")
}

/// "Up to 8 more where results disagree": the third trials where two disagree and the
/// confirm trials where versions differ, which run only when they're needed.
#[must_use]
pub(super) fn more_where_results_disagree(count: u32) -> Option<String> {
    (count > 0).then(|| format!("up to {count} more where results disagree"))
}

/// The harnesses `start` runs in, by name: "Claude Code and Codex".
fn harness_names(harnesses: &[HarnessId]) -> String {
    harnesses
        .iter()
        .map(|harness| display_name(*harness))
        .collect::<Vec<_>>()
        .join(" and ")
}

/// "Claude Code doesn't know the model “sonet”."
#[must_use]
pub(super) fn model_refused(refusal: &ModelRefusal) -> String {
    format!(
        "{} doesn't know the model “{}”.",
        display_name(refusal.harness),
        refusal.model
    )
}

/// One option of a choice row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Choice<T> {
    pub(super) value: T,
    pub(super) label: SharedString,
    pub(super) selected: bool,
}

/// One harness of the Run in row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HarnessRow {
    pub(super) harness: HarnessId,
    pub(super) name: SharedString,
    pub(super) ticked: bool,
    /// Its model picker; only on a ticked harness.
    pub(super) picker: Option<RunPicker>,
}

/// A ticked harness's model picker in the Run in row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunPicker {
    /// The harness's models, with the ones this run, the eval and Set up evals name.
    pub(super) catalog: ModelCatalog,
    /// The model and effort this run is on.
    pub(super) value: ModelValue,
    /// The button: "Sonnet 5.5 · High", or "Its own model".
    pub(super) label: SharedString,
    /// Beside it, where that choice comes from when this run picked none: "the eval's model",
    /// "your default".
    pub(super) source: Option<&'static str>,
}

impl RunPicker {
    /// The button on a popover with one harness, which needs no checkbox: the model and where
    /// it comes from, "Haiku 5.5 · Medium (default)".
    pub(super) fn single_label(&self) -> SharedString {
        match self.source {
            Some("your default") => format!("{} (default)", self.label).into(),
            Some(source) => format!("{} ({source})", self.label).into(),
            None => self.label.clone(),
        }
    }
}

/// The popover's buttons.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum PopoverAction {
    /// Cancel and "Run 13 trials"; disabled with no harness ticked.
    Run { label: SharedString, enabled: bool },
    /// Nothing to run: Done, and "Run again · 13 trials" to run every trial anyway.
    UpToDate {
        line: SharedString,
        run_again: SharedString,
    },
}

/// The open popover, every line in words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunPopover {
    /// "Run eval on v3".
    pub(super) title: SharedString,
    /// Finish run: "The 6 trials the stopped run is missing." in place of the rows.
    pub(super) finishing: Option<SharedString>,
    pub(super) depths: Vec<Choice<Depth>>,
    pub(super) cases: Vec<Choice<CaseChoice>>,
    pub(super) harnesses: Vec<HarnessRow>,
    /// "v2 · results reused", only when the run compares two versions.
    pub(super) compare: Option<SharedString>,
    /// What this run does differently: another model, a judge that changed.
    pub(super) notes: Vec<SharedString>,
    /// The bold line: "About 10 min · about 120k tokens".
    pub(super) estimate: Option<SharedString>,
    /// Under it: a long run's quicker option, the trials that may follow, the usage limit.
    pub(super) details: Vec<SharedString>,
    pub(super) action: PopoverAction,
}

/// The model and effort `harness` runs on for `card` unless this run picks others, and where
/// they come from: the eval's `[models]` and `[efforts]`, else Set up evals'.
fn default_choice(
    card: &EvalSkillCard,
    harness: HarnessId,
    setup: &RunSetup,
) -> Option<(ModelChoice, &'static str)> {
    card.models.choice_for(harness).map_or_else(
        || {
            let choice = ModelChoice {
                model: setup
                    .models
                    .get(&harness)
                    .map(|model| model.as_str().to_owned()),
                effort: setup.efforts.get(&harness).cloned(),
            };
            (choice != ModelChoice::default()).then_some((choice, "your default"))
        },
        |choice| Some((choice, "the eval's model")),
    )
}

fn harness_row(card: &EvalSkillCard, choice: &HarnessChoice, setup: &RunSetup) -> HarnessRow {
    let harness = choice.harness;
    let picker = choice.ticked.then(|| {
        let default = default_choice(card, harness, setup);
        let (current, source) = choice.choice.clone().map_or_else(
            || {
                default.clone().map_or_else(
                    || (ModelChoice::default(), None),
                    |(choice, source)| (choice, Some(source)),
                )
            },
            |run_only| (run_only, None),
        );
        let mut catalog = setup.catalogs.catalog(harness);
        let named = [
            default.and_then(|(choice, _)| choice.model),
            setup
                .models
                .get(&harness)
                .map(|model| model.as_str().to_owned()),
            current.model.clone(),
        ];
        for model in named.iter().flatten() {
            catalog.offer(model);
        }
        let label = with_effort(
            current
                .model
                .as_deref()
                .map_or(OWN_MODEL, |model| catalog.name(model)),
            current.effort.as_ref(),
        );
        RunPicker {
            value: ModelValue {
                pick: current.model.map_or(ModelPick::Unchosen, ModelPick::Chosen),
                effort: current.effort,
            },
            label: label.into(),
            source,
            catalog,
        }
    });
    HarnessRow {
        harness,
        name: display_name(harness).into(),
        ticked: choice.ticked,
        picker,
    }
}

/// Another run a run started now waits for (docs/evals-plan.md, E5 "Another run is going"): the
/// skill it starts after, and about how long until it starts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct QueueAhead {
    pub(super) after: String,
    pub(super) wait: Option<std::time::Duration>,
}

/// The popover for `choices` on `card`: its rows, what the run takes on `setup`'s models
/// estimated from `stats`, and its buttons. While another run goes (`ahead`), the run queues:
/// "Queue 13 trials", "Starts after api-design, in about 6 min.".
#[must_use]
pub(super) fn run_popover(
    card: &EvalSkillCard,
    choices: &RunChoices,
    setup: &RunSetup,
    stats: &TrialStats,
    ahead: Option<&QueueAhead>,
) -> RunPopover {
    let title = card.head.as_ref().map_or_else(
        || "Run eval".to_owned(),
        |(_, number)| format!("Run eval on v{number}"),
    );
    let planned = choices
        .start(card)
        .map(|start| plan(card, start, setup, stats));
    let finishing = choices.finish.as_ref().map(|finish| {
        let missing = match &finish.cells {
            engine::eval_run::RunCells::Only(cells) => cells.len(),
            engine::eval_run::RunCells::All => 0,
        };
        let missing = u32::try_from(missing).unwrap_or(u32::MAX);
        format!("The {} the stopped run is missing.", trials(missing)).into()
    });
    let (depths, cases, harnesses) = if finishing.is_some() {
        (Vec::new(), Vec::new(), Vec::new())
    } else {
        rows(card, choices, setup)
    };
    let compare = planned.as_ref().and_then(|planned| {
        let baseline = planned.start.baseline.as_ref()?;
        let (_, number) = card
            .versions
            .iter()
            .chain(card.previous.iter())
            .find(|(revision, _)| revision == baseline)?;
        Some(if planned.baseline_reused() {
            format!("v{number} · results reused").into()
        } else {
            format!("v{number}").into()
        })
    });
    let Some(planned) = planned else {
        return RunPopover {
            title: title.into(),
            finishing,
            depths,
            cases,
            harnesses,
            compare,
            notes: Vec::new(),
            estimate: None,
            details: vec!["Choose an AI harness to run in.".into()],
            action: PopoverAction::Run {
                label: "Run 0 trials".into(),
                enabled: false,
            },
        };
    };
    if planned.is_up_to_date() {
        let again = RunChoices {
            stored: StoredResults::RunAgain,
            ..choices.clone()
        };
        let again = again
            .start(card)
            .map_or(0, |start| plan(card, start, setup, stats).estimate.trials);
        return RunPopover {
            title: title.into(),
            finishing,
            depths,
            cases,
            harnesses,
            compare,
            notes: Vec::new(),
            estimate: None,
            details: Vec::new(),
            action: PopoverAction::UpToDate {
                line: up_to_date(card, &planned.start).into(),
                run_again: format!("Run again · {}", trials(again)).into(),
            },
        };
    }
    let notes = run_notes(card, choices, setup, &planned);
    let details = run_details(card, choices, setup, stats, &planned, ahead);
    RunPopover {
        title: title.into(),
        finishing,
        depths,
        cases,
        harnesses,
        compare,
        notes,
        estimate: Some(planned.time_and_tokens().into()),
        details,
        action: PopoverAction::Run {
            label: format!(
                "{} {}",
                if ahead.is_some() { "Queue" } else { "Run" },
                trials(planned.estimate.trials)
            )
            .into(),
            enabled: true,
        },
    }
}

/// What the popover notes about `planned`: a model and effort this run alone uses, an estimate
/// from another model's trials, and tasks the judging model runs again. Models and efforts are
/// named as `setup`'s catalogs name them.
fn run_notes(
    card: &EvalSkillCard,
    choices: &RunChoices,
    setup: &RunSetup,
    planned: &PlannedRun,
) -> Vec<SharedString> {
    let mut notes: Vec<SharedString> = choices
        .harnesses
        .iter()
        .filter(|choice| choice.ticked && choices.finish.is_none())
        .filter_map(|choice| {
            let run_only = choice.choice.as_ref()?;
            let on = match (&run_only.model, &run_only.effort) {
                (None, Some(effort)) => format!("at {} effort", effort.label()),
                (model, effort) => format!(
                    "on {}",
                    setup
                        .catalogs
                        .choice(choice.harness, model.as_deref(), effort.as_ref())?
                ),
            };
            Some(format!("Runs once {on}. Compared only with runs {on}.").into())
        })
        .collect();
    if let Some(basis) = &planned.estimate.basis {
        notes.push(
            format!(
                "No trials on {} yet: estimated from {}.",
                setup.catalogs.name(basis.harness, &basis.model),
                setup.catalogs.name(basis.harness, &basis.from)
            )
            .into(),
        );
    }
    if let Some(delivered) = &card.delivered {
        let selected: Vec<&domain::eval_suite::CaseId> = card
            .cases
            .iter()
            .map(|case| &case.id)
            .filter(|id| planned.start.cases.is_empty() || planned.start.cases.contains(id))
            .collect();
        let rejudged = card
            .reusable
            .rejudged(delivered, &planned.start.harnesses)
            .into_iter()
            .filter(|case_id| selected.contains(case_id))
            .count();
        match rejudged {
            0 => {}
            1 => notes
                .push("1 task runs again: the judging model changed since the last run.".into()),
            count => notes.push(
                format!(
                    "The {count} tasks run again: the judging model changed since the last run."
                )
                .into(),
            ),
        }
    }
    notes
}

/// The lines under `planned`'s estimate: the run it queues behind (`ahead`), a quick check's
/// time when a standard run is long (planned on `setup` from `stats`), the confirm trials that
/// may follow, and what a usage limit does.
fn run_details(
    card: &EvalSkillCard,
    choices: &RunChoices,
    setup: &RunSetup,
    stats: &TrialStats,
    planned: &PlannedRun,
    ahead: Option<&QueueAhead>,
) -> Vec<SharedString> {
    let mut details: Vec<SharedString> = ahead
        .map(|ahead| super::run_strip::starts_after(&ahead.after, ahead.wait).into())
        .into_iter()
        .collect();
    if planned.estimate.duration.high > LONG_RUN
        && choices.depth == Depth::Standard
        && choices.finish.is_none()
    {
        let quick = RunChoices {
            depth: Depth::QuickCheck,
            ..choices.clone()
        };
        if let Some(quick) = quick.start(card) {
            let quick = plan(card, quick, setup, stats);
            details.push(
                format!(
                    "Standard in {}. A quick check takes {}.",
                    harness_names(&planned.start.harnesses),
                    about_duration(quick.estimate.duration.low, quick.estimate.duration.high)
                )
                .into(),
            );
        }
    }
    if let Some(more) = more_where_results_disagree(planned.estimate.confirm_up_to) {
        details.push(format!("Then {more}.").into());
    }
    details.push(
        format!(
            "If {} hits its usage limit, the run pauses until it resets.",
            planned
                .start
                .harnesses
                .iter()
                .map(|harness| display_name(*harness))
                .collect::<Vec<_>>()
                .join(" or ")
        )
        .into(),
    );
    details
}

/// The Trials, Cases and Run in rows; a case option only when it has cases.
fn rows(
    card: &EvalSkillCard,
    choices: &RunChoices,
    setup: &RunSetup,
) -> (Vec<Choice<Depth>>, Vec<Choice<CaseChoice>>, Vec<HarnessRow>) {
    let depths = [Depth::QuickCheck, Depth::Standard]
        .into_iter()
        .map(|depth| Choice {
            value: depth,
            label: depth.label().into(),
            selected: choices.depth == depth,
        })
        .collect();
    let mut cases = vec![Choice {
        value: CaseChoice::All,
        label: format!("All {}", card.cases.len()).into(),
        selected: choices.cases == CaseChoice::All,
    }];
    if !card.failed_cases.is_empty() {
        cases.push(Choice {
            value: CaseChoice::Failed,
            label: format!("{} that failed", card.failed_cases.len()).into(),
            selected: choices.cases == CaseChoice::Failed,
        });
    }
    if let (false, Some((_, number))) = (card.changed_cases.is_empty(), &card.previous) {
        cases.push(Choice {
            value: CaseChoice::Changed,
            label: format!("{} changed since v{number}", card.changed_cases.len()).into(),
            selected: choices.cases == CaseChoice::Changed,
        });
    }
    let harnesses = choices
        .harnesses
        .iter()
        .map(|choice| harness_row(card, choice, setup))
        .collect();
    (depths, cases, harnesses)
}

/// The result page's stale line, when the head's results ran on another harness version,
/// model or effort than a run would now: "Ran on Claude Code 2.1.329, now 2.1.331.", "Ran on
/// Claude Code · Haiku 5.5, now Opus 5.5 · High.", "Ran on Claude Code · Haiku 5.5 at High
/// effort, now at Max effort.", with "Run again · about 10 min" (which opens the popover)
/// estimated as the popover would open.
#[must_use]
pub(super) fn stale(
    card: &EvalSkillCard,
    offered: &[HarnessId],
    setup: &RunSetup,
    stats: &TrialStats,
) -> Option<(SharedString, SharedString)> {
    if card.stale.is_empty() {
        return None;
    }
    let line = card
        .stale
        .iter()
        .map(|stale| {
            let name = display_name(stale.harness);
            let (ran, now) = (&stale.ran, &stale.now);
            let model = |model: Option<&str>| {
                model.map_or_else(
                    || "its own model".to_owned(),
                    |model| setup.catalogs.name(stale.harness, model).to_owned(),
                )
            };
            let effort = |effort: Option<&EvalEffort>| {
                effort.map_or_else(
                    || "the default effort".to_owned(),
                    |effort| format!("{} effort", effort.label()),
                )
            };
            if ran.harness_version != now.harness_version {
                format!(
                    "Ran on {name} {}, now {}.",
                    ran.harness_version, now.harness_version
                )
            } else if ran.model != now.model {
                format!(
                    "Ran on {name} · {}, now {}.",
                    with_effort(&model(ran.model.as_deref()), ran.effort.as_ref()),
                    with_effort(&model(now.model.as_deref()), now.effort.as_ref())
                )
            } else {
                format!(
                    "Ran on {name} · {} at {}, now at {}.",
                    model(ran.model.as_deref()),
                    effort(ran.effort.as_ref()),
                    effort(now.effort.as_ref())
                )
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let start = RunChoices::opening(card, offered).start(card)?;
    let planned = plan(card, start, setup, stats);
    let action = format!(
        "Run again · {}",
        about_duration(
            planned.estimate.duration.low,
            planned.estimate.duration.high
        )
    );
    Some((line.into(), action.into()))
}

/// "Run standard · about 35 min" under a quick check's result: the standard run as the popover
/// opens it for Run standard, reusing the quick check's trials.
#[must_use]
pub(super) fn run_standard(
    card: &EvalSkillCard,
    offered: &[HarnessId],
    setup: &RunSetup,
    stats: &TrialStats,
) -> Option<SharedString> {
    let start = RunChoices::standard(card, offered).start(card)?;
    let planned = plan(card, start, setup, stats);
    Some(
        format!(
            "Run standard · {}",
            about_duration(
                planned.estimate.duration.low,
                planned.estimate.duration.high
            )
        )
        .into(),
    )
}
