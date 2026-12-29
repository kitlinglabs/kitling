//! Presentation-wide copy helpers shared by independent routes.

use chrono::{DateTime, Local, NaiveDateTime};
use desktop_app::library_session::LibraryWatchStatusError;
use desktop_app::preference_writer::PreferenceError;
use domain::harness::HarnessId;
use engine::errors::RequestError;
use runtime::errors::RequestQueue;
use runtime::errors::SupervisorError;
use runtime::outcomes::{CreatedResourceDelivery, LibraryMutationError};

pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const TRY_AGAIN: &str = "Try again";
pub(crate) const FINISH_SETUP: &str = "Finish setup";
pub(crate) const BROWSE_DISCOVER: &str = "Browse Discover";
pub(crate) const CHOOSE_HARNESSES: &str = "Choose harnesses";
/// A page empty because Setup is not confirmed, whose content comes from the AI harnesses.
pub(crate) const CHOOSE_YOUR_HARNESSES: &str = "Choose your AI harnesses";
pub(crate) const CHOOSE_YOUR_HARNESSES_DETAIL: &str =
    "Kitling brings in your skills, agents and instructions from them.";
/// An Undo or restore refused because the skill changed after the change it would undo.
pub(crate) const CHANGED_SINCE: &str = "This skill changed since. Use Version history to go back.";

pub(crate) fn counted(
    count: impl TryInto<u64> + std::fmt::Display + Copy,
    one: &str,
    many: &str,
) -> String {
    let singular = count.try_into().ok() == Some(1);
    format!("{count} {}", if singular { one } else { many })
}

/// `text` starting with a capital, for a phrase that opens a line.
pub(crate) fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

pub(crate) const fn submission_error_message(
    error: desktop_app::library_session::LibraryMutationSubmissionError,
) -> &'static str {
    match error {
        desktop_app::library_session::LibraryMutationSubmissionError::LibraryUnavailable => {
            "Your Library is still loading. Try again in a moment."
        }
        desktop_app::library_session::LibraryMutationSubmissionError::LibraryBusy => {
            "Your Library is busy. Try again in a moment."
        }
    }
}

pub(crate) fn draft_failure_message(
    failure: &desktop_app::resource_edit_session::drafts::DraftFailure,
) -> String {
    use desktop_app::resource_edit_session::drafts::{DraftFailure, DraftOperation};
    match failure {
        DraftFailure::LibraryBusy(DraftOperation::Save) => {
            "Your Library is busy. The draft was not saved.".to_owned()
        }
        DraftFailure::LibraryBusy(DraftOperation::Clear) => {
            "Your Library is busy. The local draft was not cleared.".to_owned()
        }
        DraftFailure::NewerDraftSaved => {
            "A newer local draft is already saved. Review this editor before saving.".to_owned()
        }
        DraftFailure::Message(message) => message.clone(),
    }
}

pub(crate) fn request_error_message(error: &RequestError) -> String {
    tracing::debug!(%error, "library request failed");
    match error {
        RequestError::Superseded => "A newer request replaced this one.".to_owned(),
        RequestError::Cancelled => "This action was cancelled.".to_owned(),
        RequestError::Stale { .. } => {
            "This changed after it was opened. Refresh and try again.".to_owned()
        }
        RequestError::Invalid { .. } => {
            "Kitling couldn’t use that selection. Refresh and try again.".to_owned()
        }
        RequestError::Busy { .. } => {
            "Kitling is busy with other Library work. Try again in a moment.".to_owned()
        }
        RequestError::Storage { detail } => {
            format!("The Library couldn’t be read or saved: {detail}")
        }
        RequestError::Unexpected { .. } => "Something went wrong. Try again.".to_owned(),
        RequestError::Unusable => {
            "Kitling stopped using this Library after an internal error. Quit and reopen Kitling."
                .to_owned()
        }
    }
}

pub(crate) fn harness_spec_warning(
    rejected: &engine::harness_catalog::RejectedHarnessSpec,
) -> gpui::SharedString {
    use engine::harness_catalog::RejectedHarnessSpec;
    match rejected {
        RejectedHarnessSpec::Unreadable { path } => format!(
            "Kitling couldn’t read the Harness spec {}. It was skipped.",
            path.display()
        ),
        RejectedHarnessSpec::Parse { origin, message } => {
            format!("The Harness spec {origin} isn’t valid TOML and was skipped: {message}")
        }
        RejectedHarnessSpec::Invalid { id, message } => {
            format!("The Harness spec “{id}” was skipped: {message}")
        }
        RejectedHarnessSpec::DuplicateId(id) => {
            format!(
                "The Harness spec “{id}” was skipped because another spec already uses that id."
            )
        }
    }
    .into()
}

