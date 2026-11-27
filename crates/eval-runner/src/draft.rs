//! Drafting tests from a skill's description (docs/evals-plan.md, the Add tests sheet).
//!
//! A read-only Claude Code run with no tools writes about five prompts that should use the
//! skill, five near misses that share its words but shouldn't, and three tasks with what each
//! should achieve. The result is a draft the person edits and saves, never a suite saved
//! without review.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use harnesses::trial::Env;
use serde_json::Value;

use super::helper::{ClaudeHelper, HelperError};

const DRAFT_TIMEOUT: Duration = Duration::from_secs(180);

const SCHEMA: &str = r#"{"type":"object","properties":{"should":{"type":"array","items":{"type":"string"}},"should_not":{"type":"array","items":{"type":"string"}},"tasks":{"type":"array","items":{"type":"object","properties":{"prompt":{"type":"string"},"passes_when":{"type":"string"}},"required":["prompt","passes_when"]}}},"required":["should","should_not","tasks"]}"#;

/// Drafted tests.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DraftedTests {
    pub should: Vec<String>,
    pub should_not: Vec<String>,
    pub tasks: Vec<DraftedTask>,
}

/// A drafted task and what a good result achieves.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DraftedTask {
    pub prompt: String,
    pub passes_when: String,
}

/// Drafts tests for the skill `name` described by `description`.
///
/// # Errors
///
/// Returns why nothing was drafted: the run failed or answered without the schema.
pub fn draft_tests(
    helper: &ClaudeHelper,
    name: &str,
    description: &str,
    env: Env<'_>,
    cancel: &AtomicBool,
) -> Result<DraftedTests, HelperError> {
    let prompt = format!(
        "Draft tests for an AI agent skill. Skill name: {name}. Description: {description}\n\n\
         Write 5 realistic user prompts that should make an agent use this skill, 5 near misses \
         that share its words but shouldn't use it, and 3 small tasks, each with one sentence \
         saying what a good result achieves. Write prompts as a user would, one line each."
    );
    let answer = helper.ask(SCHEMA, &prompt, DRAFT_TIMEOUT, env, cancel)?;
    Ok(drafted(&answer))
}

/// The drafted tests in a structured answer.
#[must_use]
fn drafted(answer: &Value) -> DraftedTests {
    let strings = |key: &str| -> Vec<String> {
        answer
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
            .collect()
    };
    DraftedTests {
        should: strings("should"),
        should_not: strings("should_not"),
        tasks: answer
            .get("tasks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|task| {
                Some(DraftedTask {
                    prompt: task.get("prompt")?.as_str()?.trim().to_owned(),
                    passes_when: task.get("passes_when")?.as_str()?.trim().to_owned(),
                })
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper::structured_output;

    fn parse_draft(output: &str) -> Option<DraftedTests> {
        structured_output(output).map(|answer| drafted(&answer))
    }

    #[test]
    fn a_draft_is_read_from_the_result_event() {
        let answer = r#"[{"type":"result","structured_output":{"should":["Write a haiku"," "],"should_not":["Fix CSS"],"tasks":[{"prompt":"Write poem.md","passes_when":"poem.md holds a haiku"}]}}]"#;
        assert_eq!(
            parse_draft(answer),
            Some(DraftedTests {
                should: vec!["Write a haiku".to_owned()],
                should_not: vec!["Fix CSS".to_owned()],
                tasks: vec![DraftedTask {
                    prompt: "Write poem.md".to_owned(),
                    passes_when: "poem.md holds a haiku".to_owned()
                }],
            })
        );
        assert_eq!(parse_draft("Not logged in"), None);
    }
}
