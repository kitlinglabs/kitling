//! Comparing two copies of one Skill apart from the fields Harnesses read its invocation policy
//! from.
//!
//! Those are the entrypoint frontmatter keys each spec maps (`disable-model-invocation`,
//! `autoinvoke`, `user-invocable`) and the supplemental files' model-invocation keys (Codex's
//! `agents/openai.yaml` `policy.allow_implicit_invocation`). Kitling writes those fields from the
//! Resource's invocation policy for every Harness, so a copy differing only there holds nothing
//! of the user's own.

use std::collections::BTreeMap;

use domain::skill_frontmatter::{set_frontmatter_field, split_skill_frontmatter};

use crate::spec::registry::HarnessRegistry;

/// Whether `left` and `right` hold the same files once every Harness's invocation fields are
/// taken out.
///
/// Each is `(relative path, bytes)` of one Skill whose entrypoint is `entrypoint_path`. A
/// supplemental file left with nothing else counts as absent.
#[must_use]
pub fn same_apart_from_invocation_keys(
    entrypoint_path: &str,
    left: &[(&str, &[u8])],
    right: &[(&str, &[u8])],
) -> bool {
    let keys = InvocationKeys::registered();
    keys.neutral(entrypoint_path, left) == keys.neutral(entrypoint_path, right)
}

/// Whether `key` is an entrypoint frontmatter key some Harness reads its invocation policy from.
pub(crate) fn is_invocation_frontmatter_key(key: &str) -> bool {
    InvocationKeys::registered()
        .frontmatter
        .iter()
        .any(|known| known == key)
}

struct InvocationKeys {
    frontmatter: Vec<String>,
    /// Supplemental path to its model-invocation key (`section.leaf`).
    supplemental: BTreeMap<String, String>,
}

impl InvocationKeys {
    fn registered() -> Self {
        let mut frontmatter = Vec::new();
        let mut supplemental = BTreeMap::new();
        for spec in HarnessRegistry::current().specs() {
            let invocation = &spec.invocation;
            frontmatter.extend(invocation.model.iter().map(|field| field.key.clone()));
            frontmatter.extend(
                [&invocation.user, &invocation.command_skill_user]
                    .into_iter()
                    .flatten()
                    .map(|field| field.key.clone()),
            );
            for file in spec.skill.iter().flat_map(|skill| &skill.supplemental) {
                if let Some(key) = &file.model_invocation_key {
                    supplemental.insert(file.path.clone(), key.clone());
                }
            }
        }
        frontmatter.sort();
        frontmatter.dedup();
        Self {
            frontmatter,
            supplemental,
        }
    }

    /// Each file without its invocation fields, keyed by path; whitespace around the
    /// entrypoint's body is not content.
    fn neutral(&self, entrypoint_path: &str, files: &[(&str, &[u8])]) -> BTreeMap<String, Vec<u8>> {
        files
            .iter()
            .filter_map(|&(path, content)| {
                let neutral = if path == entrypoint_path {
                    self.neutral_entrypoint(content)
                } else if let Some(key) = self.supplemental.get(path) {
                    without_section_key(content, key)?
                } else {
                    content.to_vec()
                };
                Some((path.to_owned(), neutral))
            })
            .collect()
    }

    fn neutral_entrypoint(&self, content: &[u8]) -> Vec<u8> {
        let Ok(text) = std::str::from_utf8(content) else {
            return content.to_vec();
        };
        let Some((mut header, body)) = split_skill_frontmatter(text) else {
            return text.trim().as_bytes().to_vec();
        };
        for key in &self.frontmatter {
            set_frontmatter_field(&mut header, key, None);
        }
        format!("{}\n---\n{}", header.join("\n"), body.trim()).into_bytes()
    }
}

