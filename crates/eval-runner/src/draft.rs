//! Drafting cases from a skill (docs/evals-plan.md, "Drafting reads SKILL.md and the invocation
//! policy").
//!
//! A read-only Claude Code run with no tools reads the skill's name, description, `SKILL.md`
//! body and invocation policy, and writes prompts that should load it (explicit, implicit and
//! contextual ones, none naming the skill; none at all for a skill only the user invokes), near
//! misses that share its words but shouldn't, and small tasks. Each task comes with the files it
//! starts from, one sentence saying what a good result does, and checks on the files it leaves.
//! The answer is tidied ([`domain::eval_drafting::tidy_drafts`]) into a draft the person edits
//! and saves, never a suite saved without review.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use domain::eval_drafting::{DraftSource, SkillInvocation, tidy_drafts};
use domain::eval_suite::{CaseFixture, RegexPattern, WorkspacePath};
use domain::eval_suite_reader::{DraftCase, DraftKind, FileCheck};
use harnesses::trial::Env;
use serde_json::Value;

use super::helper::{ClaudeHelper, HelperError};

const DRAFT_TIMEOUT: Duration = Duration::from_secs(180);

/// The most of `SKILL.md`'s body the question quotes, in characters.
const MAX_BODY_CHARS: usize = 12_000;

const SCHEMA: &str = r#"{"type":"object","properties":{"should":{"type":"array","items":{"type":"string"}},"should_not":{"type":"array","items":{"type":"string"}},"tasks":{"type":"array","items":{"type":"object","properties":{"prompt":{"type":"string"},"passes_when":{"type":"string"},"fixtures":{"type":"array","items":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]}},"checks":{"type":"array","items":{"type":"object","properties":{"kind":{"type":"string","enum":["file_exists","files_match"]},"path":{"type":"string"},"pattern":{"type":"string"}},"required":["kind"]}}},"required":["prompt","passes_when","fixtures","checks"]}}},"required":["should","should_not","tasks"]}"#;

/// Drafts cases for the skill `source` describes, tidied for review: should-load, then
/// shouldn't-load, then tasks.
///
/// # Errors
///
/// Returns why nothing was drafted: the run failed or answered without the schema.
pub fn draft_tests(
    helper: &ClaudeHelper,
    source: &DraftSource,
    env: Env<'_>,
    cancel: &AtomicBool,
) -> Result<Vec<DraftCase>, HelperError> {
    let answer = helper.ask(SCHEMA, &question(source), DRAFT_TIMEOUT, env, cancel)?;
    Ok(tidy_drafts(source, drafted(&answer)))
}

/// What Claude Code is asked.
#[must_use]
fn question(source: &DraftSource) -> String {
    let body: String = source.body.trim().chars().take(MAX_BODY_CHARS).collect();
    let should = match source.invocation {
        SkillInvocation::ModelOrUser => {
            "1. \"should\": 5 prompts that should make an agent load this skill: a mix of \
             explicit requests for what it does, implicit ones that describe the need without \
             naming the task, and contextual ones set in a realistic situation. Never name the \
             skill or its slug: it must load from the request alone."
        }
        SkillInvocation::UserOnly => {
            "1. \"should\": leave it empty. This skill loads only when the user invokes it by \
             name, so no request should load it on its own."
        }
    };
    format!(
        "Draft eval cases for an AI agent skill.\n\
         Skill name: {name} (slug: {slug})\n\
         Description: {description}\n\
         Who can load it: {invocation}\n\n\
         SKILL.md:\n<skill-md>\n{body}\n</skill-md>\n\n\
         Write prompts as a user would, one line each, all different from each other.\n\
         {should}\n\
         2. \"should_not\": 5 near misses: requests that share this skill's words or topic but \
         need something else, so it shouldn't load.\n\
         3. \"tasks\": 3 small tasks this skill should help with, each:\n\
         - \"prompt\": the request, naming any file it works on;\n\
         - \"fixtures\": the files the task starts from in an empty workspace, each a relative \
         \"path\" and its full \"content\" (keep them short; none when the task needs no file);\n\
         - \"passes_when\": one sentence saying what a good result does;\n\
         - \"checks\": checks on the files the task leaves: {{\"kind\": \"file_exists\", \
         \"path\": ...}} for a file it writes, or {{\"kind\": \"files_match\", \"pattern\": ...}} \
         with a regular expression some file it writes matches (none when it writes no file).",
        name = source.name,
        slug = source.slug,
        description = source.description,
        invocation = match source.invocation {
            SkillInvocation::ModelOrUser => "the agent, when a request fits, or the user by name",
            SkillInvocation::UserOnly => "only the user, by name",
        },
    )
}

