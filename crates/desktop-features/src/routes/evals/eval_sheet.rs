//! The Add eval sheet's state and words, pure so they are tested without a window.
//!
//! A new eval is drafted from the skill's `SKILL.md`; the person can write their own cases
//! meanwhile, and drafted ones join them. A skill that has cases opens them instead (edit
//! mode), each kept with its id so Save leaves its files as they are and replaces only an
//! edited prompt (`domain::eval_suite_reader::suite_files`).

use crate::presenters::capitalised;
use std::time::Duration;

use domain::eval_suite::{CaseFixture, CaseKind, EvalSuite, Grader, TriggerExpectation};
use domain::eval_suite_reader::{DraftCase, DraftKind, FileCheck};
use domain::harness::HarnessId;
use runtime::harness_catalog::display_name;

pub(super) const DRAFTED: &str = "Drafted from SKILL.md. Review or edit cases before saving.";
/// Why the sheet opens on an empty case rather than drafting: nothing can draft here.
pub(super) const NO_DRAFTER: &str =
    "None of your enabled harnesses can draft cases yet. Write your own below.";
pub(super) const READING: &str = "Reading the skill";
pub(super) const TAKING_LONGER: &str = "Taking longer than usual.";
pub(super) const DRAFT_KEEPS_RUNNING: &str = "Drafted cases will still be added when ready.";
pub(super) const DRAFT_CASES: &str = "Draft cases";
pub(super) const WRITE_YOUR_OWN: &str = "Write your own cases";
pub(super) use crate::presenters::{CANCEL, TRY_AGAIN};
pub(super) const SAVE: &str = "Save eval";
pub(super) const SAVING: &str = "Saving";
pub(super) const SHOW_DETAILS: &str = "Show details";
pub(super) const HIDE_DETAILS: &str = "Hide details";
pub(super) const ADD_CASE: &str = "Add a case";
pub(super) const ADD_TASK: &str = "Add a task";
pub(super) const PROMPT: &str = "Prompt";
pub(super) const PASSES_WHEN: &str = "Passes when";

pub(super) const fn files_heading(count: usize) -> &'static str {
    if count == 1 {
        "Included file"
    } else {
        "Included files"
    }
}
pub(super) const PASSES_WHEN_EMPTY: &str = "Say what a good result does.";
pub(super) const PROMPT_PLACEHOLDER: &str = "What someone would ask";
pub(super) const PASSES_WHEN_PLACEHOLDER: &str = "One sentence a model checks the reply against";
pub(super) const OWN_GRADERS: &str = "Uses its own graders";
pub(super) const DISCARD_DETAIL: &str = "Cases you haven’t saved will be lost.";

pub(super) const ELAPSED_AFTER: Duration = Duration::from_secs(5);
pub(super) const USUALLY_UNDER: Duration = Duration::from_secs(60);

pub(super) fn title(name: &str) -> String {
    format!("Eval for {name}")
}

/// What drafting would run, said before it runs. Without Evals setup no `drafter` is known.
pub(super) fn start_line(drafter: Option<(HarnessId, &str)>) -> String {
    let drafter = drafter.map_or_else(
        || "Your harness".to_owned(),
        |(harness, model)| format!("{} ({model})", display_name(harness)),
    );
    format!("{drafter} will draft the cases from SKILL.md, on your own login and plan.")
}

pub(super) const DRAFTING: &str = "Drafting cases from SKILL.md";

pub(super) fn drafting_line(elapsed: Duration) -> String {
    if elapsed < ELAPSED_AFTER {
        return DRAFTING.to_owned();
    }
    let seconds = elapsed.as_secs();
    format!(
        "Drafting cases from SKILL.md ({}:{:02})",
        seconds / 60,
        seconds % 60
    )
}

pub(super) fn drafting_note(
    elapsed: Duration,
    harness: Option<HarnessId>,
    model: Option<&str>,
) -> String {
    if elapsed >= USUALLY_UNDER {
        return TAKING_LONGER.to_owned();
    }
    match (harness, model) {
        (Some(harness), Some(model)) => format!(
            "Usually under a minute, on {} ({model}).",
            display_name(harness)
        ),
        (Some(harness), None) => format!("Usually under a minute, on {}.", display_name(harness)),
        (None, Some(model)) => format!("Usually under a minute, on {model}."),
        (None, None) => "Usually under a minute.".to_owned(),
    }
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
    reason.trim().trim_end_matches(['.', ':', ' '])
}

