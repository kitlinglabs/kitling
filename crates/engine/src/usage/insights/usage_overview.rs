//! The Usage overview: what each harness loads at session start, which Resources can go, and
//! which cost the most when used.
//!
//! Storage supplies metadata-only evidence ([`UsageEvidenceSet`]); this Module classifies it with
//! pure functions ([`classify`], [`build_overview`]) and the desktop only renders the result. No
//! function here reads a clock, a file, or a database.
//!
//! The verdict rules keep one promise: a Resource is never called unused without a denominator.
//! The denominator is the sessions in which the Resource had a fair chance to be used
//! ([`OfferedSessions`]): for a harness that records what it offers each session
//! ([`OfferGrade::Recorded`]), the sessions whose list includes it; for any other, the sessions
//! that started once Kitling first saw it in that harness ([`OfferGrade::Inferred`]). Only a
//! harness with usage support and `Complete` coverage that offered the Resource in at least
//! [`MIN_SESSIONS_FOR_VERDICT`] sessions in the window counts toward "unused"; an inferred one
//! must also have recorded history back to the window's start. Every reporting harness the
//! Resource reaches must agree, because deleting a Resource removes it everywhere; one with no
//! session in the window agrees without a sample, since it loaded nothing, as long as another
//! supplies the denominator. A supported harness that has never recorded a session and cannot
//! be read (not installed) has nothing to say and counts as unreported ([`reports_usage`]).
//! The overview counts what it held back ([`HeldBackCounts`]), so an
//! empty *Can go* list is never read as "everything was used".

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

/// Fewest sessions in the window a reporting harness must have offered a Resource in
/// ([`OfferedSessions`]) before "no loads" means "unused" there.
///
/// From the usage plan's ground rules: ten sessions without a load is a reasonable minimum that
/// a Resource the user relies on would have shown up. Raising it holds more Resources back as
/// [`HeldBack::TooFewSessions`]; lowering it lists more of them under *Can go* sooner. A harness
/// with no session at all is not a small sample and is exempt, provided another harness the
/// Resource reaches meets this minimum.
pub const MIN_SESSIONS_FOR_VERDICT: u64 = 10;

/// Grace period for [`HeldBack::New`] under [`ActivityWindow::Lifetime`], which has no length of
/// its own.
///
/// For the 7, 30 and 90-day windows the grace period is the window's length (usage plan,
/// Verdicts): a Resource a harness got part-way through a window has not been exposed to all of
/// it. The lifetime view borrows the longest bounded window, 90 days. Raising it holds recently
/// added Resources back for longer in the lifetime view only.
pub const LIFETIME_NEW_GRACE_MS: i64 = 90 * MILLIS_PER_DAY;

/// Most rows in [`UsageOverview::candidates`].
///
/// Bounds the *Can go* list the desktop renders and holds in memory; the full count stays in
/// [`UsageOverview::candidate_count`]. Lowering it hides the cheapest candidates first, since the
/// list is sorted by idle cost.
pub const MAX_CANDIDATES: usize = 200;

/// Most rows in [`UsageOverview::listed`], the page's list of what can be trimmed.
///
/// The list is sorted by idle cost, so lowering it hides the cheapest listings first. The full
/// counts stay in [`UsageOverview::listed_counts`].
pub const MAX_LISTED: usize = 200;

/// Most rows in [`UsageOverview::instructions`]. A harness has a handful of global
/// Instructions, so this only bounds a pathological Library; past it, the cheapest are dropped.
pub const MAX_INSTRUCTIONS: usize = 20;

/// Equal slices of the window a Resource's loads are counted in ([`UsageRow::load_buckets`]),
/// oldest first: the bars of a row's trend. More slices draw a finer trend from the same loads.
pub const LOAD_BUCKETS: usize = 8;

/// Sessions per load at which a Resource still counts as used often ([`is_used_often`]).
///
/// The sessions are those of the reporting harnesses it reaches. Raising it counts more
/// Resources as used often; lowering it moves them to "sometimes".
pub const OFTEN_SESSIONS_PER_LOAD: u64 = 10;

/// Fewest loads in the window before a trend is read from them ([`is_fading`]): fewer is too
/// small a sample to call fading.
pub const MIN_LOADS_FOR_TREND: u64 = 4;

/// Lines an Instruction file should stay under.
///
/// From Claude Code's memory guidance: "target under 200 lines per CLAUDE.md file. Longer files
/// consume more context and reduce adherence." The page says so beside an Instruction longer
/// than this; raising it flags fewer files.
pub const INSTRUCTION_LINES_GUIDANCE: u64 = 200;

/// Most harnesses in [`UsageOverview::harnesses`], matching the activity summary's bound on
/// distinct harnesses (built-in and custom). Harnesses past it are dropped in id order.
pub const MAX_HARNESS_CONTEXTS: usize = 64;

/// Why a Resource is suggested for deletion.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeletionCandidate {
    /// No load was ever recorded for it.
    NeverUsed,
    /// Its newest recorded load is older than the window.
    LastUsed {
        /// Epoch milliseconds of the newest recorded load.
        at_ms: i64,
    },
    /// Unused here; another Resource with the same name was used in the window.
    CopyOf {
        /// The Resource with the same kind and name that was loaded.
        used: ResourceId,
        /// Where the used Resource comes from: copies share a name, so this is what tells them
        /// apart.
        used_origin: ResourceOrigin,
    },
}

/// Why a Resource with no recent use is not suggested.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HeldBack {
    /// Delivered only to harnesses without usage support (or to none at all).
    Unknown,
    /// A reporting harness it reaches first had it inside the period and has offered it in no
    /// session since. Measured from when Kitling first saw it there
    /// ([`ResourceDelivery::since_ms`]), not from when Kitling adopted it; the Resource's
    /// creation time stands in when that is unknown.
    New,
    /// A reporting harness it reaches offered it in some sessions but fewer than
    /// [`MIN_SESSIONS_FOR_VERDICT`] ([`OfferedSessions`]), none it reaches offered it in that
    /// many, or one's coverage of the window is not `Complete`. A harness with no session in the
    /// window does not hold it back.
    TooFewSessions,
    /// A reporting harness that only infers what it offered ([`OfferGrade::Inferred`]) has no
    /// recorded session, or its first recorded session is inside the window: the history does
    /// not cover the period the verdict would speak for.
    ShortHistory,
    /// Delivered at project scope only: sessions are not tied to Projects yet.
    ProjectScope,
    /// The user chose Keep for this revision.
    Kept,
    /// The user turned it off: no harness loads it, and it stays on purpose.
    Off,
}

