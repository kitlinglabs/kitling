//! What Settings › Harnesses says about each group of harnesses, and the Add a harness sheet's
//! copy (docs/library-control-plan.md, Phase 6; wireframes L7 and L8).

use domain::harness::HarnessId;
use engine::harness_catalog::{HarnessCatalog, HarnessConfigurationReadModel};
use runtime::custom_harness::{FolderCheck, NameProblem};

/// The group of the six harnesses Kitling knows in full.
pub(crate) const ON_THIS_MAC: &str = "On this Mac";
/// The group of built-ins that get only Skills, said once instead of on every row.
pub(crate) const MORE_HARNESSES: &str = "More AI harnesses · skills only";
/// The group of harnesses the person added.
pub(crate) const YOUR_OWN: &str = "Your own";

/// A skills-only harness's row while its folder is on this Mac.
pub(crate) const SKILLS_ONLY_FOUND: &str = "On this Mac";
/// A skills-only harness's row while it is not.
pub(crate) const SKILLS_ONLY_MISSING: &str = "Not on this Mac";
/// A detected skills-only harness waits for this before it gets any skill.
pub(crate) const TURN_ON: &str = "Turn on";
/// The skills-only rows shown before "Show N more".
pub(crate) const SKILLS_ONLY_SHOWN: usize = 3;

/// The row that opens the Add a harness sheet.
pub(crate) const ADD_A_HARNESS: &str = "Add a harness";
pub(crate) const ADD_A_HARNESS_DETAIL: &str = "For another app that reads skill folders.";
pub(crate) const ADD_HARNESS: &str = "Add harness";

/// A harness added, changed or removed in this session: the registry reads specs at launch.
pub(crate) const TAKES_EFFECT_ON_RESTART: &str = "Takes effect when Kitling restarts";
pub(crate) const RESTART_NOW: &str = "Restart now";
/// The ⋯ menu of a harness the person added.
pub(crate) const EDIT: &str = "Edit";
pub(crate) const REMOVE: &str = "Remove";
/// A harness removed in this session, still read until Kitling restarts.
pub(crate) const REMOVED_WAITS: &str = "Removed · Takes effect when Kitling restarts";
/// The removal question's detail: the spec goes; what Kitling sent there stays.
pub(crate) const REMOVE_DETAIL: &str = "Kitling stops sending skills there once it restarts. \
                                        The skills it already sent there stay.";

/// The sheet.
pub(crate) const SHEET_TITLE: &str = "Add a harness";
pub(crate) const SHEET_BODY: &str =
    "For an app that reads skills from a folder of SKILL.md folders.";
pub(crate) const NAME: &str = "Name";
pub(crate) const SKILLS_FOLDER: &str = "Skills folder";
pub(crate) const IN_EACH_PROJECT: &str = "In each project";
pub(crate) const PROJECT_HINT: &str = "Optional. Where the app looks inside a project folder.";
pub(crate) const CHOOSE: &str = "Choose";
pub(crate) const CHOOSE_PROMPT: &str = "Choose skills folder";
pub(crate) const SAVE: &str = "Save";
pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const PROJECT_FOLDER_PROBLEM: &str =
    "Use a folder inside the project, like .hermes/skills.";
pub(crate) const NOWHERE_TO_SAVE: &str = "Kitling can’t save harnesses on this Mac.";

/// "Show 2 more" under the first skills-only rows.
pub(crate) fn show_more(hidden: usize) -> String {
    format!("Show {hidden} more")
}

/// The accessible name of a skills-only harness's Turn on.
pub(crate) fn turn_on_label(harness: &str) -> String {
    format!("{TURN_ON} {harness}")
}

/// The accessible name of the ⋯ on a harness the person added.
pub(crate) fn more_actions_label(harness: &str) -> String {
    format!("More actions for {harness}")
}

/// The removal question.
pub(crate) fn remove_prompt(harness: &str) -> String {
    format!("Remove {harness}?")
}

