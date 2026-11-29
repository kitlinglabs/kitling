//! A skill's eval suite: the cases in its Revision's `evals/` folder and the suite digest that
//! decides which results can be compared (docs/evals-plan.md, Model).
//!
//! A suite is read from a Revision's files, so changing a case is a new Revision. Results are
//! comparable only when they share a [`SuiteDigest`]; the digest is the SHA-256 of the cases'
//! canonical JSON encoding, so it never depends on how a file was laid out on disk.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::canonical_json::CanonicalValue;
use crate::digest::sha256_hex;
use crate::errors::ValidationError;
use crate::harness::HarnessId;

/// The folder below a skill's root that holds its cases. It is never delivered to a harness.
pub const EVALS_FOLDER: &str = "evals";

/// The most cases one suite may hold; a larger folder is refused rather than truncated, so a
/// digest always covers every case.
pub const MAX_CASES: usize = 200;

/// The longest prompt a case may carry, in bytes.
pub const MAX_PROMPT_BYTES: usize = 32 * 1024;

/// Whether `relative_path` (a bundle path with `/` separators) lies inside the `evals/` folder.
#[must_use]
pub fn is_eval_path(relative_path: &str) -> bool {
    relative_path
        .strip_prefix(EVALS_FOLDER)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Why an attempt may not change the eval cases.
///
/// An unpublished version (an agent's attempt) carries the cases of the version it was tried
/// on: the cases are the exam, and an attempt that rewrote them would grade itself
/// (docs/mcp-agent-ux-plan.md, 5.3).
pub const ATTEMPT_CHANGES_EVALS: &str = "an unpublished version can't change the eval cases in \
    evals/; change them with eval_suite_save, which keeps held-out cases the user's";

/// Whether `after` holds other `evals/` files than `before`: one added, removed or changed.
#[must_use]
pub fn evals_changed<'a>(
    before: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    after: impl IntoIterator<Item = (&'a str, &'a [u8])>,
) -> bool {
    fn evals<'a>(
        files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    ) -> BTreeMap<&'a str, &'a [u8]> {
        files
            .into_iter()
            .filter(|(path, _)| is_eval_path(path))
            .collect()
    }
    evals(before) != evals(after)
}

/// A case's stable identity: its folder name, kept across Revisions so a case keeps its history
/// when its text changes.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct CaseId(String);

impl CaseId {
    /// The longest case id, in bytes.
    pub const MAX_LEN: usize = 96;

    /// Validates a case id: lowercase ASCII letters, digits, `-` and `_`, starting with a letter
    /// or digit, so it is always a safe single path component.
    ///
    /// # Errors
    ///
    /// Returns a validation error for an empty, overlong or unsafe id.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= Self::MAX_LEN
            && value
                .chars()
                .next()
                .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
            && value.chars().all(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || matches!(character, '-' | '_')
            });
        if valid {
            Ok(Self(value))
        } else {
            Err(ValidationError::new(
                format!("{value:?} is not a case id: use lowercase letters, digits, - and _"),
                "caseId",
            ))
        }
    }

    /// Derives a case id from free text (an imported row's id or prompt), lowercasing it and
    /// replacing every other character with `-`.
    ///
    /// # Errors
    ///
    /// Returns a validation error when nothing usable is left.
    pub fn slugify(text: &str) -> Result<Self, ValidationError> {
        let mut slug = String::new();
        for character in text.chars().flat_map(char::to_lowercase) {
            if character.is_ascii_alphanumeric() {
                slug.push(character);
            } else if !slug.ends_with('-') && !slug.is_empty() {
                slug.push('-');
            }
            if slug.len() >= Self::MAX_LEN {
                break;
            }
        }
        Self::try_new(slug.trim_end_matches('-').to_owned())
    }

    /// The id as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for CaseId {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<CaseId> for String {
    fn from(value: CaseId) -> Self {
        value.0
    }
}

impl fmt::Display for CaseId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The SHA-256 of a suite's canonical encoding, as `sha256:<hex>`.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct SuiteDigest(String);

impl SuiteDigest {
    /// Wraps a stored digest, checking its shape.
    ///
    /// # Errors
    ///
    /// Returns a validation error unless the value is `sha256:` and 64 lowercase hex digits.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if is_sha256(&value) {
            Ok(Self(value))
        } else {
            Err(ValidationError::new(
                "Suite digest has an unknown shape",
                "suiteDigest",
            ))
        }
    }

    /// The digest as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The first eight hex digits, for display.
    #[must_use]
    pub fn short(&self) -> &str {
        self.0.get(7..15).unwrap_or(&self.0)
    }
}

/// Whether `value` is `sha256:` and 64 lowercase hex digits.
fn is_sha256(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .chars()
                .all(|character| character.is_ascii_digit() || matches!(character, 'a'..='f'))
    })
}

