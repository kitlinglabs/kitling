//! What Settings › Harnesses says about each group of harnesses, and the Add a harness sheet's
//! copy.

use desktop_app::supervisor::HarnessAvailability;
use domain::harness::HarnessId;
use engine::harness_catalog::HarnessCatalog;
use engine::plugin_provision::{HarnessPluginSummary, UnfollowableReason};
use gpui::SharedString;
use runtime::custom_harness::{FolderCheck, NameProblem};
use std::collections::BTreeMap;

pub(crate) const ON_THIS_MAC: &str = "On this Mac";
/// A harness on this Mac that is off.
pub(crate) const FOUND_ON_THIS_MAC: &str = "Found on this Mac";
/// The page's notice until the person confirms Setup, and its one action.
pub(crate) const NO_HARNESSES_CHOSEN: &str = "No AI harnesses chosen yet";
pub(crate) use crate::presenters::FINISH_SETUP;
pub(crate) const NOT_INSTALLED: &str = "Not installed";

pub(crate) const SKILLS_ONLY: &str = "Skills only";
pub(crate) const ON: &str = "On";
pub(crate) const TURN_OFF: &str = "Turn off";

pub(crate) const ADD_HARNESS: &str = "Add harness";
/// The button by "On this Mac" that opens the Add harness sheet.
pub(crate) const CUSTOM_HARNESS: &str = "Custom harness";
pub(crate) const ADD_CUSTOM_HARNESS: &str = "Add custom harness";

pub(crate) const TAKES_EFFECT_ON_RESTART: &str = "Takes effect when Kitling restarts";
pub(crate) const RESTART_NOW: &str = "Restart now";
pub(crate) const EDIT: &str = "Edit";
pub(crate) const REMOVE: &str = "Remove";
pub(crate) const REMOVED_WAITS: &str = "Removed. Takes effect when Kitling restarts";
pub(crate) const REMOVE_DETAIL: &str = "Kitling stops sending skills there once it restarts. \
                                        The skills it already sent there stay.";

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
pub(crate) use crate::presenters::CANCEL;
pub(crate) const PROJECT_FOLDER_PROBLEM: &str =
    "Use a folder inside the project, like .hermes/skills.";
pub(crate) const NOWHERE_TO_SAVE: &str = "Kitling can’t save harnesses on this Mac.";

pub(crate) fn more_actions_label(harness: &str) -> String {
    format!("More actions for {harness}")
}

pub(crate) fn remove_prompt(harness: &str) -> String {
    format!("Remove {harness}?")
}

pub(crate) fn sheet_title(editing: Option<&str>) -> String {
    editing.map_or_else(|| SHEET_TITLE.to_owned(), |name| format!("Edit {name}"))
}

pub(crate) fn saved_as(file: &str) -> String {
    format!("Saved as {file}")
}

/// The built-in harnesses as Settings › Harnesses groups them: those on this Mac (with any still
/// on but no longer found last), then those not. Each part keeps catalog order (the full
/// harnesses, then the skills-only ones), so a row never moves when it is turned on or off.
pub(crate) fn installation_groups(
    catalog: &HarnessCatalog,
    availability: &HarnessAvailability,
) -> (Vec<HarnessId>, Vec<HarnessId>) {
    let state = |harness: HarnessId| {
        availability
            .read_model()
            .harnesses
            .iter()
            .find(|state| state.harness == harness)
    };
    let (mut on_this_mac, not_installed): (Vec<_>, Vec<_>) = catalog
        .ids()
        .filter(|harness| harness.is_built_in())
        .partition(|harness| state(*harness).is_some_and(|state| state.detected || state.enabled));
    // The ones still on but gone from this Mac go last, where their warning reads as one.
    on_this_mac
        .sort_by_key(|harness| state(*harness).is_some_and(|state| availability.is_missing(state)));
    (on_this_mac, not_installed)
}

/// An installed built-in: its folder while it is on, and that it was found while it is off;
/// "skills only" after either when that is all it gets.
pub(crate) fn installed_status(enabled: bool, folder: Option<&str>, skills_only: bool) -> String {
    let state = if enabled {
        folder.unwrap_or(ON)
    } else {
        FOUND_ON_THIS_MAC
    };
    if skills_only {
        format!("{state}, skills only")
    } else {
        state.to_owned()
    }
}

/// A built-in not on this Mac: "Skills only" when that is all it would get, so the row says
/// what it supports before it is installed.
pub(crate) fn not_installed_status(skills_only: bool) -> Option<String> {
    skills_only.then(|| SKILLS_ONLY.to_owned())
}

