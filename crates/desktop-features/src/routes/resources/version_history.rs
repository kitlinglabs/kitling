//! The inspector's version history (ADR 0002): the selected Resource's versions in one list,
//! newest first. A version expands in place to show what it changed from the version before it
//! (L5 in `design/library-control/wireframes.html`), an earlier one with Use this version.
//! Opened from See changes on a waiting update, a row above the current version shows what
//! that update would change before it applies.
//!
//! [`VersionHistory`] is the entity the detail pane observes and places while the history is
//! open; `version_history_view.rs` renders it. The Resources route opens and closes it, and runs
//! Use this version (`resource_version_restore.rs`), because the route owns the inspector edit a
//! restore may have to discard first.
//!
//! Versions an agent tried and left unpublished (docs/mcp-agent-ux-plan.md, 5.7) sit collapsed
//! under the published version they were tried against, one row per agent ("Claude tried 4
//! versions · best: Better on evals"). Expanded, each attempt opens like an earlier version, and
//! its Use this version publishes it: the same fast-forward as the agent's `publish`. A
//! published agent change reads with the eval result of the run that compared it with the
//! version before it ("Changed by Claude · Better on evals (86 → 93)").
//!
//! Harness copies saved before syncing sit directly after the published version they were saved
//! against, ungrouped and never marked current; Use this version restores one as a new head.

use crate::busy_backoff::BusyRetry;
use crate::presenters::{display_settings_scan_timestamp, request_error_message};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resources::resource_presenters::lone_harness_reading;
use crate::routes::resources::version_history_view::{DiffListing, DiffRows};
use chrono::{DateTime, Local};
use desktop_app::supervisor::{LibraryRequestHandle, SupervisorRequestError};
use domain::identifiers::{ResourceId, RevisionId};
use domain::resource::{NativeSourceRef, ResourceKind};
use domain::revision::{ResourceRevision, RestoreRevisionError, RevisionOrigin};
use engine::errors::FailureClass;
use engine::eval_overview::RunComparison;
use engine::eval_records::EvalRunRecord;
use engine::eval_statistics::ChangeVerdict;
use engine::mutations::LibraryMutation;
use engine::revision_changes::{
    ChangedLine, ContentChanges, ExecutableChange, FileChanges, FilePresence, RevisionChanges,
};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, SharedString, Task, Window,
};
use runtime::outcomes::{LibraryMutationError, LibraryMutationFailureKind};
use std::collections::BTreeMap;
use std::rc::Rc;

/// Versions the history lists, newest first.
pub(crate) const VERSION_HISTORY_LIMIT: usize = 32;
/// Eval runs read for the attempts' and agent changes' results, newest first.
const ATTEMPT_RUNS_LIMIT: usize = 64;

const VERSION_HISTORY_LOAD_ERROR: &str =
    "Couldn’t load the version history. Your Resource is unchanged. Try again.";
/// The expanded version's comparison failed: its error's title and line. The button beside them
/// carries Try again.
pub(crate) const VERSION_DIFF_LOAD_FAILED: &str = "Couldn’t load the changes";
pub(crate) const VERSION_DIFF_LOAD_FAILED_DESCRIPTION: &str = "Your Resource is unchanged.";
pub(crate) const RESTORE_DRAFT_PENDING: &str = "Save or discard your unsaved changes first.";
const RESTORE_STALE: &str = "This resource changed. Reload the history and try again.";
const RESTORE_CONTENT_UNAVAILABLE: &str = "This version’s content isn’t available on this Mac.";
pub(crate) const RESTORE_FAILED: &str = "Couldn’t use this version. Try again.";

/// The plain-words label for where a revision came from. `first_version` is whether the
/// revision has no parent; an adopted first version was added, not changed. `sources` are the
/// Resource's native sources, so an adopted version names its Harness when exactly one Harness
/// reads its folder. `restored_from` finds the day of a restored revision's source and whether
/// that source was added from outside Kitling. Labels
/// never show a path or a revision identity.
///
/// A source update and a Replace both record the source's files the same way, so both read
/// "Received from <source>".
pub(crate) fn revision_origin_label(
    origin: Option<&RevisionOrigin>,
    first_version: bool,
    sources: &[NativeSourceRef],
    restored_from: impl Fn(&RevisionId) -> Option<(String, bool)>,
) -> String {
    match origin {
        None => "Earlier change".to_owned(),
        Some(RevisionOrigin::EditedInKitling) => "Edited in Kitling".to_owned(),
        Some(RevisionOrigin::AdoptedFromSource { path }) => {
            let harness =
                lone_harness_reading(sources, path).map(runtime::harness_catalog::display_name);
            match (first_version, harness) {
                (true, Some(harness)) => format!("Added from {harness}"),
                (true, None) => "Added from outside Kitling".to_owned(),
                (false, Some(harness)) => format!("Changed in {harness}"),
                (false, None) => "Changed outside Kitling".to_owned(),
            }
        }
        Some(RevisionOrigin::EditedInHarness { harness, .. }) => format!(
            "Edited in {}",
            runtime::harness_catalog::display_name(*harness)
        ),
        Some(RevisionOrigin::SavedFromHarness { harness, .. }) => format!(
            "Saved from {} before syncing",
            runtime::harness_catalog::display_name(*harness)
        ),
        Some(RevisionOrigin::Merged) => "Merged".to_owned(),
        Some(RevisionOrigin::Restored { from_revision_id }) => {
            match restored_from(from_revision_id) {
                None => "Restored an earlier version".to_owned(),
                Some((date, true)) => {
                    format!("Restored the version added from outside Kitling on {date}")
                }
                Some((date, false)) => format!("Restored your version from {date}"),
            }
        }
        Some(RevisionOrigin::ReceivedFromSync { library }) => format!("Received from {library}"),
        Some(RevisionOrigin::ReceivedFromUpstream { source, .. }) if first_version => {
            format!("Added from {source}")
        }
        Some(RevisionOrigin::ReceivedFromUpstream { source, .. }) => {
            format!("Received from {source}")
        }
        Some(RevisionOrigin::ChangedByAgent { agent }) => {
            let agent = domain::revision::agent_display_name(agent);
            if first_version {
                format!("Added by {agent}")
            } else {
                format!("Changed by {agent}")
            }
        }
        Some(RevisionOrigin::TriedByAgent { agent }) => {
            format!("Tried by {}", domain::revision::agent_display_name(agent))
        }
    }
}

/// When a version was made, relative to `now`: "4m ago", "3h ago", "yesterday", "Sep 12", or
/// "Sep 12, 2025" for an earlier year.
pub(crate) fn version_date_label(created_at: &str, now: DateTime<Local>) -> String {
    let Ok(created) = DateTime::parse_from_rfc3339(created_at) else {
        return display_settings_scan_timestamp(created_at);
    };
    parsed_version_date_label(created, now)
}