/// The classification of one Resource for one window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UsageVerdict {
    /// Loaded at least once in the window.
    Used {
        /// Loads in the window across every harness.
        loads: u64,
        /// Epoch milliseconds of the newest load in the window.
        last_at_ms: i64,
    },
    /// Suggested for deletion.
    Candidate(DeletionCandidate),
    /// Not loaded in the window, but not suggested.
    HeldBack(HeldBack),
}

/// What the Usage page asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsageOverviewRequest {
    /// The period every period-based number covers.
    pub window: ActivityWindow,
    /// Epoch milliseconds the window ends at.
    pub now_ms: i64,
}

impl UsageOverviewRequest {
    /// Creates a request for `window` ending at `now_ms`.
    #[must_use]
    pub const fn new(window: ActivityWindow, now_ms: i64) -> Self {
        Self { window, now_ms }
    }

    /// Validates the request before a backend receives it.
    ///
    /// # Errors
    ///
    /// Returns [`ActivityContractError::InvalidTimestamp`] for a negative clock.
    pub const fn validate(&self) -> Result<(), ActivityContractError> {
        if self.now_ms < 0 {
            return Err(ActivityContractError::InvalidTimestamp);
        }
        Ok(())
    }

    /// Start of the UTC day the window starts in; `None` for [`ActivityWindow::Lifetime`].
    /// Context snapshots are daily, so the window's baseline is looked up by this day.
    #[must_use]
    pub const fn window_start_day_ms(&self) -> Option<i64> {
        match self.window.cutoff_ms(self.now_ms) {
            Some(cutoff) => Some(utc_day_start_ms(cutoff)),
            None => None,
        }
    }

    /// Resources created after this instant are [`HeldBack::New`].
    #[must_use]
    pub const fn new_since_ms(&self) -> i64 {
        match self.window.cutoff_ms(self.now_ms) {
            Some(cutoff) => cutoff,
            None => self.now_ms.saturating_sub(LIFETIME_NEW_GRACE_MS),
        }
    }
}

/// Where a Resource came from, from the upstream source binding the Library records.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceOrigin {
    /// Created, imported, or adopted locally: no upstream source.
    Local,
    /// A member of the Kitling catalog.
    Catalog,
    /// A member of a Git source.
    Git,
    /// A member of a marketplace plugin.
    Marketplace,
}

/// One harness the Resource is delivered to, at one scope.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ResourceDelivery {
    /// Harness that receives the Resource.
    pub harness: HarnessId,
    /// Scope of the delivery.
    pub scope: Scope,
    /// Epoch milliseconds Kitling first saw the Resource in the harness: seeded from the file's
    /// birth time and moved earlier by the earliest recorded session that offered it, never
    /// later. `None` when unknown.
    pub since_ms: Option<i64>,
}

/// How a harness knows which sessions offered a Resource.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OfferGrade {
    /// Each session records the list it offered, and the list includes the Resource.
    Recorded,
    /// The session started while Kitling knew the Resource was in the harness's folder.
    Inferred,
}

/// Sessions in the window in which a Resource had a fair chance to be used in one harness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OfferedSessions {
    /// How the sessions are known.
    pub grade: OfferGrade,
    /// Sessions in the window that offered the Resource.
    pub sessions: u64,
}

/// What storage counted about one Resource's availability in one harness during the window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessAvailability {
    /// Harness described.
    pub harness: HarnessId,
    /// Sessions in the window whose recorded offered list includes the Resource.
    pub offered_sessions: u64,
    /// Sessions in the window that started at or after Kitling first saw the Resource at user
    /// scope in the harness; `None` when that time is unknown.
    pub exposed_sessions: Option<u64>,
}

/// Loads of one Resource in one harness during the window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessLoads {
    /// Harness that recorded the loads.
    pub harness: HarnessId,
    /// Loads in the window.
    pub loads: u64,
    /// Epoch milliseconds of the newest load in the window.
    pub last_at_ms: i64,
}

/// The current rendered footprint of one Resource for one harness and scope.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessFootprint {
    /// Harness the Resource was rendered for.
    pub harness: HarnessId,
    /// Scope the Resource was rendered for.
    pub scope: Scope,
    /// Idle tokens: the listing the harness loads every session. `None` when unknown.
    pub listing_tokens: Option<u64>,
    /// Characters of the same listing. `None` when unknown.
    pub listing_chars: Option<u64>,
    /// Per-use tokens: the whole rendered primary file, frontmatter included.
    pub per_use_tokens: u64,
}

/// Everything storage knows about one Resource for the overview. Storage does not classify.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceEvidence {
    /// Resource identity.
    pub resource_id: ResourceId,
    /// Display name.
    pub name: String,
    /// Resource kind.
    pub kind: ResourceKind,
    /// Upstream origin.
    pub origin: ResourceOrigin,
    /// Head revision and bundle digest, as `PrepareResourceDeletion` expects.
    pub precondition: Precondition,
    /// Epoch milliseconds the Resource was created, when known.
    pub created_at_ms: Option<i64>,
    /// Harnesses and scopes the Resource reaches (installations, native sources, plugins).
    pub deliveries: Vec<ResourceDelivery>,
    /// Offered and exposed session counts per harness; harnesses with neither are omitted.
    pub availability: Vec<HarnessAvailability>,
    /// Loads per harness in the window; harnesses without loads are omitted.
    pub loads: Vec<HarnessLoads>,
    /// Epoch milliseconds of the newest load ever recorded (up to the window end), when any.
    pub last_loaded_at_ms: Option<i64>,
    /// Loads in each of [`LOAD_BUCKETS`] equal slices of the window, oldest first, across every
    /// harness. Empty when nothing was loaded or the window has no start.
    pub load_buckets: Vec<u64>,
    /// Current rendered footprints at the head bundle digest.
    pub footprints: Vec<HarnessFootprint>,
    /// Lines of an Instruction's file at its head revision; `None` for other kinds and when the
    /// file could not be read.
    pub instruction_lines: Option<u64>,
    /// Bundle digest the user chose Keep for, when any.
    pub kept_bundle_digest: Option<BundleDigest>,
    /// Whether the user turned it off (Turn off): never suggested for deletion.
    pub off: bool,
}