/// The cases in a structured answer, untidied: a fixture with an unsafe path and a check
/// that isn't one (no path, an invalid pattern) are dropped.
#[must_use]
fn drafted(answer: &Value) -> Vec<DraftCase> {
    let array = |value: &Value, key: &str| -> Vec<Value> {
        value
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let text = |value: &Value, key: &str| -> Option<String> {
        value.get(key)?.as_str().map(|text| text.trim().to_owned())
    };
    let case = |prompt: String, kind| DraftCase {
        id: None,
        prompt,
        kind,
    };
    let prompts = |key: &str, kind: &DraftKind| -> Vec<DraftCase> {
        array(answer, key)
            .iter()
            .filter_map(Value::as_str)
            .map(|prompt| case(prompt.trim().to_owned(), kind.clone()))
            .collect()
    };
    let mut cases = prompts("should", &DraftKind::ShouldLoad);
    cases.extend(prompts("should_not", &DraftKind::ShouldNotLoad));
    cases.extend(array(answer, "tasks").iter().filter_map(|task| {
        let fixtures = array(task, "fixtures")
            .iter()
            .filter_map(|fixture| {
                Some(CaseFixture {
                    path: WorkspacePath::try_new(text(fixture, "path")?).ok()?,
                    content: fixture.get("content")?.as_str()?.as_bytes().to_vec(),
                })
            })
            .collect();
        let checks = array(task, "checks")
            .iter()
            .filter_map(|check| match check.get("kind")?.as_str()? {
                "file_exists" => Some(FileCheck::Exists(
                    WorkspacePath::try_new(text(check, "path")?).ok()?,
                )),
                "files_match" => Some(FileCheck::Matches(
                    RegexPattern::try_new(text(check, "pattern")?).ok()?,
                )),
                _ => None,
            })
            .collect();
        Some(case(
            text(task, "prompt")?,
            DraftKind::Task {
                passes_when: text(task, "passes_when"),
                fixtures,
                checks,
            },
        ))
    }));
    cases
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper::structured_output;

    fn source(invocation: SkillInvocation) -> DraftSource {
        DraftSource {
            name: "Haiku".to_owned(),
            slug: "haiku".to_owned(),
            description: "Writes haiku.".to_owned(),
            body: "Count 5-7-5 syllables.".to_owned(),
            invocation,
        }
    }

    fn parse_draft(output: &str) -> Option<Vec<DraftCase>> {
        structured_output(output)
            .map(|answer| tidy_drafts(&source(SkillInvocation::ModelOrUser), drafted(&answer)))
    }

    fn case(prompt: &str, kind: DraftKind) -> DraftCase {
        DraftCase {
            id: None,
            prompt: prompt.to_owned(),
            kind,
        }
    }

    #[test]
    fn a_draft_is_read_from_the_result_event_with_its_files_and_checks() {
        let answer = r#"[{"type":"result","structured_output":{"should":["Write a haiku"," ","Use the haiku skill"],"should_not":["Fix CSS","write a haiku!"],"tasks":[{"prompt":"Write poem.md from notes.md","passes_when":"poem.md holds a haiku","fixtures":[{"path":"notes.md","content":"rain\n"},{"path":"../escape","content":"x"}],"checks":[{"kind":"file_exists","path":"poem.md"},{"kind":"files_match","pattern":"(?i)rain"},{"kind":"files_match","pattern":"("},{"kind":"file_exists"}]}]}}]"#;
        let notes = CaseFixture {
            path: WorkspacePath::try_new("notes.md").unwrap_or_else(|error| panic!("{error}")),
            content: b"rain\n".to_vec(),
        };
        assert_eq!(
            parse_draft(answer),
            Some(vec![
                case("Write a haiku", DraftKind::ShouldLoad),
                case("Fix CSS", DraftKind::ShouldNotLoad),
                case(
                    "Write poem.md from notes.md",
                    DraftKind::Task {
                        passes_when: Some("poem.md holds a haiku".to_owned()),
                        fixtures: vec![notes],
                        checks: vec![
                            FileCheck::Exists(
                                WorkspacePath::try_new("poem.md")
                                    .unwrap_or_else(|error| panic!("{error}"))
                            ),
                            FileCheck::Matches(
                                RegexPattern::try_new("(?i)rain")
                                    .unwrap_or_else(|error| panic!("{error}"))
                            ),
                        ],
                    }
                ),
            ])
        );
        assert_eq!(parse_draft("Not logged in"), None);
    }

    #[test]
    fn the_question_quotes_skill_md_and_follows_the_invocation_policy() {
        let asked = question(&source(SkillInvocation::ModelOrUser));
        assert!(
            asked.contains("<skill-md>\nCount 5-7-5 syllables.\n</skill-md>"),
            "{asked}"
        );
        assert!(asked.contains("explicit requests"), "{asked}");
        assert!(asked.contains("Never name the skill"), "{asked}");
        assert!(asked.contains("near misses"), "{asked}");
        assert!(asked.contains("\"fixtures\""), "{asked}");
        let user_only = question(&source(SkillInvocation::UserOnly));
        assert!(
            user_only.contains("\"should\": leave it empty"),
            "{user_only}"
        );
        assert!(user_only.contains("only the user, by name"), "{user_only}");
    }
}
