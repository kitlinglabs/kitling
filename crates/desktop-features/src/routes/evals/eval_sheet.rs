//! The Add eval sheet's state and words (docs/evals-plan.md, Desktop): which cases each tab
//! holds, what Save would write, and every line the sheet shows. Pure, so it is tested without
//! a window; the view (`eval_sheet_view`) keeps one text field per case and reports each edit
//! here.
//!
//! A new eval is drafted from the skill's description; a skill that has cases opens them instead
//! (edit mode), each kept with its id so Save leaves its files as they are and replaces only an
//! edited prompt (`domain::eval_suite_reader::suite_files`).

use std::collections::BTreeMap;

use domain::eval_suite::{
    CaseId, CaseKind, EvalCase, EvalSuite, Grader, ModelPins, TrialKind, TriggerExpectation,
};
use domain::eval_suite_reader::{DraftCase, DraftKind};
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use engine::eval_estimate::{
    self, CaseShape, Parallelism, PlannedWork, RunArms, TrialStats, WithoutSkill,
};
use engine::eval_run::RunDepth;
use runtime::harness_catalog::display_name;
use runtime::preferences::eval_setup::EvalModel;

use super::eval_setup::{ModelSlot, SetupProblem};
use super::evals_presenters::{duration_range, trials};

pub(super) const DRAFTED: &str = "Drafted from the description. Edit or remove any before saving.";
pub(super) const READING: &str = "Reading the skill…";
pub(super) const DRAFTING: &str = "Drafting cases from the description…";
pub(super) const TRY_AGAIN: &str = "Try again";
pub(super) const CANCEL: &str = "Cancel";
pub(super) const SAVING: &str = "Saving…";
pub(super) const SAVE_AND_RUN_QUICK_CHECK: &str = "Save and run quick check";
pub(super) const ADD_CASE: &str = "Add a case";
pub(super) const ADD_TASK: &str = "Add a task";
pub(super) const PASSES_WHEN: &str = "Passes when";
pub(super) const PROMPT_PLACEHOLDER: &str = "What someone would ask";
pub(super) const PASSES_WHEN_PLACEHOLDER: &str = "One sentence a model checks the reply against";
/// A saved task whose graders aren't one judged sentence: they are kept as written.
pub(super) const OWN_GRADERS: &str = "Uses its own graders";
/// The tabs' accessible name.
pub(super) const TABS_LABEL: &str = "Kinds of case";

/// "Eval for frontend-design".
pub(super) fn title(name: &str) -> String {
    format!("Eval for {name}")
}

/// Why the draft failed, with the reason the drafter gave.
pub(super) fn draft_failed(reason: &str) -> String {
    format!(
        "Couldn't draft cases: {}. Write your own in the tabs below.",
        sentence(reason)
    )
}

/// Why the skill couldn't be read for its eval.
pub(super) fn read_failed(reason: &str) -> String {
    format!("Couldn't read this skill: {}.", sentence(reason))
}

/// Why Save didn't make a version.
pub(super) fn save_failed(reason: &str) -> String {
    format!("Couldn't save the eval: {}.", sentence(reason))
}

/// `reason` without its own closing period, so it ends one sentence.
fn sentence(reason: &str) -> &str {
    reason.trim().trim_end_matches('.')
}

/// "Saving makes v3".
pub(super) fn saving_makes(next_version: u32) -> String {
    format!("Saving makes v{next_version}")
}

/// "Save 13 cases"; only "Save" while there is none, as the button is off then.
pub(super) fn save_label(count: usize) -> String {
    match count {
        0 => "Save".to_owned(),
        1 => "Save 1 case".to_owned(),
        count => format!("Save {count} cases"),
    }
}

/// A case's remove button's accessible name: "Remove case 2".
pub(super) fn remove_label(position: usize) -> String {
    format!("Remove case {}", position + 1)
}

/// A case's prompt field's accessible name: "Case 2", or "Task 2 prompt" on the Tasks tab.
pub(super) fn prompt_label(tab: CaseTab, position: usize) -> String {
    match tab {
        CaseTab::Tasks => format!("Task {} prompt", position + 1),
        CaseTab::Should | CaseTab::ShouldNot => format!("Case {}", position + 1),
    }
}

