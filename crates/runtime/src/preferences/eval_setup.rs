//! Set up evals (docs/evals-plan.md, "What the person chooses").
//!
//! It holds the AI harnesses evals run in, the model each runs on, the model that drafts cases
//! and judges task results, how many trials run at once per harness, and a token budget per run.
//!
//! Nothing is drafted or run until it is saved: a missing file is "not set up", and so is a
//! damaged one, so evals never start on choices nobody made.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU64;
use std::path::Path;
use std::{fs, io};

use domain::eval_suite::EvalEffort;
use domain::harness::HarnessId;

use super::{PreferenceError, preference_file_path, settings_file, write_private_file, written_to};

const EVAL_SETUP_FILE_NAME: &str = "eval-setup";

/// The model drafting and judging run on until the person picks another (decided 2026-11-28).
pub const DEFAULT_DRAFTING_MODEL: &str = "haiku";

/// Longest model id, in bytes.
pub const MAX_MODEL_BYTES: usize = 256;

/// Most trials one harness runs at once.
pub const MAX_TRIALS_AT_ONCE: u8 = 4;

/// The model id a harness runs on: an alias such as `sonnet`, or a full id.
///
/// It is 1 to [`MAX_MODEL_BYTES`] bytes with no whitespace or control characters, so it is one
/// argument and one line in the preference file.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EvalModel(String);

/// Why text isn't a model id.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum EvalModelError {
    #[error("the model ID is empty")]
    Empty,
    #[error("the model ID is longer than {MAX_MODEL_BYTES} bytes")]
    TooLong,
    #[error("the model ID has spaces or control characters")]
    Spaces,
}

impl EvalModel {
    /// Checks `value`, ignoring whitespace around it.
    ///
    /// # Errors
    ///
    /// Returns why `value` isn't a model id: empty, too long, or with spaces inside.
    pub fn new(value: &str) -> Result<Self, EvalModelError> {
        let value = value.trim();
        if value.is_empty() {
            Err(EvalModelError::Empty)
        } else if value.len() > MAX_MODEL_BYTES {
            Err(EvalModelError::TooLong)
        } else if value
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        {
            Err(EvalModelError::Spaces)
        } else {
            Ok(Self(value.to_owned()))
        }
    }

    /// The model id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The default drafting and judging model.
    #[must_use]
    pub fn default_drafting() -> Self {
        Self(DEFAULT_DRAFTING_MODEL.to_owned())
    }
}

impl fmt::Display for EvalModel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// How many trials one harness runs at once: 1 to [`MAX_TRIALS_AT_ONCE`].
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct TrialsAtOnce(u8);

impl TrialsAtOnce {
    /// One at a time: the default.
    pub const ONE: Self = Self(1);

    /// `count`, when it is 1 to [`MAX_TRIALS_AT_ONCE`].
    #[must_use]
    pub const fn new(count: u8) -> Option<Self> {
        if count >= 1 && count <= MAX_TRIALS_AT_ONCE {
            Some(Self(count))
        } else {
            None
        }
    }

    /// The count.
    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Default for TrialsAtOnce {
    fn default() -> Self {
        Self::ONE
    }
}

/// Why choices don't make a setup.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum EvalSetupError {
    /// No AI harness was chosen.
    #[error("choose at least one AI harness")]
    NoHarness,
}

/// What evals run on, as Set up evals saved it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalSetup {
    harnesses: BTreeMap<HarnessId, EvalModel>,
    /// The effort each chosen harness runs at with its model; a harness missing here runs at
    /// its (or the model's) own default.
    efforts: BTreeMap<HarnessId, EvalEffort>,
    drafting_model: EvalModel,
    trials_at_once: TrialsAtOnce,
    run_token_budget: Option<NonZeroU64>,
}

impl EvalSetup {
    /// Evals in `harnesses`, each on its model, drafted and judged in Claude Code on
    /// `drafting_model`, one trial at a time per harness and with no token budget.
    ///
    /// # Errors
    ///
    /// Returns [`EvalSetupError::NoHarness`] when `harnesses` is empty.
    pub fn new(
        harnesses: BTreeMap<HarnessId, EvalModel>,
        drafting_model: EvalModel,
    ) -> Result<Self, EvalSetupError> {
        if harnesses.is_empty() {
            return Err(EvalSetupError::NoHarness);
        }
        Ok(Self {
            harnesses,
            efforts: BTreeMap::new(),
            drafting_model,
            trials_at_once: TrialsAtOnce::ONE,
            run_token_budget: None,
        })
    }

