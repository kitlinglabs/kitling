//! Set up evals.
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

use super::{PreferenceError, preference_file_path, write_private_file};

const EVAL_SETUP_FILE_NAME: &str = "eval-setup";

pub const DEFAULT_DRAFTING_MODEL: &str = "haiku";

pub const MAX_MODEL_BYTES: usize = 256;

pub const MAX_TRIALS_AT_ONCE: u8 = 4;

/// The model id a harness runs on: an alias such as `sonnet`, or a full id.
///
/// It is 1 to [`MAX_MODEL_BYTES`] bytes with no whitespace or control characters, so it is one
/// argument and one line in the preference file.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EvalModel(String);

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

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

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

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct TrialsAtOnce(u8);

impl TrialsAtOnce {
    pub const ONE: Self = Self(1);

    #[must_use]
    pub const fn new(count: u8) -> Option<Self> {
        if count >= 1 && count <= MAX_TRIALS_AT_ONCE {
            Some(Self(count))
        } else {
            None
        }
    }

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
    #[error("choose at least one AI harness")]
    NoHarness,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalSetup {
    harnesses: BTreeMap<HarnessId, EvalModel>,
    efforts: BTreeMap<HarnessId, EvalEffort>,
    drafting_harness: HarnessId,
    drafting_model: EvalModel,
    drafting_effort: Option<EvalEffort>,
    trials_at_once: TrialsAtOnce,
    run_token_budget: Option<NonZeroU64>,
}

impl EvalSetup {
    pub fn new(
        harnesses: BTreeMap<HarnessId, EvalModel>,
        drafting_model: EvalModel,
    ) -> Result<Self, EvalSetupError> {
        let Some(&first_harness) = harnesses.keys().next() else {
            return Err(EvalSetupError::NoHarness);
        };
        let drafting_harness = if harnesses.contains_key(&HarnessId::ClaudeCode) {
            HarnessId::ClaudeCode
        } else {
            first_harness
        };
        Ok(Self {
            harnesses,
            efforts: BTreeMap::new(),
            drafting_harness,
            drafting_model,
            drafting_effort: None,
            trials_at_once: TrialsAtOnce::ONE,
            run_token_budget: None,
        })
    }

    #[must_use]
    pub fn with_efforts(mut self, mut efforts: BTreeMap<HarnessId, EvalEffort>) -> Self {
        efforts.retain(|harness, _| self.harnesses.contains_key(harness));
        self.efforts = efforts;
        self
    }

    /// Sets the harness used for drafting cases and judging task results, when that harness is
    /// enabled in this setup; a disabled harness is ignored so evals never invoke one.
    #[must_use]
    pub fn with_drafting_harness(mut self, harness: HarnessId) -> Self {
        if self.harnesses.contains_key(&harness) {
            self.drafting_harness = harness;
        }
        self
    }

    #[must_use]
    pub fn with_drafting_effort(mut self, effort: Option<EvalEffort>) -> Self {
        self.drafting_effort = effort;
        self
    }
    #[must_use]
    pub const fn with_trials_at_once(mut self, trials_at_once: TrialsAtOnce) -> Self {
        self.trials_at_once = trials_at_once;
        self
    }

    #[must_use]
    pub const fn with_run_token_budget(mut self, budget: Option<NonZeroU64>) -> Self {
        self.run_token_budget = budget;
        self
    }

    /// This setup with only the harnesses `turned_on` keeps: a harness turned off since Set up
    /// evals saved it is neither offered nor run. The drafting harness stays as saved.
    #[must_use]
    pub fn limited_to(mut self, turned_on: impl Fn(HarnessId) -> bool) -> Self {
        self.harnesses.retain(|harness, _| turned_on(*harness));
        let kept = &self.harnesses;
        self.efforts.retain(|harness, _| kept.contains_key(harness));
        self
    }

    #[must_use]
    pub const fn models(&self) -> &BTreeMap<HarnessId, EvalModel> {
        &self.harnesses
    }