/// A built-in still on but gone from this Mac: the warning its row carries above Turn off.
pub(crate) fn missing_status(skills_only: bool) -> String {
    if skills_only {
        format!("Not found on this Mac, still enabled. {SKILLS_ONLY}")
    } else {
        "Not found on this Mac, still enabled".to_owned()
    }
}

/// The disclosure the harnesses not on this Mac sit behind.
/// The disclosure over the harnesses not on this Mac; with `none_found` they are all there is.
pub(crate) fn other_supported_label(count: usize, none_found: bool) -> String {
    if none_found {
        format!("Supported harnesses ({count})")
    } else {
        format!("Other supported harnesses ({count})")
    }
}

pub(crate) fn your_own_description(folder: &str, waits_for_restart: bool) -> String {
    if waits_for_restart {
        format!("Yours, in {folder}. {TAKES_EFFECT_ON_RESTART}")
    } else {
        format!("Yours, in {folder}")
    }
}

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

pub(crate) fn saved_notice(name: &str, added: bool) -> String {
    if added {
        format!("{name} added. It gets your skills once Kitling restarts.")
    } else {
        format!("{name} changed. The change takes effect when Kitling restarts.")
    }
}

pub(crate) fn removed_notice(name: &str) -> String {
    format!("{name} removed. It stops getting skills once Kitling restarts; those it has stay.")
}

pub(crate) const BRING_IN_PLUGINS: &str = "Bring in plugins from Claude Code and Codex";
pub(crate) const BRING_IN_PLUGINS_DETAIL: &str =
    "Their skills, agents and commands join your Library. Hooks and MCP servers stay with them.";

pub(crate) const LOCAL_MARKETPLACE_NOTE: &str =
    "Only plugins from git repositories sync to your Library.";
pub(crate) const WAITING_FOR_CHECKS_NOTE: &str =
    "Not in your Library while Check automatically is off.";
pub(crate) const WAITING_FOR_NEXT_CHECK_NOTE: &str = "Waiting for the next check.";
pub(crate) const WAITING_FOR_CHECKS_LIST: &str = "Plugins waiting for automatic checks";
pub(crate) const TURN_ON_CHECK_AUTOMATICALLY: &str = "Turn on Check automatically";

