//! Reads an [`EvalSuite`] from a skill's files: one native layout and three importers
//! (docs/evals-plan.md, Decisions).
//!
//! - **Native** (`claude plugin eval`'s layout): `evals/<case>/prompt.md` (frontmatter and
//!   prompt), `evals/<case>/graders/*.md` (one grader each) and an optional
//!   `evals/<case>/case.yaml`. Files under `evals/<case>/fixtures/` are copied into the trial
//!   workspace. `evals/config.toml` pins a model per harness (`[models]`) and optionally an
//!   effort (`[efforts]`).
//! - **skill-creator** `evals/evals.json` (`{"evals": [{"id", "prompt", "files"}]}`) and its
//!   trigger queries `evals/trigger-evals.json` (`[{"query", "should_trigger"}]`).
//! - **`OpenAI`** `evals/*.csv` with the columns `id,should_trigger,prompt`.
//!
//! A case with no grader fails to load, as in `claude plugin eval`, and so does a grader Kitling
//! can't grade (`baseline`, which needs a reference transcript) or never grades (`tool_order`:
//! outcomes, not paths). An `llm` grader becomes a model judge, labelled as such. Reading never fails silently: a broken case fails the whole suite with its name.

use std::collections::BTreeMap;

use yaml_rust2::{Yaml, YamlLoader};

use crate::errors::ValidationError;
use crate::eval_suite::{
    CaseFixture, CaseId, CaseKind, CaseSplit, EVALS_FOLDER, EvalCase, EvalEffort, EvalSuite,
    Grader, MAX_PROMPT_BYTES, MatchExpectation, ModelPins, RegexPattern, RegexTarget, StandIn,
    TriggerExpectation, WorkspacePath,
};
use crate::harness::HarnessId;

/// Why a suite could not be read.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{}{message}", case.as_ref().map(|case| format!("case {case}: ")).unwrap_or_default())]
pub struct SuiteReadError {
    /// The case at fault, when one is.
    pub case: Option<String>,
    pub message: String,
}

impl SuiteReadError {
    fn suite(message: impl Into<String>) -> Self {
        Self {
            case: None,
            message: message.into(),
        }
    }

    fn case(case: &str, message: impl Into<String>) -> Self {
        Self {
            case: Some(case.to_owned()),
            message: message.into(),
        }
    }
}

impl From<ValidationError> for SuiteReadError {
    fn from(error: ValidationError) -> Self {
        Self::suite(error.message)
    }
}

/// One file of a skill, as a Revision or a folder holds it.
#[derive(Clone, Copy, Debug)]
pub struct SuiteFile<'a> {
    /// `/`-separated path relative to the skill root.
    pub relative_path: &'a str,
    pub content: &'a [u8],
}

/// Reads the suite in `files`, or `None` when the skill has no `evals/` folder with cases.
///
/// # Errors
///
/// Returns the first case that can't be read, or a suite-level problem (no cases, duplicate ids,
/// an unreadable `config.toml`).
pub fn read_suite(files: &[SuiteFile<'_>]) -> Result<Option<EvalSuite>, SuiteReadError> {
    let evals: BTreeMap<&str, &[u8]> = files
        .iter()
        .filter_map(|file| {
            file.relative_path
                .strip_prefix(EVALS_FOLDER)
                .and_then(|rest| rest.strip_prefix('/'))
                .map(|rest| (rest, file.content))
        })
        .collect();
    if evals.is_empty() {
        return Ok(None);
    }
    let pins = match evals.get("config.toml") {
        Some(bytes) => read_pins(bytes)?,
        None => ModelPins::default(),
    };
    let mut cases = Vec::new();
    for folder in case_folders(&evals) {
        cases.push(read_native_case(folder, &evals)?);
    }
    cases.extend(imported_cases(&evals)?);
    if cases.is_empty() {
        return Ok(None);
    }
    EvalSuite::new(cases, pins).map(Some).map_err(Into::into)
}

/// The cases read from other eval formats: skill-creator's `evals.json`, `trigger-evals.json`,
/// and top-level `*.csv` files. They have no case folder of their own.
fn imported_cases(evals: &BTreeMap<&str, &[u8]>) -> Result<Vec<EvalCase>, SuiteReadError> {
    let mut cases = Vec::new();
    if let Some(bytes) = evals.get("evals.json") {
        cases.extend(import_skill_creator(bytes, evals)?);
    }
    if let Some(bytes) = evals.get("trigger-evals.json") {
        cases.extend(import_trigger_queries(bytes)?);
    }
    for (path, bytes) in evals {
        let csv = std::path::Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"));
        if !path.contains('/') && csv {
            cases.extend(import_csv(bytes)?);
        }
    }
    Ok(cases)
}

/// The case folders: every top-level folder holding a `prompt.md` or a `case.yaml`.
fn case_folders<'a>(evals: &BTreeMap<&'a str, &[u8]>) -> Vec<&'a str> {
    let mut folders: Vec<&str> = evals
        .keys()
        .filter_map(|path| {
            let (folder, file) = path.split_once('/')?;
            matches!(file, "prompt.md" | "case.yaml").then_some(folder)
        })
        .collect();
    folders.dedup();
    folders
}

fn text<'a>(case: &str, path: &str, bytes: &'a [u8]) -> Result<&'a str, SuiteReadError> {
    std::str::from_utf8(bytes)
        .map_err(|_| SuiteReadError::case(case, format!("{path} isn't UTF-8")))
}

fn read_pins(bytes: &[u8]) -> Result<ModelPins, SuiteReadError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| SuiteReadError::suite("evals/config.toml isn't UTF-8"))?;
    let table: toml::Table = text
        .parse()
        .map_err(|error| SuiteReadError::suite(format!("evals/config.toml: {error}")))?;
    let models = match table.get("models") {
        Some(toml::Value::Table(models)) => models,
        Some(_) => {
            return Err(SuiteReadError::suite(
                "evals/config.toml: [models] isn't a table",
            ));
        }
        None => &table,
    };
    let mut pins = ModelPins::default();
    for (harness, model) in models {
        let toml::Value::String(model) = model else {
            continue;
        };
        let harness = HarnessId::parse(harness).map_err(|_| {
            SuiteReadError::suite(format!("evals/config.toml: unknown harness {harness:?}"))
        })?;
        pins.pin(harness, model.clone());
    }
    match table.get("efforts") {
        Some(toml::Value::Table(efforts)) => {
            for (harness, effort) in efforts {
                let toml::Value::String(effort) = effort else {
                    return Err(SuiteReadError::suite(format!(
                        "evals/config.toml: the effort for {harness:?} isn't a string"
                    )));
                };
                let harness = HarnessId::parse(harness).map_err(|_| {
                    SuiteReadError::suite(format!("evals/config.toml: unknown harness {harness:?}"))
                })?;
                let effort = EvalEffort::new(effort.clone()).map_err(|error| {
                    SuiteReadError::suite(format!("evals/config.toml: {}", error.message))
                })?;
                pins.pin_effort(harness, effort);
            }
        }
        Some(_) => {
            return Err(SuiteReadError::suite(
                "evals/config.toml: [efforts] isn't a table",
            ));
        }
        None => {}
    }
    Ok(pins)
}

/// Splits `---` frontmatter from a Markdown body.
fn frontmatter(source: &str) -> (Option<&str>, &str) {
    let Some(rest) = source
        .strip_prefix("---\n")
        .or_else(|| source.strip_prefix("---\r\n"))
    else {
        return (None, source);
    };
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return (Some(&rest[..offset]), &rest[offset + line.len()..]);
        }
        offset += line.len();
    }
    (None, source)
}

fn yaml_hash(
    case: &str,
    path: &str,
    source: &str,
) -> Result<yaml_rust2::yaml::Hash, SuiteReadError> {
    let documents = YamlLoader::load_from_str(source)
        .map_err(|error| SuiteReadError::case(case, format!("{path}: {error}")))?;
    match documents.as_slice() {
        [] | [Yaml::Null] => Ok(yaml_rust2::yaml::Hash::new()),
        [Yaml::Hash(hash)] => Ok(hash.clone()),
        _ => Err(SuiteReadError::case(
            case,
            format!("{path} isn't a YAML mapping"),
        )),
    }
}

fn get<'a>(hash: &'a yaml_rust2::yaml::Hash, key: &str) -> Option<&'a Yaml> {
    hash.get(&Yaml::String(key.to_owned()))
}