    /// This setup with each chosen harness at its effort in `efforts`; an effort for a harness
    /// that wasn't chosen is dropped.
    #[must_use]
    pub fn with_efforts(mut self, mut efforts: BTreeMap<HarnessId, EvalEffort>) -> Self {
        efforts.retain(|harness, _| self.harnesses.contains_key(harness));
        self.efforts = efforts;
        self
    }

    /// This setup with `trials_at_once` per harness.
    #[must_use]
    pub const fn with_trials_at_once(mut self, trials_at_once: TrialsAtOnce) -> Self {
        self.trials_at_once = trials_at_once;
        self
    }

    /// This setup with a token budget per run; `None` is no budget.
    #[must_use]
    pub const fn with_run_token_budget(mut self, budget: Option<NonZeroU64>) -> Self {
        self.run_token_budget = budget;
        self
    }

    /// The chosen harnesses and their models, in the built-in order.
    #[must_use]
    pub const fn models(&self) -> &BTreeMap<HarnessId, EvalModel> {
        &self.harnesses
    }

    /// The chosen harnesses, in the built-in order.
    pub fn harnesses(&self) -> impl Iterator<Item = HarnessId> + '_ {
        self.harnesses.keys().copied()
    }

    /// The model `harness` runs on, when it was chosen.
    #[must_use]
    pub fn model_for(&self, harness: HarnessId) -> Option<&EvalModel> {
        self.harnesses.get(&harness)
    }

    /// The chosen harnesses' efforts; a harness missing here runs at its own default.
    #[must_use]
    pub const fn efforts(&self) -> &BTreeMap<HarnessId, EvalEffort> {
        &self.efforts
    }

    /// The effort `harness` runs at, when one was chosen.
    #[must_use]
    pub fn effort_for(&self, harness: HarnessId) -> Option<&EvalEffort> {
        self.efforts.get(&harness)
    }

    /// The model Claude Code drafts cases and judges task results on.
    #[must_use]
    pub const fn drafting_model(&self) -> &EvalModel {
        &self.drafting_model
    }

    /// Trials at once per harness.
    #[must_use]
    pub const fn trials_at_once(&self) -> TrialsAtOnce {
        self.trials_at_once
    }

    /// How runs go at once: every harness side by side, each with [`Self::trials_at_once`].
    #[must_use]
    pub fn parallelism(&self) -> engine::eval_estimate::Parallelism {
        engine::eval_estimate::Parallelism {
            workers_per_harness: std::num::NonZeroU32::new(u32::from(self.trials_at_once.get()))
                .unwrap_or(std::num::NonZeroU32::MIN),
        }
    }

    /// The token budget per run, if any.
    #[must_use]
    pub const fn run_token_budget(&self) -> Option<NonZeroU64> {
        self.run_token_budget
    }

    fn to_file(&self) -> String {
        use std::fmt::Write as _;
        // Version 2 adds effort lines; a setup without efforts stays version 1, as before.
        let mut text = String::from(if self.efforts.is_empty() {
            "version=1"
        } else {
            "version=2"
        });
        for (harness, model) in &self.harnesses {
            let _ = write!(text, "\nmodel.{}={model}", harness.wire_value());
        }
        for (harness, effort) in &self.efforts {
            let _ = write!(text, "\neffort.{}={effort}", harness.wire_value());
        }
        let _ = write!(
            text,
            "\ndrafting_model={}\ntrials_at_once={}\nrun_tokens={}",
            self.drafting_model,
            self.trials_at_once.get(),
            self.run_token_budget
                .map(|tokens| tokens.to_string())
                .unwrap_or_default(),
        );
        text
    }

    /// Reads [`Self::to_file`]'s lines; any other shape is `None`.
    fn parse(value: &str) -> Option<Self> {
        let mut fields = BTreeMap::new();
        let mut harnesses = BTreeMap::new();
        let mut efforts = BTreeMap::new();
        for line in value.lines().filter(|line| !line.is_empty()) {
            let (key, value) = line.split_once('=')?;
            if let Some(harness) = key.strip_prefix("model.") {
                let harness = HarnessId::built_in(harness)?;
                let model = EvalModel::new(value).ok()?;
                if model.as_str() != value || harnesses.insert(harness, model).is_some() {
                    return None;
                }
            } else if let Some(harness) = key.strip_prefix("effort.") {
                let harness = HarnessId::built_in(harness)?;
                let effort = EvalEffort::new(value).ok()?;
                if efforts.insert(harness, effort).is_some() {
                    return None;
                }
            } else if fields.insert(key, value).is_some() {
                return None;
            }
        }
        let version = fields.get("version").copied();
        let readable = match version {
            Some("1") => efforts.is_empty(),
            Some("2") => efforts
                .keys()
                .all(|harness| harnesses.contains_key(harness)),
            _ => false,
        };
        if fields.len() != 4 || !readable {
            return None;
        }
        let drafting_model = EvalModel::new(fields.get("drafting_model")?).ok()?;
        let trials_at_once = TrialsAtOnce::new(fields.get("trials_at_once")?.parse().ok()?)?;
        let run_token_budget = match fields.get("run_tokens").copied()? {
            "" => None,
            tokens => Some(tokens.parse::<NonZeroU64>().ok()?),
        };
        Some(
            Self::new(harnesses, drafting_model)
                .ok()?
                .with_efforts(efforts)
                .with_trials_at_once(trials_at_once)
                .with_run_token_budget(run_token_budget),
        )
    }
}