/// The SHA-256 of one case's canonical encoding ([`EvalCase::digest`]), as `sha256:<hex>`:
/// half of what a stored trial's result is reused under (with [`DeliveredDigest`]).
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct CaseDigest(String);

impl CaseDigest {
    /// Wraps a stored digest, checking its shape.
    ///
    /// # Errors
    ///
    /// Returns a validation error unless the value is `sha256:` and 64 lowercase hex digits.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if is_sha256(&value) {
            Ok(Self(value))
        } else {
            Err(ValidationError::new(
                "Case digest has an unknown shape",
                "caseDigest",
            ))
        }
    }

    /// The digest as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CaseDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The SHA-256 of what one arm delivers to a harness, as `sha256:<hex>`.
///
/// It covers the skill's files without `evals/` and the Resource fields that shape the
/// delivered `SKILL.md` (name, slug, description, invocation policy, entrypoint), or a fixed
/// value for the arm without the skill. Two Revisions that differ only in `evals/` deliver the
/// same digest.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct DeliveredDigest(String);

impl DeliveredDigest {
    /// Wraps a stored digest, checking its shape.
    ///
    /// # Errors
    ///
    /// Returns a validation error unless the value is `sha256:` and 64 lowercase hex digits.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if is_sha256(&value) {
            Ok(Self(value))
        } else {
            Err(ValidationError::new(
                "Delivered digest has an unknown shape",
                "deliveredDigest",
            ))
        }
    }

    /// The arm without the skill: nothing is delivered, the same for every skill and version.
    #[must_use]
    pub fn nothing() -> Self {
        Self::of(
            CanonicalValue::object([
                ("schema", CanonicalValue::string(DELIVERED_SCHEMA)),
                ("skill", CanonicalValue::Null),
            ])
            .encode(),
        )
    }

    /// What delivering `resource` with `files` (each relative path, executable bit and bytes)
    /// puts in a trial home. Files under `evals/` are left out, as delivery leaves them out.
    #[must_use]
    pub fn of_skill<'a>(
        resource: &crate::resource::ResourceFields,
        files: impl IntoIterator<Item = (&'a str, bool, &'a [u8])>,
    ) -> Self {
        let mut files: Vec<(&str, bool, &[u8])> = files
            .into_iter()
            .filter(|(path, ..)| !is_eval_path(path))
            .collect();
        files.sort_by(|left, right| left.0.cmp(right.0));
        let policy = resource.invocation_policy;
        Self::of(
            CanonicalValue::object([
                ("schema", CanonicalValue::string(DELIVERED_SCHEMA)),
                (
                    "skill",
                    CanonicalValue::object([
                        ("name", CanonicalValue::string(resource.name.clone())),
                        ("slug", CanonicalValue::string(resource.slug.as_str())),
                        (
                            "description",
                            CanonicalValue::string(resource.description.clone()),
                        ),
                        (
                            "allowModelInvocation",
                            CanonicalValue::Bool(policy.allow_model_invocation),
                        ),
                        (
                            "userInvocation",
                            CanonicalValue::string(policy.user.wire_value()),
                        ),
                        (
                            "entrypointPath",
                            CanonicalValue::string(resource.entrypoint_path.clone()),
                        ),
                        (
                            "entrypoint",
                            CanonicalValue::string(sha256_hex(&resource.entrypoint_content)),
                        ),
                        (
                            "files",
                            CanonicalValue::Array(
                                files
                                    .into_iter()
                                    .map(|(path, executable, content)| {
                                        CanonicalValue::object([
                                            ("path", CanonicalValue::string(path)),
                                            ("executable", CanonicalValue::Bool(executable)),
                                            ("sha256", CanonicalValue::string(sha256_hex(content))),
                                        ])
                                    })
                                    .collect(),
                            ),
                        ),
                    ]),
                ),
            ])
            .encode(),
        )
    }

    fn of(encoding: impl AsRef<[u8]>) -> Self {
        Self(format!("sha256:{}", sha256_hex(encoding)))
    }

    /// The digest as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeliveredDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The schema [`DeliveredDigest`] encodings name.
const DELIVERED_SCHEMA: &str = "kitling.eval-delivered/1";

impl fmt::Display for SuiteDigest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

string_enum!(TriggerExpectation {
    ShouldLoad => "should-load",
    ShouldNotLoad => "should-not-load",
});

string_enum!(TrialKind {
    ShouldLoad => "should-load",
    ShouldNotLoad => "should-not-load",
    Task => "task",
});

