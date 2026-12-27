//! Composite native usage-evidence gateway.
//!
//! Which harnesses produce usage evidence, where it lives, and which parser reads it are spec
//! data (`[[usage]]` in a [`crate::spec::HarnessSpec`]). How a native log format maps onto
//! activity observations is code: each spec names a parser id. Codex rollout JSONL
//! ([`CODEX_ROLLOUT_JSONL_PARSER`]), Claude Code session JSONL
//! ([`CLAUDE_CODE_PROJECTS_JSONL_PARSER`]), Cursor agent transcript JSONL
//! ([`CURSOR_AGENT_TRANSCRIPTS_JSONL_PARSER`]), Pi session JSONL ([`PI_SESSIONS_JSONL_PARSER`]),
//! `OpenCode`'s session database ([`OPENCODE_SQLITE_PARSER`]) and Antigravity's session
//! databases ([`ANTIGRAVITY_SQLITE_PARSER`]) are the registered parsers.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use domain::{harness::HarnessId, resource::ResourceKind};
use engine::{
    insights::activity::{
        ActivityContractError, ActivityObservation, SessionObservation, SessionOffer,
    },
    usage::{
        HarnessUsageCatalog, UsageChangedPath, UsageCheckpoint, UsageCoverageReason,
        UsageEvidenceGateway, UsageFileScanState, UsageObservationBatch, UsageSourceCatalog,
        UsageSourceCoverage, UsageSourceDescriptor, UsageSourceId, UsageSourceKey, UsageSourceScan,
        UsageSupport,
    },
};
use serde::{Deserialize, Serialize};

use crate::activity::antigravity_database::{
    ANTIGRAVITY_SUMMARIES_FILE, AntigravityLimits, observe_antigravity_database,
};
use crate::activity::opencode_database::{
    OPENCODE_DATABASE_FILE, OpenCodeLimits, observe_opencode_database,
};
use crate::activity::{
    ActivityContinuation, ActivityFileCursor, ActivityLimits, ActivityReport, ActivityResource,
    DatabaseScan, TranscriptFormat, observe_activity_changes, observe_activity_page,
};
use crate::spec::{UsageSourceSpec, registry::HarnessRegistry, spec};
use crate::{
    error::HarnessError,
    inventory::{HarnessEnvironment, supported_harnesses},
};

pub const CODEX_USAGE_SOURCE_ID: &str = "sessions-jsonl-v1";

pub const CODEX_ROLLOUT_JSONL_PARSER: &str = "codex-rollout-jsonl";

pub const CLAUDE_CODE_USAGE_SOURCE_ID: &str = "projects-jsonl-v1";

pub const CLAUDE_CODE_PROJECTS_JSONL_PARSER: &str = "claude-code-projects-jsonl";

pub const CURSOR_USAGE_SOURCE_ID: &str = "agent-transcripts-jsonl-v1";

pub const CURSOR_AGENT_TRANSCRIPTS_JSONL_PARSER: &str = "cursor-agent-transcripts-jsonl";

pub const OPENCODE_USAGE_SOURCE_ID: &str = "sessions-sqlite-v1";

pub const OPENCODE_SQLITE_PARSER: &str = "opencode-sqlite";

pub const PI_USAGE_SOURCE_ID: &str = "sessions-jsonl-v1";

pub const PI_SESSIONS_JSONL_PARSER: &str = "pi-sessions-jsonl";

pub const ANTIGRAVITY_CLI_USAGE_SOURCE_ID: &str = "antigravity-cli-sqlite-v1";

pub const ANTIGRAVITY_APP_USAGE_SOURCE_ID: &str = "antigravity-app-sqlite-v1";

pub const ANTIGRAVITY_SQLITE_PARSER: &str = "antigravity-sqlite";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(try_from = "String")]
pub enum UsageParser {
    Transcripts(TranscriptFormat),
    OpenCodeDatabase,
    AntigravityDatabase,
}

impl TryFrom<String> for UsageParser {
    type Error = String;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        Ok(match id.as_str() {
            CODEX_ROLLOUT_JSONL_PARSER => Self::Transcripts(TranscriptFormat::CodexRollout),
            CLAUDE_CODE_PROJECTS_JSONL_PARSER => {
                Self::Transcripts(TranscriptFormat::ClaudeCodeProjects)
            }
            CURSOR_AGENT_TRANSCRIPTS_JSONL_PARSER => {
                Self::Transcripts(TranscriptFormat::CursorAgentTranscripts)
            }
            OPENCODE_SQLITE_PARSER => Self::OpenCodeDatabase,
            ANTIGRAVITY_SQLITE_PARSER => Self::AntigravityDatabase,
            PI_SESSIONS_JSONL_PARSER => Self::Transcripts(TranscriptFormat::PiSessions),
            _ => return Err(format!("unknown usage parser {id}")),
        })
    }
}

impl UsageParser {
    #[must_use]
    pub const fn transcripts(self) -> Option<TranscriptFormat> {
        match self {
            Self::Transcripts(format) => Some(format),
            Self::OpenCodeDatabase | Self::AntigravityDatabase => None,
        }
    }

    /// Whether what it reads records which Skills each session offered, so a Skill's sessions
    /// there are counted from those lists rather than inferred.
    #[must_use]
    pub const fn records_offered_skills(self) -> bool {
        match self {
            Self::Transcripts(format) => format.records_offered_skills(),
            Self::OpenCodeDatabase | Self::AntigravityDatabase => false,
        }
    }

    #[must_use]
    pub const fn times_loads(self) -> bool {
        match self {
            Self::Transcripts(format) => format.times_loads(),
            Self::OpenCodeDatabase | Self::AntigravityDatabase => true,
        }
    }

    /// The version of the rules that turn what it reads into activity; a checkpoint written
    /// by older rules has its source's activity recorded again.
    #[must_use]
    pub const fn observer_version(self) -> u32 {
        match self {
            Self::Transcripts(format) => format.observer_version(),
            Self::OpenCodeDatabase | Self::AntigravityDatabase => 2,
        }
    }
}

#[derive(Clone, Debug)]
pub struct NativeUsageEvidenceGateway {
    environment: HarnessEnvironment,
    enabled_harnesses: Vec<HarnessId>,
}

impl NativeUsageEvidenceGateway {
    #[must_use]
    pub fn for_harnesses(
        environment: HarnessEnvironment,
        enabled_harnesses: impl IntoIterator<Item = HarnessId>,
    ) -> Self {
        let registry = HarnessRegistry::current();
        let mut selected_harnesses = Vec::new();
        for harness in enabled_harnesses
            .into_iter()
            .filter(|harness| registry.harnesses().any(|known| known == *harness))
        {
            if !selected_harnesses.contains(&harness) {
                selected_harnesses.push(harness);
            }
        }
        Self {
            environment,
            enabled_harnesses: selected_harnesses,
        }
    }

    fn source_root(&self, harness: HarnessId, source: &UsageSourceSpec) -> Option<PathBuf> {
        self.environment
            .root(&spec(harness).id, &source.root)
            .map(|root| root.join(&source.path))
    }

    fn sources(&self, harness: HarnessId) -> Vec<UsageSourceDescriptor> {
        if !self.enabled_harnesses.contains(&harness) {
            return Vec::new();
        }
        spec(harness)
            .usage
            .iter()
            .filter_map(|source| {
                Some(UsageSourceDescriptor {
                    key: UsageSourceKey::new(
                        harness,
                        UsageSourceId::try_new(source.source_id.as_str()).ok()?,
                    ),
                    watch_roots: self
                        .source_root(harness, source)
                        .map_or_default(|root| vec![root]),
                })
            })
            .collect()
    }
}

