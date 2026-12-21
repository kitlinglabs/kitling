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
    match shared_with {
        [] => size,
        [only] => format!("{size}, shared with {only}"),
        [rest @ .., last] => format!("{size}, shared with {} and {last}", rest.join(", ")),
    }
}

/// What Setup's "Try it" card asks the person to do with `skill`, in the first harness sharing
/// the Library that runs a Skill by name; with none that does, in the first harness, by asking.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TryIt {
    Type(String),
    Ask(String),
}

/// `prefix` is Kitling's prefix: the skill is named as Kitling delivers it.
pub(crate) fn try_it(
    shared: &[HarnessId],
    skill: &str,
    prefix: &str,
) -> Option<(HarnessId, TryIt)> {
    shared
        .iter()
        .find_map(|harness| {
            runtime::harness_catalog::own_skill_command(*harness, skill, prefix)
                .map(|command| (*harness, TryIt::Type(command)))
        })
        .or_else(|| {
            shared.first().map(|harness| {
                (
                    *harness,
                    TryIt::Ask(runtime::harness_catalog::own_skill_name(
                        *harness, skill, prefix,
                    )),
                )
            })
        })
}

/// What a Ready line's button does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OldFoldersAction {
    /// Reveals the moved folders in the Trash.
    Show,
    /// Moves again what could not move.
    TryAgain,
}

pub(crate) const SHOW: &str = "Show";

/// One Ready line: its id, its text, and its button.
pub(crate) type OldFoldersLine = (&'static str, String, OldFoldersAction);

/// The Ready screen's lines about the folders from before Kitling, each with its id and its
/// button: moved ones with Show (Finder's Put Back is the way back), and folders and broken
/// links that couldn't move with Try again. None when nothing moved.
pub(crate) fn old_folders_lines(folders: &engine::read_models::OldFolders) -> Vec<OldFoldersLine> {
    let mut lines = Vec::new();
    match folders.trashed.len() {
        0 => {}
        1 => lines.push((
            "setup-old-folders-moved",
            "1 old folder is in the Trash.".to_owned(),
            OldFoldersAction::Show,
        )),
        moved => lines.push((
            "setup-old-folders-moved",
            format!("{moved} old folders are in the Trash."),
            OldFoldersAction::Show,
        )),
    }
    let unmoved = [
        counted(folders.failed, "folder", "folders"),
        counted(folders.failed_links, "link", "links"),
    ];
    let unmoved = match unmoved {
        [Some(stuck_folders), Some(stuck_links)] => {
            Some(format!("{stuck_folders} and {stuck_links}"))
        }
        [Some(only), None] | [None, Some(only)] => Some(only),
        [None, None] => None,
    };
    if let Some(unmoved) = unmoved {
        lines.push((
            "setup-old-folders-failed",
            format!("{unmoved} couldn't move."),
            OldFoldersAction::TryAgain,
        ));
    }
    lines
}

impl OldFoldersAction {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Show => SHOW,
            Self::TryAgain => crate::presenters::TRY_AGAIN,
        }
    }
}

/// `count` things, as "1 folder" or "3 folders"; none when there are none.
fn counted(count: usize, one: &str, many: &str) -> Option<String> {
    match count {
        0 => None,
        1 => Some(format!("1 {one}")),
        count => Some(format!("{count} {many}")),
    }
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

    fn folders(
        trashed: usize,
        failed: usize,
        failed_links: usize,
    ) -> engine::read_models::OldFolders {
        engine::read_models::OldFolders {
            trashed: (0..trashed)
                .map(|index| format!("/Users/a/.Trash/skill-{index}"))
                .collect(),
            failed,
            failed_links,
        }
    }

    fn text(folders: &engine::read_models::OldFolders) -> Vec<(String, &'static str)> {
        old_folders_lines(folders)
            .into_iter()
            .map(|(_, line, action)| (line, action.label()))
            .collect()
    }

    #[test]
    fn the_ready_screen_says_what_moved_and_offers_show_or_try_again() {
        assert_eq!(
            text(&folders(203, 0, 0)),
            [("203 old folders are in the Trash.".to_owned(), "Show")]
        );
        assert_eq!(
            text(&folders(1, 0, 0)),
            [("1 old folder is in the Trash.".to_owned(), "Show")]
        );
        assert_eq!(
            text(&folders(2, 3, 0)),
            [
                ("2 old folders are in the Trash.".to_owned(), "Show"),
                ("3 folders couldn't move.".to_owned(), "Try again")
            ]
        );
        assert_eq!(text(&folders(0, 0, 0)), [], "nothing moved: no line");
    }

    #[test]
    fn the_ready_screen_counts_broken_links_that_could_not_go_beside_the_folders() {
        let unmoved = |failed, failed_links| {
            text(&folders(1, failed, failed_links))
                .into_iter()
                .skip(1)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            unmoved(1, 2),
            [(
                "1 folder and 2 links couldn't move.".to_owned(),
                "Try again"
            )]
        );
        assert_eq!(
            unmoved(0, 1),
            [("1 link couldn't move.".to_owned(), "Try again")]
        );
        assert_eq!(
            unmoved(3, 0),
            [("3 folders couldn't move.".to_owned(), "Try again")]
        );
    }

    #[test]
    fn try_it_uses_the_first_harness_that_runs_a_skill_by_its_delivered_name() {
        use HarnessId::{Amp, ClaudeCode, Codex, Pi};
        let label = |shared: &[HarnessId], prefix: &str| {
            try_it(shared, "deploy", prefix).map(|(harness, step)| step.label(harness))
        };
        let on = "kitling";
        assert_eq!(
            label(&[ClaudeCode, Codex], on).as_deref(),
            Some("Try it in Claude Code: type /kitling:deploy")
        );
        assert_eq!(
            label(&[Codex, Pi], on).as_deref(),
            Some("Try it in Codex: type $kitling-deploy")
        );
        assert_eq!(
            label(&[Amp, Pi], on).as_deref(),
            Some("Try it in Pi: type /skill:kitling-deploy"),
            "Amp runs skills only by the model's choice"
        );
        assert_eq!(
            label(&[Amp], on).as_deref(),
            Some("Try it in Amp: ask it to use kitling-deploy")
        );
        assert_eq!(label(&[], on), None);
        assert_eq!(
            label(&[ClaudeCode], "af").as_deref(),
            Some("Try it in Claude Code: type /af:deploy")
        );
        assert_eq!(
            label(&[Codex], "af").as_deref(),
            Some("Try it in Codex: type $af-deploy")
        );
    }
}