/// [`version_date_label`] for a time already parsed.
pub(crate) fn parsed_version_date_label(
    created: DateTime<chrono::FixedOffset>,
    now: DateTime<Local>,
) -> String {
    let created = created.with_timezone(&Local);
    let minutes = (now - created).num_minutes().max(0);
    let (day, today) = (created.date_naive(), now.date_naive());
    if minutes < 1 {
        "just now".to_owned()
    } else if minutes < 60 {
        format!("{minutes}m ago")
    } else if day == today {
        format!("{}h ago", minutes / 60)
    } else if today.pred_opt() == Some(day) {
        "yesterday".to_owned()
    } else if created.format("%Y").to_string() == now.format("%Y").to_string() {
        created.format("%b %-d").to_string()
    } else {
        created.format("%b %-d, %Y").to_string()
    }
}

/// The day a version was made, for naming it in another version's label: "today", "Nov 12", or
/// "Sep 12, 2025" for an earlier year. A relative time ("2m ago") would read oddly there.
pub(crate) fn version_day_label(created_at: &str, now: DateTime<Local>) -> String {
    let Ok(created) = DateTime::parse_from_rfc3339(created_at) else {
        return display_settings_scan_timestamp(created_at);
    };
    let created = created.with_timezone(&Local);
    if created.date_naive() == now.date_naive() {
        "today".to_owned()
    } else if created.format("%Y").to_string() == now.format("%Y").to_string() {
        created.format("%b %-d").to_string()
    } else {
        created.format("%b %-d, %Y").to_string()
    }
}

/// One listed version, already labelled for display.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VersionHistoryItem {
    pub(crate) revision_id: RevisionId,
    /// Where the version came from, in plain words ("Edited in Kitling").
    pub(crate) label: String,
    /// When the version was made ("4m ago").
    pub(crate) when: String,
    /// Whether this version is the Resource head.
    pub(crate) is_current: bool,
    /// The description AI harnesses read, which is not one of the Resource's files.
    pub(crate) description: String,
    /// Whether Use this version can put this version back.
    pub(crate) use_state: VersionUse,
    /// Set on a version an agent tried and left unpublished.
    pub(crate) attempt: Option<Attempt>,
}

/// A version an agent tried and left unpublished.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Attempt {
    /// The published version it was tried against.
    pub(crate) parent: RevisionId,
    /// Who tried it, in plain words ("Claude").
    pub(crate) agent: String,
    /// How its newest eval run compared it with the published version, when one did.
    pub(crate) verdict: Option<ChangeVerdict>,
}

/// The verdict in words, as the history says it.
pub(crate) const fn verdict_words(verdict: ChangeVerdict) -> &'static str {
    match verdict {
        ChangeVerdict::Better => "Better on evals",
        ChangeVerdict::Worse => "Worse on evals",
        ChangeVerdict::Same => "Same on evals",
        ChangeVerdict::TooClose => "Too close to call on evals",
        ChangeVerdict::Tradeoff(_) => "A tradeoff on evals",
    }
}

/// How good a verdict is, for picking the best attempt: better, a tradeoff, the same, too
/// close to call, worse.
const fn verdict_rank(verdict: ChangeVerdict) -> u8 {
    match verdict {
        ChangeVerdict::Better => 4,
        ChangeVerdict::Tradeoff(_) => 3,
        ChangeVerdict::Same => 2,
        ChangeVerdict::TooClose => 1,
        ChangeVerdict::Worse => 0,
    }
}

/// One agent's attempts on one published version, as one collapsible row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AttemptGroup {
    /// The published version they were tried against, and who tried them.
    pub(crate) key: (RevisionId, String),
    /// The row's words: "Claude tried 4 versions · best: Better on evals".
    pub(crate) summary: String,
    /// The attempts' indexes among the history's items, newest first.
    pub(crate) items: std::ops::Range<usize>,
    pub(crate) open: bool,
}

/// One row the history draws: a version, or one agent's attempts on the version above.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HistoryRow {
    /// The history's item at this index.
    Version(usize),
    Attempts(AttemptGroup),
}

/// The attempt group's words: how many versions `agent` tried and the best verdict among them;
/// the verdict is left out when none was evaluated.
pub(crate) fn attempts_summary(agent: &str, verdicts: &[Option<ChangeVerdict>]) -> String {
    let mut letters = agent.chars();
    let agent = letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect::<String>()
    });
    let count = verdicts.len();
    let tried = if count == 1 {
        format!("{agent} tried 1 version")
    } else {
        format!("{agent} tried {count} versions")
    };
    let best = verdicts
        .iter()
        .flatten()
        .copied()
        .max_by_key(|verdict| verdict_rank(*verdict));
    match best {
        Some(best) if count == 1 => format!("{tried} · {}", verdict_words(best)),
        Some(best) => format!("{tried} · best: {}", verdict_words(best)),
        None => tried,
    }
}

/// The rows of `items` (as [`project_version_history`] orders them): each version, and under a
/// published version one collapsible row per agent's attempts, followed by those attempts when
/// `open` names the group.
pub(crate) fn history_rows(
    items: &[VersionHistoryItem],
    open: &[(RevisionId, String)],
) -> Vec<HistoryRow> {
    let mut rows = Vec::new();
    let mut index = 0;
    while index < items.len() {
        let Some(attempt) = &items[index].attempt else {
            rows.push(HistoryRow::Version(index));
            index += 1;
            continue;
        };
        let key = (attempt.parent.clone(), attempt.agent.clone());
        let start = index;
        while items
            .get(index)
            .and_then(|item| item.attempt.as_ref())
            .is_some_and(|next| next.parent == key.0 && next.agent == key.1)
        {
            index += 1;
        }
        let verdicts: Vec<Option<ChangeVerdict>> = items[start..index]
            .iter()
            .map(|item| item.attempt.as_ref().and_then(|attempt| attempt.verdict))
            .collect();
        let is_open = open.contains(&key);
        rows.push(HistoryRow::Attempts(AttemptGroup {
            summary: attempts_summary(&key.1, &verdicts),
            key,
            items: start..index,
            open: is_open,
        }));
        if is_open {
            rows.extend((start..index).map(HistoryRow::Version));
        }
    }
    rows
}

/// The eval result history shows beside each version that has one, from `runs` (newest
/// first): an attempt's newest comparison with another version, and a published agent change's
/// newest comparison with the version before it.
pub(crate) fn version_comparisons(
    runs: &[EvalRunRecord],
    revisions: &[ResourceRevision],
) -> BTreeMap<RevisionId, RunComparison> {
    revisions
        .iter()
        .filter_map(|revision| {
            let before = match revision.origin() {
                _ if revision.is_unpublished() => None,
                Some(RevisionOrigin::ChangedByAgent { .. }) => {
                    Some(revision.parents.as_slice().first()?)
                }
                _ => return None,
            };
            runs.iter()
                .filter_map(|run| {
                    engine::eval_overview::run_comparison(run, revision.revision_id())
                })
                .find(|compared| before.is_none_or(|before| compared.baseline == *before))
                .map(|compared| (revision.revision_id().clone(), compared))
        })
        .collect()
}