impl TrialKind {
    /// What a trial of `case` is, for timing and token estimates: each kind takes its own
    /// time.
    #[must_use]
    pub const fn of(case: &EvalCase) -> Self {
        match case.kind {
            CaseKind::Trigger {
                expect: TriggerExpectation::ShouldLoad,
            } => Self::ShouldLoad,
            CaseKind::Trigger {
                expect: TriggerExpectation::ShouldNotLoad,
            } => Self::ShouldNotLoad,
            CaseKind::Task { .. } => Self::Task,
        }
    }
}

string_enum!(CaseSplit {
    Tuning => "tuning",
    HeldOut => "held-out",
});

string_enum!(RegexTarget {
    LastMessage => "last-message",
    Files => "files",
    Trace => "trace",
});

string_enum!(MatchExpectation {
    Matches => "matches",
    DoesNotMatch => "does-not-match",
});

/// A grader's regular expression, in Rust `regex` syntax.
///
/// It is compiled when the suite is read, so an invalid pattern fails the suite instead of
/// failing the skill. It is unanchored: `npm test` matches any text containing it.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct RegexPattern {
    source: String,
    regex: regex::Regex,
}

impl RegexPattern {
    /// Compiles `source`.
    ///
    /// # Errors
    ///
    /// Returns a validation error naming the pattern when it isn't a valid regular expression.
    pub fn try_new(source: impl Into<String>) -> Result<Self, ValidationError> {
        let source = source.into();
        match regex::Regex::new(&source) {
            Ok(regex) => Ok(Self { source, regex }),
            Err(error) => Err(ValidationError::new(
                format!("`{source}` isn't a valid pattern: {error}"),
                "pattern",
            )),
        }
    }

    /// The pattern as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// Whether the pattern matches anywhere in `text`.
    #[must_use]
    pub fn is_match(&self, text: &str) -> bool {
        self.regex.is_match(text)
    }
}

impl PartialEq for RegexPattern {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl Eq for RegexPattern {}

impl TryFrom<String> for RegexPattern {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<RegexPattern> for String {
    fn from(value: RegexPattern) -> Self {
        value.source
    }
}

/// A relative path inside the trial workspace, never absolute and never leaving it.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct WorkspacePath(String);

impl WorkspacePath {
    /// Validates a workspace-relative path: `/`-separated, no empty, `.` or `..` component, and
    /// not absolute.
    ///
    /// # Errors
    ///
    /// Returns a validation error for a path that could leave the workspace.
    pub fn try_new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 512
            && !value.starts_with('/')
            && !value.contains('\\')
            && !value.contains('\0')
            && value
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..");
        if valid {
            Ok(Self(value))
        } else {
            Err(ValidationError::new(
                format!("{value:?} is not a path inside the workspace"),
                "path",
            ))
        }
    }

    /// The path as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for WorkspacePath {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<WorkspacePath> for String {
    fn from(value: WorkspacePath) -> Self {
        value.0
    }
}

/// One deterministic check of what a task trial did or left behind.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum Grader {
    /// The skill loaded (or didn't). In a two-arm run it is an indicator beside the score.
    SkillLoaded { expect: TriggerExpectation },
    /// A command ran whose command line `pattern` matches, or, with no pattern, any command.
    CommandRan { pattern: Option<RegexPattern> },
    /// A file exists in the workspace after the trial.
    FileExists { path: WorkspacePath },
    /// A regular expression over the last message, the workspace files or the whole trace.
    Regex {
        target: RegexTarget,
        pattern: RegexPattern,
        expect: MatchExpectation,
    },
    /// A stand-in tool was called, optionally with arguments (joined by spaces) containing
    /// `pattern` as a plain substring, not a regular expression.
    StandInCalled {
        tool: String,
        pattern: Option<String>,
    },
    /// A model judges one criterion, pass or fail (Phase 7). Its result is labelled
    /// "model-judged", and never gates a check until its verdicts have been labelled.
    Judge { criterion: String },
}

