//! The Add eval sheet's state and words: which cases
//! each section of its one list holds, what Save would write, and every line the sheet shows.
//! Pure, so it is tested without a window; the view (`eval_sheet_view`) keeps one text field
//! per case and reports each edit here.
//!
//! A new eval is drafted from the skill's `SKILL.md`; the person can write their own cases
//! meanwhile, and drafted ones join them. A skill that has cases opens them instead (edit
//! mode), each kept with its id so Save leaves its files as they are and replaces only an
//! edited prompt (`domain::eval_suite_reader::suite_files`).

use std::collections::BTreeMap;
use std::time::Duration;

use domain::eval_suite::{
    CaseFixture, CaseId, CaseKind, EvalCase, EvalEffort, EvalSuite, Grader, ModelPins, TrialKind,
    TriggerExpectation,
};
use domain::eval_suite_reader::{DraftCase, DraftKind, FileCheck};
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use engine::eval_estimate::{
    self, CaseShape, Parallelism, PlannedWork, RunArms, TrialStats, WithoutSkill,
};
use engine::eval_run::RunDepth;
use runtime::harness_catalog::display_name;
use runtime::preferences::eval_setup::EvalModel;

use super::eval_setup::{ModelSlot, SetupProblem};
use super::evals_presenters::{about_duration, trials};
use super::model_picker::ModelCatalogs;

pub(super) const DRAFTED: &str = "Drafted from SKILL.md. Edit or remove any before saving.";
/// Why the sheet opens on an empty case rather than drafting: nothing can draft here.
pub(super) const NO_DRAFTER: &str = "Drafting needs Claude Code, which isn't installed here.";
pub(super) const READING: &str = "Reading the skill…";
pub(super) const TAKING_LONGER: &str = "Taking longer than usual.";
pub(super) const WRITE_YOUR_OWN: &str = "Write your own cases";
pub(super) const TRY_AGAIN: &str = "Try again";
pub(super) const CANCEL: &str = "Cancel";
pub(super) const SAVING: &str = "Saving…";
pub(super) const SAVE_AND_RUN_QUICK_CHECK: &str = "Save and run quick check";
pub(super) const ADD_CASE: &str = "Add a case";
pub(super) const ADD_TASK: &str = "Add a task";
pub(super) const PASSES_WHEN: &str = "Passes when";
pub(super) const FILES: &str = "Files";
pub(super) const PASSES_WHEN_EMPTY: &str = "Say what a good result does.";
pub(super) const PROMPT_PLACEHOLDER: &str = "What someone would ask";
pub(super) const PASSES_WHEN_PLACEHOLDER: &str = "One sentence a model checks the reply against";
pub(super) const OWN_GRADERS: &str = "Uses its own graders";

pub(super) const ELAPSED_AFTER: Duration = Duration::from_secs(5);
pub(super) const USUALLY_UNDER: Duration = Duration::from_secs(60);

pub(super) fn title(name: &str) -> String {
    format!("Eval for {name}")
}

pub(super) const DRAFTING: &str = "Drafting cases from SKILL.md…";

pub(super) fn drafting_line(elapsed: Duration) -> String {
    if elapsed < ELAPSED_AFTER {
        return DRAFTING.to_owned();
    }
    let seconds = elapsed.as_secs();
    format!(
        "Drafting cases from SKILL.md · {}:{:02}",
        seconds / 60,
        seconds % 60
    )
}

pub(super) fn drafting_note(elapsed: Duration, model: Option<&str>) -> String {
    if elapsed >= USUALLY_UNDER {
        return TAKING_LONGER.to_owned();
    }
    model.map_or_else(
        || "Usually under a minute.".to_owned(),
        |model| {
            format!(
                "Usually under a minute, on {} · {model}.",
                display_name(HarnessId::ClaudeCode)
            )
        },
    )
}

pub(super) fn draft_failed(reason: &str) -> String {
    format!("Couldn't draft cases: {}.", sentence(reason))
}