/// A published agent change's label (`label`, "Changed by Claude") with the eval result that
/// compared it with the version before it: the verdict, and the scores before and after when
/// both were graded.
pub(crate) fn agent_change_label(label: String, comparison: Option<&RunComparison>) -> String {
    match comparison {
        Some(RunComparison {
            verdict,
            scores: Some((before, after)),
            ..
        }) => format!("{label} · {} ({before} → {after})", verdict_words(*verdict)),
        Some(compared) => format!("{label} · {}", verdict_words(compared.verdict)),
        None => label,
    }
}

/// Whether an earlier version can be used in place of the current one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VersionUse {
    Available,
    /// An agent or command whose entrypoint sits at another path is in another format (a
    /// Replace across formats made it so). Versions don't record their format, so the Library
    /// refuses to put it back rather than deliver it broken; the row says so instead of
    /// offering a button that can only fail.
    OtherFormat,
    /// An attempt tried against a published version that is no longer current: publishing is
    /// a fast-forward, so it can't go live on top of the versions since.
    TriedOnEarlier,
}

/// Shown in place of Use this version for a version in another format.
pub(crate) const OTHER_FORMAT: &str =
    "This version is in another format, so it can't be used in place of the current one.";
/// Shown in place of Use this version for an attempt tried on an earlier version.
pub(crate) const TRIED_ON_EARLIER: &str =
    "This was tried on an earlier version, so it can't be used now.";

/// Whether a version of a `kind` Resource whose entrypoint is `entrypoint` can be used while the
/// current version's is `current_entrypoint`. A skill's folder is its format, so any skill
/// version can.
pub(crate) fn version_use(
    kind: ResourceKind,
    current_entrypoint: &str,
    entrypoint: &str,
) -> VersionUse {
    if kind == ResourceKind::Skill || entrypoint == current_entrypoint {
        VersionUse::Available
    } else {
        VersionUse::OtherFormat
    }
}

/// The accessible name of one version row: its label (scores read "86 to 93", not the
/// arrow's name), date, and whether it is current.
pub(crate) fn version_accessible_name(item: &VersionHistoryItem) -> String {
    let label = item.label.replace(" → ", " to ");
    if item.attempt.is_some() && item.when.is_empty() {
        format!("{label}, not published")
    } else if item.attempt.is_some() {
        format!("{label}, {}, not published", item.when)
    } else if item.is_current {
        format!("{label}, {}, current version", item.when)
    } else {
        format!("{label}, {}", item.when)
    }
}

/// Labels a newest-first page of revisions; the first published one is the current version.
/// Saved harness copies follow the published version they were saved against, newest first,
/// ungrouped, and are never current. Unpublished attempts follow after them, grouped by the
/// agent that tried them, newest first, each with its verdict from `comparisons`; a saved copy
/// or attempt whose parent version is not listed is left out. A published agent change names its
/// comparison with the version before it, when `comparisons` holds one.
pub(crate) fn project_version_history(
    revisions: &[ResourceRevision],
    sources: &[NativeSourceRef],
    comparisons: &BTreeMap<RevisionId, RunComparison>,
    now: DateTime<Local>,
) -> Vec<VersionHistoryItem> {
    let date_of = |revision_id: &RevisionId| restored_source(revisions, revision_id, now);
    let published: Vec<&ResourceRevision> = revisions
        .iter()
        .filter(|revision| !revision.is_unpublished() && !revision.is_saved_copy())
        .collect();
    let current_entrypoint = published
        .first()
        .map_or("", |current| current.entrypoint_path.as_str());
    let mut items = Vec::with_capacity(revisions.len());
    for (index, revision) in published.iter().enumerate() {
        items.push(VersionHistoryItem {
            use_state: version_use(revision.kind, current_entrypoint, &revision.entrypoint_path),
            revision_id: revision.revision_id().clone(),
            label: {
                let label = revision_origin_label(
                    revision.origin(),
                    revision.parents.is_empty(),
                    sources,
                    date_of,
                );
                match revision.origin() {
                    Some(RevisionOrigin::ChangedByAgent { .. }) => {
                        let before = revision.parents.as_slice().first();
                        let compared = comparisons
                            .get(revision.revision_id())
                            .filter(|compared| before == Some(&compared.baseline));
                        agent_change_label(label, compared)
                    }
                    _ => label,
                }
            },
            when: version_date_label(&revision.created_at, now),
            is_current: index == 0,
            description: revision.description.clone(),
            attempt: None,
        });
        items.extend(
            revisions
                .iter()
                .filter(|saved| {
                    saved.is_saved_copy()
                        && saved.parents.as_slice().first() == Some(revision.revision_id())
                })
                .map(|saved| VersionHistoryItem {
                    use_state: version_use(saved.kind, current_entrypoint, &saved.entrypoint_path),
                    revision_id: saved.revision_id().clone(),
                    label: revision_origin_label(
                        saved.origin(),
                        saved.parents.is_empty(),
                        sources,
                        date_of,
                    ),
                    when: version_date_label(&saved.created_at, now),
                    is_current: false,
                    description: saved.description.clone(),
                    attempt: None,
                }),
        );
        project_attempts_for(
            &mut items,
            revisions,
            revision.revision_id(),
            current_entrypoint,
            index == 0,
            comparisons,
            now,
        );
    }
    items
}