/// What one harness reports for the window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessEvidence {
    /// Harness described.
    pub harness: HarnessId,
    /// Whether Kitling can observe the harness's usage.
    pub support: UsageSupport,
    /// Coverage of the harness's usage sources.
    pub coverage: ActivityCoverageStatus,
    /// Top-level sessions that started in the window.
    pub sessions: u64,
    /// Epoch milliseconds of the earliest session ever recorded for the harness, up to the
    /// window's end; `None` when there is none.
    pub first_session_at_ms: Option<i64>,
    /// The harness's verified listing budget in characters, when known.
    pub listing_budget_chars: Option<u64>,
    /// Whether each session records the Skills it offered, so a Skill's sessions are
    /// [`OfferGrade::Recorded`]. Other kinds, and every kind in other harnesses, are inferred.
    pub records_offered_skills: bool,
    /// Whether each load carries the time it happened. `false` when loads are dated by their
    /// session's transcript file (Cursor), so they place a load in the window but draw no trend
    /// ([`UsageRow::load_buckets`]).
    pub times_loads: bool,
}

/// One harness's idle context on one UTC day, recorded after an activity scan so the page can
/// show how it changed over a window. Machine-local history, removed by Clear history.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextSnapshot {
    /// Harness described.
    pub harness: HarnessId,
    /// Start of the UTC day, epoch milliseconds.
    pub day_start_ms: i64,
    /// [`HarnessContext::idle_tokens`] as the day's latest scan computed it.
    pub idle_tokens: u64,
    /// [`ListingBudget::used_chars`] by the same rule; `None` when unknown.
    pub listing_chars: Option<u64>,
}

/// The evidence the overview is built from, read in one pass by storage.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageEvidenceSet {
    /// One entry per harness Kitling knows usage support for. A harness missing here is treated
    /// as unsupported.
    pub harnesses: Vec<HarnessEvidence>,
    /// One entry per Library Resource.
    pub resources: Vec<ResourceEvidence>,
    /// Per harness, the earliest snapshot on or after
    /// [`UsageOverviewRequest::window_start_day_ms`] (the oldest for
    /// [`ActivityWindow::Lifetime`]); harnesses without one are omitted.
    pub baselines: Vec<ContextSnapshot>,
}

/// The idle context one harness loads at session start.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessContext {
    /// Harness described.
    pub harness: HarnessId,
    /// Whether Kitling can observe the harness's usage.
    pub support: UsageSupport,
    /// Coverage of the harness's usage sources.
    pub coverage: ActivityCoverageStatus,
    /// Sessions in the window; `None` when the harness is unsupported.
    pub sessions: Option<u64>,
    /// Sum of known listing tokens over the user-scope Resources delivered to the harness.
    pub idle_tokens: u64,
    /// The part of [`Self::idle_tokens`] that is Instructions.
    pub instruction_tokens: u64,
    /// The part of [`Self::idle_tokens`] that is the listing of Skills and Commands.
    pub skill_tokens: u64,
    /// The part of [`Self::idle_tokens`] that is the listing of Agents.
    pub agent_tokens: u64,
    /// Idle tokens at the window start, from the day's [`ContextSnapshot`]; `None` hides the
    /// change. A snapshot more than a day after the window start is no baseline for it, so a
    /// window older than the history reads `None`, never a made-up zero change.
    pub idle_tokens_at_window_start: Option<u64>,
    /// The listing budget meter, only when the harness's budget is verified.
    pub listing_budget: Option<ListingBudget>,
    /// [`HarnessEvidence::records_offered_skills`].
    pub records_offered_skills: bool,
}

/// How much of a harness's listing budget the user-scope Resources use.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ListingBudget {
    /// Known listing characters of the Skills, Agents and Commands delivered at user scope.
    pub used_chars: u64,
    /// The harness's verified budget.
    pub limit_chars: u64,
}

/// What one harness says about one Resource, for the row's hover text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HarnessReport {
    /// The harness has no usage support, so its use of the Resource is unknown.
    Unreported,
    /// The harness reports usage.
    Reported {
        /// Loads of this Resource in the window.
        loads: u64,
        /// Sessions the harness saw in the window.
        sessions: u64,
        /// Coverage of the harness's usage sources.
        coverage: ActivityCoverageStatus,
        /// Sessions in the window that offered the Resource, and how that is known.
        offered: OfferedSessions,
    },
}

/// One harness's report on one Resource.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessUsageReport {
    /// Harness reporting.
    pub harness: HarnessId,
    /// What it reports.
    pub report: HarnessReport,
}

/// Per-harness evidence behind a row's verdict: every harness the Resource reaches or was loaded
/// in, in harness order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageEvidence {
    /// One report per harness.
    pub harnesses: Vec<HarnessUsageReport>,
}

/// One Resource on the Usage page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageRow {
    /// Resource identity.
    pub resource_id: ResourceId,
    /// Display name.
    pub name: String,
    /// Resource kind.
    pub kind: ResourceKind,
    /// Upstream origin.
    pub origin: ResourceOrigin,
    /// Lets Usage plan a delete (`PrepareResourceDeletion`) without the Library detail.
    pub precondition: Precondition,
    /// Largest known listing tokens across the harnesses it reaches at user scope; 0 when none
    /// is known.
    pub idle_tokens: u64,
    /// Everything the harness with that largest listing loads at session start
    /// ([`HarnessContext::idle_tokens`]): what [`Self::idle_tokens`] is a share of. 0 when no
    /// listing is known.
    pub idle_context_tokens: u64,
    /// Largest per-use tokens across its rendered footprints; `None` when none was rendered.
    pub per_use_tokens: Option<u64>,
    /// Loads in each of [`LOAD_BUCKETS`] equal slices of the window, oldest first; empty when
    /// nothing was loaded, the window has no start, or only harnesses that do not time their
    /// loads ([`HarnessEvidence::times_loads`]) loaded it.
    pub load_buckets: Vec<u64>,
    /// Lines of an Instruction's file; `None` for other kinds and when unknown.
    pub instruction_lines: Option<u64>,
    /// The classification for the window.
    pub verdict: UsageVerdict,
    /// Per-harness loads and sessions behind the verdict.
    pub evidence: UsageEvidence,
}