fn scalar(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(text) | Yaml::Real(text) => Some(text.clone()),
        Yaml::Integer(number) => Some(number.to_string()),
        Yaml::Boolean(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn string(hash: &yaml_rust2::yaml::Hash, key: &str) -> Option<String> {
    get(hash, key).and_then(scalar)
}

/// The keys `claude plugin eval` accepts in `prompt.md`, plus Kitling's `split` and `added_by`.
const PROMPT_KEYS: &[&str] = &[
    "schema_version",
    "name",
    "description",
    "tags",
    "plugins",
    "runs",
    "expected_outcome",
    "model",
    "max_turns",
    "timeout_seconds",
    "allowed_tools",
    "append_system_prompt",
    "env",
    "split",
    ADDED_BY_KEY,
];

/// The `prompt.md` key naming the agent that added a case (`agent:<name>`), so that agent may
/// later edit or remove it while every other case stays the user's (docs/mcp-agent-ux-plan.md,
/// 5.3). It is not part of the case, so it never changes the suite digest.
const ADDED_BY_KEY: &str = "added_by";

/// Who added the native case `case` in `files`: the `added_by` of its `prompt.md`, or `None`
/// for a case the user wrote (or one Kitling cannot read).
#[must_use]
pub fn case_added_by(files: &[SuiteFile<'_>], case: &CaseId) -> Option<String> {
    let path = format!("{EVALS_FOLDER}/{}/prompt.md", case.as_str());
    let file = files.iter().find(|file| file.relative_path == path)?;
    let (header, _) = frontmatter(std::str::from_utf8(file.content).ok()?);
    let hash = yaml_hash(case.as_str(), "prompt.md", header?).ok()?;
    string(&hash, ADDED_BY_KEY)
}

/// `prompt` (a case's `prompt.md`) with `added_by: <actor>` in its frontmatter, replacing any
/// `added_by` it had.
#[must_use]
pub fn with_added_by(prompt: &str, actor: &str) -> String {
    let line = format!("{ADDED_BY_KEY}: {}\n", yaml_quote(actor));
    match frontmatter(prompt) {
        (Some(header), body) => {
            let kept: String = header
                .split_inclusive('\n')
                .filter(|existing| !existing.starts_with(&format!("{ADDED_BY_KEY}:")))
                .collect();
            format!("---\n{kept}{line}---\n{body}")
        }
        (None, body) => format!("---\n{line}---\n\n{body}"),
    }
}

fn read_native_case(
    folder: &str,
    evals: &BTreeMap<&str, &[u8]>,
) -> Result<EvalCase, SuiteReadError> {
    let id =
        CaseId::try_new(folder).map_err(|error| SuiteReadError::case(folder, error.message))?;
    let mut prompt = None;
    let mut split = None;
    let mut graders = Vec::new();
    let mut stand_ins = Vec::new();

    if let Some(bytes) = evals.get(format!("{folder}/prompt.md").as_str()) {
        let source = text(folder, "prompt.md", bytes)?;
        let (header, body) = frontmatter(source);
        if let Some(header) = header {
            let hash = yaml_hash(folder, "prompt.md", header)?;
            for key in hash.keys().filter_map(Yaml::as_str) {
                if !PROMPT_KEYS.contains(&key) {
                    return Err(SuiteReadError::case(
                        folder,
                        format!("prompt.md: unknown key {key:?}"),
                    ));
                }
            }
            split = string(&hash, "split");
        }
        prompt = Some(body.trim().to_owned());
    }

    if let Some(bytes) = evals.get(format!("{folder}/case.yaml").as_str()) {
        let hash = yaml_hash(folder, "case.yaml", text(folder, "case.yaml", bytes)?)?;
        if prompt.is_none() {
            prompt = get(&hash, "execution")
                .and_then(Yaml::as_hash)
                .and_then(|execution| string(execution, "prompt"));
        }
        split = split.or_else(|| string(&hash, "split"));
        if let Some(Yaml::Array(items)) = get(&hash, "graders") {
            for item in items {
                let Yaml::Hash(grader) = item else {
                    return Err(SuiteReadError::case(
                        folder,
                        "case.yaml: a grader isn't a mapping",
                    ));
                };
                graders.push(read_grader(folder, "case.yaml", grader)?);
            }
        }
        if let Some(Yaml::Array(items)) = get(&hash, "stand_ins") {
            for item in items {
                stand_ins.push(read_stand_in(folder, item, evals)?);
            }
        }
    }

    let grader_prefix = format!("{folder}/graders/");
    for (path, bytes) in evals.range(grader_prefix.as_str()..) {
        let Some(name) = path.strip_prefix(&grader_prefix) else {
            break;
        };
        let markdown = std::path::Path::new(name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"));
        if name.contains('/') || !markdown {
            continue;
        }
        let source = text(folder, path, bytes)?;
        let (Some(header), _) = frontmatter(source) else {
            return Err(SuiteReadError::case(
                folder,
                format!("graders/{name} has no frontmatter"),
            ));
        };
        graders.push(read_grader(
            folder,
            name,
            &yaml_hash(folder, name, header)?,
        )?);
    }

    let fixture_prefix = format!("{folder}/fixtures/");
    let fixtures = evals
        .range(fixture_prefix.as_str()..)
        .map_while(|(path, bytes)| path.strip_prefix(&fixture_prefix).map(|rest| (rest, bytes)))
        .map(|(rest, bytes)| {
            Ok(CaseFixture {
                path: WorkspacePath::try_new(rest)
                    .map_err(|error| SuiteReadError::case(folder, error.message))?,
                content: bytes.to_vec(),
            })
        })
        .collect::<Result<Vec<_>, SuiteReadError>>()?;

    let prompt = prompt
        .filter(|prompt| !prompt.is_empty())
        .ok_or_else(|| SuiteReadError::case(folder, "the case has no prompt"))?;
    build_case(id, prompt, graders, fixtures, stand_ins, split.as_deref())
}

fn build_case(
    id: CaseId,
    prompt: String,
    graders: Vec<Grader>,
    fixtures: Vec<CaseFixture>,
    stand_ins: Vec<StandIn>,
    split: Option<&str>,
) -> Result<EvalCase, SuiteReadError> {
    let case = id.as_str().to_owned();
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(SuiteReadError::case(&case, "the prompt is too long"));
    }
    let split = match split {
        None => CaseSplit::Tuning,
        Some(value) => CaseSplit::from_wire(value)
            .ok_or_else(|| SuiteReadError::case(&case, format!("unknown split {value:?}")))?,
    };
    let kind = match graders.as_slice() {
        [] => return Err(SuiteReadError::case(&case, "the case has no grader")),
        [Grader::SkillLoaded { expect }] => CaseKind::Trigger { expect: *expect },
        _ => CaseKind::Task { graders },
    };
    Ok(EvalCase {
        id,
        prompt,
        kind,
        fixtures,
        stand_ins,
        split,
    })
}

fn read_stand_in(
    case: &str,
    item: &Yaml,
    evals: &BTreeMap<&str, &[u8]>,
) -> Result<StandIn, SuiteReadError> {
    let Yaml::Hash(hash) = item else {
        return Err(SuiteReadError::case(
            case,
            "case.yaml: a stand-in isn't a mapping",
        ));
    };
    let tool = string(hash, "tool")
        .filter(|tool| plain_tool_name(tool))
        .ok_or_else(|| {
            SuiteReadError::case(case, "case.yaml: a stand-in needs a plain `tool` name")
        })?;
    let reply = match string(hash, "reply") {
        None => Vec::new(),
        Some(path) => {
            WorkspacePath::try_new(path.as_str())
                .map_err(|error| SuiteReadError::case(case, error.message))?;
            evals
                .get(format!("{case}/{path}").as_str())
                .map(|bytes| bytes.to_vec())
                .ok_or_else(|| {
                    SuiteReadError::case(case, format!("stand-in reply {path} is missing"))
                })?
        }
    };
    Ok(StandIn { tool, reply })
}

/// A command name Kitling will write a stand-in for: letters, digits, `.`, `_` and `-`.
fn plain_tool_name(tool: &str) -> bool {
    !tool.is_empty()
        && tool.len() <= 64
        && !tool.starts_with('.')
        && !tool.starts_with('-')
        && tool
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
}

fn read_grader(
    case: &str,
    source: &str,
    hash: &yaml_rust2::yaml::Hash,
) -> Result<Grader, SuiteReadError> {
    let fail = |message: String| SuiteReadError::case(case, format!("{source}: {message}"));
    let kind = string(hash, "type").ok_or_else(|| fail("the grader has no `type`".to_owned()))?;
    let required =
        |key: &str| string(hash, key).ok_or_else(|| fail(format!("a {kind} grader needs `{key}`")));
    let pattern =
        |source: String| RegexPattern::try_new(source).map_err(|error| fail(error.message));
    let command_ran = |key: &str| -> Result<Grader, SuiteReadError> {
        Ok(Grader::CommandRan {
            pattern: string(hash, key).map(&pattern).transpose()?,
        })
    };
    match kind.as_str() {
        "tool_used" => {
            let tool = required("tool")?;
            let max = get(hash, "max").and_then(Yaml::as_i64);
            match tool.as_str() {
                "Skill" => Ok(Grader::SkillLoaded {
                    expect: if max == Some(0) {
                        TriggerExpectation::ShouldNotLoad
                    } else {
                        TriggerExpectation::ShouldLoad
                    },
                }),
                "Bash" => command_ran("input_match"),
                other => Err(fail(format!(
                    "tool_used is graded for Skill and Bash only, not {other:?}"
                ))),
            }
        }
        "skill_loaded" => {
            let expect = required("expect")?;
            Ok(Grader::SkillLoaded {
                expect: TriggerExpectation::from_wire(&expect)
                    .ok_or_else(|| fail(format!("unknown expectation {expect:?}")))?,
            })
        }
        "command_ran" => command_ran("pattern"),
        "file_exists" => {
            if get(hash, "exists").and_then(Yaml::as_bool) == Some(false) {
                return Err(fail(
                    "file_exists with `exists: false` isn't graded yet".to_owned(),
                ));
            }
            Ok(Grader::FileExists {
                path: WorkspacePath::try_new(required("path")?)
                    .map_err(|error| fail(error.message))?,
            })
        }
        "regex" => {
            let mut source = required("pattern")?;
            if string(hash, "flags").is_some_and(|flags| flags.contains('i')) {
                source = format!("(?i){source}");
            }
            let target = match string(hash, "target").as_deref() {
                None | Some("output" | "final_output" | "last_message" | "last-message") => {
                    RegexTarget::LastMessage
                }
                Some("files") => RegexTarget::Files,
                Some("transcript" | "trace") => RegexTarget::Trace,
                Some(other) => return Err(fail(format!("unknown regex target {other:?}"))),
            };
            let expect = match string(hash, "match").as_deref() {
                None | Some("contains" | "matches") => MatchExpectation::Matches,
                Some("not_contains" | "does-not-match") => MatchExpectation::DoesNotMatch,
                Some(other) => return Err(fail(format!("unknown regex match {other:?}"))),
            };
            Ok(Grader::Regex {
                target,
                pattern: pattern(source)?,
                expect,
            })
        }
        "stand_in_called" => {
            let tool = required("tool")?;
            if !plain_tool_name(&tool) {
                return Err(fail(format!("{tool:?} isn't a plain tool name")));
            }
            Ok(Grader::StandInCalled {
                tool,
                pattern: string(hash, "pattern"),
            })
        }
        "llm" => Ok(Grader::Judge {
            criterion: string(hash, "criteria")
                .or_else(|| string(hash, "criterion"))
                .ok_or_else(|| fail("an llm grader needs `criteria`".to_owned()))?,
        }),
        "baseline" => Err(fail(
            "baseline graders compare with a reference transcript, which Kitling doesn't keep"
                .to_owned(),
        )),
        "tool_order" => Err(fail(
            "tool_order isn't graded: Kitling grades outcomes, not the order of steps".to_owned(),
        )),
        other => Err(fail(format!("unknown grader type {other:?}"))),
    }
}

fn json(path: &str, bytes: &[u8]) -> Result<serde_json::Value, SuiteReadError> {
    serde_json::from_slice(bytes)
        .map_err(|error| SuiteReadError::suite(format!("evals/{path}: {error}")))
}

/// skill-creator's `evals.json`: each eval becomes a task case that checks the skill loads.
///
/// Its `expectations` are natural-language criteria for a model judge, so they are not graded;
/// its `files` become fixtures.
fn import_skill_creator(
    bytes: &[u8],
    evals: &BTreeMap<&str, &[u8]>,
) -> Result<Vec<EvalCase>, SuiteReadError> {
    let document = json("evals.json", bytes)?;
    let items = document
        .get("evals")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| SuiteReadError::suite("evals/evals.json has no `evals` array"))?;
    items
        .iter()
        .map(|item| {
            let raw_id = match item.get("id") {
                Some(serde_json::Value::Number(number)) => format!("eval-{number}"),
                Some(serde_json::Value::String(text)) => text.clone(),
                _ => return Err(SuiteReadError::suite("evals/evals.json: an eval has no id")),
            };
            let id = CaseId::slugify(&raw_id)?;
            let prompt = item
                .get("prompt")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| SuiteReadError::case(id.as_str(), "evals.json: no prompt"))?;
            let fixtures = item
                .get("files")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .map(|path| {
                    let inside = path.strip_prefix("evals/").unwrap_or(path);
                    let content = evals.get(inside).ok_or_else(|| {
                        SuiteReadError::case(id.as_str(), format!("fixture {path} is missing"))
                    })?;
                    let name = inside.rsplit('/').next().unwrap_or(inside);
                    Ok(CaseFixture {
                        path: WorkspacePath::try_new(name)
                            .map_err(|error| SuiteReadError::case(id.as_str(), error.message))?,
                        content: content.to_vec(),
                    })
                })
                .collect::<Result<Vec<_>, SuiteReadError>>()?;
            // Whether the skill loaded is an indicator beside a task, never one of its graders.
            let graders = vec![says_something()?];
            build_case(id, prompt.to_owned(), graders, fixtures, Vec::new(), None)
        })
        .collect()
}

/// The grader for a task without a criterion: the last message says something.
fn says_something() -> Result<Grader, SuiteReadError> {
    Ok(Grader::Regex {
        target: RegexTarget::LastMessage,
        pattern: RegexPattern::try_new(r"\S")?,
        expect: MatchExpectation::Matches,
    })
}

fn trigger_case(raw_id: &str, prompt: &str, should: bool) -> Result<EvalCase, SuiteReadError> {
    let expect = if should {
        TriggerExpectation::ShouldLoad
    } else {
        TriggerExpectation::ShouldNotLoad
    };
    build_case(
        CaseId::slugify(raw_id)?,
        prompt.to_owned(),
        vec![Grader::SkillLoaded { expect }],
        Vec::new(),
        Vec::new(),
        None,
    )
}

/// skill-creator's trigger queries: `[{"query", "should_trigger"}]`.
fn import_trigger_queries(bytes: &[u8]) -> Result<Vec<EvalCase>, SuiteReadError> {
    let document = json("trigger-evals.json", bytes)?;
    let items = document
        .as_array()
        .ok_or_else(|| SuiteReadError::suite("evals/trigger-evals.json isn't an array"))?;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let query = item.get("query").and_then(serde_json::Value::as_str);
            let should = item
                .get("should_trigger")
                .and_then(serde_json::Value::as_bool);
            let (Some(query), Some(should)) = (query, should) else {
                return Err(SuiteReadError::suite(format!(
                    "evals/trigger-evals.json: item {} needs `query` and `should_trigger`",
                    index + 1
                )));
            };
            trigger_case(&format!("trigger-{}", index + 1), query, should)
        })
        .collect()
}