pub(crate) fn harness_folder_line(
    harness: HarnessId,
    read_model: &engine::harness_catalog::HarnessConfigurationReadModel,
) -> Option<String> {
    let state = read_model
        .harnesses
        .iter()
        .find(|state| state.harness == harness)?;
    let folder = state.folder.as_deref()?;
    Some(state.folder_from_env.as_deref().map_or_else(
        || format!("{folder} (default)"),
        |variable| format!("{folder} (from {variable})"),
    ))
}

pub(crate) fn broken_link_lines(
    harness: HarnessId,
    read_model: &engine::harness_catalog::HarnessConfigurationReadModel,
    folders: &[(std::path::PathBuf, usize)],
    display: impl Fn(&std::path::Path) -> String,
) -> Vec<(String, std::path::PathBuf)> {
    let Some(root) = read_model
        .harnesses
        .iter()
        .find(|state| state.harness == harness)
        .and_then(|state| state.folder.as_deref())
    else {
        return Vec::new();
    };
    folders
        .iter()
        .filter_map(|(folder, count)| {
            let shown = display(folder);
            let inside = shown == root
                || shown
                    .strip_prefix(root)
                    .is_some_and(|rest| rest.starts_with('/'));
            inside.then(|| {
                let links = if *count == 1 { "link" } else { "links" };
                (format!("{count} broken {links} in {shown}"), folder.clone())
            })
        })
        .collect()
}

pub(crate) fn root_change_notice(
    change: &engine::harness_catalog::TargetRootChange,
) -> (String, String) {
    let name = runtime::harness_catalog::display_name(change.harness);
    (
        format!("{name}’s folder changed"),
        format!(
            "Kitling last delivered to {} and {name} now reads {}. Nothing is delivered there \
             until you choose.",
            change.previous, change.current
        ),
    )
}

pub(crate) fn still_gets_skills_line(
    harness: HarnessId,
    catalog: &engine::harness_catalog::HarnessCatalog,
    read_model: &engine::harness_catalog::HarnessConfigurationReadModel,
) -> Option<String> {
    let state = |harness: HarnessId| {
        read_model
            .harnesses
            .iter()
            .find(|state| state.harness == harness)
    };
    let reader = state(harness)?;
    if !reader.detected || (reader.enabled && !harness.is_skills_only()) {
        return None;
    }
    let active_writers_into_its_folder: Vec<&str> = catalog
        .harnesses
        .iter()
        .filter_map(|writer| {
            let shared = writer.shared_skill_folder.as_ref()?;
            (writer.harness != harness
                && shared.readers.contains(&harness)
                && state(writer.harness).is_some_and(|state| state.active))
            .then_some(writer.display_name)
        })
        .collect();
    if active_writers_into_its_folder.is_empty() {
        return None;
    }
    let writers = crate::presenters::join_names(&active_writers_into_its_folder);
    Some(if reader.enabled {
        format!("Also gets skills via {writers}")
    } else {
        format!("Gets skills via {writers}")
    })
}

/// Why the eval setup shown isn't stored, until a later save is.
pub(crate) fn eval_setup_error(cx: &gpui::App) -> Option<gpui::SharedString> {
    let (_, error) = desktop_app::preference_writer::current_eval_setup(cx);
    error.map(|error| preference_error_message(&error).into())
}

pub(crate) fn preference_error_message(error: &PreferenceError) -> String {
    match error {
        PreferenceError::Load(detail) | PreferenceError::Save(detail) => detail.clone(),
        PreferenceError::NotQueued => {
            "The preference could not be queued for saving. Try again in a moment.".to_owned()
        }
        PreferenceError::LoginChange(detail) => {
            format!("Couldn’t change the login setting: {detail}")
        }
        PreferenceError::LoginRollback { save, rollback } => format!(
            "Couldn’t save the login setting: {save}. Restoring the previous login setting also failed: {rollback}. Check the login setting before trying again."
        ),
    }
}

pub(crate) const LIBRARY_REOPENING: &str = "Your Library is reopening. Try again in a moment.";
pub(crate) const LIBRARY_BUSY: &str = "Your Library is busy. Try again in a moment.";