/// How the rows behind [`UsageOverview::listed`] split by verdict, before [`MAX_LISTED`] was
/// applied: the counts of the page's filters.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ListedCounts {
    /// Loaded in the window.
    pub used: usize,
    /// Suggested for deletion.
    pub not_used: usize,
    /// Held back, but [`likely_unused`].
    pub likely_unused: usize,
    /// The rest of the held-back rows, by reason.
    pub not_judged: HeldBackCounts,
}

impl ListedCounts {
    /// Every listed row.
    #[must_use]
    pub const fn total(&self) -> usize {
        self.used + self.not_used + self.likely_unused + self.not_judged.total()
    }
}

/// How many Resources were not loaded in the window and not suggested, by reason.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HeldBackCounts {
    /// [`HeldBack::New`].
    pub new: usize,
    /// [`HeldBack::Unknown`].
    pub unknown: usize,
    /// [`HeldBack::TooFewSessions`].
    pub too_few_sessions: usize,
    /// [`HeldBack::ShortHistory`].
    pub short_history: usize,
    /// [`HeldBack::ProjectScope`].
    pub project_scope: usize,
    /// [`HeldBack::Kept`].
    pub kept: usize,
    /// [`HeldBack::Off`].
    pub off: usize,
}

impl HeldBackCounts {
    /// Every held-back Resource.
    #[must_use]
    pub const fn total(&self) -> usize {
        self.new
            + self.unknown
            + self.too_few_sessions
            + self.short_history
            + self.project_scope
            + self.kept
            + self.off
    }
}

/// Everything the Usage page shows for one window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageOverview {
    /// Window represented.
    pub window: ActivityWindow,
    /// Context at session start, one entry per harness in id order.
    pub harnesses: Vec<HarnessContext>,
    /// *Can go*: candidate verdicts by idle cost descending, at most [`MAX_CANDIDATES`].
    pub candidates: Vec<UsageRow>,
    /// Candidates before [`MAX_CANDIDATES`] was applied.
    pub candidate_count: usize,
    /// Resources loaded at least once in the window.
    pub used_count: usize,
    /// The part of [`Self::used_count`] that was used often ([`is_used_often`]); the rest were
    /// used sometimes.
    pub used_often_count: usize,
    /// Resources neither loaded nor suggested, by reason. With [`Self::used_count`] and
    /// [`Self::candidate_count`] this adds up to every Resource.
    pub held_back: HeldBackCounts,
    /// *Instructions*: every Instruction with idle cost, by idle cost descending, at most
    /// [`MAX_INSTRUCTIONS`]. An Instruction applies in full every session, so it is listed
    /// whatever its verdict.
    pub instructions: Vec<UsageRow>,
    /// What can be trimmed: every Skill, Agent and Command, whatever its verdict and even when
    /// its listing size is unknown, and every deletion candidate, by idle cost descending, at
    /// most [`MAX_LISTED`].
    pub listed: Vec<UsageRow>,
    /// [`Self::listed`] by verdict, before [`MAX_LISTED`] was applied.
    pub listed_counts: ListedCounts,
}

/// Classifies one Resource.
///
/// `used_copy` is another Resource with the same kind and name that was loaded in the window;
/// [`build_overview`] finds it. The checks run in this order, and the first that applies wins:
/// used in the window, off, kept at this revision, project scope only, no reporting harness, new to
/// a reporting harness, a reporting harness with incomplete coverage or that offered it in only
/// a few sessions (or none that offered it in enough), an inferred harness whose history starts
/// inside the window, a used copy, then last used or never used.
///
/// The sessions that count are [`offered_sessions`]. "New" is per reporting harness: no session
/// offered the Resource there, and Kitling first saw it there inside the period (the earliest
/// known [`ResourceDelivery::since_ms`] among its user-scope deliveries, else the Resource's
/// creation time). A time that is unknown either way never holds a Resource back.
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
        return UsageVerdict::Used { loads, last_at_ms };
    }
    // Turned off: it costs nothing now and is kept on purpose, so it is never suggested.
    if resource.off {
        return UsageVerdict::HeldBack(HeldBack::Off);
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
    let offered = reporting
        .iter()
        .map(|evidence| (*evidence, offered_sessions(resource, evidence, request)))
        .collect::<Vec<_>>();
    let new_since_ms = request.new_since_ms();
    if offered.iter().any(|(evidence, offered)| {
        offered.sessions == 0
            && exposed_since_ms(resource, evidence.harness)
                .is_some_and(|since| since > new_since_ms)
    }) {
        return UsageVerdict::HeldBack(HeldBack::New);
    }
    // A harness with no session in the window loaded nothing there, so only a harness that
    // offered it in a few sessions is too small a sample. One harness must still supply a
    // denominator.
    if offered.iter().any(|(evidence, offered)| {
        evidence.coverage != ActivityCoverageStatus::Complete
            || (evidence.sessions > 0 && offered.sessions < MIN_SESSIONS_FOR_VERDICT)
    }) || offered
        .iter()
        .all(|(_, offered)| offered.sessions < MIN_SESSIONS_FOR_VERDICT)
    {
        return UsageVerdict::HeldBack(HeldBack::TooFewSessions);
    }
    // A recorded list is its own evidence; an inferred one needs history back to the window
    // start.
    let cutoff_ms = request.window.cutoff_ms(request.now_ms);
    if offered.iter().any(|(evidence, offered)| {
        offered.grade == OfferGrade::Inferred
            && evidence
                .first_session_at_ms
                .is_none_or(|first| cutoff_ms.is_some_and(|cutoff| first > cutoff))
    }) {
        return UsageVerdict::HeldBack(HeldBack::ShortHistory);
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

/// Builds the Usage page from one evidence set.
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
                    HeldBack::New => &mut held_back.new,
                    HeldBack::Unknown => &mut held_back.unknown,
                    HeldBack::TooFewSessions => &mut held_back.too_few_sessions,
                    HeldBack::ShortHistory => &mut held_back.short_history,
                    HeldBack::ProjectScope => &mut held_back.project_scope,
                    HeldBack::Kept => &mut held_back.kept,
                    HeldBack::Off => &mut held_back.off,
                } += 1;
            }
        }
    }

    let mut candidates = rows
        .iter()
        .filter(|row| matches!(row.verdict, UsageVerdict::Candidate(_)))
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
        .filter(|row| {
            matches!(row.verdict, UsageVerdict::Candidate(_))
                || row.kind != ResourceKind::Instruction
        })
        .collect::<Vec<_>>();
    let mut listed_counts = ListedCounts::default();
    for row in &listed {
        let held = &mut listed_counts.not_judged;
        *match row.verdict {
            UsageVerdict::Used { .. } => &mut listed_counts.used,
            UsageVerdict::Candidate(_) => &mut listed_counts.not_used,
            UsageVerdict::HeldBack(_) if likely_unused(row) => &mut listed_counts.likely_unused,
            UsageVerdict::HeldBack(reason) => match reason {
                HeldBack::New => &mut held.new,
                HeldBack::Unknown => &mut held.unknown,
                HeldBack::TooFewSessions => &mut held.too_few_sessions,
                HeldBack::ShortHistory => &mut held.short_history,
                HeldBack::ProjectScope => &mut held.project_scope,
                HeldBack::Kept => &mut held.kept,
                HeldBack::Off => &mut held.off,
            },
        } += 1;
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

/// The reporting harness with complete history that offered `row` in the most sessions without a
/// load, and those sessions, when they reach [`MIN_SESSIONS_FOR_VERDICT`].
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
            } if offered.sessions >= MIN_SESSIONS_FOR_VERDICT => {
                Some((report.harness, offered.sessions))
            }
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

