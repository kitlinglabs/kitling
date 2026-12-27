//! Copy for the sheet that reviews and syncs a Project's files to the user's other harnesses.

use crate::presenters::join_names;
use crate::routes::discover::discover_presenters::harness_names;
use crate::routes::discover::install::install_sheet_presenters::permission_sentence;
use domain::trust::visible_text;
use engine::project_trust::ProjectTrustSummary;

/// Fallback body line when the summary names no specific source or destination folders.
pub(crate) const TRUST_PROJECT_LEAD: &str = "Your other AI harnesses stay in sync with these \
     files. Committed files stay untouched.";
pub(crate) const TRUST_PROJECT_NOT_NOW: &str = "Not now";
pub(crate) const TRUST_PROJECT_NOT_NOW_TOOLTIP: &str = "Nothing is synced";
pub(crate) const TRUST_PROJECT_CONFIRM: &str = "Allow and sync";
pub(crate) const TRUST_PROJECT_BUSY: &str = "Syncing";
pub(crate) const TRUST_PROJECT_CONFIRM_TOOLTIP: &str = "Allow and sync to your other AI harnesses";
pub(crate) const TRUST_PROJECT_RETRY: &str = "Try again";
const MAX_SCRIPT_LINES: usize = 20;
pub(crate) const TRUST_PROJECT_HONESTY: &str = "Flags are hints. Read what you install.";

pub(crate) fn trust_project_title(name: &str) -> String {
    format!("Review and sync {}", visible_text(name))
}

pub(crate) fn trust_project_lead(summary: &ProjectTrustSummary) -> String {
    let sources = folder_list(&summary.source_folders);
    let targets = folder_list(&summary.target_folders);
    let harnesses = harness_names(&summary.target_harnesses);
    match (sources.as_deref(), harnesses.is_empty(), targets.as_deref()) {
        (Some(sources), false, Some(targets)) => format!(
            "Found in {sources}. Kitling will sync to {harnesses} in {targets} (kept out of git). Committed files stay untouched."
        ),
        (None, false, Some(targets)) => format!(
            "Kitling will sync to {harnesses} in {targets} (kept out of git). Committed files stay untouched."
        ),
        (Some(sources), false, None) => format!(
            "Found in {sources}. Kitling will sync to {harnesses} (kept out of git). Committed files stay untouched."
        ),
        (Some(sources), true, _) if summary.covered_by_source => format!(
            "Found in {sources}. Your active AI harnesses already read these files, so no extra folders will be added. Committed files stay untouched."
        ),
        (Some(sources), true, _) => format!(
            "Found in {sources}. Your other AI harnesses will stay in sync with these files. Committed files stay untouched."
        ),
        (None, false, None) => format!(
            "Kitling will sync to {harnesses} (kept out of git). Committed files stay untouched."
        ),
        (None, true, _) => TRUST_PROJECT_LEAD.to_owned(),
    }
}

fn folder_list(folders: &[String]) -> Option<String> {
    let clean = folders
        .iter()
        .map(|folder| visible_text(folder))
        .collect::<Vec<_>>();
    (!clean.is_empty()).then(|| join_names(&clean))
}

pub(crate) fn trust_project_loading(name: &str) -> String {
    format!("Looking at {}", visible_text(name))
}

pub(crate) fn trust_project_read_error(name: &str) -> String {
    format!("Couldn't read {}", visible_text(name))
}

pub(crate) const fn trust_project_details_label(open: bool) -> &'static str {
    if open { "Hide details" } else { "Show details" }
}

pub(crate) const TRUST_PROJECT_FAILED: &str = "Couldn't sync. Nothing changed.";
/// Shown after a grant was refused because the files changed since they were shown.
pub(crate) const TRUST_PROJECT_FILES_CHANGED: &str = "Files changed. Review again.";
/// Why Trust is unavailable while some files cannot be read.
pub(crate) const TRUST_PROJECT_UNREADABLE_TOOLTIP: &str = "Can't sync while files are unreadable";