    pub fn harnesses(&self) -> impl Iterator<Item = HarnessId> + '_ {
        self.harnesses.keys().copied()
    }

    #[must_use]
    pub fn model_for(&self, harness: HarnessId) -> Option<&EvalModel> {
        self.harnesses.get(&harness)
    }

    #[must_use]
    pub const fn efforts(&self) -> &BTreeMap<HarnessId, EvalEffort> {
        &self.efforts
    }

    #[must_use]
    pub fn effort_for(&self, harness: HarnessId) -> Option<&EvalEffort> {
        self.efforts.get(&harness)
    }

    #[must_use]
    pub const fn drafting_harness(&self) -> HarnessId {
        self.drafting_harness
    }

    #[must_use]
    pub const fn drafting_model(&self) -> &EvalModel {
        &self.drafting_model
    }

    #[must_use]
    pub const fn drafting_effort(&self) -> Option<&EvalEffort> {
        self.drafting_effort.as_ref()
    }

    #[must_use]
    pub const fn trials_at_once(&self) -> TrialsAtOnce {
        self.trials_at_once
    }

    #[must_use]
    pub fn parallelism(&self) -> engine::eval_estimate::Parallelism {
        engine::eval_estimate::Parallelism {
            workers_per_harness: std::num::NonZeroU32::new(u32::from(self.trials_at_once.get()))
                .unwrap_or(std::num::NonZeroU32::MIN),
        }
    }

    #[must_use]
    pub const fn run_token_budget(&self) -> Option<NonZeroU64> {
        self.run_token_budget
    }

