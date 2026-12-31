//! The inspector's version history: the selected Resource's versions, newest first.
//!
//! Opened from See changes on a waiting update, a row above the current version shows what
//! that update would change before it applies. The Resources route runs Use this version
//! (`resource_version_restore.rs`), because the route owns the inspector edit a restore may have
//! to discard first.
//!
//! The Version history lists published versions only ([`HistoryScope::Published`]). Versions an
//! agent tried and left unpublished are reviewed on the Evals page, which shows the same entity
//! in [`HistoryScope::Attempts`]; the Version history keeps one line pointing there ("Claude
//! tried 4 versions, best: Better on evals" with Review in Evals). An attempt opens like an
//! earlier version, and its Use this version publishes it: the same fast-forward as the agent's
//! `publish`. A published agent change reads with the eval result of the run that compared it
//! with the version before it ("Changed by Claude (Eval 93, Better)"), and offers Open in Evals.
//!
//! Harness copies saved before syncing sit directly after the published version they were saved
//! against, ungrouped and never marked current; Use this version restores one as a new head.

use crate::busy_backoff::BusyRetry;
use crate::presenters::{capitalised, display_settings_scan_timestamp, request_error_message};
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

pub(crate) const VERSION_HISTORY_LIMIT: usize = 32;
const ATTEMPT_RUNS_LIMIT: usize = 64;

const VERSION_HISTORY_LOAD_ERROR: &str =
    "Couldn’t load the version history. Your Resource is unchanged. Try again.";
pub(crate) const VERSION_DIFF_LOAD_FAILED: &str = "Couldn’t load the changes";
pub(crate) const VERSION_DIFF_LOAD_FAILED_DESCRIPTION: &str = "Your Resource is unchanged.";
pub(crate) const RESTORE_DRAFT_PENDING: &str = "Save or discard your unsaved changes first.";
const RESTORE_STALE: &str = "This resource changed. Reload the history and try again.";
const RESTORE_CONTENT_UNAVAILABLE: &str = "This version’s content isn’t available on this Mac.";
pub(crate) const RESTORE_FAILED: &str = "Couldn’t use this version. Try again.";

/// The plain-words label for where a revision came from. `first_version` is whether the
/// revision has no parent; an adopted first version was added, not changed, and one
/// written in Kitling was created. `sources` are the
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
        Some(RevisionOrigin::EditedInKitling) if first_version => "Created in Kitling".to_owned(),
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

pub(crate) fn version_date_label(created_at: &str, now: DateTime<Local>) -> String {
    let Ok(created) = DateTime::parse_from_rfc3339(created_at) else {
        return display_settings_scan_timestamp(created_at);
    };
    parsed_version_date_label(created, now)
}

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

/// "Dec 12, 14:02": the day and time a version was made, the way the Versions picker names it
/// ("Dec 12, 2025, 14:02" in another year).
pub(crate) fn version_time_label(created_at: &str, now: DateTime<Local>) -> String {
    let Ok(created) = DateTime::parse_from_rfc3339(created_at) else {
        return display_settings_scan_timestamp(created_at);
    };
    parsed_version_time_label(created, now)
}

pub(crate) fn parsed_version_time_label(
    created: DateTime<chrono::FixedOffset>,
    now: DateTime<Local>,
) -> String {
    let created = created.with_timezone(&Local);
    if created.format("%Y").to_string() == now.format("%Y").to_string() {
        created.format("%b %-d, %H:%M").to_string()
    } else {
        created.format("%b %-d, %Y, %H:%M").to_string()
    }
}

