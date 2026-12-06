//! An MCP eval suite folder: `library.json`, the seeded Library every trial starts from, and
//! `cases.json`, the cases and their graders.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use domain::eval_suite::{CaseId, CaseSplit};
use domain::resource::ResourceKind;
use serde::Deserialize;
use serde_json::Value;

pub const LIBRARY_FILE: &str = "library.json";
pub const CASES_FILE: &str = "cases.json";
pub const HOME_PLACEHOLDER: &str = "{home}";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Seed {
    pub steps: Vec<SeedStep>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SeedStep {
    #[serde(default)]
    pub folders: Vec<String>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub adopt: bool,
    #[serde(default)]
    pub requests: Vec<Value>,
    #[serde(default)]
    pub uninstall: Vec<SeedUninstall>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SeedUninstall {
    pub kind: ResourceKind,
    pub selector: String,
    pub harness: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpCase {
    pub id: CaseId,
    pub split: CaseSplit,
    pub prompt: String,
    pub grader: McpGrader,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum McpGrader {
    Answer(String),
    State(Vec<StateCheck>),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "check", rename_all = "kebab-case", deny_unknown_fields)]
pub enum StateCheck {
    Resource {
        kind: ResourceKind,
        selector: String,
        #[serde(default)]
        contains: Vec<String>,
        #[serde(default)]
        occurs: Vec<Occurrence>,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        installed: Vec<String>,
    },
    Context {
        mentions: String,
        #[serde(default)]
        in_project: bool,
    },
}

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpSuite {
    pub seed: Seed,
    pub cases: Vec<McpCase>,
}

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