pub(crate) fn supervisor_error_message(error: &SupervisorError) -> String {
    match error {
        SupervisorError::Request(error) => request_error_message(error),
        SupervisorError::ShuttingDown => "Kitling is quitting.".to_owned(),
        SupervisorError::LibraryNotRegistered | SupervisorError::RegistrationLost => {
            "This Library is no longer open.".to_owned()
        }
        SupervisorError::LibraryInUse(_) => {
            "This Library is open in another copy of Kitling. Close it there, then try again."
                .to_owned()
        }
        SupervisorError::NewerLibrary(_) => {
            "A newer version of Kitling has used this Library. Update Kitling to open it."
                .to_owned()
        }
        SupervisorError::SyncedFolder(_) => {
            "Kitling can’t keep its Library in a folder a sync service mirrors.".to_owned()
        }
        SupervisorError::CopiedLibrary { .. } => {
            "This folder is a copy of a Library that’s already open.".to_owned()
        }
        SupervisorError::WatchUnavailable(_) => {
            "Kitling couldn’t watch this Library for changes.".to_owned()
        }
        SupervisorError::LibraryUnavailable(_) | SupervisorError::CoordinatorUnavailable(_) => {
            "Kitling couldn’t open this Library.".to_owned()
        }
        SupervisorError::QueueFull(queue) => {
            let label = match queue {
                RequestQueue::Resource => "Resource",
                RequestQueue::Prompt => "Prompt",
                RequestQueue::Context => "Context",
            };
            format!("Too many {label} requests are waiting. Try again in a moment.")
        }
        SupervisorError::MismatchedQuery => {
            "The query returned a different item or collection.".to_owned()
        }
        SupervisorError::Content { detail } | SupervisorError::ContentRejected { detail, .. } => {
            detail.clone()
        }
    }
}

pub(crate) fn user_operation_error(action: &str, technical_error: &str) -> String {
    tracing::warn!(action, error = technical_error, "operation failed");
    operation_failure_message(action)
}

pub(crate) fn operation_failure_message(action: &str) -> String {
    format!("Couldn’t {action}. Try again.")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResourceSaveFailure {
    NameTaken(String),
    Other(String),
}

impl ResourceSaveFailure {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::NameTaken(message) | Self::Other(message) => message,
        }
    }
}

pub(crate) fn resource_save_failure(
    error: &LibraryMutationError,
    kind: Option<domain::resource::ResourceKind>,
    name: &str,
) -> ResourceSaveFailure {
    use domain::resource::ResourceKind;
    if error.taken_name().is_some() {
        let noun = match kind {
            Some(ResourceKind::Skill) => "A skill",
            Some(ResourceKind::Agent) => "An agent",
            Some(ResourceKind::Command) => "A command",
            Some(ResourceKind::Instruction) => "An instruction",
            None => "A resource",
        };
        return ResourceSaveFailure::NameTaken(format!(
            "{noun} named “{}” already exists.",
            name.trim()
        ));
    }
    ResourceSaveFailure::Other(user_operation_error("save this item", error))
}

pub(crate) const fn library_watch_error_message(error: LibraryWatchStatusError) -> &'static str {
    match error {
        LibraryWatchStatusError::MissingLibraryPath => {
            "Automatic refresh is unavailable without a library path."
        }
        LibraryWatchStatusError::RegistrationFailed => {
            "Couldn’t refresh right now. Your existing Library is still available."
        }
        LibraryWatchStatusError::RefreshFailed => {
            "Couldn’t refresh right now. Your existing Library is still available. Try again."
        }
        LibraryWatchStatusError::Unusable => {
            "Kitling stopped using this Library after an internal error. Quit and reopen Kitling."
        }
    }
}

#[must_use]
pub fn display_scan_timestamp(timestamp: &str) -> String {
    timestamp
        .trim_end_matches('Z')
        .replace('T', " ")
        .replace("+00:00", " UTC")
}

#[must_use]
pub fn source_scan_last_checked_label(timestamp: &str) -> String {
    format!("Last checked {}", display_scan_timestamp(timestamp))
}