pub(crate) fn version_day_label(created_at: &str, now: DateTime<Local>) -> String {
    let Ok(created) = DateTime::parse_from_rfc3339(created_at) else {
        return display_settings_scan_timestamp(created_at);
    };
    let created = created.with_timezone(&Local);
    if created.date_naive() >= now.date_naive() {
        "today".to_owned()
    } else if created.format("%Y").to_string() == now.format("%Y").to_string() {
        created.format("%b %-d").to_string()
    } else {
        created.format("%b %-d, %Y").to_string()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VersionHistoryItem {
    pub(crate) revision_id: RevisionId,
    pub(crate) label: String,
    pub(crate) when: String,
    pub(crate) is_current: bool,
    pub(crate) description: String,
    pub(crate) use_state: VersionUse,
    pub(crate) attempt: Option<Attempt>,
    /// Whether an eval run compared this version, so Evals has more to show about it.
    pub(crate) evaluated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Attempt {
    pub(crate) parent: RevisionId,
    pub(crate) agent: String,
    pub(crate) verdict: Option<ChangeVerdict>,
}

pub(crate) const fn verdict_words(verdict: ChangeVerdict) -> &'static str {
    match verdict {
        ChangeVerdict::Better => "Better on evals",
        ChangeVerdict::Worse => "Worse on evals",
        ChangeVerdict::Same => "Same on evals",
        ChangeVerdict::TooClose => "Too close to call on evals",
        ChangeVerdict::Tradeoff(_) => "A tradeoff on evals",
    }
}

const fn verdict_rank(verdict: ChangeVerdict) -> u8 {
    match verdict {
        ChangeVerdict::Better => 4,
        ChangeVerdict::Tradeoff(_) => 3,
        ChangeVerdict::Same => 2,
        ChangeVerdict::TooClose => 1,
        ChangeVerdict::Worse => 0,
    }
}

/// Which versions a history lists: the published ones (the Library's Version history), or the
/// versions an agent tried and left unpublished (the Evals page's review).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum HistoryScope {
    #[default]
    Published,
    Attempts,
}

pub(crate) fn attempts_summary(agent: &str, verdicts: &[Option<ChangeVerdict>]) -> String {
    let agent = capitalised(agent);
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
        Some(best) if count == 1 => format!("{tried}, {}", verdict_words(best)),
        Some(best) => format!("{tried}, best: {}", verdict_words(best)),
        None => tried,
    }
}

/// The rows a history in `scope` draws: indexes into its items.
pub(crate) fn history_rows(items: &[VersionHistoryItem], scope: HistoryScope) -> Vec<usize> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| (scope == HistoryScope::Attempts) == item.attempt.is_some())
        .map(|(index, _)| index)
        .collect()
}

/// Who tried the current version's attempts when more than one agent did.
const SEVERAL_AGENTS: &str = "Agents";

/// "Claude tried 3 versions, best: Better on evals": the attempts on the current version, for
/// the line pointing to their review in Evals. Attempts by several agents read "Agents tried …".
pub(crate) fn current_attempts_summary(items: &[VersionHistoryItem]) -> Option<String> {
    let current = items.iter().find(|item| item.is_current)?;
    let attempts: Vec<&Attempt> = items
        .iter()
        .filter_map(|item| item.attempt.as_ref())
        .filter(|attempt| attempt.parent == current.revision_id)
        .collect();
    let first = attempts.first()?;
    let agent = if attempts.iter().all(|attempt| attempt.agent == first.agent) {
        first.agent.as_str()
    } else {
        SEVERAL_AGENTS
    };
    let verdicts: Vec<Option<ChangeVerdict>> =
        attempts.iter().map(|attempt| attempt.verdict).collect();
    Some(attempts_summary(agent, &verdicts))
}

/// A verdict's one word, beside a version's eval score.
pub(crate) const fn verdict_word(verdict: ChangeVerdict) -> &'static str {
    match verdict {
        ChangeVerdict::Better => "Better",
        ChangeVerdict::Worse => "Worse",
        ChangeVerdict::Same => "Same",
        ChangeVerdict::TooClose => "Too close to call",
        ChangeVerdict::Tradeoff(_) => "A tradeoff",
    }
}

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

/// A published agent change with its eval: "Changed by Claude (Eval 93, Better)". Words, not
/// only colour, say how it went.
pub(crate) fn agent_change_label(label: String, comparison: Option<&RunComparison>) -> String {
    match comparison {
        Some(RunComparison {
            verdict,
            scores: Some((_, after)),
            ..
        }) => format!("{label} (Eval {after}, {})", verdict_word(*verdict)),
        Some(compared) => format!("{label} ({})", verdict_words(compared.verdict)),
        None => label,
    }
}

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