/// A task's Passes when field's accessible name: "Task 2 passes when".
pub(super) fn passes_when_label(position: usize) -> String {
    format!("Task {} passes when", position + 1)
}

/// One tab of the sheet: a kind of case.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum CaseTab {
    #[default]
    Should,
    ShouldNot,
    Tasks,
}

impl CaseTab {
    pub(super) const ALL: [Self; 3] = [Self::Should, Self::ShouldNot, Self::Tasks];

    /// Its position among [`Self::ALL`].
    pub(super) const fn index(self) -> usize {
        match self {
            Self::Should => 0,
            Self::ShouldNot => 1,
            Self::Tasks => 2,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Should => "Should trigger",
            Self::ShouldNot => "Shouldn't trigger",
            Self::Tasks => "Tasks",
        }
    }

    /// "Should trigger · 5", or only the name while it holds no case.
    pub(super) fn label(self, count: usize) -> String {
        if count == 0 {
            self.name().to_owned()
        } else {
            format!("{} · {count}", self.name())
        }
    }

    /// The one grader a trigger tab's cases share; a task says its own.
    pub(super) const fn grader(self) -> Option<&'static str> {
        match self {
            Self::Should => Some("Grader: the skill loads."),
            Self::ShouldNot => Some("Grader: the skill doesn't load."),
            Self::Tasks => None,
        }
    }

    /// The add button's label.
    pub(super) const fn add_label(self) -> &'static str {
        match self {
            Self::Should | Self::ShouldNot => ADD_CASE,
            Self::Tasks => ADD_TASK,
        }
    }
}

/// What a case passes on besides its tab.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum PassesWhen {
    /// A trigger case: whether the skill loads.
    Trigger,
    /// A new task's one model-judged sentence, which the person edits.
    Sentence(String),
    /// A saved task's graders, kept as written: its judged sentence, or [`OWN_GRADERS`].
    Kept(String),
}

/// One case as the sheet edits it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SheetCase {
    /// The saved case it edits; `None` for a new one.
    pub(super) id: Option<domain::eval_suite::CaseId>,
    pub(super) prompt: String,
    pub(super) passes_when: PassesWhen,
}

impl SheetCase {
    const fn new(tab: CaseTab) -> Self {
        Self {
            id: None,
            prompt: String::new(),
            passes_when: match tab {
                CaseTab::Tasks => PassesWhen::Sentence(String::new()),
                CaseTab::Should | CaseTab::ShouldNot => PassesWhen::Trigger,
            },
        }
    }

    fn filled(&self) -> bool {
        !self.prompt.trim().is_empty()
    }
}

/// Every case of the sheet, by tab.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct SheetCases([Vec<SheetCase>; 3]);

impl SheetCases {
    /// The drafted cases, each in its tab, in the order drafted.
    pub(super) fn drafted(drafts: &[DraftCase]) -> Self {
        let mut cases = Self::default();
        for draft in drafts {
            let (tab, passes_when) = match &draft.kind {
                DraftKind::ShouldLoad => (CaseTab::Should, PassesWhen::Trigger),
                DraftKind::ShouldNotLoad => (CaseTab::ShouldNot, PassesWhen::Trigger),
                DraftKind::Task { passes_when } => (
                    CaseTab::Tasks,
                    PassesWhen::Sentence(passes_when.clone().unwrap_or_default()),
                ),
            };
            cases.0[tab.index()].push(SheetCase {
                id: draft.id.clone(),
                prompt: draft.prompt.clone(),
                passes_when,
            });
        }
        cases
    }

    /// The suite's cases, each kept with its id: a trigger case by what it expects, a task with
    /// its judged sentence when that is its one grader besides the skill loading.
    pub(super) fn saved(suite: &EvalSuite) -> Self {
        let mut cases = Self::default();
        for case in suite.cases() {
            let (tab, passes_when) = match &case.kind {
                CaseKind::Trigger {
                    expect: TriggerExpectation::ShouldLoad,
                } => (CaseTab::Should, PassesWhen::Trigger),
                CaseKind::Trigger {
                    expect: TriggerExpectation::ShouldNotLoad,
                } => (CaseTab::ShouldNot, PassesWhen::Trigger),
                CaseKind::Task { graders } => (
                    CaseTab::Tasks,
                    PassesWhen::Kept(
                        judged_sentence(graders).unwrap_or_else(|| OWN_GRADERS.to_owned()),
                    ),
                ),
            };
            cases.0[tab.index()].push(SheetCase {
                id: Some(case.id.clone()),
                prompt: case.prompt.clone(),
                passes_when,
            });
        }
        cases
    }