/// `OpenAI`'s `id,should_trigger,prompt` CSV.
fn import_csv(bytes: &[u8]) -> Result<Vec<EvalCase>, SuiteReadError> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| SuiteReadError::suite("a CSV isn't UTF-8"))?;
    let rows = parse_csv(text).map_err(SuiteReadError::suite)?;
    let mut rows = rows.into_iter();
    let header = rows.next().unwrap_or_default();
    let column = |name: &str| header.iter().position(|cell| cell.trim() == name);
    let (Some(id), Some(should), Some(prompt)) =
        (column("id"), column("should_trigger"), column("prompt"))
    else {
        return Err(SuiteReadError::suite(
            "a CSV needs the columns id, should_trigger and prompt",
        ));
    };
    rows.filter(|row| row.iter().any(|cell| !cell.trim().is_empty()))
        .map(|row| {
            let cell = |index: usize| row.get(index).map_or("", |cell| cell.as_str());
            let should = match cell(should).trim().to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" => true,
                "false" | "0" | "no" => false,
                other => {
                    return Err(SuiteReadError::case(
                        cell(id),
                        format!("should_trigger {other:?} isn't true or false"),
                    ));
                }
            };
            trigger_case(cell(id), cell(prompt), should)
        })
        .collect()
}

/// RFC 4180 CSV: commas, double-quoted fields with `""` escapes, CRLF or LF rows.
fn parse_csv(text: &str) -> Result<Vec<Vec<String>>, String> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match (quoted, character) {
            (true, '"') if characters.peek() == Some(&'"') => {
                characters.next();
                field.push('"');
            }
            (true, '"') => quoted = false,
            (false, '"') if field.is_empty() => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (_, other) => field.push(other),
        }
    }
    if quoted {
        return Err("a CSV has an unclosed quote".to_owned());
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

/// Writes `case` in the native layout, as files relative to the skill root: what an import
/// saves as a new Revision.
#[must_use]
pub fn native_files(case: &EvalCase) -> Vec<(String, Vec<u8>)> {
    let folder = format!("{EVALS_FOLDER}/{}", case.id);
    let mut header = String::new();
    if case.split == CaseSplit::HeldOut {
        header.push_str("split: held-out\n");
    }
    let prompt = if header.is_empty() {
        format!("{}\n", case.prompt)
    } else {
        format!("---\n{header}---\n\n{}\n", case.prompt)
    };
    let mut files = vec![(format!("{folder}/prompt.md"), prompt.into_bytes())];
    let graders: Vec<Grader> = match &case.kind {
        CaseKind::Trigger { expect } => vec![Grader::SkillLoaded { expect: *expect }],
        CaseKind::Task { graders } => graders.clone(),
    };
    for (index, grader) in graders.iter().enumerate() {
        files.push((
            format!("{folder}/graders/{:02}.md", index + 1),
            format!("---\n{}---\n", grader_yaml(grader)).into_bytes(),
        ));
    }
    for fixture in &case.fixtures {
        files.push((
            format!("{folder}/fixtures/{}", fixture.path.as_str()),
            fixture.content.clone(),
        ));
    }
    if !case.stand_ins.is_empty() {
        // Replies live outside `fixtures/`, which would also copy them into the workspace.
        let mut yaml = "stand_ins:\n".to_owned();
        for (index, stand_in) in case.stand_ins.iter().enumerate() {
            yaml.push_str("  - tool: ");
            yaml.push_str(&yaml_quote(&stand_in.tool));
            yaml.push('\n');
            if !stand_in.reply.is_empty() {
                let reply = format!("stand-ins/{:02}-{}", index + 1, stand_in.tool);
                yaml.push_str("    reply: ");
                yaml.push_str(&yaml_quote(&reply));
                yaml.push('\n');
                files.push((format!("{folder}/{reply}"), stand_in.reply.clone()));
            }
        }
        files.push((format!("{folder}/case.yaml"), yaml.into_bytes()));
    }
    files
}

fn yaml_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn grader_yaml(grader: &Grader) -> String {
    match grader {
        Grader::SkillLoaded { expect } => {
            format!("type: skill_loaded\nexpect: {}\n", expect.wire_value())
        }
        Grader::CommandRan { pattern: None } => "type: command_ran\n".to_owned(),
        Grader::CommandRan {
            pattern: Some(pattern),
        } => format!(
            "type: command_ran\npattern: {}\n",
            yaml_quote(pattern.as_str())
        ),
        Grader::FileExists { path } => {
            format!("type: file_exists\npath: {}\n", yaml_quote(path.as_str()))
        }
        Grader::Regex {
            target,
            pattern,
            expect,
        } => format!(
            "type: regex\ntarget: {}\npattern: {}\nmatch: {}\n",
            target.wire_value(),
            yaml_quote(pattern.as_str()),
            expect.wire_value()
        ),
        Grader::Judge { criterion } => {
            format!("type: llm\ncriteria: {}\n", yaml_quote(criterion))
        }
        Grader::StandInCalled { tool, pattern } => {
            let mut yaml = format!("type: stand_in_called\ntool: {}\n", yaml_quote(tool));
            if let Some(pattern) = pattern {
                yaml.push_str("pattern: ");
                yaml.push_str(&yaml_quote(pattern));
                yaml.push('\n');
            }
            yaml
        }
    }
}

/// One test as the Add tests sheet edits it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DraftCase {
    /// The case it edits, or `None` for a new one.
    pub id: Option<CaseId>,
    pub prompt: String,
    pub kind: DraftKind,
}