pub(crate) const OTHER_FORMAT: &str =
    "This version is in another format, so it can't be used in place of the current one.";
pub(crate) const TRIED_ON_EARLIER: &str =
    "This was tried on an earlier version, so it can't be used now.";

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
            evaluated: comparisons.contains_key(revision.revision_id()),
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
                    evaluated: false,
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
                "Attempt {}, tried {}",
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
            evaluated: verdict.is_some(),
        }
    }));
}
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

pub(crate) const FIRST_VERSION_FILES: &str = "Files";
pub(crate) const FILES_CHANGED_FROM_BEFORE: &str = "Files changed from the version before";
pub(crate) const FILES_CHANGED_BY_UPDATE: &str = "Files the update changes";
pub(crate) const CHANGED_FROM_CURRENT: &str = "What the update changes";
pub(crate) const WAITING_UPDATE_ROW: &str = "Update waiting, not used yet";
pub(crate) const NO_CHANGES: &str = "Nothing changed in its files.";
pub(crate) const NO_WAITING_UPDATE: &str = "No update is waiting.";
pub(crate) const RUNS_CODE: &str = "runs code";
pub(crate) const NOT_ALLOWED_YET: &str = "not allowed yet";
pub(crate) const PREVIEW_DIFF_LINES: usize = 200;
pub(crate) const DESCRIPTION_PATH: &str = "Description";

/// What a version did to one file, beside its path: words, then lines added and removed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct FileChangeSummary {
    /// "new", "runs code": what the line counts do not say.
    pub(crate) words: Vec<&'static str>,
    pub(crate) added: usize,
    pub(crate) removed: usize,
}

impl FileChangeSummary {
    /// Every file of a first version is new, so its line count alone says so.
    pub(crate) fn of(file: &FileChanges, first_version: bool, not_allowed: bool) -> Self {
        let (added, removed) = match &file.content {
            ContentChanges::Text(text) => (text.added, text.removed),
            ContentChanges::Binary | ContentChanges::Same => (0, 0),
        };
        let counted = added + removed > 0;
        let presence = match (file.presence, &file.content) {
            (FilePresence::Added, _) => (!(first_version && counted)).then_some("new"),
            (FilePresence::Removed, _) => Some("removed"),
            (FilePresence::Kept, ContentChanges::Same) => None,
            (FilePresence::Kept, _) => (!counted).then_some("changed"),
        };
        let program = match file.executable_change {
            ExecutableChange::Became => Some("now runs as a program"),
            ExecutableChange::NoLonger => Some("no longer runs as a program"),
            ExecutableChange::Unchanged => file.runs_code.then_some(RUNS_CODE),
        };
        Self {
            words: [presence, program, not_allowed.then_some(NOT_ALLOWED_YET)]
                .into_iter()
                .flatten()
                .collect(),
            added,
            removed,
        }
    }