    /// The cases written so far, then `drafts`, each in its tab.
    fn with_drafted(&self, drafts: &[DraftCase]) -> Self {
        let mut drafted = Self::drafted(drafts);
        for (kept, added) in self.0.iter().zip(&mut drafted.0) {
            let mut cases: Vec<SheetCase> =
                kept.iter().filter(|case| case.filled()).cloned().collect();
            cases.append(added);
            *added = cases;
        }
        drafted
    }

    pub(super) fn cases(&self, tab: CaseTab) -> &[SheetCase] {
        &self.0[tab.index()]
    }

    /// Adds an empty case to `tab` and returns its position.
    pub(super) fn add(&mut self, tab: CaseTab) -> usize {
        let cases = &mut self.0[tab.index()];
        cases.push(SheetCase::new(tab));
        cases.len() - 1
    }

    /// Removes `tab`'s case at `position`; Save drops a saved one.
    pub(super) fn remove(&mut self, tab: CaseTab, position: usize) {
        let cases = &mut self.0[tab.index()];
        if position < cases.len() {
            cases.remove(position);
        }
    }

    pub(super) fn set_prompt(&mut self, tab: CaseTab, position: usize, prompt: &str) {
        if let Some(case) = self.0[tab.index()].get_mut(position) {
            prompt.clone_into(&mut case.prompt);
        }
    }

    /// Sets a new task's judged sentence; a saved task's graders stay as written.
    pub(super) fn set_passes_when(&mut self, position: usize, sentence: &str) {
        if let Some(SheetCase {
            passes_when: PassesWhen::Sentence(held),
            ..
        }) = self.0[CaseTab::Tasks.index()].get_mut(position)
        {
            sentence.clone_into(held);
        }
    }

    /// `tab`'s cases with a prompt: what Save writes of it.
    pub(super) fn filled(&self, tab: CaseTab) -> usize {
        self.cases(tab).iter().filter(|case| case.filled()).count()
    }

    /// Every case with a prompt.
    pub(super) fn filled_total(&self) -> usize {
        CaseTab::ALL.iter().map(|tab| self.filled(*tab)).sum()
    }

    /// What Save writes: every case with a prompt, trigger cases first, then tasks. A saved case
    /// keeps its id; a new task without a sentence passes when the reply says something.
    pub(super) fn drafts(&self) -> Vec<DraftCase> {
        CaseTab::ALL
            .iter()
            .flat_map(|tab| self.cases(*tab).iter().map(move |case| (*tab, case)))
            .filter(|(_, case)| case.filled())
            .map(|(tab, case)| DraftCase {
                id: case.id.clone(),
                prompt: case.prompt.trim().to_owned(),
                kind: match (tab, &case.passes_when) {
                    (CaseTab::Should, _) => DraftKind::ShouldLoad,
                    (CaseTab::ShouldNot, _) => DraftKind::ShouldNotLoad,
                    (CaseTab::Tasks, PassesWhen::Sentence(sentence)) => DraftKind::Task {
                        passes_when: Some(sentence.trim().to_owned())
                            .filter(|sentence| !sentence.is_empty()),
                    },
                    (CaseTab::Tasks, PassesWhen::Trigger | PassesWhen::Kept(_)) => {
                        DraftKind::Task { passes_when: None }
                    }
                },
            })
            .collect()
    }
}

/// A task's judged sentence, when that is its one grader besides the skill loading.
fn judged_sentence(graders: &[Grader]) -> Option<String> {
    let mut judged = None;
    for grader in graders {
        match grader {
            Grader::SkillLoaded {
                expect: TriggerExpectation::ShouldLoad,
            } => {}
            Grader::Judge { criterion } if judged.is_none() => judged = Some(criterion.clone()),
            _ => return None,
        }
    }
    judged
}

/// Where the sheet is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SheetPhase {
    /// Reading the skill's head: its description and any cases it has.
    Reading,
    /// Claude Code drafts cases from the description; Cancel stops it.
    Drafting,
    /// The person edits the cases.
    Editing,
    /// Save submitted the new version and waits for the Library.
    Saving,
}