impl Grader {
    /// The grader in plain words, as a failure names it ("`report.md` exists").
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::SkillLoaded {
                expect: TriggerExpectation::ShouldLoad,
            } => "the skill loads".to_owned(),
            Self::SkillLoaded {
                expect: TriggerExpectation::ShouldNotLoad,
            } => "the skill doesn't load".to_owned(),
            Self::CommandRan { pattern: None } => "a command runs".to_owned(),
            Self::CommandRan {
                pattern: Some(pattern),
            } => format!("a command matching /{}/ runs", pattern.as_str()),
            Self::FileExists { path } => format!("`{}` exists", path.as_str()),
            Self::Regex {
                target,
                pattern,
                expect,
            } => {
                let target = match target {
                    RegexTarget::LastMessage => "the last message",
                    RegexTarget::Files => "the files",
                    RegexTarget::Trace => "the trace",
                };
                let verb = match expect {
                    MatchExpectation::Matches => "matches",
                    MatchExpectation::DoesNotMatch => "doesn't match",
                };
                format!("{target} {verb} /{}/", pattern.as_str())
            }
            Self::StandInCalled {
                tool,
                pattern: None,
            } => format!("`{tool}` is called"),
            Self::StandInCalled {
                tool,
                pattern: Some(pattern),
            } => format!("`{tool}` is called with arguments containing `{pattern}`"),
            Self::Judge { criterion } => format!("(model-judged) {criterion}"),
        }
    }

    fn canonical(&self) -> CanonicalValue {
        match self {
            Self::SkillLoaded { expect } => CanonicalValue::object([
                ("type", CanonicalValue::string("skill-loaded")),
                ("expect", CanonicalValue::string(expect.wire_value())),
            ]),
            Self::CommandRan { pattern } => CanonicalValue::object([
                ("type", CanonicalValue::string("command-ran")),
                (
                    "pattern",
                    CanonicalValue::optional_string(pattern.as_ref().map(RegexPattern::as_str)),
                ),
            ]),
            Self::FileExists { path } => CanonicalValue::object([
                ("type", CanonicalValue::string("file-exists")),
                ("path", CanonicalValue::string(path.as_str())),
            ]),
            Self::Regex {
                target,
                pattern,
                expect,
            } => CanonicalValue::object([
                ("type", CanonicalValue::string("regex")),
                ("target", CanonicalValue::string(target.wire_value())),
                ("pattern", CanonicalValue::string(pattern.as_str())),
                ("expect", CanonicalValue::string(expect.wire_value())),
            ]),
            Self::StandInCalled { tool, pattern } => CanonicalValue::object([
                ("type", CanonicalValue::string("stand-in-called")),
                ("tool", CanonicalValue::string(tool.clone())),
                (
                    "pattern",
                    CanonicalValue::optional_string(pattern.as_deref()),
                ),
            ]),
            Self::Judge { criterion } => CanonicalValue::object([
                ("type", CanonicalValue::string("judge")),
                ("criterion", CanonicalValue::string(criterion.clone())),
            ]),
        }
    }
}

/// What a case grades.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CaseKind {
    /// Graded only on whether the skill loaded; the trial stops once that's known.
    Trigger { expect: TriggerExpectation },
    /// Graded on what the trial did and left behind.
    Task { graders: Vec<Grader> },
}

/// A file copied into the trial workspace before the harness starts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaseFixture {
    pub path: WorkspacePath,
    pub content: Vec<u8>,
}

/// A logging stand-in put first on the trial's `PATH` in place of a real CLI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StandIn {
    /// The command name, a plain file name such as `gh`.
    pub tool: String,
    /// Printed to stdout on every call.
    pub reply: Vec<u8>,
}

/// One case of a suite.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalCase {
    pub id: CaseId,
    pub prompt: String,
    pub kind: CaseKind,
    pub fixtures: Vec<CaseFixture>,
    pub stand_ins: Vec<StandIn>,
    pub split: CaseSplit,
}

impl EvalCase {
    /// Whether any grader is model-judged, so a check never gates on it unvalidated.
    #[must_use]
    pub fn is_model_judged(&self) -> bool {
        matches!(
            &self.kind,
            CaseKind::Task { graders }
                if graders.iter().any(|grader| matches!(grader, Grader::Judge { .. }))
        )
    }

    /// How many model-judged graders grade a trial of this case: one judge call each.
    #[must_use]
    pub fn judge_calls(&self) -> u32 {
        match &self.kind {
            CaseKind::Trigger { .. } => 0,
            CaseKind::Task { graders } => u32::try_from(
                graders
                    .iter()
                    .filter(|grader| matches!(grader, Grader::Judge { .. }))
                    .count(),
            )
            .unwrap_or(u32::MAX),
        }
    }

    /// The trigger expectation a trigger case grades.
    #[must_use]
    pub const fn trigger(&self) -> Option<TriggerExpectation> {
        match self.kind {
            CaseKind::Trigger { expect } => Some(expect),
            CaseKind::Task { .. } => None,
        }
    }

    /// The SHA-256 of this case alone: its prompt, kind, graders, fixtures, stand-ins and
    /// split, the same encoding the suite digest is made of. Editing another case, or a model
    /// pin, leaves it as it is.
    #[must_use]
    pub fn digest(&self) -> CaseDigest {
        let encoding = CanonicalValue::object([
            ("schema", CanonicalValue::string("kitling.eval-case/1")),
            ("case", self.canonical()),
        ])
        .encode();
        CaseDigest(format!("sha256:{}", sha256_hex(encoding)))
    }

