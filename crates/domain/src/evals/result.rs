//! What a trial produced, and the portable, counts-only record of a run
//! (docs/evals-plan.md, Model and Teams decisions 2–3).

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::canonical_json::CanonicalValue;
use crate::digest::sha256_hex;
use crate::errors::ValidationError;
use crate::eval_suite::{CaseId, EvalEffort, SuiteDigest};
use crate::harness::HarnessId;
use crate::identifiers::RevisionId;

/// What is delivered into a trial's home.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Arm {
    /// One Revision of the skill under test.
    Revision(RevisionId),
    /// Nothing: the baseline that uplift is measured against.
    NoSkill,
}

impl Arm {
    /// The stored form: the revision id, or `no-skill`.
    #[must_use]
    pub fn wire_value(&self) -> &str {
        match self {
            Self::Revision(revision) => revision.as_str(),
            Self::NoSkill => "no-skill",
        }
    }

    /// Parses the stored form.
    ///
    /// # Errors
    ///
    /// Returns a validation error for an invalid revision id.
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        if value == "no-skill" {
            Ok(Self::NoSkill)
        } else {
            RevisionId::try_new(value).map(Self::Revision)
        }
    }

    /// Whether nothing is delivered: the no-skill arm never grades whether the skill loaded.
    #[must_use]
    pub const fn is_no_skill(&self) -> bool {
        matches!(self, Self::NoSkill)
    }
}

/// One grader a trial failed, in plain words.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GraderFailure {
    /// The check, as [`super::suite::Grader::describe`] words it.
    pub check: String,
    /// What happened instead.
    pub observed: String,
}

/// Why a trial says nothing about the skill: the harness, its login or Kitling broke.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum InfrastructureReason {
    /// The harness's command isn't installed, or is older than its spec's `min_version`.
    HarnessMissing { detail: String },
    /// The harness says it isn't logged in.
    NotLoggedIn,
    /// A usage or rate limit refused the trial; `resets_at_ms` is when it resets (Unix
    /// milliseconds), when the harness said. A run pauses on it instead of keeping the trial.
    UsageLimit { resets_at_ms: Option<i64> },
    /// The harness doesn't know the model the trial asked for; `message` is what it said.
    UnknownModel { message: String },
    /// No event before the timeout.
    TimedOut { seconds: u64 },
    /// The harness exited non-zero before any turn ended.
    Crashed {
        exit_code: Option<i32>,
        detail: String,
    },
    /// The harness reported an error event.
    HarnessError { message: String },
    /// Kitling couldn't prepare the trial (home, delivery, stand-ins).
    Setup { detail: String },
    /// The user stopped the run.
    Cancelled,
    /// A model judge gave no verdict (it couldn't tell, or didn't run) and no other grader
    /// failed, so the trial can't be graded.
    NotJudged { criterion: String },
}

impl fmt::Display for InfrastructureReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HarnessMissing { detail } => write!(formatter, "harness unavailable: {detail}"),
            Self::NotLoggedIn => formatter.write_str("the harness isn't logged in"),
            Self::UsageLimit { .. } => formatter.write_str("the harness's usage limit was reached"),
            Self::UnknownModel { message } => {
                write!(formatter, "the harness doesn't know the model: {message}")
            }
            Self::TimedOut { seconds } => write!(formatter, "no answer within {seconds}s"),
            Self::Crashed { exit_code, detail } => match exit_code {
                Some(code) => write!(formatter, "exited with {code}: {detail}"),
                None => write!(formatter, "stopped by a signal: {detail}"),
            },
            Self::HarnessError { message } => write!(formatter, "harness error: {message}"),
            Self::Setup { detail } => write!(formatter, "couldn't prepare the trial: {detail}"),
            Self::Cancelled => formatter.write_str("stopped"),
            Self::NotJudged { criterion } => {
                write!(formatter, "the model judge gave no verdict on: {criterion}")
            }
        }
    }
}

/// How one trial ended.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "outcome",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum TrialOutcome {
    Pass,
    Fail {
        failed: Vec<GraderFailure>,
    },
    /// Counts neither for nor against the skill, and stays out of every denominator.
    Infrastructure {
        reason: InfrastructureReason,
    },
}

impl TrialOutcome {
    /// The stored outcome word: `pass`, `fail` or `infrastructure`.
    #[must_use]
    pub const fn wire_value(&self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail { .. } => "fail",
            Self::Infrastructure { .. } => "infrastructure",
        }
    }
}

/// What one trial cost. Measured, never graded.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrialMetrics {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub commands: u32,
    pub duration_ms: u64,
}

/// Where a result came from. Results from different provenances are never blended.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum Provenance {
    /// Run by this app on this machine.
    ThisMac,
    /// A results file committed to a repository.
    Repository { path: String },
}