/// What happens once Save made the version.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum AfterSave {
    /// The sheet closes on the skill.
    #[default]
    Close,
    /// The sheet closes and a quick check of the new version starts on the eval's models:
    /// the footer already said what it takes.
    RunQuickCheck,
}

/// What went wrong, shown over the tabs until the next try.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum SheetProblem {
    /// The skill couldn't be read; Try again reads it again. Nothing can be saved without it.
    Read(String),
    /// Nothing was drafted; Try again drafts again, and the tabs stay editable.
    Draft(String),
    /// Save made no version, in words; the edits stay.
    Save(String),
}

impl SheetProblem {
    /// The alert's words.
    pub(super) fn message(&self) -> String {
        match self {
            Self::Read(reason) => read_failed(reason),
            Self::Draft(reason) => draft_failed(reason),
            Self::Save(message) => message.clone(),
        }
    }

    /// Whether Try again can fix it.
    pub(super) const fn retries(&self) -> bool {
        matches!(self, Self::Read(_) | Self::Draft(_))
    }
}

/// The sheet's state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SheetModel {
    pub(super) name: String,
    /// The version Save makes.
    pub(super) next_version: u32,
    pub(super) phase: SheetPhase,
    pub(super) problem: Option<SheetProblem>,
    pub(super) tab: CaseTab,
    pub(super) cases: SheetCases,
    /// The cases as saved, in edit mode; Save waits for a change to them.
    saved: Option<SheetCases>,
    /// Whether the cases shown were drafted.
    drafted: bool,
    /// The harnesses and models Save writes into `evals/config.toml`.
    pub(super) models: SheetModels,
    /// What the Save in flight does once it lands.
    pub(super) after_save: AfterSave,
}

impl SheetModel {
    /// The sheet for `name`, whose head is version `head_version`, reading it.
    pub(super) fn new(name: &str, head_version: u32) -> Self {
        Self {
            name: name.to_owned(),
            next_version: head_version.saturating_add(1),
            phase: SheetPhase::Reading,
            problem: None,
            tab: CaseTab::default(),
            cases: SheetCases::default(),
            saved: None,
            drafted: false,
            models: SheetModels::default(),
            after_save: AfterSave::default(),
        }
    }

    /// The head was read: a suite with cases opens them; otherwise the sheet drafts.
    /// Returns whether to start drafting.
    pub(super) fn read(&mut self, read: Result<Option<&EvalSuite>, String>) -> bool {
        match read {
            Ok(Some(suite)) if !suite.cases().is_empty() => {
                let cases = SheetCases::saved(suite);
                self.saved = Some(cases.clone());
                self.cases = cases;
                self.problem = None;
                self.phase = SheetPhase::Editing;
                false
            }
            Ok(_) => {
                self.problem = None;
                self.phase = SheetPhase::Drafting;
                true
            }
            Err(reason) => {
                self.problem = Some(SheetProblem::Read(reason));
                false
            }
        }
    }

    /// Try again after a failed draft: drafting starts again.
    pub(super) fn draft_again(&mut self) {
        self.problem = None;
        self.phase = SheetPhase::Drafting;
    }

    /// The draft answered. Drafted cases join any the person already wrote; a failure leaves
    /// the tabs to fill by hand, with one empty case to start from.
    pub(super) fn drafted(&mut self, drafted: Result<Vec<DraftCase>, String>) {
        self.phase = SheetPhase::Editing;
        match drafted {
            Ok(drafts) => {
                self.problem = None;
                self.drafted = true;
                self.cases = self.cases.with_drafted(&drafts);
            }
            Err(reason) => {
                self.problem = Some(SheetProblem::Draft(reason));
                if CaseTab::ALL
                    .iter()
                    .all(|tab| self.cases.cases(*tab).is_empty())
                {
                    self.cases.add(self.tab);
                }
            }
        }
    }

    /// Save was submitted, to do `after` once it lands.
    pub(super) fn saving(&mut self, after: AfterSave) {
        self.problem = None;
        self.phase = SheetPhase::Saving;
        self.after_save = after;
    }