/// Whether a held-back row is still likely unused.
///
/// One harness with complete history offered it in enough sessions without a load
/// ([`strongest_unused_evidence`]), though the verdict, which every harness must agree on because
/// Delete is Library-wide, can't say so yet. A kept or off row is the person's choice, so it
/// never is.
#[must_use]
pub fn likely_unused(row: &UsageRow) -> bool {
    matches!(row.verdict, UsageVerdict::HeldBack(held) if held != HeldBack::Kept && held != HeldBack::Off)
        && strongest_unused_evidence(row).is_some()
}

/// A used row's loads in the window; 0 for any other verdict.
const fn window_loads_of(row: &UsageRow) -> u64 {
    match row.verdict {
        UsageVerdict::Used { loads, .. } => loads,
        UsageVerdict::Candidate(_) | UsageVerdict::HeldBack(_) => 0,
    }
}

/// Sessions the reporting harnesses behind `evidence` saw in the window: the denominator a
/// row's loads are read against.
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

/// Whether a used row was loaded at least once per [`OFTEN_SESSIONS_PER_LOAD`] sessions of the
/// reporting harnesses it reaches. Without a recorded session there is no rate, so it is not.
#[must_use]
pub fn is_used_often(row: &UsageRow) -> bool {
    let sessions = reported_sessions(&row.evidence);
    sessions > 0 && window_loads_of(row).saturating_mul(OFTEN_SESSIONS_PER_LOAD) >= sessions
}

/// Whether `load_buckets` shows use falling away: at least [`MIN_LOADS_FOR_TREND`] loads, with
/// the older half of the window holding three times the newer half's or more.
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

/// Harnesses the Resource reaches at user scope, in id order.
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
/// first-seen time, a Resource there since before the window counts every session and one that
/// arrived inside it counts none. Never more than the harness's sessions.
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
            if exposed_since_ms(resource, harness.harness)
                .is_none_or(|since| since <= request.new_since_ms())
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

/// When `harness` first had the Resource at user scope: the earliest known delivery time, else
/// the Resource's creation time.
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

/// The user-scope listing a harness loads for this Resource.
fn user_listing(resource: &ResourceEvidence, harness: HarnessId) -> Option<HarnessFootprint> {
    resource
        .footprints
        .iter()
        .filter(|footprint| footprint.harness == harness && footprint.scope == Scope::User)
        .max_by_key(|footprint| footprint.listing_tokens)
        .copied()
}

/// The used Resource an unused copy shares its kind and name with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsedCopy {
    /// The used Resource.
    pub resource_id: ResourceId,
    /// Where it comes from.
    pub origin: ResourceOrigin,
}

/// For each unused Resource, the Resource with the same kind and name (ignoring case) that has
/// the most loads in the window, when one has any. Ties go to the smaller id.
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
        for (unused, _) in members.iter().filter(|(_, loads)| *loads == 0) {
            let used = members
                .iter()
                .filter(|(other, other_loads)| {
                    other.resource_id != unused.resource_id && *other_loads > 0
                })
                .max_by(|left, right| {
                    left.1
                        .cmp(&right.1)
                        .then_with(|| right.0.resource_id.cmp(&left.0.resource_id))
                });
            if let Some((used, _)) = used {
                copies.insert(
                    unused.resource_id.clone(),
                    UsedCopy {
                        resource_id: used.resource_id.clone(),
                        origin: used.origin,
                    },
                );
            }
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
        verdict,
        evidence,
    }
}

/// Whether a harness that times its loads ([`HarnessEvidence::times_loads`]) loaded `resource`:
/// only then can its loads draw a trend. A harness missing from the evidence counts as timed.
fn has_timed_loads(resource: &ResourceEvidence, harnesses: &[HarnessEvidence]) -> bool {
    resource.loads.iter().any(|loads| {
        loads.loads > 0
            && harness_evidence(harnesses, loads.harness).is_none_or(|harness| harness.times_loads)
    })
}

