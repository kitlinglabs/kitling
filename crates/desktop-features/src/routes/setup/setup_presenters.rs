//! Customer copy for the first-run setup route.

use desktop_app::setup::{SetupAction, SetupAdoptionProgress};

/// Label for the setup page's primary action button.
pub(crate) const fn setup_action_label(action: SetupAction) -> &'static str {
    match action {
        SetupAction::Retry => "Try again",
        SetupAction::ReturnToLibrary => "Open Library",
    }
}

/// Status line while discovered copies are added. Different copies can link to one Library
/// resource and failed copies also advance completion, so the count is of copies, not resources.
pub(crate) fn adoption_progress_label(progress: SetupAdoptionProgress) -> String {
    if progress.completed == 0 {
        "Adding your resources".to_owned()
    } else {
        format!(
            "{} of {} copies processed",
            progress.completed, progress.total
        )
    }
}

/// Share of discovered copies processed, as the 0–100 value the setup progress bar takes.
/// `None` until the first copies finish, so the bar stays indeterminate instead of sitting empty.
pub(crate) fn adoption_progress_percent(progress: SetupAdoptionProgress) -> Option<f32> {
    #[allow(clippy::cast_precision_loss)]
    (progress.total > 0 && progress.completed > 0)
        .then(|| progress.completed.min(progress.total) as f32 * 100. / progress.total as f32)
}

/// The Library's size once Setup is done: "149 skills, agents and commands".
pub(crate) fn library_size_label(count: usize) -> String {
    match count {
        0 => "No skills, agents or commands yet".to_owned(),
        1 => "1 skill, agent or command".to_owned(),
        count => format!("{count} skills, agents and commands"),
    }
}

/// The ready line, which also names the AI harnesses sharing the Library: "149 skills, agents
/// and commands, shared with Claude Code and Codex".
pub(crate) fn ready_summary_label(count: usize, shared_with: &[&str]) -> String {
    let size = library_size_label(count);
    match shared_with {
        [] => size,
        [only] => format!("{size}, shared with {only}"),
        [rest @ .., last] => format!("{size}, shared with {} and {last}", rest.join(", ")),
    }
}

/// What to type in Claude Code to use a Library skill through Kitling's plugin.
pub(crate) fn try_it_command(plugin_name: &str, skill: &str) -> String {
    format!("/{plugin_name}:{skill}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adoption_progress_shows_activity_then_processed_copies() {
        assert_eq!(
            adoption_progress_label(SetupAdoptionProgress {
                completed: 0,
                total: 227,
            }),
            "Adding your resources"
        );
        assert_eq!(
            adoption_progress_label(SetupAdoptionProgress {
                completed: 2,
                total: 3,
            }),
            "2 of 3 copies processed"
        );
    }

    #[test]
    fn adoption_percent_is_indeterminate_until_the_first_copies_finish() {
        let percent = |completed, total| {
            adoption_progress_percent(SetupAdoptionProgress { completed, total })
        };
        assert_eq!(percent(0, 0), None);
        // Nothing finished yet: an empty, still bar reads as stalled, so stay indeterminate.
        assert_eq!(percent(0, 4), None);
        assert_eq!(percent(1, 4), Some(25.));
        assert_eq!(percent(9, 4), Some(100.));
    }

    #[test]
    fn the_ready_line_counts_the_library_and_names_who_shares_it() {
        assert_eq!(
            ready_summary_label(149, &["Claude Code", "Codex", "Cursor"]),
            "149 skills, agents and commands, shared with Claude Code, Codex and Cursor"
        );
        assert_eq!(
            ready_summary_label(1, &["Codex"]),
            "1 skill, agent or command, shared with Codex"
        );
        assert_eq!(
            ready_summary_label(0, &[]),
            "No skills, agents or commands yet"
        );
        assert_eq!(try_it_command("acme", "code-review"), "/acme:code-review");
    }
}