    /// The footer's primary button: Save and run quick check for a first eval, Save once the
    /// eval has saved cases (the other one sits beside it).
    pub(super) const fn primary_save(&self) -> AfterSave {
        if self.saved.is_none() {
            AfterSave::RunQuickCheck
        } else {
            AfterSave::Close
        }
    }

    /// Save made no version: the edits stay, with `message` saying why.
    pub(super) fn save_failed(&mut self, message: String) {
        self.phase = SheetPhase::Editing;
        self.problem = Some(SheetProblem::Save(message));
    }

    /// The line under the title.
    pub(super) fn subtitle(&self) -> Option<&'static str> {
        (self.drafted && self.shows_cases()).then_some(DRAFTED)
    }

    /// The busy line while reading or drafting.
    pub(super) const fn busy(&self) -> Option<&'static str> {
        match (self.phase, &self.problem) {
            (SheetPhase::Reading, None) => Some(READING),
            (SheetPhase::Drafting, _) => Some(DRAFTING),
            _ => None,
        }
    }

    /// Whether the tabs and their cases show: once drafting ended, or the cases were read.
    pub(super) const fn shows_cases(&self) -> bool {
        matches!(self.phase, SheetPhase::Editing | SheetPhase::Saving)
    }

    /// Cases Save writes.
    pub(super) fn save_count(&self) -> usize {
        self.cases.filled_total()
    }

    /// Whether Save can start: a case to write, nothing in flight, valid models, and in edit
    /// mode a change to the cases or the models.
    pub(super) fn can_save(&self) -> bool {
        self.phase == SheetPhase::Editing
            && self.save_count() > 0
            && self.models.chosen().is_ok()
            && (self.saved.as_ref() != Some(&self.cases) || self.models.changed())
    }

    /// `tab`'s label, counting the cases Save writes.
    pub(super) fn tab_label(&self, tab: CaseTab) -> String {
        tab.label(self.cases.filled(tab))
    }
}

/// The footer's Change button.
pub(super) const CHANGE_MODELS: &str = "Change";
/// Change's accessible name.
pub(super) const CHANGE_MODELS_LABEL: &str = "Change this eval's AI harnesses and models";
/// The model editor's title.
pub(super) const MODELS_TITLE: &str = "This eval runs on";
/// What the model editor's choices change.
pub(super) const MODELS_DETAIL: &str =
    "Saved in this eval's evals/config.toml when you save. Set up evals stays as it is.";
/// Closes the model editor.
pub(super) const MODELS_DONE: &str = "Done";

/// A model field's accessible name: "Model for Claude Code".
pub(super) fn sheet_model_label(harness: HarnessId) -> String {
    format!("Model for {}", display_name(harness))
}

/// One harness the eval can run in, and the model it runs on there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SheetModelRow {
    pub(super) harness: HarnessId,
    pub(super) ticked: bool,
    pub(super) model: String,
}

/// This eval's harnesses and models (`[models]` in `evals/config.toml`): it starts from the
/// eval's own, adding Set up evals' model for each set-up harness it names none for, and Save
/// writes exactly the ticked rows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct SheetModels {
    pub(super) rows: Vec<SheetModelRow>,
    /// What Save would have written before any change here.
    opened: BTreeMap<HarnessId, String>,
    /// The editor under the footer line is open.
    pub(super) editing: bool,
}

impl SheetModels {
    /// The eval's `pins`, then Set up evals' `setup` model for each harness they don't name.
    pub(super) fn new(setup: &BTreeMap<HarnessId, EvalModel>, pins: &ModelPins) -> Self {
        let mut models: BTreeMap<HarnessId, String> = setup
            .iter()
            .map(|(harness, model)| (*harness, model.as_str().to_owned()))
            .collect();
        models.extend(
            pins.pinned()
                .map(|(harness, model)| (harness, model.to_owned())),
        );
        Self {
            rows: models
                .iter()
                .map(|(harness, model)| SheetModelRow {
                    harness: *harness,
                    ticked: true,
                    model: model.clone(),
                })
                .collect(),
            opened: models,
            editing: false,
        }
    }