/// Appends the unpublished attempts tried against `parent`, grouped by agent and newest first
/// within each agent.
fn project_attempts_for(
    items: &mut Vec<VersionHistoryItem>,
    revisions: &[ResourceRevision],
    parent: &RevisionId,
    current_entrypoint: &str,
    on_current: bool,
    comparisons: &BTreeMap<RevisionId, RunComparison>,
    now: DateTime<Local>,
) {
    let agent_of = |revision: &ResourceRevision| match revision.origin() {
        Some(RevisionOrigin::TriedByAgent { agent }) => domain::revision::agent_display_name(agent),
        _ => domain::revision::agent_display_name(""),
    };
    let mut attempts: Vec<&ResourceRevision> = revisions
        .iter()
        .filter(|attempt| {
            attempt.is_unpublished() && attempt.parents.as_slice().first() == Some(parent)
        })
        .collect();
    // One agent's attempts together, in the order its newest was made; newest first within.
    let mut agents: Vec<String> = Vec::new();
    for attempt in &attempts {
        let agent = agent_of(attempt);
        if !agents.contains(&agent) {
            agents.push(agent);
        }
    }
    attempts.sort_by_key(|attempt| {
        agents
            .iter()
            .position(|agent| *agent == agent_of(attempt))
            .unwrap_or(usize::MAX)
    });
    // Numbered in the order shown, so attempts made the same minute read apart.
    items.extend(attempts.into_iter().enumerate().map(|(number, attempt)| {
        let verdict = comparisons
            .get(attempt.revision_id())
            .map(|compared| compared.verdict);
        VersionHistoryItem {
            use_state: if on_current {
                version_use(attempt.kind, current_entrypoint, &attempt.entrypoint_path)
            } else {
                VersionUse::TriedOnEarlier
            },
            revision_id: attempt.revision_id().clone(),
            label: format!(
                "Attempt {} · tried {}",
                number + 1,
                version_date_label(&attempt.created_at, now)
            ),
            when: verdict.map_or_default(verdict_words).to_owned(),
            is_current: false,
            description: attempt.description.clone(),
            attempt: Some(Attempt {
                parent: parent.clone(),
                agent: agent_of(attempt),
                verdict,
            }),
        }
    }));
}
/// The day of `revision_id` among `revisions`, and whether it was added from outside Kitling,
/// for the label of a version restored from it.
fn restored_source(
    revisions: &[ResourceRevision],
    revision_id: &RevisionId,
    now: DateTime<Local>,
) -> Option<(String, bool)> {
    revisions
        .iter()
        .find(|revision| revision.revision_id() == revision_id)
        .map(|revision| {
            (
                version_day_label(&revision.created_at, now),
                matches!(
                    revision.origin(),
                    Some(RevisionOrigin::AdoptedFromSource { .. })
                ),
            )
        })
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum VersionListState {
    #[default]
    Idle,
    Loading,
    Loaded(Rc<[VersionHistoryItem]>),
    Error(SharedString),
}

/// The open version's heading: what it changed from the version before it.
pub(crate) const CHANGED_FROM_BEFORE: &str = "Changed from the version before";
/// The open first version's heading: there is no version before it.
pub(crate) const FIRST_VERSION_FILES: &str = "Its files";
/// The waiting update's heading: what it would change in the current version.
pub(crate) const CHANGED_FROM_CURRENT: &str = "What the update changes";
/// The waiting update's row, above the current version.
pub(crate) const WAITING_UPDATE_ROW: &str = "Update waiting · not used yet";
/// Shown when the open version's files match the version before.
pub(crate) const NO_CHANGES: &str = "Nothing changed in its files.";
/// Shown when no update waits any more (it applied, or the source moved on).
pub(crate) const NO_WAITING_UPDATE: &str = "No update is waiting.";
/// Said of a file that brings code that runs.
pub(crate) const RUNS_CODE: &str = "runs code";
/// Said of a file whose permissions are declined on this Mac; Allow beside it allows them.
pub(crate) const NOT_ALLOWED_YET: &str = "not allowed yet";
/// Changed lines the open version shows before Show all.
pub(crate) const PREVIEW_DIFF_LINES: usize = 200;
/// The description is version metadata, not a file; its changes read under this name.
pub(crate) const DESCRIPTION_PATH: &str = "Description";

/// What a version did to one file, in words: "+3 −1" for changed lines, "new" or "removed" for
/// a whole file, "changed" for a binary file, and whether it now runs as a program. A new
/// script says "runs code"; a file whose permissions wait says "not allowed yet".
pub(crate) fn file_change_summary(file: &FileChanges, not_allowed: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    match (file.presence, &file.content) {
        (FilePresence::Added, _) => parts.push("new".to_owned()),
        (FilePresence::Removed, _) => parts.push("removed".to_owned()),
        (FilePresence::Kept, ContentChanges::Text(text)) => {
            parts.push(format!("+{} −{}", text.added, text.removed));
        }
        (FilePresence::Kept, ContentChanges::Binary) => parts.push("changed".to_owned()),
        (FilePresence::Kept, ContentChanges::Same) => {}
    }
    match file.executable_change {
        ExecutableChange::Became => parts.push("now runs as a program".to_owned()),
        ExecutableChange::NoLonger => parts.push("no longer runs as a program".to_owned()),
        ExecutableChange::Unchanged if file.runs_code => parts.push(RUNS_CODE.to_owned()),
        ExecutableChange::Unchanged => {}
    }
    if not_allowed {
        parts.push(NOT_ALLOWED_YET.to_owned());
    }
    parts.join(" · ")
}

/// The line a binary file shows in place of its text: "image.png changed".
pub(crate) fn binary_file_line(path: &str, presence: FilePresence) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match presence {
        FilePresence::Added => format!("{name} added"),
        FilePresence::Removed => format!("{name} removed"),
        FilePresence::Kept => format!("{name} changed"),
    }
}

/// The line a file whose bytes are the same shows: only whether it runs as a program changed.
pub(crate) const fn same_text_line(change: ExecutableChange) -> &'static str {
    match change {
        ExecutableChange::NoLonger => "Its text is the same; it no longer runs as a program.",
        ExecutableChange::Became | ExecutableChange::Unchanged => {
            "Its text is the same; it now runs as a program."
        }
    }
}

/// Said where a file's lines stop because the comparison was too long to list.
pub(crate) const LINES_CUT_SHORT: &str = "The rest is too long to show here.";

/// The visible marker of one diff line, so meaning never depends on colour alone.
pub(crate) fn diff_line_text(line: &ChangedLine) -> String {
    match line {
        ChangedLine::Unchanged(text) => format!("  {text}"),
        ChangedLine::Removed(text) => format!("− {text}"),
        ChangedLine::Added(text) => format!("+ {text}"),
        ChangedLine::Skipped(1) => "⋯ 1 unchanged line".to_owned(),
        ChangedLine::Skipped(count) => format!("⋯ {count} unchanged lines"),
    }
}

/// The comparison of the expanded version.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum VersionDiffState {
    /// Nothing is expanded.
    #[default]
    Idle,
    Loading,
    /// The comparison is shown from the history's `diff_listing`.
    Loaded,
    /// The waiting update's row is open, and no update waits any more.
    NothingWaiting,
    /// The comparison could not be read; its cause was logged.
    Error,
}

/// Progress of Use this version.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum RestoreState {
    #[default]
    Idle,
    Pending,
    Failed {
        message: SharedString,
        /// The head moved; reloading the history is the way forward.
        stale: bool,
    },
}

