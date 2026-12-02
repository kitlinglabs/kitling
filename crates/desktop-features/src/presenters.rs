//! Presentation-wide copy helpers shared by independent routes.

use chrono::{DateTime, Local, NaiveDateTime};
use desktop_app::library_session::LibraryWatchStatusError;
use desktop_app::preference_writer::PreferenceError;
use domain::harness::HarnessId;
use engine::errors::RequestError;
use runtime::errors::RequestQueue;
use runtime::errors::SupervisorError;
use runtime::outcomes::{CreatedResourceDelivery, LibraryMutationError};

/// Customer copy for a Library mutation the window session could not submit.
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

/// Customer copy for a local recovery draft that is not where the editor expects it. Both
/// Resource editors show it.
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

/// Customer copy for a queued Library request that did not produce its value.
///
/// Technical detail stays in logs; only storage and content failures, whose detail names the
/// file or record involved, surface it. The busy copy is for actions (save, delete, restore):
/// every read (the routes, search, version comparisons, copies) retries a busy Library quietly
/// (`busy_backoff`) and draws its own failure copy.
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

/// Customer copy for a custom Harness spec file that was skipped at startup.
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

/// The folder line on a harness's Settings row: where Kitling delivers for it and where that
/// came from, `~/.codex (default)` or `~/work/codex (from CODEX_HOME)`. Nothing before
/// detection resolved a folder.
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

/// "2 broken links in ~/.pi/agent/skills" for each folder under `harness`'s folder where the
/// last check skipped broken links, with the folder to show in Finder. `folders` holds each
/// folder (as `display` spells it) and its count.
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

/// The title and message of the question on a harness folder that changed since the last
/// launch (decision 3 of docs/native-release-test-plan.md).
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

/// The muted line on a reader harness's Settings row when it reads a skills folder Kitling
/// writes for another harness that is on: a turned-off reader still reads those skills, so
/// turning it off visibly does not stop them, and a skills-only reader that is on gets them
/// there, with no copy of its own. Nothing for a full harness that is on, or one not installed.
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
    catalog.harnesses.iter().find_map(|writer| {
        let shared = writer.shared_skill_folder.as_ref()?;
        (writer.harness != harness
            && shared.readers.contains(&harness)
            && state(writer.harness).is_some_and(|state| state.active))
        .then(|| {
            if reader.enabled {
                format!(
                    "Gets your skills from {}’s folder ({}).",
                    writer.display_name, shared.folder
                )
            } else {
                format!(
                    "Reads {} (shared with {}) — toggle on to manage directly.",
                    shared.folder, writer.display_name
                )
            }
        })
    })
}

/// Customer copy for a preference that could not be loaded or saved.
///
/// Load and save failures already describe the store that failed, so their detail is shown.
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

/// Why a change asked for while the Library re-opens was not sent.
pub(crate) const LIBRARY_REOPENING: &str = "Your Library is reopening. Try again in a moment.";

/// Customer copy for a supervisor, query, or content failure.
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

/// Why the Library refused to save a Resource, in the place the editor shows it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResourceSaveFailure {
    /// Another Resource of the same kind already has the name: shown on the name field.
    NameTaken(String),
    /// Any other refusal: shown once, for the whole editor.
    Other(String),
}

impl ResourceSaveFailure {
    /// The copy, wherever it is shown.
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::NameTaken(message) | Self::Other(message) => message,
        }
    }
}

/// Customer copy for a Resource save the Library refused. A taken name (the typed refusal the
/// mutation lane carries, [`LibraryMutationError::taken_name`]) names the clash, so the person
/// knows to rename; anything else keeps the generic copy and logs the detail.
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

/// Customer copy explaining why automatic Library refresh is not running.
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

/// Reads an RFC 3339 timestamp, or the UTC form `display_scan_timestamp` writes.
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

/// The "Last checked …" status label with its timestamp in the friendly settings form, for
/// accessible labels and tooltips. Labels that carry no timestamp pass through unchanged.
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

/// [`display_settings_scan_timestamp`] as seen at `now`.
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

/// "6.2k tokens" style size label for an approximate token count.
pub(crate) fn token_label(count: u64) -> String {
    #[allow(
        clippy::cast_precision_loss,
        reason = "a one-decimal display of a token count"
    )]
    let thousands = count as f64 / 1_000.0;
    match count {
        0..=999 => format!("{count} tokens"),
        1_000..=99_999 => format!("{thousands:.1}k tokens"),
        _ => format!("{thousands:.0}k tokens"),
    }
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

/// The create's confirmation when every active Harness that supports the Resource already
/// loads it from an enabled plugin, so Kitling added no copy of its own.
pub(crate) const CREATED_PROVIDED_BY_PLUGIN: &str =
    "Created. Your AI harnesses load it from a plugin.";
/// A create whose delivery waits for Kitling's first check of harness plugins.
pub(crate) const CREATED_AWAITING_PLUGIN_CHECK: &str =
    "Created. It reaches your AI harnesses once Kitling has checked their plugins.";

/// Customer copy for create-time Harness delivery evidence. `None` means every eligible Harness
/// received the Resource and no warning is needed.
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
        // Nothing went wrong: the create confirms with [`CREATED_PROVIDED_BY_PLUGIN`] or
        // [`CREATED_AWAITING_PLUGIN_CHECK`].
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

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Broken links the last check skipped are counted on the row of the harness whose folder
    /// holds them, by folder; another harness's folder, or one that only starts the same, is
    /// not its.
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
            Some("Reads ~/.agents/skills (shared with Codex) — toggle on to manage directly.")
        );
        // The writer, a reader that is on, and a reader not installed say nothing.
        for harness in [HarnessId::Codex, HarnessId::DeepSeek, HarnessId::Pi] {
            assert_eq!(line(harness, &codex_on), None, "{harness:?}");
        }
        // A skills-only reader that is on gets them there, with no copy of its own.
        assert_eq!(
            line(HarnessId::Gemini, &codex_on).as_deref(),
            Some("Gets your skills from Codex’s folder (~/.agents/skills).")
        );
        // Nothing is written there while the writer is off.
        let codex_off = read_model(&[
            (HarnessId::Codex, true, false),
            (HarnessId::Cursor, true, false),
            (HarnessId::Gemini, true, true),
        ]);
        assert_eq!(line(HarnessId::Cursor, &codex_off), None);
        assert_eq!(line(HarnessId::Gemini, &codex_off), None);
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
        // The wording alone no longer counts: only the typed refusal names the clash.
        assert_eq!(
            resource_save_failure(
                &LibraryMutationError::rejected("A resource with this name already exists"),
                None,
                "Review"
            ),
            ResourceSaveFailure::Other("Couldn’t save this item. Try again.".into())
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
        assert_eq!(
            created_resource_delivery_warning(&CreatedResourceDelivery::ProvidedByPlugin),
            None,
            "a plugin providing the Resource is not a warning"
        );
    }

    /// A scan from today reads "Today at …", an earlier one names its date. Settings also reads
    /// the timestamp back out of the "Last checked …" status label, which has already been
    /// through `display_scan_timestamp`, so both forms are checked against a fixed clock.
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
    fn token_labels_round_to_a_readable_size() {
        assert_eq!(super::token_label(0), "0 tokens");
        assert_eq!(super::token_label(999), "999 tokens");
        assert_eq!(super::token_label(6_240), "6.2k tokens");
        assert_eq!(super::token_label(123_456), "123k tokens");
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