fn parse_scan_timestamp(timestamp: &str) -> Option<DateTime<Local>> {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(timestamp) {
        return Some(parsed.with_timezone(&Local));
    }
    let naive = timestamp.trim_end_matches(" UTC");
    NaiveDateTime::parse_from_str(naive, "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .map(|naive| naive.and_utc().with_timezone(&Local))
}

pub(crate) fn display_settings_scan_timestamp(timestamp: &str) -> String {
    settings_scan_timestamp_at(timestamp, Local::now())
}

pub(crate) fn settings_last_checked_label(status: &str) -> String {
    status.strip_prefix("Last checked ").map_or_else(
        || status.to_owned(),
        |timestamp| {
            format!(
                "Last checked {}",
                display_settings_scan_timestamp(timestamp)
            )
        },
    )
}

fn settings_scan_timestamp_at(timestamp: &str, now: DateTime<Local>) -> String {
    let Some(local) = parse_scan_timestamp(timestamp) else {
        return display_scan_timestamp(timestamp);
    };

    let hour = local.format("%I").to_string();
    let clock = format!("{}:{}", hour.trim_start_matches('0'), local.format("%M %p"));

    if local.date_naive() == now.date_naive() {
        format!("Today at {clock}")
    } else {
        format!("{} at {clock}", local.format("%Y-%m-%d"))
    }
}

pub(crate) use runtime::harness_catalog::join_names;

pub(crate) fn grouped_count(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// Who asked, in plain words: "Claude Code agent" for `agent:claude-code`, "Terminal" for
/// `cli:terminal`, "<name> agent" or "<name> (command line)" otherwise. Untrusted names are shown
/// visibly.
pub(crate) fn actor_display(actor: &str) -> String {
    if let Some(agent) = actor.strip_prefix("agent:") {
        return domain::harness::HarnessId::parse(agent).map_or_else(
            |_| format!("{} agent", domain::trust::visible_text(agent)),
            |harness| format!("{} agent", runtime::harness_catalog::display_name(harness)),
        );
    }
    match actor.strip_prefix("cli:") {
        Some("terminal") => "Terminal".to_owned(),
        Some(name) => format!("{} (command line)", domain::trust::visible_text(name)),
        None if actor == "app" => "You".to_owned(),
        None => domain::trust::visible_text(actor),
    }
}

pub(crate) const CREATED_PROVIDED_BY_PLUGIN: &str =
    "Created. Your AI harnesses load it from a plugin.";
pub(crate) const CREATED_AWAITING_PLUGIN_CHECK: &str =
    "Created. It reaches your AI harnesses once Kitling has checked their plugins.";

/// "Saved to your Library. Codex wasn't updated."; `None` when no harness was left out.
pub(crate) fn saved_but_not_updated(harnesses: &[&str]) -> Option<String> {
    let verb = match harnesses {
        [] => return None,
        [_] => "wasn’t",
        _ => "weren’t",
    };
    let names = crate::presenters::join_names(harnesses);
    Some(format!("Saved to your Library. {names} {verb} updated."))
}

/// What saving new instructions says when a harness did not get them.
pub(crate) fn instructions_not_updated(delivery: &CreatedResourceDelivery) -> Option<String> {
    let CreatedResourceDelivery::Attempted(outcome) = delivery else {
        return created_resource_delivery_warning(delivery);
    };
    let mut names = outcome
        .collisions
        .iter()
        .chain(&outcome.failed)
        .map(|harness| runtime::harness_catalog::display_name(*harness))
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    saved_but_not_updated(&names)
}

pub(crate) fn created_resource_delivery_warning(
    delivery: &CreatedResourceDelivery,
) -> Option<String> {
    let names = |harnesses: &[HarnessId]| {
        let mut names = harnesses
            .iter()
            .map(|harness| runtime::harness_catalog::display_name(*harness))
            .collect::<Vec<_>>();
        names.sort_unstable();
        names.dedup();
        names.join(", ")
    };
    match delivery {
        CreatedResourceDelivery::Unverified => Some(
            "Resource saved, but Harness delivery could not be verified. Open and save the Resource again to retry."
                .to_owned(),
        ),
        CreatedResourceDelivery::NoCompatibleHarness => Some(
            "Resource saved to Library. Enable a compatible Harness in Settings > Harnesses to make it available."
                .to_owned(),
        ),
        CreatedResourceDelivery::FolderChanged => Some(
            "Resource saved to Library. Nothing is delivered to a harness whose folder changed until you choose which folder to use."
                .to_owned(),
        ),
        CreatedResourceDelivery::ProvidedByPlugin
        | CreatedResourceDelivery::AwaitingPluginCheck => None,
        CreatedResourceDelivery::Attempted(outcome) => {
            let mut warnings = Vec::new();
            if !outcome.collisions.is_empty() {
                warnings.push(format!(
                    "{} already has a file at this name. Rename this Resource and save it again.",
                    names(&outcome.collisions)
                ));
            }
            if !outcome.failed.is_empty() {
                warnings.push(format!(
                    "Delivery to {} could not finish. Open and save the Resource again to retry.",
                    names(&outcome.failed)
                ));
            }
            (!warnings.is_empty()).then(|| format!("Resource saved. {}", warnings.join(" ")))
        }
    }
}

/// A page whose content comes from the AI harnesses Kitling delivers to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HarnessPage {
    Usage,
    Evals,
}

/// What a [`HarnessPage`]'s empty state's one button does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EmptyStateAction {
    FinishSetup,
    ChooseHarnesses,
    NewSkill,
}

impl EmptyStateAction {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::FinishSetup => FINISH_SETUP,
            Self::ChooseHarnesses => CHOOSE_HARNESSES,
            Self::NewSkill => NEW_SKILL,
        }
    }
}

/// The centred empty state a [`HarnessPage`] shows in place of its body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HarnessPageEmpty {
    pub(crate) title: &'static str,
    pub(crate) description: &'static str,
    pub(crate) action: EmptyStateAction,
}

