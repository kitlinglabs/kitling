//! What drafting an eval reads of a skill, and the rules a draft is held to before the person
//! sees it (docs/evals-plan.md, "Drafting reads SKILL.md and the invocation policy").
//!
//! A draft is read from the whole skill: its name, description, `SKILL.md` body and invocation
//! policy ([`DraftSource`]). Whatever the drafting model answers, [`tidy_drafts`] keeps only
//! cases worth reviewing: no empty or duplicate prompt, no should-load prompt for a skill only
//! the user can invoke, and no should-load prompt that names the skill (it would load because
//! it was named, which says nothing about its description).

use std::collections::BTreeSet;

use crate::eval_suite_reader::{DraftCase, DraftKind};
use crate::resource::{InvocationPolicy, ResourceFields};
use crate::revision::RevisionContent;
use crate::skill_frontmatter::{decode_yaml_scalar, skill_body, split_skill_frontmatter};

/// Who can make a skill load.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkillInvocation {
    /// The model loads it when a request fits its description, and the user can invoke it.
    ModelOrUser,
    /// Only the user invokes it, by name; the model never loads it on its own.
    UserOnly,
}

/// The skill a draft is written for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DraftSource {
    /// Its display name.
    pub name: String,
    /// Its slug, the name a harness knows it by.
    pub slug: String,
    pub description: String,
    /// `SKILL.md` after its frontmatter.
    pub body: String,
    pub invocation: SkillInvocation,
}

impl SkillInvocation {
    /// Who `policy` lets load the skill.
    #[must_use]
    pub const fn of(policy: &InvocationPolicy) -> Self {
        if policy.allow_model_invocation {
            Self::ModelOrUser
        } else {
            Self::UserOnly
        }
    }
}

impl DraftSource {
    /// What `resource` gives a draft.
    #[must_use]
    pub fn of(resource: &ResourceFields) -> Self {
        Self {
            name: resource.name.clone(),
            slug: resource.slug.as_str().to_owned(),
            description: resource.description.clone(),
            body: skill_body(&resource.entrypoint_content),
            invocation: SkillInvocation::of(&resource.invocation_policy),
        }
    }

    /// What a skill's revision `content` gives a draft, with `entrypoint`, the text of its
    /// `SKILL.md`. The slug is the frontmatter's `name`, which a saved skill always writes;
    /// without one, the name in lowercase words joined by `-`.
    #[must_use]
    pub fn of_revision(content: &RevisionContent, entrypoint: &str) -> Self {
        let slug = split_skill_frontmatter(entrypoint)
            .and_then(|(header, _)| {
                header.iter().find_map(|line| {
                    let value = line.strip_prefix("name:")?.trim();
                    (!value.is_empty()).then(|| decode_yaml_scalar(value))
                })
            })
            .unwrap_or_else(|| normalised(&content.name).replace(' ', "-"));
        Self {
            name: content.name.clone(),
            slug,
            description: content.description.clone(),
            body: skill_body(entrypoint),
            invocation: SkillInvocation::of(&content.invocation_policy),
        }
    }

    /// Whether `prompt` names the skill: its slug as written (`commit-message`, `/commit-message`)
    /// or its name or slug followed by "skill" ("the commit message skill").
    #[must_use]
    pub fn is_named_in(&self, prompt: &str) -> bool {
        let lower = prompt.to_lowercase();
        let slug = self.slug.to_lowercase();
        let slug_as_written = (slug.contains(['-', '_'])
            || lower.contains(&format!("/{slug}"))
            || lower.contains(&format!("${slug}")))
            && lower
                .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
                .any(|word| word == slug);
        let words = format!(" {} ", normalised(prompt));
        let named_skill = [normalised(&self.name), normalised(&self.slug)]
            .iter()
            .filter(|name| !name.is_empty())
            .any(|name| words.contains(&format!(" {name} skill ")));
        slug_as_written || named_skill
    }
}

