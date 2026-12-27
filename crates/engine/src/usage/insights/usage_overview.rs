//! The Usage overview: what each harness loads at session start, which Resources can go, and
//! which cost the most when used.
//!
//! Storage supplies metadata-only evidence ([`UsageEvidenceSet`]); this Module classifies it with
//! pure functions ([`classify`], [`build_overview`]) and the desktop only renders the result. No
//! function here reads a clock, a file, or a database.
//!
//! The verdict rules keep one promise: a Resource is never called unused without a session that
//! could have used it. Those are the sessions in which it had a fair chance to be used
//! ([`OfferedSessions`]): for a harness that records what it offers each session
//! ([`OfferGrade::Recorded`]), the sessions whose list includes it; for any other, the sessions
//! that started once Kitling first saw it in that harness ([`OfferGrade::Inferred`]). A Resource
//! no reporting harness offered in a session in the window is held back
//! ([`HeldBack::NotOffered`]); one offered in any session and loaded in none is unused. Every
//! reporting harness the Resource reaches must have read its history completely, because a
//! history still being read, or one that can't be read, may hold the loads that say otherwise
//! ([`HeldBack::HistoryUnread`]). A supported harness that has never recorded a session and
//! cannot be read (not installed) has nothing to say and counts as unreported
//! ([`reports_usage`]). The overview counts what it held back ([`HeldBackCounts`]), so an empty
//! *Can go* list is never read as "everything was used".

use std::collections::{BTreeSet, HashMap};

use domain::{
    harness::HarnessId,
    identifiers::{BundleDigest, ResourceId},
    lineage::Precondition,
    resource::{ResourceKind, Scope},
};

use crate::insights::activity::{ActivityContractError, ActivityCoverageStatus, ActivityWindow};
use crate::usage::UsageSupport;

const MILLIS_PER_DAY: i64 = 24 * 60 * 60 * 1_000;

/// Most rows in [`UsageOverview::candidates`].
///
/// Bounds the *Can go* list the desktop renders and holds in memory; the full count stays in
/// [`UsageOverview::candidate_count`]. Lowering it hides the cheapest candidates first, since the
/// list is sorted by idle cost.
pub const MAX_CANDIDATES: usize = 500;

/// Most rows in [`UsageOverview::listed`], the page's list of what can be trimmed.
///
/// The list is sorted by idle cost, so lowering it hides the cheapest listings first. The full
/// counts stay in [`UsageOverview::listed_counts`].
pub const MAX_LISTED: usize = 500;

pub const MAX_INSTRUCTIONS: usize = 20;

pub const LOAD_BUCKETS: usize = 8;

/// Sessions per day with a load at which a Resource still counts as used often ([`is_used_often`]).
///
/// The sessions are those of the reporting harnesses it reaches. Raising it counts more
/// Resources as used often; lowering it moves them to "sometimes".
pub const OFTEN_SESSIONS_PER_LOAD_DAY: u64 = 10;

pub const MIN_LOADS_FOR_TREND: u64 = 4;

/// Lines an Instruction file should stay under.
///
/// From Claude Code's memory guidance: "target under 200 lines per CLAUDE.md file. Longer files
/// consume more context and reduce adherence." The page says so beside an Instruction longer
/// than this; raising it flags fewer files.
pub const INSTRUCTION_LINES_GUIDANCE: u64 = 200;

