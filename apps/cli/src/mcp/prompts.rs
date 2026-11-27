//! Kitling's own MCP prompts: `save-context` and `save-prompt`.
//!
//! Each returns instructions for the agent in the session rather than Library text: what to
//! write, how short to keep it, and which tool saves it under the user's agent write policy.

use runtime::preferences::AgentWritePolicy;
use serde_json::{Value, json};
use std::fmt::Write as _;

/// The MCP prompt that saves what made this session work as a Context.
pub const SAVE_CONTEXT: &str = "save-context";

/// The MCP prompt that saves the user's best request in this session as a Prompt.
pub const SAVE_PROMPT: &str = "save-prompt";

/// The built-in prompts as `prompts/list` entries.
pub fn listed() -> [Value; 2] {
    [
        json!({
            "name": SAVE_CONTEXT,
            "title": "Save context",
            "description": "Save what made this session work as a Kitling Context, to load into a later session",
            "arguments": [{
                "name": "context",
                "description": "Slug of an existing Context to update instead of creating one",
                "required": false
            }]
        }),
        json!({
            "name": SAVE_PROMPT,
            "title": "Save prompt",
            "description": "Save your most effective request in this session as a reusable Kitling Prompt"
        }),
    ]
}

/// A Context `save-context` updates: its address, etag, notes, and files.
pub struct CurrentContext {
    pub slug: String,
    pub title: String,
    pub etag: String,
    /// `(path, body)` of each note.
    pub notes: Vec<(String, String)>,
    pub files: Vec<String>,
}

/// The message refusing a save while agents may only read.
fn read_only() -> String {
    "Tell the user: Kitling can't save this because agents may only read their Library. They \
     can turn on Agents can change skills in Kitling under Settings > Agent access, then run this \
     again."
        .to_owned()
}

const CONTEXT_GUIDE: &str = "\
Save what made this session work as a Kitling Context, so a later session can start from it.

Write for a reader who has none of this conversation. Keep it short: leave out anything that \
would not change what the next session does, and prefer a few sharp lines to a long summary.

Notes, each a Markdown document:
- brief.md: what this work is, its goal, and what done looks like.
- rules.md: decisions made and constraints found, one line each, with the reason when it matters.
- avoid.md: approaches that were tried and failed, and why.
- examples.md: the best outputs of this session, verbatim, when later work should match them \
(writing, replies, plans). Leave it out for code.
Skip any note that would be empty.

Files: the project files that mattered most (at most 10), as paths relative to the project \
folder. They are read fresh whenever the Context is loaded, so do not copy them into notes. \
Files need a Kitling project: pass `project` with the folder this work happened in. If Kitling \
has no project there, save notes only and mention that registering the folder as a project \
lets the Context include files.";

/// The `save-context` instructions under `policy`, updating `current` when given.
pub fn save_context(policy: AgentWritePolicy, current: Option<&CurrentContext>) -> String {
    let after = match policy {
        AgentWritePolicy::Off => return read_only(),
        AgentWritePolicy::On => {
            "Then tell the user it was saved and that `/mcp__kitling__ctx-<slug>` loads it, \
             using the slug in the response."
        }
    };
    let mut message = format!("{CONTEXT_GUIDE}\n\n");
    match current {
        None => {
            let _ = write!(
                message,
                "Save it with one save call with `kind` \"context\": a short `title`, a one-line \
                 `description`, `notes` as [{{\"path\", \"body\"}}], and `files`. {after}"
            );
        }
        Some(current) => {
            let _ = write!(
                message,
                "This updates the existing Context \"{}\". Edit it rather than appending: merge \
                 what this session learned, replace what is now wrong, and remove what no longer \
                 matters. Keep the user's own wording where it still holds.\n\n\
                 Save it with one save call with `kind` \"context\", `slug_or_id` \"{}\" and \
                 `if_match` \"{}\": \
                 `notes` with the full new body of each note that changes, `remove_notes` for \
                 notes to drop, and `files` and `remove_files` for file changes. Leave out \
                 what stays the same. {after}\n\nThe Context now:\n",
                current.title, current.slug, current.etag
            );
            for (path, body) in &current.notes {
                let _ = write!(message, "\n## {path}\n\n{}\n", body.trim_end());
            }
            if !current.files.is_empty() {
                message.push_str("\nFiles:\n");
                for file in &current.files {
                    let _ = writeln!(message, "- {file}");
                }
            }
        }
    }
    message
}

/// The `save-prompt` instructions under `policy`.
pub fn save_prompt(policy: AgentWritePolicy) -> String {
    let (save, after) = match policy {
        AgentWritePolicy::Off => return read_only(),
        AgentWritePolicy::On => (
            "Save it with save and `kind` \"prompt\"; for a near duplicate, change that one \
             instead: save with its `slug_or_id` and the `if_match` etag get returns",
            "Then tell the user it was saved and that `/mcp__kitling__<slug>` runs it, using the \
             slug in the response.",
        ),
    };
    format!(
        "Save the most effective request I made in this session as a reusable Kitling Prompt.\n\n\
         Keep my wording where it worked. Remove one-off details such as this file, this branch, \
         or today's date, so it applies to the next similar task. Give it a short `name` and a \
         one-line `description` of when to use it.\n\n\
         First check search with `kinds` [\"prompt\"] for a Prompt that already does this. \
         {save}. {after}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_names_the_tool_the_policy_allows() {
        let allowed = save_context(AgentWritePolicy::On, None);
        assert!(
            allowed.contains("one save call with `kind` \"context\""),
            "{allowed}"
        );
        assert!(!allowed.contains("Review"));
        for refused in [
            save_context(AgentWritePolicy::Off, None),
            save_prompt(AgentWritePolicy::Off),
        ] {
            assert!(refused.contains("Agents can change skills"));
            assert!(!refused.contains("save call"), "{refused}");
        }
        let prompt = save_prompt(AgentWritePolicy::On);
        assert!(prompt.contains("save and `kind` \"prompt\""), "{prompt}");
        assert!(
            prompt.contains("search with `kinds` [\"prompt\"]"),
            "{prompt}"
        );
        for old in [
            "prompt_create",
            "prompt_update",
            "prompt_search",
            "prompt_get",
        ] {
            assert!(!prompt.contains(old), "{prompt}");
        }
    }

    #[test]
    fn updating_a_context_includes_its_notes_and_etag() {
        let current = CurrentContext {
            slug: "prompts-work".into(),
            title: "Prompts work".into(),
            etag: "2026-10-07T00:00:00.000Z".into(),
            notes: vec![("rules.md".into(), "- Slugs stay\n".into())],
            files: vec!["src/lib.rs".into()],
        };
        let message = save_context(AgentWritePolicy::On, Some(&current));
        assert!(
            message.contains("`slug_or_id` \"prompts-work\""),
            "{message}"
        );
        assert!(message.contains("`if_match` \"2026-10-07T00:00:00.000Z\""));
        assert!(message.contains("## rules.md\n\n- Slugs stay\n"));
        assert!(message.contains("- src/lib.rs"));
    }
}