/// The saved setup; `None` when evals aren't set up: no file, or one that can't be read.
#[must_use]
pub fn load_eval_setup() -> Option<EvalSetup> {
    load_eval_setup_from(&preference_file_path()?.with_file_name(EVAL_SETUP_FILE_NAME))
}

fn load_eval_setup_from(path: &Path) -> Option<EvalSetup> {
    EvalSetup::parse(&fs::read_to_string(path).ok()?)
}

/// Persists the setup.
///
/// # Errors
///
/// Returns [`PreferenceError::NoSettingsFolder`] or [`PreferenceError::Write`].
pub fn save_eval_setup(setup: &EvalSetup) -> Result<(), PreferenceError> {
    let path = settings_file(EVAL_SETUP_FILE_NAME)?;
    let written = save_eval_setup_to(&path, setup);
    written_to(path, written)
}

/// Persists the setup at `path` atomically with owner-only permissions.
fn save_eval_setup_to(path: &Path, setup: &EvalSetup) -> io::Result<()> {
    write_private_file(path, setup.to_file().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    use tempfile::tempdir;

    fn model(value: &str) -> EvalModel {
        EvalModel::new(value).unwrap_or_else(|error| panic!("{value}: {error}"))
    }

    fn both() -> EvalSetup {
        EvalSetup::new(
            BTreeMap::from([
                (HarnessId::ClaudeCode, model("sonnet")),
                (HarnessId::Codex, model("gpt-5-codex")),
            ]),
            model("opus"),
        )
        .unwrap_or_else(|error| panic!("{error}"))
        .with_trials_at_once(TrialsAtOnce::new(4).unwrap_or_default())
        .with_run_token_budget(NonZeroU64::new(400_000))
    }

    #[test]
    fn a_missing_setup_is_not_set_up_and_a_saved_one_round_trips() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("settings").join("eval-setup");
        assert_eq!(load_eval_setup_from(&path), None);
        let one = EvalSetup::new(
            BTreeMap::from([(HarnessId::ClaudeCode, model("sonnet"))]),
            EvalModel::default_drafting(),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        for setup in [both(), one] {
            save_eval_setup_to(&path, &setup)?;
            assert_eq!(load_eval_setup_from(&path), Some(setup));
        }
        assert_eq!(
            fs::read_to_string(&path)?,
            "version=1\nmodel.claude-code=sonnet\ndrafting_model=haiku\ntrials_at_once=1\nrun_tokens=\n"
        );
        #[cfg(unix)]
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }

    /// A setup with efforts saves them as version 2; a version 1 file (no efforts) still loads.
    #[test]
    fn efforts_round_trip_and_a_version_1_file_still_loads() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("eval-setup");
        fs::write(
            &path,
            "version=1\nmodel.claude-code=sonnet\ndrafting_model=haiku\ntrials_at_once=1\nrun_tokens=\n",
        )?;
        let old = load_eval_setup_from(&path).unwrap_or_else(|| panic!("a version 1 file loads"));
        assert!(old.efforts().is_empty());
        let high = EvalEffort::new("high").unwrap_or_else(|error| panic!("{error}"));
        let setup = both().with_efforts(BTreeMap::from([
            (HarnessId::Codex, high.clone()),
            (HarnessId::Cursor, high.clone()),
        ]));
        assert_eq!(setup.effort_for(HarnessId::Codex), Some(&high));
        assert_eq!(setup.effort_for(HarnessId::Cursor), None, "not chosen");
        save_eval_setup_to(&path, &setup)?;
        let saved = fs::read_to_string(&path)?;
        assert!(saved.starts_with("version=2\n") && saved.contains("\neffort.codex=high"));
        assert_eq!(load_eval_setup_from(&path), Some(setup));
        Ok(())
    }

    /// A damaged file is "not set up": evals never start on choices it can't read.
    #[test]
    fn a_damaged_setup_file_reads_as_not_set_up() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("settings").join("eval-setup");
        save_eval_setup_to(&path, &both())?;
        let saved = fs::read_to_string(&path)?;
        let too_long = "m".repeat(MAX_MODEL_BYTES + 1);
        for damaged in [
            "sonnet\n".to_owned(),
            saved.replace("version=1", "version=3"),
            format!("{saved}effort.codex=high\n"),
            format!(
                "{}effort.cursor=high\n",
                saved.replace("version=1", "version=2")
            ),
            format!(
                "{}effort.codex=Very High\n",
                saved.replace("version=1", "version=2")
            ),
            saved
                .replace("model.codex=gpt-5-codex\n", "")
                .replace("model.claude-code=sonnet\n", ""),
            saved.replace("model.codex", "model.not-a-harness"),
            saved.replace("=gpt-5-codex", "="),
            saved.replace("=gpt-5-codex", &format!("={too_long}")),
            saved.replace("=gpt-5-codex", "=gpt 5"),
            format!("{saved}model.codex=o3\n"),
            saved.replace("trials_at_once=4", "trials_at_once=5"),
            saved.replace("trials_at_once=4", "trials_at_once=0"),
            saved.replace("run_tokens=400000", "run_tokens=0"),
            saved.replace("run_tokens=400000", "run_tokens=-1"),
            saved.replace("drafting_model=opus\n", ""),
            format!("{saved}extra=1\n"),
        ] {
            fs::write(&path, &damaged)?;
            assert_eq!(load_eval_setup_from(&path), None, "{damaged:?}");
        }
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        assert_eq!(load_eval_setup_from(&path), None);
        Ok(())
    }

    #[test]
    fn a_model_id_is_one_bounded_word() {
        assert_eq!(model("  sonnet \n").as_str(), "sonnet");
        assert_eq!(EvalModel::new(" "), Err(EvalModelError::Empty));
        assert_eq!(EvalModel::new("claude sonnet"), Err(EvalModelError::Spaces));
        assert_eq!(EvalModel::new("a\u{7}b"), Err(EvalModelError::Spaces));
        assert_eq!(
            EvalModel::new(&"m".repeat(MAX_MODEL_BYTES)).map(|model| model.as_str().len()),
            Ok(MAX_MODEL_BYTES)
        );
        assert_eq!(
            EvalModel::new(&"m".repeat(MAX_MODEL_BYTES + 1)),
            Err(EvalModelError::TooLong)
        );
    }

    #[test]
    fn a_setup_needs_a_harness_and_trials_at_once_stay_in_range() {
        assert_eq!(
            EvalSetup::new(BTreeMap::new(), EvalModel::default_drafting()),
            Err(EvalSetupError::NoHarness)
        );
        assert_eq!(
            (0..=5)
                .map(|count| TrialsAtOnce::new(count).map(TrialsAtOnce::get))
                .collect::<Vec<_>>(),
            [None, Some(1), Some(2), Some(3), Some(4), None]
        );
    }
}
