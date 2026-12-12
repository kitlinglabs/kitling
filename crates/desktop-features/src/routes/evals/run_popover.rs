//! The Run popover (E5; architecture docs, "Run popover"): what the person chooses before a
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
pub(super) use crate::presenters::CANCEL;
pub(super) const DONE: &str = "Done";
pub(super) const CHANGE_MODEL: &str = "Change model";
pub(super) const OWN_MODEL: &str = "Its own model";
/// A run longer than this is never the default: the popover leads with its time.
const LONG_RUN: Duration = Duration::from_mins(30);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunSetup {
    pub(super) models: BTreeMap<HarnessId, EvalModel>,
    pub(super) efforts: BTreeMap<HarnessId, EvalEffort>,
    pub(super) parallelism: Parallelism,
    pub(super) catalogs: ModelCatalogs,
}

impl RunSetup {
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
            Self::QuickCheck => "Quick check (1 per case)",
            Self::Standard => "Standard (2 to 3 per case)",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CaseChoice {
    All,
    Failed,
    Changed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HarnessChoice {
    pub(super) harness: HarnessId,
    pub(super) ticked: bool,
    pub(super) choice: Option<ModelChoice>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunChoices {
    pub(super) depth: Depth,
    pub(super) cases: CaseChoice,
    pub(super) harnesses: Vec<HarnessChoice>,
    pub(super) stored: StoredResults,
    /// Finish run: exactly the trials the stopped run is missing; the other rows don't apply.
    pub(super) finish: Option<EvalRunStart>,
}

impl RunChoices {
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

    #[must_use]
    pub(super) fn finishing(card: &EvalSkillCard, offered: &[HarnessId]) -> Option<Self> {
        Some(Self {
            finish: Some(finish_run(card)?),
            ..Self::opening(card, offered)
        })
    }

    #[must_use]
    pub(super) fn standard(card: &EvalSkillCard, offered: &[HarnessId]) -> Self {
        Self {
            depth: Depth::Standard,
            ..Self::opening(card, offered)
        }
    }

    #[must_use]
    pub(super) fn quick_check(card: &EvalSkillCard, offered: &[HarnessId]) -> Self {
        Self {
            depth: Depth::QuickCheck,
            ..Self::opening(card, offered)
        }
    }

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

#[derive(Clone, Debug)]
pub(super) struct PlannedRun {
    pub(super) start: EvalRunStart,
    pub(super) to_run: BTreeSet<EvalCell>,
    pub(super) estimate: RunEstimate,
}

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
    pub(super) fn is_up_to_date(&self) -> bool {
        self.to_run.is_empty() && self.start.stored == StoredResults::Reuse
    }

    pub(super) fn baseline_reused(&self) -> bool {
        self.start.baseline.as_ref().is_some_and(|baseline| {
            let arm = Arm::Revision(baseline.clone());
            self.to_run.iter().all(|cell| cell.arm != arm)
        })
    }

    fn time_and_tokens(&self) -> String {
        if self.estimate.measured == eval_estimate::Measured::None {
            return format!(
                "First run: rough estimate, {}, about {} tokens",
                about_duration(self.estimate.duration.low, self.estimate.duration.high),
                token_range(self.estimate.tokens.low, self.estimate.tokens.high)
            );
        }
        format!(
            "{}, about {} tokens",
            capitalised(&about_duration(
                self.estimate.duration.low,
                self.estimate.duration.high
            )),
            token_range(self.estimate.tokens.low, self.estimate.tokens.high)
        )
    }
}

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Choice<T> {
    pub(super) value: T,
    pub(super) label: SharedString,
    pub(super) selected: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HarnessRow {
    pub(super) harness: HarnessId,
    pub(super) name: SharedString,
    pub(super) ticked: bool,
    pub(super) picker: Option<RunPicker>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunPicker {
    pub(super) catalog: ModelCatalog,
    pub(super) value: ModelValue,
    pub(super) label: SharedString,
    pub(super) source: Option<&'static str>,
}

impl RunPicker {
    pub(super) fn single_label(&self) -> SharedString {
        match self.source {
            Some("your default") => format!("{} (default)", self.label).into(),
            Some(source) => format!("{} ({source})", self.label).into(),
            None => self.label.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum PopoverAction {
    Run {
        label: SharedString,
        enabled: bool,
    },
    UpToDate {
        line: SharedString,
        run_again: SharedString,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RunPopover {
    pub(super) title: SharedString,
    pub(super) finishing: Option<SharedString>,
    pub(super) depths: Vec<Choice<Depth>>,
    pub(super) cases: Vec<Choice<CaseChoice>>,
    pub(super) harnesses: Vec<HarnessRow>,
    /// "v2 (results reused)", only when the run compares two versions.
    pub(super) compare: Option<SharedString>,
    pub(super) notes: Vec<SharedString>,
    pub(super) estimate: Option<SharedString>,
    pub(super) details: Vec<SharedString>,
    pub(super) action: PopoverAction,
}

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct QueueAhead {
    pub(super) after: String,
    pub(super) wait: Option<std::time::Duration>,
}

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
            format!("v{number} (results reused)").into()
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
                run_again: format!("Run again ({})", trials(again)).into(),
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
                    "Ran on {name} with {}, now {}.",
                    with_effort(&model(ran.model.as_deref()), ran.effort.as_ref()),
                    with_effort(&model(now.model.as_deref()), now.effort.as_ref())
                )
            } else {
                format!(
                    "Ran on {name} with {} at {}, now at {}.",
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
        "Run again ({})",
        about_duration(
            planned.estimate.duration.low,
            planned.estimate.duration.high
        )
    );
    Some((line.into(), action.into()))
}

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
            "Run standard ({})",
            about_duration(
                planned.estimate.duration.low,
                planned.estimate.duration.high
            )
        )
        .into(),
    )
}
