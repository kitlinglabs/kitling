//! Copy for the sheet that copies a Project's files to the user's other agents (design spec S1,
//! a trust grant underneath), opened from the Project page's banner.

use domain::trust::visible_text;
use engine::project_trust::ProjectTrustSummary;

/// The sheet's one line of body text: what copying does, and what it never touches.
pub(crate) const TRUST_PROJECT_LEAD: &str = "Your other AI harnesses get these files and keep \
     them up to date. Your own copies are never changed.";
/// The dismiss button and its tooltip.
pub(crate) const TRUST_PROJECT_NOT_NOW: &str = "Not now";
pub(crate) const TRUST_PROJECT_NOT_NOW_TOOLTIP: &str = "Nothing is copied";
/// The trust grant button, its busy label, and its tooltip naming the shortcut.
pub(crate) const TRUST_PROJECT_CONFIRM: &str = "Copy";
pub(crate) const TRUST_PROJECT_BUSY: &str = "Copying";
pub(crate) const TRUST_PROJECT_CONFIRM_TOOLTIP: &str = "Copy to your other AI harnesses";
/// The error recovery action.
pub(crate) const TRUST_PROJECT_RETRY: &str = "Try again";
/// Most script lines Show details lists before "and N more".
const MAX_SCRIPT_LINES: usize = 20;
/// The honesty line inside Show details.
pub(crate) const TRUST_PROJECT_HONESTY: &str = "Flags are hints. Read what you install.";

/// "Copy comfy-app to your other AI harnesses?"
pub(crate) fn trust_project_title(name: &str) -> String {
    format!("Copy {} to your other AI harnesses?", visible_text(name))
}

/// "Looking at comfy-app"
pub(crate) fn trust_project_loading(name: &str) -> String {
    format!("Looking at {}", visible_text(name))
}

/// "Couldn't read comfy-app"
pub(crate) fn trust_project_read_error(name: &str) -> String {
    format!("Couldn't read {}", visible_text(name))
}

/// "Show details" or "Hide details". The counts line above already names each flag, so the
/// label does not count them again.
pub(crate) const fn trust_project_details_label(open: bool) -> &'static str {
    if open { "Hide details" } else { "Show details" }
}

/// Shown when trusting failed; nothing was recorded.
pub(crate) const TRUST_PROJECT_FAILED: &str = "Couldn't copy. Nothing changed.";
/// Shown after a grant was refused because the files changed since they were shown.
pub(crate) const TRUST_PROJECT_FILES_CHANGED: &str = "Files changed. Review again.";
/// Why Trust is unavailable while some files cannot be read.
pub(crate) const TRUST_PROJECT_UNREADABLE_TOOLTIP: &str = "Can't copy while files are unreadable";

/// "3 files unreadable", when some Project files could not be read.
pub(crate) fn trust_project_unreadable(summary: &ProjectTrustSummary) -> Option<String> {
    (summary.unreadable > 0)
        .then(|| count(summary.unreadable, "item unreadable", "items unreadable"))
}

/// "4 skills · 1 agent · ⚑ 2 scripts": what the Project's harness folders hold. A trusted
/// Project that gained scripts since shows only those, as "⚑ 1 new script".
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
    parts.join(" · ")
}

/// The scripts listed under Show details, as `resource/path`, shown visibly and capped.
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
            "4 skills · 1 agent · ⚑ 2 scripts"
        );
        let trusted = ProjectTrustSummary {
            trusted: true,
            new_scripts: 1,
            ..summary()
        };
        assert_eq!(
            trust_project_counts(&trusted),
            "4 skills · 1 agent · ⚑ 1 new script"
        );
        let permissions = ProjectTrustSummary {
            capability_fields: 1,
            scripts: Vec::new(),
            ..summary()
        };
        assert_eq!(
            trust_project_counts(&permissions),
            "4 skills · 1 agent · ⚑ 1 permission"
        );
        assert_eq!(
            trust_project_title("comfy-app"),
            "Copy comfy-app to your other AI harnesses?"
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
            "Copy evil⟦U+202E⟧gpj.sh to your other AI harnesses?"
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
}
