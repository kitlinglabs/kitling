//! Customer copy for the first-run setup route.

use desktop_app::setup::{SetupAction, SetupAdoptionProgress};
use domain::harness::HarnessId;

pub(crate) const fn setup_action_label(action: SetupAction) -> &'static str {
    match action {
        SetupAction::Retry => "Try again",
        SetupAction::ReturnToLibrary => "Open Library",
    }
}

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

pub(crate) fn library_size_label(count: usize) -> String {
    match count {
        0 => "No resources yet".to_owned(),
        1 => "1 resource".to_owned(),
        count => format!("{count} resources"),
    }
}

pub(crate) fn ready_summary_label(count: usize, shared_with: &[&str]) -> String {
    let size = library_size_label(count);
    if shared_with.is_empty() {
        size
    } else {
        format!(
            "{size}, shared with {}",
            crate::presenters::join_names(shared_with)
        )
    }
}

/// What Setup says about the versions chosen in Review that are not in place: `refused` for those
/// that can't be, `waiting` for those tried again.
pub(crate) fn unsettled_label(refused: &[&str], waiting: &[&str]) -> Option<String> {
    let versions = |names: &[&str]| {
        if names.len() == 1 {
            format!("the version you chose for {}", names[0])
        } else {
            format!(
                "the versions you chose for {}",
                crate::presenters::join_names(names)
            )
        }
    };
    let refused = (!refused.is_empty()).then(|| {
        format!(
            "Kitling couldn’t use {}: another item already has that folder.",
            versions(refused)
        )
    });
    let waiting = (!waiting.is_empty()).then(|| {
        format!(
            "Kitling hasn’t put {} in place yet. It keeps trying.",
            versions(waiting)
        )
    });
    match (refused, waiting) {
        (Some(refused), Some(waiting)) => Some(format!("{refused} {waiting}")),
        (refused, waiting) => refused.or(waiting),
    }
}

/// What Setup's "Try it" card asks the person to do with `skill`, in the first harness sharing
/// the Library that runs a Skill by name; with none that does, in the first harness, by asking.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TryIt {
    Type(String),
    Ask(String),
}

pub(crate) fn try_it(shared: &[HarnessId], skill: &str) -> Option<(HarnessId, TryIt)> {
    shared
        .iter()
        .find_map(|harness| {
            runtime::harness_catalog::skill_command(*harness, skill)
                .map(|command| (*harness, TryIt::Type(command)))
        })
        .or_else(|| {
            shared
                .first()
                .map(|harness| (*harness, TryIt::Ask(skill.to_owned())))
        })
}

impl TryIt {
    /// The card's accessible name, which says the whole step.
    pub(crate) fn label(&self, harness: HarnessId) -> String {
        let name = runtime::harness_catalog::display_name(harness);
        match self {
            Self::Type(command) => format!("Try it in {name}: type {command}"),
            Self::Ask(skill) => format!("Try it in {name}: ask it to use {skill}"),
        }
    }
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
        assert_eq!(
            percent(0, 4),
            None,
            "an empty, still bar reads as stalled, so it stays indeterminate"
        );
        assert_eq!(percent(1, 4), Some(25.));
        assert_eq!(percent(9, 4), Some(100.));
    }

    #[test]
    fn versions_that_are_not_in_place_are_named() {
        assert_eq!(unsettled_label(&[], &[]), None);
        assert_eq!(
            unsettled_label(&["deploy"], &[]).as_deref(),
            Some(
                "Kitling couldn’t use the version you chose for deploy: another item already has \
                 that folder."
            )
        );
        assert_eq!(
            unsettled_label(&["deploy"], &["review", "ship"]).as_deref(),
            Some(
                "Kitling couldn’t use the version you chose for deploy: another item already has \
                 that folder. Kitling hasn’t put the versions you chose for review and ship in \
                 place yet. It keeps trying."
            )
        );
    }

    #[test]
    fn the_ready_line_counts_the_library_and_names_who_shares_it() {
        assert_eq!(
            ready_summary_label(149, &["Claude Code", "Codex", "Cursor"]),
            "149 resources, shared with Claude Code, Codex and Cursor"
        );
        assert_eq!(
            ready_summary_label(1, &["Codex"]),
            "1 resource, shared with Codex"
        );
        assert_eq!(ready_summary_label(0, &[]), "No resources yet");
    }

    #[test]
    fn try_it_types_what_the_first_harness_that_runs_a_skill_by_hand_takes() {
        use HarnessId::{Amp, ClaudeCode, Codex, Pi};
        let label = |shared: &[HarnessId]| {
            try_it(shared, "deploy").map(|(harness, step)| step.label(harness))
        };
        assert_eq!(
            label(&[ClaudeCode, Codex]).as_deref(),
            Some("Try it in Claude Code: type /deploy")
        );
        assert_eq!(
            label(&[Codex, Pi]).as_deref(),
            Some("Try it in Codex: type $deploy")
        );
        assert_eq!(
            label(&[Amp, Pi]).as_deref(),
            Some("Try it in Pi: type /skill:deploy"),
            "Amp runs skills only by the model's choice"
        );
        assert_eq!(
            label(&[Amp]).as_deref(),
            Some("Try it in Amp: ask it to use deploy")
        );
        assert_eq!(label(&[]), None);
    }
}