/// Pass and try counts for one case of one arm. Infrastructure failures are counted apart.
///
/// Passes never exceed graded tries: [`Self::try_new`] and deserialization refuse it, and
/// [`Self::record`] keeps it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", try_from = "CaseCountsWire")]
pub struct CaseCounts {
    passes: u32,
    /// Graded trials: passes plus failures.
    tries: u32,
    infrastructure: u32,
}

/// [`CaseCounts`] as written, before its invariant is checked.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CaseCountsWire {
    passes: u32,
    tries: u32,
    infrastructure: u32,
}

impl TryFrom<CaseCountsWire> for CaseCounts {
    type Error = ValidationError;

    fn try_from(wire: CaseCountsWire) -> Result<Self, Self::Error> {
        Self::try_new(wire.passes, wire.tries, wire.infrastructure)
    }
}

impl CaseCounts {
    /// Counts from their parts.
    ///
    /// # Errors
    ///
    /// Returns a validation error when `passes` exceeds `tries`.
    pub fn try_new(passes: u32, tries: u32, infrastructure: u32) -> Result<Self, ValidationError> {
        if passes > tries {
            return Err(ValidationError::new(
                "Case counts have more passes than tries",
                "cases",
            ));
        }
        Ok(Self {
            passes,
            tries,
            infrastructure,
        })
    }

    /// Graded trials that passed.
    #[must_use]
    pub const fn passes(self) -> u32 {
        self.passes
    }

    /// Graded trials: passes plus failures.
    #[must_use]
    pub const fn tries(self) -> u32 {
        self.tries
    }

    /// Graded trials that failed.
    #[must_use]
    pub const fn failures(self) -> u32 {
        self.tries - self.passes
    }

    /// Trials that say nothing about the skill.
    #[must_use]
    pub const fn infrastructure(self) -> u32 {
        self.infrastructure
    }

    /// Adds one trial's outcome.
    pub const fn record(&mut self, outcome: &TrialOutcome) {
        match outcome {
            TrialOutcome::Pass => {
                self.passes += 1;
                self.tries += 1;
            }
            TrialOutcome::Fail { .. } => self.tries += 1,
            TrialOutcome::Infrastructure { .. } => self.infrastructure += 1,
        }
    }

    /// Whether every graded trial passed and at least one was graded: pass^k.
    #[must_use]
    pub const fn passed_every_time(self) -> bool {
        self.tries > 0 && self.passes == self.tries
    }
}

/// A portable, immutable, counts-only record of one arm's run on one harness.
///
/// It holds no transcript, output, prompt or path, so it can be committed to a team's repository.
/// Its id is the SHA-256 of its canonical encoding, like a Revision's.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalResultV1 {
    pub revision_id: RevisionId,
    pub suite_digest: SuiteDigest,
    pub harness: HarnessId,
    pub harness_version: String,
    pub model: String,
    /// The effort the trials were asked to run at; `None` (the harness's default) is left out of
    /// the JSON and the canonical encoding, so records without one keep their id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<EvalEffort>,
    pub kitling_version: String,
    pub cases: BTreeMap<CaseId, CaseCounts>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// RFC 3339 UTC.
    pub ran_at: String,
    pub provenance: Provenance,
}

impl EvalResultV1 {
    /// The schema tag written into every encoding.
    pub const SCHEMA: &'static str = "kitling.eval-result/1";

    /// The record's content identity: `sha256:<hex>` of its canonical encoding.
    #[must_use]
    pub fn id(&self) -> String {
        format!("sha256:{}", sha256_hex(self.canonical().encode()))
    }

    /// The canonical JSON: every key present, keys sorted, integers only.
    #[must_use]
    pub fn canonical(&self) -> CanonicalValue {
        let provenance = match &self.provenance {
            Provenance::ThisMac => CanonicalValue::object([
                ("kind", CanonicalValue::string("this-mac")),
                ("path", CanonicalValue::Null),
            ]),
            Provenance::Repository { path } => CanonicalValue::object([
                ("kind", CanonicalValue::string("repository")),
                ("path", CanonicalValue::string(path.clone())),
            ]),
        };
        let mut encoding = CanonicalValue::object([
            ("schema", CanonicalValue::string(Self::SCHEMA)),
            (
                "revisionId",
                CanonicalValue::string(self.revision_id.as_str()),
            ),
            (
                "suiteDigest",
                CanonicalValue::string(self.suite_digest.as_str()),
            ),
            ("harness", CanonicalValue::string(self.harness.wire_value())),
            (
                "harnessVersion",
                CanonicalValue::string(self.harness_version.clone()),
            ),
            ("model", CanonicalValue::string(self.model.clone())),
            (
                "kitlingVersion",
                CanonicalValue::string(self.kitling_version.clone()),
            ),
            (
                "cases",
                CanonicalValue::Object(
                    self.cases
                        .iter()
                        .map(|(case, counts)| {
                            (
                                case.as_str().to_owned(),
                                CanonicalValue::object([
                                    ("passes", CanonicalValue::Integer(u64::from(counts.passes))),
                                    ("tries", CanonicalValue::Integer(u64::from(counts.tries))),
                                    (
                                        "infrastructure",
                                        CanonicalValue::Integer(u64::from(counts.infrastructure)),
                                    ),
                                ]),
                            )
                        })
                        .collect(),
                ),
            ),
            ("inputTokens", CanonicalValue::Integer(self.input_tokens)),
            ("outputTokens", CanonicalValue::Integer(self.output_tokens)),
            ("ranAt", CanonicalValue::string(self.ran_at.clone())),
            ("provenance", provenance),
        ]);
        if let (Some(effort), CanonicalValue::Object(fields)) = (&self.effort, &mut encoding) {
            fields.insert("effort".to_owned(), CanonicalValue::string(effort.as_str()));
        }
        encoding
    }