pub(super) fn read_failed(reason: &str) -> String {
    format!("Couldn't read this skill: {}.", sentence(reason))
}

pub(super) fn save_failed(reason: &str) -> String {
    format!("Couldn't save the eval: {}.", sentence(reason))
}

fn sentence(reason: &str) -> &str {
    reason.trim().trim_end_matches('.')
}

pub(super) fn saving_makes(next_version: u32) -> String {
    format!("Saving makes v{next_version}")
}

pub(super) fn save_label(count: usize) -> String {
    match count {
        0 => "Save".to_owned(),
        1 => "Save 1 case".to_owned(),
        count => format!("Save {count} cases"),
    }
}

pub(super) fn remove_label(section: CaseSection, position: usize) -> String {
    format!("Remove {}", case_name(section, position))
}

pub(super) fn prompt_label(section: CaseSection, position: usize) -> String {
    let name = case_name(section, position);
    match section {
        CaseSection::Tasks => format!("{} prompt", capitalised(&name)),
        CaseSection::Should | CaseSection::ShouldNot => capitalised(&name),
    }
}

fn case_name(section: CaseSection, position: usize) -> String {
    let number = position + 1;
    match section {
        CaseSection::Should => format!("should-load case {number}"),
        CaseSection::ShouldNot => format!("shouldn't-load case {number}"),
        CaseSection::Tasks => format!("task {number}"),
    }
}

pub(super) fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

pub(super) fn passes_when_label(position: usize) -> String {
    format!("Task {} passes when", position + 1)
}

