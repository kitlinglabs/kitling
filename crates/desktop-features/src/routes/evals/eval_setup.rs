//! Set up evals (E1; docs/evals-plan.md, "What the person chooses"): the form's state and its
//! copy. Nothing is drafted or run until it is saved: the AI harnesses evals run in, a model for
//! each with no default, and the model Claude Code drafts and judges on.
//!
//! [`super::eval_setup_view::EvalSetupView`] draws it; this module decides what it says.

use std::collections::BTreeMap;

use domain::harness::HarnessId;
use runtime::evals::EvalHarness;
use runtime::harness_catalog::display_name;
use runtime::preferences::eval_setup::{EvalModel, EvalModelError, EvalSetup};

pub(crate) const TITLE: &str = "Set up evals";
pub(crate) const DESCRIPTION: &str =
    "Evals run your skills in an AI harness, on your own login and plan. Choose what they run on.";
pub(crate) const HARNESSES: &str = "AI harnesses";
pub(crate) const DRAFTING: &str = "Drafting and judging";
pub(crate) const DRAFTING_DETAIL: &str = "Writes draft cases and checks task results.";
pub(crate) const CHANGE: &str = "Change";
pub(crate) const SAVE: &str = "Save and continue";
pub(crate) const CHOOSE_MODEL: &str = "Choose a model";
pub(crate) const FROM_RECENT: &str = "From your recent sessions";
pub(crate) const OTHER_MODEL: &str = "Other model ID…";
pub(crate) const NO_HARNESS: &str =
    "No AI harness that can run evals is installed. Evals run in Claude Code or Codex.";
pub(crate) const CHECK_AGAIN: &str = "Check again";
pub(crate) const NO_CLAUDE_CODE: &str =
    "Drafting and judging need Claude Code. You can still write cases yourself.";
pub(crate) const CHOOSE_HARNESS: &str = "Choose an AI harness for evals to run in.";
pub(crate) const CHECKING: &str = "Looking for AI harnesses…";
pub(crate) const OTHER_MODEL_PLACEHOLDER: &str = "Model ID";
/// Settings › Evals' harness group: it says what it affects, new evals only.
pub(crate) const NEW_EVALS_RUN_ON: &str = "New evals run on";

/// Where the form shows: as Set up evals (E1, saved with Save and continue), or in
/// Settings › Evals (E13, each change applies at once).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SetupMode {
    Gate,
    Settings,
}

/// "Choose a model for Claude Code."
#[must_use]
pub(crate) fn choose_model_for(name: &str) -> String {
    format!("Choose a model for {name}.")
}

/// "Claude Code · haiku": who drafts and judges, on which model.
#[must_use]
pub(crate) fn drafting_line(model: &str) -> String {
    format!("{} · {model}", display_name(HarnessId::ClaudeCode))
}

/// The model menu's accessible name: "Model for Claude Code".
#[must_use]
pub(crate) fn model_menu_label(slot: ModelSlot) -> String {
    match slot {
        ModelSlot::Harness(harness) => format!("Model for {}", display_name(harness)),
        ModelSlot::Drafting => "Model for drafting and judging".to_owned(),
    }
}

/// The typed model ID's accessible name: "Model ID for Claude Code".
#[must_use]
pub(crate) fn other_model_label(slot: ModelSlot) -> String {
    match slot {
        ModelSlot::Harness(harness) => format!("Model ID for {}", display_name(harness)),
        ModelSlot::Drafting => "Model ID for drafting and judging".to_owned(),
    }
}

/// Which model a menu chooses: a harness's, or drafting and judging's.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ModelSlot {
    Harness(HarnessId),
    Drafting,
}

/// What a model menu holds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum ModelPick {
    /// Nothing yet: a harness's model has no default.
    #[default]
    Unchosen,
    /// One of the menu's models.
    Chosen(String),
    /// Other model ID…: the person types it.
    Other,
}

/// Why Save and continue didn't save, shown where it can be fixed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SetupProblem {
    /// No harness is ticked.
    NoHarness,
    /// A ticked harness, or drafting and judging, has no model.
    NoModel(ModelSlot),
    /// A typed model ID isn't one.
    BadModel(ModelSlot, EvalModelError),
}

impl SetupProblem {
    /// What the problem says.
    #[must_use]
    pub(crate) fn message(&self) -> String {
        match self {
            Self::NoHarness => CHOOSE_HARNESS.to_owned(),
            Self::NoModel(ModelSlot::Harness(harness)) => choose_model_for(display_name(*harness)),
            Self::NoModel(ModelSlot::Drafting) => {
                "Choose a model for drafting and judging.".to_owned()
            }
            Self::BadModel(_, EvalModelError::Empty) => "Type a model ID.".to_owned(),
            Self::BadModel(_, EvalModelError::TooLong) => {
                "Model IDs are at most 256 characters.".to_owned()
            }
            Self::BadModel(_, EvalModelError::Spaces) => "Model IDs have no spaces.".to_owned(),
        }
    }