/// `text` lowercased, with every run of characters other than letters and digits one space:
/// what two prompts are compared by.
#[must_use]
pub fn normalised(text: &str) -> String {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `drafts` as the person reviews them.
///
/// Prompts and Passes when are trimmed, then empty prompts drop, as do every prompt that
/// repeats an earlier one (compared [`normalised`]), should-load prompts for a skill only the
/// user invokes, and should-load prompts that name the skill. A task's empty Passes when
/// becomes none, for the person to write; its fixtures keep the first file of each path.
#[must_use]
pub fn tidy_drafts(source: &DraftSource, drafts: Vec<DraftCase>) -> Vec<DraftCase> {
    let mut seen = BTreeSet::new();
    drafts
        .into_iter()
        .filter_map(|draft| {
            let prompt = draft.prompt.trim().to_owned();
            let key = normalised(&prompt);
            if key.is_empty() || !seen.insert(key) {
                return None;
            }
            let kind = match draft.kind {
                DraftKind::ShouldLoad
                    if source.invocation == SkillInvocation::UserOnly
                        || source.is_named_in(&prompt) =>
                {
                    return None;
                }
                DraftKind::Task {
                    passes_when,
                    fixtures,
                    checks,
                } => {
                    let mut paths = BTreeSet::new();
                    DraftKind::Task {
                        passes_when: passes_when
                            .map(|sentence| sentence.trim().to_owned())
                            .filter(|sentence| !sentence.is_empty()),
                        fixtures: fixtures
                            .into_iter()
                            .filter(|fixture| paths.insert(fixture.path.as_str().to_owned()))
                            .collect(),
                        checks,
                    }
                }
                kind => kind,
            };
            Some(DraftCase {
                id: draft.id,
                prompt,
                kind,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval_suite::{CaseFixture, WorkspacePath};

    fn source(invocation: SkillInvocation) -> DraftSource {
        DraftSource {
            name: "Commit Message".to_owned(),
            slug: "commit-message".to_owned(),
            description: "Writes commit messages.".to_owned(),
            body: "Use the conventional commits format.".to_owned(),
            invocation,
        }
    }

    fn case(prompt: &str, kind: DraftKind) -> DraftCase {
        DraftCase {
            id: None,
            prompt: prompt.to_owned(),
            kind,
        }
    }

    fn fixture(path: &str, content: &str) -> CaseFixture {
        CaseFixture {
            path: WorkspacePath::try_new(path).unwrap_or_else(|error| panic!("{error}")),
            content: content.as_bytes().to_vec(),
        }
    }

    #[test]
    fn a_prompt_names_the_skill_by_its_slug_or_as_a_skill() {
        let source = source(SkillInvocation::ModelOrUser);
        for named in [
            "Use commit-message on my staged files",
            "/commit-message please",
            "Run the Commit Message skill on this diff",
            "can the commit-message skill help?",
        ] {
            assert!(source.is_named_in(named), "{named}");
        }
        for unnamed in [
            "Write a commit message for my staged changes",
            "What's a good message for this commit?",
            "commit-messages are hard",
        ] {
            assert!(!source.is_named_in(unnamed), "{unnamed}");
        }
        let one_word = DraftSource {
            slug: "haiku".to_owned(),
            name: "Haiku".to_owned(),
            ..source
        };
        assert!(!one_word.is_named_in("Write a haiku about rain"));
        assert!(one_word.is_named_in("Use /haiku for this"));
        assert!(one_word.is_named_in("Use the haiku skill"));
    }

    #[test]
    fn a_draft_drops_duplicates_named_and_empty_prompts_and_keeps_the_rest_in_order() {
        let drafts = vec![
            case(
                "  Write a commit message for my staged changes ",
                DraftKind::ShouldLoad,
            ),
            case(
                "write a commit message, for my staged changes!",
                DraftKind::ShouldNotLoad,
            ),
            case("Use commit-message here", DraftKind::ShouldLoad),
            case("   ", DraftKind::ShouldLoad),
            case("Explain this git log", DraftKind::ShouldNotLoad),
            case(
                "Mention commit-message in the README",
                DraftKind::ShouldNotLoad,
            ),
            case(
                "Write the message for changes.patch",
                DraftKind::Task {
                    passes_when: Some("  ".to_owned()),
                    fixtures: vec![
                        fixture("changes.patch", "diff a"),
                        fixture("changes.patch", "diff b"),
                    ],
                    checks: Vec::new(),
                },
            ),
        ];
        assert_eq!(
            tidy_drafts(&source(SkillInvocation::ModelOrUser), drafts),
            [
                case(
                    "Write a commit message for my staged changes",
                    DraftKind::ShouldLoad
                ),
                case("Explain this git log", DraftKind::ShouldNotLoad),
                case(
                    "Mention commit-message in the README",
                    DraftKind::ShouldNotLoad
                ),
                case(
                    "Write the message for changes.patch",
                    DraftKind::Task {
                        passes_when: None,
                        fixtures: vec![fixture("changes.patch", "diff a")],
                        checks: Vec::new(),
                    },
                ),
            ]
        );
    }

    #[test]
    fn a_skill_only_the_user_invokes_gets_no_should_load_cases() {
        let drafts = vec![
            case("Write a commit message for this", DraftKind::ShouldLoad),
            case("Explain this git log", DraftKind::ShouldNotLoad),
            case(
                "Write the message",
                DraftKind::judged(Some("It has a type.".to_owned())),
            ),
        ];
        assert_eq!(
            tidy_drafts(&source(SkillInvocation::UserOnly), drafts),
            [
                case("Explain this git log", DraftKind::ShouldNotLoad),
                case(
                    "Write the message",
                    DraftKind::judged(Some("It has a type.".to_owned()))
                ),
            ]
        );
    }
}