/// Customer copy for a restore the Library refused, and whether the head moved.
pub(crate) fn restore_error_message(error: &LibraryMutationError) -> (&'static str, bool) {
    tracing::warn!(error = %error, "could not restore a Resource revision");
    match error.restore_error() {
        Some(RestoreRevisionError::StaleHead { .. }) => (RESTORE_STALE, true),
        Some(RestoreRevisionError::DraftPending { .. }) => (RESTORE_DRAFT_PENDING, false),
        Some(RestoreRevisionError::ContentUnavailable { .. }) => {
            (RESTORE_CONTENT_UNAVAILABLE, false)
        }
        // Publishing an attempt after the published version moved.
        None if error.kind() == LibraryMutationFailureKind::Conflict => (RESTORE_STALE, true),
        Some(
            RestoreRevisionError::RevisionNotFound { .. }
            | RestoreRevisionError::WrongResource { .. }
            | RestoreRevisionError::AlreadyCurrent { .. }
            | RestoreRevisionError::KindChanged { .. },
        )
        | None => (RESTORE_FAILED, false),
    }
}

/// One load of the version list, admitted for one opening of the history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VersionListRequest {
    resource_id: ResourceId,
    session: u64,
    generation: u64,
}

/// What the open comparison shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DiffSubject {
    /// A listed version, compared with the version before it.
    Version(RevisionId),
    /// The update waiting for the Resource, compared with the current version `head`.
    WaitingUpdate { head: RevisionId },
}

/// One comparison of the open version or the waiting update, admitted for one opening of the
/// history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VersionDiffRequest {
    resource_id: ResourceId,
    pub(crate) subject: DiffSubject,
    session: u64,
    generation: u64,
}

/// One Use this version, admitted for one opening of the history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VersionRestoreRequest {
    pub(crate) resource_id: ResourceId,
    pub(crate) revision_id: RevisionId,
    pub(crate) expected_head_revision_id: RevisionId,
    /// Who tried the version, when it is an unpublished attempt: using it publishes it.
    pub(crate) attempt_by: Option<String>,
    session: u64,
}

impl VersionRestoreRequest {
    /// An earlier version is restored as a new head; an attempt is published, the same
    /// fast-forward as the agent's `publish`, which fails when the published version moved.
    pub(crate) fn mutation(&self) -> LibraryMutation {
        if self.attempt_by.is_some() {
            return LibraryMutation::PublishAttempt {
                resource_id: self.resource_id.clone(),
                revision_id: self.revision_id.clone(),
                precondition: domain::lineage::Precondition::Head(
                    self.expected_head_revision_id.clone(),
                ),
            };
        }
        LibraryMutation::RestoreRevision {
            resource_id: self.resource_id.clone(),
            revision_id: self.revision_id.clone(),
            expected_head_revision_id: self.expected_head_revision_id.clone(),
        }
    }
}

/// What the history asks of the Resources route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VersionHistoryEvent {
    /// Use this version on the expanded version.
    UseVersion,
    /// Allow beside a file whose permissions are not allowed yet: allow the Resource's declined
    /// permissions, as the details' Allow does.
    AllowPermissions,
}

/// Which row takes keyboard focus once the list renders.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FocusRow {
    /// The expanded row, when the history opens with the history region focused.
    Expanded,
    /// The row of a version that was just used: its Use this version button is gone.
    Version(RevisionId),
}

/// Window-local version history of the selected Resource, shown in place of the details.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent view states: the waiting row shown and open, Show all, collapse on load"
)]
pub(crate) struct VersionHistory {
    library: Entity<LibrarySessionController>,
    /// The history's region; focused on opening, so no text input keeps focus.
    pub(super) focus_handle: FocusHandle,
    /// The Resource whose history is open; `None` while the details show.
    resource_id: Option<ResourceId>,
    /// The open Resource's native sources, so adopted versions can name their Harness.
    sources: Vec<NativeSourceRef>,
    /// Bumped on every open and close, so work started for an earlier opening is ignored.
    session: u64,
    /// The version to expand once the list loads; the current version otherwise.
    requested: Option<RevisionId>,
    /// The update waiting for the Resource has a row above the current version (opened from
    /// See changes on it).
    waiting: bool,
    /// The waiting update's row is the expanded one.
    waiting_open: bool,
    /// The paths whose permissions are declined at the current version: the current version's
    /// changes say "not allowed yet" beside them, with Allow.
    not_allowed: Vec<String>,
    /// The next list load expands nothing: a version was just used.
    collapse_on_load: bool,
    list: VersionListState,
    list_generation: u64,
    list_task: Option<Task<()>>,
    /// The expanded version.
    selected: Option<RevisionId>,
    /// Show all is on for the expanded version.
    show_all_changes: bool,
    diff: VersionDiffState,
    pub(super) diff_listing: Option<DiffListing>,
    diff_generation: u64,
    diff_task: Option<Task<()>>,
    /// The quiet retries of a comparison the Library answered busy.
    diff_busy: BusyRetry,
    restore: RestoreState,
    /// The row keyboard focus moves to once the list renders.
    pub(super) focus_row: Option<FocusRow>,
    /// Why Use this version cannot act, said beside it: the instruction editor holds unsaved
    /// edits. The Library's history asks to discard them instead, so it never sets this.
    use_blocked: Option<SharedString>,
    /// The attempt groups the person expanded, by published version and agent.
    open_attempts: Vec<(RevisionId, String)>,
    /// [`Self::rows`], kept with the list and `open_attempts`.
    rows: Rc<[HistoryRow]>,
}

impl EventEmitter<VersionHistoryEvent> for VersionHistory {}

impl VersionHistory {
    pub(crate) fn new(library: Entity<LibrarySessionController>, cx: &Context<Self>) -> Self {
        Self {
            library,
            focus_handle: cx.focus_handle(),
            resource_id: None,
            sources: Vec::new(),
            session: 0,
            requested: None,
            waiting: false,
            waiting_open: false,
            not_allowed: Vec::new(),
            collapse_on_load: false,
            list: VersionListState::Idle,
            list_generation: 0,
            list_task: None,
            selected: None,
            show_all_changes: false,
            diff: VersionDiffState::Idle,
            diff_listing: None,
            diff_generation: 0,
            diff_task: None,
            diff_busy: BusyRetry::default(),
            restore: RestoreState::Idle,
            focus_row: None,
            use_blocked: None,
            open_attempts: Vec::new(),
            rows: Rc::from([]),
        }
    }

    pub(crate) const fn is_open(&self) -> bool {
        self.resource_id.is_some()
    }

    pub(crate) const fn resource_id(&self) -> Option<&ResourceId> {
        self.resource_id.as_ref()
    }

    pub(crate) const fn list(&self) -> &VersionListState {
        &self.list
    }

    pub(crate) const fn diff(&self) -> &VersionDiffState {
        &self.diff
    }

    pub(crate) const fn restore_state(&self) -> &RestoreState {
        &self.restore
    }

    pub(crate) const fn restore_pending(&self) -> bool {
        matches!(self.restore, RestoreState::Pending)
    }