    /// The summary read aloud, where `+` and `−` and their colors say nothing.
    pub(crate) fn spoken(&self) -> String {
        let lines = |count: usize, change: &str| match count {
            0 => None,
            1 => Some(format!("1 line {change}")),
            count => Some(format!("{count} lines {change}")),
        };
        self.words
            .iter()
            .map(|word| (*word).to_owned())
            .chain(lines(self.added, "added"))
            .chain(lines(self.removed, "removed"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

pub(crate) fn binary_file_line(path: &str, presence: FilePresence) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    match presence {
        FilePresence::Added => format!("{name} added"),
        FilePresence::Removed => format!("{name} removed"),
        FilePresence::Kept => format!("{name} changed"),
    }
}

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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum VersionDiffState {
    #[default]
    Idle,
    Loading,
    Loaded,
    NothingWaiting,
    Error,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum RestoreState {
    #[default]
    Idle,
    Pending,
    Failed {
        message: SharedString,
        stale: bool,
    },
}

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VersionListRequest {
    resource_id: ResourceId,
    session: u64,
    generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DiffSubject {
    Version(RevisionId),
    WaitingUpdate { head: RevisionId },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VersionDiffRequest {
    resource_id: ResourceId,
    pub(crate) subject: DiffSubject,
    session: u64,
    generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VersionRestoreRequest {
    pub(crate) resource_id: ResourceId,
    /// The Resource's name, for the notice: the history's own, never the Library's selection.
    pub(crate) name: SharedString,
    pub(crate) revision_id: RevisionId,
    pub(crate) expected_head_revision_id: RevisionId,
    pub(crate) attempt_by: Option<String>,
    /// The restored version's number, when the picker knows it, for the notice.
    pub(crate) number: Option<usize>,
    session: u64,
}

impl VersionRestoreRequest {
    /// A restore of the published version `revision_id` over `expected_head_revision_id`,
    /// started outside the Version history (the details' version preview), whose own `session`
    /// says whether its answer still applies.
    pub(crate) const fn published(
        resource_id: ResourceId,
        name: SharedString,
        revision_id: RevisionId,
        number: Option<usize>,
        expected_head_revision_id: RevisionId,
        session: u64,
    ) -> Self {
        Self {
            resource_id,
            name,
            revision_id,
            expected_head_revision_id,
            attempt_by: None,
            number,
            session,
        }
    }

    pub(crate) const fn session(&self) -> u64 {
        self.session
    }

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VersionHistoryEvent {
    UseVersion,
    AllowPermissions,
    /// Open this Resource on the Evals page: its eval runs, and the versions an agent tried.
    OpenInEvals,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FocusRow {
    Expanded,
    Version(RevisionId),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum WaitingRow {
    #[default]
    Hidden,
    Collapsed,
    Expanded,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum InitialExpand {
    #[default]
    Default,
    Version(RevisionId),
    Collapse,
}

pub(crate) struct VersionHistory {
    library: Entity<LibrarySessionController>,
    pub(super) focus_handle: FocusHandle,
    resource_id: Option<ResourceId>,
    resource_name: SharedString,
    sources: Vec<NativeSourceRef>,
    session: u64,
    initial_expand: InitialExpand,
    waiting_row: WaitingRow,
    not_allowed: Vec<String>,
    list: VersionListState,
    list_generation: u64,
    list_task: Option<Task<()>>,
    selected: Option<RevisionId>,
    show_all_changes: bool,
    diff: VersionDiffState,
    pub(super) diff_listing: Option<DiffListing>,
    diff_generation: u64,
    diff_task: Option<Task<()>>,
    diff_busy: BusyRetry,
    restore: RestoreState,
    pub(super) focus_row: Option<FocusRow>,
    use_blocked: Option<SharedString>,
    scope: HistoryScope,
    rows: Rc<[usize]>,
}

impl EventEmitter<VersionHistoryEvent> for VersionHistory {}

impl VersionHistory {
    pub(crate) fn new(library: Entity<LibrarySessionController>, cx: &Context<Self>) -> Self {
        Self {
            library,
            focus_handle: cx.focus_handle(),
            resource_id: None,
            resource_name: SharedString::default(),
            sources: Vec::new(),
            session: 0,
            initial_expand: InitialExpand::Default,
            waiting_row: WaitingRow::Hidden,
            not_allowed: Vec::new(),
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
            scope: HistoryScope::Published,
            rows: Rc::from([]),
        }
    }

    pub(crate) const fn is_open(&self) -> bool {
        self.resource_id.is_some()
    }

    pub(crate) const fn resource_id(&self) -> Option<&ResourceId> {
        self.resource_id.as_ref()
    }

    pub(crate) const fn resource_name(&self) -> &SharedString {
        &self.resource_name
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

    pub(crate) fn shared_items(&self) -> Rc<[VersionHistoryItem]> {
        match &self.list {
            VersionListState::Loaded(items) => Rc::clone(items),
            _ => Rc::from([]),
        }
    }

    pub(crate) const fn shows_all_changes(&self) -> bool {
        self.show_all_changes
    }

    pub(crate) fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.items()
            .iter()
            .position(|item| &item.revision_id == selected)
    }

    pub(crate) fn selected_item(&self) -> Option<&VersionHistoryItem> {
        self.items().get(self.selected_index()?)
    }

    /// The rows the list draws; made again only when the list or its scope changes.
    pub(crate) fn rows(&self) -> Rc<[usize]> {
        Rc::clone(&self.rows)
    }

    pub(crate) const fn scope(&self) -> HistoryScope {
        self.scope
    }

    fn refresh_rows(&mut self) {
        self.rows = history_rows(self.items(), self.scope).into();
    }

    /// The versions an agent tried for `resource_id` and left unpublished, for their review in
    /// Evals. Use this version publishes one, as it would from the Version history.
    pub(crate) fn open_attempts(
        &mut self,
        resource_id: ResourceId,
        name: SharedString,
        cx: &mut Context<Self>,
    ) {
        self.begin_open(resource_id, name, None);
        self.scope = HistoryScope::Attempts;
        self.sources = Vec::new();
        self.request_list(cx);
        cx.notify();
    }

    pub(crate) fn open(
        &mut self,
        resource_id: ResourceId,
        name: SharedString,
        sources: Vec<NativeSourceRef>,
        select: Option<RevisionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_open(resource_id, name, select);
        self.sources = sources;
        self.focus_handle.focus(window, cx);
        self.request_list(cx);
        cx.notify();
    }

    pub(crate) fn open_waiting_update(
        &mut self,
        resource_id: ResourceId,
        name: SharedString,
        sources: Vec<NativeSourceRef>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_open(resource_id, name, None);
        self.waiting_row = WaitingRow::Collapsed;
        self.sources = sources;
        self.focus_handle.focus(window, cx);
        self.request_list(cx);
        cx.notify();
    }

    pub(crate) fn preload(
        &mut self,
        resource_id: ResourceId,
        name: SharedString,
        sources: Vec<NativeSourceRef>,
        cx: &mut Context<Self>,
    ) {
        self.begin_open(resource_id, name, None);
        self.sources = sources;
        self.request_list(cx);
        cx.notify();
    }

    pub(crate) fn has_earlier_versions(&self) -> bool {
        self.items().iter().any(|item| !item.is_current)
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }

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

    pub(crate) fn begin_open(
        &mut self,
        resource_id: ResourceId,
        name: SharedString,
        select: Option<RevisionId>,
    ) {
        self.reset();
        self.resource_id = Some(resource_id);
        self.resource_name = name;
        self.initial_expand = select.map_or(InitialExpand::Default, InitialExpand::Version);
        self.focus_row = Some(FocusRow::Expanded);
    }

    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        if self.resource_id.take().is_some() {
            self.reset();
            cx.notify();
        }
    }

    fn reset(&mut self) {
        self.session = self.session.wrapping_add(1);
        self.initial_expand = InitialExpand::Default;
        self.waiting_row = WaitingRow::Hidden;
        self.list = VersionListState::Idle;
        self.list_task = None;
        self.clear_selection();
        self.restore = RestoreState::Idle;
        self.focus_row = None;
        self.scope = HistoryScope::Published;
        self.refresh_rows();
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        if self.waiting_row == WaitingRow::Expanded {
            self.waiting_row = WaitingRow::Collapsed;
        }
        self.show_all_changes = false;
        self.diff = VersionDiffState::Idle;
        self.diff_listing = None;
        self.diff_generation = self.diff_generation.wrapping_add(1);
        self.diff_task = None;
        self.diff_busy.reset();
    }

    pub(crate) fn set_not_allowed(&mut self, paths: Vec<String>) {
        self.not_allowed = paths;
    }

    pub(crate) const fn shows_waiting_update(&self) -> bool {
        !matches!(self.waiting_row, WaitingRow::Hidden)
    }

    pub(crate) const fn waiting_update_open(&self) -> bool {
        matches!(self.waiting_row, WaitingRow::Expanded)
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
        let initial_expand = std::mem::take(&mut self.initial_expand);
        self.refresh_rows();
        let attempts = self.scope == HistoryScope::Attempts;
        let requested = match initial_expand {
            InitialExpand::Collapse => return None,
            InitialExpand::Version(requested) => Some(requested),
            InitialExpand::Default => None,
        };
        let requested = requested.and_then(|requested| {
            self.items()
                .iter()
                .find(|item| item.revision_id == requested && item.attempt.is_some() == attempts)
                .map(|item| item.revision_id.clone())
        });
        if let Some(revision_id) = requested {
            return Some(revision_id);
        }
        // The waiting update's row expands instead (`request_list`).
        if self.shows_waiting_update() {
            return None;
        }
        // The newest attempt, or the newest non-current version (saved copy or earlier
        // published), expands.
        self.items()
            .iter()
            .find(|item| !item.is_current && item.attempt.is_some() == attempts)
            .map(|item| item.revision_id.clone())
    }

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
                    let now = cx.update(|cx| crate::features::relative_time::local_now(cx));
                    VersionListState::Loaded(
                        project_version_history(&revisions, &sources, &comparisons, now)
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
                } else if history.shows_waiting_update() {
                    history.select_waiting_update(cx);
                }
                cx.notify();
            });
        }));
    }

    pub(crate) fn retry_failed_list(&mut self, cx: &mut Context<Self>) {
        if matches!(self.list, VersionListState::Error(_)) {
            self.request_list(cx);
        }
    }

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

    pub(crate) fn begin_waiting_selection(&mut self) -> Option<VersionDiffRequest> {
        if self.restore_pending() || !self.shows_waiting_update() {
            return None;
        }
        let head = self.items().iter().find(|item| item.is_current)?;
        let head = head.revision_id.clone();
        self.clear_selection();
        self.waiting_row = WaitingRow::Expanded;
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

    fn is_current_diff(&self, request: &VersionDiffRequest) -> bool {
        (request.session, request.generation) == (self.session, self.diff_generation)
    }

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

    pub(crate) fn toggle_waiting_update(&mut self, cx: &mut Context<Self>) {
        if self.restore_pending() {
            return;
        }
        if self.waiting_update_open() {
            self.clear_selection();
            cx.notify();
        } else {
            self.select_waiting_update(cx);
        }
    }

    pub(crate) fn toggle_all_changes(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_some() || self.waiting_update_open() {
            self.show_all_changes = !self.show_all_changes;
            cx.notify();
        }
    }

    pub(crate) fn select_version(&mut self, revision_id: RevisionId, cx: &mut Context<Self>) {
        cx.notify();
        let Some(request) = self.begin_selection(revision_id) else {
            return;
        };
        self.load_diff(request, cx);
    }

    pub(crate) fn select_waiting_update(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(request) = self.begin_waiting_selection() else {
            return;
        };
        self.load_diff(request, cx);
    }

    pub(crate) fn retry_diff(&mut self, cx: &mut Context<Self>) {
        if self.waiting_update_open() {
            self.select_waiting_update(cx);
        } else if let Some(selected) = self.selected.clone() {
            self.select_version(selected, cx);
        }
    }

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
                    .discover()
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
                .spawn(async move {
                    changes.map(|changes| DiffRows::build(&changes, &not_allowed).under_file_list())
                })
                .await;
            let _ = history.update(cx, |history, cx| {
                history.complete_diff_request(&completion, Ok(diff));
                cx.notify();
            });
        }));
    }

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
            name: self.resource_name.clone(),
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
            number: None,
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

    pub(crate) fn restore_committed(&mut self, request: &VersionRestoreRequest) -> bool {
        if !self.accepts_restore_completion(request) {
            return false;
        }
        self.restore = RestoreState::Idle;
        self.initial_expand = InitialExpand::Collapse;
        self.focus_row = Some(FocusRow::Version(request.revision_id.clone()));
        true
    }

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
        self.library.read(cx).request_handle(cx)
    }
}

#[cfg(test)]
mod tests;