/// What a drafted test checks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DraftKind {
    ShouldLoad,
    ShouldNotLoad,
    /// A task: the reply should meet `passes_when` (model-judged) or, without one, say
    /// something, and the files it leaves should pass every one of `checks`. It starts from
    /// `fixtures`, copied into the trial workspace.
    Task {
        passes_when: Option<String>,
        fixtures: Vec<CaseFixture>,
        checks: Vec<FileCheck>,
    },
}

impl DraftKind {
    /// A task judged on `passes_when` alone, with no files.
    #[must_use]
    pub const fn judged(passes_when: Option<String>) -> Self {
        Self::Task {
            passes_when,
            fixtures: Vec::new(),
            checks: Vec::new(),
        }
    }
}

/// A check a drafted task's result passes on the files the trial leaves.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileCheck {
    /// The file exists.
    Exists(WorkspacePath),
    /// Some file's text matches the pattern.
    Matches(RegexPattern),
}

impl FileCheck {
    /// The grader it is saved as.
    #[must_use]
    pub fn grader(&self) -> Grader {
        match self {
            Self::Exists(path) => Grader::FileExists { path: path.clone() },
            Self::Matches(pattern) => Grader::Regex {
                target: RegexTarget::Files,
                pattern: pattern.clone(),
                expect: MatchExpectation::Matches,
            },
        }
    }
}

impl DraftCase {
    /// A draft that keeps `case` exactly as it is: what a writer that does not change a case
    /// (an imported one in particular) passes to [`suite_files`] for it.
    #[must_use]
    pub fn keeping(case: &EvalCase) -> Self {
        Self {
            id: Some(case.id.clone()),
            prompt: case.prompt.clone(),
            kind: match &case.kind {
                CaseKind::Trigger {
                    expect: TriggerExpectation::ShouldNotLoad,
                } => DraftKind::ShouldNotLoad,
                CaseKind::Trigger { .. } => DraftKind::ShouldLoad,
                CaseKind::Task { .. } => DraftKind::judged(None),
            },
        }
    }
}

/// Whether `draft` leaves the imported `case` as it is: the same prompt and kind, and for a
/// task, either no sentence or one of its judged criteria.
fn imported_case_unchanged(case: &EvalCase, draft: &DraftCase) -> bool {
    if case.prompt.trim() != draft.prompt.trim() {
        return false;
    }
    match (&case.kind, &draft.kind) {
        (
            CaseKind::Trigger {
                expect: TriggerExpectation::ShouldNotLoad,
            },
            DraftKind::ShouldNotLoad,
        ) => true,
        (CaseKind::Trigger { expect }, DraftKind::ShouldLoad) => {
            *expect != TriggerExpectation::ShouldNotLoad
        }
        (CaseKind::Task { graders }, DraftKind::Task { passes_when, .. }) => {
            passes_when.as_deref().is_none_or(|sentence| {
                graders.iter().any(
                    |grader| matches!(grader, Grader::Judge { criterion } if criterion == sentence),
                )
            })
        }
        _ => false,
    }
}

/// The files of a suite after the sheet's edits, relative to the skill.
///
/// Every case is kept as it was (its folder copied byte for byte, or only its prompt's body
/// replaced; a case whose prompt lived only in `case.yaml` gains a `prompt.md`, which takes
/// precedence), new cases are written in the native layout, and the suite's other files
/// (`config.toml`, committed results, imported formats) are kept. A native case the sheet left
/// out is dropped.
///
/// # Errors
///
/// Returns an error for a new test whose prompt has no letter or digit to name its folder by,
/// rather than dropping it, and for an edit or removal of a case imported from another format
/// (`evals.json`, `trigger-evals.json`, a `.csv`), which is changed in its own file.
pub fn suite_files(
    original: &[SuiteFile<'_>],
    drafts: &[DraftCase],
) -> Result<Vec<(String, Vec<u8>)>, SuiteReadError> {
    let evals: BTreeMap<&str, &[u8]> = original
        .iter()
        .filter_map(|file| {
            file.relative_path
                .strip_prefix("evals/")
                .map(|rest| (rest, file.content))
        })
        .collect();
    let folders = case_folders(&evals);
    // A suite whose imported files can't be read was never shown with their cases, so none of
    // them can have been edited; the files themselves are kept as they are.
    let imported = imported_cases(&evals).unwrap_or_default();
    refuse_imported_changes(&imported, drafts)?;
    let mut files: Vec<(String, Vec<u8>)> = evals
        .iter()
        .filter(|(path, _)| {
            path.split_once('/')
                .is_none_or(|(folder, _)| !folders.contains(&folder))
        })
        .map(|(path, bytes)| (format!("{EVALS_FOLDER}/{path}"), bytes.to_vec()))
        .collect();
    let mut taken: Vec<String> = Vec::new();
    for draft in drafts
        .iter()
        .filter(|draft| !draft.prompt.trim().is_empty())
    {
        let prompt = draft.prompt.trim();
        if let Some(id) = &draft.id
            && imported.iter().any(|case| case.id == *id)
        {
            // Unchanged (checked above): its file is kept as it is.
            continue;
        }
        if let Some(id) = &draft.id
            && folders.contains(&id.as_str())
        {
            files.extend(edited_case_files(&evals, id, prompt));
            taken.push(id.as_str().to_owned());
            continue;
        }
        // A prompt with no ASCII letter or digit (one in another script) can't name its folder,
        // so it takes a numbered `test` folder instead.
        let mut id = CaseId::slugify(prompt).map_or_else(
            |_| "test".to_owned(),
            |base| base.as_str().chars().take(48).collect(),
        );
        let stem = id.clone();
        let mut suffix = 2;
        while taken.contains(&id)
            || folders.contains(&id.as_str())
            || imported.iter().any(|case| case.id.as_str() == id)
        {
            id = format!("{stem}-{suffix}");
            suffix += 1;
        }
        let case_id = CaseId::try_new(id.clone())?;
        taken.push(id);
        let (kind, fixtures) = match &draft.kind {
            DraftKind::ShouldLoad => (
                CaseKind::Trigger {
                    expect: TriggerExpectation::ShouldLoad,
                },
                Vec::new(),
            ),
            DraftKind::ShouldNotLoad => (
                CaseKind::Trigger {
                    expect: TriggerExpectation::ShouldNotLoad,
                },
                Vec::new(),
            ),
            DraftKind::Task {
                passes_when,
                fixtures,
                checks,
            } => {
                let mut graders = vec![match passes_when {
                    None => says_something()?,
                    Some(criterion) => Grader::Judge {
                        criterion: criterion.clone(),
                    },
                }];
                graders.extend(checks.iter().map(FileCheck::grader));
                (CaseKind::Task { graders }, fixtures.clone())
            }
        };
        files.extend(native_files(&EvalCase {
            id: case_id,
            prompt: prompt.to_owned(),
            kind,
            fixtures,
            stand_ins: Vec::new(),
            split: CaseSplit::Tuning,
        }));
    }
    files.sort();
    Ok(files)
}

/// `files` (as [`suite_files`] wrote them) with `evals/config.toml` naming exactly `models`:
/// one model per harness, so every eval names its models. Its `[efforts]` are kept.
///
/// See docs/evals-plan.md, "What the person chooses". A model the eval already names the same
/// is kept, and so is the rest of `config.toml`, byte for byte: a changed or dropped model's
/// line goes, and new lines go into its `[models]` table, or before its first table when it
/// names models at the top level. Without `config.toml` and without models, none is written.
///
/// # Errors
///
/// Returns an error when `config.toml` can't be read as TOML, its models aren't a table, or
/// what was written wouldn't read back as exactly `models`.
pub fn set_models(
    files: Vec<(String, Vec<u8>)>,
    models: &BTreeMap<HarnessId, String>,
) -> Result<Vec<(String, Vec<u8>)>, SuiteReadError> {
    set_config_table(files, ConfigTable::Models, models)
}

/// `files` with `evals/config.toml`'s `[efforts]` naming exactly `efforts`.
///
/// Written the way [`set_models`] writes `[models]`: unchanged lines are kept byte for byte, and
/// the table is added at the end when missing. Its models are kept.
///
/// # Errors
///
/// Returns an error when `config.toml` can't be read, or what was written wouldn't read back as
/// exactly `efforts`.
pub fn set_efforts(
    files: Vec<(String, Vec<u8>)>,
    efforts: &BTreeMap<HarnessId, EvalEffort>,
) -> Result<Vec<(String, Vec<u8>)>, SuiteReadError> {
    let words: BTreeMap<HarnessId, String> = efforts
        .iter()
        .map(|(harness, effort)| (*harness, effort.as_str().to_owned()))
        .collect();
    set_config_table(files, ConfigTable::Efforts, &words)
}

/// A per-harness table of `evals/config.toml`.
#[derive(Clone, Copy, Eq, PartialEq)]
enum ConfigTable {
    /// `[models]`, or top-level keys when there is no such table.
    Models,
    /// `[efforts]`.
    Efforts,
}

impl ConfigTable {
    const fn header(self) -> &'static str {
        match self {
            Self::Models => "[models]",
            Self::Efforts => "[efforts]",
        }
    }

    /// The table's harness and value pairs in `pins`.
    fn values(self, pins: &ModelPins) -> BTreeMap<HarnessId, String> {
        match self {
            Self::Models => pins
                .pinned()
                .map(|(harness, model)| (harness, model.to_owned()))
                .collect(),
            Self::Efforts => pins
                .pinned_efforts()
                .map(|(harness, effort)| (harness, effort.as_str().to_owned()))
                .collect(),
        }
    }
}