pub(crate) fn staying_plugins_list(harness: HarnessId) -> String {
    format!(
        "Plugins staying in {}",
        runtime::harness_catalog::display_name(harness)
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PluginDetailGroup {
    pub(crate) reason: UnfollowableReason,
    /// One line per marketplace: "aiguide: pg, sql".
    pub(crate) marketplaces: Vec<SharedString>,
}

/// Why a group's plugins are not in the Library: a plugin with no commit yet waits for a check,
/// which only comes on its own while Check automatically is on.
pub(crate) const fn plugin_detail_explanation(
    reason: UnfollowableReason,
    automatic_checks: bool,
) -> &'static str {
    match reason {
        UnfollowableReason::NoCommit if automatic_checks => WAITING_FOR_NEXT_CHECK_NOTE,
        UnfollowableReason::NoCommit => WAITING_FOR_CHECKS_NOTE,
        UnfollowableReason::NoRepository => LOCAL_MARKETPLACE_NOTE,
    }
}

/// The muted line under Claude Code's or Codex's row: "22 plugins in your Library, 2 stay in
/// Claude Code". `None` while the harness loads no non-bundled plugin at user scope.
pub(crate) fn plugins_line(harness: HarnessId, summary: &HarnessPluginSummary) -> Option<String> {
    let harness_name = runtime::harness_catalog::display_name(harness);
    let waiting = summary
        .unfollowable
        .iter()
        .filter(|plugin| plugin.reason == UnfollowableReason::NoCommit)
        .count();
    let staying = summary
        .unfollowable
        .iter()
        .filter(|plugin| plugin.reason == UnfollowableReason::NoRepository)
        .count();
    let mut parts = Vec::new();
    if summary.in_library > 0 {
        let noun = if summary.in_library == 1 {
            "plugin"
        } else {
            "plugins"
        };
        parts.push(format!("{} {noun} in your Library", summary.in_library));
    }
    if waiting > 0 {
        let part = if parts.is_empty() {
            let noun = if waiting == 1 { "plugin" } else { "plugins" };
            format!("{waiting} {noun} waiting for automatic checks")
        } else {
            format!("{waiting} waiting for automatic checks")
        };
        parts.push(part);
    }
    if staying > 0 {
        let part = if parts.is_empty() {
            if staying == 1 {
                format!("1 plugin stays in {harness_name}")
            } else {
                format!("{staying} plugins stay in {harness_name}")
            }
        } else if staying == 1 {
            format!("1 stays in {harness_name}")
        } else {
            format!("{staying} stay in {harness_name}")
        };
        parts.push(part);
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// Plugins not in the Library, grouped by reason (actionable waiting ones first, then local-only)
/// and by marketplace so the reason is stated once instead of repeated per plugin.
pub(crate) fn plugin_detail_groups(summary: &HarnessPluginSummary) -> Vec<PluginDetailGroup> {
    let mut groups = Vec::new();
    for reason in [
        UnfollowableReason::NoCommit,
        UnfollowableReason::NoRepository,
    ] {
        let mut by_marketplace: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for plugin in summary
            .unfollowable
            .iter()
            .filter(|plugin| plugin.reason == reason)
        {
            by_marketplace
                .entry(domain::trust::visible_text(&plugin.marketplace))
                .or_default()
                .push(domain::trust::visible_text(&plugin.plugin));
        }
        if !by_marketplace.is_empty() {
            let marketplaces = by_marketplace
                .into_iter()
                .map(|(marketplace, plugins)| {
                    SharedString::from(format!("{marketplace}: {}", plugins.join(", ")))
                })
                .collect();
            groups.push(PluginDetailGroup {
                reason,
                marketplaces,
            });
        }
    }
    groups
}

/// The muted line under Pi's, Kiro's, or Cline's row while it has plugins whose skills Kitling
/// can't read yet: "2 packages. Kitling can't see the skills they add yet". Kitling neither
/// shows those skills as loaded nor offers to uninstall them.
pub(crate) fn unread_plugins_line(harness: HarnessId, count: usize) -> Option<String> {
    let (one, many) = match harness {
        HarnessId::Pi => ("package", "packages"),
        HarnessId::Kiro => ("power", "powers"),
        HarnessId::Cline => ("plugin", "plugins"),
        _ => return None,
    };
    Some(match count {
        0 => return None,
        1 => format!("1 {one}. Kitling can't see the skills it adds yet"),
        count => format!("{count} {many}. Kitling can't see the skills they add yet"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_app::supervisor::{Detection, HarnessAvailability};
    use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};

    #[test]
    fn unread_plugins_are_counted_in_each_harnesses_own_word() {
        assert_eq!(
            unread_plugins_line(HarnessId::Pi, 2).as_deref(),
            Some("2 packages. Kitling can't see the skills they add yet")
        );
        assert_eq!(
            unread_plugins_line(HarnessId::Kiro, 1).as_deref(),
            Some("1 power. Kitling can't see the skills it adds yet")
        );
        assert_eq!(
            unread_plugins_line(HarnessId::Cline, 3).as_deref(),
            Some("3 plugins. Kitling can't see the skills they add yet")
        );
        assert_eq!(unread_plugins_line(HarnessId::Cline, 0), None);
        assert_eq!(unread_plugins_line(HarnessId::ClaudeCode, 2), None);
    }

    fn unfollowable_plugin(
        name: &str,
        marketplace: &str,
        reason: UnfollowableReason,
    ) -> engine::plugin_provision::UnfollowablePlugin {
        engine::plugin_provision::UnfollowablePlugin {
            plugin: name.to_owned(),
            marketplace: marketplace.to_owned(),
            reason,
        }
    }

    #[test]
    fn the_plugins_line_counts_library_waiting_and_staying() {
        let summary = |in_library, unfollowable| HarnessPluginSummary {
            in_library,
            unfollowable,
        };
        let local = |name| unfollowable_plugin(name, "my-tools", UnfollowableReason::NoRepository);
        let waiting = |name| unfollowable_plugin(name, "aiguide", UnfollowableReason::NoCommit);
        assert_eq!(plugins_line(HarnessId::Codex, &summary(0, vec![])), None);
        assert_eq!(
            plugins_line(HarnessId::ClaudeCode, &summary(1, vec![])).as_deref(),
            Some("1 plugin in your Library")
        );
        assert_eq!(
            plugins_line(
                HarnessId::ClaudeCode,
                &summary(22, vec![local("a"), local("b")])
            )
            .as_deref(),
            Some("22 plugins in your Library, 2 stay in Claude Code")
        );
        assert_eq!(
            plugins_line(
                HarnessId::ClaudeCode,
                &summary(1, vec![local("scratchpad")])
            )
            .as_deref(),
            Some("1 plugin in your Library, 1 stays in Claude Code")
        );
        assert_eq!(
            plugins_line(HarnessId::Codex, &summary(0, vec![local("scratchpad")])).as_deref(),
            Some("1 plugin stays in Codex")
        );
        assert_eq!(
            plugins_line(HarnessId::Codex, &summary(0, vec![local("a"), local("b")])).as_deref(),
            Some("2 plugins stay in Codex")
        );
        assert_eq!(
            plugins_line(HarnessId::Codex, &summary(0, vec![waiting("pg")])).as_deref(),
            Some("1 plugin waiting for automatic checks")
        );
        assert_eq!(
            plugins_line(
                HarnessId::ClaudeCode,
                &summary(
                    2,
                    vec![local("a"), local("b"), waiting("pg"), waiting("sql")]
                )
            )
            .as_deref(),
            Some(
                "2 plugins in your Library, 2 waiting for automatic checks, 2 stay in Claude Code"
            )
        );
    }

    #[test]
    fn plugin_details_group_by_reason_and_marketplace() {
        let summary = HarnessPluginSummary {
            in_library: 2,
            unfollowable: vec![
                unfollowable_plugin("b", "my-tools", UnfollowableReason::NoRepository),
                unfollowable_plugin("a", "my-tools", UnfollowableReason::NoRepository),
                unfollowable_plugin("pg", "aiguide", UnfollowableReason::NoCommit),
                unfollowable_plugin("sql", "aiguide", UnfollowableReason::NoCommit),
            ],
        };
        assert_eq!(
            plugin_detail_groups(&summary),
            vec![
                PluginDetailGroup {
                    reason: UnfollowableReason::NoCommit,
                    marketplaces: vec!["aiguide: pg, sql".into()],
                },
                PluginDetailGroup {
                    reason: UnfollowableReason::NoRepository,
                    marketplaces: vec!["my-tools: b, a".into()],
                },
            ]
        );
    }

    #[test]
    fn waiting_plugins_explain_what_they_wait_for() {
        assert_eq!(
            plugin_detail_explanation(UnfollowableReason::NoCommit, true),
            WAITING_FOR_NEXT_CHECK_NOTE
        );
        assert_eq!(
            plugin_detail_explanation(UnfollowableReason::NoCommit, false),
            WAITING_FOR_CHECKS_NOTE
        );
        assert_eq!(
            plugin_detail_explanation(UnfollowableReason::NoRepository, true),
            LOCAL_MARKETPLACE_NOTE
        );
    }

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
            "Yours, in ~/.hermes/skills"
        );
        assert_eq!(
            your_own_description("~/.hermes/skills", true),
            "Yours, in ~/.hermes/skills. Takes effect when Kitling restarts"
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
    fn an_installed_harness_says_its_folder_when_on_and_that_it_was_found_when_off() {
        for ((enabled, folder, skills_only), status) in [
            (
                (true, Some("~/.claude (default)"), false),
                "~/.claude (default)",
            ),
            ((true, None, false), "On"),
            (
                (true, Some("~/.gemini (default)"), true),
                "~/.gemini (default), skills only",
            ),
            (
                (false, Some("~/.claude (default)"), false),
                "Found on this Mac",
            ),
            ((false, None, false), "Found on this Mac"),
            (
                (false, Some("~/.gemini (default)"), true),
                "Found on this Mac, skills only",
            ),
        ] {
            assert_eq!(
                installed_status(enabled, folder, skills_only),
                status,
                "enabled {enabled}, folder {folder:?}, skills only {skills_only}"
            );
        }
        assert_eq!(not_installed_status(false), None);
        assert_eq!(
            missing_status(true),
            "Not found on this Mac, still enabled. Skills only"
        );
        assert_eq!(
            other_supported_label(8, false),
            "Other supported harnesses (8)"
        );
        assert_eq!(other_supported_label(13, true), "Supported harnesses (13)");
    }

    #[test]
    fn harnesses_group_by_whether_they_are_on_this_mac_with_missing_ones_last() {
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
        let (on_this_mac, not_installed) = installation_groups(
            &catalog,
            &HarnessAvailability::for_test(read_model, Detection::Landed),
        );
        assert_eq!(
            on_this_mac,
            [
                HarnessId::ClaudeCode,
                HarnessId::Codex,
                HarnessId::Copilot,
                HarnessId::Kiro,
                // Still on but not found: last.
                HarnessId::DeepSeek,
            ]
        );
        assert_eq!(
            not_installed,
            [
                HarnessId::Cursor,
                HarnessId::OpenCode,
                HarnessId::Pi,
                HarnessId::Antigravity,
                HarnessId::Omp,
                HarnessId::Gemini,
                HarnessId::Cline,
                HarnessId::Amp,
            ]
        );
    }
}