pub(crate) const NEW_SKILL: &str = "New skill";
pub(crate) const NO_HARNESS_CHOSEN: &str = "No AI harness chosen";
const USAGE_FROM_HARNESSES: &str = "Usage comes from the AI harnesses Kitling delivers to.";
const EVALS_RUN_IN_A_HARNESS: &str = "Evals run your skills in an AI harness you’ve chosen.";

/// What `page` shows instead of its body for `stage`: until Setup delivers anywhere, that a
/// harness is needed; once it does, that there is nothing yet when `nothing_yet` (for Usage, an
/// empty Library; for Evals, no skill). `None` when the page shows as usual.
pub(crate) const fn harness_page_empty(
    page: HarnessPage,
    stage: desktop_app::setup_stage::SetupStage,
    nothing_yet: bool,
) -> Option<HarnessPageEmpty> {
    use desktop_app::setup_stage::SetupStage;
    let description = match page {
        HarnessPage::Usage => USAGE_FROM_HARNESSES,
        HarnessPage::Evals => EVALS_RUN_IN_A_HARNESS,
    };
    match stage {
        SetupStage::NotSetUp => Some(HarnessPageEmpty {
            title: CHOOSE_YOUR_HARNESSES,
            description,
            action: EmptyStateAction::FinishSetup,
        }),
        SetupStage::LibraryOnly => Some(HarnessPageEmpty {
            title: NO_HARNESS_CHOSEN,
            description,
            action: EmptyStateAction::ChooseHarnesses,
        }),
        SetupStage::Delivering if !nothing_yet => None,
        SetupStage::Delivering => Some(match page {
            HarnessPage::Usage => HarnessPageEmpty {
                title: "No usage yet",
                description: "Add skills, agents or commands to your Library and Kitling shows \
                              how often your AI harnesses use them.",
                action: EmptyStateAction::NewSkill,
            },
            HarnessPage::Evals => HarnessPageEmpty {
                title: "No skills to evaluate yet",
                description: "Evals test your skills in your AI harnesses. Add a skill and \
                              Kitling drafts an eval for it.",
                action: EmptyStateAction::NewSkill,
            },
        }),
    }
}