#[allow(clippy::too_many_lines)]
fn observe_transcripts(
    format: TranscriptFormat,
    scan: &UsageSourceScan,
    fallback_root: Option<PathBuf>,
) -> Result<UsageObservationBatch, HarnessError> {
    let harness = scan.source.key.harness;
    let root = scan.source.watch_roots.first().cloned().or(fallback_root);
    let observing_since_ms = observing_since_ms(scan);
    let Some(root) = root.filter(|root| root.is_dir()) else {
        return Ok(unavailable_batch(
            scan,
            observing_since_ms,
            UsageCoverageReason::SourceMissing,
        ));
    };
    let last_scan_ms = scan
        .checkpoint
        .as_ref()
        .and_then(|checkpoint| checkpoint.last_scan_at_ms);
    let baseline_invalidated = scan.history_start_ms.is_some_and(|history_start_ms| {
        last_scan_ms.is_none_or(|checkpoint_ms| history_start_ms > checkpoint_ms)
    });
    // A cycle begun since the history was cleared goes on; an older one starts over.
    let stored_cursor = scan
        .checkpoint
        .as_ref()
        .map(|checkpoint| serde_json::from_str::<TranscriptUsageCursor>(&checkpoint.cursor))
        .transpose()?
        .filter(|cursor| !baseline_invalidated || cursor.history_start_ms == scan.history_start_ms);
    let resources = activity_resources(&scan.resources, harness, format.names_resources());
    let bindings = StoredBindings::of(&resources);
    // The transcripts were last read without something they are matched against now (or by a
    // build that recorded no bindings), or by older rules: read the history again. With nothing to match there is
    // nothing to find, unless older rules recorded events that must be read again.
    let outdated_rules = scan
        .checkpoint
        .as_ref()
        .is_some_and(|checkpoint| checkpoint.observer_version < format.observer_version());
    let rematch = outdated_rules
        || (!resources.is_empty()
            && stored_cursor
                .as_ref()
                .is_some_and(|cursor| !bindings.covered_by(&cursor.bindings)));
    let mut cursor = if rematch {
        TranscriptUsageCursor::default()
    } else {
        stored_cursor.unwrap_or_default()
    };
    cursor.bindings = bindings;
    cursor.history_start_ms = scan.history_start_ms;
    // A rematch starts over like a first scan: no high-water mark clamps what it reads, and
    // none is kept until its cycle completes, so its later pages read the same history.
    let checkpoint_scan_ms = last_scan_ms.filter(|_| !rematch);
    let since_ms = if scan.changed_paths.is_empty() {
        scan.history_start_ms.max(checkpoint_scan_ms)
    } else {
        scan.history_start_ms
    };
    let scans_changed_files = !rematch && !scan.full_scan && !scan.changed_paths.is_empty();
    let changed_paths = scan
        .changed_paths
        .iter()
        .map(|path| path.as_path().to_path_buf())
        .collect::<Vec<_>>();
    let file_cursors = scan
        .file_states
        .iter()
        .map(|state| ActivityFileCursor {
            relative_path: state.relative_path.as_path().to_string_lossy().into_owned(),
            offset: state.offset,
            device: Some(state.device),
            inode: Some(state.inode),
        })
        .collect::<Vec<_>>();
    let report = if scans_changed_files {
        observe_activity_changes(
            format,
            &root,
            &resources,
            since_ms,
            &changed_paths,
            &file_cursors,
            ActivityLimits::default(),
        )?
    } else {
        observe_activity_page(
            format,
            &root,
            &resources,
            since_ms,
            if scan.full_scan {
                None
            } else {
                cursor.continuation.as_ref()
            },
            // Until one cycle has read the history against these Resources, a place in a file
            // says nothing about what comes before it.
            if checkpoint_scan_ms.is_some() && !baseline_invalidated {
                &file_cursors
            } else {
                &[]
            },
            ActivityLimits::default(),
        )?
    };
    let (observations, sessions, offers) = batch_evidence(scan, &report);
    if !scans_changed_files {
        cursor.continuation.clone_from(&report.continuation);
    }
    let cycle_complete =
        !scans_changed_files && report.cycle_complete() && cursor.continuation.is_none();
    let covered_through_ms = checkpoint_scan_ms;
    let prior_coverage = scan
        .checkpoint
        .as_ref()
        .filter(|_| !rematch)
        .map(|checkpoint| checkpoint.coverage.clone());
    let localized_baseline_complete = scans_changed_files
        && !baseline_invalidated
        && !report.truncated
        && matches!(
            prior_coverage.as_ref(),
            Some(UsageSourceCoverage::Complete { .. })
        );
    let coverage = match (cycle_complete, localized_baseline_complete, prior_coverage) {
        (true, _, _) => UsageSourceCoverage::Complete {
            available_since_ms: Some(observing_since_ms),
            covered_through_ms: scan.observed_at_ms,
        },
        (_, true, Some(coverage)) => coverage,
        _ => UsageSourceCoverage::Partial {
            available_since_ms: Some(observing_since_ms),
            covered_through_ms,
            reason: UsageCoverageReason::Bounded,
        },
    };
    let resume_recommended =
        report.continuation.is_some() || (scans_changed_files && !localized_baseline_complete);
    let cursor = serde_json::to_string(&cursor)?;
    let file_states = report
        .file_cursors
        .iter()
        .map(|file| usage_file_scan_state(&scan.source.key, file, scan.observed_at_ms))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(UsageObservationBatch {
        source: scan.source.key.clone(),
        observations,
        sessions,
        offers,
        file_states,
        checkpoint: UsageCheckpoint {
            source: scan.source.key.clone(),
            observer_version: format.observer_version(),
            cursor,
            observing_since_ms,
            last_scan_at_ms: cycle_complete
                .then_some(scan.observed_at_ms)
                .or(covered_through_ms),
            coverage,
        },
        resume_recommended,
    })
}

/// When the source began being observed: the checkpoint's start, never before the history
/// start; the history start (or now) on a first scan.
fn observing_since_ms(scan: &UsageSourceScan) -> i64 {
    scan.checkpoint.as_ref().map_or_else(
        || scan.history_start_ms.unwrap_or(scan.observed_at_ms),
        |checkpoint| {
            checkpoint
                .observing_since_ms
                .max(scan.history_start_ms.unwrap_or(0))
        },
    )
}

fn batch_evidence(
    scan: &UsageSourceScan,
    report: &ActivityReport,
) -> (
    Vec<ActivityObservation>,
    Vec<SessionObservation>,
    Vec<SessionOffer>,
) {
    let harness = scan.source.key.harness;
    let observations = keep_valid(
        harness,
        "activity observation",
        report
            .events
            .iter()
            // Resource keys are built from validated Resource identities; anything else is not an
            // observation of a Library Resource.
            .filter_map(|event| {
                domain::identifiers::ResourceId::try_new(event.resource_key.clone())
                    .ok()
                    .map(|resource_id| (event, resource_id))
            })
            .map(|(event, resource_id)| ActivityObservation {
                event_key: event.event_key.clone(),
                resource_id,
                harness,
                source_id: scan.source.key.source_id.clone(),
                scope: None,
                observed_at_ms: event.observed_at_ms,
                bundle_digest: None,
                confidence: event.confidence,
                detection_method: event.detection_method.wire_id().to_owned(),
                instruction_tokens: None,
            }),
        ActivityObservation::validate,
    );
    let sessions = keep_valid(
        harness,
        "session",
        report.sessions.iter().map(|session| SessionObservation {
            session_key: session_key(&scan.source.key.source_id, &session.relative_path),
            harness,
            source_id: scan.source.key.source_id.clone(),
            started_at_ms: session.started_at_ms,
        }),
        SessionObservation::validate,
    );
    let offers = keep_valid(
        harness,
        "session offer",
        report
            .offers
            .iter()
            // As with observations, only validated Resource identities are offers.
            .filter_map(|offer| {
                Some(SessionOffer {
                    session_key: session_key(&scan.source.key.source_id, &offer.relative_path),
                    resource_id: domain::identifiers::ResourceId::try_new(
                        offer.resource_key.clone(),
                    )
                    .ok()?,
                })
            }),
        SessionOffer::validate,
    );
    (observations, sessions, offers)
}

/// Keeps the evidence the usage contract accepts. The engine rejects a whole batch over one
/// invalid entry, so one malformed transcript line or database row would otherwise stop every
/// scan of the source; dropped here, it costs only itself.
fn keep_valid<T>(
    harness: HarnessId,
    kind: &'static str,
    evidence: impl Iterator<Item = T>,
    validate: impl Fn(&T) -> Result<(), ActivityContractError>,
) -> Vec<T> {
    let mut dropped = 0_usize;
    let mut first_error = None;
    let kept = evidence
        .filter(|item| match validate(item) {
            Ok(()) => true,
            Err(error) => {
                dropped += 1;
                first_error.get_or_insert(error);
                false
            }
        })
        .collect();
    if let Some(error) = first_error {
        tracing::warn!(?harness, kind, dropped, %error, "dropped usage evidence the usage contract rejects");
    }
    kept
}

impl UsageEvidenceGateway for NativeUsageEvidenceGateway {
    type Error = HarnessError;

    fn source_catalog(&self) -> UsageSourceCatalog {
        UsageSourceCatalog {
            harnesses: supported_harnesses()
                .iter()
                .copied()
                .map(|harness| {
                    let sources = self.sources(harness);
                    HarnessUsageCatalog {
                        harness,
                        support: if sources.is_empty() {
                            UsageSupport::Unsupported
                        } else {
                            UsageSupport::Supported
                        },
                        sources,
                    }
                })
                .collect(),
        }
    }

    fn observe(&self, scan: &UsageSourceScan) -> Result<UsageObservationBatch, Self::Error> {
        let harness = scan.source.key.harness;
        let unavailable = || {
            HarnessError::TargetUnavailable(format!("usage source {}", scan.source.key.source_id))
        };
        if !self.enabled_harnesses.contains(&harness) {
            return Err(unavailable());
        }
        let source = spec(harness)
            .usage
            .iter()
            .find(|source| source.source_id == scan.source.key.source_id.as_str())
            .ok_or_else(unavailable)?;
        match source.parser {
            UsageParser::Transcripts(format) => {
                observe_transcripts(format, scan, self.source_root(harness, source))
            }
            UsageParser::OpenCodeDatabase => Ok(observe_opencode(
                scan,
                self.source_root(harness, source),
                OpenCodeLimits::default(),
            )),
            UsageParser::AntigravityDatabase => Ok(observe_antigravity(
                scan,
                self.source_root(harness, source),
                AntigravityLimits::default(),
            )),
        }
    }
}