    /// Reads a record written by [`Self::canonical`] or `serde_json`, refusing unknown fields.
    ///
    /// # Errors
    ///
    /// Returns a validation error for malformed JSON or a field outside the schema.
    pub fn from_json(text: &str) -> Result<Self, ValidationError> {
        let invalid =
            |error: serde_json::Error| ValidationError::new(error.to_string(), "evalResult");
        let mut record: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(text).map_err(invalid)?;
        match record.remove("schema") {
            Some(serde_json::Value::String(schema)) if schema == Self::SCHEMA => {}
            other => {
                return Err(ValidationError::new(
                    format!("unknown eval result schema {other:?}"),
                    "schema",
                ));
            }
        }
        serde_json::from_value(serde_json::Value::Object(record)).map_err(invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> EvalResultV1 {
        let mut cases = BTreeMap::new();
        let mut counts = CaseCounts::default();
        counts.record(&TrialOutcome::Pass);
        counts.record(&TrialOutcome::Fail { failed: Vec::new() });
        counts.record(&TrialOutcome::Infrastructure {
            reason: InfrastructureReason::NotLoggedIn,
        });
        cases.insert(
            CaseId::try_new("a").unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
            counts,
        );
        EvalResultV1 {
            revision_id: RevisionId::try_new(format!("sha256:{}", "a".repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
            suite_digest: SuiteDigest::try_new(format!("sha256:{}", "b".repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
            harness: HarnessId::ClaudeCode,
            harness_version: "2.1.330".to_owned(),
            model: "haiku".to_owned(),
            effort: None,
            kitling_version: "0.1.0".to_owned(),
            cases,
            input_tokens: 10,
            output_tokens: 2,
            ran_at: "2026-11-22T00:00:00Z".to_owned(),
            provenance: Provenance::ThisMac,
        }
    }

    #[test]
    fn counts_keep_infrastructure_out_of_tries() {
        let counts = record()
            .cases
            .into_values()
            .next()
            .unwrap_or_else(|| panic!("{}", "one case"));
        assert_eq!(CaseCounts::try_new(1, 2, 1), Ok(counts));
        assert_eq!(counts.failures(), 1);
        assert!(!counts.passed_every_time());
    }

    #[test]
    fn counts_never_have_more_passes_than_tries() {
        assert_eq!(
            CaseCounts::try_new(3, 2, 0).map_err(|error| error.field),
            Err("cases".to_owned())
        );
        let mut value: serde_json::Value = serde_json::from_str(&record().canonical().encode())
            .unwrap_or_else(|error| panic!("{error:?}: {}", "json"));
        value["cases"]["a"]["passes"] = serde_json::Value::from(5);
        let error = EvalResultV1::from_json(&value.to_string())
            .err()
            .unwrap_or_else(|| panic!("{}", "more passes than tries is refused"));
        assert!(
            error.message.contains("more passes than tries"),
            "{error:?}"
        );
    }

    #[test]
    fn a_record_round_trips_through_canonical_json_with_a_stable_id() {
        let original = record();
        let encoded = original.canonical().encode();
        let decoded = EvalResultV1::from_json(&encoded)
            .unwrap_or_else(|error| panic!("{error:?}: {}", "decodes"));
        assert_eq!(decoded, original);
        assert_eq!(decoded.id(), original.id());
        assert!(!encoded.contains("prompt"), "a record never holds a prompt");
    }

    #[test]
    fn a_record_with_a_field_outside_the_schema_is_rejected() {
        let mut value: serde_json::Value = serde_json::from_str(&record().canonical().encode())
            .unwrap_or_else(|error| panic!("{error:?}: {}", "json"));
        value["transcript"] = serde_json::Value::String("leak".to_owned());
        assert!(EvalResultV1::from_json(&value.to_string()).is_err());
    }

    #[test]
    fn arms_round_trip_their_wire_value() {
        let revision = Arm::Revision(
            RevisionId::try_new(format!("sha256:{}", "c".repeat(64)))
                .unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
        );
        for arm in [revision, Arm::NoSkill] {
            assert_eq!(Arm::parse(arm.wire_value()), Ok(arm));
        }
    }
}