    pub(crate) fn items(&self) -> &[VersionHistoryItem] {
        match &self.list {
            VersionListState::Loaded(items) => items,
            _ => &[],
        }
    }

    /// The loaded versions, shared: a render holds them while it mutates the history.
    pub(crate) fn shared_items(&self) -> Rc<[VersionHistoryItem]> {
        match &self.list {
            VersionListState::Loaded(items) => Rc::clone(items),
            _ => Rc::from([]),
        }
    }

    /// Whether Show all changes is on for the expanded version.
    pub(crate) const fn shows_all_changes(&self) -> bool {
        self.show_all_changes
    }

    /// The expanded version's row index.
    pub(crate) fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.items()
            .iter()
            .position(|item| &item.revision_id == selected)
    }

    pub(crate) fn selected_item(&self) -> Option<&VersionHistoryItem> {
        self.items().get(self.selected_index()?)
    }

    /// The rows the list draws, attempt groups open or shut as the person left them; made
    /// again only when the list or the open groups change.
    pub(crate) fn rows(&self) -> Rc<[HistoryRow]> {
        Rc::clone(&self.rows)
    }

    fn refresh_rows(&mut self) {
        self.rows = history_rows(self.items(), &self.open_attempts).into();
    }

    /// Opens or shuts one agent's attempts on a published version. Shutting the group that
    /// holds the expanded attempt collapses it too.
    pub(crate) fn toggle_attempts(&mut self, key: (RevisionId, String), cx: &mut Context<Self>) {
        if self.restore_pending() {
            return;
        }
        if let Some(position) = self.open_attempts.iter().position(|open| *open == key) {
            self.open_attempts.remove(position);
            let inside = self
                .selected_item()
                .and_then(|item| item.attempt.as_ref())
                .is_some_and(|attempt| attempt.parent == key.0 && attempt.agent == key.1);
            if inside {
                self.clear_selection();
            }
        } else {
            self.open_attempts.push(key);
        }
        self.refresh_rows();
        cx.notify();
    }

    /// Shows `resource_id`'s history with `select` expanded once it loads (the current version
    /// when `None`), and takes keyboard focus. `sources` are the Resource's native sources.
    pub(crate) fn open(
        &mut self,
        resource_id: ResourceId,
        sources: Vec<NativeSourceRef>,
        select: Option<RevisionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_open(resource_id, select);
        self.sources = sources;
        self.focus_handle.focus(window, cx);
        self.request_list(cx);
        cx.notify();
    }

    /// See changes on a waiting update: shows `resource_id`'s history with the update that
    /// waits for it in a row above the current version, expanded to what it would change.
    pub(crate) fn open_waiting_update(
        &mut self,
        resource_id: ResourceId,
        sources: Vec<NativeSourceRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_open(resource_id, None);
        self.waiting = true;
        self.sources = sources;
        self.focus_handle.focus(window, cx);
        self.request_list(cx);
        cx.notify();
    }

    /// Loads `resource_id`'s versions without taking focus, so a host can tell whether it has
    /// earlier ones before showing the history.
    pub(crate) fn preload(
        &mut self,
        resource_id: ResourceId,
        sources: Vec<NativeSourceRef>,
        cx: &mut Context<Self>,
    ) {
        self.begin_open(resource_id, None);
        self.sources = sources;
        self.request_list(cx);
        cx.notify();
    }

    /// Whether the loaded history holds a version besides the current one.
    pub(crate) fn has_earlier_versions(&self) -> bool {
        self.items().iter().any(|item| !item.is_current)
    }

    /// Moves keyboard focus into the history's region.
    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }

    /// The open Resource's native sources.
    pub(crate) fn sources(&self) -> &[NativeSourceRef] {
        &self.sources
    }

    pub(crate) const fn use_blocked(&self) -> Option<&SharedString> {
        self.use_blocked.as_ref()
    }

    pub(crate) fn set_use_blocked(&mut self, reason: Option<SharedString>, cx: &mut Context<Self>) {
        if self.use_blocked != reason {
            self.use_blocked = reason;
            cx.notify();
        }
    }

    pub(crate) fn begin_open(&mut self, resource_id: ResourceId, select: Option<RevisionId>) {
        self.reset();
        self.resource_id = Some(resource_id);
        self.requested = select;
        self.focus_row = Some(FocusRow::Expanded);
    }

    /// Returns to the details; work in flight for this opening is dropped.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        if self.resource_id.take().is_some() {
            self.reset();
            cx.notify();
        }
    }

    fn reset(&mut self) {
        self.session = self.session.wrapping_add(1);
        self.requested = None;
        self.waiting = false;
        self.collapse_on_load = false;
        self.list = VersionListState::Idle;
        self.list_task = None;
        self.clear_selection();
        self.restore = RestoreState::Idle;
        self.focus_row = None;
        self.open_attempts.clear();
        self.refresh_rows();
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.waiting_open = false;
        self.show_all_changes = false;
        self.diff = VersionDiffState::Idle;
        self.diff_listing = None;
        self.diff_generation = self.diff_generation.wrapping_add(1);
        self.diff_task = None;
        self.diff_busy.reset();
    }

    /// The paths whose permissions are declined at the current version, so its changes say
    /// "not allowed yet" beside them. Kept across openings; the host sets it before each.
    pub(crate) fn set_not_allowed(&mut self, paths: Vec<String>) {
        self.not_allowed = paths;
    }

    /// Whether the waiting update has a row (the history was opened from See changes on it).
    pub(crate) const fn shows_waiting_update(&self) -> bool {
        self.waiting
    }

    /// Whether the waiting update's row is the expanded one.
    pub(crate) const fn waiting_update_open(&self) -> bool {
        self.waiting_open
    }

    pub(crate) fn begin_list_request(&mut self) -> Option<VersionListRequest> {
        let resource_id = self.resource_id.clone()?;
        self.list_generation = self.list_generation.wrapping_add(1);
        self.list = VersionListState::Loading;
        self.refresh_rows();
        self.list_task = None;
        Some(VersionListRequest {
            resource_id,
            session: self.session,
            generation: self.list_generation,
        })
    }

    /// Accepts a loaded list. Returns the version to expand: the requested one when it is
    /// listed, otherwise the current version; nothing when it is the only version, when the
    /// waiting update's row expands instead, or when a version was just used.
    pub(crate) fn complete_list_request(
        &mut self,
        request: &VersionListRequest,
        list: VersionListState,
    ) -> Option<RevisionId> {
        if (request.session, request.generation) != (self.session, self.list_generation) {
            return None;
        }
        self.list_task = None;
        self.list = list;
        // The head may have moved, so a comparison against the previous head is dropped.
        self.clear_selection();
        if !self.restore_pending() {
            self.restore = RestoreState::Idle;
        }
        let requested = self.requested.take();
        // Groups whose published version or attempts are gone stay out of the way.
        let listed: Vec<(RevisionId, String)> = self
            .items()
            .iter()
            .filter_map(|item| item.attempt.as_ref())
            .map(|attempt| (attempt.parent.clone(), attempt.agent.clone()))
            .collect();
        self.open_attempts.retain(|open| listed.contains(open));
        self.refresh_rows();
        if std::mem::take(&mut self.collapse_on_load) {
            return None;
        }
        let requested = requested.and_then(|requested| {
            self.items()
                .iter()
                .find(|item| item.revision_id == requested)
                .map(|item| (item.revision_id.clone(), item.attempt.clone()))
        });
        if let Some((revision_id, attempt)) = requested {
            // A requested attempt shows inside its open group.
            if let Some(attempt) = attempt {
                let key = (attempt.parent, attempt.agent);
                if !self.open_attempts.contains(&key) {
                    self.open_attempts.push(key);
                    self.refresh_rows();
                }
            }
            return Some(revision_id);
        }
        // The waiting update's row expands instead (`request_list`).
        if self.waiting {
            return None;
        }
        // Attempts wait in their shut group; the newest non-current version (saved copy or
        // earlier published) expands.
        self.items()
            .iter()
            .find(|item| !item.is_current && item.attempt.is_none())
            .map(|item| item.revision_id.clone())
    }

    /// Loads the version list, then selects the version [`Self::complete_list_request`] picks.
    pub(crate) fn request_list(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.begin_list_request() else {
            return;
        };
        let handle = self.request_handle(cx);
        let receiver = handle.as_ref().and_then(|handle| {
            handle.request_resource_history(request.resource_id.clone(), VERSION_HISTORY_LIMIT)
        });
        // The attempts' and agent changes' results come from the skill's eval runs, read beside
        // the versions.
        let runs = handle.map(|handle| {
            handle.read_eval_runs(request.resource_id.clone(), ATTEMPT_RUNS_LIMIT, cx)
        });
        let Some(receiver) = receiver else {
            self.complete_list_request(
                &request,
                VersionListState::Error(VERSION_HISTORY_LOAD_ERROR.into()),
            );
            cx.notify();
            return;
        };
        let completion = request.clone();
        let sources = self.sources.clone();
        self.list_task = Some(cx.spawn(async move |history, cx| {
            let runs = match runs {
                Some(runs) => runs.await.unwrap_or_else(|error| {
                    tracing::warn!(resource_id = %completion.resource_id, %error, "could not read the versions' eval runs");
                    Vec::new()
                }),
                None => Vec::new(),
            };
            let list = match receiver.recv().await {
                Ok(revisions) => {
                    let comparisons = version_comparisons(&runs, &revisions);
                    VersionListState::Loaded(
                        project_version_history(&revisions, &sources, &comparisons, Local::now())
                            .into(),
                    )
                }
                Err(error) => {
                    tracing::warn!(resource_id = %completion.resource_id, error = request_error_message(&error), "could not load Resource version history");
                    VersionListState::Error(VERSION_HISTORY_LOAD_ERROR.into())
                }
            };
            let _ = history.update(cx, |history, cx| {
                if let Some(selected) = history.complete_list_request(&completion, list) {
                    history.select_version(selected, cx);
                } else if history.waiting {
                    history.select_waiting_update(cx);
                }
                cx.notify();
            });
        }));
    }

    /// Loads the list again if it could not load, as when a restore answers while the Library is
    /// re-opening. A loaded list stays, so the selection does.
    pub(crate) fn retry_failed_list(&mut self, cx: &mut Context<Self>) {
        if matches!(self.list, VersionListState::Error(_)) {
            self.request_list(cx);
        }
    }

    /// Expands one listed version. Returns the comparison to load: what it changed from the
    /// version before it. `None` when the version is not listed or a restore is running.
    pub(crate) fn begin_selection(
        &mut self,
        revision_id: RevisionId,
    ) -> Option<VersionDiffRequest> {
        if self.restore_pending() {
            return None;
        }
        self.items()
            .iter()
            .find(|item| item.revision_id == revision_id)?;
        self.clear_selection();
        self.selected = Some(revision_id.clone());
        self.begin_diff(DiffSubject::Version(revision_id))
    }

    /// Expands the waiting update's row. Returns the comparison to load: what the update would
    /// change in the current version. `None` without a waiting row, a listed current version,
    /// or while a restore is running.
    pub(crate) fn begin_waiting_selection(&mut self) -> Option<VersionDiffRequest> {
        if self.restore_pending() || !self.waiting {
            return None;
        }
        let head = self.items().iter().find(|item| item.is_current)?;
        let head = head.revision_id.clone();
        self.clear_selection();
        self.waiting_open = true;
        self.begin_diff(DiffSubject::WaitingUpdate { head })
    }

    fn begin_diff(&mut self, subject: DiffSubject) -> Option<VersionDiffRequest> {
        self.diff = VersionDiffState::Loading;
        Some(VersionDiffRequest {
            resource_id: self.resource_id.clone()?,
            subject,
            session: self.session,
            generation: self.diff_generation,
        })
    }

    /// Whether `request` is the comparison the expanded version waits for.
    fn is_current_diff(&self, request: &VersionDiffRequest) -> bool {
        (request.session, request.generation) == (self.session, self.diff_generation)
    }

    /// Shows the answer to the comparison `request`, unless a newer one replaced it: its rows,
    /// `Ok(None)` when no update waits any more, or `Err` for the comparison's error. Returns
    /// whether it was shown.
    pub(crate) fn complete_diff_request(
        &mut self,
        request: &VersionDiffRequest,
        diff: Result<Option<DiffRows>, ()>,
    ) -> bool {
        if !self.is_current_diff(request) {
            return false;
        }
        self.diff_task = None;
        (self.diff, self.diff_listing) = match diff {
            Ok(Some(diff)) => (VersionDiffState::Loaded, Some(DiffListing::new(diff))),
            Ok(None) => (VersionDiffState::NothingWaiting, None),
            Err(()) => (VersionDiffState::Error, None),
        };
        true
    }

    /// Expands `revision_id`, or collapses it when it is the expanded one: Enter, Space, or a
    /// click on its row.
    pub(crate) fn toggle_version(&mut self, revision_id: RevisionId, cx: &mut Context<Self>) {
        if self.restore_pending() {
            return;
        }
        if self.selected.as_ref() == Some(&revision_id) {
            self.clear_selection();
            cx.notify();
        } else {
            self.select_version(revision_id, cx);
        }
    }

    /// Expands the waiting update's row, or collapses it when it is the expanded one.
    pub(crate) fn toggle_waiting_update(&mut self, cx: &mut Context<Self>) {
        if self.restore_pending() {
            return;
        }
        if self.waiting_open {
            self.clear_selection();
            cx.notify();
        } else {
            self.select_waiting_update(cx);
        }
    }

    /// Show all, or Show fewer, on the expanded version.
    pub(crate) fn toggle_all_changes(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_some() || self.waiting_open {
            self.show_all_changes = !self.show_all_changes;
            cx.notify();
        }
    }

    /// Expands a version and loads its comparison.
    pub(crate) fn select_version(&mut self, revision_id: RevisionId, cx: &mut Context<Self>) {
        cx.notify();
        let Some(request) = self.begin_selection(revision_id) else {
            return;
        };
        self.load_diff(request, cx);
    }

    /// Expands the waiting update's row and loads what it would change.
    pub(crate) fn select_waiting_update(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(request) = self.begin_waiting_selection() else {
            return;
        };
        self.load_diff(request, cx);
    }

    /// Expands again whatever the failed comparison was for: Try again.
    pub(crate) fn retry_diff(&mut self, cx: &mut Context<Self>) {
        if self.waiting_open {
            self.select_waiting_update(cx);
        } else if let Some(selected) = self.selected.clone() {
            self.select_version(selected, cx);
        }
    }

    /// Reads the comparison `request` asks for and shows it. A busy Library is asked again
    /// quietly after each pause of the backoff; past the last, or on any other failure, the
    /// comparison shows its error and the cause is logged.
    fn load_diff(&mut self, request: VersionDiffRequest, cx: &mut Context<Self>) {
        let read: Option<Task<Result<Option<RevisionChanges>, SupervisorRequestError>>> =
            match &request.subject {
                DiffSubject::Version(revision_id) => self.request_handle(cx).map(|handle| {
                    let read = handle.read_revision_changes(
                        request.resource_id.clone(),
                        revision_id.clone(),
                        cx,
                    );
                    cx.background_spawn(async move { read.await.map(Some) })
                }),
                DiffSubject::WaitingUpdate { head } => self
                    .library
                    .read(cx)
                    .read_waiting_update_changes(&request.resource_id, head.clone(), cx),
            };
        let Some(read) = read else {
            self.fail_diff(&request, &SupervisorRequestError::NotOpen, cx);
            return;
        };
        // Permissions are declined at the current version's digests, so only its own changes
        // say "not allowed yet".
        let not_allowed = match &request.subject {
            DiffSubject::Version(revision_id)
                if self
                    .items()
                    .iter()
                    .any(|item| item.is_current && item.revision_id == *revision_id) =>
            {
                self.not_allowed.clone()
            }
            _ => Vec::new(),
        };
        let completion = request;
        self.diff_task = Some(cx.spawn(async move |history, cx| {
            let changes = match read.await {
                Ok(changes) => changes,
                Err(error) => {
                    let _ = history.update(cx, |history, cx| {
                        history.fail_diff(&completion, &error, cx);
                    });
                    return;
                }
            };
            let diff = cx
                .background_executor()
                .spawn(
                    async move { changes.map(|changes| DiffRows::build(&changes, &not_allowed)) },
                )
                .await;
            let _ = history.update(cx, |history, cx| {
                history.complete_diff_request(&completion, Ok(diff));
                cx.notify();
            });
        }));
    }

    /// The comparison `request` could not be read: a busy Library is asked again after the next
    /// pause, staying in its loading state; anything else, or busy past the last pause, is the
    /// comparison's error.
    fn fail_diff(
        &mut self,
        request: &VersionDiffRequest,
        error: &SupervisorRequestError,
        cx: &mut Context<Self>,
    ) {
        if !self.is_current_diff(request) {
            return;
        }
        if matches!(error, SupervisorRequestError::Command(failure) if failure.class == FailureClass::Busy)
        {
            let retry = request.clone();
            if self.diff_busy.schedule(cx, move |history, cx| {
                if history.is_current_diff(&retry) {
                    history.load_diff(retry, cx);
                }
            }) {
                return;
            }
        }
        tracing::warn!(resource_id = %request.resource_id, %error, "could not load a version comparison");
        self.complete_diff_request(request, Err(()));
        cx.notify();
    }

    /// Admits Use this version for the expanded version against the listed head.
    pub(crate) fn begin_restore(&mut self) -> Result<VersionRestoreRequest, &'static str> {
        if self.restore_pending() {
            return Err(RESTORE_FAILED);
        }
        let (Some(resource_id), Some(selected), Some(head)) = (
            self.resource_id.clone(),
            self.selected_item(),
            self.items().iter().find(|item| item.is_current),
        ) else {
            return Err(RESTORE_FAILED);
        };
        if selected.is_current {
            return Err(RESTORE_FAILED);
        }
        let request = VersionRestoreRequest {
            resource_id,
            revision_id: selected.revision_id.clone(),
            // An attempt is published on the version it was tried against.
            expected_head_revision_id: selected.attempt.as_ref().map_or_else(
                || head.revision_id.clone(),
                |attempt| attempt.parent.clone(),
            ),
            attempt_by: selected
                .attempt
                .as_ref()
                .map(|attempt| attempt.agent.clone()),
            session: self.session,
        };
        self.restore = RestoreState::Pending;
        Ok(request)
    }

    const fn accepts_restore_completion(&self, request: &VersionRestoreRequest) -> bool {
        self.restore_pending() && request.session == self.session
    }

    pub(crate) fn fail_restore(
        &mut self,
        request: &VersionRestoreRequest,
        message: impl Into<SharedString>,
        stale: bool,
    ) -> bool {
        if !self.accepts_restore_completion(request) {
            return false;
        }
        self.restore = RestoreState::Failed {
            message: message.into(),
            stale,
        };
        true
    }

    /// The restore committed: the next list expands nothing, and keyboard focus goes to the row
    /// of the version that was used, since its Use this version button is gone. Returns whether
    /// the restore belongs to this opening.
    pub(crate) fn restore_committed(&mut self, request: &VersionRestoreRequest) -> bool {
        if !self.accepts_restore_completion(request) {
            return false;
        }
        self.restore = RestoreState::Idle;
        self.collapse_on_load = true;
        self.focus_row = Some(FocusRow::Version(request.revision_id.clone()));
        true
    }

    /// The restore committed: the list reloads, and its new head is the current version.
    pub(crate) fn finish_restore(
        &mut self,
        request: &VersionRestoreRequest,
        cx: &mut Context<Self>,
    ) {
        if self.restore_committed(request) {
            self.request_list(cx);
            cx.notify();
        }
    }

    fn request_handle(&self, cx: &Context<Self>) -> Option<LibraryRequestHandle> {
        self.library.read(cx).request_handle()
    }
}

#[cfg(test)]
mod tests;