/// One entry per harness with usage support or a user-scope delivery, in id order, at most
/// [`MAX_HARNESS_CONTEXTS`].
fn context_harnesses(evidence: &UsageEvidenceSet) -> Vec<HarnessId> {
    evidence
        .harnesses
        .iter()
        .filter(|harness| harness.support == UsageSupport::Supported)
        .map(|harness| harness.harness)
        .chain(evidence.resources.iter().flat_map(user_harnesses))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(MAX_HARNESS_CONTEXTS)
        .collect()
}

/// What `harness` loads at session start: the sum of known listing tokens over the user-scope
/// Resources delivered to it, and the listing characters of its Skills, Agents and Commands
/// (Instructions are not part of a skill list).
fn idle_context(evidence: &UsageEvidenceSet, harness: HarnessId) -> IdleContext {
    evidence
        .resources
        .iter()
        .filter(|resource| user_harnesses(resource).contains(&harness))
        .filter_map(|resource| Some((resource.kind, user_listing(resource, harness)?)))
        .fold(IdleContext::default(), |mut idle, (kind, listing)| {
            let tokens = listing.listing_tokens.unwrap_or(0);
            let part = match kind {
                ResourceKind::Instruction => &mut idle.instruction_tokens,
                ResourceKind::Skill | ResourceKind::Command => &mut idle.skill_tokens,
                ResourceKind::Agent => &mut idle.agent_tokens,
            };
            *part = part.saturating_add(tokens);
            if kind != ResourceKind::Instruction {
                idle.listing_chars = idle
                    .listing_chars
                    .saturating_add(listing.listing_chars.unwrap_or(0));
            }
            idle
        })
}

/// What one harness loads at session start, by kind, and the characters of its skill list.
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

/// Today's [`ContextSnapshot`] per harness, by the same rule as [`UsageOverview::harnesses`].
///
/// An activity scan records these so a later overview can show the change. `day_start_ms` is the
/// start of the UTC day of the scan.
#[must_use]
pub fn context_snapshots(evidence: &UsageEvidenceSet, day_start_ms: i64) -> Vec<ContextSnapshot> {
    context_harnesses(evidence)
        .into_iter()
        .map(|harness| {
            let idle = idle_context(evidence, harness);
            ContextSnapshot {
                harness,
                day_start_ms,
                idle_tokens: idle.tokens(),
                listing_chars: Some(idle.listing_chars),
            }
        })
        .collect()
}

