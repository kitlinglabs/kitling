//! Set up evals (E1; architecture docs, "What the person chooses"): the form's state and its
//! copy. Nothing is drafted or run until it is saved: the AI harnesses evals run in, a model for
//! each with no default (and the effort it runs at), and the model Claude Code drafts and judges
//! on.
//!
//! [`super::eval_setup_view::EvalSetupView`] draws it; this module decides what it says.

use std::collections::BTreeMap;

use domain::eval_suite::EvalEffort;
use domain::harness::HarnessId;
use runtime::evals::EvalHarness;
use runtime::harness_catalog::display_name;
use runtime::preferences::eval_setup::{EvalModel, EvalModelError, EvalSetup};

use super::model_picker::{ModelCatalog, ModelValue};

pub(crate) const TITLE: &str = "Set up evals";
pub(crate) const DESCRIPTION: &str =
    "Evals run your skills in an AI harness, on your own login and plan. Choose what they run on.";
pub(crate) const HARNESSES: &str = "AI harnesses";
pub(crate) const DRAFTING: &str = "Drafting and judging";
pub(crate) const DRAFTING_DETAIL: &str =
    "Writes draft cases and grades task outputs across all harnesses.";
pub(crate) const DRAFTING_HARNESS_LABEL: &str = "Harness for drafting and judging";
pub(crate) const SAVE: &str = "Save and continue";
pub(crate) const CHOOSE_MODEL: &str = "Choose a model";
pub(crate) const OTHER_MODEL: &str = "Other model ID";
/// Names every harness evals can run in, from their specs, so a new one is named here too.
pub(crate) fn no_harness() -> String {
    let names: Vec<_> = runtime::evals::headless_harnesses()
        .map(runtime::harness_catalog::display_name)
        .collect();
    format!(
        "No AI harness that can run evals is installed. Evals run in {}.",
        crate::routes::usage::usage_presenters::join_names(&names)
    )
}
pub(crate) const CHECK_AGAIN: &str = "Check again";
pub(crate) const NO_ENABLED_HARNESS: &str =
    "Enable at least one harness above to draft cases and grade task results.";
pub(crate) const NO_HELPER_HARNESS: &str =
    "None of the enabled harnesses can draft or judge yet. You can still write cases yourself.";
pub(crate) const CHOOSE_HARNESS: &str = "Choose an AI harness for evals to run in.";
pub(crate) const CHECKING: &str = "Looking for AI harnesses";
pub(crate) const REFRESH: &str = "Refresh";
pub(crate) const REFRESH_LABEL: &str = "Refresh AI harnesses";
pub(crate) const OTHER_MODEL_PLACEHOLDER: &str = "Model ID";
pub(crate) const NEW_EVALS_RUN_ON: &str = "Evals run on";
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SetupMode {
    Gate,
    Settings,
}

#[must_use]
pub(crate) fn choose_model_for(name: &str) -> String {
    format!("Choose a model for {name}.")
}

#[must_use]
pub(crate) fn drafting_line(harness: HarnessId, model: &str) -> String {
    format!("{} ({model})", display_name(harness))
}

#[must_use]
pub(crate) fn model_menu_label(slot: ModelSlot) -> String {
    match slot {
        ModelSlot::Harness(harness) => format!("Model for {}", display_name(harness)),
        ModelSlot::Drafting => "Model for drafting and judging".to_owned(),
    }
}