pub(crate) fn trust_project_unreadable(summary: &ProjectTrustSummary) -> Option<String> {
    (summary.unreadable > 0)
        .then(|| count(summary.unreadable, "item unreadable", "items unreadable"))
}

pub(crate) fn trust_project_counts(summary: &ProjectTrustSummary) -> String {
    let mut parts = Vec::new();
    for (value, one, many) in [
        (summary.skills, "skill", "skills"),
        (summary.agents, "agent", "agents"),
        (summary.commands, "command", "commands"),
        (summary.instructions, "instruction", "instructions"),
    ] {
        if value > 0 {
            parts.push(count(value, one, many));
        }
    }
    if summary.trusted {
        if summary.new_scripts > 0 {
            parts.push(format!(
                "⚑ {}",
                count(summary.new_scripts, "new script", "new scripts")
            ));
        }
    } else if !summary.scripts.is_empty() {
        parts.push(format!(
            "⚑ {}",
            count(summary.scripts.len(), "script", "scripts")
        ));
    }
    if summary.capability_fields > 0 {
        parts.push(format!(
            "⚑ {}",
            count(summary.capability_fields, "permission", "permissions")
        ));
    }
    parts.join(", ")
}

pub(crate) fn trust_project_script_lines(summary: &ProjectTrustSummary) -> Vec<String> {
    let mut lines = summary
        .script_labels
        .iter()
        .take(MAX_SCRIPT_LINES)
        .map(|label| visible_text(label))
        .collect::<Vec<_>>();
    let more = summary.script_labels.len().saturating_sub(MAX_SCRIPT_LINES);
    if more > 0 {
        lines.push(format!("and {more} more"));
    }
    lines
}

pub(crate) fn trust_project_permission_lines(summary: &ProjectTrustSummary) -> Vec<String> {
    let mut lines = summary
        .permissions
        .iter()
        .take(MAX_SCRIPT_LINES)
        .map(|permission| {
            format!(
                "{}: {}",
                visible_text(&permission.resource_slug),
                permission_sentence(&permission.ask)
            )
        })
        .collect::<Vec<_>>();
    let more = summary.permissions.len().saturating_sub(MAX_SCRIPT_LINES);
    if more > 0 {
        lines.push(format!("and {more} more"));
    }
    lines
}