    /// The menu it is shown under; `None` for the harness list as a whole.
    #[must_use]
    pub(crate) const fn slot(&self) -> Option<ModelSlot> {
        match self {
            Self::NoHarness => None,
            Self::NoModel(slot) | Self::BadModel(slot, _) => Some(*slot),
        }
    }
}

/// The models a menu offers: the harness's aliases, then the models Usage saw it run on that
/// aren't aliases, most recent first.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ModelMenu {
    pub(crate) aliases: Vec<String>,
    pub(crate) recent: Vec<String>,
}

impl ModelMenu {
    /// `aliases`, then the models in `seen` that aren't aliases, in `seen`'s order.
    #[must_use]
    pub(crate) fn of(aliases: &[String], seen: &[String]) -> Self {
        Self {
            aliases: aliases.to_vec(),
            recent: seen
                .iter()
                .filter(|model| !aliases.contains(model))
                .cloned()
                .collect(),
        }
    }

    /// Lists `model` first among the recent models when the menu doesn't list it yet, so the
    /// menu can check it.
    pub(crate) fn offer(&mut self, model: &str) {
        if !self
            .aliases
            .iter()
            .chain(&self.recent)
            .any(|known| known == model)
        {
            self.recent.insert(0, model.to_owned());
        }
    }
}

/// One installed harness that can run evals.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HarnessRow {
    pub(crate) harness: HarnessId,
    pub(crate) name: &'static str,
    pub(crate) version: String,
    pub(crate) ticked: bool,
    pub(crate) model: ModelPick,
    pub(crate) menu: ModelMenu,
}

/// The harness ticked when the form opens: the one Usage shows in use most when it can run
/// evals here; else the only one installed; else none, so the person picks.
#[must_use]
pub(crate) fn ticked_by_default(
    installed: &[HarnessId],
    most_used: Option<HarnessId>,
) -> Option<HarnessId> {
    most_used
        .filter(|harness| installed.contains(harness))
        .or(match installed {
            [only] => Some(*only),
            _ => None,
        })
}

/// What Set up evals shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SetupPage {
    /// The harnesses are being probed.
    Checking,
    /// No harness that can run evals is installed.
    NoHarness,
    Form(SetupForm),
}

impl SetupPage {
    /// The page for `harnesses` as probed, with what Usage saw: each harness's models, most
    /// recent first, and the one used most.
    #[must_use]
    pub(crate) fn of(
        harnesses: &[EvalHarness],
        seen: &BTreeMap<HarnessId, Vec<String>>,
        most_used: Option<HarnessId>,
    ) -> Self {
        let installed: Vec<&EvalHarness> = harnesses
            .iter()
            .filter(|harness| harness.probed.is_ok())
            .collect();
        if installed.is_empty() {
            return Self::NoHarness;
        }
        let ids: Vec<HarnessId> = installed.iter().map(|harness| harness.harness).collect();
        let ticked = ticked_by_default(&ids, most_used);
        let seen_by = |harness: HarnessId| seen.get(&harness).map_or(&[][..], Vec::as_slice);
        let rows = installed
            .iter()
            .map(|harness| HarnessRow {
                harness: harness.harness,
                name: display_name(harness.harness),
                version: harness
                    .probed
                    .as_ref()
                    .map_or_else(|_| String::new(), Clone::clone),
                ticked: ticked == Some(harness.harness),
                model: ModelPick::Unchosen,
                menu: ModelMenu::of(harness.model_aliases, seen_by(harness.harness)),
            })
            .collect();
        let claude_code = installed
            .iter()
            .find(|harness| harness.harness == HarnessId::ClaudeCode);
        Self::Form(SetupForm {
            rows,
            drafting: ModelPick::Chosen(EvalModel::default_drafting().as_str().to_owned()),
            drafting_menu: claude_code
                .map(|claude| ModelMenu::of(claude.model_aliases, seen_by(HarnessId::ClaudeCode))),
            attempted: false,
        })
    }
}

/// The form: one row per installed harness, and drafting and judging.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SetupForm {
    pub(crate) rows: Vec<HarnessRow>,
    pub(crate) drafting: ModelPick,
    /// Claude Code's model menu; `None` when Claude Code isn't installed, so nothing drafts or
    /// judges.
    pub(crate) drafting_menu: Option<ModelMenu>,
    /// Save and continue was pressed: problems show from then on.
    pub(crate) attempted: bool,
}

