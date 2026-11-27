//! An MCP eval suite folder: `library.json`, the seeded Library every trial starts from, and
//! `cases.json`, the cases and their graders (docs/mcp-agent-ux-plan.md, Phase 3).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use domain::eval_suite::{CaseId, CaseSplit};
use domain::resource::ResourceKind;
use serde::Deserialize;
use serde_json::Value;

/// The seeded Library's definition in a suite folder.
pub const LIBRARY_FILE: &str = "library.json";
/// The cases in a suite folder.
pub const CASES_FILE: &str = "cases.json";
/// Written in any string of a seed request, it stands for the sandbox HOME.
pub const HOME_PLACEHOLDER: &str = "{home}";

/// How the Library every trial starts from is built: steps run in order against an empty
/// Library and an empty sandbox HOME.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Seed {
    pub steps: Vec<SeedStep>,
}

/// One seeding step. Its parts run in the order they are declared here: folders are made,
/// files written, native files adopted, the requests sent, then artifacts uninstalled.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SeedStep {
    /// Folders to make, relative to the sandbox HOME. A harness's folder appearing is what makes
    /// it detected, so the step that makes it decides what earlier creates were delivered to.
    #[serde(default)]
    pub folders: Vec<String>,
    /// Files to write, relative to the sandbox HOME, such as a harness's native agent.
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    /// Adopt every native file found in the harness folders, as the app's setup does.
    #[serde(default)]
    pub adopt: bool,
    /// `kitling.cli/1` request frames, sent as `cli:mcp-eval`. `{home}` in any string is the
    /// sandbox HOME.
    #[serde(default)]
    pub requests: Vec<Value>,
    /// Installed artifacts to remove, one harness each. A Resource is delivered to every
    /// harness found when it is created; removing an artifact is what keeps it off one.
    #[serde(default)]
    pub uninstall: Vec<SeedUninstall>,
}

/// One harness's artifact of a Resource, to remove.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SeedUninstall {
    pub kind: ResourceKind,
    pub selector: String,
    /// The harness id, such as `opencode`.
    pub harness: String,
}

/// One case.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpCase {
    pub id: CaseId,
    pub split: CaseSplit,
    pub prompt: String,
    pub grader: McpGrader,
}

/// How a case is graded.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum McpGrader {
    /// A read-only case: the final answer equals this, exactly.
    Answer(String),
    /// A write case: every check holds on the Library the trial left behind.
    State(Vec<StateCheck>),
}

/// One fact about the Library after a write case, read back through `kitling.cli/1`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "check", rename_all = "kebab-case", deny_unknown_fields)]
pub enum StateCheck {
    /// One Resource, by kind and slug.
    Resource {
        kind: ResourceKind,
        selector: String,
        /// Texts its content contains.
        #[serde(default)]
        contains: Vec<String>,
        /// Texts its content contains exactly this many times.
        #[serde(default)]
        occurs: Vec<Occurrence>,
        /// Tags it has (others may be there too).
        #[serde(default)]
        tags: Vec<String>,
        /// Harness ids it is installed for.
        #[serde(default)]
        installed: Vec<String>,
    },
    /// Some Context, loaded, mentions this text.
    Context {
        mentions: String,
        /// And it belongs to a Project.
        #[serde(default)]
        in_project: bool,
    },
}

/// A text and how many times it occurs.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Occurrence {
    pub text: String,
    pub count: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CasesFile {
    cases: Vec<McpCase>,
}

/// A suite read from its folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpSuite {
    pub seed: Seed,
    pub cases: Vec<McpCase>,
}

/// Reads the suite in `folder`.
///
/// # Errors
///
/// Returns what is wrong in plain words: a missing or malformed file, a duplicate case id, or a
/// seed path that leaves the sandbox HOME.
pub fn read(folder: &Path) -> Result<McpSuite, String> {
    let seed: Seed = read_json(&folder.join(LIBRARY_FILE))?;
    let CasesFile { cases } = read_json(&folder.join(CASES_FILE))?;
    if cases.is_empty() {
        return Err(format!("{CASES_FILE} has no cases"));
    }
    let mut ids = BTreeSet::new();
    for case in &cases {
        if !ids.insert(&case.id) {
            return Err(format!("{CASES_FILE}: case {} is there twice", case.id));
        }
    }
    for step in &seed.steps {
        for path in step.folders.iter().chain(step.files.keys()) {
            let inside = !path.is_empty()
                && Path::new(path)
                    .components()
                    .all(|component| matches!(component, Component::Normal(_)));
            if !inside {
                return Err(format!(
                    "{LIBRARY_FILE}: {path:?} is not a path inside the sandbox HOME"
                ));
            }
        }
    }
    Ok(McpSuite { seed, cases })
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("couldn't read {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(folder: &Path, library: &str, cases: &str) -> std::io::Result<()> {
        std::fs::write(folder.join(LIBRARY_FILE), library)?;
        std::fs::write(folder.join(CASES_FILE), cases)
    }

    #[test]
    fn the_shipped_suite_reads_with_ten_answer_cases_write_cases_and_a_held_out_third()
    -> Result<(), String> {
        let suite = read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("evals/mcp"))?;
        let answers = suite
            .cases
            .iter()
            .filter(|case| matches!(case.grader, McpGrader::Answer(_)))
            .count();
        let held_out = suite
            .cases
            .iter()
            .filter(|case| case.split == CaseSplit::HeldOut)
            .count();
        assert_eq!(answers, 10);
        assert!(suite.cases.len() - answers >= 3, "{:?}", suite.cases);
        // About a third.
        assert!(
            held_out.abs_diff(suite.cases.len() / 3) <= 1,
            "{held_out} of {} held out",
            suite.cases.len()
        );
        Ok(())
    }

    #[test]
    fn a_seed_path_outside_home_or_a_repeated_case_is_refused() -> Result<(), String> {
        let folder = tempfile::tempdir().map_err(|error| error.to_string())?;
        let case = r#"{"id":"one","split":"tuning","prompt":"p","grader":{"answer":"a"}}"#;
        let cases = format!(r#"{{"cases":[{case}]}}"#);
        write(
            folder.path(),
            r#"{"steps":[{"folders":["../escape"]}]}"#,
            &cases,
        )
        .map_err(|error| error.to_string())?;
        let escape = read(folder.path());
        assert!(
            escape
                .as_ref()
                .is_err_and(|error| error.contains("not a path inside the sandbox HOME")),
            "{escape:?}"
        );

        write(
            folder.path(),
            r#"{"steps":[]}"#,
            &format!(r#"{{"cases":[{case},{case}]}}"#),
        )
        .map_err(|error| error.to_string())?;
        let twice = read(folder.path());
        assert!(
            twice
                .as_ref()
                .is_err_and(|error| error.contains("case one is there twice")),
            "{twice:?}"
        );

        write(
            folder.path(),
            r#"{"steps":[]}"#,
            r#"{"cases":[{"id":"one","split":"tuning","prompt":"p","grader":{"state":[{"check":"context","mentions":"x","typo":1}]}}]}"#,
        )
        .map_err(|error| error.to_string())?;
        let unknown = read(folder.path());
        assert!(
            unknown
                .as_ref()
                .is_err_and(|error| error.contains("unknown field `typo`")),
            "{unknown:?}"
        );
        Ok(())
    }
}