pub(super) fn files_line(fixtures: &[CaseFixture]) -> Option<String> {
    (!fixtures.is_empty()).then(|| {
        fixtures
            .iter()
            .map(|fixture| fixture.path.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum CaseSection {
    #[default]
    Should,
    ShouldNot,
    Tasks,
}

impl CaseSection {
    pub(super) const ALL: [Self; 3] = [Self::Should, Self::ShouldNot, Self::Tasks];

    pub(super) const fn index(self) -> usize {
        match self {
            Self::Should => 0,
            Self::ShouldNot => 1,
            Self::Tasks => 2,
        }
    }

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Should => "Should load the skill",
            Self::ShouldNot => "Shouldn't load it",
            Self::Tasks => "Tasks",
        }
    }

    pub(super) fn label(self, count: usize) -> String {
        format!("{}, {count}", self.name())
    }

    pub(super) const fn add_label(self) -> &'static str {
        match self {
            Self::Should | Self::ShouldNot => ADD_CASE,
            Self::Tasks => ADD_TASK,
        }
    }

    pub(super) const fn add_accessible_label(self) -> &'static str {
        match self {
            Self::Should => "Add a case that should load the skill",
            Self::ShouldNot => "Add a case that shouldn't load it",
            Self::Tasks => ADD_TASK,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum PassesWhen {
    Trigger,
    Sentence(String),
    Kept(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SheetCase {
    pub(super) id: Option<domain::eval_suite::CaseId>,
    pub(super) prompt: String,
    pub(super) passes_when: PassesWhen,
    pub(super) files: Vec<CaseFixture>,
    checks: Vec<FileCheck>,
}

impl SheetCase {
    const fn new(section: CaseSection) -> Self {
        Self {
            id: None,
            prompt: String::new(),
            passes_when: match section {
                CaseSection::Tasks => PassesWhen::Sentence(String::new()),
                CaseSection::Should | CaseSection::ShouldNot => PassesWhen::Trigger,
            },
            files: Vec::new(),
            checks: Vec::new(),
        }
    }

    fn filled(&self) -> bool {
        !self.prompt.trim().is_empty()
    }

    pub(super) fn lacks_passes_when(&self) -> bool {
        self.filled()
            && matches!(&self.passes_when, PassesWhen::Sentence(sentence) if sentence.trim().is_empty())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct SheetCases([Vec<SheetCase>; 3]);

impl SheetCases {
    #[cfg(test)]
    pub(super) fn drafted(drafts: &[DraftCase]) -> Self {
        let mut cases = Self::default();
        cases.append(drafts);
        cases
    }

    pub(super) fn saved(suite: &EvalSuite) -> Self {
        let mut cases = Self::default();
        for case in suite.cases() {
            let (section, passes_when) = match &case.kind {
                CaseKind::Trigger {
                    expect: TriggerExpectation::ShouldLoad,
                } => (CaseSection::Should, PassesWhen::Trigger),
                CaseKind::Trigger {
                    expect: TriggerExpectation::ShouldNotLoad,
                } => (CaseSection::ShouldNot, PassesWhen::Trigger),
                CaseKind::Task { graders } => (
                    CaseSection::Tasks,
                    PassesWhen::Kept(
                        judged_sentence(graders).unwrap_or_else(|| OWN_GRADERS.to_owned()),
                    ),
                ),
            };
            cases.0[section.index()].push(SheetCase {
                id: Some(case.id.clone()),
                prompt: case.prompt.clone(),
                passes_when,
                files: case.fixtures.clone(),
                checks: Vec::new(),
            });
        }
        cases
    }

    pub(super) fn append(&mut self, drafts: &[DraftCase]) {
        for draft in drafts {
            let (section, passes_when, files, checks) = match &draft.kind {
                DraftKind::ShouldLoad => (
                    CaseSection::Should,
                    PassesWhen::Trigger,
                    Vec::new(),
                    Vec::new(),
                ),
                DraftKind::ShouldNotLoad => (
                    CaseSection::ShouldNot,
                    PassesWhen::Trigger,
                    Vec::new(),
                    Vec::new(),
                ),
                DraftKind::Task {
                    passes_when,
                    fixtures,
                    checks,
                } => (
                    CaseSection::Tasks,
                    PassesWhen::Sentence(passes_when.clone().unwrap_or_default()),
                    fixtures.clone(),
                    checks.clone(),
                ),
            };
            self.0[section.index()].push(SheetCase {
                id: draft.id.clone(),
                prompt: draft.prompt.clone(),
                passes_when,
                files,
                checks,
            });
        }
    }

    pub(super) fn cases(&self, section: CaseSection) -> &[SheetCase] {
        &self.0[section.index()]
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.iter().all(Vec::is_empty)
    }

    pub(super) fn add(&mut self, section: CaseSection) -> usize {
        let cases = &mut self.0[section.index()];
        cases.push(SheetCase::new(section));
        cases.len() - 1
    }

    pub(super) fn remove(&mut self, section: CaseSection, position: usize) {
        let cases = &mut self.0[section.index()];
        if position < cases.len() {
            cases.remove(position);
        }
    }

    pub(super) fn set_prompt(&mut self, section: CaseSection, position: usize, prompt: &str) {
        if let Some(case) = self.0[section.index()].get_mut(position) {
            prompt.clone_into(&mut case.prompt);
        }
    }

    pub(super) fn set_passes_when(&mut self, position: usize, sentence: &str) {
        if let Some(SheetCase {
            passes_when: PassesWhen::Sentence(held),
            ..
        }) = self.0[CaseSection::Tasks.index()].get_mut(position)
        {
            sentence.clone_into(held);
        }
    }

    pub(super) fn filled(&self, section: CaseSection) -> usize {
        self.cases(section)
            .iter()
            .filter(|case| case.filled())
            .count()
    }

    pub(super) fn filled_total(&self) -> usize {
        CaseSection::ALL
            .iter()
            .map(|section| self.filled(*section))
            .sum()
    }

    pub(super) fn lacks_passes_when(&self) -> bool {
        self.cases(CaseSection::Tasks)
            .iter()
            .any(SheetCase::lacks_passes_when)
    }

    pub(super) fn drafts(&self) -> Vec<DraftCase> {
        CaseSection::ALL
            .iter()
            .flat_map(|section| {
                self.cases(*section)
                    .iter()
                    .map(move |case| (*section, case))
            })
            .filter(|(_, case)| case.filled())
            .map(|(section, case)| DraftCase {
                id: case.id.clone(),
                prompt: case.prompt.trim().to_owned(),
                kind: match (section, &case.passes_when) {
                    (CaseSection::Should, _) => DraftKind::ShouldLoad,
                    (CaseSection::ShouldNot, _) => DraftKind::ShouldNotLoad,
                    (CaseSection::Tasks, PassesWhen::Sentence(sentence)) => DraftKind::Task {
                        passes_when: Some(sentence.trim().to_owned())
                            .filter(|sentence| !sentence.is_empty()),
                        fixtures: case.files.clone(),
                        checks: case.checks.clone(),
                    },
                    (CaseSection::Tasks, PassesWhen::Trigger | PassesWhen::Kept(_)) => {
                        DraftKind::judged(None)
                    }
                },
            })
            .collect()
    }
}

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SheetPhase {
    Reading,
    Drafting,
    Editing,
    Saving,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum AfterSave {
    #[default]
    Close,
    RunQuickCheck,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum SheetProblem {
    Read(String),
    Draft(String),
    Save(String),
}

impl SheetProblem {
    pub(super) fn message(&self) -> String {
        match self {
            Self::Read(reason) => read_failed(reason),
            Self::Draft(reason) => draft_failed(reason),
            Self::Save(message) => message.clone(),
        }
    }

    pub(super) const fn retries(&self) -> bool {
        matches!(self, Self::Read(_) | Self::Draft(_))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum DraftState {
    #[default]
    Idle,
    Drafting,
    Drafted,
    NoDrafter,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SheetModel {
    pub(super) name: String,
    pub(super) next_version: u32,
    pub(super) phase: SheetPhase,
    pub(super) problem: Option<SheetProblem>,
    pub(super) cases: SheetCases,
    saved: Option<SheetCases>,
    pub(super) draft_state: DraftState,
    pub(super) passes_when_checked: bool,
    pub(super) models: SheetModels,
    pub(super) after_save: AfterSave,
}

impl SheetModel {
    pub(super) fn new(name: &str, head_version: u32) -> Self {
        Self {
            name: name.to_owned(),
            next_version: head_version.saturating_add(1),
            phase: SheetPhase::Reading,
            problem: None,
            cases: SheetCases::default(),
            saved: None,
            draft_state: DraftState::Idle,
            passes_when_checked: false,
            models: SheetModels::default(),
            after_save: AfterSave::default(),
        }
    }

    pub(super) const fn is_drafting(&self) -> bool {
        matches!(self.draft_state, DraftState::Drafting)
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

    pub(super) fn draft_again(&mut self) {
        self.problem = None;
        self.draft_state = DraftState::Drafting;
        if self.phase != SheetPhase::Editing {
            self.phase = SheetPhase::Drafting;
        }
    }

    pub(super) fn write_own(&mut self) -> Option<(CaseSection, usize)> {
        self.phase = SheetPhase::Editing;
        if matches!(self.problem, Some(SheetProblem::Draft(_))) {
            self.problem = None;
        }
        self.cases
            .is_empty()
            .then(|| (CaseSection::Should, self.cases.add(CaseSection::Should)))
    }

    pub(super) fn drafted(&mut self, drafted: Result<Vec<DraftCase>, String>) {
        match drafted {
            Ok(drafts) => {
                self.problem = None;
                self.draft_state = DraftState::Drafted;
                self.cases.append(&drafts);
                if self.phase == SheetPhase::Drafting {
                    self.phase = SheetPhase::Editing;
                }
            }
            Err(reason) => {
                self.draft_state = DraftState::Idle;
                self.problem = Some(SheetProblem::Draft(reason));
            }
        }
    }

    pub(super) fn check_passes_when(&mut self) -> bool {
        self.passes_when_checked = true;
        !self.cases.lacks_passes_when()
    }

    pub(super) fn says_passes_when_is_empty(&self, case: &SheetCase) -> bool {
        self.passes_when_checked && case.lacks_passes_when()
    }

    pub(super) fn saving(&mut self, after: AfterSave) {
        self.problem = None;
        self.phase = SheetPhase::Saving;
        self.after_save = after;
    }

    pub(super) const fn primary_save(&self) -> AfterSave {
        if self.saved.is_none() {
            AfterSave::RunQuickCheck
        } else {
            AfterSave::Close
        }
    }

    pub(super) fn save_failed(&mut self, message: String) {
        self.phase = SheetPhase::Editing;
        self.problem = Some(SheetProblem::Save(message));
    }

    pub(super) const fn subtitle(&self) -> Option<&'static str> {
        if !self.shows_cases() {
            return None;
        }
        match self.draft_state {
            DraftState::Drafted => Some(DRAFTED),
            DraftState::NoDrafter if self.saved.is_none() => Some(NO_DRAFTER),
            _ => None,
        }
    }

    pub(super) fn busy(&self, elapsed: Duration) -> Option<String> {
        if self.is_drafting() {
            Some(drafting_line(elapsed))
        } else if self.phase == SheetPhase::Reading && self.problem.is_none() {
            Some(READING.to_owned())
        } else {
            None
        }
    }

    pub(super) fn busy_label(&self) -> Option<&'static str> {
        if self.is_drafting() {
            Some(DRAFTING)
        } else if self.phase == SheetPhase::Reading && self.problem.is_none() {
            Some(READING)
        } else {
            None
        }
    }

    pub(super) fn drafting_note(&self, elapsed: Duration, model: Option<&str>) -> Option<String> {
        (self.is_drafting() && self.phase == SheetPhase::Drafting)
            .then(|| drafting_note(elapsed, model))
    }

    pub(super) const fn offers_write_own(&self) -> bool {
        matches!(self.phase, SheetPhase::Drafting)
    }

    pub(super) const fn shows_cases(&self) -> bool {
        matches!(self.phase, SheetPhase::Editing | SheetPhase::Saving)
    }

    pub(super) fn save_count(&self) -> usize {
        self.cases.filled_total()
    }

    /// Whether Save can start: a case to write, nothing in flight, valid models, and in edit
    /// mode a change to the cases or the models. A missing Passes when doesn't turn it off:
    /// pressing Save says what is missing.
    pub(super) fn can_save(&self) -> bool {
        self.phase == SheetPhase::Editing
            && self.save_count() > 0
            && self.models.chosen().is_ok()
            && (self.saved.as_ref() != Some(&self.cases) || self.models.changed())
    }

    pub(super) fn section_label(&self, section: CaseSection) -> String {
        section.label(self.cases.filled(section))
    }
}

pub(super) const CHANGE_MODELS: &str = "Change";
pub(super) const CHANGE_MODELS_LABEL: &str = "Change this eval's AI harnesses and models";
pub(super) const MODELS_TITLE: &str = "This eval runs on";
pub(super) const MODELS_DETAIL: &str =
    "Saved in this eval's evals/config.toml when you save. Set up evals stays as it is.";
pub(super) const MODELS_DONE: &str = "Done";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SheetModelRow {
    pub(super) harness: HarnessId,
    pub(super) ticked: bool,
    pub(super) model: String,
    pub(super) effort: Option<EvalEffort>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct SheetChoice {
    pub(super) models: BTreeMap<HarnessId, String>,
    pub(super) efforts: BTreeMap<HarnessId, EvalEffort>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct SheetModels {
    pub(super) rows: Vec<SheetModelRow>,
    opened: SheetChoice,
    pub(super) editing: bool,
}

impl SheetModels {
    /// The eval's `pins`, then Set up evals' `setup` model and `setup_efforts` effort for each
    /// harness they don't name. A harness the pins choose takes its effort from them alone.
    pub(super) fn new(
        setup: &BTreeMap<HarnessId, EvalModel>,
        setup_efforts: &BTreeMap<HarnessId, EvalEffort>,
        pins: &ModelPins,
    ) -> Self {
        let mut rows: BTreeMap<HarnessId, (String, Option<EvalEffort>)> = setup
            .iter()
            .map(|(harness, model)| {
                (
                    *harness,
                    (
                        model.as_str().to_owned(),
                        setup_efforts.get(harness).cloned(),
                    ),
                )
            })
            .collect();
        let pinned = pins
            .pinned()
            .map(|(harness, _)| harness)
            .chain(pins.pinned_efforts().map(|(harness, _)| harness));
        for harness in pinned {
            let row = rows.entry(harness).or_default();
            if let Some(model) = pins.model_for(harness) {
                model.clone_into(&mut row.0);
            }
            row.1 = pins.effort_for(harness).cloned();
        }
        let mut models = Self {
            rows: rows
                .into_iter()
                .map(|(harness, (model, effort))| SheetModelRow {
                    harness,
                    ticked: true,
                    model,
                    effort,
                })
                .collect(),
            opened: SheetChoice::default(),
            editing: false,
        };
        models.opened = models.chosen().unwrap_or_default();
        models
    }

    pub(super) fn toggle(&mut self, harness: HarnessId, ticked: bool) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.harness == harness) {
            row.ticked = ticked;
        }
    }

    pub(super) fn set_model(&mut self, harness: HarnessId, model: &str) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.harness == harness) {
            model.clone_into(&mut row.model);
        }
    }

    pub(super) fn set_effort(&mut self, harness: HarnessId, effort: Option<EvalEffort>) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.harness == harness) {
            row.effort = effort;
        }
    }

    pub(super) fn chosen(&self) -> Result<SheetChoice, Vec<SetupProblem>> {
        let mut problems = Vec::new();
        let ticked: Vec<&SheetModelRow> = self.rows.iter().filter(|row| row.ticked).collect();
        // No rows at all (not set up, no models named) writes none; rows all unticked can't.
        if ticked.is_empty() && !self.rows.is_empty() {
            problems.push(SetupProblem::NoHarness);
        }
        let mut choice = SheetChoice::default();
        for row in ticked {
            match EvalModel::new(row.model.trim()) {
                Ok(model) => {
                    choice.models.insert(row.harness, model.as_str().to_owned());
                }
                Err(error) => problems.push(SetupProblem::BadModel(
                    ModelSlot::Harness(row.harness),
                    error,
                )),
            }
            if let Some(effort) = &row.effort {
                choice.efforts.insert(row.harness, effort.clone());
            }
        }
        if problems.is_empty() {
            Ok(choice)
        } else {
            Err(problems)
        }
    }

    pub(super) fn changed(&self) -> bool {
        self.chosen().is_ok_and(|choice| choice != self.opened)
    }

    pub(super) fn footer_line(
        &self,
        cases: &[CaseShape],
        stats: &TrialStats,
        parallelism: Parallelism,
        resource_id: &ResourceId,
        catalogs: &ModelCatalogs,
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
                let model = Some(row.model.trim()).filter(|model| !model.is_empty());
                let name = display_name(row.harness);
                catalogs
                    .choice(row.harness, model, row.effort.as_ref())
                    .map_or_else(|| name.to_owned(), |choice| format!("{name} ({choice})"))
            })
            .collect::<Vec<_>>()
            .join(" · ");
        Some(format!(
            "{} · {} · {runs_on}",
            trials(estimate.trials),
            about_duration(estimate.duration.low, estimate.duration.high)
        ))
    }
}

impl SheetCases {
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
                    DraftKind::Task { passes_when, .. } => (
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