/// Line-oriented YAML `content` without `section.leaf` (and without its section once that holds
/// nothing else); `None` when nothing but blank lines is left.
fn without_section_key(content: &[u8], key: &str) -> Option<Vec<u8>> {
    let Ok(text) = std::str::from_utf8(content) else {
        return Some(content.to_vec());
    };
    let (section, leaf) = key.split_once('.').unwrap_or(("", key));
    let header = format!("{section}:");
    let field = format!("{leaf}:");
    let mut kept = Vec::<&str>::new();
    let mut in_section = false;
    let mut section_start = None;
    for line in text.lines() {
        let top_level = !line.is_empty() && !line.starts_with([' ', '\t']);
        if top_level {
            in_section = !section.is_empty() && line.trim_end() == header;
            if in_section {
                section_start = Some(kept.len());
            }
        }
        let is_key = if section.is_empty() {
            top_level && line.starts_with(&field)
        } else {
            in_section && !top_level && line.trim_start().starts_with(&field)
        };
        if !is_key {
            kept.push(line);
        }
    }
    // A section left with nothing but blank lines and comments goes with its key.
    if let Some(start) = section_start {
        let end = kept[start + 1..]
            .iter()
            .position(|line| !line.is_empty() && !line.starts_with([' ', '\t']))
            .map_or(kept.len(), |offset| start + 1 + offset);
        if kept[start + 1..end]
            .iter()
            .all(|line| line.trim().is_empty() || line.trim_start().starts_with('#'))
        {
            kept.drain(start..end);
        }
    }
    let neutral = kept.join("\n");
    let neutral = neutral.trim();
    (!neutral.is_empty()).then(|| neutral.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::same_apart_from_invocation_keys;

    const SKILL: &[u8] = b"---\nname: review\ndescription: Review\n---\n\n# Review\n";

    #[test]
    fn invocation_frontmatter_keys_and_whitespace_are_not_content() {
        let denied = b"---\nname: review\ndescription: Review\ndisable-model-invocation: true\nautoinvoke: false\n---\n\n# Review";
        assert!(same_apart_from_invocation_keys(
            "SKILL.md",
            &[("SKILL.md", SKILL)],
            &[("SKILL.md", denied)],
        ));
        let edited = b"---\nname: review\ndescription: Review\n---\n\n# My review\n";
        assert!(!same_apart_from_invocation_keys(
            "SKILL.md",
            &[("SKILL.md", SKILL)],
            &[("SKILL.md", edited)],
        ));
        let described = b"---\nname: review\ndescription: Mine\n---\n\n# Review\n";
        assert!(!same_apart_from_invocation_keys(
            "SKILL.md",
            &[("SKILL.md", SKILL)],
            &[("SKILL.md", described)],
        ));
        assert!(same_apart_from_invocation_keys(
            "fix.md",
            &[("fix.md", b"Fix it.\n")],
            &[("fix.md", b"\nFix it.")],
        ));
    }

    #[test]
    fn a_policy_only_openai_yaml_counts_as_absent_and_other_keys_count() {
        let policy: &[u8] = b"policy:\n  allow_implicit_invocation: false\n";
        assert!(same_apart_from_invocation_keys(
            "SKILL.md",
            &[("SKILL.md", SKILL)],
            &[("SKILL.md", SKILL), ("agents/openai.yaml", policy)],
        ));
        let with_dependencies: &[u8] =
            b"policy:\n  allow_implicit_invocation: true\ndependencies:\n  tools: []\n";
        let dependencies: &[u8] = b"dependencies:\n  tools: []\n";
        assert!(same_apart_from_invocation_keys(
            "SKILL.md",
            &[("SKILL.md", SKILL), ("agents/openai.yaml", dependencies)],
            &[
                ("SKILL.md", SKILL),
                ("agents/openai.yaml", with_dependencies)
            ],
        ));
        assert!(!same_apart_from_invocation_keys(
            "SKILL.md",
            &[("SKILL.md", SKILL)],
            &[
                ("SKILL.md", SKILL),
                ("agents/openai.yaml", with_dependencies)
            ],
        ));
    }
}