/// What a page empty for want of what the harnesses bring in (Instructions, or a Project's
/// page) says before Setup is confirmed: its heading and line, with Finish setup. `None` once
/// Setup is confirmed, and while the page has anything on it.
pub(crate) fn setup_empty_copy(
    stage: desktop_app::setup_stage::SetupStage,
    page_is_empty: bool,
) -> Option<(&'static str, &'static str)> {
    (page_is_empty && stage == desktop_app::setup_stage::SetupStage::NotSetUp)
        .then_some((CHOOSE_YOUR_HARNESSES, CHOOSE_YOUR_HARNESSES_DETAIL))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_page_offers_to_finish_setup_only_before_it_is_confirmed() {
        use desktop_app::setup_stage::SetupStage::{Delivering, LibraryOnly, NotSetUp};
        let copy = Some((
            "Choose your AI harnesses",
            "Kitling brings in your skills, agents and instructions from them.",
        ));
        for ((stage, empty), expected) in [
            ((NotSetUp, true), copy),
            ((NotSetUp, false), None),
            ((LibraryOnly, true), None),
            ((Delivering, true), None),
        ] {
            assert_eq!(
                setup_empty_copy(stage, empty),
                expected,
                "{stage:?}, empty {empty}"
            );
        }
    }

    #[test]
    fn usage_and_evals_say_what_they_need_by_stage() {
        use EmptyStateAction::{ChooseHarnesses, FinishSetup, NewSkill};
        use HarnessPage::{Evals, Usage};
        use desktop_app::setup_stage::SetupStage::{Delivering, LibraryOnly, NotSetUp};
        let usage = "Usage comes from the AI harnesses Kitling delivers to.";
        let evals = "Evals run your skills in an AI harness you’ve chosen.";
        let shown = |title, description, action: EmptyStateAction| {
            Some((title, description, action.label()))
        };
        for ((page, stage, nothing_yet), expected) in [
            (
                (Usage, NotSetUp, false),
                shown("Choose your AI harnesses", usage, FinishSetup),
            ),
            (
                (Usage, NotSetUp, true),
                shown("Choose your AI harnesses", usage, FinishSetup),
            ),
            (
                (Usage, LibraryOnly, false),
                shown("No AI harness chosen", usage, ChooseHarnesses),
            ),
            (
                (Usage, Delivering, true),
                shown(
                    "No usage yet",
                    "Add skills, agents or commands to your Library and Kitling shows how often \
                     your AI harnesses use them.",
                    NewSkill,
                ),
            ),
            ((Usage, Delivering, false), None),
            (
                (Evals, NotSetUp, false),
                shown("Choose your AI harnesses", evals, FinishSetup),
            ),
            (
                (Evals, LibraryOnly, true),
                shown("No AI harness chosen", evals, ChooseHarnesses),
            ),
            (
                (Evals, Delivering, true),
                shown(
                    "No skills to evaluate yet",
                    "Evals test your skills in your AI harnesses. Add a skill and Kitling \
                     drafts an eval for it.",
                    NewSkill,
                ),
            ),
            ((Evals, Delivering, false), None),
        ] {
            assert_eq!(
                harness_page_empty(page, stage, nothing_yet).map(|empty| (
                    empty.title,
                    empty.description,
                    empty.action.label()
                )),
                expected,
                "{page:?}, {stage:?}, nothing yet {nothing_yet}"
            );
        }
        assert_eq!(
            [
                FinishSetup.label(),
                ChooseHarnesses.label(),
                NewSkill.label()
            ],
            ["Finish setup", "Choose harnesses", "New skill"]
        );
    }

    #[test]
    fn scan_timestamps_are_readable_without_changing_the_scan_identity() {
        assert_eq!(
            display_scan_timestamp("2026-08-11T13:58:00.000+00:00"),
            "2026-08-11 13:58:00.000 UTC"
        );
        assert_eq!(
            source_scan_last_checked_label("2026-08-11T13:58:00.000+00:00"),
            "Last checked 2026-08-11 13:58:00.000 UTC"
        );
    }

    #[test]
    fn a_harness_folder_line_names_where_it_came_from() {
        use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};
        let state = |folder: &str, from_env: Option<&str>| HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: vec![DeviceHarnessState {
                harness: HarnessId::Codex,
                detected: true,
                enabled: true,
                active: true,
                folder: Some(folder.to_owned()),
                folder_from_env: from_env.map(str::to_owned),
            }],
        };
        assert_eq!(
            harness_folder_line(HarnessId::Codex, &state("~/.codex", None)).as_deref(),
            Some("~/.codex (default)")
        );
        assert_eq!(
            harness_folder_line(HarnessId::Codex, &state("~/work/codex", Some("CODEX_HOME")))
                .as_deref(),
            Some("~/work/codex (from CODEX_HOME)")
        );
        assert_eq!(
            harness_folder_line(HarnessId::Pi, &state("~/.codex", None)),
            None
        );
    }

    #[test]
    fn broken_links_are_counted_under_their_harness() {
        use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};
        let read_model = HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: vec![DeviceHarnessState {
                harness: HarnessId::Pi,
                detected: true,
                enabled: true,
                active: true,
                folder: Some("~/.pi/agent".to_owned()),
                folder_from_env: None,
            }],
        };
        let folders = [
            (std::path::PathBuf::from("/h/.pi/agent/skills"), 2),
            (std::path::PathBuf::from("/h/.pi/agent-old"), 1),
            (std::path::PathBuf::from("/h/.codex/skills"), 1),
        ];
        let display = |path: &std::path::Path| {
            format!("~{}", path.to_string_lossy().trim_start_matches("/h"))
        };
        assert_eq!(
            broken_link_lines(HarnessId::Pi, &read_model, &folders, display),
            [(
                "2 broken links in ~/.pi/agent/skills".to_owned(),
                std::path::PathBuf::from("/h/.pi/agent/skills")
            )]
        );
        assert!(broken_link_lines(HarnessId::Codex, &read_model, &folders, display).is_empty());
    }

    #[test]
    fn only_a_turned_off_reader_of_an_active_writers_folder_still_gets_skills() {
        use engine::harness_catalog::{
            DeviceHarnessState, HarnessCatalog, HarnessCatalogEntry, HarnessConfigurationReadModel,
            SharedSkillFolder,
        };
        let entry = |harness, display_name, shared_skill_folder| HarnessCatalogEntry {
            harness,
            display_name,
            install_url: None,
            kinds: Vec::new(),
            shared_skill_folder,
        };
        let catalog = HarnessCatalog {
            harnesses: vec![
                entry(
                    HarnessId::Codex,
                    "Codex",
                    Some(SharedSkillFolder {
                        folder: "~/.agents/skills".into(),
                        readers: vec![
                            HarnessId::Cursor,
                            HarnessId::DeepSeek,
                            HarnessId::Pi,
                            HarnessId::Gemini,
                        ],
                    }),
                ),
                entry(HarnessId::Cursor, "Cursor", None),
                entry(HarnessId::DeepSeek, "DeepSeek", None),
                entry(HarnessId::Pi, "Pi", None),
                entry(HarnessId::Gemini, "Gemini CLI", None),
            ],
            rejected: Vec::new(),
        };
        let read_model = |states: &[(HarnessId, bool, bool)]| HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: states
                .iter()
                .map(|&(harness, detected, enabled)| DeviceHarnessState {
                    harness,
                    detected,
                    enabled,
                    active: detected && enabled,
                    folder: None,
                    folder_from_env: None,
                })
                .collect(),
        };
        let codex_on = read_model(&[
            (HarnessId::Codex, true, true),
            (HarnessId::Cursor, true, false),
            (HarnessId::DeepSeek, true, true),
            (HarnessId::Pi, false, false),
            (HarnessId::Gemini, true, true),
        ]);
        let line = |harness, model: &HarnessConfigurationReadModel| {
            still_gets_skills_line(harness, &catalog, model)
        };
        assert_eq!(
            line(HarnessId::Cursor, &codex_on).as_deref(),
            Some("Gets skills via Codex")
        );
        for harness in [HarnessId::Codex, HarnessId::DeepSeek, HarnessId::Pi] {
            assert_eq!(
                line(harness, &codex_on),
                None,
                "the writer, a reader that is on, and a reader not installed say nothing: \
                 {harness:?}"
            );
        }
        assert_eq!(
            line(HarnessId::Gemini, &codex_on).as_deref(),
            Some("Also gets skills via Codex"),
            "a skills-only reader that is on gets them there too"
        );
        let codex_off = read_model(&[
            (HarnessId::Codex, true, false),
            (HarnessId::Cursor, true, false),
            (HarnessId::Gemini, true, true),
        ]);
        for harness in [HarnessId::Cursor, HarnessId::Gemini] {
            assert_eq!(
                line(harness, &codex_off),
                None,
                "nothing is written there while the writer is off: {harness:?}"
            );
        }
    }

    #[test]
    fn a_reader_of_two_active_writers_folders_names_both() {
        use engine::harness_catalog::{
            DeviceHarnessState, HarnessCatalog, HarnessCatalogEntry, HarnessConfigurationReadModel,
            SharedSkillFolder,
        };
        let writer = |harness, display_name, folder: &str| HarnessCatalogEntry {
            harness,
            display_name,
            install_url: None,
            kinds: Vec::new(),
            shared_skill_folder: Some(SharedSkillFolder {
                folder: folder.into(),
                readers: vec![HarnessId::Cursor],
            }),
        };
        let catalog = HarnessCatalog {
            harnesses: vec![
                writer(HarnessId::ClaudeCode, "Claude Code", "~/.claude/skills"),
                writer(HarnessId::Codex, "Codex", "~/.agents/skills"),
            ],
            rejected: Vec::new(),
        };
        let state = |harness, enabled| DeviceHarnessState {
            harness,
            detected: true,
            enabled,
            active: enabled,
            folder: None,
            folder_from_env: None,
        };
        let read_model = HarnessConfigurationReadModel {
            confirmed: true,
            harnesses: vec![
                state(HarnessId::ClaudeCode, true),
                state(HarnessId::Codex, true),
                state(HarnessId::Cursor, false),
            ],
        };
        assert_eq!(
            still_gets_skills_line(HarnessId::Cursor, &catalog, &read_model).as_deref(),
            Some("Gets skills via Claude Code and Codex")
        );
    }

    #[test]
    fn a_taken_name_names_the_clash_and_other_refusals_stay_generic() {
        use domain::resource::ResourceKind;
        let taken = LibraryMutationError::name_taken(domain::resource::ResourceNameTaken {
            id: desktop_app::test_id("resource-docs-writer"),
            slug: desktop_app::test_id("docs-writer"),
            kind: ResourceKind::Agent,
        });
        assert_eq!(
            resource_save_failure(&taken, Some(ResourceKind::Agent), " Docs Writer "),
            ResourceSaveFailure::NameTaken("An agent named “Docs Writer” already exists.".into())
        );
        assert_eq!(
            resource_save_failure(&LibraryMutationError::rejected("disk full"), None, "Review"),
            ResourceSaveFailure::Other("Couldn’t save this item. Try again.".into())
        );
        assert_eq!(
            resource_save_failure(
                &LibraryMutationError::rejected("A resource with this name already exists"),
                None,
                "Review"
            ),
            ResourceSaveFailure::Other("Couldn’t save this item. Try again.".into()),
            "only the typed refusal names the clash"
        );
        assert_eq!(
            resource_save_failure(&taken, None, "Review").message(),
            "A resource named “Review” already exists."
        );
    }

    use runtime::outcomes::DeliveryOutcome;

    #[test]
    fn delivery_warning_copy_names_each_harness_once_in_order() {
        let delivery = CreatedResourceDelivery::Attempted(DeliveryOutcome {
            delivered: Vec::new(),
            failed: vec![HarnessId::Codex, HarnessId::ClaudeCode, HarnessId::Codex],
            collisions: vec![HarnessId::Cursor],
        });
        assert_eq!(
            created_resource_delivery_warning(&delivery).as_deref(),
            Some(
                "Resource saved. Cursor already has a file at this name. Rename this Resource and save it again. \
                 Delivery to Claude Code, Codex could not finish. Open and save the Resource again to retry."
            )
        );
    }

    #[test]
    fn instructions_a_harness_did_not_get_are_not_reported_as_saved_there() {
        let attempted = |collisions, failed| {
            super::instructions_not_updated(&CreatedResourceDelivery::Attempted(DeliveryOutcome {
                delivered: Vec::new(),
                failed,
                collisions,
            }))
        };
        assert_eq!(
            attempted(Vec::new(), vec![HarnessId::Codex]).as_deref(),
            Some("Saved to your Library. Codex wasn’t updated.")
        );
        assert_eq!(
            attempted(vec![HarnessId::Cursor], vec![HarnessId::Codex]).as_deref(),
            Some("Saved to your Library. Codex and Cursor weren’t updated.")
        );
        assert_eq!(attempted(Vec::new(), Vec::new()), None);
    }

    #[test]
    fn delivery_warning_copy_is_silent_for_a_complete_delivery() {
        assert_eq!(
            created_resource_delivery_warning(&CreatedResourceDelivery::Attempted(
                DeliveryOutcome::default()
            )),
            None
        );
        assert!(
            created_resource_delivery_warning(&CreatedResourceDelivery::Unverified)
                .is_some_and(|copy| copy.contains("could not be verified"))
        );
        assert!(
            created_resource_delivery_warning(&CreatedResourceDelivery::NoCompatibleHarness)
                .is_some_and(|copy| copy.contains("Settings > Harnesses"))
        );
        assert!(
            created_resource_delivery_warning(&CreatedResourceDelivery::FolderChanged)
                .is_some_and(|copy| copy.contains("folder changed"))
        );
        assert_eq!(
            created_resource_delivery_warning(&CreatedResourceDelivery::ProvidedByPlugin),
            None,
            "a plugin providing the Resource is not a warning"
        );
    }

    #[test]
    fn settings_scan_timestamp_names_today_or_the_date() {
        use chrono::TimeZone as _;
        let local = |day, hour, minute| {
            Local
                .with_ymd_and_hms(2026, 8, day, hour, minute, 0)
                .single()
                .unwrap_or_else(|| panic!("2026-08-{day} {hour}:{minute} is ambiguous here"))
        };
        let scanned = local(23, 15, 4);
        let utc = scanned.with_timezone(&chrono::Utc);
        let stored = [
            scanned.to_rfc3339(),
            utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
        ];
        let label_forms = stored
            .iter()
            .skip(1)
            .map(|stored| display_scan_timestamp(stored));
        for timestamp in stored.iter().cloned().chain(label_forms) {
            for (now, expected) in [
                (local(23, 23, 59), "Today at 3:04 PM"),
                (local(24, 0, 1), "2026-08-23 at 3:04 PM"),
            ] {
                assert_eq!(
                    settings_scan_timestamp_at(&timestamp, now),
                    expected,
                    "{timestamp} seen at {now}"
                );
            }
        }
    }

    #[test]
    fn settings_scan_timestamp_falls_back_for_invalid_input() {
        assert_eq!(
            display_settings_scan_timestamp("not a timestamp"),
            "not a timestamp"
        );
    }

    #[test]
    fn settings_last_checked_label_uses_the_friendly_timestamp() {
        let raw = source_scan_last_checked_label("2026-08-11T13:58:00.000+00:00");
        let friendly = settings_last_checked_label(&raw);
        assert!(friendly.starts_with("Last checked "), "{friendly}");
        assert!(friendly.contains(" at "), "{friendly}");
        assert!(!friendly.contains("13:58:00.000"), "{friendly}");
        assert_eq!(settings_last_checked_label("Checking…"), "Checking…");
    }

    #[test]
    fn names_read_as_a_list() {
        assert_eq!(super::join_names::<&str>(&[]), "");
        assert_eq!(super::join_names(&["Codex"]), "Codex");
        assert_eq!(super::join_names(&["Codex", "Pi"]), "Codex and Pi");
        assert_eq!(
            super::join_names(&["Claude Code", "Codex", "Pi"]),
            "Claude Code, Codex and Pi"
        );
    }

    #[test]
    fn long_counts_are_grouped() {
        assert_eq!(super::grouped_count(950), "950");
        assert_eq!(super::grouped_count(1_511_963), "1,511,963");
    }

    #[test]
    fn a_proposal_names_its_agent() {
        assert_eq!(
            super::actor_display("agent:claude-code"),
            "Claude Code agent"
        );
        assert_eq!(super::actor_display("cli:terminal"), "Terminal");
        assert_eq!(
            super::actor_display("agent:some\u{202E}bot"),
            "some⟦U+202E⟧bot agent"
        );
    }
}