/// Reads a harness's SQLite session database below the source's watch root.
///
/// Each scan reads the rows changed since the last complete scan (from the history start when
/// the matchable Resources changed, as for transcripts). A scan that reaches its row bound
/// records where it stopped as its scan time, so the next scan resumes there; coverage is
/// `Partial` until a scan reads everything. A missing database (no `file_name` in the root) is
/// `SourceMissing`; one that cannot be read (locked, or an older layout without the expected
/// tables) is `SourceUnreadable` and is retried on the next scan.
///
/// `read` gets the data folder, the Resources to match and the time from which rows changed.
fn observe_database(
    scan: &UsageSourceScan,
    fallback_root: Option<PathBuf>,
    parser: UsageParser,
    file_name: &str,
    read: impl FnOnce(&Path, &[ActivityResource], Option<i64>) -> rusqlite::Result<DatabaseScan>,
) -> UsageObservationBatch {
    let observing_since_ms = observing_since_ms(scan);
    let root = scan
        .source
        .watch_roots
        .first()
        .cloned()
        .or(fallback_root)
        .filter(|root| root.join(file_name).is_file());
    let Some(root) = root else {
        return unavailable_batch(scan, observing_since_ms, UsageCoverageReason::SourceMissing);
    };
    let resources = activity_resources(&scan.resources, scan.source.key.harness, true);
    let bindings = StoredBindings::of(&resources);
    let covered = scan.checkpoint.as_ref().is_some_and(|checkpoint| {
        serde_json::from_str::<TranscriptUsageCursor>(&checkpoint.cursor)
            .is_ok_and(|cursor| bindings.covered_by(&cursor.bindings))
    });
    let last_scan_ms = scan
        .checkpoint
        .as_ref()
        .and_then(|checkpoint| checkpoint.last_scan_at_ms)
        .filter(|_| covered);
    let since_ms = scan.history_start_ms.max(last_scan_ms);
    let Ok(found) = read(&root, &resources, since_ms) else {
        return unavailable_batch(
            scan,
            observing_since_ms,
            UsageCoverageReason::SourceUnreadable,
        );
    };
    let (observations, sessions, offers) = batch_evidence(scan, &found.report);
    let coverage = if found.report.truncated {
        UsageSourceCoverage::Partial {
            available_since_ms: Some(observing_since_ms),
            covered_through_ms: last_scan_ms,
            reason: UsageCoverageReason::Bounded,
        }
    } else {
        UsageSourceCoverage::Complete {
            available_since_ms: Some(observing_since_ms),
            covered_through_ms: scan.observed_at_ms,
        }
    };
    let cursor = TranscriptUsageCursor {
        bindings,
        ..TranscriptUsageCursor::default()
    };
    UsageObservationBatch {
        source: scan.source.key.clone(),
        observations,
        sessions,
        offers,
        file_states: Vec::new(),
        checkpoint: UsageCheckpoint {
            source: scan.source.key.clone(),
            observer_version: parser.observer_version(),
            cursor: serde_json::to_string(&cursor).unwrap_or_else(|_| "{}".to_owned()),
            observing_since_ms,
            last_scan_at_ms: Some(found.resume_from_ms.unwrap_or(scan.observed_at_ms)),
            coverage,
        },
        resume_recommended: found.resume_from_ms.is_some(),
    }
}

fn observe_opencode(
    scan: &UsageSourceScan,
    fallback_root: Option<PathBuf>,
    limits: OpenCodeLimits,
) -> UsageObservationBatch {
    observe_database(
        scan,
        fallback_root,
        UsageParser::OpenCodeDatabase,
        OPENCODE_DATABASE_FILE,
        |root, resources, since_ms| {
            observe_opencode_database(
                &root.join(OPENCODE_DATABASE_FILE),
                resources,
                since_ms,
                limits,
            )
        },
    )
}

/// Reads an Antigravity CLI or App data folder's `conversation_summaries.db` and
/// `conversations/<id>.db` files. Conversations changed since the last scan are read again;
/// their steps count from the history start, so a step that finished after the last scan with
/// an earlier start time is still counted.
fn observe_antigravity(
    scan: &UsageSourceScan,
    fallback_root: Option<PathBuf>,
    limits: AntigravityLimits,
) -> UsageObservationBatch {
    observe_database(
        scan,
        fallback_root,
        UsageParser::AntigravityDatabase,
        ANTIGRAVITY_SUMMARIES_FILE,
        |root, resources, since_ms| {
            observe_antigravity_database(root, resources, since_ms, scan.history_start_ms, limits)
        },
    )
}