fn set_config_table(
    mut files: Vec<(String, Vec<u8>)>,
    table: ConfigTable,
    wanted: &BTreeMap<HarnessId, String>,
) -> Result<Vec<(String, Vec<u8>)>, SuiteReadError> {
    const CONFIG: &str = "evals/config.toml";
    let existing = files.iter().position(|(path, _)| path == CONFIG);
    let config = existing
        .and_then(|index| files.get(index))
        .map_or_else(Vec::new, |(_, content)| content.clone());
    let pins = read_pins(&config)?;
    let now = table.values(&pins);
    if &now == wanted {
        return Ok(files);
    }
    let lines: String = wanted
        .iter()
        .filter(|(harness, value)| now.get(*harness) != Some(*value))
        .fold(String::new(), |mut lines, (harness, value)| {
            use std::fmt::Write as _;
            let _ = writeln!(
                lines,
                "{} = {}",
                toml_key(harness.wire_value()),
                toml::Value::String(value.clone())
            );
            lines
        });
    let text = std::str::from_utf8(&config)
        .map_err(|_| SuiteReadError::suite("evals/config.toml isn't UTF-8"))?;
    let kept = table_kept(text, table, wanted);
    let written = if lines.is_empty() {
        kept.into_bytes()
    } else {
        table_written(&kept, table, &lines).into_bytes()
    };
    // What was written reads back as exactly `wanted`, the rest unchanged: a config this can't
    // change is refused.
    let reread = read_pins(&written)?;
    let other = match table {
        ConfigTable::Models => ConfigTable::Efforts,
        ConfigTable::Efforts => ConfigTable::Models,
    };
    if &table.values(&reread) != wanted || other.values(&reread) != other.values(&pins) {
        return Err(SuiteReadError::suite(match table {
            ConfigTable::Models => {
                "evals/config.toml: Kitling couldn't write the eval's models into it"
            }
            ConfigTable::Efforts => {
                "evals/config.toml: Kitling couldn't write the eval's efforts into it"
            }
        }));
    }
    match existing.and_then(|index| files.get_mut(index)) {
        Some((_, content)) => *content = written,
        None => files.push((CONFIG.to_owned(), written)),
    }
    Ok(files)
}

/// `text` without the lines of `table` that `wanted` doesn't name as they are: in the table when
/// it has it, else (for models only) at the top level before the first table.
fn table_kept(text: &str, table: ConfigTable, wanted: &BTreeMap<HarnessId, String>) -> String {
    let header = |line: &str| line.split('#').next().unwrap_or("").trim().to_owned();
    let has_table = text.lines().any(|line| header(line) == table.header());
    let mut in_table = !has_table && table == ConfigTable::Models;
    let mut kept = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let bare = header(line);
        if bare.starts_with('[') {
            in_table = bare == table.header();
        } else if in_table && let Some((key, value)) = bare.split_once('=') {
            let key = key.trim().trim_matches('"');
            if let Ok(harness) = HarnessId::parse(key) {
                let same = format!("v = {}", value.trim())
                    .parse::<toml::Table>()
                    .ok()
                    .and_then(|table| table.get("v").and_then(|v| v.as_str().map(str::to_owned)))
                    .is_some_and(|value| wanted.get(&harness) == Some(&value));
                if !same {
                    continue;
                }
            }
        }
        kept.push_str(line);
    }
    kept
}

/// `text` with `lines` added to `table`: after its header, else for models, when it has no
/// `[models]` table, as top-level keys before everything if it names models at the top level,
/// else in a new table at its end.
fn table_written(text: &str, table: ConfigTable, lines: &str) -> String {
    let is_header = |line: &str| {
        line.split('#')
            .next()
            .is_some_and(|line| line.trim() == table.header())
    };
    let mut written = String::with_capacity(text.len() + lines.len() + 10);
    let mut added = false;
    for line in text.split_inclusive('\n') {
        written.push_str(line);
        if !added && is_header(line) {
            if !line.ends_with('\n') {
                written.push('\n');
            }
            written.push_str(lines);
            added = true;
        }
    }
    if added {
        return written;
    }
    let top_level_models = table == ConfigTable::Models
        && text
            .lines()
            .map(|line| line.split('#').next().unwrap_or("").trim())
            .take_while(|line| !line.starts_with('['))
            .any(|line| !line.is_empty());
    if top_level_models {
        return format!("{lines}{text}");
    }
    let separator = if text.is_empty() || text.ends_with("\n\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{text}{separator}{}\n{lines}", table.header())
}

/// `key` as a TOML key: bare when it can be, else quoted.
fn toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
    {
        key.to_owned()
    } else {
        toml::Value::String(key.to_owned()).to_string()
    }
}

/// Refuses `drafts` that change or drop one of the `imported` cases: they are kept in their own
/// file, which this writer never rewrites.
fn refuse_imported_changes(
    imported: &[EvalCase],
    drafts: &[DraftCase],
) -> Result<(), SuiteReadError> {
    for case in imported {
        let kept = drafts.iter().any(|draft| {
            draft.id.as_ref() == Some(&case.id) && imported_case_unchanged(case, draft)
        });
        if !kept {
            return Err(SuiteReadError::case(
                case.id.as_str(),
                "was imported from another eval format; change or remove it in that file",
            ));
        }
    }
    Ok(())
}