    fn to_file(&self) -> String {
        use std::fmt::Write as _;
        // Version 3 adds drafting_harness and optional drafting_effort; version 2 adds per-harness
        // effort lines; a setup without those stays version 1.
        let needs_v3 =
            self.drafting_harness != HarnessId::ClaudeCode || self.drafting_effort.is_some();
        let mut text = String::from(if needs_v3 {
            "version=3"
        } else if !self.efforts.is_empty() {
            "version=2"
        } else {
            "version=1"
        });
        for (harness, model) in &self.harnesses {
            let _ = write!(text, "\nmodel.{}={model}", harness.wire_value());
        }
        for (harness, effort) in &self.efforts {
            let _ = write!(text, "\neffort.{}={effort}", harness.wire_value());
        }
        if needs_v3 {
            let _ = write!(
                text,
                "\ndrafting_harness={}",
                self.drafting_harness.wire_value()
            );
            if let Some(effort) = &self.drafting_effort {
                let _ = write!(text, "\ndrafting_effort={effort}");
            }
        }
        let _ = write!(
            text,
            "\ndrafting_model={}\ntrials_at_once={}\nrun_tokens={}",
            self.drafting_model,
            self.trials_at_once.get(),
            self.run_token_budget
                .map_or_else(String::new, |tokens| tokens.to_string()),
        );
        text
    }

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
        let has_drafting_harness = fields.contains_key("drafting_harness");
        let has_drafting_effort = fields.contains_key("drafting_effort");
        let expected_fields =
            4 + usize::from(has_drafting_harness) + usize::from(has_drafting_effort);
        let readable = match version {
            Some("1") => efforts.is_empty() && !has_drafting_harness && !has_drafting_effort,
            Some("2") => {
                efforts
                    .keys()
                    .all(|harness| harnesses.contains_key(harness))
                    && !has_drafting_harness
                    && !has_drafting_effort
            }
            Some("3") => {
                efforts
                    .keys()
                    .all(|harness| harnesses.contains_key(harness))
                    && has_drafting_harness
            }
            _ => false,
        };
        if fields.len() != expected_fields || !readable {
            return None;
        }
        let drafting_harness = if let Some(raw) = fields.get("drafting_harness").copied() {
            let harness = HarnessId::built_in(raw)?;
            if !harnesses.contains_key(&harness) {
                return None;
            }
            Some(harness)
        } else {
            None
        };
        let drafting_effort = if let Some(raw) = fields.get("drafting_effort").copied() {
            Some(EvalEffort::new(raw).ok()?)
        } else {
            None
        };
        let saved_drafting_model = EvalModel::new(fields.get("drafting_model")?).ok()?;
        // Before version 3 the drafting model was always a Claude Code model. Without Claude
        // Code, drafting falls back to the first harness, so it takes that harness's own model.
        let drafting_model = if drafting_harness.is_none()
            && !harnesses.contains_key(&HarnessId::ClaudeCode)
            && let Some(model) = harnesses.values().next()
        {
            model.clone()
        } else {
            saved_drafting_model
        };
        let trials_at_once = TrialsAtOnce::new(fields.get("trials_at_once")?.parse().ok()?)?;
        let run_token_budget = match fields.get("run_tokens").copied()? {
            "" => None,
            tokens => Some(tokens.parse::<NonZeroU64>().ok()?),
        };
        let mut setup = Self::new(harnesses, drafting_model)
            .ok()?
            .with_efforts(efforts)
            .with_drafting_effort(drafting_effort)
            .with_trials_at_once(trials_at_once)
            .with_run_token_budget(run_token_budget);
        if let Some(harness) = drafting_harness {
            setup = setup.with_drafting_harness(harness);
        }
        Some(setup)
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

pub fn save_eval_setup(setup: &EvalSetup) -> Result<(), PreferenceError> {
    super::save_setting(EVAL_SETUP_FILE_NAME, |path| save_eval_setup_to(path, setup))
}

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
    fn a_setup_limited_to_the_harnesses_turned_on() {
        let effort =
            |value: &str| EvalEffort::new(value).unwrap_or_else(|error| panic!("{error:?}"));
        let saved = both().with_efforts(BTreeMap::from([
            (HarnessId::ClaudeCode, effort("high")),
            (HarnessId::Codex, effort("low")),
        ]));
        let limited = saved
            .clone()
            .limited_to(|harness| harness == HarnessId::ClaudeCode);
        assert_eq!(
            limited.harnesses().collect::<Vec<_>>(),
            [HarnessId::ClaudeCode]
        );
        assert_eq!(
            limited.efforts(),
            &BTreeMap::from([(HarnessId::ClaudeCode, effort("high"))])
        );
        assert_eq!(limited.trials_at_once(), saved.trials_at_once());
        assert_eq!(saved.clone().limited_to(|_| true), saved);
        assert_eq!(saved.limited_to(|_| false).harnesses().count(), 0);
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

    /// Before version 3, drafting always ran on Claude Code, so a file without Claude Code drafts
    /// on its first harness with that harness's own model, never the leftover Claude model.
    #[test]
    fn an_old_file_without_claude_code_drafts_on_its_harness_model() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("eval-setup");
        for version in ["1", "2"] {
            fs::write(
                &path,
                format!(
                    "version={version}\nmodel.codex=gpt-5.6-luna\ndrafting_model=opus\ntrials_at_once=1\nrun_tokens=\n"
                ),
            )?;
            let setup = load_eval_setup_from(&path)
                .unwrap_or_else(|| panic!("a version {version} file loads"));
            assert_eq!(setup.drafting_harness(), HarnessId::Codex);
            assert_eq!(setup.drafting_model(), &model("gpt-5.6-luna"));
            assert_eq!(setup.drafting_effort(), None);
        }
        fs::write(
            &path,
            "version=1\nmodel.claude-code=sonnet\nmodel.codex=gpt-5.6-luna\ndrafting_model=opus\ntrials_at_once=1\nrun_tokens=\n",
        )?;
        let with_claude = load_eval_setup_from(&path).unwrap_or_else(|| panic!("loads"));
        assert_eq!(with_claude.drafting_harness(), HarnessId::ClaudeCode);
        assert_eq!(with_claude.drafting_model(), &model("opus"));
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