/// The sheet's title: Add a harness, or Edit <name> for one the person added.
pub(crate) fn sheet_title(editing: Option<&str>) -> String {
    editing.map_or_else(|| SHEET_TITLE.to_owned(), |name| format!("Edit {name}"))
}

/// "Saved as harnesses/hermes.toml" in the sheet's footer, once the name makes a file name.
pub(crate) fn saved_as(file: &str) -> String {
    format!("Saved as {file}")
}

/// The skills-only built-ins in the order their rows show: those on this Mac first, each part
/// in catalog order, with whether each is detected and on.
pub(crate) fn skills_only_rows(
    catalog: &HarnessCatalog,
    read_model: &HarnessConfigurationReadModel,
) -> Vec<(HarnessId, bool, bool)> {
    let mut rows = catalog
        .ids()
        .filter(|harness| harness.is_skills_only())
        .map(|harness| {
            let state = read_model
                .harnesses
                .iter()
                .find(|state| state.harness == harness);
            (
                harness,
                state.is_some_and(|state| state.detected),
                state.is_some_and(|state| state.enabled),
            )
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|(_, detected, _)| !detected);
    rows
}

/// A row the person added: where it reads skills, and that a change waits for a restart.
pub(crate) fn your_own_description(folder: &str, waits_for_restart: bool) -> String {
    if waits_for_restart {
        format!("Yours · {folder} · {TAKES_EFFECT_ON_RESTART}")
    } else {
        format!("Yours · {folder}")
    }
}

/// What the sheet says under the skills folder, and whether it keeps the harness from being
/// saved. `folder` is the folder as typed.
pub(crate) fn folder_status(check: &FolderCheck, folder: &str) -> (String, bool) {
    match check {
        FolderCheck::Found(0) => (
            "Found no skills there. Kitling sends your skills there.".to_owned(),
            false,
        ),
        FolderCheck::Found(1) => (
            "Found 1 skill there. Kitling adds it to your Library, then sends your skills there."
                .to_owned(),
            false,
        ),
        FolderCheck::Found(count) => (
            format!(
                "Found {count} skills there. Kitling adds them to your Library, then sends your \
                 skills there."
            ),
            false,
        ),
        FolderCheck::Missing => (
            "Doesn’t exist yet. Kitling creates it when it sends the first skill.".to_owned(),
            false,
        ),
        FolderCheck::Taken { owner } => (
            format!(
                "{owner} already uses {}, so this app gets your skills through {owner}.",
                folder.trim()
            ),
            true,
        ),
        FolderCheck::OutsideHome => ("Choose a folder in your home folder.".to_owned(), true),
        FolderCheck::Unreadable => ("Kitling can’t read this folder.".to_owned(), true),
    }
}

/// What the sheet says under the name when it can't be saved.
pub(crate) fn name_problem(problem: NameProblem, saved_as: Option<&str>) -> String {
    match (problem, saved_as) {
        (NameProblem::Taken, Some(file)) => {
            format!("You already have {file}. Choose another name.")
        }
        (NameProblem::Taken, None) => "You already have a harness with this name.".to_owned(),
        (NameProblem::Missing, _) => "Give it a name with a letter or a number.".to_owned(),
    }
}

/// The notice after the sheet saves.
pub(crate) fn saved_notice(name: &str, added: bool) -> String {
    if added {
        format!("{name} added. It gets your skills once Kitling restarts.")
    } else {
        format!("{name} changed. The change takes effect when Kitling restarts.")
    }
}

/// The notice after Remove: the spec is gone, and what Kitling sent there stays.
pub(crate) fn removed_notice(name: &str) -> String {
    format!("{name} removed. It stops getting skills once Kitling restarts; those it has stay.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::harness_catalog::DeviceHarnessState;

    #[test]
    fn group_and_row_copy() {
        assert_eq!(show_more(2), "Show 2 more");
        assert_eq!(sheet_title(None), "Add a harness");
        assert_eq!(sheet_title(Some("Hermes")), "Edit Hermes");
        assert_eq!(
            saved_as("harnesses/hermes.toml"),
            "Saved as harnesses/hermes.toml"
        );
        assert_eq!(
            your_own_description("~/.hermes/skills", false),
            "Yours · ~/.hermes/skills"
        );
        assert_eq!(
            your_own_description("~/.hermes/skills", true),
            "Yours · ~/.hermes/skills · Takes effect when Kitling restarts"
        );
    }

    #[test]
    fn the_folder_status_says_what_is_there() {
        for (check, expected, refuses) in [
            (
                FolderCheck::Found(4),
                "Found 4 skills there. Kitling adds them to your Library, then sends your skills \
                 there.",
                false,
            ),
            (
                FolderCheck::Found(1),
                "Found 1 skill there. Kitling adds it to your Library, then sends your skills \
                 there.",
                false,
            ),
            (
                FolderCheck::Found(0),
                "Found no skills there. Kitling sends your skills there.",
                false,
            ),
            (
                FolderCheck::Missing,
                "Doesn’t exist yet. Kitling creates it when it sends the first skill.",
                false,
            ),
            (
                FolderCheck::Taken {
                    owner: "Codex".to_owned(),
                },
                "Codex already uses ~/.agents/skills, so this app gets your skills through Codex.",
                true,
            ),
            (
                FolderCheck::OutsideHome,
                "Choose a folder in your home folder.",
                true,
            ),
            (
                FolderCheck::Unreadable,
                "Kitling can’t read this folder.",
                true,
            ),
        ] {
            assert_eq!(
                folder_status(&check, " ~/.agents/skills "),
                (expected.to_owned(), refuses),
                "{check:?}"
            );
            assert_eq!(check.refuses(), refuses, "{check:?}");
        }
    }

    #[test]
    fn name_problems_and_notices() {
        assert_eq!(
            name_problem(NameProblem::Missing, None),
            "Give it a name with a letter or a number."
        );
        assert_eq!(
            name_problem(NameProblem::Taken, Some("harnesses/hermes.toml")),
            "You already have harnesses/hermes.toml. Choose another name."
        );
        assert_eq!(
            saved_notice("Hermes", true),
            "Hermes added. It gets your skills once Kitling restarts."
        );
        assert_eq!(
            saved_notice("Hermes", false),
            "Hermes changed. The change takes effect when Kitling restarts."
        );
        assert_eq!(
            removed_notice("Hermes"),
            "Hermes removed. It stops getting skills once Kitling restarts; those it has stay."
        );
        assert_eq!(turn_on_label("Gemini CLI"), "Turn on Gemini CLI");
        assert_eq!(more_actions_label("Hermes"), "More actions for Hermes");
        assert_eq!(remove_prompt("Hermes"), "Remove Hermes?");
    }

    /// Detected skills-only harnesses come first, each part in catalog order.
    #[test]
    fn skills_only_rows_on_this_mac_come_first() {
        let catalog = runtime::harness_catalog::current();
        let read_model = HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: [
                (HarnessId::Codex, true, true),
                (HarnessId::Copilot, true, false),
                (HarnessId::Kiro, true, true),
            ]
            .map(|(harness, detected, enabled)| DeviceHarnessState {
                harness,
                detected,
                enabled,
                active: detected && enabled,
                folder: None,
                folder_from_env: None,
            })
            .to_vec(),
        };
        assert_eq!(
            skills_only_rows(&catalog, &read_model),
            [
                (HarnessId::Copilot, true, false),
                (HarnessId::Kiro, true, true),
                (HarnessId::Gemini, false, false),
                (HarnessId::Cline, false, false),
                (HarnessId::Amp, false, false),
            ]
        );
    }
}