impl SetupForm {
    /// Ticks or unticks `harness`.
    pub(crate) fn toggle(&mut self, harness: HarnessId, ticked: bool) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.harness == harness) {
            row.ticked = ticked;
        }
    }

    /// Sets what `slot`'s menu holds.
    pub(crate) fn pick(&mut self, slot: ModelSlot, pick: ModelPick) {
        match slot {
            ModelSlot::Harness(harness) => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.harness == harness) {
                    row.model = pick;
                }
            }
            ModelSlot::Drafting => self.drafting = pick,
        }
    }

    /// Shows `setup` as saved: its harnesses ticked on their models, and its drafting model.
    /// A model no menu lists joins that menu's recent models, so the menu checks it.
    pub(crate) fn seed(&mut self, setup: &EvalSetup) {
        for row in &mut self.rows {
            match setup.model_for(row.harness) {
                Some(model) => {
                    row.ticked = true;
                    row.model = ModelPick::Chosen(model.as_str().to_owned());
                    row.menu.offer(model.as_str());
                }
                None => {
                    row.ticked = false;
                    row.model = ModelPick::Unchosen;
                }
            }
        }
        let drafting = setup.drafting_model().as_str();
        self.drafting = ModelPick::Chosen(drafting.to_owned());
        if let Some(menu) = &mut self.drafting_menu {
            menu.offer(drafting);
        }
    }

    /// What `slot`'s menu holds.
    #[must_use]
    pub(crate) fn picked(&self, slot: ModelSlot) -> Option<&ModelPick> {
        match slot {
            ModelSlot::Harness(harness) => self
                .rows
                .iter()
                .find(|row| row.harness == harness)
                .map(|row| &row.model),
            ModelSlot::Drafting => Some(&self.drafting),
        }
    }

    /// The model button's label: the model, Other model ID…, or Choose a model.
    #[must_use]
    pub(crate) fn menu_label(&self, slot: ModelSlot) -> String {
        match self.picked(slot) {
            Some(ModelPick::Chosen(model)) => model.clone(),
            Some(ModelPick::Other) => OTHER_MODEL.to_owned(),
            Some(ModelPick::Unchosen) | None => CHOOSE_MODEL.to_owned(),
        }
    }

    /// The drafting and judging line: "Claude Code · haiku".
    #[must_use]
    pub(crate) fn drafting_line(&self, typed: &dyn Fn(ModelSlot) -> String) -> String {
        drafting_line(&match &self.drafting {
            ModelPick::Chosen(model) => model.clone(),
            ModelPick::Other => typed(ModelSlot::Drafting).trim().to_owned(),
            ModelPick::Unchosen => CHOOSE_MODEL.to_owned(),
        })
    }

    /// The setup the form makes, or every reason it doesn't. `typed` is the model ID typed for
    /// a slot whose menu holds Other model ID….
    ///
    /// # Errors
    ///
    /// Returns the problems in the order they show: the harness list first, then each ticked
    /// harness's, then drafting and judging's.
    pub(crate) fn setup(
        &self,
        typed: &dyn Fn(ModelSlot) -> String,
    ) -> Result<EvalSetup, Vec<SetupProblem>> {
        let mut problems = Vec::new();
        let model = |slot: ModelSlot, pick: &ModelPick, problems: &mut Vec<SetupProblem>| {
            let model = match pick {
                ModelPick::Unchosen => Err(SetupProblem::NoModel(slot)),
                ModelPick::Chosen(model) => {
                    EvalModel::new(model).map_err(|error| SetupProblem::BadModel(slot, error))
                }
                ModelPick::Other => EvalModel::new(&typed(slot))
                    .map_err(|error| SetupProblem::BadModel(slot, error)),
            };
            model.map_err(|problem| problems.push(problem)).ok()
        };
        let ticked: Vec<&HarnessRow> = self.rows.iter().filter(|row| row.ticked).collect();
        if ticked.is_empty() {
            problems.push(SetupProblem::NoHarness);
        }
        let mut models = BTreeMap::new();
        for row in ticked {
            if let Some(chosen) = model(ModelSlot::Harness(row.harness), &row.model, &mut problems)
            {
                models.insert(row.harness, chosen);
            }
        }
        let drafting = model(ModelSlot::Drafting, &self.drafting, &mut problems);
        match (
            EvalSetup::new(models, drafting.unwrap_or_else(EvalModel::default_drafting)),
            problems.is_empty(),
        ) {
            (Ok(setup), true) => Ok(setup),
            _ => Err(problems),
        }
    }

    /// The problems to show: none until Save and continue was pressed.
    #[must_use]
    pub(crate) fn shown_problems(&self, typed: &dyn Fn(ModelSlot) -> String) -> Vec<SetupProblem> {
        if !self.attempted {
            return Vec::new();
        }
        self.setup(typed).err().unwrap_or_default()
    }
}

#[cfg(test)]
#[path = "eval_setup_tests.rs"]
mod tests;