    /// Ticks or unticks `harness`.
    pub(super) fn toggle(&mut self, harness: HarnessId, ticked: bool) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.harness == harness) {
            row.ticked = ticked;
        }
    }

    /// Sets the model typed for `harness`.
    pub(super) fn set_model(&mut self, harness: HarnessId, model: &str) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.harness == harness) {
            model.clone_into(&mut row.model);
        }
    }

    /// The models Save writes, or why it can't: no harness ticked, or a model that isn't one.
    ///
    /// # Errors
    ///
    /// Returns the problems in row order, the harness list's first.
    pub(super) fn chosen(&self) -> Result<BTreeMap<HarnessId, String>, Vec<SetupProblem>> {
        let mut problems = Vec::new();
        let ticked: Vec<&SheetModelRow> = self.rows.iter().filter(|row| row.ticked).collect();
        // No rows at all (not set up, no models named) writes none; rows all unticked can't.
        if ticked.is_empty() && !self.rows.is_empty() {
            problems.push(SetupProblem::NoHarness);
        }
        let mut models = BTreeMap::new();
        for row in ticked {
            match EvalModel::new(row.model.trim()) {
                Ok(model) => {
                    models.insert(row.harness, model.as_str().to_owned());
                }
                Err(error) => problems.push(SetupProblem::BadModel(
                    ModelSlot::Harness(row.harness),
                    error,
                )),
            }
        }
        if problems.is_empty() {
            Ok(models)
        } else {
            Err(problems)
        }
    }

    /// Whether Save would write other models than the sheet opened with.
    pub(super) fn changed(&self) -> bool {
        self.chosen().is_ok_and(|models| models != self.opened)
    }

    /// The footer line: a quick check of `cases` on the ticked harnesses with `parallelism`
    /// trials at once, "13 trials · about 10 min · Claude Code, sonnet"; `None` without a case
    /// or a ticked harness.
    pub(super) fn footer_line(
        &self,
        cases: &[CaseShape],
        stats: &TrialStats,
        parallelism: Parallelism,
        resource_id: &ResourceId,
    ) -> Option<String> {
        let ticked: Vec<&SheetModelRow> = self.rows.iter().filter(|row| row.ticked).collect();
        if cases.is_empty() || ticked.is_empty() {
            return None;
        }
        let harnesses: Vec<(HarnessId, Option<String>)> = ticked
            .iter()
            .map(|row| {
                let model = row.model.trim();
                (row.harness, (!model.is_empty()).then(|| model.to_owned()))
            })
            .collect();
        let work = PlannedWork::new(
            &harnesses,
            RunArms {
                versions: 1,
                without_skill: WithoutSkill::Skipped,
            },
            cases,
            RunDepth::QuickCheck,
        );
        let estimate = eval_estimate::estimate(&work, stats, resource_id, parallelism);
        let runs_on = ticked
            .iter()
            .map(|row| {
                let model = row.model.trim();
                if model.is_empty() {
                    display_name(row.harness).to_owned()
                } else {
                    format!("{}, {model}", display_name(row.harness))
                }
            })
            .collect::<Vec<_>>()
            .join(" · ");
        Some(format!(
            "{} · about {} · {runs_on}",
            trials(estimate.trials),
            duration_range(estimate.duration.low, estimate.duration.high)
        ))
    }
}

impl SheetCases {
    /// The shape of each case Save writes, for the estimate: a saved task keeps its own
    /// judged graders (from `suite`), a new one is judged once when it says when it passes.
    pub(super) fn shapes(&self, suite: Option<&EvalSuite>) -> Vec<CaseShape> {
        self.drafts()
            .into_iter()
            .enumerate()
            .filter_map(|(index, draft)| {
                let saved = draft
                    .id
                    .as_ref()
                    .and_then(|id| suite?.cases().iter().find(|case| case.id == *id));
                let (kind, judge_calls) = match &draft.kind {
                    DraftKind::ShouldLoad => (TrialKind::ShouldLoad, 0),
                    DraftKind::ShouldNotLoad => (TrialKind::ShouldNotLoad, 0),
                    DraftKind::Task { passes_when } => (
                        TrialKind::Task,
                        if passes_when.is_some() {
                            1
                        } else {
                            saved.map_or(0, EvalCase::judge_calls)
                        },
                    ),
                };
                let id = draft
                    .id
                    .or_else(|| CaseId::try_new(format!("new-case-{index}")).ok())?;
                Some(CaseShape {
                    id,
                    kind,
                    judge_calls,
                })
            })
            .collect()
    }
}