pub(super) fn saving_makes(cases: usize, next_version: u32) -> String {
    if cases == 1 {
        format!("1 case, saves as skill v{next_version}")
    } else {
        format!("{cases} cases, saves as skill v{next_version}")
    }
}

pub(super) fn task_heading(position: usize) -> String {
    format!("Task {}", position + 1)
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

pub(super) fn fixture_preview(fixture: &CaseFixture) -> String {
    if fixture.content.is_empty() {
        return "(empty file)".to_owned();
    }
    std::str::from_utf8(&fixture.content).map_or_else(
        |_| format!("Binary file ({} bytes)", fixture.content.len()),
        str::to_owned,
    )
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

    pub(super) fn tab_label(self, count: usize) -> String {
        match self {
            Self::Should => format!("Should trigger ({count})"),
            Self::ShouldNot => format!("Shouldn't trigger ({count})"),
            Self::Tasks => format!("Tasks ({count})"),
        }
    }

    pub(super) fn hint(self, skill_name: &str) -> String {
        match self {
            Self::Should => format!("Prompts where the AI should use {skill_name}."),
            Self::ShouldNot => format!("Prompts where the AI should not use {skill_name}."),
            Self::Tasks => {
                format!("End-to-end tasks run with {skill_name} and graded on the result.")
            }
        }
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
    /// Waits for the person to have the cases drafted or to write them.
    Start,
    Drafting,
    Editing,
    Saving,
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

    pub(super) fn is_auth_failure(&self) -> bool {
        let lower = self.message().to_ascii_lowercase();
        lower.contains("401 unauthorized")
            || lower.contains("failed to refresh token")
            || lower.contains("log out and sign in again")
            || lower.contains("sign in again")
            || lower.contains("not authenticated")
    }

    /// Returns a concise, human-readable summary plus optional raw details when the error
    /// carries multi-line or verbose CLI output.
    pub(super) fn summary_and_details(&self) -> (String, Option<String>) {
        let full = self.message();
        if matches!(self, Self::Draft(_)) && self.is_auth_failure() {
            let lower = full.to_ascii_lowercase();
            let harness = if lower.contains("codex") {
                "Codex"
            } else if lower.contains("claude") {
                "Claude Code"
            } else {
                "Your drafter"
            };
            let summary =
                format!("{harness} needs you to sign in again before it can draft cases.");
            return (summary, Some(full));
        }
        if full.contains('\n') || full.len() > 160 {
            let first_line = full.lines().next().unwrap_or(&full).trim();
            let summary = if first_line.len() > 160 {
                let mut end = 157;
                while !first_line.is_char_boundary(end) {
                    end -= 1;
                }
                format!("{}…", first_line[..end].trim_end())
            } else {
                first_line.to_owned()
            };
            return (summary, Some(full));
        }
        (full, None)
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
        }
    }

    pub(super) const fn is_drafting(&self) -> bool {
        matches!(self.draft_state, DraftState::Drafting)
    }

    /// The head was read: a suite with cases opens them; otherwise the sheet offers to
    /// draft some. Returns whether it does.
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
                self.phase = SheetPhase::Start;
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

    pub(super) fn has_missing_passes_when(&self) -> bool {
        self.passes_when_checked && self.cases.lacks_passes_when()
    }

    pub(super) fn says_passes_when_is_empty(&self, case: &SheetCase) -> bool {
        self.passes_when_checked && case.lacks_passes_when()
    }

    pub(super) fn saving(&mut self) {
        self.problem = None;
        self.phase = SheetPhase::Saving;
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

    pub(super) fn drafting_note(
        &self,
        elapsed: Duration,
        harness: Option<HarnessId>,
        model: Option<&str>,
    ) -> Option<String> {
        (self.is_drafting() && self.phase == SheetPhase::Drafting)
            .then(|| drafting_note(elapsed, harness, model))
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
            && self.saved.as_ref() != Some(&self.cases)
    }

    /// Whether closing the sheet loses cases that were drafted, written or edited here. An added
    /// case still without a prompt is nothing to lose.
    pub(super) fn has_unsaved_cases(&self) -> bool {
        self.cases.drafts() != self.saved.as_ref().map_or_default(SheetCases::drafts)
    }

    pub(super) fn section_label(&self, section: CaseSection) -> String {
        section.label(self.cases.filled(section))
    }
}