fn count(value: usize, one: &str, many: &str) -> String {
    if value == 1 {
        format!("1 {one}")
    } else {
        format!("{value} {many}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::library::ReviewedFile;

    fn summary() -> ProjectTrustSummary {
        ProjectTrustSummary {
            project_id: "project".into(),
            project_name: "comfy-app".into(),
            skills: 4,
            agents: 1,
            scripts: vec![
                ReviewedFile {
                    resource_id: "a".into(),
                    path: "scripts/a.sh".into(),
                    digest: "1".into(),
                    executable: true,
                },
                ReviewedFile {
                    resource_id: "b".into(),
                    path: "scripts/b.sh".into(),
                    digest: "2".into(),
                    executable: true,
                },
            ],
            new_scripts: 2,
            ..ProjectTrustSummary::default()
        }
    }

    #[test]
    fn counts_match_the_design_copy() {
        assert_eq!(
            trust_project_counts(&summary()),
            "4 skills, 1 agent, ⚑ 2 scripts"
        );
        let trusted = ProjectTrustSummary {
            trusted: true,
            new_scripts: 1,
            ..summary()
        };
        assert_eq!(
            trust_project_counts(&trusted),
            "4 skills, 1 agent, ⚑ 1 new script"
        );
        let permissions = ProjectTrustSummary {
            capability_fields: 1,
            scripts: Vec::new(),
            ..summary()
        };
        assert_eq!(
            trust_project_counts(&permissions),
            "4 skills, 1 agent, ⚑ 1 permission"
        );
        assert_eq!(
            trust_project_title("comfy-app"),
            "Review and sync comfy-app"
        );
        assert_eq!(trust_project_loading("comfy-app"), "Looking at comfy-app");
        assert_eq!(trust_project_unreadable(&summary()), None);
        assert_eq!(
            trust_project_unreadable(&ProjectTrustSummary {
                unreadable: 3,
                ..summary()
            })
            .as_deref(),
            Some("3 items unreadable")
        );
    }

    #[test]
    fn untrusted_text_is_shown_visibly_and_capped() {
        assert_eq!(
            trust_project_title("evil\u{202E}gpj.sh"),
            "Review and sync evil⟦U+202E⟧gpj.sh"
        );
        assert_eq!(visible_text("a\u{200B}b\u{7}"), "a⟦U+200B⟧b⟦U+0007⟧");
        let many = ProjectTrustSummary {
            script_labels: (0..25).map(|index| format!("deploy/s{index}.sh")).collect(),
            ..summary()
        };
        let lines = trust_project_script_lines(&many);
        assert_eq!(lines.len(), 21);
        assert_eq!(lines[0], "deploy/s0.sh");
        assert_eq!(lines[20], "and 5 more");
        assert_eq!(trust_project_details_label(false), "Show details");
        assert_eq!(trust_project_details_label(true), "Hide details");
    }

    #[test]
    fn copy_never_calls_files_safe() {
        for text in [
            TRUST_PROJECT_LEAD,
            TRUST_PROJECT_NOT_NOW_TOOLTIP,
            TRUST_PROJECT_HONESTY,
            TRUST_PROJECT_FAILED,
        ] {
            let lower = text.to_lowercase();
            for word in ["safe", "verified", "no issues"] {
                assert!(!lower.contains(word), "{text}");
            }
        }
    }

    #[test]
    fn lead_names_source_destination_harnesses_and_folders() {
        let mut sync = summary();
        sync.source_folders = vec![".claude/skills".into()];
        sync.target_harnesses = vec![
            domain::harness::HarnessId::Codex,
            domain::harness::HarnessId::Pi,
        ];
        sync.target_folders = vec![".agents/skills".into()];
        assert_eq!(
            trust_project_lead(&sync),
            "Found in .claude/skills. Kitling will sync to Codex and Pi in .agents/skills (kept out of git). Committed files stay untouched."
        );

        sync.target_folders = vec![
            ".agents/skills".into(),
            ".pi/skills".into(),
            ".codex/agents".into(),
        ];
        assert_eq!(
            trust_project_lead(&sync),
            "Found in .claude/skills. Kitling will sync to Codex and Pi in .agents/skills, .pi/skills and .codex/agents (kept out of git). Committed files stay untouched."
        );

        let mut already_read = summary();
        already_read.source_folders = vec![".claude/skills".into()];
        already_read.covered_by_source = true;
        assert_eq!(
            trust_project_lead(&already_read),
            "Found in .claude/skills. Your active AI harnesses already read these files, so no extra folders will be added. Committed files stay untouched."
        );

        let mut no_other_harness = summary();
        no_other_harness.source_folders = vec![".claude/skills".into()];
        assert_eq!(
            trust_project_lead(&no_other_harness),
            "Found in .claude/skills. Your other AI harnesses will stay in sync with these files. Committed files stay untouched."
        );

        assert_eq!(trust_project_lead(&summary()), TRUST_PROJECT_LEAD);
    }

    #[test]
    fn permission_lines_describe_each_requested_capability() {
        use engine::install_preview::{Permission, PermissionsAsk};
        use engine::project_trust::ProjectPermission;
        let with_permissions = ProjectTrustSummary {
            permissions: vec![ProjectPermission {
                resource_slug: "deploy".into(),
                path: "SKILL.md".into(),
                ask: PermissionsAsk::Fields(vec![Permission {
                    field: "allowed-tools".into(),
                    value: "Bash(git push:*)".into(),
                    entries: Vec::new(),
                }]),
            }],
            capability_fields: 1,
            ..summary()
        };
        assert_eq!(
            trust_project_permission_lines(&with_permissions),
            vec!["deploy: Runs Bash(git push:*) without asking"]
        );
    }
}