/// The start of the UTC day `at_ms` falls in.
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
    context_harnesses(evidence)
        .into_iter()
        .map(|harness| {
            let idle = idle_context(evidence, harness);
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

/// Orders rows by idle tokens descending, then name, then id, so equal costs keep a stable
/// order.
fn by_idle_tokens(left: &UsageRow, right: &UsageRow) -> std::cmp::Ordering {
    right
        .idle_tokens
        .cmp(&left.idle_tokens)
        .then_with(|| left.name.cmp(&right.name))
        .then_with(|| left.resource_id.cmp(&right.resource_id))
}

/// The `max` most idle of `rows`, in [`by_idle_tokens`] order; clones only those kept.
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

    /// Claude Code and Codex report complete coverage with enough sessions; Cursor has no
    /// usage support.
    fn reporting() -> Vec<HarnessEvidence> {
        vec![
            harness(
                HarnessId::ClaudeCode,
                UsageSupport::Supported,
                ActivityCoverageStatus::Complete,
                MIN_SESSIONS_FOR_VERDICT,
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
        }
    }

    fn loaded(mut resource: ResourceEvidence, loads: u64, at_ms: i64) -> ResourceEvidence {
        resource.loads.push(HarnessLoads {
            harness: HarnessId::ClaudeCode,
            loads,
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
            ("new", new, None, UsageVerdict::HeldBack(HeldBack::New)),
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

        let mut few = reporting();
        few[0].sessions = MIN_SESSIONS_FOR_VERDICT - 1;
        assert_eq!(
            classify(&resource("few", "Few"), &few, None, &request()),
            UsageVerdict::HeldBack(HeldBack::TooFewSessions)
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

    /// Claude Code lists the Skills it offers each session: the denominator is the sessions
    /// whose list named the Skill, whatever the file dates say.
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
            skill.availability = offered
                .map(|offered| vec![available(HarnessId::ClaudeCode, offered, Some(150))])
                .unwrap_or_default();
            classify(&skill, harnesses, None, &request())
        };
        let never_used = UsageVerdict::Candidate(DeletionCandidate::NeverUsed);
        let too_few = UsageVerdict::HeldBack(HeldBack::TooFewSessions);

        assert_eq!(
            verdict(&harnesses, Some(140), Some(yesterday), ResourceKind::Skill),
            never_used,
            "a file Kitling moved yesterday was still offered in 140 sessions"
        );
        assert_eq!(
            verdict(
                &harnesses,
                Some(MIN_SESSIONS_FOR_VERDICT - 1),
                Some(OLD),
                ResourceKind::Skill
            ),
            too_few
        );
        assert_eq!(
            verdict(&harnesses, None, Some(OLD), ResourceKind::Skill),
            too_few,
            "a Skill no list named was never offered, so nothing is known"
        );
        assert_eq!(
            verdict(&harnesses, None, Some(yesterday), ResourceKind::Skill),
            UsageVerdict::HeldBack(HeldBack::New),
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

    /// Without a recorded list, the sessions since Kitling first saw the Resource in the
    /// harness are the denominator.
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
            verdict(Some(MIN_SESSIONS_FOR_VERDICT), NOW - 20 * MILLIS_PER_DAY),
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            "first seen inside the period, but in enough sessions since"
        );
        assert_eq!(
            verdict(Some(3), NOW - 20 * MILLIS_PER_DAY),
            UsageVerdict::HeldBack(HeldBack::TooFewSessions)
        );
        assert_eq!(
            verdict(Some(0), yesterday),
            UsageVerdict::HeldBack(HeldBack::New)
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
                sessions: MIN_SESSIONS_FOR_VERDICT,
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
                UsageVerdict::HeldBack(HeldBack::TooFewSessions)
            );
        }
        // Every reporting harness it reaches must agree, not just one.
        let mut both = resource("both", "Both");
        both.deliveries
            .push(delivery(HarnessId::Codex, Scope::User));
        let mut harnesses = reporting();
        harnesses[1].coverage = ActivityCoverageStatus::Partial;
        assert_eq!(
            classify(&both, &harnesses, None, &request()),
            UsageVerdict::HeldBack(HeldBack::TooFewSessions)
        );
    }

    #[test]
    fn new_uses_the_window_length_and_a_lifetime_grace_period() {
        let mut recent = resource("recent", "Recent");
        recent.created_at_ms = Some(NOW - 20 * MILLIS_PER_DAY);
        let days7 = UsageOverviewRequest::new(ActivityWindow::Days7, NOW);
        assert_eq!(
            classify(&recent, &reporting(), None, &days7),
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed)
        );
        assert_eq!(
            classify(&recent, &reporting(), None, &request()),
            UsageVerdict::HeldBack(HeldBack::New)
        );
        let lifetime = UsageOverviewRequest::new(ActivityWindow::Lifetime, NOW);
        assert_eq!(
            classify(&recent, &reporting(), None, &lifetime),
            UsageVerdict::HeldBack(HeldBack::New)
        );
    }

    /// A Resource Kitling adopted yesterday may have sat in the harness for a year, and one made
    /// long ago may have reached a harness yesterday. "New" follows when each reporting harness
    /// first had it, and falls back to the Resource's own creation time when that is unknown.
    #[test]
    fn new_is_measured_from_when_each_reporting_harness_first_had_the_resource() {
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
        let new = UsageVerdict::HeldBack(HeldBack::New);

        assert_eq!(
            case(yesterday, vec![since(HarnessId::ClaudeCode, Some(OLD))]),
            candidate,
            "adopted yesterday, in Claude Code for the whole window"
        );
        assert_eq!(
            case(OLD, vec![since(HarnessId::ClaudeCode, Some(yesterday))]),
            new,
            "made long ago, in Claude Code since yesterday"
        );
        assert_eq!(
            case(yesterday, vec![since(HarnessId::ClaudeCode, None)]),
            new,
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
            new,
            "every reporting harness must have had it for the whole window"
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

    /// Ten sessions that all fall in the last ten days say nothing about the twenty days before
    /// them: a harness whose recorded history starts inside the window cannot call a Resource
    /// unused for that window.
    #[test]
    fn a_harness_whose_history_starts_inside_the_window_cannot_say_unused() {
        let mut harnesses = reporting();
        harnesses[0].first_session_at_ms = Some(NOW - 10 * MILLIS_PER_DAY);
        let verdict = |harnesses: &[HarnessEvidence], window| {
            classify(
                &resource("short", "Short"),
                harnesses,
                None,
                &UsageOverviewRequest::new(window, NOW),
            )
        };
        assert_eq!(
            verdict(&harnesses, ActivityWindow::Days30),
            UsageVerdict::HeldBack(HeldBack::ShortHistory)
        );
        assert_eq!(
            verdict(&harnesses, ActivityWindow::Days7),
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            "the history covers the 7-day window"
        );
        assert_eq!(
            verdict(&harnesses, ActivityWindow::Lifetime),
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed),
            "the lifetime view covers whatever history there is"
        );

        harnesses[0].first_session_at_ms = None;
        assert_eq!(
            verdict(&harnesses, ActivityWindow::Days7),
            UsageVerdict::HeldBack(HeldBack::ShortHistory),
            "no recorded session is no history"
        );
        // Too few sessions is the more useful reason when both apply.
        harnesses[0].sessions = MIN_SESSIONS_FOR_VERDICT - 1;
        assert_eq!(
            verdict(&harnesses, ActivityWindow::Days30),
            UsageVerdict::HeldBack(HeldBack::TooFewSessions)
        );
    }

    /// A harness with no session in the window did not load the Resource there: that is a fact,
    /// not a small sample, so it does not hold the Resource back. Another harness it reaches
    /// must still have enough sessions, and a harness with a few sessions still says too little.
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
        let too_few = UsageVerdict::HeldBack(HeldBack::TooFewSessions);

        assert_eq!(verdict(&both, 0, complete), candidate, "Codex idle");
        assert_eq!(verdict(&both, 3, complete), too_few, "three sessions");
        assert_eq!(
            verdict(&both, 0, ActivityCoverageStatus::Partial),
            too_few,
            "no sessions seen is not no sessions when the scan is incomplete"
        );
        assert_eq!(
            verdict(&codex_only, 0, complete),
            too_few,
            "no harness it reaches has a denominator"
        );

        // An idle harness whose history starts inside the window still cannot speak for it.
        let mut harnesses = reporting();
        harnesses[1].sessions = 0;
        harnesses[1].first_session_at_ms = Some(NOW - MILLIS_PER_DAY);
        assert_eq!(
            classify(&both, &harnesses, None, &request()),
            UsageVerdict::HeldBack(HeldBack::ShortHistory)
        );
    }

    /// The overview counts every verdict, so the page can tell "used" from "can't say".
    #[test]
    fn the_overview_counts_used_and_held_back_resources() {
        let mut harnesses = reporting();
        harnesses[1].sessions = MIN_SESSIONS_FOR_VERDICT - 1;
        let mut new = resource("new", "New");
        new.created_at_ms = Some(NOW - MILLIS_PER_DAY);
        let mut unknown = resource("cursor", "Cursor only");
        unknown.deliveries = vec![delivery(HarnessId::Cursor, Scope::User)];
        let mut project = resource("project", "Project");
        project.deliveries = vec![delivery(HarnessId::ClaudeCode, Scope::Project)];
        let mut kept = resource("kept", "Kept");
        kept.kept_bundle_digest = kept.precondition.bundle_digest().cloned();
        let mut few = resource("codex", "Codex only");
        few.deliveries = vec![delivery(HarnessId::Codex, Scope::User)];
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
                    few,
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
                new: 1,
                unknown: 1,
                too_few_sessions: 1,
                short_history: 0,
                project_scope: 1,
                kept: 1,
                off: 0,
            }
        );
        assert_eq!(overview.held_back.total(), 5);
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
                        sessions: MIN_SESSIONS_FOR_VERDICT,
                        coverage: ActivityCoverageStatus::Complete,
                        offered: OfferedSessions {
                            grade: OfferGrade::Inferred,
                            sessions: MIN_SESSIONS_FOR_VERDICT,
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

        // A same-named Resource of another kind is not a copy.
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
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed)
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
        // Equal costs and names fall back to id order.
        assert_eq!(overview.candidates[1].resource_id.as_str(), "unused-000");
        assert_eq!(overview.candidates[2].resource_id.as_str(), "unused-001");

        // The listed rows hold candidates and used rows alike, by idle cost, and count every one.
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
        assert_eq!(
            overview.harnesses,
            [
                HarnessContext {
                    harness: HarnessId::ClaudeCode,
                    support: UsageSupport::Supported,
                    coverage: ActivityCoverageStatus::Complete,
                    sessions: Some(MIN_SESSIONS_FOR_VERDICT),
                    idle_tokens: 350,
                    instruction_tokens: 300,
                    skill_tokens: 50,
                    agent_tokens: 0,
                    idle_tokens_at_window_start: None,
                    // Only the Skill's listing counts toward the budget, not the Instruction.
                    listing_budget: Some(ListingBudget {
                        used_chars: 200,
                        limit_chars: 1_000,
                    }),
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
                    idle_tokens_at_window_start: None,
                    listing_budget: None,
                    records_offered_skills: false,
                },
            ]
        );
    }

    /// Instructions apply in full every session, so they are listed on their own, every one with
    /// idle cost and whatever its verdict. The listed rows hold Skills, Agents and Commands, whose
    /// idle cost is their listing, and any candidate, so an unused Instruction can still go.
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

        // Never used, but an Instruction applies every session: it is still listed here.
        assert_eq!(ids(&overview.instructions), ["agents-md", "claude-md"]);
        assert_eq!(
            ids(&overview.listed),
            ["agents-md", "claude-md", "agent", "skill"]
        );
    }

    /// A Skill whose listing size is unknown is still listed, so a used one never drops off the
    /// page; an Instruction is listed only once it can go.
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

    /// A Resource held back by one harness is still likely unused when another, with complete
    /// history, offered it in enough sessions without a load; one with no such harness is too
    /// early to tell, and a kept one is the person's choice, never likely unused.
    #[test]
    fn likely_unused_needs_one_complete_harness_with_enough_sessions() {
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
            UsageVerdict::HeldBack(HeldBack::TooFewSessions),
            "Codex's gaps hold the verdict back"
        );
        assert!(likely_unused(row("likely")));
        assert_eq!(
            strongest_unused_evidence(row("likely")),
            Some((HarnessId::ClaudeCode, MIN_SESSIONS_FOR_VERDICT))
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
                    too_few_sessions: 1,
                    kept: 1,
                    ..HeldBackCounts::default()
                },
            }
        );
        assert_eq!(overview.listed_counts.total(), 3);
    }

    /// Used often is one load per ten sessions or more of the reporting harnesses a Resource
    /// reaches; the rest of the used Resources were used sometimes.
    #[test]
    fn used_often_reads_loads_against_sessions() {
        // Claude Code saw ten sessions: one load is one in ten.
        let often = loaded(resource("often", "Often"), 1, NOW - 1);
        // Codex saw forty: three loads is fewer than one in ten.
        let mut sometimes = resource("sometimes", "Sometimes");
        sometimes.deliveries = vec![delivery(HarnessId::Codex, Scope::User)];
        sometimes.loads = vec![HarnessLoads {
            harness: HarnessId::Codex,
            loads: 3,
            last_at_ms: NOW - 1,
        }];
        let overview = build_overview(
            &UsageEvidenceSet {
                harnesses: reporting(),
                resources: vec![often, sometimes, resource("idle", "Idle")],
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
    fn fading_needs_enough_loads_mostly_in_the_older_half() {
        assert!(is_fading(&[3, 2, 1, 0, 1, 0, 0, 0]));
        assert!(is_fading(&[4, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!is_fading(&[1, 1, 1, 1, 1, 1, 1, 1]), "steady");
        assert!(!is_fading(&[0, 0, 0, 1, 2, 3, 4, 5]), "rising");
        assert!(!is_fading(&[3, 0, 0, 0, 0, 0, 0, 0]), "too few loads");
        assert!(!is_fading(&[]));
    }

    /// A row's idle cost is a share of what the harness with its largest listing loads.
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

    /// A harness Kitling supports but has never read a session from (`OpenCode` not installed, so
    /// its database is missing) has nothing to report: it neither holds a Resource back nor
    /// counts as reporting. One that has reported before and cannot be read now still holds it
    /// back, since its sessions may hold loads.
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
            UsageVerdict::HeldBack(HeldBack::TooFewSessions)
        );
    }

    /// Cursor dates every load by its transcript's file, so loads from it alone draw no trend;
    /// a row that another harness also timed keeps its bars.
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

    /// The baseline is the snapshot from the window start's day or the next; anything later is
    /// no baseline (the change stays hidden), and the lifetime view takes the oldest.
    #[test]
    fn the_window_start_baseline_comes_from_a_snapshot_near_it() {
        // NOW is day 200, so 7 days starts on day 193 and 30 days on day 170.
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
            snapshot(HarnessId::ClaudeCode, 171, 180),
            snapshot(HarnessId::ClaudeCode, 193, 40),
            snapshot(HarnessId::Codex, 193, 10),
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

        // History that begins after the window started has no baseline: never a fake 0.
        let recent = evidence(vec![snapshot(HarnessId::ClaudeCode, 199, 50)]);
        assert_eq!(at_start(&recent, ActivityWindow::Days7), None);
        assert_eq!(at_start(&evidence(Vec::new()), ActivityWindow::Days7), None);
        // A snapshot is per harness.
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
        let snapshots = context_snapshots(&evidence, day);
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