pub const MAX_HARNESS_CONTEXTS: usize = 64;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeletionCandidate {
    NeverUsed,
    LastUsed {
        at_ms: i64,
    },
    CopyOf {
        used: ResourceId,
        used_origin: ResourceOrigin,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeldBack {
    Unknown,
    /// No reporting harness it reaches offered it in a session in the window.
    NotOffered,
    /// A reporting harness it reaches hasn't read its whole history: the scan is still catching
    /// up, or the history is missing or unreadable.
    HistoryUnread,
    ProjectScope,
    Kept,
    Off,
    /// Automatic invocation is off ([`ResourceEvidence::automatic_invocation_off`]), so every
    /// harness it reaches leaves it out of the list given at session start: it costs nothing
    /// until called by name, by the person's choice.
    AutomaticInvocationOff,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UsageVerdict {
    Used {
        loads: u64,
        /// Days with a load ([`HarnessLoads::days`]), each harness's own.
        days: u64,
        last_at_ms: i64,
    },
    Candidate(DeletionCandidate),
    HeldBack(HeldBack),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsageOverviewRequest {
    pub window: ActivityWindow,
    pub now_ms: i64,
}

impl UsageOverviewRequest {
    #[must_use]
    pub const fn new(window: ActivityWindow, now_ms: i64) -> Self {
        Self { window, now_ms }
    }

    pub const fn validate(&self) -> Result<(), ActivityContractError> {
        if self.now_ms < 0 {
            return Err(ActivityContractError::InvalidTimestamp);
        }
        Ok(())
    }

    #[must_use]
    pub const fn window_start_day_ms(&self) -> Option<i64> {
        match self.window.cutoff_ms(self.now_ms) {
            Some(cutoff) => Some(utc_day_start_ms(cutoff)),
            None => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceOrigin {
    Local,
    Catalog,
    Git,
    Marketplace,
}

/// Why a turned-off Resource still loads in a harness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OffCopyOrigin {
    /// The person's own copy discovered in the harness folder (`native_sources`).
    UserCopy,
    /// A copy Kitling installed that was later edited in the harness folder (`installations`).
    ModifiedCopy,
    /// Provided by an enabled harness plugin; managed by that plugin.
    Plugin,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OffCopy {
    pub harness: HarnessId,
    pub origin: OffCopyOrigin,
    /// On-disk path for Reveal in Finder (`None` for plugin-managed copies).
    pub path: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ResourceDelivery {
    pub harness: HarnessId,
    pub scope: Scope,
    /// Epoch milliseconds Kitling first saw the Resource in the harness: seeded from the file's
    /// birth time and moved earlier by the earliest recorded session that offered it, never
    /// later. `None` when unknown.
    pub since_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OfferGrade {
    Recorded,
    Inferred,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OfferedSessions {
    pub grade: OfferGrade,
    pub sessions: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessAvailability {
    pub harness: HarnessId,
    pub offered_sessions: u64,
    pub exposed_sessions: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessLoads {
    pub harness: HarnessId,
    pub loads: u64,
    /// The days with a load. A session can load a Resource many times, and history doesn't say
    /// which loads share one, so this is what loads are weighed against sessions by.
    pub days: u64,
    pub last_at_ms: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessFootprint {
    pub harness: HarnessId,
    pub scope: Scope,
    pub listing_tokens: Option<u64>,
    pub listing_chars: Option<u64>,
    pub per_use_tokens: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceEvidence {
    pub resource_id: ResourceId,
    pub name: String,
    pub kind: ResourceKind,
    pub origin: ResourceOrigin,
    pub precondition: Precondition,
    pub created_at_ms: Option<i64>,
    pub deliveries: Vec<ResourceDelivery>,
    pub availability: Vec<HarnessAvailability>,
    pub loads: Vec<HarnessLoads>,
    pub last_loaded_at_ms: Option<i64>,
    pub load_buckets: Vec<u64>,
    pub footprints: Vec<HarnessFootprint>,
    pub instruction_lines: Option<u64>,
    pub kept_bundle_digest: Option<BundleDigest>,
    /// Whether the user turned it off (Turn off): never suggested for deletion.
    pub off: bool,
    /// Whether it is a Skill or Command whose automatic invocation is off: the model may not
    /// invoke it on its own ("only when I ask").
    pub automatic_invocation_off: bool,
    /// Leftover harness copies when `off` is `true` (empty for active Resources).
    pub off_copies: Vec<OffCopy>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessEvidence {
    pub harness: HarnessId,
    pub support: UsageSupport,
    pub coverage: ActivityCoverageStatus,
    pub sessions: u64,
    pub first_session_at_ms: Option<i64>,
    pub listing_budget_chars: Option<u64>,
    pub records_offered_skills: bool,
    /// Whether each load carries the time it happened. `false` when loads are dated by their
    /// session's transcript file (Cursor), so they place a load in the window but draw no trend
    /// ([`UsageRow::load_buckets`]).
    pub times_loads: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextSnapshot {
    pub harness: HarnessId,
    pub day_start_ms: i64,
    pub idle_tokens: u64,
    pub listing_chars: Option<u64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageEvidenceSet {
    pub harnesses: Vec<HarnessEvidence>,
    pub resources: Vec<ResourceEvidence>,
    /// Per harness, the earliest snapshot on or after
    /// [`UsageOverviewRequest::window_start_day_ms`] (the oldest for
    /// [`ActivityWindow::Lifetime`]); harnesses without one are omitted.
    pub baselines: Vec<ContextSnapshot>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessContext {
    pub harness: HarnessId,
    pub support: UsageSupport,
    pub coverage: ActivityCoverageStatus,
    pub sessions: Option<u64>,
    pub idle_tokens: u64,
    pub instruction_tokens: u64,
    pub skill_tokens: u64,
    pub agent_tokens: u64,
    /// Of `skill_tokens` and `agent_tokens`, the listings of Resources this harness loaded in
    /// the window.
    pub picked_up_tokens: u64,
    /// Of `skill_tokens` and `agent_tokens`, the listings of Resources this harness didn't load
    /// in the window. Only a harness that reports usage with complete coverage can say so.
    pub not_picked_up_tokens: u64,
    /// Idle tokens at the window start, from the day's [`ContextSnapshot`]; `None` hides the
    /// change. A snapshot more than a day after the window start is no baseline for it, so a
    /// window older than the history reads `None`, never a made-up zero change.
    pub idle_tokens_at_window_start: Option<u64>,
    /// The listing budget meter, only when the harness's budget is verified.
    pub listing_budget: Option<ListingBudget>,
    pub records_offered_skills: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListingBudget {
    pub used_chars: u64,
    pub limit_chars: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HarnessReport {
    Unreported,
    Reported {
        loads: u64,
        sessions: u64,
        coverage: ActivityCoverageStatus,
        offered: OfferedSessions,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessUsageReport {
    pub harness: HarnessId,
    pub report: HarnessReport,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageEvidence {
    pub harnesses: Vec<HarnessUsageReport>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageRow {
    pub resource_id: ResourceId,
    pub name: String,
    pub kind: ResourceKind,
    pub origin: ResourceOrigin,
    pub precondition: Precondition,
    pub idle_tokens: u64,
    /// Everything the harness with that largest listing loads at session start
    /// ([`HarnessContext::idle_tokens`]): what [`Self::idle_tokens`] is a share of. 0 when no
    /// listing is known.
    pub idle_context_tokens: u64,
    pub per_use_tokens: Option<u64>,
    /// Loads in each of [`LOAD_BUCKETS`] equal slices of the window, oldest first; empty when
    /// nothing was loaded, the window has no start, or only harnesses that do not time their
    /// loads ([`HarnessEvidence::times_loads`]) loaded it.
    pub load_buckets: Vec<u64>,
    pub instruction_lines: Option<u64>,
    pub verdict: UsageVerdict,
    pub evidence: UsageEvidence,
    /// Leftover harness copies keeping a turned-off Resource loading (empty for other verdicts).
    pub off_copies: Vec<OffCopy>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ListedCounts {
    pub used: usize,
    pub not_used: usize,
    pub likely_unused: usize,
    pub not_judged: HeldBackCounts,
}

impl ListedCounts {
    #[must_use]
    pub const fn total(&self) -> usize {
        self.used + self.not_used + self.likely_unused + self.not_judged.total()
    }

    /// Counts `row` where its verdict puts it.
    pub fn add(&mut self, row: &UsageRow) {
        *self.slot(row) += 1;
    }

    /// Takes `row` back out of the count [`Self::add`] put it in, as when a pending change
    /// takes it off the list before the next read.
    pub fn remove(&mut self, row: &UsageRow) {
        let slot = self.slot(row);
        *slot = slot.saturating_sub(1);
    }

    fn slot(&mut self, row: &UsageRow) -> &mut usize {
        let held = &mut self.not_judged;
        match row.verdict {
            UsageVerdict::Used { .. } => &mut self.used,
            UsageVerdict::Candidate(_) => &mut self.not_used,
            UsageVerdict::HeldBack(_) if likely_unused(row) => &mut self.likely_unused,
            UsageVerdict::HeldBack(reason) => match reason {
                HeldBack::Unknown => &mut held.unknown,
                HeldBack::NotOffered => &mut held.not_offered,
                HeldBack::HistoryUnread => &mut held.history_unread,
                HeldBack::ProjectScope => &mut held.project_scope,
                HeldBack::Kept => &mut held.kept,
                HeldBack::Off => &mut held.off,
                HeldBack::AutomaticInvocationOff => &mut held.automatic_invocation_off,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HeldBackCounts {
    pub unknown: usize,
    pub not_offered: usize,
    pub history_unread: usize,
    pub project_scope: usize,
    pub kept: usize,
    pub off: usize,
    pub automatic_invocation_off: usize,
}

impl HeldBackCounts {
    #[must_use]
    pub const fn total(&self) -> usize {
        self.unknown
            + self.not_offered
            + self.history_unread
            + self.project_scope
            + self.kept
            + self.off
            + self.automatic_invocation_off
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageOverview {
    pub window: ActivityWindow,
    pub harnesses: Vec<HarnessContext>,
    pub candidates: Vec<UsageRow>,
    pub candidate_count: usize,
    pub used_count: usize,
    pub used_often_count: usize,
    pub held_back: HeldBackCounts,
    /// *Instructions*: every Instruction with idle cost, by idle cost descending, at most
    /// [`MAX_INSTRUCTIONS`]. An Instruction applies in full every session, so it is listed
    /// whatever its verdict.
    pub instructions: Vec<UsageRow>,
    /// What can be trimmed: every Skill, Agent and Command, whatever its verdict and even when
    /// its listing size is unknown, by idle cost descending, at most [`MAX_LISTED`]. A Resource
    /// with automatic invocation off, or turned off with no copy left in any harness, loads
    /// nothing, so it is never listed; [`Self::held_back`] counts it. One turned off whose own
    /// copy stays in a harness still loads there, and is listed.
    pub listed: Vec<UsageRow>,
    pub listed_counts: ListedCounts,
}

/// Classifies one Resource.
///
/// `used_copy` is another Resource with the same kind and name that was loaded in the window;
/// [`build_overview`] finds it. The checks run in this order, and the first that applies wins:
/// used in the window, off, automatic invocation off where every harness it reaches leaves it out
/// of the startup list, kept at this revision, project scope only, no reporting harness, a
/// reporting harness whose history isn't fully read, no reporting harness that offered it in a
/// session ([`offered_sessions`]), a used copy, then last used or never used.
#[must_use]
pub fn classify(
    resource: &ResourceEvidence,
    harnesses: &[HarnessEvidence],
    used_copy: Option<&UsedCopy>,
    request: &UsageOverviewRequest,
) -> UsageVerdict {
    let loads = window_loads(resource);
    if loads > 0 {
        let last_at_ms = resource
            .loads
            .iter()
            .map(|harness| harness.last_at_ms)
            .max()
            .unwrap_or(request.now_ms);
        let days = resource.loads.iter().map(|harness| harness.days).sum();
        return UsageVerdict::Used {
            loads,
            days,
            last_at_ms,
        };
    }
    // Turned off: it costs nothing now and is kept on purpose, so it is never suggested.
    if resource.off {
        return UsageVerdict::HeldBack(HeldBack::Off);
    }
    // Automatic invocation off: a choice, and free at session start wherever its listing is
    // known to be empty. A harness still listing it keeps it judged like any other.
    if resource.automatic_invocation_off && lists_nothing(resource) {
        return UsageVerdict::HeldBack(HeldBack::AutomaticInvocationOff);
    }
    if resource
        .kept_bundle_digest
        .as_ref()
        .is_some_and(|kept| Some(kept) == resource.precondition.bundle_digest())
    {
        return UsageVerdict::HeldBack(HeldBack::Kept);
    }
    let user_harnesses = user_harnesses(resource);
    if user_harnesses.is_empty() && !resource.deliveries.is_empty() {
        return UsageVerdict::HeldBack(HeldBack::ProjectScope);
    }
    let reporting = user_harnesses
        .iter()
        .filter_map(|harness| harness_evidence(harnesses, *harness))
        .filter(|evidence| reports_usage(evidence))
        .collect::<Vec<_>>();
    if reporting.is_empty() {
        return UsageVerdict::HeldBack(HeldBack::Unknown);
    }
    if reporting
        .iter()
        .any(|evidence| evidence.coverage != ActivityCoverageStatus::Complete)
    {
        return UsageVerdict::HeldBack(HeldBack::HistoryUnread);
    }
    if reporting
        .iter()
        .all(|evidence| offered_sessions(resource, evidence, request).sessions == 0)
    {
        return UsageVerdict::HeldBack(HeldBack::NotOffered);
    }
    if let Some(used) = used_copy {
        return UsageVerdict::Candidate(DeletionCandidate::CopyOf {
            used: used.resource_id.clone(),
            used_origin: used.origin,
        });
    }
    UsageVerdict::Candidate(
        resource
            .last_loaded_at_ms
            .map_or(DeletionCandidate::NeverUsed, |at_ms| {
                DeletionCandidate::LastUsed { at_ms }
            }),
    )
}

#[must_use]
pub fn build_overview(
    evidence: &UsageEvidenceSet,
    request: &UsageOverviewRequest,
) -> UsageOverview {
    let used_copies = used_copies(&evidence.resources);
    let contexts = harness_contexts(evidence, request);
    let rows = evidence
        .resources
        .iter()
        .map(|resource| {
            let verdict = classify(
                resource,
                &evidence.harnesses,
                used_copies.get(&resource.resource_id),
                request,
            );
            row(resource, &evidence.harnesses, &contexts, verdict, request)
        })
        .collect::<Vec<_>>();

    let mut contexts = contexts;
    split_by_harness(&mut contexts, &evidence.resources);
    let mut used_count = 0_usize;
    let mut used_often_count = 0_usize;
    let mut held_back = HeldBackCounts::default();
    for row in &rows {
        match row.verdict {
            UsageVerdict::Used { .. } => {
                used_count += 1;
                used_often_count += usize::from(is_used_often(row));
            }
            UsageVerdict::Candidate(_) => {}
            UsageVerdict::HeldBack(reason) => {
                *match reason {
                    HeldBack::Unknown => &mut held_back.unknown,
                    HeldBack::NotOffered => &mut held_back.not_offered,
                    HeldBack::HistoryUnread => &mut held_back.history_unread,
                    HeldBack::ProjectScope => &mut held_back.project_scope,
                    HeldBack::Kept => &mut held_back.kept,
                    HeldBack::Off => &mut held_back.off,
                    HeldBack::AutomaticInvocationOff => &mut held_back.automatic_invocation_off,
                } += 1;
            }
        }
    }

    // An Instruction applies in full every session, so no load recorded doesn't make it unused.
    let mut candidates = rows
        .iter()
        .filter(|row| {
            row.kind != ResourceKind::Instruction
                && matches!(row.verdict, UsageVerdict::Candidate(_))
        })
        .collect::<Vec<_>>();
    let candidate_count = candidates.len();
    let candidates = most_idle(&mut candidates, MAX_CANDIDATES);

    let mut instructions = rows
        .iter()
        .filter(|row| row.idle_tokens > 0 && row.kind == ResourceKind::Instruction)
        .collect::<Vec<_>>();
    let instructions = most_idle(&mut instructions, MAX_INSTRUCTIONS);

    let mut listed = rows
        .into_iter()
        .filter(|row| row.kind != ResourceKind::Instruction)
        .filter(|row| match row.verdict {
            UsageVerdict::HeldBack(HeldBack::AutomaticInvocationOff) => false,
            UsageVerdict::HeldBack(HeldBack::Off) => row.idle_tokens > 0,
            _ => true,
        })
        .collect::<Vec<_>>();
    let mut listed_counts = ListedCounts::default();
    for row in &listed {
        listed_counts.add(row);
    }
    listed.sort_by(by_idle_tokens);
    listed.truncate(MAX_LISTED);

    UsageOverview {
        window: request.window,
        harnesses: contexts,
        candidates,
        candidate_count,
        used_count,
        used_often_count,
        held_back,
        instructions,
        listed,
        listed_counts,
    }
}

#[must_use]
pub fn strongest_unused_evidence(row: &UsageRow) -> Option<(HarnessId, u64)> {
    row.evidence
        .harnesses
        .iter()
        .filter_map(|report| match report.report {
            HarnessReport::Reported {
                loads: 0,
                coverage: ActivityCoverageStatus::Complete,
                offered,
                ..
            } if offered.sessions > 0 => Some((report.harness, offered.sessions)),
            HarnessReport::Reported { .. } | HarnessReport::Unreported => None,
        })
        .reduce(|strongest, report| {
            if report.1 > strongest.1 {
                report
            } else {
                strongest
            }
        })
}

/// Whether a row is not picked up: a deletion candidate, or likely unused.
///
/// A held-back row counts when [`likely_unused`]: turning it off is undone in a click, so one
/// harness's evidence is enough to say so, though Delete waits for every harness to agree.
#[must_use]
pub fn not_picked_up(row: &UsageRow) -> bool {
    matches!(row.verdict, UsageVerdict::Candidate(_)) || likely_unused(row)
}

/// Whether a row earns its place: used in the window, or kept by the person.
#[must_use]
pub const fn earns_its_place(row: &UsageRow) -> bool {
    matches!(
        row.verdict,
        UsageVerdict::Used { .. } | UsageVerdict::HeldBack(HeldBack::Kept)
    )
}

/// Adds each Skill, Agent and Command's listing in every harness it reaches to that harness's
/// picked-up share when that harness loaded it in the window, else to its not-picked-up share.
/// Each harness speaks for its own sessions only, whatever the Resource's verdict: one used only
/// in Codex wasn't picked up in Claude Code, and one kept or turned off that still loads went
/// unused where nothing loaded it. A harness that doesn't report usage says neither. An
/// Instruction is always loaded, so it counts in neither.
fn split_by_harness(contexts: &mut [HarnessContext], resources: &[ResourceEvidence]) {
    for resource in resources
        .iter()
        .filter(|resource| resource.kind != ResourceKind::Instruction)
    {
        for harness in user_harnesses(resource) {
            let Some(context) = contexts.iter_mut().find(|context| {
                context.harness == harness && context.support == UsageSupport::Supported
            }) else {
                continue;
            };
            let tokens = user_listing(resource, harness)
                .and_then(|listing| listing.listing_tokens)
                .unwrap_or(0);
            let picked_up = resource
                .loads
                .iter()
                .any(|loads| loads.harness == harness && loads.loads > 0);
            let share = if picked_up {
                &mut context.picked_up_tokens
            } else {
                &mut context.not_picked_up_tokens
            };
            *share = share.saturating_add(tokens);
        }
    }
}

/// Whether every harness `resource` reaches lists none of it at session start: each listing is
/// known and empty.
fn lists_nothing(resource: &ResourceEvidence) -> bool {
    let harnesses = user_harnesses(resource);
    !harnesses.is_empty()
        && harnesses.into_iter().all(|harness| {
            user_listing(resource, harness).is_some_and(|listing| listing.listing_tokens == Some(0))
        })
}

/// Whether a held-back row is still likely unused.
///
/// One harness with complete history offered it in a session without a load
/// ([`strongest_unused_evidence`]), though the verdict, which every harness must agree on because
/// Delete is Library-wide, can't say so yet. A kept or off row, or one with automatic invocation
/// off, is the person's choice, so it never is.
#[must_use]
pub fn likely_unused(row: &UsageRow) -> bool {
    matches!(
        row.verdict,
        UsageVerdict::HeldBack(
            HeldBack::Unknown | HeldBack::HistoryUnread | HeldBack::ProjectScope
        )
    ) && strongest_unused_evidence(row).is_some()
}

const fn load_days_of(row: &UsageRow) -> u64 {
    match row.verdict {
        UsageVerdict::Used { days, .. } => days,
        UsageVerdict::Candidate(_) | UsageVerdict::HeldBack(_) => 0,
    }
}

#[must_use]
pub fn reported_sessions(evidence: &UsageEvidence) -> u64 {
    evidence
        .harnesses
        .iter()
        .fold(0_u64, |total, report| match report.report {
            HarnessReport::Reported { sessions, .. } => total.saturating_add(sessions),
            HarnessReport::Unreported => total,
        })
}

#[must_use]
pub fn is_used_often(row: &UsageRow) -> bool {
    let sessions = reported_sessions(&row.evidence);
    sessions > 0 && load_days_of(row).saturating_mul(OFTEN_SESSIONS_PER_LOAD_DAY) >= sessions
}

#[must_use]
pub fn is_fading(load_buckets: &[u64]) -> bool {
    let (older, newer) = load_buckets.split_at(load_buckets.len() / 2);
    let sum = |loads: &[u64]| {
        loads
            .iter()
            .fold(0_u64, |total, loads| total.saturating_add(*loads))
    };
    let (older, newer) = (sum(older), sum(newer));
    older.saturating_add(newer) >= MIN_LOADS_FOR_TREND && older >= newer.saturating_mul(3)
}

fn window_loads(resource: &ResourceEvidence) -> u64 {
    resource
        .loads
        .iter()
        .fold(0_u64, |total, harness| total.saturating_add(harness.loads))
}

fn user_harnesses(resource: &ResourceEvidence) -> BTreeSet<HarnessId> {
    resource
        .deliveries
        .iter()
        .filter(|delivery| delivery.scope == Scope::User)
        .map(|delivery| delivery.harness)
        .collect()
}

/// Sessions of `harness` in the window in which `resource` had a fair chance to be used.
///
/// A Skill in a harness that records what it offers counts the sessions whose list includes it
/// ([`OfferGrade::Recorded`]); a Skill the list never named counts none. Anything else counts
/// the sessions since Kitling first saw it there ([`OfferGrade::Inferred`]). When storage has no
/// first-seen count, a Resource there since before the window (or at an unknown time) counts
/// every session and one that arrived inside it counts none; one the harness has only in
/// Projects counts none either, since its sessions elsewhere could not use it. Never more than
/// the harness's sessions.
#[must_use]
pub fn offered_sessions(
    resource: &ResourceEvidence,
    harness: &HarnessEvidence,
    request: &UsageOverviewRequest,
) -> OfferedSessions {
    let availability = resource
        .availability
        .iter()
        .find(|availability| availability.harness == harness.harness);
    if harness.records_offered_skills && resource.kind == ResourceKind::Skill {
        return OfferedSessions {
            grade: OfferGrade::Recorded,
            sessions: availability
                .map_or(0, |availability| availability.offered_sessions)
                .min(harness.sessions),
        };
    }
    let sessions = availability
        .and_then(|availability| availability.exposed_sessions)
        .unwrap_or_else(|| {
            let cutoff_ms = request.window.cutoff_ms(request.now_ms);
            if only_in_projects(resource, harness.harness) {
                0
            } else if exposed_since_ms(resource, harness.harness)
                .is_none_or(|since| cutoff_ms.is_none_or(|cutoff| since <= cutoff))
            {
                harness.sessions
            } else {
                0
            }
        });
    OfferedSessions {
        grade: OfferGrade::Inferred,
        sessions: sessions.min(harness.sessions),
    }
}

fn only_in_projects(resource: &ResourceEvidence, harness: HarnessId) -> bool {
    let mut scopes = resource
        .deliveries
        .iter()
        .filter(|delivery| delivery.harness == harness)
        .map(|delivery| delivery.scope)
        .peekable();
    scopes.peek().is_some() && scopes.all(|scope| scope == Scope::Project)
}

fn exposed_since_ms(resource: &ResourceEvidence, harness: HarnessId) -> Option<i64> {
    resource
        .deliveries
        .iter()
        .filter(|delivery| delivery.harness == harness && delivery.scope == Scope::User)
        .filter_map(|delivery| delivery.since_ms)
        .min()
        .or(resource.created_at_ms)
}

/// Whether a harness reports usage.
///
/// Kitling supports it, and it has either recorded a session or can be read now. One with
/// neither (its history is missing because it is not installed) has nothing to say, so it
/// counts as unreported rather than holding every Resource it reaches back. One that has
/// reported before and cannot be read now still reports, and its coverage holds Resources back.
#[must_use]
pub fn reports_usage(evidence: &HarnessEvidence) -> bool {
    evidence.support == UsageSupport::Supported
        && (evidence.coverage != ActivityCoverageStatus::Unavailable
            || evidence.first_session_at_ms.is_some())
}

fn harness_evidence(harnesses: &[HarnessEvidence], harness: HarnessId) -> Option<&HarnessEvidence> {
    harnesses
        .iter()
        .find(|evidence| evidence.harness == harness)
}

fn user_listing(resource: &ResourceEvidence, harness: HarnessId) -> Option<HarnessFootprint> {
    resource
        .footprints
        .iter()
        .filter(|footprint| footprint.harness == harness && footprint.scope == Scope::User)
        .max_by_key(|footprint| footprint.listing_tokens)
        .copied()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsedCopy {
    pub resource_id: ResourceId,
    pub origin: ResourceOrigin,
}

fn used_copies(resources: &[ResourceEvidence]) -> HashMap<ResourceId, UsedCopy> {
    let mut groups = HashMap::<(ResourceKind, String), Vec<(&ResourceEvidence, u64)>>::new();
    for resource in resources {
        groups
            .entry((resource.kind, resource.name.to_lowercase()))
            .or_default()
            .push((resource, window_loads(resource)));
    }
    let mut copies = HashMap::new();
    for members in groups.values().filter(|members| members.len() > 1) {
        let Some((best_used, _)) =
            members
                .iter()
                .filter(|(_, loads)| *loads > 0)
                .max_by(|left, right| {
                    left.1
                        .cmp(&right.1)
                        .then_with(|| right.0.resource_id.cmp(&left.0.resource_id))
                })
        else {
            continue;
        };
        for (unused, _) in members.iter().filter(|(_, loads)| *loads == 0) {
            copies.insert(
                unused.resource_id.clone(),
                UsedCopy {
                    resource_id: best_used.resource_id.clone(),
                    origin: best_used.origin,
                },
            );
        }
    }
    copies
}

fn row(
    resource: &ResourceEvidence,
    harnesses: &[HarnessEvidence],
    contexts: &[HarnessContext],
    verdict: UsageVerdict,
    request: &UsageOverviewRequest,
) -> UsageRow {
    // The largest listing, and the harness that loads it (the first in id order on a tie).
    let (idle_tokens, idle_harness) = user_harnesses(resource)
        .into_iter()
        .filter_map(|harness| Some((user_listing(resource, harness)?.listing_tokens?, harness)))
        .fold((0_u64, None), |largest, (tokens, harness)| {
            if largest.1.is_none() || tokens > largest.0 {
                (tokens, Some(harness))
            } else {
                largest
            }
        });
    let idle_context_tokens = contexts
        .iter()
        .find(|context| Some(context.harness) == idle_harness)
        .map_or(0, |context| context.idle_tokens);
    let per_use_tokens = resource
        .footprints
        .iter()
        .map(|footprint| footprint.per_use_tokens)
        .max();
    let reached = resource
        .deliveries
        .iter()
        .map(|delivery| delivery.harness)
        .chain(resource.loads.iter().map(|loads| loads.harness))
        .collect::<BTreeSet<_>>();
    let evidence = UsageEvidence {
        harnesses: reached
            .into_iter()
            .map(|harness| HarnessUsageReport {
                harness,
                report: match harness_evidence(harnesses, harness) {
                    Some(evidence) if reports_usage(evidence) => HarnessReport::Reported {
                        loads: resource
                            .loads
                            .iter()
                            .filter(|loads| loads.harness == harness)
                            .fold(0_u64, |total, loads| total.saturating_add(loads.loads)),
                        sessions: evidence.sessions,
                        coverage: evidence.coverage,
                        offered: offered_sessions(resource, evidence, request),
                    },
                    _ => HarnessReport::Unreported,
                },
            })
            .collect(),
    };
    UsageRow {
        resource_id: resource.resource_id.clone(),
        name: resource.name.clone(),
        kind: resource.kind,
        origin: resource.origin,
        precondition: resource.precondition.clone(),
        idle_tokens,
        idle_context_tokens,
        per_use_tokens,
        load_buckets: if has_timed_loads(resource, harnesses) {
            resource.load_buckets.clone()
        } else {
            Vec::new()
        },
        instruction_lines: resource.instruction_lines,
        off_copies: if matches!(verdict, UsageVerdict::HeldBack(HeldBack::Off)) {
            resource.off_copies.clone()
        } else {
            Vec::new()
        },
        verdict,
        evidence,
    }
}

fn has_timed_loads(resource: &ResourceEvidence, harnesses: &[HarnessEvidence]) -> bool {
    resource.loads.iter().any(|loads| {
        loads.loads > 0
            && harness_evidence(harnesses, loads.harness).is_none_or(|harness| harness.times_loads)
    })
}

fn idle_contexts_by_harness(
    supported: impl Iterator<Item = HarnessId>,
    resources: &[ResourceEvidence],
) -> std::collections::BTreeMap<HarnessId, IdleContext> {
    let mut contexts = supported
        .map(|harness| (harness, IdleContext::default()))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut seen_for_resource = BTreeSet::new();
    for resource in resources {
        seen_for_resource.clear();
        for delivery in &resource.deliveries {
            if delivery.scope != Scope::User || !seen_for_resource.insert(delivery.harness) {
                continue;
            }
            let idle = contexts.entry(delivery.harness).or_default();
            if let Some(listing) = user_listing(resource, delivery.harness) {
                let tokens = listing.listing_tokens.unwrap_or(0);
                let part = match resource.kind {
                    ResourceKind::Instruction => &mut idle.instruction_tokens,
                    ResourceKind::Skill | ResourceKind::Command => &mut idle.skill_tokens,
                    ResourceKind::Agent => &mut idle.agent_tokens,
                };
                *part = part.saturating_add(tokens);
                if resource.kind != ResourceKind::Instruction {
                    idle.listing_chars = idle
                        .listing_chars
                        .saturating_add(listing.listing_chars.unwrap_or(0));
                }
            }
        }
    }
    contexts
}

#[derive(Clone, Copy, Debug, Default)]
struct IdleContext {
    instruction_tokens: u64,
    skill_tokens: u64,
    agent_tokens: u64,
    listing_chars: u64,
}

impl IdleContext {
    const fn tokens(&self) -> u64 {
        self.instruction_tokens
            .saturating_add(self.skill_tokens)
            .saturating_add(self.agent_tokens)
    }
}

/// `supported` are the harnesses that report usage: each has a row, even with nothing delivered.
#[must_use]
pub fn context_snapshots(
    supported: impl Iterator<Item = HarnessId>,
    resources: &[ResourceEvidence],
    day_start_ms: i64,
) -> Vec<ContextSnapshot> {
    idle_contexts_by_harness(supported, resources)
        .into_iter()
        .take(MAX_HARNESS_CONTEXTS)
        .map(|(harness, idle)| ContextSnapshot {
            harness,
            day_start_ms,
            idle_tokens: idle.tokens(),
            listing_chars: Some(idle.listing_chars),
        })
        .collect()
}

#[must_use]
pub const fn utc_day_start_ms(at_ms: i64) -> i64 {
    at_ms - at_ms.rem_euclid(MILLIS_PER_DAY)
}

/// The idle tokens `harness` loaded when the window started: its earliest snapshot from the
/// window start's day, accepted only when it is from that day or the next. Without one the
/// change is unknown. The lifetime view takes the oldest snapshot.
fn idle_at_window_start(
    evidence: &UsageEvidenceSet,
    harness: HarnessId,
    request: &UsageOverviewRequest,
) -> Option<u64> {
    let start_day = request.window_start_day_ms();
    let snapshot = evidence
        .baselines
        .iter()
        .filter(|snapshot| snapshot.harness == harness)
        .filter(|snapshot| start_day.is_none_or(|start| snapshot.day_start_ms >= start))
        .min_by_key(|snapshot| snapshot.day_start_ms)?;
    start_day
        .is_none_or(|start| snapshot.day_start_ms <= start.saturating_add(MILLIS_PER_DAY))
        .then_some(snapshot.idle_tokens)
}

fn harness_contexts(
    evidence: &UsageEvidenceSet,
    request: &UsageOverviewRequest,
) -> Vec<HarnessContext> {
    let supported = evidence
        .harnesses
        .iter()
        .filter(|harness| harness.support == UsageSupport::Supported)
        .map(|harness| harness.harness);
    idle_contexts_by_harness(supported, &evidence.resources)
        .into_iter()
        .take(MAX_HARNESS_CONTEXTS)
        .map(|(harness, idle)| {
            let reported = harness_evidence(&evidence.harnesses, harness);
            // A harness with nothing to report reads as one that cannot report.
            let support = if reported.is_some_and(reports_usage) {
                UsageSupport::Supported
            } else {
                UsageSupport::Unsupported
            };
            HarnessContext {
                harness,
                support,
                coverage: reported.map_or(ActivityCoverageStatus::Unavailable, |reported| {
                    reported.coverage
                }),
                sessions: reported
                    .filter(|reported| reports_usage(reported))
                    .map(|reported| reported.sessions),
                idle_tokens: idle.tokens(),
                instruction_tokens: idle.instruction_tokens,
                skill_tokens: idle.skill_tokens,
                agent_tokens: idle.agent_tokens,
                picked_up_tokens: 0,
                not_picked_up_tokens: 0,
                idle_tokens_at_window_start: idle_at_window_start(evidence, harness, request),
                listing_budget: reported
                    .and_then(|reported| reported.listing_budget_chars)
                    .map(|limit_chars| ListingBudget {
                        used_chars: idle.listing_chars,
                        limit_chars,
                    }),
                records_offered_skills: reported
                    .is_some_and(|reported| reported.records_offered_skills),
            }
        })
        .collect()
}

fn by_idle_tokens(left: &UsageRow, right: &UsageRow) -> std::cmp::Ordering {
    right
        .idle_tokens
        .cmp(&left.idle_tokens)
        .then_with(|| left.name.cmp(&right.name))
        .then_with(|| left.resource_id.cmp(&right.resource_id))
}

fn most_idle(rows: &mut [&UsageRow], max: usize) -> Vec<UsageRow> {
    rows.sort_by(|left, right| by_idle_tokens(left, right));
    rows.iter().take(max).map(|row| (*row).clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 200 * MILLIS_PER_DAY;
    const OLD: i64 = 10 * MILLIS_PER_DAY;

    fn request() -> UsageOverviewRequest {
        UsageOverviewRequest::new(ActivityWindow::Days30, NOW)
    }

    fn harness(
        harness: HarnessId,
        support: UsageSupport,
        coverage: ActivityCoverageStatus,
        sessions: u64,
    ) -> HarnessEvidence {
        HarnessEvidence {
            harness,
            support,
            coverage,
            sessions,
            first_session_at_ms: Some(0),
            listing_budget_chars: None,
            records_offered_skills: false,
            times_loads: true,
        }
    }

    fn reporting() -> Vec<HarnessEvidence> {
        vec![
            harness(
                HarnessId::ClaudeCode,
                UsageSupport::Supported,
                ActivityCoverageStatus::Complete,
                10,
            ),
            harness(
                HarnessId::Codex,
                UsageSupport::Supported,
                ActivityCoverageStatus::Complete,
                40,
            ),
            harness(
                HarnessId::Cursor,
                UsageSupport::Unsupported,
                ActivityCoverageStatus::Unavailable,
                0,
            ),
        ]
    }

    fn delivery(harness: HarnessId, scope: Scope) -> ResourceDelivery {
        ResourceDelivery {
            harness,
            scope,
            since_ms: None,
        }
    }

    fn footprint(harness: HarnessId, listing: u64, per_use: u64) -> HarnessFootprint {
        HarnessFootprint {
            harness,
            scope: Scope::User,
            listing_tokens: Some(listing),
            listing_chars: Some(listing * 4),
            per_use_tokens: per_use,
        }
    }

    fn resource(id: &str, name: &str) -> ResourceEvidence {
        ResourceEvidence {
            resource_id: crate::test_support::test_id(id),
            name: name.to_owned(),
            kind: ResourceKind::Skill,
            origin: ResourceOrigin::Local,
            precondition: crate::test_support::test_precondition(
                &format!("{id}-head"),
                &format!("digest-{id}"),
            ),
            created_at_ms: Some(OLD),
            deliveries: vec![delivery(HarnessId::ClaudeCode, Scope::User)],
            availability: Vec::new(),
            loads: Vec::new(),
            last_loaded_at_ms: None,
            load_buckets: Vec::new(),
            footprints: vec![footprint(HarnessId::ClaudeCode, 50, 900)],
            instruction_lines: None,
            kept_bundle_digest: None,
            off: false,
            automatic_invocation_off: false,
            off_copies: Vec::new(),
        }
    }

    fn loaded(mut resource: ResourceEvidence, loads: u64, at_ms: i64) -> ResourceEvidence {
        resource.loads.push(HarnessLoads {
            harness: HarnessId::ClaudeCode,
            loads,
            days: loads,
            last_at_ms: at_ms,
        });
        resource.last_loaded_at_ms = Some(at_ms);
        resource
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn every_verdict_follows_the_rules() {
        let id = |value: &str| crate::test_support::test_id::<ResourceId>(value);
        let kept = {
            let mut resource = resource("kept", "Kept");
            resource.kept_bundle_digest = resource.precondition.bundle_digest().cloned();
            resource
        };
        let off = {
            let mut resource = resource("off", "Off");
            resource.off = true;
            resource
        };
        let automatic_invocation_off = {
            let mut resource = resource("manual", "Manual");
            resource.automatic_invocation_off = true;
            resource.footprints = vec![footprint(HarnessId::ClaudeCode, 0, 900)];
            resource
        };
        let manual_still_listed = {
            let mut resource = resource("manual-listed", "Manual, listed");
            resource.automatic_invocation_off = true;
            resource
        };
        let kept_older_revision = {
            let mut resource = resource("kept-old", "Kept old");
            resource.kept_bundle_digest = Some(crate::test_support::test_id("digest-older"));
            resource
        };
        let project = {
            let mut resource = resource("project", "Project");
            resource.deliveries = vec![delivery(HarnessId::ClaudeCode, Scope::Project)];
            resource
        };
        let new = {
            let mut resource = resource("new", "New");
            resource.created_at_ms = Some(NOW - MILLIS_PER_DAY);
            resource
        };
        let unsupported_only = {
            let mut resource = resource("cursor", "Cursor only");
            resource.deliveries = vec![delivery(HarnessId::Cursor, Scope::User)];
            resource
        };
        let undelivered = {
            let mut resource = resource("nowhere", "Nowhere");
            resource.deliveries.clear();
            resource
        };
        let last_used = {
            let mut resource = resource("stale", "Stale");
            resource.last_loaded_at_ms = Some(OLD);
            resource
        };
        let twin = UsedCopy {
            resource_id: id("twin"),
            origin: ResourceOrigin::Marketplace,
        };
        let cases: Vec<(&str, ResourceEvidence, Option<UsedCopy>, UsageVerdict)> = vec![
            (
                "used",
                loaded(resource("used", "Used"), 3, NOW - 5),
                None,
                UsageVerdict::Used {
                    loads: 3,
                    days: 3,
                    last_at_ms: NOW - 5,
                },
            ),
            (
                "never used",
                resource("never", "Never"),
                None,
                UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            ),
            (
                "last used before the window",
                last_used,
                None,
                UsageVerdict::Candidate(DeletionCandidate::LastUsed { at_ms: OLD }),
            ),
            (
                "off, though never used",
                off,
                None,
                UsageVerdict::HeldBack(HeldBack::Off),
            ),
            (
                "automatic invocation off, listed nowhere",
                automatic_invocation_off,
                None,
                UsageVerdict::HeldBack(HeldBack::AutomaticInvocationOff),
            ),
            (
                "automatic invocation off, though a harness still lists it",
                manual_still_listed,
                None,
                UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            ),
            (
                "copy of a used twin",
                resource("copy", "Copy"),
                Some(twin),
                UsageVerdict::Candidate(DeletionCandidate::CopyOf {
                    used: id("twin"),
                    used_origin: ResourceOrigin::Marketplace,
                }),
            ),
            (
                "kept at this revision",
                kept,
                None,
                UsageVerdict::HeldBack(HeldBack::Kept),
            ),
            (
                "kept at an older revision is judged again",
                kept_older_revision,
                None,
                UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            ),
            (
                "project scope",
                project,
                None,
                UsageVerdict::HeldBack(HeldBack::ProjectScope),
            ),
            (
                "added after the last session",
                new,
                None,
                UsageVerdict::HeldBack(HeldBack::NotOffered),
            ),
            (
                "unsupported harness only",
                unsupported_only,
                None,
                UsageVerdict::HeldBack(HeldBack::Unknown),
            ),
            (
                "delivered nowhere",
                undelivered,
                None,
                UsageVerdict::HeldBack(HeldBack::Unknown),
            ),
        ];
        for (case, evidence, copy, expected) in cases {
            assert_eq!(
                classify(&evidence, &reporting(), copy.as_ref(), &request()),
                expected,
                "{case}"
            );
        }

        let mut one = reporting();
        one[0].sessions = 1;
        assert_eq!(
            classify(&resource("one", "One"), &one, None, &request()),
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            "one session without a load is unused"
        );
    }

    fn available(
        harness: HarnessId,
        offered_sessions: u64,
        exposed_sessions: Option<u64>,
    ) -> HarnessAvailability {
        HarnessAvailability {
            harness,
            offered_sessions,
            exposed_sessions,
        }
    }

    #[test]
    fn a_recorded_harness_judges_a_skill_by_the_sessions_that_listed_it() {
        let mut harnesses = reporting();
        harnesses[0].sessions = 150;
        harnesses[0].records_offered_skills = true;
        let yesterday = NOW - MILLIS_PER_DAY;
        let verdict = |harnesses: &[HarnessEvidence],
                       offered: Option<u64>,
                       since_ms: Option<i64>,
                       kind: ResourceKind| {
            let mut skill = resource("listed", "Listed");
            skill.kind = kind;
            skill.deliveries = vec![ResourceDelivery {
                harness: HarnessId::ClaudeCode,
                scope: Scope::User,
                since_ms,
            }];
            skill.availability = offered.map_or_default(|offered| {
                vec![available(HarnessId::ClaudeCode, offered, Some(150))]
            });
            classify(&skill, harnesses, None, &request())
        };
        let never_used = UsageVerdict::Candidate(DeletionCandidate::NeverUsed);
        let not_offered = UsageVerdict::HeldBack(HeldBack::NotOffered);

        assert_eq!(
            verdict(&harnesses, Some(140), Some(yesterday), ResourceKind::Skill),
            never_used,
            "a file Kitling moved yesterday was still offered in 140 sessions"
        );
        assert_eq!(
            verdict(&harnesses, Some(1), Some(OLD), ResourceKind::Skill),
            never_used,
            "one listing session without a load is unused"
        );
        assert_eq!(
            verdict(&harnesses, None, Some(OLD), ResourceKind::Skill),
            not_offered,
            "a Skill no list named was never offered, so nothing is known"
        );
        assert_eq!(
            verdict(&harnesses, None, Some(yesterday), ResourceKind::Skill),
            not_offered,
            "first seen inside the period with no session evidence yet"
        );
        assert_eq!(
            verdict(&harnesses, None, Some(OLD), ResourceKind::Agent),
            never_used,
            "lists cover Skills only: an Agent falls back to the inferred grade"
        );

        harnesses[0].first_session_at_ms = Some(NOW - 10 * MILLIS_PER_DAY);
        assert_eq!(
            verdict(&harnesses, Some(140), Some(OLD), ResourceKind::Skill),
            never_used,
            "a recorded list needs no history before the window"
        );
    }

    #[test]
    fn sessions_outside_a_project_never_make_its_own_resource_unused() {
        let mut agent = resource("reviewer", "Reviewer");
        agent.kind = ResourceKind::Agent;
        let judged = |agent: &ResourceEvidence| {
            let verdict = classify(agent, &reporting(), None, &request());
            likely_unused(&row(agent, &reporting(), &[], verdict, &request()))
        };
        agent.deliveries = vec![delivery(HarnessId::ClaudeCode, Scope::Project)];
        assert_eq!(
            offered_sessions(&agent, &reporting()[0], &request()),
            OfferedSessions {
                grade: OfferGrade::Inferred,
                sessions: 0,
            }
        );
        assert!(!judged(&agent));

        agent
            .deliveries
            .push(delivery(HarnessId::ClaudeCode, Scope::User));
        assert_eq!(
            offered_sessions(&agent, &reporting()[0], &request()).sessions,
            10,
            "at user scope too, every session could have used it"
        );
    }

    #[test]
    fn an_inferred_harness_counts_the_sessions_since_first_seen() {
        let yesterday = NOW - MILLIS_PER_DAY;
        let verdict = |exposed: Option<u64>, since_ms: i64| {
            let mut skill = resource("folder", "Folder");
            skill.deliveries = vec![ResourceDelivery {
                harness: HarnessId::Codex,
                scope: Scope::User,
                since_ms: Some(since_ms),
            }];
            skill.availability = vec![available(HarnessId::Codex, 0, exposed)];
            classify(&skill, &reporting(), None, &request())
        };
        assert_eq!(
            verdict(Some(3), NOW - 20 * MILLIS_PER_DAY),
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            "first seen inside the period, and in sessions since"
        );
        assert_eq!(
            verdict(Some(0), yesterday),
            UsageVerdict::HeldBack(HeldBack::NotOffered)
        );
        assert_eq!(
            verdict(Some(500), OLD),
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            "never more than the harness's own sessions"
        );
        let mut skill = resource("capped", "Capped");
        skill.availability = vec![available(HarnessId::ClaudeCode, 0, Some(500))];
        assert_eq!(
            offered_sessions(&skill, &reporting()[0], &request()),
            OfferedSessions {
                grade: OfferGrade::Inferred,
                sessions: 10,
            }
        );
    }

    #[test]
    fn incomplete_coverage_never_reads_as_never_used() {
        for coverage in [
            ActivityCoverageStatus::Partial,
            ActivityCoverageStatus::Unavailable,
        ] {
            let mut harnesses = reporting();
            harnesses[0].coverage = coverage;
            harnesses[0].sessions = 1_000;
            assert_eq!(
                classify(
                    &resource("partial", "Partial"),
                    &harnesses,
                    None,
                    &request()
                ),
                UsageVerdict::HeldBack(HeldBack::HistoryUnread)
            );
        }
        let mut both = resource("both", "Both");
        both.deliveries
            .push(delivery(HarnessId::Codex, Scope::User));
        let mut harnesses = reporting();
        harnesses[1].coverage = ActivityCoverageStatus::Partial;
        assert_eq!(
            classify(&both, &harnesses, None, &request()),
            UsageVerdict::HeldBack(HeldBack::HistoryUnread),
            "every reporting harness it reaches must agree, not just one"
        );
    }

    #[test]
    fn without_a_first_seen_count_only_arrival_before_the_window_counts_sessions() {
        let mut recent = resource("recent", "Recent");
        recent.created_at_ms = Some(NOW - 20 * MILLIS_PER_DAY);
        let days7 = UsageOverviewRequest::new(ActivityWindow::Days7, NOW);
        assert_eq!(
            classify(&recent, &reporting(), None, &days7),
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed)
        );
        assert_eq!(
            classify(&recent, &reporting(), None, &request()),
            UsageVerdict::HeldBack(HeldBack::NotOffered)
        );
        let lifetime = UsageOverviewRequest::new(ActivityWindow::Lifetime, NOW);
        assert_eq!(
            classify(&recent, &reporting(), None, &lifetime),
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            "the lifetime view has no start to arrive after"
        );
    }

    #[test]
    fn arrival_is_measured_from_when_each_reporting_harness_first_had_the_resource() {
        let yesterday = NOW - MILLIS_PER_DAY;
        let since = |harness, since_ms| ResourceDelivery {
            harness,
            scope: Scope::User,
            since_ms,
        };
        let case = |created_at_ms, deliveries: Vec<ResourceDelivery>| {
            let mut resource = resource("exposure", "Exposure");
            resource.created_at_ms = Some(created_at_ms);
            resource.deliveries = deliveries;
            classify(&resource, &reporting(), None, &request())
        };
        let candidate = UsageVerdict::Candidate(DeletionCandidate::NeverUsed);
        let not_offered = UsageVerdict::HeldBack(HeldBack::NotOffered);

        assert_eq!(
            case(yesterday, vec![since(HarnessId::ClaudeCode, Some(OLD))]),
            candidate,
            "adopted yesterday, in Claude Code for the whole window"
        );
        assert_eq!(
            case(OLD, vec![since(HarnessId::ClaudeCode, Some(yesterday))]),
            not_offered,
            "made long ago, in Claude Code since yesterday"
        );
        assert_eq!(
            case(yesterday, vec![since(HarnessId::ClaudeCode, None)]),
            not_offered,
            "unknown delivery time falls back to the Resource's creation"
        );
        assert_eq!(
            case(
                OLD,
                vec![
                    since(HarnessId::ClaudeCode, Some(OLD)),
                    since(HarnessId::Codex, Some(yesterday)),
                ]
            ),
            candidate,
            "one reporting harness that offered it is enough"
        );
        assert_eq!(
            case(
                OLD,
                vec![
                    since(HarnessId::ClaudeCode, Some(OLD)),
                    since(HarnessId::Cursor, Some(yesterday)),
                ]
            ),
            candidate,
            "a harness without usage support says nothing either way"
        );
    }

    #[test]
    fn an_idle_harness_does_not_hold_a_resource_back() {
        let mut both = resource("both", "Both");
        both.deliveries
            .push(delivery(HarnessId::Codex, Scope::User));
        let mut codex_only = resource("codex", "Codex only");
        codex_only.deliveries = vec![delivery(HarnessId::Codex, Scope::User)];
        let verdict = |resource: &ResourceEvidence, codex_sessions, codex_coverage| {
            let mut harnesses = reporting();
            harnesses[1].sessions = codex_sessions;
            harnesses[1].coverage = codex_coverage;
            classify(resource, &harnesses, None, &request())
        };
        let complete = ActivityCoverageStatus::Complete;
        let candidate = UsageVerdict::Candidate(DeletionCandidate::NeverUsed);

        assert_eq!(verdict(&both, 0, complete), candidate, "Codex idle");
        assert_eq!(verdict(&both, 3, complete), candidate, "three sessions");
        assert_eq!(
            verdict(&both, 0, ActivityCoverageStatus::Partial),
            UsageVerdict::HeldBack(HeldBack::HistoryUnread),
            "no sessions seen is not no sessions when the scan is incomplete"
        );
        assert_eq!(
            verdict(&codex_only, 0, complete),
            UsageVerdict::HeldBack(HeldBack::NotOffered),
            "no harness it reaches offered it in a session"
        );
    }

    #[test]
    fn the_overview_counts_used_and_held_back_resources() {
        let mut harnesses = reporting();
        harnesses[1].sessions = 0;
        let mut new = resource("new", "New");
        new.created_at_ms = Some(NOW - MILLIS_PER_DAY);
        let mut unknown = resource("cursor", "Cursor only");
        unknown.deliveries = vec![delivery(HarnessId::Cursor, Scope::User)];
        let mut project = resource("project", "Project");
        project.deliveries = vec![delivery(HarnessId::ClaudeCode, Scope::Project)];
        let mut kept = resource("kept", "Kept");
        kept.kept_bundle_digest = kept.precondition.bundle_digest().cloned();
        let mut idle_codex = resource("codex", "Codex only");
        idle_codex.deliveries = vec![delivery(HarnessId::Codex, Scope::User)];
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses,
                resources: vec![
                    loaded(resource("used-a", "Used a"), 1, NOW - 5),
                    loaded(resource("used-b", "Used b"), 4, NOW - 9),
                    resource("idle", "Idle"),
                    new,
                    unknown,
                    project,
                    kept,
                    idle_codex,
                ],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        assert_eq!(overview.used_count, 2);
        assert_eq!(overview.candidate_count, 1);
        assert_eq!(
            overview.held_back,
            HeldBackCounts {
                unknown: 1,
                not_offered: 2,
                history_unread: 0,
                project_scope: 1,
                kept: 1,
                off: 0,
                automatic_invocation_off: 0,
            }
        );
        assert_eq!(overview.held_back.total(), 5);
    }

    #[test]
    fn set_aside_resources_leave_the_list_and_the_load_splits_by_use() {
        let off = {
            let mut resource = resource("off", "Off");
            resource.off = true;
            resource.deliveries.clear();
            resource
        };
        let off_with_own_copy = {
            let mut resource = resource("own", "Own copy");
            resource.off = true;
            resource.footprints = vec![footprint(HarnessId::ClaudeCode, 70, 900)];
            resource
        };
        let manual = {
            let mut resource = resource("manual", "Manual");
            resource.automatic_invocation_off = true;
            resource.footprints = vec![footprint(HarnessId::ClaudeCode, 0, 900)];
            resource
        };
        let used = {
            let mut resource = loaded(resource("used", "Used"), 2, NOW - 5);
            resource.footprints = vec![footprint(HarnessId::ClaudeCode, 30, 900)];
            resource
        };
        let codex_used = {
            let mut resource = resource("codex-used", "Codex used");
            resource
                .deliveries
                .push(delivery(HarnessId::Codex, Scope::User));
            resource.footprints = vec![
                footprint(HarnessId::ClaudeCode, 20, 900),
                footprint(HarnessId::Codex, 20, 900),
            ];
            resource.loads = vec![HarnessLoads {
                harness: HarnessId::Codex,
                loads: 1,
                days: 1,
                last_at_ms: NOW - 5,
            }];
            resource
        };
        let kept = {
            let mut resource = resource("kept", "Kept");
            resource.kept_bundle_digest = resource.precondition.bundle_digest().cloned();
            resource.footprints = vec![footprint(HarnessId::ClaudeCode, 10, 900)];
            resource
        };
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses: reporting(),
                resources: vec![
                    off,
                    off_with_own_copy,
                    manual,
                    used,
                    resource("never", "Never"),
                    codex_used,
                    kept,
                ],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        let listed = overview
            .listed
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(listed, ["Own copy", "Never", "Used", "Codex used", "Kept"]);
        assert_eq!(
            (
                overview.held_back.off,
                overview.held_back.automatic_invocation_off
            ),
            (2, 1)
        );
        let split = |harness: HarnessId| {
            overview
                .harnesses
                .iter()
                .find(|context| context.harness == harness)
                .map(|context| {
                    (
                        context.idle_tokens,
                        context.picked_up_tokens,
                        context.not_picked_up_tokens,
                    )
                })
        };
        assert_eq!(
            split(HarnessId::ClaudeCode),
            Some((180, 30, 150)),
            "the own copy loads though turned off, the kept one loads, and one used only in \
             Codex wasn't in Claude Code"
        );
        assert_eq!(
            split(HarnessId::Codex),
            Some((20, 20, 0)),
            "each harness splits by its own loads, whatever the verdict"
        );
    }

    #[test]
    fn unused_in_claude_code_and_unreported_in_cursor_is_a_candidate() {
        let mut both = resource("both", "Both");
        both.deliveries
            .push(delivery(HarnessId::Cursor, Scope::User));
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses: reporting(),
                resources: vec![both],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        assert_eq!(overview.candidate_count, 1);
        let row = &overview.candidates[0];
        assert_eq!(
            row.verdict,
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed)
        );
        assert_eq!(
            row.evidence.harnesses,
            [
                HarnessUsageReport {
                    harness: HarnessId::ClaudeCode,
                    report: HarnessReport::Reported {
                        loads: 0,
                        sessions: 10,
                        coverage: ActivityCoverageStatus::Complete,
                        offered: OfferedSessions {
                            grade: OfferGrade::Inferred,
                            sessions: 10,
                        },
                    },
                },
                HarnessUsageReport {
                    harness: HarnessId::Cursor,
                    report: HarnessReport::Unreported,
                },
            ]
        );
    }

    #[test]
    fn a_copy_is_a_candidate_only_when_its_twin_was_used() {
        let mut used_twin = loaded(resource("b-used", "review"), 2, NOW - 10);
        used_twin.origin = ResourceOrigin::Git;
        let twin_used = UsageEvidenceSet {
            harnesses: reporting(),
            resources: vec![resource("a-copy", "Review"), used_twin],
            ..UsageEvidenceSet::default()
        };
        let overview = build_overview(&twin_used, &request());
        assert_eq!(
            overview.candidates[0].verdict,
            UsageVerdict::Candidate(DeletionCandidate::CopyOf {
                used: crate::test_support::test_id("b-used"),
                used_origin: ResourceOrigin::Git,
            })
        );

        let neither_used = UsageEvidenceSet {
            harnesses: reporting(),
            resources: vec![resource("a-copy", "Review"), resource("b-copy", "Review")],
            ..UsageEvidenceSet::default()
        };
        let overview = build_overview(&neither_used, &request());
        assert!(
            overview
                .candidates
                .iter()
                .all(|row| row.verdict == UsageVerdict::Candidate(DeletionCandidate::NeverUsed))
        );

        let mut agent = loaded(resource("b-agent", "Review"), 1, NOW - 10);
        agent.kind = ResourceKind::Agent;
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses: reporting(),
                resources: vec![resource("a-copy", "Review"), agent],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        assert_eq!(
            overview.candidates[0].verdict,
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            "a same-named Resource of another kind is not a copy"
        );
    }

    #[test]
    fn lists_are_sorted_deterministically_and_bounded() {
        let mut resources = Vec::new();
        for index in 0..(MAX_CANDIDATES + 5) {
            let mut unused = resource(&format!("unused-{index:03}"), "Same cost");
            unused.footprints = vec![footprint(HarnessId::ClaudeCode, 10, 100)];
            resources.push(unused);
        }
        let mut large = resource("unused-large", "Zed");
        large.footprints = vec![footprint(HarnessId::ClaudeCode, 500, 100)];
        resources.push(large);
        for (index, per_use) in [300_u64, 700, 500, 900].into_iter().enumerate() {
            let mut used = loaded(resource(&format!("used-{index}"), "Used"), 1, NOW - 1);
            used.footprints = vec![footprint(HarnessId::ClaudeCode, 20, per_use)];
            resources.push(used);
        }
        let evidence = UsageEvidenceSet {
            harnesses: reporting(),
            resources,
            ..UsageEvidenceSet::default()
        };
        let overview = build_overview(&evidence, &request());
        assert_eq!(overview, build_overview(&evidence, &request()));

        assert_eq!(overview.candidate_count, MAX_CANDIDATES + 6);
        assert_eq!(overview.candidates.len(), MAX_CANDIDATES);
        assert_eq!(overview.candidates[0].resource_id.as_str(), "unused-large");
        assert_eq!(
            overview.candidates[1].resource_id.as_str(),
            "unused-000",
            "equal costs and names fall back to id order"
        );
        assert_eq!(overview.candidates[2].resource_id.as_str(), "unused-001");

        assert_eq!(overview.listed.len(), MAX_LISTED);
        assert_eq!(overview.listed[0].resource_id.as_str(), "unused-large");
        assert_eq!(
            overview.listed_counts,
            ListedCounts {
                used: 4,
                not_used: MAX_CANDIDATES + 6,
                likely_unused: 0,
                not_judged: HeldBackCounts::default(),
            }
        );
    }

    #[test]
    fn harness_context_sums_user_scope_listings() {
        let mut instruction = resource("rules", "Rules");
        instruction.kind = ResourceKind::Instruction;
        instruction.footprints = vec![footprint(HarnessId::ClaudeCode, 300, 300)];
        let mut project = resource("project", "Project");
        project.deliveries = vec![delivery(HarnessId::ClaudeCode, Scope::Project)];
        let mut cursor = resource("cursor", "Cursor");
        cursor.deliveries = vec![delivery(HarnessId::Cursor, Scope::User)];
        cursor.footprints = vec![footprint(HarnessId::Cursor, 70, 100)];
        let mut harnesses = reporting();
        harnesses[0].listing_budget_chars = Some(1_000);
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses,
                resources: vec![resource("skill", "Skill"), instruction, project, cursor],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        let the_skill_offered_and_never_used = 50;
        let only_the_skills_listing_not_the_instruction = ListingBudget {
            used_chars: 200,
            limit_chars: 1_000,
        };
        let cursor_cannot_report_so_its_skill_is_not_judged = 0;
        assert_eq!(
            overview.harnesses,
            [
                HarnessContext {
                    harness: HarnessId::ClaudeCode,
                    support: UsageSupport::Supported,
                    coverage: ActivityCoverageStatus::Complete,
                    sessions: Some(10),
                    idle_tokens: 350,
                    instruction_tokens: 300,
                    skill_tokens: 50,
                    agent_tokens: 0,
                    picked_up_tokens: 0,
                    not_picked_up_tokens: the_skill_offered_and_never_used,
                    idle_tokens_at_window_start: None,
                    listing_budget: Some(only_the_skills_listing_not_the_instruction),
                    records_offered_skills: false,
                },
                HarnessContext {
                    harness: HarnessId::Codex,
                    support: UsageSupport::Supported,
                    coverage: ActivityCoverageStatus::Complete,
                    sessions: Some(40),
                    idle_tokens: 0,
                    instruction_tokens: 0,
                    skill_tokens: 0,
                    agent_tokens: 0,
                    picked_up_tokens: 0,
                    not_picked_up_tokens: 0,
                    idle_tokens_at_window_start: None,
                    listing_budget: None,
                    records_offered_skills: false,
                },
                HarnessContext {
                    harness: HarnessId::Cursor,
                    support: UsageSupport::Unsupported,
                    coverage: ActivityCoverageStatus::Unavailable,
                    sessions: None,
                    idle_tokens: 70,
                    instruction_tokens: 0,
                    skill_tokens: 70,
                    agent_tokens: 0,
                    picked_up_tokens: 0,
                    not_picked_up_tokens: cursor_cannot_report_so_its_skill_is_not_judged,
                    idle_tokens_at_window_start: None,
                    listing_budget: None,
                    records_offered_skills: false,
                },
            ]
        );
    }

    #[test]
    fn instructions_are_listed_apart_from_on_demand_resources() {
        let instruction = |id: &str, listing: u64| {
            let mut resource = resource(id, id);
            resource.kind = ResourceKind::Instruction;
            resource.footprints = vec![footprint(HarnessId::ClaudeCode, listing, listing)];
            resource
        };
        let mut agent = resource("agent", "Agent");
        agent.kind = ResourceKind::Agent;
        agent.footprints = vec![footprint(HarnessId::ClaudeCode, 300, 900)];
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses: reporting(),
                resources: vec![
                    instruction("claude-md", 1_700),
                    instruction("agents-md", 2_000),
                    agent,
                    loaded(resource("skill", "Skill"), 1, NOW - 1),
                ],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        let ids = |rows: &[UsageRow]| {
            rows.iter()
                .map(|row| row.resource_id.as_str().to_owned())
                .collect::<Vec<_>>()
        };

        assert_eq!(
            ids(&overview.instructions),
            ["agents-md", "claude-md"],
            "never used, but an Instruction applies every session: it is still listed here"
        );
        assert_eq!(ids(&overview.listed), ["agent", "skill"]);
        assert_eq!(
            (ids(&overview.candidates), overview.candidate_count),
            (vec!["agent".to_owned()], 1),
            "an Instruction loads every session, so it never went unused"
        );
        assert_eq!(overview.listed_counts.not_used, 1);
    }

    #[test]
    fn every_skill_agent_and_command_is_listed_whatever_its_size() {
        let mut unknown = loaded(resource("unknown", "Unknown"), 2, NOW - 1);
        unknown.footprints = Vec::new();
        let mut rules = loaded(resource("rules", "Rules"), 3, NOW - 1);
        rules.kind = ResourceKind::Instruction;
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses: reporting(),
                resources: vec![unknown, rules],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        assert_eq!(
            overview
                .listed
                .iter()
                .map(|row| (row.resource_id.as_str(), row.idle_tokens))
                .collect::<Vec<_>>(),
            [("unknown", 0)]
        );
        assert_eq!(overview.listed_counts.used, 1);
    }

    #[test]
    fn likely_unused_needs_one_complete_harness_that_offered_it() {
        let mut harnesses = reporting();
        harnesses[1].coverage = ActivityCoverageStatus::Partial;
        let both = |id: &str| {
            let mut resource = resource(id, id);
            resource
                .deliveries
                .push(delivery(HarnessId::Codex, Scope::User));
            resource
        };
        let mut codex_only = resource("codex-only", "Codex only");
        codex_only.deliveries = vec![delivery(HarnessId::Codex, Scope::User)];
        let mut kept = both("kept");
        kept.kept_bundle_digest = kept.precondition.bundle_digest().cloned();
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses,
                resources: vec![both("likely"), codex_only, kept],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        let row = |name: &str| {
            overview
                .listed
                .iter()
                .find(|row| row.name == name)
                .unwrap_or_else(|| panic!("{name} is listed"))
        };
        assert_eq!(
            row("likely").verdict,
            UsageVerdict::HeldBack(HeldBack::HistoryUnread),
            "Codex's gaps hold the verdict back"
        );
        assert!(likely_unused(row("likely")));
        assert_eq!(
            strongest_unused_evidence(row("likely")),
            Some((HarnessId::ClaudeCode, 10))
        );
        assert!(
            !likely_unused(row("Codex only")),
            "only a harness with gaps"
        );
        assert_eq!(strongest_unused_evidence(row("Codex only")), None);
        assert!(!likely_unused(row("kept")));
        assert_eq!(
            overview.listed_counts,
            ListedCounts {
                used: 0,
                not_used: 0,
                likely_unused: 1,
                not_judged: HeldBackCounts {
                    history_unread: 1,
                    kept: 1,
                    ..HeldBackCounts::default()
                },
            }
        );
        assert_eq!(overview.listed_counts.total(), 3);
    }

    #[test]
    fn used_often_reads_loads_against_sessions() {
        let one_load_in_claude_codes_ten_sessions = loaded(resource("often", "Often"), 1, NOW - 1);
        let mut sometimes = resource("sometimes", "Sometimes");
        sometimes.deliveries = vec![delivery(HarnessId::Codex, Scope::User)];
        sometimes.loads = vec![HarnessLoads {
            harness: HarnessId::Codex,
            loads: 3,
            days: 3,
            last_at_ms: NOW - 1,
        }];
        let three_loads_in_codexs_forty_sessions = sometimes;
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses: reporting(),
                resources: vec![
                    one_load_in_claude_codes_ten_sessions,
                    three_loads_in_codexs_forty_sessions,
                    resource("idle", "Idle"),
                ],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        assert_eq!(overview.used_count, 2);
        assert_eq!(overview.used_often_count, 1);
        let row = |name: &str| overview.listed.iter().find(|row| row.name == name);
        assert!(row("Often").is_some_and(is_used_often));
        assert!(row("Sometimes").is_some_and(|row| !is_used_often(row)));
    }

    #[test]
    fn many_loads_on_one_day_are_not_used_often() {
        let mut burst = loaded(resource("burst", "Burst"), 60, NOW - 1);
        burst.loads[0].days = 1;
        let mut harnesses = reporting();
        for harness in &mut harnesses {
            harness.sessions = 60;
        }
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses,
                resources: vec![burst],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        assert_eq!((overview.used_count, overview.used_often_count), (1, 0));
    }

    #[test]
    fn fading_needs_enough_loads_mostly_in_the_older_half() {
        assert!(is_fading(&[3, 2, 1, 0, 1, 0, 0, 0]));
        assert!(is_fading(&[4, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!is_fading(&[1, 1, 1, 1, 1, 1, 1, 1]), "steady");
        assert!(!is_fading(&[0, 0, 0, 1, 2, 3, 4, 5]), "rising");
        assert!(!is_fading(&[3, 0, 0, 0, 0, 0, 0, 0]), "too few loads");
        assert!(!is_fading(&[]));
    }

    #[test]
    fn a_row_carries_the_context_its_idle_cost_is_a_share_of() {
        let mut small = loaded(resource("small", "Small"), 1, NOW - 1);
        small.footprints = vec![footprint(HarnessId::ClaudeCode, 30, 100)];
        let mut large = loaded(resource("large", "Large"), 1, NOW - 1);
        large.footprints = vec![footprint(HarnessId::ClaudeCode, 70, 100)];
        large.load_buckets = vec![0, 0, 0, 0, 0, 0, 0, 1];
        large.instruction_lines = Some(264);
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses: reporting(),
                resources: vec![small, large],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );
        let row = &overview.listed[0];
        assert_eq!((row.idle_tokens, row.idle_context_tokens), (70, 100));
        assert_eq!(row.load_buckets, [0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(row.instruction_lines, Some(264));
    }

    #[test]
    fn a_harness_with_no_history_and_no_source_does_not_hold_a_resource_back() {
        let missing = HarnessEvidence {
            first_session_at_ms: None,
            ..harness(
                HarnessId::OpenCode,
                UsageSupport::Supported,
                ActivityCoverageStatus::Unavailable,
                0,
            )
        };
        let mut harnesses = reporting();
        harnesses.push(missing);
        let mut both = resource("both", "Both");
        both.deliveries
            .push(delivery(HarnessId::OpenCode, Scope::User));

        assert_eq!(
            classify(&both, &harnesses, None, &request()),
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed)
        );
        let row = build_overview(
            &UsageEvidenceSet {
                harnesses: harnesses.clone(),
                resources: vec![both.clone()],
                ..UsageEvidenceSet::default()
            },
            &request(),
        )
        .candidates
        .remove(0);
        assert!(row.evidence.harnesses.contains(&HarnessUsageReport {
            harness: HarnessId::OpenCode,
            report: HarnessReport::Unreported,
        }));

        let last = harnesses.len() - 1;
        harnesses[last].first_session_at_ms = Some(0);
        assert_eq!(
            classify(&both, &harnesses, None, &request()),
            UsageVerdict::HeldBack(HeldBack::HistoryUnread)
        );
    }

    #[test]
    fn loads_without_their_own_times_draw_no_trend() {
        let mut harnesses = reporting();
        harnesses[2] = harness(
            HarnessId::Cursor,
            UsageSupport::Supported,
            ActivityCoverageStatus::Complete,
            20,
        );
        harnesses[2].times_loads = false;
        let cursor_load = HarnessLoads {
            harness: HarnessId::Cursor,
            loads: 2,
            days: 2,
            last_at_ms: NOW - 1,
        };
        let mut cursor_only = resource("cursor-only", "Cursor only");
        cursor_only.deliveries = vec![delivery(HarnessId::Cursor, Scope::User)];
        cursor_only.loads = vec![cursor_load];
        cursor_only.load_buckets = vec![0, 0, 0, 0, 0, 0, 0, 2];
        let mut both = loaded(resource("both", "Both"), 1, NOW - 1);
        both.loads.push(cursor_load);
        both.load_buckets = vec![0, 0, 0, 0, 0, 0, 1, 2];

        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses,
                resources: vec![cursor_only, both],
                ..UsageEvidenceSet::default()
            },
            &request(),
        );

        let buckets = |name: &str| {
            overview
                .listed
                .iter()
                .find(|row| row.name == name)
                .map(|row| row.load_buckets.clone())
        };
        assert_eq!(buckets("Cursor only"), Some(Vec::new()));
        assert_eq!(buckets("Both"), Some(vec![0, 0, 0, 0, 0, 0, 1, 2]));
    }

    fn snapshot(harness: HarnessId, day: i64, idle_tokens: u64) -> ContextSnapshot {
        ContextSnapshot {
            harness,
            day_start_ms: day * MILLIS_PER_DAY,
            idle_tokens,
            listing_chars: None,
        }
    }

    #[test]
    fn the_window_start_baseline_comes_from_a_snapshot_near_it() {
        let now_day = 200;
        let (seven_day_start, thirty_day_start) = (now_day - 7, now_day - 30);
        let evidence = |baselines| UsageEvidenceSet {
            harnesses: reporting(),
            resources: vec![resource("skill", "Skill")],
            baselines,
        };
        let at_start = |evidence: &UsageEvidenceSet, window| {
            build_overview(evidence, &UsageOverviewRequest::new(window, NOW)).harnesses[0]
                .idle_tokens_at_window_start
        };
        let history = evidence(vec![
            snapshot(HarnessId::ClaudeCode, 120, 900),
            snapshot(HarnessId::ClaudeCode, thirty_day_start + 1, 180),
            snapshot(HarnessId::ClaudeCode, seven_day_start, 40),
            snapshot(HarnessId::Codex, seven_day_start, 10),
        ]);
        assert_eq!(at_start(&history, ActivityWindow::Days7), Some(40));
        assert_eq!(
            at_start(&history, ActivityWindow::Days30),
            Some(180),
            "the day after the start still counts"
        );
        assert_eq!(
            at_start(&history, ActivityWindow::Days90),
            None,
            "the 90-day window starts on day 110; its nearest snapshot, day 120, is too late"
        );
        assert_eq!(at_start(&history, ActivityWindow::Lifetime), Some(900));

        let recent = evidence(vec![snapshot(HarnessId::ClaudeCode, 199, 50)]);
        assert_eq!(
            at_start(&recent, ActivityWindow::Days7),
            None,
            "history that begins after the window started has no baseline: never a fake 0"
        );
        assert_eq!(at_start(&evidence(Vec::new()), ActivityWindow::Days7), None);
        assert_eq!(
            build_overview(&history, &request()).harnesses[1].idle_tokens_at_window_start,
            None,
            "Codex has no snapshot near the 30-day start"
        );
    }

    #[test]
    fn snapshots_record_what_the_overview_shows() {
        let mut instruction = resource("rules", "Rules");
        instruction.kind = ResourceKind::Instruction;
        instruction.footprints = vec![footprint(HarnessId::ClaudeCode, 300, 300)];
        let evidence = UsageEvidenceSet {
            harnesses: reporting(),
            resources: vec![resource("skill", "Skill"), instruction],
            ..UsageEvidenceSet::default()
        };
        let day = utc_day_start_ms(NOW + 5_000);
        assert_eq!(day, NOW);
        let supported = reporting()
            .into_iter()
            .filter(|harness| harness.support == UsageSupport::Supported)
            .map(|harness| harness.harness);
        let snapshots = context_snapshots(supported, &evidence.resources, day);
        let overview = build_overview(&evidence, &request());
        assert_eq!(snapshots.len(), overview.harnesses.len());
        for (snapshot, context) in snapshots.iter().zip(&overview.harnesses) {
            assert_eq!(snapshot.harness, context.harness);
            assert_eq!(snapshot.idle_tokens, context.idle_tokens);
            assert_eq!(snapshot.day_start_ms, NOW);
        }
        assert_eq!(snapshots[0].idle_tokens, 350);
        assert_eq!(snapshots[0].listing_chars, Some(200), "the Skill only");
        assert_eq!(utc_day_start_ms(-1), -MILLIS_PER_DAY);
    }

    #[test]
    fn requests_reject_a_negative_clock() {
        assert_eq!(request().validate(), Ok(()));
        assert_eq!(
            UsageOverviewRequest::new(ActivityWindow::Days7, -1).validate(),
            Err(ActivityContractError::InvalidTimestamp)
        );
    }
}