#[must_use]
pub(crate) fn other_model_label(slot: ModelSlot) -> String {
    match slot {
        ModelSlot::Harness(harness) => format!("Model ID for {}", display_name(harness)),
        ModelSlot::Drafting => "Model ID for drafting and judging".to_owned(),
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ModelSlot {
    Harness(HarnessId),
    Drafting,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum ModelPick {
    #[default]
    Unchosen,
    Chosen(String),
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SetupProblem {
    NoHarness,
    NoModel(ModelSlot),
    BadModel(ModelSlot, EvalModelError),
}

impl SetupProblem {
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

    #[must_use]
    pub(crate) const fn slot(&self) -> Option<ModelSlot> {
        match self {
            Self::NoHarness => None,
            Self::NoModel(slot) | Self::BadModel(slot, _) => Some(*slot),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HarnessRow {
    pub(crate) harness: HarnessId,
    pub(crate) name: &'static str,
    pub(crate) version: String,
    pub(crate) ticked: bool,
    pub(crate) model: ModelPick,
    pub(crate) effort: Option<EvalEffort>,
    pub(crate) catalog: ModelCatalog,
}

impl HarnessRow {
    #[must_use]
    pub(crate) fn value(&self) -> ModelValue {
        ModelValue {
            pick: self.model.clone(),
            effort: self.effort.clone(),
        }
    }
}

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SetupPage {
    Checking,
    NoHarness,
    Form(SetupForm),
}

impl SetupPage {
    #[must_use]
    pub(crate) fn of(harnesses: &[EvalHarness], most_used: Option<HarnessId>) -> Self {
        let installed: Vec<&EvalHarness> = harnesses
            .iter()
            .filter(|harness| harness.probed.is_ok())
            .collect();
        if installed.is_empty() {
            return Self::NoHarness;
        }
        let ids: Vec<HarnessId> = installed.iter().map(|harness| harness.harness).collect();
        let ticked = ticked_by_default(&ids, most_used);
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
                effort: None,
                catalog: ModelCatalog::of(harness),
            })
            .collect();
        let mut form = SetupForm {
            rows,
            drafting_harness: None,
            drafting: ModelPick::Unchosen,
            drafting_effort: None,
            attempted: false,
        };
        form.sync_drafting();
        Self::Form(form)
    }
}

impl SetupPage {
    #[must_use]
    pub(crate) fn saved(setup: &EvalSetup) -> Self {
        let harnesses: Vec<EvalHarness> = setup
            .harnesses()
            .map(|harness| EvalHarness::of(harness, Some(String::new())))
            .collect();
        let Self::Form(mut form) = Self::of(&harnesses, None) else {
            return Self::Checking;
        };
        form.seed(setup);
        Self::Form(form)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SetupForm {
    pub(crate) rows: Vec<HarnessRow>,
    pub(crate) drafting_harness: Option<HarnessId>,
    pub(crate) drafting: ModelPick,
    pub(crate) drafting_effort: Option<EvalEffort>,
    pub(crate) attempted: bool,
}

#[must_use]
pub(crate) fn supports_helper(harness: HarnessId) -> bool {
    runtime::harness_host::supports_eval_helper(harness)
}

fn default_drafting_model(row: &HarnessRow) -> ModelPick {
    if row.harness == HarnessId::ClaudeCode {
        let default = EvalModel::default_drafting().as_str().to_owned();
        return ModelPick::Chosen(default);
    }
    if let ModelPick::Chosen(model) = &row.model {
        return ModelPick::Chosen(model.clone());
    }
    row.catalog
        .models
        .first()
        .map_or(ModelPick::Unchosen, |model| {
            ModelPick::Chosen(model.id.clone())
        })
}

impl SetupForm {
    /// Enabled (ticked) harnesses that support structured drafting and judging.
    #[must_use]
    pub(crate) fn helper_harnesses(&self) -> Vec<&HarnessRow> {
        self.rows
            .iter()
            .filter(|row| row.ticked && supports_helper(row.harness))
            .collect()
    }

    /// The currently selected drafting/judging harness row, guaranteed to be ticked and eligible.
    #[must_use]
    pub(crate) fn drafting_row(&self) -> Option<&HarnessRow> {
        let harness = self.drafting_harness?;
        self.rows
            .iter()
            .find(|row| row.harness == harness && row.ticked && supports_helper(row.harness))
    }

    #[must_use]
    pub(crate) fn has_ticked_harness(&self) -> bool {
        self.rows.iter().any(|row| row.ticked)
    }

    fn sync_drafting(&mut self) {
        let eligible: Vec<HarnessId> = self
            .rows
            .iter()
            .filter(|row| row.ticked && supports_helper(row.harness))
            .map(|row| row.harness)
            .collect();
        if eligible.is_empty() {
            self.drafting_harness = None;
            return;
        }
        if let Some(current) = self.drafting_harness
            && eligible.contains(&current)
        {
            return;
        }
        let next = eligible[0];
        self.drafting_harness = Some(next);
        if let Some(row) = self.rows.iter().find(|row| row.harness == next) {
            self.drafting = default_drafting_model(row);
            self.drafting_effort = None;
        }
    }

    pub(crate) fn toggle(&mut self, harness: HarnessId, ticked: bool) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.harness == harness) {
            row.ticked = ticked;
            if ticked
                && row.model == ModelPick::Unchosen
                && let Some(first) = row.catalog.models.first()
            {
                row.model = ModelPick::Chosen(first.id.clone());
            }
        }
        self.sync_drafting();
    }

    pub(crate) fn pick_drafting_harness(&mut self, harness: HarnessId) {
        let Some(row) = self
            .rows
            .iter()
            .find(|row| row.harness == harness && row.ticked && supports_helper(row.harness))
        else {
            return;
        };
        if self.drafting_harness == Some(harness) {
            return;
        }
        self.drafting_harness = Some(harness);
        self.drafting = default_drafting_model(row);
        self.drafting_effort = None;
    }

    pub(crate) fn pick(&mut self, slot: ModelSlot, value: ModelValue) {
        match slot {
            ModelSlot::Harness(harness) => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.harness == harness) {
                    row.model = value.pick.clone();
                    row.effort = value.effort;
                }
                if self.drafting_harness == Some(harness)
                    && self.drafting == ModelPick::Unchosen
                    && let ModelPick::Chosen(model) = value.pick
                {
                    self.drafting = ModelPick::Chosen(model);
                }
            }
            ModelSlot::Drafting => {
                self.drafting = value.pick;
                self.drafting_effort = value.effort;
            }
        }
    }

    pub(crate) fn seed(&mut self, setup: &EvalSetup) {
        for row in &mut self.rows {
            if let Some(model) = setup.model_for(row.harness) {
                row.ticked = true;
                row.model = ModelPick::Chosen(model.as_str().to_owned());
                row.effort = setup.effort_for(row.harness).cloned();
                row.catalog.offer(model.as_str());
            } else {
                row.ticked = false;
                row.model = ModelPick::Unchosen;
                row.effort = None;
            }
        }
        let drafting_harness = setup.drafting_harness();
        let drafting = setup.drafting_model().as_str();
        self.drafting_harness = Some(drafting_harness);
        self.drafting = ModelPick::Chosen(drafting.to_owned());
        self.drafting_effort = setup.drafting_effort().cloned();
        if let Some(row) = self
            .rows
            .iter_mut()
            .find(|row| row.harness == drafting_harness)
        {
            row.catalog.offer(drafting);
        }
        self.sync_drafting();
    }

    pub(crate) fn carry_over(&mut self, before: &Self) {
        for row in &mut self.rows {
            let Some(old) = before.rows.iter().find(|old| old.harness == row.harness) else {
                continue;
            };
            row.ticked = old.ticked;
            row.model = old.model.clone();
            row.effort = old.effort.clone();
            if let ModelPick::Chosen(model) = &old.model {
                row.catalog.offer(model);
            }
        }
        self.drafting_harness = before.drafting_harness;
        self.drafting = before.drafting.clone();
        self.drafting_effort.clone_from(&before.drafting_effort);
        if let (Some(harness), ModelPick::Chosen(model)) = (self.drafting_harness, &self.drafting)
            && let Some(row) = self.rows.iter_mut().find(|row| row.harness == harness)
        {
            row.catalog.offer(model);
        }
        self.sync_drafting();
        self.attempted = before.attempted;
    }

    #[must_use]
    pub(crate) fn drafting_value(&self) -> ModelValue {
        ModelValue {
            pick: self.drafting.clone(),
            effort: self.drafting_effort.clone(),
        }
    }

    #[must_use]
    pub(crate) fn drafting_label(&self) -> String {
        let value = self.drafting_value();
        self.drafting_row().map_or_else(
            || ModelCatalog::default().label(&value),
            |row| row.catalog.label(&value),
        )
    }

    #[must_use]
    pub(crate) fn drafting_line(&self, typed: &dyn Fn(ModelSlot) -> String) -> String {
        let harness = self.drafting_harness.unwrap_or(HarnessId::ClaudeCode);
        drafting_line(
            harness,
            &match &self.drafting {
                ModelPick::Chosen(_) => self.drafting_label(),
                ModelPick::Other => typed(ModelSlot::Drafting).trim().to_owned(),
                ModelPick::Unchosen => CHOOSE_MODEL.to_owned(),
            },
        )
    }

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
        let mut efforts = BTreeMap::new();
        for row in ticked {
            if let Some(chosen) = model(ModelSlot::Harness(row.harness), &row.model, &mut problems)
            {
                models.insert(row.harness, chosen);
            }
            if let Some(effort) = &row.effort {
                efforts.insert(row.harness, effort.clone());
            }
        }
        let drafting = if self.drafting_row().is_some() {
            model(ModelSlot::Drafting, &self.drafting, &mut problems)
        } else {
            Some(EvalModel::default_drafting())
        };
        match (
            EvalSetup::new(models, drafting.unwrap_or_else(EvalModel::default_drafting)),
            problems.is_empty(),
        ) {
            (Ok(mut setup), true) => {
                if let Some(harness) = self.drafting_harness {
                    setup = setup.with_drafting_harness(harness);
                }
                Ok(setup
                    .with_efforts(efforts)
                    .with_drafting_effort(self.drafting_effort.clone()))
            }
            _ => Err(problems),
        }
    }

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