/// The files of the native case `id` with its prompt set to `prompt`: every file copied byte for
/// byte but `prompt.md`, whose body alone is replaced. A case whose prompt lived only in
/// `case.yaml` gains a `prompt.md` (which the reader prefers) when the prompt changed.
fn edited_case_files(
    evals: &BTreeMap<&str, &[u8]>,
    id: &CaseId,
    prompt: &str,
) -> Vec<(String, Vec<u8>)> {
    let prefix = format!("{}/", id.as_str());
    let mut files = Vec::new();
    let mut has_prompt_file = false;
    for (path, bytes) in evals.range(prefix.as_str()..) {
        let Some(rest) = path.strip_prefix(&prefix) else {
            break;
        };
        let bytes = if rest == "prompt.md" {
            has_prompt_file = true;
            let text = String::from_utf8_lossy(bytes);
            let (header, body) = frontmatter(&text);
            if body.trim() == prompt {
                bytes.to_vec()
            } else {
                header
                    .map_or_else(
                        || format!("{prompt}\n"),
                        |header| format!("---\n{header}---\n\n{prompt}\n"),
                    )
                    .into_bytes()
            }
        } else {
            bytes.to_vec()
        };
        files.push((format!("{EVALS_FOLDER}/{path}"), bytes));
    }
    if !has_prompt_file
        && !read_native_case(id.as_str(), evals).is_ok_and(|case| case.prompt.trim() == prompt)
    {
        files.push((
            format!("{EVALS_FOLDER}/{prefix}prompt.md"),
            format!("{prompt}\n").into_bytes(),
        ));
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(files: &[(&str, &str)]) -> Result<Option<EvalSuite>, SuiteReadError> {
        let files: Vec<SuiteFile<'_>> = files
            .iter()
            .map(|(path, content)| SuiteFile {
                relative_path: path,
                content: content.as_bytes(),
            })
            .collect();
        read_suite(&files)
    }

    fn view(files: &[(String, Vec<u8>)]) -> Vec<SuiteFile<'_>> {
        files
            .iter()
            .map(|(path, content)| SuiteFile {
                relative_path: path,
                content,
            })
            .collect()
    }

    #[test]
    fn a_case_records_the_agent_that_added_it_without_changing_the_suite() {
        let plain = "Write a haiku about rain.\n";
        let marked = with_added_by(plain, "agent:claude-code");
        assert_eq!(
            marked,
            "---\nadded_by: 'agent:claude-code'\n---\n\nWrite a haiku about rain.\n"
        );
        let held = with_added_by(
            "---\nsplit: held-out\nadded_by: 'agent:old'\n---\n\nWrite.\n",
            "agent:codex",
        );
        assert_eq!(
            held,
            "---\nsplit: held-out\nadded_by: 'agent:codex'\n---\n\nWrite.\n"
        );
        let grader = "---\ntype: tool_used\ntool: Skill\n---\n";
        let files = |prompt: &str| {
            vec![
                ("evals/rain/prompt.md".to_owned(), prompt.to_owned()),
                ("evals/rain/graders/loads.md".to_owned(), grader.to_owned()),
            ]
        };
        let suite_files = |files: &[(String, String)]| -> Vec<(String, Vec<u8>)> {
            files
                .iter()
                .map(|(path, content)| (path.clone(), content.clone().into_bytes()))
                .collect()
        };
        let with = suite_files(&files(&marked));
        let without = suite_files(&files(plain));
        let digest = |files: &[(String, Vec<u8>)]| {
            read_suite(&view(files))
                .ok()
                .flatten()
                .map(|suite| suite.digest().clone())
        };
        assert!(digest(&with).is_some());
        assert_eq!(digest(&with), digest(&without));
        let rain = CaseId::try_new("rain").unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(
            case_added_by(&view(&with), &rain).as_deref(),
            Some("agent:claude-code")
        );
        let unmarked = view(&without);
        assert_eq!(case_added_by(&unmarked, &rain), None);
    }

    #[test]
    fn a_skill_without_evals_has_no_suite() {
        assert_eq!(read(&[("SKILL.md", "# Skill")]), Ok(None));
    }

    #[test]
    fn native_layout_reads_trigger_and_task_cases() {
        let suite = read(&[
            ("SKILL.md", "# Skill"),
            ("evals/config.toml", "[models]\nclaude-code = \"haiku\"\n"),
            (
                "evals/asks-for-haiku/prompt.md",
                "---\nmax_turns: 3\n---\n\nWrite a haiku.\n",
            ),
            (
                "evals/asks-for-haiku/graders/loads.md",
                "---\ntype: tool_used\ntool: Skill\ninput_match: haiku\n---\n",
            ),
            ("evals/unrelated/prompt.md", "Fix my build.\n"),
            (
                "evals/unrelated/graders/no-load.md",
                "---\ntype: tool_used\ntool: Skill\nmin: 0\nmax: 0\narm: both\n---\n",
            ),
            (
                "evals/writes-file/prompt.md",
                "---\nsplit: held-out\n---\nWrite poem.md\n",
            ),
            (
                "evals/writes-file/graders/a.md",
                "---\ntype: file_exists\npath: poem.md\n---\n",
            ),
            (
                "evals/writes-file/graders/b.md",
                "---\ntype: regex\ntarget: files\npattern: fin\nflags: i\n---\n",
            ),
            ("evals/writes-file/fixtures/notes.txt", "seed"),
        ])
        .unwrap_or_else(|error| panic!("{error:?}: {}", "suite reads"))
        .unwrap_or_else(|| panic!("{}", "suite exists"));

        assert_eq!(suite.cases().len(), 3);
        assert_eq!(suite.pins().model_for(HarnessId::ClaudeCode), Some("haiku"));
        let haiku = &suite.cases()[0];
        assert_eq!(haiku.prompt, "Write a haiku.");
        assert_eq!(haiku.trigger(), Some(TriggerExpectation::ShouldLoad));
        assert_eq!(
            suite.cases()[1].trigger(),
            Some(TriggerExpectation::ShouldNotLoad)
        );
        let task = &suite.cases()[2];
        assert_eq!(task.split, CaseSplit::HeldOut);
        assert_eq!(task.fixtures.len(), 1);
        let CaseKind::Task { graders } = &task.kind else {
            panic!("writes-file is a task case: {task:?}");
        };
        assert_eq!(
            graders[1],
            Grader::Regex {
                target: RegexTarget::Files,
                pattern: RegexPattern::try_new("(?i)fin")
                    .unwrap_or_else(|error| panic!("{error:?}: valid")),
                expect: MatchExpectation::Matches,
            }
        );
    }

    #[test]
    fn a_case_with_no_grader_fails_to_load() {
        let Err(error) = read(&[("evals/lonely/prompt.md", "Hello")]) else {
            panic!("a case with no grader is refused");
        };
        assert_eq!(error.case.as_deref(), Some("lonely"));
        assert!(error.message.contains("no grader"), "{error}");
    }

    #[test]
    fn unknown_prompt_keys_and_judges_are_refused() {
        let unknown = read(&[
            ("evals/a/prompt.md", "---\ntemperature: 1\n---\nHi"),
            (
                "evals/a/graders/g.md",
                "---\ntype: skill_loaded\nexpect: should-load\n---\n",
            ),
        ]);
        assert!(unknown.is_err());
        let Err(judge) = read(&[
            ("evals/a/prompt.md", "Hi"),
            (
                "evals/a/graders/g.md",
                "---\ntype: baseline\nbaseline_file: a.jsonl\n---\n",
            ),
        ]) else {
            panic!("baseline graders are refused");
        };
        assert!(judge.message.contains("reference transcript"), "{judge}");
        let judged = read(&[
            ("evals/a/prompt.md", "Hi"),
            (
                "evals/a/graders/g.md",
                "---\ntype: llm\ncriteria: is polite\n---\n",
            ),
        ])
        .unwrap_or_else(|error| panic!("{error:?}: llm reads"))
        .unwrap_or_else(|| panic!("exists"));
        assert!(judged.cases()[0].is_model_judged());
    }

    #[test]
    fn case_yaml_carries_graders_and_stand_ins() {
        let suite = read(&[
            (
                "evals/opens-pr/case.yaml",
                "schema_version: '1.1'\nname: opens-pr\nexecution:\n  prompt: Open a PR\n\
                 graders:\n  - name: gh\n    type: stand_in_called\n    tool: gh\n    pattern: pr create\n\
                 stand_ins:\n  - tool: gh\n    reply: fixtures/gh.json\n",
            ),
            ("evals/opens-pr/fixtures/gh.json", "{}"),
        ])
        .unwrap_or_else(|error| panic!("{error:?}: {}", "reads"))
        .unwrap_or_else(|| panic!("{}", "exists"));
        let case = &suite.cases()[0];
        assert_eq!(case.prompt, "Open a PR");
        assert_eq!(case.stand_ins[0].tool, "gh");
        assert_eq!(case.stand_ins[0].reply, b"{}");
    }

    #[test]
    fn importers_read_csv_and_skill_creator_json() {
        let suite = read(&[
            (
                "evals/triggers.csv",
                "id,should_trigger,prompt\nhaiku-1,true,\"Write a haiku, please\"\nbuild,false,Fix the build\n",
            ),
            (
                "evals/trigger-evals.json",
                r#"[{"query": "a poem in 5-7-5", "should_trigger": true}]"#,
            ),
            (
                "evals/evals.json",
                r#"{"skill_name": "haiku", "evals": [{"id": 1, "prompt": "Haiku about rain", "expectations": ["3 lines"]}]}"#,
            ),
        ])
        .unwrap_or_else(|error| panic!("{error:?}: {}", "reads"))
        .unwrap_or_else(|| panic!("{}", "exists"));
        let ids: Vec<&str> = suite.cases().iter().map(|case| case.id.as_str()).collect();
        assert_eq!(ids, ["build", "eval-1", "haiku-1", "trigger-1"]);
        assert_eq!(suite.cases()[2].prompt, "Write a haiku, please");
        assert_eq!(
            suite.cases()[0].trigger(),
            Some(TriggerExpectation::ShouldNotLoad)
        );
    }

    #[test]
    fn native_files_round_trip_to_the_same_digest() {
        let original = read(&[
            ("evals/a/prompt.md", "---\nsplit: held-out\n---\nWrite it"),
            (
                "evals/a/graders/1.md",
                "---\ntype: file_exists\npath: out.md\n---\n",
            ),
            (
                "evals/a/graders/2.md",
                "---\ntype: command_ran\npattern: \"npm it's\"\n---\n",
            ),
            ("evals/b/prompt.md", "Do not"),
            (
                "evals/b/graders/1.md",
                "---\ntype: skill_loaded\nexpect: should-not-load\n---\n",
            ),
        ])
        .unwrap_or_else(|error| panic!("{error:?}: {}", "reads"))
        .unwrap_or_else(|| panic!("{}", "exists"));
        let written: Vec<(String, Vec<u8>)> =
            original.cases().iter().flat_map(native_files).collect();
        let files: Vec<SuiteFile<'_>> = written
            .iter()
            .map(|(path, content)| SuiteFile {
                relative_path: path,
                content,
            })
            .collect();
        let reread = read_suite(&files)
            .unwrap_or_else(|error| panic!("{error:?}: reads"))
            .unwrap_or_else(|| panic!("exists"));
        assert_eq!(reread.digest(), original.digest());
    }

    #[test]
    fn an_invalid_pattern_fails_to_read() {
        for grader in [
            "---\ntype: command_ran\npattern: 'npm ('\n---\n",
            "---\ntype: tool_used\ntool: Bash\ninput_match: '['\n---\n",
            "---\ntype: regex\npattern: 'a(b'\n---\n",
        ] {
            let result = read(&[
                ("evals/a/prompt.md", "Hi"),
                ("evals/a/graders/g.md", grader),
            ]);
            let Err(error) = result else {
                panic!("{grader:?} should be refused: {result:?}");
            };
            assert_eq!(error.case.as_deref(), Some("a"), "{error}");
            assert!(error.message.contains("isn't a valid pattern"), "{error}");
        }
    }

    #[test]
    fn a_bash_tool_used_without_input_match_means_any_command_ran() {
        let suite = read(&[
            ("evals/a/prompt.md", "Hi"),
            (
                "evals/a/graders/1.md",
                "---\ntype: tool_used\ntool: Bash\n---\n",
            ),
            (
                "evals/a/graders/2.md",
                "---\ntype: file_exists\npath: out.md\n---\n",
            ),
        ])
        .unwrap_or_else(|error| panic!("{error:?}: reads"))
        .unwrap_or_else(|| panic!("exists"));
        let CaseKind::Task { graders } = &suite.cases()[0].kind else {
            panic!("a task case");
        };
        assert_eq!(graders[0].describe(), "a command runs");
    }

    #[test]
    fn native_files_round_trip_stand_ins() {
        let original = read(&[
            (
                "evals/opens-pr/case.yaml",
                "execution:\n  prompt: Open a PR\n\
                 graders:\n  - type: stand_in_called\n    tool: gh\n    pattern: pr create\n\
                 stand_ins:\n  - tool: gh\n    reply: replies/gh.json\n  - tool: jq\n",
            ),
            ("evals/opens-pr/replies/gh.json", "{\"url\": 1}"),
        ])
        .unwrap_or_else(|error| panic!("{error:?}: reads"))
        .unwrap_or_else(|| panic!("exists"));
        let written: Vec<(String, Vec<u8>)> =
            original.cases().iter().flat_map(native_files).collect();
        let files: Vec<SuiteFile<'_>> = written
            .iter()
            .map(|(path, content)| SuiteFile {
                relative_path: path,
                content,
            })
            .collect();
        let reread = read_suite(&files)
            .unwrap_or_else(|error| panic!("{error:?}: reads"))
            .unwrap_or_else(|| panic!("exists"));
        assert_eq!(reread.cases(), original.cases());
        assert_eq!(reread.digest(), original.digest());
    }

    #[test]
    fn a_new_draft_with_no_usable_folder_name_gets_a_numbered_test_folder() {
        let draft = |prompt: &str| DraftCase {
            id: None,
            prompt: prompt.to_owned(),
            kind: DraftKind::ShouldLoad,
        };
        let result = suite_files(&[], &[draft("!!! ???"), draft("俳句を書いて")]);
        let Ok(files) = result else {
            panic!("the drafts must be kept: {result:?}");
        };
        let prompts: Vec<(&str, String)> = files
            .iter()
            .filter(|(path, _)| path.ends_with("/prompt.md"))
            .map(|(path, bytes)| (path.as_str(), String::from_utf8_lossy(bytes).into_owned()))
            .collect();
        assert_eq!(
            prompts,
            vec![
                ("evals/test-2/prompt.md", "俳句を書いて\n".to_owned()),
                ("evals/test/prompt.md", "!!! ???\n".to_owned()),
            ]
        );
    }

    /// A drafted task that starts from a file and checks the files it leaves.
    fn drafted_task_with_files() -> DraftCase {
        DraftCase {
            id: None,
            prompt: "Write a haiku to poem.md".to_owned(),
            kind: DraftKind::Task {
                passes_when: Some("poem.md holds a haiku".to_owned()),
                fixtures: vec![CaseFixture {
                    path: WorkspacePath::try_new("notes/rain.md")
                        .unwrap_or_else(|error| panic!("{error}")),
                    content: b"It rained all day.\n".to_vec(),
                }],
                checks: vec![
                    FileCheck::Exists(
                        WorkspacePath::try_new("poem.md").unwrap_or_else(|error| panic!("{error}")),
                    ),
                    FileCheck::Matches(
                        RegexPattern::try_new("(?i)rain").unwrap_or_else(|error| panic!("{error}")),
                    ),
                ],
            },
        }
    }

    #[test]
    fn the_sheet_keeps_untouched_cases_edits_prompts_and_adds_new_ones() {
        let original_files: Vec<(&str, &str)> = vec![
            ("SKILL.md", "# Skill"),
            ("evals/config.toml", "[models]\nclaude-code = \"haiku\"\n"),
            ("evals/results/r.json", "[]"),
            (
                "evals/asks/prompt.md",
                "---\nsplit: held-out\n---\nWrite a haiku.",
            ),
            (
                "evals/asks/graders/g.md",
                "---\ntype: skill_loaded\nexpect: should-load\n---\n",
            ),
            ("evals/gone/prompt.md", "Remove me"),
            (
                "evals/gone/graders/g.md",
                "---\ntype: skill_loaded\nexpect: should-load\n---\n",
            ),
        ];
        let original: Vec<SuiteFile<'_>> = original_files
            .iter()
            .map(|(path, content)| SuiteFile {
                relative_path: path,
                content: content.as_bytes(),
            })
            .collect();
        let files = suite_files(
            &original,
            &[
                DraftCase {
                    id: Some(CaseId::try_new("asks").unwrap_or_else(|error| panic!("{error}"))),
                    prompt: "Write a haiku about rain.".to_owned(),
                    kind: DraftKind::ShouldLoad,
                },
                DraftCase {
                    id: None,
                    prompt: "Fix my CSS".to_owned(),
                    kind: DraftKind::ShouldNotLoad,
                },
                drafted_task_with_files(),
                DraftCase {
                    id: None,
                    prompt: "   ".to_owned(),
                    kind: DraftKind::ShouldLoad,
                },
            ],
        )
        .unwrap_or_else(|error| panic!("{error:?}: the sheet saves"));
        let paths: Vec<&str> = files.iter().map(|(path, _)| path.as_str()).collect();
        assert!(paths.contains(&"evals/config.toml") && paths.contains(&"evals/results/r.json"));
        assert!(
            !paths.iter().any(|path| path.starts_with("evals/gone/")),
            "a dropped case goes"
        );
        let asks = files
            .iter()
            .find(|(path, _)| path == "evals/asks/prompt.md")
            .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned());
        assert_eq!(
            asks.as_deref(),
            Some("---\nsplit: held-out\n---\n\nWrite a haiku about rain.\n")
        );
        let suite_input: Vec<SuiteFile<'_>> = files
            .iter()
            .map(|(path, content)| SuiteFile {
                relative_path: path,
                content,
            })
            .collect();
        let suite = read_suite(&suite_input)
            .unwrap_or_else(|error| panic!("{error:?}: the saved suite reads"))
            .unwrap_or_else(|| panic!("a suite"));
        assert_eq!(suite.cases().len(), 3);
        assert_eq!(suite.pins().model_for(HarnessId::ClaudeCode), Some("haiku"));
        let task = suite
            .case(
                &CaseId::try_new("write-a-haiku-to-poem-md")
                    .unwrap_or_else(|error| panic!("{error}")),
            )
            .unwrap_or_else(|| panic!("the new task"));
        assert!(task.is_model_judged());
        // The drafted task starts from its file and passes on its file checks too.
        assert_eq!(
            task.fixtures
                .iter()
                .map(|fixture| (fixture.path.as_str(), fixture.content.as_slice()))
                .collect::<Vec<_>>(),
            [("notes/rain.md", b"It rained all day.\n".as_slice())]
        );
        let CaseKind::Task { graders } = &task.kind else {
            panic!("a task");
        };
        assert_eq!(
            graders.iter().map(Grader::describe).collect::<Vec<_>>(),
            [
                "(model-judged) poem.md holds a haiku".to_owned(),
                "`poem.md` exists".to_owned(),
                "the files matches /(?i)rain/".to_owned(),
            ]
        );
    }

    fn inputs<'a>(files: &'a [(&'a str, &'a str)]) -> Vec<SuiteFile<'a>> {
        files
            .iter()
            .map(|(path, content)| SuiteFile {
                relative_path: path,
                content: content.as_bytes(),
            })
            .collect()
    }

    fn case_id(id: &str) -> CaseId {
        CaseId::try_new(id).unwrap_or_else(|error| panic!("{error}"))
    }

    const IMPORTED: &[(&str, &str)] = &[
        (
            "evals/trigger-evals.json",
            r#"[{"query": "a poem in 5-7-5", "should_trigger": true}]"#,
        ),
        ("evals/native/prompt.md", "Write a haiku"),
        (
            "evals/native/graders/g.md",
            "---\ntype: skill_loaded\nexpect: should-load\n---\n",
        ),
    ];

    /// An imported case kept as it is stays in its own file, once.
    #[test]
    fn an_unchanged_imported_case_stays_in_its_file() {
        let original = inputs(IMPORTED);
        let suite = read_suite(&original)
            .unwrap_or_else(|error| panic!("{error:?}"))
            .unwrap_or_else(|| panic!("a suite"));
        let drafts: Vec<DraftCase> = suite.cases().iter().map(DraftCase::keeping).collect();
        let files =
            suite_files(&original, &drafts).unwrap_or_else(|error| panic!("{error:?}: saves"));
        let saved: Vec<SuiteFile<'_>> = files
            .iter()
            .map(|(path, content)| SuiteFile {
                relative_path: path,
                content,
            })
            .collect();
        let saved = read_suite(&saved)
            .unwrap_or_else(|error| panic!("{error:?}"))
            .unwrap_or_else(|| panic!("a suite"));
        let ids: Vec<&str> = saved.cases().iter().map(|case| case.id.as_str()).collect();
        assert_eq!(ids, ["native", "trigger-1"]);
    }

    /// Editing or removing an imported case is refused rather than duplicating or keeping it.
    #[test]
    fn an_imported_case_is_not_edited_or_removed_through_the_sheet() {
        let original = inputs(IMPORTED);
        let native = DraftCase {
            id: Some(case_id("native")),
            prompt: "Write a haiku".to_owned(),
            kind: DraftKind::ShouldLoad,
        };
        let edited = DraftCase {
            id: Some(case_id("trigger-1")),
            prompt: "a poem in 5-7-5, please".to_owned(),
            kind: DraftKind::ShouldLoad,
        };
        let error = suite_files(&original, &[native.clone(), edited])
            .err()
            .unwrap_or_else(|| panic!("an edit of an imported case is refused"));
        assert_eq!(error.case.as_deref(), Some("trigger-1"));
        let error = suite_files(&original, &[native])
            .err()
            .unwrap_or_else(|| panic!("a removal of an imported case is refused"));
        assert_eq!(error.case.as_deref(), Some("trigger-1"));
    }

    /// A prompt that lived only in `case.yaml` keeps its edit, in a new `prompt.md`.
    #[test]
    fn an_edited_case_yaml_prompt_is_written_to_prompt_md() {
        let original = inputs(&[(
            "evals/opens-pr/case.yaml",
            "execution:\n  prompt: Open a PR\n\
             graders:\n  - type: skill_loaded\n    expect: should-load\n",
        )]);
        let files = suite_files(
            &original,
            &[DraftCase {
                id: Some(case_id("opens-pr")),
                prompt: "Open a draft PR".to_owned(),
                kind: DraftKind::ShouldLoad,
            }],
        )
        .unwrap_or_else(|error| panic!("{error:?}: saves"));
        let saved: Vec<SuiteFile<'_>> = files
            .iter()
            .map(|(path, content)| SuiteFile {
                relative_path: path,
                content,
            })
            .collect();
        let suite = read_suite(&saved)
            .unwrap_or_else(|error| panic!("{error:?}"))
            .unwrap_or_else(|| panic!("a suite"));
        assert_eq!(suite.cases().len(), 1);
        assert_eq!(suite.cases()[0].prompt, "Open a draft PR");
        assert!(
            saved
                .iter()
                .any(|file| file.relative_path == "evals/opens-pr/case.yaml")
        );
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;

    fn config_after(config: Option<&str>, models: &[(HarnessId, &str)]) -> Option<String> {
        let mut files = vec![("evals/asks/prompt.md".to_owned(), b"Ask".to_vec())];
        if let Some(config) = config {
            files.push(("evals/config.toml".to_owned(), config.as_bytes().to_vec()));
        }
        let models = models
            .iter()
            .map(|(harness, model)| (*harness, (*model).to_owned()))
            .collect();
        let written = set_models(files, &models).unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(written[0].0, "evals/asks/prompt.md", "other files stay");
        written
            .iter()
            .find(|(path, _)| path == "evals/config.toml")
            .map(|(_, content)| String::from_utf8_lossy(content).into_owned())
    }

    /// A `config.toml` before saving, the eval's models, and the `config.toml` saved.
    type ModelsCase<'a> = (Option<&'a str>, &'a [(HarnessId, &'a str)], Option<&'a str>);

    /// Saving an eval writes exactly its models: a new one goes into `[models]`, a changed or
    /// dropped one's line goes, and the rest of `config.toml` stays as it was.
    #[test]
    fn saving_names_exactly_the_eval_s_models() {
        use HarnessId::{ClaudeCode, Codex};
        let both = [(ClaudeCode, "sonnet"), (Codex, "gpt-5-codex")];
        let kept_codex = [(ClaudeCode, "sonnet"), (Codex, "o3")];
        let cases: [ModelsCase<'_>; 7] = [
            (
                None,
                &both,
                Some("[models]\nclaude-code = \"sonnet\"\ncodex = \"gpt-5-codex\"\n"),
            ),
            (
                Some("# Our models\n[models] # pinned\ncodex = \"o3\"\n\n[notes]\nx = 1\n"),
                &kept_codex,
                Some(
                    "# Our models\n[models] # pinned\nclaude-code = \"sonnet\"\ncodex = \"o3\"\n\n[notes]\nx = 1\n",
                ),
            ),
            (
                Some("codex = \"o3\"\n"),
                &kept_codex,
                Some("claude-code = \"sonnet\"\ncodex = \"o3\"\n"),
            ),
            (
                Some("# Nothing yet"),
                &both,
                Some(
                    "# Nothing yet\n\n[models]\nclaude-code = \"sonnet\"\ncodex = \"gpt-5-codex\"\n",
                ),
            ),
            (
                Some("[models]\nclaude-code = \"opus\"\ncodex = \"o3\"\n"),
                &[(ClaudeCode, "opus"), (Codex, "o3")],
                Some("[models]\nclaude-code = \"opus\"\ncodex = \"o3\"\n"),
            ),
            (
                Some("[models]\nclaude-code = \"opus\" # ours\ncodex = \"o3\"\n"),
                &[(ClaudeCode, "sonnet")],
                Some("[models]\nclaude-code = \"sonnet\"\n"),
            ),
            (Some("codex = \"o3\"\n"), &[], Some("")),
        ];
        for (config, models, written) in cases {
            assert_eq!(
                config_after(config, models).as_deref(),
                written,
                "{config:?}"
            );
        }
        assert_eq!(config_after(None, &[]), None, "no models, no config");
        let quoted = config_after(None, &[(ClaudeCode, "a\"b")]).unwrap_or_default();
        let pins = read_pins(quoted.as_bytes()).unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(pins.model_for(ClaudeCode), Some("a\"b"));
    }

    /// Efforts round-trip through `[efforts]` beside the models, each writer keeping the other's
    /// table.
    #[test]
    fn efforts_round_trip_beside_the_models() {
        use HarnessId::{ClaudeCode, Codex};
        let effort = |word: &str| EvalEffort::new(word).unwrap_or_else(|error| panic!("{error:?}"));
        let files = vec![("evals/config.toml".to_owned(), b"codex = \"o3\"\n".to_vec())];
        let efforts = BTreeMap::from([(ClaudeCode, effort("high")), (Codex, effort("low"))]);
        let files = set_efforts(files, &efforts).unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(
            String::from_utf8_lossy(&files[0].1),
            "codex = \"o3\"\n\n[efforts]\nclaude-code = \"high\"\ncodex = \"low\"\n"
        );
        let models = BTreeMap::from([(Codex, "gpt-5".to_owned())]);
        let files = set_models(files, &models).unwrap_or_else(|error| panic!("{error:?}"));
        let files = set_efforts(files, &BTreeMap::from([(Codex, effort("xhigh"))]))
            .unwrap_or_else(|error| panic!("{error:?}"));
        let pins = read_pins(&files[0].1).unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(pins.model_for(Codex), Some("gpt-5"));
        assert_eq!(pins.effort_for(Codex), Some(&effort("xhigh")));
        assert_eq!(pins.effort_for(ClaudeCode), None);
        assert!(read_pins(b"[efforts]\ncodex = \"Very High\"\n").is_err());
    }

    #[test]
    fn a_config_that_isnt_toml_is_refused() {
        let files = vec![("evals/config.toml".to_owned(), b"[models".to_vec())];
        let models = BTreeMap::from([(HarnessId::ClaudeCode, "sonnet".to_owned())]);
        assert!(set_models(files, &models).is_err());
    }
}
