//! What Settings › Harnesses says about each group of harnesses, and the Add a harness sheet's
//! copy (docs/library-control-plan.md, Phase 6; wireframes L7 and L8).

use domain::harness::HarnessId;
use engine::harness_catalog::{HarnessCatalog, HarnessConfigurationReadModel};
use runtime::custom_harness::{FolderCheck, NameProblem};

/// The group of every built-in harness found on this Mac, full and skills-only alike.
pub(crate) const ON_THIS_MAC: &str = "On this Mac";
/// Said once under "On this Mac", instead of on every row.
pub(crate) const ON_THIS_MAC_DETAIL: &str =
    "Toggle a harness on to sync your Library to its config folder.";
/// The group of every built-in harness not found on this Mac, each with its maker's page.
pub(crate) const NOT_INSTALLED: &str = "Not installed";
/// The group of harnesses the person added.
pub(crate) const YOUR_OWN: &str = "Your own";

/// Marks a built-in that gets only Skills, on its row's status line.
pub(crate) const SKILLS_ONLY: &str = "Skills only";
/// A harness on this Mac that is turned off.
pub(crate) const OFF: &str = "Off";
/// A harness turned on whose folder isn't known yet.
pub(crate) const ON: &str = "On";
/// A harness not on this Mac that is still turned on: its switch can turn it off.
pub(crate) const STILL_ON: &str = "Still on";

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

/// The built-in harnesses as Settings › Harnesses groups them: those on this Mac, then those
/// not. Each part keeps catalog order (the full harnesses, then the skills-only ones), so a row
/// never moves when it is turned on or off.
pub(crate) fn installation_groups(
    catalog: &HarnessCatalog,
    read_model: &HarnessConfigurationReadModel,
) -> (Vec<HarnessId>, Vec<HarnessId>) {
    catalog
        .ids()
        .filter(|harness| harness.is_built_in())
        .partition(|harness| {
            read_model
                .harnesses
                .iter()
                .any(|state| state.harness == *harness && state.detected)
        })
}

/// The status line of a harness on this Mac: its folder while it is on (or On, before the
/// folder is known), Off while it is off, then Skills only for one that gets only Skills.
pub(crate) fn installed_status(enabled: bool, folder: Option<&str>, skills_only: bool) -> String {
    let state = match (enabled, folder) {
        (true, Some(folder)) => folder,
        (true, None) => ON,
        (false, _) => OFF,
    };
    if skills_only {
        format!("{state} · {SKILLS_ONLY}")
    } else {
        state.to_owned()
    }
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
        assert_eq!(more_actions_label("Hermes"), "More actions for Hermes");
        assert_eq!(remove_prompt("Hermes"), "Remove Hermes?");
    }

    #[test]
    fn an_installed_harness_says_its_folder_or_off() {
        assert_eq!(
            installed_status(true, Some("~/.claude (default)"), false),
            "~/.claude (default)"
        );
        assert_eq!(
            installed_status(false, Some("~/.claude (default)"), false),
            "Off"
        );
        assert_eq!(installed_status(true, None, false), "On");
        assert_eq!(
            installed_status(true, Some("~/.gemini (default)"), true),
            "~/.gemini (default) · Skills only"
        );
        assert_eq!(installed_status(false, None, true), "Off · Skills only");
    }

    /// Every harness on this Mac is in one group whether it is on or off, full or skills-only,
    /// in catalog order (the full harnesses, then the skills-only ones); the rest are in the
    /// other, in the same order.
    #[test]
    fn harnesses_group_by_whether_they_are_on_this_mac_in_catalog_order() {
        let catalog = runtime::harness_catalog::current();
        let read_model = HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: [
                (HarnessId::Kiro, true, true),
                (HarnessId::Codex, true, true),
                (HarnessId::Copilot, true, false),
                (HarnessId::ClaudeCode, true, false),
                (HarnessId::DeepSeek, false, true),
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
        let (on_this_mac, not_installed) = installation_groups(&catalog, &read_model);
        assert_eq!(
            on_this_mac,
            [
                HarnessId::ClaudeCode,
                HarnessId::Codex,
                HarnessId::Copilot,
                HarnessId::Kiro,
            ]
        );
        assert_eq!(
            not_installed,
            [
                HarnessId::Cursor,
                HarnessId::OpenCode,
                HarnessId::DeepSeek,
                HarnessId::Pi,
                HarnessId::Gemini,
                HarnessId::Cline,
                HarnessId::Amp,
            ]
        );
    }
}