fn session_key(source_id: &UsageSourceId, relative_path: &str) -> String {
    crate::fingerprint::sha256(format!("{}\0{relative_path}", source_id.as_str()))
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct TranscriptUsageCursor {
    #[serde(default)]
    continuation: Option<ActivityContinuation>,
    #[serde(flatten)]
    bindings: StoredBindings,
    /// The history start this was written under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history_start_ms: Option<i64>,
}

/// More than this would make the cursor, written with every batch, too large to be worth it.
const MAX_STORED_MATCHES: usize = 4_096;

/// The Resources a source's history was read against.
#[derive(Debug, Default, Deserialize, Serialize)]
struct StoredBindings {
    /// The digest of all of them.
    #[serde(default, rename = "bindings")]
    digest: Option<String>,
    /// A short hash of each path and name that stands for one Resource, with that Resource.
    /// `None` past [`MAX_STORED_MATCHES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    matches: Option<BTreeSet<String>>,
}

impl StoredBindings {
    fn of(resources: &[ActivityResource]) -> Self {
        // A value two Resources share stands for neither, until one of them is gone.
        let mut stands_for = HashMap::<_, Option<&str>>::new();
        for resource in resources {
            let key = resource.resource_key.as_str();
            let paths = resource
                .native_paths
                .iter()
                .map(|path| path.to_string_lossy());
            let agents = resource
                .agent_names
                .iter()
                .map(|name| Cow::from(name.as_str()));
            let skills = resource
                .skill_names
                .iter()
                .map(|name| Cow::from(name.as_str()));
            for value in paths
                .map(|path| ("path", path))
                .chain(agents.map(|name| ("agent", name)))
                .chain(skills.map(|name| ("skill", name)))
            {
                stands_for
                    .entry(value)
                    .and_modify(|existing| {
                        if *existing != Some(key) {
                            *existing = None;
                        }
                    })
                    .or_insert(Some(key));
            }
        }
        let matches = (stands_for.len() <= MAX_STORED_MATCHES).then(|| {
            stands_for
                .iter()
                .filter_map(|((kind, value), key)| {
                    let mut hash =
                        crate::fingerprint::sha256(format!("{kind}\0{value}\0{}", (*key)?));
                    hash.truncate(12);
                    Some(hash)
                })
                .collect()
        });
        Self {
            digest: Some(bindings_digest(resources)),
            matches,
        }
    }

    /// Whether a history read against `earlier` holds nothing these could still find: something
    /// that only went away, such as a deleted Resource, needs no second reading.
    fn covered_by(&self, earlier: &Self) -> bool {
        self.digest == earlier.digest
            || self
                .matches
                .as_ref()
                .zip(earlier.matches.as_ref())
                .is_some_and(|(now, earlier)| now.is_subset(earlier))
    }
}

fn bindings_digest(resources: &[ActivityResource]) -> String {
    let mut resources = resources.iter().collect::<Vec<_>>();
    resources.sort_by(|left, right| left.resource_key.cmp(&right.resource_key));
    // NUL ends a value, and the control characters end a list: none can occur inside a key,
    // a path or a slug, so two different sets never serialize alike.
    let mut text = String::new();
    for resource in resources {
        text.push_str(&resource.resource_key);
        text.push('\0');
        for path in &resource.native_paths {
            text.push_str(&path.to_string_lossy());
            text.push('\0');
        }
        text.push('\u{1}');
        for name in &resource.agent_names {
            text.push_str(name);
            text.push('\0');
        }
        text.push('\u{2}');
        for name in &resource.skill_names {
            text.push_str(name);
            text.push('\0');
        }
        text.push('\u{3}');
    }
    crate::fingerprint::sha256(text)
}

fn usage_file_scan_state(
    source: &UsageSourceKey,
    file: &ActivityFileCursor,
    observed_at_ms: i64,
) -> Result<UsageFileScanState, HarnessError> {
    let relative_path = UsageChangedPath::try_new(file.relative_path.clone())
        .map_err(|_| HarnessError::UnsafeRelativePath(file.relative_path.clone()))?;
    Ok(UsageFileScanState {
        source: source.clone(),
        relative_path,
        offset: file.offset,
        device: file.device.unwrap_or_default(),
        inode: file.inode.unwrap_or_default(),
        last_scanned_at_ms: observed_at_ms,
    })
}

fn unavailable_batch(
    scan: &UsageSourceScan,
    observing_since_ms: i64,
    reason: UsageCoverageReason,
) -> UsageObservationBatch {
    UsageObservationBatch {
        source: scan.source.key.clone(),
        observations: Vec::new(),
        sessions: Vec::new(),
        offers: Vec::new(),
        file_states: Vec::new(),
        checkpoint: UsageCheckpoint {
            source: scan.source.key.clone(),
            // Kept, so a source that comes back is not taken for one read by older rules.
            observer_version: scan
                .checkpoint
                .as_ref()
                .map_or(1, |checkpoint| checkpoint.observer_version),
            cursor: "{}".to_owned(),
            observing_since_ms,
            last_scan_at_ms: scan
                .checkpoint
                .as_ref()
                .and_then(|checkpoint| checkpoint.last_scan_at_ms),
            coverage: UsageSourceCoverage::Unavailable { reason },
        },
        resume_recommended: false,
    }
}

/// The names a transcript may load `resource` by: its own, the one an earlier Kitling delivered
/// it under, and those of the folders it is in.
fn skill_names(
    resource: &engine::usage::UsageResourceBinding,
    former_name: Option<String>,
) -> Vec<String> {
    let folders = resource
        .native_sources
        .iter()
        .map(|source| source.logical_path.as_str())
        .chain(
            resource
                .installations
                .iter()
                .map(|installation| installation.artifact_root.as_str()),
        )
        .filter_map(|path| Some(Path::new(path).file_name()?.to_str()?.to_owned()));
    let mut names = std::iter::once(resource.slug.clone())
        .chain(former_name)
        .chain(folders)
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    names
}

fn activity_resources(
    resources: &[engine::usage::UsageResourceBinding],
    harness: HarnessId,
    names_resources: bool,
) -> Vec<ActivityResource> {
    let invokes_agents_by_name = names_resources;
    let slugs = resources
        .iter()
        .map(|resource| resource.slug.as_str())
        .collect::<std::collections::HashSet<_>>();
    resources
        .iter()
        .filter_map(|resource| {
            let former_name =
                Some(former_name(&resource.slug)).filter(|name| !slugs.contains(name.as_str()));
            let mut native_paths = resource
                .native_sources
                .iter()
                .flat_map(|source| {
                    let logical = PathBuf::from(&source.logical_path);
                    let real = PathBuf::from(&source.real_path);
                    [
                        logical.clone(),
                        logical.join(&resource.entrypoint_path),
                        real.clone(),
                        real.join(&resource.entrypoint_path),
                    ]
                })
                .collect::<Vec<_>>();
            if resource.kind == ResourceKind::Skill {
                native_paths.extend(resource.native_sources.iter().flat_map(|source| {
                    [
                        PathBuf::from(&source.logical_path).join("SKILL.md"),
                        PathBuf::from(&source.real_path).join("SKILL.md"),
                    ]
                }));
            }
            for installation in resource
                .installations
                .iter()
                .filter(|installation| installation.harness == harness)
            {
                native_paths.push(PathBuf::from(&installation.artifact_root));
                native_paths.extend(former_paths(
                    Path::new(&installation.artifact_root),
                    resource,
                    former_name.as_deref(),
                ));
                native_paths.extend(
                    installation
                        .files
                        .iter()
                        .map(|file| PathBuf::from(&file.absolute_path)),
                );
            }
            native_paths.sort_unstable();
            native_paths.dedup();
            let invokes_by_name = invokes_agents_by_name
                && resource.kind == ResourceKind::Agent
                && (resource
                    .native_sources
                    .iter()
                    .any(|source| source.harness == harness)
                    || resource
                        .installations
                        .iter()
                        .any(|installation| installation.harness == harness));
            let agent_names = if invokes_by_name {
                agent_names(resource, harness, former_name.clone())
            } else {
                Vec::new()
            };
            let skill_names = if names_resources && resource.kind == ResourceKind::Skill {
                skill_names(resource, former_name)
            } else {
                Vec::new()
            };
            (!native_paths.is_empty() || !agent_names.is_empty() || !skill_names.is_empty()).then(
                || ActivityResource {
                    resource_key: resource.resource_id.as_str().to_owned(),
                    native_paths,
                    agent_names,
                    skill_names,
                },
            )
        })
        .collect()
}

/// The name an earlier Kitling delivered an item of the person's own under outside Claude Code
/// (`kitling-deploy`): transcripts from then still name it.
fn former_name(slug: &str) -> String {
    format!("kitling-{slug}")
}

/// Where an earlier Kitling delivered `resource` instead of `artifact_root`: beside it under
/// [`former_name`], and in its plugin folder in Claude Code's skills folder.
fn former_paths(
    artifact_root: &Path,
    resource: &engine::usage::UsageResourceBinding,
    former_name: Option<&str>,
) -> Vec<PathBuf> {
    let is_skill = resource.kind == ResourceKind::Skill;
    let Some(folder) = artifact_root.parent() else {
        return Vec::new();
    };
    let extension = artifact_root
        .extension()
        .filter(|_| !is_skill)
        .and_then(|extension| extension.to_str());
    let named = |name: &str| {
        extension.map_or_else(
            || name.to_owned(),
            |extension| format!("{name}.{extension}"),
        )
    };
    let skills = match resource.kind {
        ResourceKind::Skill | ResourceKind::Command => Some(folder.to_path_buf()),
        ResourceKind::Agent => folder.parent().map(|config| config.join("skills")),
        ResourceKind::Instruction => None,
    };
    let plugin_kind = if resource.kind == ResourceKind::Agent {
        "agents"
    } else {
        "skills"
    };
    former_name
        .map(|name| folder.join(named(name)))
        .into_iter()
        .chain(skills.map(|skills| {
            skills
                .join("kitling")
                .join(plugin_kind)
                .join(named(&resource.slug))
        }))
        .flat_map(|path| {
            let entrypoint = is_skill.then(|| path.join("SKILL.md"));
            std::iter::once(path).chain(entrypoint)
        })
        .collect()
}

/// The names `harness` may invoke the agent `resource` by: its slug, the name it was delivered
/// under there, and the one an earlier Kitling delivered it under.
fn agent_names(
    resource: &engine::usage::UsageResourceBinding,
    harness: HarnessId,
    former_name: Option<String>,
) -> Vec<String> {
    let mut names = std::iter::once(resource.slug.clone())
        .chain(former_name)
        .chain(
            resource
                .installations
                .iter()
                .filter(|installation| installation.harness == harness)
                .filter_map(|installation| {
                    Some(
                        std::path::Path::new(&installation.artifact_root)
                            .file_stem()?
                            .to_str()?
                            .to_owned(),
                    )
                }),
        )
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_fixtures::TestResult;
    use domain::{
        identifiers::ResourceId,
        installation::{InstallationReceipt, InstallationStatus},
        resource::{ResourceKind, Scope},
    };
    use engine::usage::{UsageChangedPath, UsageResourceBinding};
    use std::{fs, path::PathBuf};
    use tempfile::TempDir;

    fn records_offered_skills(id: &str) -> bool {
        UsageParser::try_from(id.to_owned()).is_ok_and(UsageParser::records_offered_skills)
    }

    fn times_loads(id: &str) -> bool {
        UsageParser::try_from(id.to_owned()).is_ok_and(UsageParser::times_loads)
    }

    /// A gateway over every supported harness in a new home, `harness`'s usage source, and the
    /// folder that source watches.
    fn usage_source(
        harness: HarnessId,
    ) -> TestResult<(
        TempDir,
        NativeUsageEvidenceGateway,
        UsageSourceDescriptor,
        PathBuf,
    )> {
        let home = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(home.path()),
            supported_harnesses(),
        );
        let source = gateway
            .source_catalog()
            .sources()
            .find(|source| source.key.harness == harness)
            .cloned()
            .ok_or("missing usage source")?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing usage root")?;
        Ok((home, gateway, source, root))
    }

    /// A full scan of `source` from no checkpoint and no history start.
    fn full_scan(
        source: UsageSourceDescriptor,
        resources: Vec<UsageResourceBinding>,
        observed_at_ms: i64,
    ) -> UsageSourceScan {
        UsageSourceScan {
            source,
            resources,
            checkpoint: None,
            file_states: Vec::new(),
            history_start_ms: None,
            observed_at_ms,
            full_scan: true,
            changed_paths: Vec::new(),
        }
    }

    #[test]
    fn evidence_that_breaks_the_contract_is_dropped_alone() -> TestResult {
        use crate::activity::{
            ActivityDetectionMethod, ActivityEvent, ActivityOffer, ActivitySession,
        };
        use engine::insights::activity::ActivityConfidence;

        let (_home, _gateway, source, _root) = usage_source(HarnessId::Antigravity)?;
        let scan = full_scan(source, Vec::new(), 1_796_615_460_000);
        let event = |event_key: &str, observed_at_ms| ActivityEvent {
            resource_key: "skill:review".to_owned(),
            observed_at_ms,
            event_key: event_key.to_owned(),
            confidence: ActivityConfidence::Confirmed,
            detection_method: ActivityDetectionMethod::CursorReadToolPath,
        };
        let session = |relative_path: &str, started_at_ms| ActivitySession {
            relative_path: relative_path.to_owned(),
            started_at_ms,
        };
        let report = ActivityReport {
            events: vec![event("good", 1_796_615_440_000), event("bad", -1)],
            sessions: vec![
                session("conversation/good", 1_796_615_430_000),
                session("conversation/bad", -62_135_596_800_000),
            ],
            offers: vec![ActivityOffer {
                relative_path: "conversation/good".to_owned(),
                resource_key: "skill:review".to_owned(),
            }],
            files_scanned: 0,
            bytes_scanned: 0,
            truncated: false,
            continuation: None,
            file_cursors: Vec::new(),
        };

        let (observations, sessions, offers) = batch_evidence(&scan, &report);

        assert_eq!(
            observations
                .iter()
                .map(|observation| observation.event_key.as_str())
                .collect::<Vec<_>>(),
            ["good"]
        );
        assert_eq!(
            sessions
                .iter()
                .map(|session| session.started_at_ms)
                .collect::<Vec<_>>(),
            [1_796_615_430_000]
        );
        assert_eq!(offers.len(), 1);
        Ok(())
    }

    #[test]
    fn catalog_declares_every_harness_and_each_usage_source() -> TestResult {
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home("/tmp/home"),
            supported_harnesses(),
        );
        let catalog = gateway.source_catalog();
        assert_eq!(catalog.harnesses.len(), supported_harnesses().len());
        catalog.validate()?;
        let mut sources = catalog
            .sources()
            .map(|source| (source.key.harness, source.watch_roots.clone()))
            .collect::<Vec<_>>();
        sources.sort_by_key(|(harness, _)| *harness);
        assert_eq!(
            sources,
            vec![
                (
                    HarnessId::ClaudeCode,
                    vec![PathBuf::from("/tmp/home/.claude/projects")]
                ),
                (
                    HarnessId::Codex,
                    vec![PathBuf::from("/tmp/home/.codex/sessions")]
                ),
                (
                    HarnessId::Cursor,
                    vec![PathBuf::from("/tmp/home/.cursor/projects")]
                ),
                (
                    HarnessId::OpenCode,
                    vec![PathBuf::from("/tmp/home/.local/share/opencode")]
                ),
                (
                    HarnessId::Pi,
                    vec![PathBuf::from("/tmp/home/.pi/agent/sessions")]
                ),
                (
                    HarnessId::Antigravity,
                    vec![PathBuf::from("/tmp/home/.gemini/antigravity-cli")]
                ),
                (
                    HarnessId::Antigravity,
                    vec![PathBuf::from("/tmp/home/.gemini/antigravity")]
                ),
                (
                    HarnessId::Omp,
                    vec![PathBuf::from("/tmp/home/.omp/agent/sessions")]
                ),
            ]
        );
        Ok(())
    }

    #[test]
    fn opencode_database_reports_skill_calls_and_sessions() -> TestResult {
        let (_home, gateway, source, root) = usage_source(HarnessId::OpenCode)?;
        let mut review = agent_binding("review", HarnessId::OpenCode);
        review.kind = ResourceKind::Skill;
        let directory = review.installations[0].artifact_root.clone();

        let missing = gateway.observe(&full_scan(source.clone(), vec![review.clone()], 9_000))?;
        assert!(matches!(
            missing.checkpoint.coverage,
            UsageSourceCoverage::Unavailable {
                reason: UsageCoverageReason::SourceMissing,
                ..
            }
        ));

        fs::create_dir_all(&root)?;
        let database = rusqlite::Connection::open(root.join("opencode.db"))?;
        database.execute_batch("CREATE TABLE session (id TEXT);")?;
        let old_layout =
            gateway.observe(&full_scan(source.clone(), vec![review.clone()], 9_000))?;
        assert!(matches!(
            old_layout.checkpoint.coverage,
            UsageSourceCoverage::Unavailable {
                reason: UsageCoverageReason::SourceUnreadable,
                ..
            }
        ));

        database.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT,
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT,
                 seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
             CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER,
                 type TEXT, call_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
             INSERT INTO session_v2 VALUES ('s1', NULL, 1000, 1000), ('s2', 's1', 1100, 1100);",
        )?;
        database.execute(
            "INSERT INTO session_part VALUES ('m1', 's1', 0, 'tool', 'c1', 2000, 2500, ?1)",
            [serde_json::json!({
                "type": "tool", "name": "skill",
                "state": {"status": "completed", "input": {"id": "review"},
                          "metadata": {"directory": directory}}
            })
            .to_string()],
        )?;
        let batch = gateway.observe(&full_scan(source, vec![review], 9_000))?;

        let [observation] = batch.observations.as_slice() else {
            return Err(format!("one load expected, got {:?}", batch.observations).into());
        };
        assert_eq!(observation.harness, HarnessId::OpenCode);
        assert_eq!(observation.observed_at_ms, 2_000);
        assert_eq!(observation.detection_method, "opencode-skill-tool-v1");
        assert_eq!(batch.sessions.len(), 1);
        assert!(batch.offers.is_empty());
        assert!(matches!(
            batch.checkpoint.coverage,
            UsageSourceCoverage::Complete { .. }
        ));
        batch.validate()?;
        Ok(())
    }

    #[test]
    fn an_opencode_history_over_the_session_limit_is_read_in_pages() -> TestResult {
        use engine::insights::activity::MAX_SESSION_OBSERVATIONS_PER_SCAN;
        let (_home, gateway, source, root) = usage_source(HarnessId::OpenCode)?;
        fs::create_dir_all(&root)?;
        let database = rusqlite::Connection::open(root.join(OPENCODE_DATABASE_FILE))?;
        database.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT,
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT,
                 seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
             CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER,
                 type TEXT, call_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);",
        )?;
        let total = MAX_SESSION_OBSERVATIONS_PER_SCAN + 1;
        database.execute(
            "WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM numbers WHERE n < ?1)
             INSERT INTO session_v2 SELECT 's' || n, NULL, n, n FROM numbers",
            [i64::try_from(total)?],
        )?;

        let mut scan = full_scan(source, Vec::new(), 9_000);
        let first = gateway.observe(&scan)?;
        first.validate()?;
        assert_eq!(first.sessions.len(), MAX_SESSION_OBSERVATIONS_PER_SCAN);
        assert!(first.resume_recommended);

        scan.checkpoint = Some(first.checkpoint);
        let rest = gateway.observe(&scan)?;
        rest.validate()?;
        assert!(!rest.resume_recommended);
        assert!(matches!(
            rest.checkpoint.coverage,
            UsageSourceCoverage::Complete { .. }
        ));
        let read = first
            .sessions
            .iter()
            .chain(&rest.sessions)
            .map(|session| &session.session_key)
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(read.len(), total);
        Ok(())
    }

    #[test]
    fn a_locked_opencode_database_is_unreadable_until_it_is_released() -> TestResult {
        let (_home, _gateway, source, root) = usage_source(HarnessId::OpenCode)?;
        fs::create_dir_all(&root)?;
        let opencode = rusqlite::Connection::open(root.join(OPENCODE_DATABASE_FILE))?;
        opencode.execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT,
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
             CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT,
                 seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
             CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER,
                 type TEXT, call_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
             BEGIN EXCLUSIVE;",
        )?;
        let scan = full_scan(source, Vec::new(), 9_000);
        let observe = || {
            observe_opencode(
                &scan,
                None,
                OpenCodeLimits {
                    busy_timeout: std::time::Duration::ZERO,
                    ..OpenCodeLimits::default()
                },
            )
            .checkpoint
            .coverage
        };
        assert_eq!(
            observe(),
            UsageSourceCoverage::Unavailable {
                reason: UsageCoverageReason::SourceUnreadable
            }
        );
        opencode.execute_batch("COMMIT;")?;
        let released = observe();
        assert!(
            matches!(released, UsageSourceCoverage::Complete { .. }),
            "{released:?}"
        );
        Ok(())
    }

    #[test]
    fn transcript_sources_report_loads_as_their_harness() -> TestResult {
        use engine::insights::activity::ActivityConfidence;
        let skill_file = "/tmp/skills/review/SKILL.md";
        for (harness, transcript, records, method, confidence, dated_ms) in [
            (
                HarnessId::Pi,
                "--Users-me-project--/2026-11-20T10-00-00-000Z_0001.jsonl",
                vec![
                    serde_json::json!({
                        "type": "session", "version": 3, "id": "0001",
                        "timestamp": "2026-11-20T10:00:00.000Z", "cwd": "/Users/me/project"
                    }),
                    serde_json::json!({
                        "type": "message", "id": "a1b2c3d4", "parentId": null,
                        "timestamp": "2026-11-20T10:01:00.000Z",
                        "message": {"role": "user", "content": [{"type": "text", "text": format!(
                            "<skill name=\"review\" location=\"{skill_file}\">\nBody\n</skill>"
                        )}]}
                    }),
                ],
                "pi-skill-block-v1",
                ActivityConfidence::Confirmed,
                Some(1_795_168_860_000),
            ),
            (
                HarnessId::Cursor,
                "Users-me-project/agent-transcripts/chat/chat.jsonl",
                vec![serde_json::json!({
                    "role": "assistant",
                    "message": {"content": [
                        {"type": "tool_use", "name": "Read", "input": {"path": skill_file}}
                    ]}
                })],
                "cursor-read-tool-path-v1",
                ActivityConfidence::Inferred,
                // Dated by its file.
                None,
            ),
        ] {
            let (_home, gateway, source, root) = usage_source(harness)?;
            // A Skill is a folder; its receipt lists the SKILL.md the harness reads.
            let mut review = agent_binding("review", harness);
            review.kind = ResourceKind::Skill;
            let installation = &mut review.installations[0];
            "/tmp/skills/review".clone_into(&mut installation.artifact_root);
            installation.files = vec![domain::installation::ReceiptFile {
                relative_path: "SKILL.md".to_owned(),
                absolute_path: skill_file.to_owned(),
                digest: "digest".to_owned(),
                executable: false,
            }];
            let transcript = root.join(transcript);
            fs::create_dir_all(transcript.parent().ok_or("missing transcript parent")?)?;
            fs::write(
                &transcript,
                records
                    .iter()
                    .map(|record| record.to_string() + "\n")
                    .collect::<String>(),
            )?;

            let batch = gateway.observe(&full_scan(source, vec![review], 1_795_168_900_000))?;

            let [observation] = batch.observations.as_slice() else {
                return Err(format!("{harness:?}: one load, got {:?}", batch.observations).into());
            };
            assert_eq!(
                (
                    observation.harness,
                    observation.detection_method.as_str(),
                    observation.confidence
                ),
                (harness, method, confidence)
            );
            if let Some(dated_ms) = dated_ms {
                assert_eq!(observation.observed_at_ms, dated_ms, "{harness:?}");
            }
            assert_eq!(batch.sessions.len(), 1, "{harness:?}");
            assert!(batch.offers.is_empty(), "{harness:?}");
            batch.validate()?;
        }
        Ok(())
    }

    /// Cursor dates a load by its file, and only Claude Code and Codex list the Skills a session
    /// offered.
    #[test]
    fn parsers_say_whether_they_time_loads_and_record_offers() {
        for (parser, times, offers) in [
            (CLAUDE_CODE_PROJECTS_JSONL_PARSER, true, true),
            (CODEX_ROLLOUT_JSONL_PARSER, true, true),
            (CURSOR_AGENT_TRANSCRIPTS_JSONL_PARSER, false, false),
            (OPENCODE_SQLITE_PARSER, true, false),
            (PI_SESSIONS_JSONL_PARSER, true, false),
            ("unknown-parser", false, false),
        ] {
            assert_eq!(
                (times_loads(parser), records_offered_skills(parser)),
                (times, offers),
                "{parser}"
            );
        }
    }

    #[test]
    fn filtered_catalog_remains_complete_and_exposes_only_enabled_sources() -> TestResult {
        let environment = HarnessEnvironment::for_home("/tmp/home");
        let disabled = NativeUsageEvidenceGateway::for_harnesses(environment.clone(), []);
        let disabled_catalog = disabled.source_catalog();
        assert_eq!(
            disabled_catalog.harnesses.len(),
            supported_harnesses().len()
        );
        disabled_catalog.validate()?;
        assert_eq!(disabled_catalog.sources().count(), 0);

        let codex = NativeUsageEvidenceGateway::for_harnesses(
            environment,
            [HarnessId::Codex, HarnessId::Codex],
        );
        let codex_catalog = codex.source_catalog();
        assert_eq!(codex_catalog.harnesses.len(), supported_harnesses().len());
        codex_catalog.validate()?;
        assert_eq!(codex_catalog.sources().count(), 1);
        assert_eq!(
            codex_catalog
                .sources()
                .next()
                .map(|source| source.key.harness),
            Some(HarnessId::Codex)
        );
        Ok(())
    }

    #[test]
    fn localized_scan_without_complete_baseline_remains_partial_and_resumable() -> TestResult {
        let (_home, gateway, source, root) = usage_source(HarnessId::Codex)?;
        let relative_path = PathBuf::from("2026/08/22/rollout.jsonl");
        fs::create_dir_all(root.join(relative_path.parent().ok_or("missing rollout parent")?))?;
        fs::write(root.join(&relative_path), b"")?;

        let scan = UsageSourceScan {
            history_start_ms: Some(100),
            full_scan: false,
            changed_paths: vec![UsageChangedPath::try_new(relative_path)?],
            ..full_scan(source, Vec::new(), 2_000)
        };
        let batch = gateway.observe(&scan)?;

        assert!(batch.resume_recommended);
        assert_eq!(batch.checkpoint.last_scan_at_ms, None);
        assert_eq!(
            batch.checkpoint.coverage,
            UsageSourceCoverage::Partial {
                available_since_ms: Some(100),
                covered_through_ms: None,
                reason: UsageCoverageReason::Bounded,
            }
        );
        Ok(())
    }

    #[test]
    fn localized_scan_preserves_a_complete_baseline() -> TestResult {
        let (_home, gateway, source, root) = usage_source(HarnessId::Codex)?;
        let relative_path = PathBuf::from("2026/08/22/rollout.jsonl");
        fs::create_dir_all(root.join(relative_path.parent().ok_or("missing rollout parent")?))?;
        fs::write(root.join(&relative_path), b"")?;
        let checkpoint = UsageCheckpoint {
            source: source.key.clone(),
            observer_version: 2,
            cursor: "{}".to_owned(),
            observing_since_ms: 100,
            last_scan_at_ms: Some(1_000),
            coverage: UsageSourceCoverage::Complete {
                available_since_ms: Some(100),
                covered_through_ms: 1_000,
            },
        };

        let scan = UsageSourceScan {
            checkpoint: Some(checkpoint.clone()),
            history_start_ms: Some(100),
            full_scan: false,
            changed_paths: vec![UsageChangedPath::try_new(relative_path)?],
            ..full_scan(source, Vec::new(), 2_000)
        };
        let batch = gateway.observe(&scan)?;

        assert!(!batch.resume_recommended);
        assert_eq!(batch.checkpoint.last_scan_at_ms, Some(1_000));
        assert_eq!(batch.checkpoint.coverage, checkpoint.coverage);
        Ok(())
    }

    #[test]
    fn older_claude_rules_read_the_history_again() -> TestResult {
        let (_home, gateway, source, root) = usage_source(HarnessId::ClaudeCode)?;
        let session = root.join("-Users-me-project/5b19752c.jsonl");
        fs::create_dir_all(session.parent().ok_or("missing project folder")?)?;
        fs::write(
            &session,
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "user", "uuid": "u-1", "timestamp": "2026-11-20T10:00:00Z",
                    "message": {"role": "user", "content": "hello"}
                })
            ),
        )?;
        let scan = |observer_version| UsageSourceScan {
            checkpoint: Some(UsageCheckpoint {
                source: source.key.clone(),
                observer_version,
                cursor: "{}".to_owned(),
                observing_since_ms: 0,
                // Read through long after the session, so current rules read nothing again.
                last_scan_at_ms: Some(4_000_000_000_000),
                coverage: UsageSourceCoverage::Complete {
                    available_since_ms: Some(0),
                    covered_through_ms: 4_000_000_000_000,
                },
            }),
            full_scan: false,
            ..full_scan(source.clone(), Vec::new(), 4_000_000_001_000)
        };
        let current = TranscriptFormat::ClaudeCodeProjects.observer_version();
        assert!(gateway.observe(&scan(current))?.sessions.is_empty());
        let batch = gateway.observe(&scan(current - 1))?;
        assert_eq!(batch.sessions.len(), 1);
        assert_eq!(batch.checkpoint.observer_version, current);
        Ok(())
    }

    #[test]
    fn a_folder_over_the_directory_limit_is_read_completely_once() -> TestResult {
        let (_home, gateway, source, root) = usage_source(HarnessId::ClaudeCode)?;
        let project = root.join("project");
        // Read before the session, whose path is the least.
        for index in 0..=crate::activity::DEFAULT_ACTIVITY_MAX_DIRECTORY_ENTRIES {
            fs::create_dir_all(project.join(format!("folder-{index}")))?;
        }
        let record = |uuid: &str| {
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "user", "uuid": uuid, "timestamp": "2026-11-20T10:00:00Z",
                    "message": {"role": "user", "content": "hello"}
                })
            )
        };
        let session = project.join("a.jsonl");
        fs::write(&session, record("u-1"))?;

        let mut scan = full_scan(source, Vec::new(), 4_000_000_000_000);
        let mut sessions = 0;
        for _ in 0..3 {
            let batch = gateway.observe(&scan)?;
            sessions += batch.sessions.len();
            scan.full_scan = false;
            scan.checkpoint = Some(batch.checkpoint);
            scan.file_states = batch.file_states;
            if !batch.resume_recommended {
                break;
            }
        }
        assert_eq!(sessions, 1);
        let coverage = scan
            .checkpoint
            .as_ref()
            .map(|checkpoint| checkpoint.coverage.clone());
        assert!(
            matches!(coverage, Some(UsageSourceCoverage::Complete { .. })),
            "{coverage:?}"
        );

        fs::write(&session, record("u-1") + &record("u-2"))?;
        scan.changed_paths = vec![UsageChangedPath::try_new("project/a.jsonl")?];
        let appended = gateway.observe(&scan)?;
        assert!(!appended.resume_recommended);
        assert_eq!(Some(appended.checkpoint.coverage), coverage);
        Ok(())
    }

    #[test]
    fn serialized_cursor_stays_bounded_after_many_files() -> TestResult {
        let (_home, gateway, source, root) = usage_source(HarnessId::Codex)?;
        for index in 0..130 {
            let relative_path = PathBuf::from(format!("2026/08/22/rollout-{index:03}.jsonl"));
            let path = root.join(&relative_path);
            fs::create_dir_all(path.parent().ok_or("missing rollout parent")?)?;
            fs::write(path, b"")?;
        }

        let mut checkpoint = None;
        for page in 0..10 {
            let batch = gateway.observe(&UsageSourceScan {
                checkpoint: checkpoint.clone(),
                history_start_ms: Some(100),
                full_scan: page == 0,
                ..full_scan(source.clone(), Vec::new(), 2_000)
            })?;
            assert!(batch.checkpoint.cursor.len() < 512);
            assert!(!batch.checkpoint.cursor.contains("files"));
            let continuation =
                serde_json::from_str::<TranscriptUsageCursor>(&batch.checkpoint.cursor)?
                    .continuation;
            checkpoint = Some(batch.checkpoint);
            if continuation.is_none() {
                break;
            }
        }
        assert!(matches!(
            checkpoint.map(|checkpoint| checkpoint.coverage),
            Some(UsageSourceCoverage::Complete { .. })
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn changed_file_scan_replays_from_zero_without_persisted_file_cursor() -> TestResult {
        use std::os::unix::fs::MetadataExt;

        let (home, gateway, source, root) = usage_source(HarnessId::Codex)?;
        let relative_path = PathBuf::from("2026/08/22/rollout.jsonl");
        let path = root.join(&relative_path);
        fs::create_dir_all(path.parent().ok_or("missing rollout parent")?)?;
        let skill_path = home.path().join("skill/SKILL.md");
        let content = format!(
            "{}\n",
            serde_json::json!({
                "type": "response_item",
                "timestamp": "2026-08-22T01:00:00Z",
                "payload": {
                    "type": "custom_tool_call",
                    "name": "exec",
                    "status": "completed",
                    "call_id": "call-1",
                    "input": format!("cat {}", skill_path.display())
                }
            })
        );
        let content_len = content.len();
        fs::write(&path, &content)?;
        let metadata = fs::metadata(&path)?;
        let legacy_cursor = serde_json::json!({
            "continuation": null,
            "files": [{
                "relative_path": relative_path,
                "offset": content_len,
                "device": metadata.dev(),
                "inode": metadata.ino()
            }]
        });

        let source_key = source.key.clone();
        let batch = gateway.observe(&UsageSourceScan {
            resources: vec![UsageResourceBinding {
                resource_id: crate::test_id::<ResourceId>("skill"),
                name: "Skill".to_owned(),
                slug: "skill".to_owned(),
                entrypoint_path: "SKILL.md".to_owned(),
                kind: ResourceKind::Skill,
                native_sources: Vec::new(),
                installations: vec![InstallationReceipt {
                    id: crate::test_id("installation"),
                    resource_id: crate::test_id("skill"),
                    target_id: crate::test_id("codex"),
                    harness: HarnessId::Codex,
                    scope: Scope::User,
                    target_label: "Codex".to_owned(),
                    absolute_path: skill_path.display().to_string(),
                    artifact_root: skill_path.display().to_string(),
                    digest: "digest".to_owned(),
                    files: Vec::new(),
                    installed_at: "2026-08-22T00:00:00Z".to_owned(),
                    status: InstallationStatus::InSync,
                    shared_skill_harnesses: Vec::new(),
                    linked_alias: None,
                }],
            }],
            checkpoint: Some(UsageCheckpoint {
                source: source_key,
                observer_version: 2,
                cursor: legacy_cursor.to_string(),
                observing_since_ms: 100,
                last_scan_at_ms: Some(1_000),
                coverage: UsageSourceCoverage::Complete {
                    available_since_ms: Some(100),
                    covered_through_ms: 1_000,
                },
            }),
            history_start_ms: Some(100),
            full_scan: false,
            changed_paths: vec![UsageChangedPath::try_new(relative_path)?],
            ..full_scan(source, Vec::new(), 2_000)
        })?;

        assert_eq!(batch.observations.len(), 1);
        let cursor = serde_json::from_str::<serde_json::Value>(&batch.checkpoint.cursor)?;
        assert_eq!(cursor.get("continuation"), Some(&serde_json::Value::Null));
        assert_eq!(cursor.get("files"), None);
        Ok(())
    }

    fn agent_binding(slug: &str, harness: HarnessId) -> UsageResourceBinding {
        UsageResourceBinding {
            resource_id: crate::test_id::<ResourceId>(slug),
            name: slug.to_owned(),
            slug: slug.to_owned(),
            entrypoint_path: format!("{slug}.md"),
            kind: ResourceKind::Agent,
            native_sources: Vec::new(),
            installations: vec![InstallationReceipt {
                id: crate::test_id(format!("{slug}-installation")),
                resource_id: crate::test_id(slug),
                target_id: crate::test_id("target"),
                harness,
                scope: Scope::User,
                target_label: "Target".to_owned(),
                absolute_path: format!("/tmp/agents/{slug}.md"),
                artifact_root: format!("/tmp/agents/{slug}.md"),
                digest: "digest".to_owned(),
                files: Vec::new(),
                installed_at: "2026-09-28T00:00:00Z".to_owned(),
                status: InstallationStatus::InSync,
                shared_skill_harnesses: Vec::new(),
                linked_alias: None,
            }],
        }
    }

    #[test]
    fn claude_code_source_observes_agents_delivered_to_claude_code() -> TestResult {
        let (_home, gateway, source, root) = usage_source(HarnessId::ClaudeCode)?;
        let session = root.join("-Users-me-project/session.jsonl");
        fs::create_dir_all(session.parent().ok_or("missing session parent")?)?;
        let calls = ["reviewer", "codex-only"]
            .iter()
            .enumerate()
            .map(|(index, agent)| {
                serde_json::json!({
                    "type": "assistant",
                    "uuid": format!("m-{index}"),
                    "timestamp": "2026-09-28T10:00:00Z",
                    "message": {"content": [{
                        "type": "tool_use",
                        "id": format!("toolu_{index}"),
                        "name": "Agent",
                        "input": {"subagent_type": agent}
                    }]}
                })
                .to_string()
                    + "\n"
            })
            .collect::<String>();
        fs::write(&session, calls)?;

        let batch = gateway.observe(&full_scan(
            source,
            vec![
                agent_binding("reviewer", HarnessId::ClaudeCode),
                agent_binding("codex-only", HarnessId::Codex),
            ],
            2_000,
        ))?;

        assert_eq!(batch.observations.len(), 1);
        let observation = &batch.observations[0];
        assert_eq!(
            observation.resource_id,
            crate::test_id::<ResourceId>("reviewer")
        );
        assert_eq!(observation.harness, HarnessId::ClaudeCode);
        assert_eq!(
            observation.detection_method,
            "claude-agent-subagent-type-v1"
        );
        assert!(matches!(
            batch.checkpoint.coverage,
            UsageSourceCoverage::Complete { .. }
        ));
        // The session is reported once, keyed by a digest that holds no path.
        assert_eq!(batch.sessions.len(), 1);
        let session = &batch.sessions[0];
        assert_eq!(
            session.session_key,
            crate::fingerprint::sha256(format!(
                "{CLAUDE_CODE_USAGE_SOURCE_ID}\0-Users-me-project/session.jsonl"
            ))
        );
        assert!(!session.session_key.contains("session"));
        assert_eq!(session.harness, HarnessId::ClaudeCode);
        batch.validate()?;
        Ok(())
    }

    #[test]
    fn claude_code_skill_listings_become_offers_of_the_session() -> TestResult {
        let (_home, gateway, source, root) = usage_source(HarnessId::ClaudeCode)?;
        let session = root.join("-Users-me-project/session.jsonl");
        fs::create_dir_all(session.parent().ok_or("missing session parent")?)?;
        fs::write(
            &session,
            serde_json::json!({
                "type": "attachment",
                "uuid": "listing",
                "timestamp": "2026-11-20T10:00:00Z",
                "attachment": {
                    "type": "skill_listing",
                    "isInitial": true,
                    "names": ["kitling:review", "unknown"],
                    "digests": ["0123456789abcdef", "fedcba9876543210"]
                }
            })
            .to_string()
                + "\n",
        )?;
        let mut review = agent_binding("review", HarnessId::ClaudeCode);
        review.kind = ResourceKind::Skill;
        let batch = gateway.observe(&full_scan(source, vec![review], 2_000))?;

        let [offer] = batch.offers.as_slice() else {
            return Err(format!("one offer expected, got {:?}", batch.offers).into());
        };
        assert_eq!(offer.resource_id, crate::test_id::<ResourceId>("review"));
        assert_eq!(
            offer.session_key,
            crate::fingerprint::sha256(format!(
                "{CLAUDE_CODE_USAGE_SOURCE_ID}\0-Users-me-project/session.jsonl"
            ))
        );
        assert_eq!(batch.sessions[0].session_key, offer.session_key);
        assert!(batch.observations.is_empty());
        batch.validate()?;
        Ok(())
    }

    /// `binding` delivered to `harness` at `artifact_root`, the only place it was delivered.
    fn delivered_at(
        mut binding: UsageResourceBinding,
        harness: HarnessId,
        artifact_root: &str,
    ) -> UsageResourceBinding {
        for installation in &mut binding.installations {
            installation.harness = harness;
            installation.absolute_path = artifact_root.to_owned();
            installation.artifact_root = artifact_root.to_owned();
        }
        binding
    }

    #[test]
    fn former_prefixed_names_count_for_the_library_item_unless_another_item_has_them() {
        let skill = |slug: &str| {
            let mut binding = agent_binding(slug, HarnessId::Codex);
            binding.kind = ResourceKind::Skill;
            delivered_at(
                binding,
                HarnessId::Codex,
                &format!("/home/.agents/skills/{slug}"),
            )
        };
        let agent = delivered_at(
            agent_binding("reviewer", HarnessId::Codex),
            HarnessId::Codex,
            "/home/.codex/agents/reviewer.toml",
        );
        let resources = activity_resources(
            &[
                skill("deploy"),
                skill("notes"),
                skill("kitling-notes"),
                agent,
            ],
            HarnessId::Codex,
            true,
        );
        let deploy = &resources[0];
        assert_eq!(deploy.skill_names, ["deploy", "kitling-deploy"]);
        assert!(
            deploy.native_paths.contains(&PathBuf::from(
                "/home/.agents/skills/kitling-deploy/SKILL.md"
            )),
            "Codex reads skills by path: {:?}",
            deploy.native_paths
        );
        assert_eq!(
            resources[1].skill_names,
            ["notes"],
            "kitling-notes is another item's own name"
        );
        assert_eq!(
            resources[2].skill_names,
            ["kitling-kitling-notes", "kitling-notes"]
        );
        assert_eq!(resources[3].agent_names, ["kitling-reviewer", "reviewer"]);
        assert!(
            resources[3]
                .native_paths
                .contains(&PathBuf::from("/home/.codex/agents/kitling-reviewer.toml"))
        );
    }

    #[test]
    fn old_claude_code_transcripts_naming_kitlings_plugin_count_for_the_library_item() -> TestResult
    {
        let (_home, gateway, source, root) = usage_source(HarnessId::ClaudeCode)?;
        let session = root.join("-Users-me-project/session.jsonl");
        fs::create_dir_all(session.parent().ok_or("missing session parent")?)?;
        let records = [
            serde_json::json!({
                "type": "attachment",
                "uuid": "listing",
                "timestamp": "2026-11-20T10:00:00Z",
                "attachment": {
                    "type": "skill_listing",
                    "isInitial": true,
                    "names": ["kitling:deploy"],
                    "digests": ["0123456789abcdef"]
                }
            }),
            serde_json::json!({
                "type": "assistant",
                "uuid": "m-0",
                "timestamp": "2026-11-20T10:00:01Z",
                "message": {"content": [{
                    "type": "tool_use",
                    "id": "toolu_0",
                    "name": "Agent",
                    "input": {"subagent_type": "kitling:reviewer"}
                }]}
            }),
        ];
        fs::write(
            &session,
            records
                .iter()
                .map(|record| record.to_string() + "\n")
                .collect::<String>(),
        )?;
        let mut deploy = agent_binding("deploy", HarnessId::ClaudeCode);
        deploy.kind = ResourceKind::Skill;
        let deploy = delivered_at(deploy, HarnessId::ClaudeCode, "/home/.claude/skills/deploy");
        let reviewer = delivered_at(
            agent_binding("reviewer", HarnessId::ClaudeCode),
            HarnessId::ClaudeCode,
            "/home/.claude/agents/reviewer.md",
        );
        let batch = gateway.observe(&full_scan(source, vec![deploy, reviewer], 2_000))?;

        let [offer] = batch.offers.as_slice() else {
            return Err(format!("one offer expected, got {:?}", batch.offers).into());
        };
        assert_eq!(offer.resource_id, crate::test_id::<ResourceId>("deploy"));
        let [observation] = batch.observations.as_slice() else {
            return Err(format!("one use expected, got {:?}", batch.observations).into());
        };
        assert_eq!(
            observation.resource_id,
            crate::test_id::<ResourceId>("reviewer")
        );
        batch.validate()?;
        Ok(())
    }

    #[test]
    fn a_resource_added_after_the_first_scan_gets_its_earlier_loads() -> TestResult {
        // 2026-10-01T00:00:00Z, after the session below.
        const FIRST_SCAN_MS: i64 = 1_790_812_800_000;
        let (_home, gateway, source, root) = usage_source(HarnessId::ClaudeCode)?;
        let session = root.join("-Users-me-project/session.jsonl");
        fs::create_dir_all(session.parent().ok_or("missing session parent")?)?;
        let call = serde_json::json!({
            "type": "assistant",
            "uuid": "m-0",
            "timestamp": "2026-09-28T10:00:00Z",
            "message": {"content": [{
                "type": "tool_use",
                "id": "toolu_0",
                "name": "Agent",
                "input": {"subagent_type": "reviewer"}
            }]}
        });
        fs::write(&session, format!("{call}\n"))?;
        let scan = |resources: Vec<UsageResourceBinding>,
                    previous: Option<&UsageObservationBatch>,
                    observed_at_ms: i64| {
            gateway.observe(&UsageSourceScan {
                checkpoint: previous.map(|batch| batch.checkpoint.clone()),
                file_states: previous.map_or_default(|batch| batch.file_states.clone()),
                full_scan: previous.is_none(),
                ..full_scan(source.clone(), resources, observed_at_ms)
            })
        };

        let before_adoption = scan(Vec::new(), None, FIRST_SCAN_MS)?;
        assert!(before_adoption.observations.is_empty());
        assert_eq!(before_adoption.sessions.len(), 1);
        assert!(matches!(
            before_adoption.checkpoint.coverage,
            UsageSourceCoverage::Complete { .. }
        ));

        let reviewer = || vec![agent_binding("reviewer", HarnessId::ClaudeCode)];
        let after_adoption = scan(reviewer(), Some(&before_adoption), FIRST_SCAN_MS + 60_000)?;
        assert_eq!(
            after_adoption
                .observations
                .iter()
                .map(|observation| observation.resource_id.as_str())
                .collect::<Vec<_>>(),
            ["reviewer"],
            "the load from before the Resource was known"
        );
        assert!(matches!(
            after_adoption.checkpoint.coverage,
            UsageSourceCoverage::Complete { .. }
        ));
        assert!(after_adoption.validate().is_ok());

        let unchanged = scan(reviewer(), Some(&after_adoption), FIRST_SCAN_MS + 120_000)?;
        assert!(
            unchanged.observations.is_empty(),
            "the same Resources do not read the history again"
        );
        assert_eq!(
            unchanged.checkpoint.cursor,
            after_adoption.checkpoint.cursor
        );
        Ok(())
    }

    #[test]
    fn every_page_of_a_rematch_reads_its_files_from_the_start() -> TestResult {
        let (_home, gateway, source, root) = usage_source(HarnessId::ClaudeCode)?;
        let project = root.join("project");
        fs::create_dir_all(&project)?;
        let total = crate::activity::DEFAULT_ACTIVITY_MAX_FILES + 1;
        for index in 0..total {
            let call = serde_json::json!({
                "type": "assistant", "uuid": format!("m-{index}"),
                "timestamp": "2026-09-28T10:00:00Z",
                "message": {"content": [{
                    "type": "tool_use", "id": format!("toolu_{index}"), "name": "Agent",
                    "input": {"subagent_type": "reviewer"}
                }]}
            });
            fs::write(
                project.join(format!("{index:03}.jsonl")),
                format!("{call}\n"),
            )?;
        }
        let mut file_states = std::collections::BTreeMap::new();
        let mut scan = full_scan(source, Vec::new(), 4_000_000_000_000);
        let mut read_history = |resources: Vec<UsageResourceBinding>| -> TestResult<usize> {
            scan.resources = resources;
            let mut loads = 0;
            for _ in 0..5 {
                let batch = gateway.observe(&scan)?;
                loads += batch.observations.len();
                for state in batch.file_states {
                    file_states.insert(state.relative_path.as_path().to_path_buf(), state);
                }
                scan.file_states = file_states.values().cloned().collect();
                scan.checkpoint = Some(batch.checkpoint);
                scan.full_scan = false;
                if !batch.resume_recommended {
                    return Ok(loads);
                }
            }
            Err("the history was never read completely".into())
        };

        assert_eq!(read_history(Vec::new())?, 0);
        let reviewer = agent_binding("reviewer", HarnessId::ClaudeCode);
        assert_eq!(read_history(vec![reviewer])?, total);
        Ok(())
    }

    #[test]
    fn a_resource_that_goes_away_reads_the_history_again_only_for_a_name_it_shared() -> TestResult {
        let (_home, gateway, source, root) = usage_source(HarnessId::ClaudeCode)?;
        let session = root.join("project/session.jsonl");
        fs::create_dir_all(session.parent().ok_or("missing session parent")?)?;
        let call = serde_json::json!({
            "type": "assistant", "uuid": "m-0", "timestamp": "2026-09-28T10:00:00Z",
            "message": {"content": [{
                "type": "tool_use", "id": "toolu_0", "name": "Agent",
                "input": {"subagent_type": "reviewer"}
            }]}
        });
        fs::write(&session, format!("{call}\n"))?;
        let reviewer = agent_binding("reviewer", HarnessId::ClaudeCode);
        let twin = UsageResourceBinding {
            resource_id: crate::test_id::<ResourceId>("twin"),
            ..reviewer.clone()
        };
        let writer = agent_binding("writer", HarnessId::ClaudeCode);
        let after_removal = |before: Vec<UsageResourceBinding>,
                             after: Vec<UsageResourceBinding>|
         -> TestResult<(usize, usize)> {
            let first = gateway.observe(&full_scan(source.clone(), before, 4_000_000_000_000))?;
            let second = gateway.observe(&UsageSourceScan {
                checkpoint: Some(first.checkpoint),
                file_states: first.file_states,
                ..full_scan(source.clone(), after, 4_000_000_060_000)
            })?;
            assert!(matches!(
                second.checkpoint.coverage,
                UsageSourceCoverage::Complete { .. }
            ));
            Ok((second.sessions.len(), second.observations.len()))
        };

        assert_eq!(
            after_removal(vec![reviewer.clone(), writer], vec![reviewer.clone()])?,
            (0, 0),
            "nothing is read again"
        );
        assert_eq!(
            after_removal(vec![reviewer.clone(), twin], vec![reviewer])?,
            (1, 1),
            "the name now stands for one Resource"
        );
        Ok(())
    }
}