    fn canonical(&self) -> CanonicalValue {
        let (kind, expect, graders) = match &self.kind {
            CaseKind::Trigger { expect } => (
                "trigger",
                CanonicalValue::string(expect.wire_value()),
                CanonicalValue::Array(Vec::new()),
            ),
            CaseKind::Task { graders } => (
                "task",
                CanonicalValue::Null,
                CanonicalValue::Array(graders.iter().map(Grader::canonical).collect()),
            ),
        };
        CanonicalValue::object([
            ("id", CanonicalValue::string(self.id.as_str())),
            ("prompt", CanonicalValue::string(self.prompt.clone())),
            ("kind", CanonicalValue::string(kind)),
            ("expect", expect),
            ("graders", graders),
            (
                "fixtures",
                CanonicalValue::Array(
                    self.fixtures
                        .iter()
                        .map(|fixture| {
                            CanonicalValue::object([
                                ("path", CanonicalValue::string(fixture.path.as_str())),
                                (
                                    "sha256",
                                    CanonicalValue::string(sha256_hex(&fixture.content)),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "standIns",
                CanonicalValue::Array(
                    self.stand_ins
                        .iter()
                        .map(|stand_in| {
                            CanonicalValue::object([
                                ("tool", CanonicalValue::string(stand_in.tool.clone())),
                                ("reply", CanonicalValue::string(sha256_hex(&stand_in.reply))),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("split", CanonicalValue::string(self.split.wire_value())),
        ])
    }
}

/// How hard a harness is asked to think on a trial ("reasoning effort").
///
/// One lowercase word of `[a-z0-9_-]`, at most 32 bytes, passed to the harness as it is. No
/// effort means the harness's (or model's) own default.
#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct EvalEffort(String);

impl EvalEffort {
    /// The longest effort word, in bytes.
    pub const MAX_BYTES: usize = 32;

    /// Checks `word` is one effort word.
    ///
    /// # Errors
    ///
    /// Returns a validation error when `word` is empty, longer than [`Self::MAX_BYTES`], or holds
    /// anything but lowercase ASCII letters, digits, `-` and `_`.
    pub fn new(word: impl Into<String>) -> Result<Self, ValidationError> {
        let word = word.into();
        let valid = !word.is_empty()
            && word.len() <= Self::MAX_BYTES
            && word.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            });
        if valid {
            Ok(Self(word))
        } else {
            Err(ValidationError::new(
                format!("{word:?} isn't an effort level (one lowercase word)"),
                "effort",
            ))
        }
    }

    /// The word passed to the harness.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The level as shown to a person: "High", "Extra high"; an unknown word as it is.
    #[must_use]
    pub fn label(&self) -> &str {
        match self.0.as_str() {
            "low" => "Low",
            "medium" => "Medium",
            "high" => "High",
            "xhigh" => "Extra high",
            "max" => "Max",
            "ultra" => "Ultra",
            "minimal" => "Minimal",
            "off" => "Off",
            other => other,
        }
    }
}

impl TryFrom<String> for EvalEffort {
    type Error = ValidationError;

    fn try_from(word: String) -> Result<Self, Self::Error> {
        Self::new(word)
    }
}

impl From<EvalEffort> for String {
    fn from(effort: EvalEffort) -> Self {
        effort.0
    }
}

impl fmt::Display for EvalEffort {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The model and effort one harness runs on, chosen together by one layer (this run, the eval,
/// Set up evals): either may be absent, for the harness's (or model's) own default.
#[derive(Clone, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ModelChoice {
    pub model: Option<String>,
    pub effort: Option<EvalEffort>,
}

/// The model, and optionally the effort, a suite pins per harness (`evals/config.toml`'s
/// `[models]` and `[efforts]`), so teammates' results line up.
///
/// A harness's model and effort are one choice: a layer that names either for a harness (see
/// [`Self::overridden_by`]) replaces both.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelPins {
    models: BTreeMap<String, String>,
    efforts: BTreeMap<String, EvalEffort>,
}

impl ModelPins {
    /// Pins `model` for `harness`.
    pub fn pin(&mut self, harness: HarnessId, model: impl Into<String>) {
        self.models
            .insert(harness.wire_value().to_owned(), model.into());
    }

    /// Pins `effort` for `harness`.
    pub fn pin_effort(&mut self, harness: HarnessId, effort: EvalEffort) {
        self.efforts.insert(harness.wire_value().to_owned(), effort);
    }

    /// The pinned model for `harness`, if the suite names one.
    #[must_use]
    pub fn model_for(&self, harness: HarnessId) -> Option<&str> {
        self.models.get(harness.wire_value()).map(String::as_str)
    }

    /// The pinned effort for `harness`, if the suite names one.
    #[must_use]
    pub fn effort_for(&self, harness: HarnessId) -> Option<&EvalEffort> {
        self.efforts.get(harness.wire_value())
    }

    /// Whether `harness` has a model or an effort pinned: the pins choose its model and effort.
    #[must_use]
    pub fn chooses(&self, harness: HarnessId) -> bool {
        self.models.contains_key(harness.wire_value())
            || self.efforts.contains_key(harness.wire_value())
    }

    /// The model and effort pinned for `harness`, when the pins choose it ([`Self::chooses`]).
    #[must_use]
    pub fn choice_for(&self, harness: HarnessId) -> Option<ModelChoice> {
        self.chooses(harness).then(|| ModelChoice {
            model: self.model_for(harness).map(str::to_owned),
            effort: self.effort_for(harness).cloned(),
        })
    }

    /// Whether no harness has a pin.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.models.is_empty() && self.efforts.is_empty()
    }

    /// Each pinned harness with its model, in wire-name order; a pin naming no known harness
    /// is skipped (the reader refuses those).
    pub fn pinned(&self) -> impl Iterator<Item = (HarnessId, &str)> {
        self.models.iter().filter_map(|(harness, model)| {
            HarnessId::parse(harness)
                .ok()
                .map(|harness| (harness, model.as_str()))
        })
    }

    /// Each harness with a pinned effort, in wire-name order.
    pub fn pinned_efforts(&self) -> impl Iterator<Item = (HarnessId, &EvalEffort)> {
        self.efforts.iter().filter_map(|(harness, effort)| {
            HarnessId::parse(harness)
                .ok()
                .map(|harness| (harness, effort))
        })
    }

    /// These pins with `this_run`'s choice in place of each harness's it names: a harness
    /// `this_run` names takes both its model and its effort from `this_run`, either possibly
    /// absent.
    #[must_use]
    pub fn overridden_by(&self, this_run: &Self) -> Self {
        let mut pins = self.clone();
        for harness in this_run.models.keys().chain(this_run.efforts.keys()) {
            pins.models.remove(harness);
            pins.efforts.remove(harness);
        }
        pins.models.extend(
            this_run
                .models
                .iter()
                .map(|(harness, model)| (harness.clone(), model.clone())),
        );
        pins.efforts.extend(
            this_run
                .efforts
                .iter()
                .map(|(harness, effort)| (harness.clone(), effort.clone())),
        );
        pins
    }

    fn canonical_models(&self) -> CanonicalValue {
        CanonicalValue::Object(
            self.models
                .iter()
                .map(|(harness, model)| (harness.clone(), CanonicalValue::string(model.clone())))
                .collect(),
        )
    }

    fn canonical_efforts(&self) -> CanonicalValue {
        CanonicalValue::Object(
            self.efforts
                .iter()
                .map(|(harness, effort)| (harness.clone(), CanonicalValue::string(effort.as_str())))
                .collect(),
        )
    }
}

/// One skill's cases, read from its Revision's `evals/` folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalSuite {
    cases: Vec<EvalCase>,
    pins: ModelPins,
    digest: SuiteDigest,
}

impl EvalSuite {
    /// Builds a suite from cases in any order; they are kept sorted by id.
    ///
    /// # Errors
    ///
    /// Returns a validation error when there are no cases, too many, or two share an id.
    pub fn new(mut cases: Vec<EvalCase>, pins: ModelPins) -> Result<Self, ValidationError> {
        if cases.is_empty() {
            return Err(ValidationError::new("The suite has no cases", "evals"));
        }
        if cases.len() > MAX_CASES {
            return Err(ValidationError::new(
                format!(
                    "The suite has {} cases; at most {MAX_CASES} are read",
                    cases.len()
                ),
                "evals",
            ));
        }
        cases.sort_by(|left, right| left.id.cmp(&right.id));
        if let Some(pair) = cases.windows(2).find(|pair| pair[0].id == pair[1].id) {
            return Err(ValidationError::new(
                format!("Two cases are named {}", pair[0].id),
                "evals",
            ));
        }
        let mut encoding = CanonicalValue::object([
            ("schema", CanonicalValue::string("kitling.eval-suite/1")),
            (
                "cases",
                CanonicalValue::Array(cases.iter().map(EvalCase::canonical).collect()),
            ),
            ("models", pins.canonical_models()),
        ]);
        // Efforts join the encoding only when pinned, so every suite without them keeps its digest.
        if !pins.efforts.is_empty()
            && let CanonicalValue::Object(fields) = &mut encoding
        {
            fields.insert("efforts".to_owned(), pins.canonical_efforts());
        }
        let encoding = encoding.encode();
        let digest = SuiteDigest(format!("sha256:{}", sha256_hex(encoding)));
        Ok(Self {
            cases,
            pins,
            digest,
        })
    }

    /// The cases, sorted by id.
    #[must_use]
    pub fn cases(&self) -> &[EvalCase] {
        &self.cases
    }

    /// The case with `id`.
    #[must_use]
    pub fn case(&self, id: &CaseId) -> Option<&EvalCase> {
        self.cases
            .binary_search_by(|case| case.id.cmp(id))
            .ok()
            .map(|index| &self.cases[index])
    }

    /// The models the suite pins.
    #[must_use]
    pub const fn pins(&self) -> &ModelPins {
        &self.pins
    }

    /// The digest results must share to be compared.
    #[must_use]
    pub const fn digest(&self) -> &SuiteDigest {
        &self.digest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trigger(id: &str, prompt: &str, expect: TriggerExpectation) -> EvalCase {
        EvalCase {
            id: CaseId::try_new(id)
                .unwrap_or_else(|error| panic!("{error:?}: {}", "test case id is valid")),
            prompt: prompt.to_owned(),
            kind: CaseKind::Trigger { expect },
            fixtures: Vec::new(),
            stand_ins: Vec::new(),
            split: CaseSplit::Tuning,
        }
    }

    #[test]
    fn only_eval_files_decide_whether_evals_changed() {
        let skill: (&str, &[u8]) = ("SKILL.md", b"# Skill");
        let case: (&str, &[u8]) = ("evals/rain/prompt.md", b"Write a haiku.");
        let edited: (&str, &[u8]) = ("evals/rain/prompt.md", b"Write a limerick.");
        let lookalike: (&str, &[u8]) = ("evalsx/notes.md", b"not a case");
        let cases = [
            (
                vec![skill, case],
                vec![("SKILL.md", b"# Better".as_slice()), case],
                false,
            ),
            (vec![skill, case], vec![skill, case, lookalike], false),
            (vec![skill, case], vec![skill, edited], true),
            (vec![skill, case], vec![skill], true),
            (vec![skill], vec![skill, case], true),
        ];
        for (before, after, changed) in cases {
            assert_eq!(
                evals_changed(before.clone(), after.clone()),
                changed,
                "{before:?} -> {after:?}"
            );
        }
    }

    #[test]
    fn digest_changes_when_a_prompt_changes_and_not_when_order_does() {
        let first = trigger("a", "write a haiku", TriggerExpectation::ShouldLoad);
        let second = trigger("b", "fix my build", TriggerExpectation::ShouldNotLoad);
        let suite = EvalSuite::new(vec![first.clone(), second.clone()], ModelPins::default())
            .unwrap_or_else(|error| panic!("{error:?}: {}", "suite is valid"));
        let reordered = EvalSuite::new(vec![second.clone(), first], ModelPins::default())
            .unwrap_or_else(|error| panic!("{error:?}: {}", "suite is valid"));
        assert_eq!(suite.digest(), reordered.digest());

        let edited = EvalSuite::new(
            vec![
                trigger("a", "write a haiku please", TriggerExpectation::ShouldLoad),
                second,
            ],
            ModelPins::default(),
        )
        .unwrap_or_else(|error| panic!("{error:?}: {}", "suite is valid"));
        assert_ne!(suite.digest(), edited.digest());
        assert!(SuiteDigest::try_new(suite.digest().as_str()).is_ok());
    }

    #[test]
    fn digest_changes_when_a_model_pin_changes() {
        let cases = vec![trigger("a", "haiku", TriggerExpectation::ShouldLoad)];
        let unpinned = EvalSuite::new(cases.clone(), ModelPins::default())
            .unwrap_or_else(|error| panic!("{error:?}: {}", "valid"));
        let mut pins = ModelPins::default();
        pins.pin(HarnessId::ClaudeCode, "sonnet");
        let pinned =
            EvalSuite::new(cases, pins).unwrap_or_else(|error| panic!("{error:?}: {}", "valid"));
        assert_ne!(unpinned.digest(), pinned.digest());
        assert_eq!(
            pinned.pins().model_for(HarnessId::ClaudeCode),
            Some("sonnet")
        );
    }

    #[test]
    fn efforts_change_the_digest_only_when_pinned() {
        let cases = vec![trigger("a", "haiku", TriggerExpectation::ShouldLoad)];
        let mut pins = ModelPins::default();
        pins.pin(HarnessId::ClaudeCode, "sonnet");
        let plain = EvalSuite::new(cases.clone(), pins.clone())
            .unwrap_or_else(|error| panic!("{error:?}: {}", "valid"));
        let encoding = CanonicalValue::object([
            ("schema", CanonicalValue::string("kitling.eval-suite/1")),
            (
                "cases",
                CanonicalValue::Array(cases.iter().map(EvalCase::canonical).collect()),
            ),
            ("models", pins.canonical_models()),
        ])
        .encode();
        assert_eq!(
            plain.digest().as_str(),
            format!("sha256:{}", sha256_hex(encoding))
        );
        pins.pin_effort(
            HarnessId::ClaudeCode,
            EvalEffort::new("high").unwrap_or_else(|error| panic!("{error:?}")),
        );
        let with_effort =
            EvalSuite::new(cases, pins).unwrap_or_else(|error| panic!("{error:?}: {}", "valid"));
        assert_ne!(plain.digest(), with_effort.digest());
    }

    #[test]
    fn a_harness_this_run_names_takes_model_and_effort_from_it() {
        let high = EvalEffort::new("high").unwrap_or_else(|error| panic!("{error:?}"));
        let mut eval = ModelPins::default();
        eval.pin(HarnessId::ClaudeCode, "opus");
        eval.pin_effort(HarnessId::ClaudeCode, high.clone());
        eval.pin_effort(HarnessId::Codex, high.clone());
        let mut this_run = ModelPins::default();
        this_run.pin(HarnessId::ClaudeCode, "haiku");
        let pins = eval.overridden_by(&this_run);
        assert_eq!(pins.model_for(HarnessId::ClaudeCode), Some("haiku"));
        assert_eq!(pins.effort_for(HarnessId::ClaudeCode), None);
        assert_eq!(pins.effort_for(HarnessId::Codex), Some(&high));
        assert!(EvalEffort::new("High").is_err());
        assert_eq!(
            EvalEffort::new("xhigh")
                .map(|e| e.label().to_owned())
                .ok()
                .as_deref(),
            Some("Extra high")
        );
    }

    #[test]
    fn a_case_digest_changes_with_that_case_only() {
        let first = trigger("a", "write a haiku", TriggerExpectation::ShouldLoad);
        let digest = first.digest();
        assert_eq!(first.digest(), digest);
        assert!(CaseDigest::try_new(digest.as_str()).is_ok());
        let mut edited = first.clone();
        edited.prompt.push_str(" please");
        assert_ne!(edited.digest(), digest);
        let mut flipped = first;
        flipped.kind = CaseKind::Trigger {
            expect: TriggerExpectation::ShouldNotLoad,
        };
        assert_ne!(flipped.digest(), digest);
        assert_eq!(
            CaseDigest::try_new("sha256:ABC").map(|_| ()),
            Err(ValidationError::new(
                "Case digest has an unknown shape",
                "caseDigest"
            ))
        );
    }

    #[test]
    fn any_command_and_a_match_everything_pattern_are_different_suites() {
        let command_ran = |pattern: Option<&str>| {
            let mut case = trigger("a", "run it", TriggerExpectation::ShouldLoad);
            case.kind = CaseKind::Task {
                graders: vec![Grader::CommandRan {
                    pattern: pattern.map(|pattern| {
                        RegexPattern::try_new(pattern)
                            .unwrap_or_else(|error| panic!("{error:?}: valid"))
                    }),
                }],
            };
            EvalSuite::new(vec![case], ModelPins::default())
                .unwrap_or_else(|error| panic!("{error:?}: valid"))
        };
        assert_ne!(command_ran(None).digest(), command_ran(Some(".")).digest());
        assert_eq!(command_ran(None).digest(), command_ran(None).digest());
    }

    #[test]
    fn an_invalid_regex_pattern_is_refused() {
        let error = RegexPattern::try_new("npm (")
            .err()
            .unwrap_or_else(|| panic!("an unclosed group is refused"));
        assert_eq!(error.field, "pattern");
        assert!(RegexPattern::try_new("npm (i|install)").is_ok());
    }

    #[test]
    fn duplicate_and_empty_suites_are_refused() {
        let case = trigger("a", "haiku", TriggerExpectation::ShouldLoad);
        assert!(EvalSuite::new(vec![case.clone(), case], ModelPins::default()).is_err());
        assert!(EvalSuite::new(Vec::new(), ModelPins::default()).is_err());
    }

    #[test]
    fn case_ids_are_safe_path_components() {
        assert!(CaseId::try_new("writes-haiku_2").is_ok());
        for bad in ["", "../x", "Upper", "-lead", "a/b", "a b"] {
            assert!(CaseId::try_new(bad).is_err(), "{bad:?} should be refused");
        }
        assert_eq!(
            CaseId::slugify("Write me a Haiku!")
                .unwrap_or_else(|error| panic!("{error:?}: {}", "slug"))
                .as_str(),
            "write-me-a-haiku"
        );
    }

    #[test]
    fn eval_paths_are_only_inside_the_evals_folder() {
        assert!(is_eval_path("evals/a/prompt.md"));
        assert!(!is_eval_path("evals"));
        assert!(!is_eval_path("evalsx/a.md"));
        assert!(!is_eval_path("docs/evals/a.md"));
    }

    #[test]
    fn workspace_paths_never_leave_the_workspace() {
        assert!(WorkspacePath::try_new("out/report.md").is_ok());
        for bad in ["/etc/passwd", "../x", "a/../b", "a//b", "./a", ""] {
            assert!(
                WorkspacePath::try_new(bad).is_err(),
                "{bad:?} should be refused"
            );
        }
    }
}
