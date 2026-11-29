//! Composite native usage-evidence gateway.
//!
//! Which harnesses produce usage evidence, where it lives, and which parser reads it are spec
//! data (`[[usage]]` in a [`crate::spec::HarnessSpec`]). How a native log format maps onto
//! activity observations is code: each spec names a parser id. Codex rollout JSONL
//! ([`CODEX_ROLLOUT_JSONL_PARSER`]), Claude Code session JSONL
//! ([`CLAUDE_CODE_PROJECTS_JSONL_PARSER`]), Cursor agent transcript JSONL
//! ([`CURSOR_AGENT_TRANSCRIPTS_JSONL_PARSER`]) and `OpenCode`'s session database
//! ([`OPENCODE_SQLITE_PARSER`]) are the registered parsers.

use std::{cmp::max, path::PathBuf};

use domain::{harness::HarnessId, resource::ResourceKind};
use engine::{
    insights::activity::{ActivityObservation, SessionModel, SessionObservation, SessionOffer},
    usage::{
        HarnessUsageCatalog, UsageChangedPath, UsageCheckpoint, UsageCoverageReason,
        UsageEvidenceGateway, UsageFileScanState, UsageObservationBatch, UsageSourceCatalog,
        UsageSourceCoverage, UsageSourceDescriptor, UsageSourceId, UsageSourceKey, UsageSourceScan,
        UsageSupport,
    },
};
use serde::{Deserialize, Serialize};

use crate::activity::opencode_database::{
    OPENCODE_DATABASE_FILE, OpenCodeLimits, observe_opencode_database,
};
use crate::activity::{
    ActivityContinuation, ActivityDetectionMethod, ActivityFileCursor, ActivityLimits,
    ActivityReport, ActivityResource, TranscriptFormat, observe_activity_changes,
    observe_activity_page,
};
use crate::spec::{UsageSourceSpec, registry::HarnessRegistry, spec};
use crate::{
    error::HarnessError,
    inventory::{HarnessEnvironment, supported_harnesses},
};

/// Stable identity of Codex's local rollout JSONL evidence source, as declared by its spec.
pub const CODEX_USAGE_SOURCE_ID: &str = "sessions-jsonl-v1";

/// Parser id for Codex rollout JSONL session logs.
pub const CODEX_ROLLOUT_JSONL_PARSER: &str = "codex-rollout-jsonl";

/// Stable identity of Claude Code's local session JSONL evidence source, as declared by its spec.
pub const CLAUDE_CODE_USAGE_SOURCE_ID: &str = "projects-jsonl-v1";

/// Parser id for Claude Code session JSONL transcripts.
pub const CLAUDE_CODE_PROJECTS_JSONL_PARSER: &str = "claude-code-projects-jsonl";

/// Stable identity of Cursor's local agent transcript JSONL evidence source, as declared by its
/// spec.
pub const CURSOR_USAGE_SOURCE_ID: &str = "agent-transcripts-jsonl-v1";

/// Parser id for Cursor agent transcript JSONL.
pub const CURSOR_AGENT_TRANSCRIPTS_JSONL_PARSER: &str = "cursor-agent-transcripts-jsonl";

/// Stable identity of `OpenCode`'s session database evidence source, as declared by its spec.
pub const OPENCODE_USAGE_SOURCE_ID: &str = "sessions-sqlite-v1";

/// Parser id for `OpenCode`'s session database (`opencode.db`).
pub const OPENCODE_SQLITE_PARSER: &str = "opencode-sqlite";

/// Stable identity of Pi's local session JSONL evidence source, as declared by its spec.
pub const PI_USAGE_SOURCE_ID: &str = "sessions-jsonl-v1";

/// Parser id for Pi session JSONL (`<cwd folder>/<session>.jsonl`).
pub const PI_SESSIONS_JSONL_PARSER: &str = "pi-sessions-jsonl";

/// What a spec's usage parser reads. Specs name it by id (`parser = "codex-rollout-jsonl"`); an
/// unknown id fails to load.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(try_from = "String")]
pub enum UsageParser {
    /// Transcript files below the source folder.
    Transcripts(TranscriptFormat),
    /// `OpenCode`'s session database in the source folder.
    OpenCodeDatabase,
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
            PI_SESSIONS_JSONL_PARSER => Self::Transcripts(TranscriptFormat::PiSessions),
            _ => return Err(format!("unknown usage parser {id}")),
        })
    }
}

impl UsageParser {
    /// The transcript format it reads, if it reads transcripts.
    #[must_use]
    pub const fn transcripts(self) -> Option<TranscriptFormat> {
        match self {
            Self::Transcripts(format) => Some(format),
            Self::OpenCodeDatabase => None,
        }
    }

    /// Whether what it reads records which Skills each session offered, so a Skill's sessions
    /// there are counted from those lists rather than inferred.
    #[must_use]
    pub const fn records_offered_skills(self) -> bool {
        match self {
            Self::Transcripts(format) => format.records_offered_skills(),
            Self::OpenCodeDatabase => false,
        }
    }

    /// Whether each load it reads carries the time it happened.
    #[must_use]
    pub const fn times_loads(self) -> bool {
        match self {
            Self::Transcripts(format) => format.times_loads(),
            Self::OpenCodeDatabase => true,
        }
    }
}

/// Native composite gateway dispatching usage observation to harness-owned strategies.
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

    /// Resolves the evidence directory a spec source names in this environment.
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
                        .map(|root| vec![root])
                        .unwrap_or_default(),
                })
            })
            .collect()
    }
}

/// Observes transcript JSONL session logs below the source's watch root.
///
/// A transcript is matched only against the Resources known when it is read, so the cursor
/// records a digest of the matchable set ([`bindings_digest`]). When a later scan has a
/// different set (a Resource was adopted, installed, or moved) the history is read again from
/// the history baseline as a fresh page cycle: the prior high-water mark is dropped and coverage
/// is `Partial` until that cycle completes. Storage keeps each event and session key once, so
/// reading a transcript again counts nothing twice.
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
    let stored_cursor = if baseline_invalidated {
        None
    } else {
        scan.checkpoint
            .as_ref()
            .map(|checkpoint| serde_json::from_str::<TranscriptUsageCursor>(&checkpoint.cursor))
            .transpose()?
    };
    let resources = activity_resources(&scan.resources, harness, format.names_resources());
    let bindings = bindings_digest(&resources);
    // The transcripts were last read against other Resources (or by a build that recorded no
    // digest), or by older rules: read the history again. With nothing to match there is
    // nothing to find, unless older rules recorded events that must be read again.
    let outdated_rules = scan
        .checkpoint
        .as_ref()
        .is_some_and(|checkpoint| checkpoint.observer_version < format.observer_version());
    let rematch = outdated_rules
        || (!resources.is_empty()
            && stored_cursor
                .as_ref()
                .is_some_and(|cursor| cursor.bindings.as_deref() != Some(bindings.as_str())));
    let mut cursor = if rematch {
        TranscriptUsageCursor::default()
    } else {
        stored_cursor.unwrap_or_default()
    };
    cursor.bindings = Some(bindings);
    // A rematch starts over like a first scan: no high-water mark clamps what it reads, and
    // none is kept until its cycle completes, so its later pages read the same history.
    let checkpoint_scan_ms = last_scan_ms.filter(|_| !rematch);
    let since_ms = if scan.changed_paths.is_empty() {
        clamped_since_ms(scan.history_start_ms, checkpoint_scan_ms)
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
            ActivityLimits::default(),
        )?
    };
    let (observations, sessions, offers, models) = batch_evidence(scan, &report);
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
        models,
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

/// A report's loads, sessions, offers and models as the observations storage records.
fn batch_evidence(
    scan: &UsageSourceScan,
    report: &ActivityReport,
) -> (
    Vec<ActivityObservation>,
    Vec<SessionObservation>,
    Vec<SessionOffer>,
    Vec<SessionModel>,
) {
    let harness = scan.source.key.harness;
    let observations = report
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
            detection_method: match event.detection_method {
                ActivityDetectionMethod::CodexInjectedSkillBlock => "codex-injected-skill-block-v1",
                ActivityDetectionMethod::CompletedExecInputPath => "completed-exec-input-path",
                ActivityDetectionMethod::ClaudeSkillBaseDirectory => {
                    "claude-skill-base-directory-v1"
                }
                ActivityDetectionMethod::ClaudeInstructionsAttachment => {
                    "claude-instructions-attachment-v1"
                }
                ActivityDetectionMethod::ClaudeSkillTool => "claude-skill-tool-v1",
                ActivityDetectionMethod::ClaudeAgentSubagentType => "claude-agent-subagent-type-v1",
                ActivityDetectionMethod::ClaudeBashInputPath => "claude-bash-input-path-v1",
                ActivityDetectionMethod::CursorReadToolPath => "cursor-read-tool-path-v1",
                ActivityDetectionMethod::OpenCodeSkillTool => "opencode-skill-tool-v1",
                ActivityDetectionMethod::OpenCodeSkillCommand => "opencode-skill-command-v1",
                ActivityDetectionMethod::OpenCodeReadToolPath => "opencode-read-tool-path-v1",
                ActivityDetectionMethod::PiSkillBlock => "pi-skill-block-v1",
                ActivityDetectionMethod::PiReadToolPath => "pi-read-tool-path-v1",
                ActivityDetectionMethod::PiBashInputPath => "pi-bash-input-path-v1",
            }
            .to_owned(),
            instruction_tokens: None,
        })
        .collect();
    let sessions = report
        .sessions
        .iter()
        .map(|session| SessionObservation {
            session_key: session_key(&scan.source.key.source_id, &session.relative_path),
            harness,
            source_id: scan.source.key.source_id.clone(),
            started_at_ms: session.started_at_ms,
        })
        .collect();
    let offers = report
        .offers
        .iter()
        // As with observations, only validated Resource identities are offers.
        .filter_map(|offer| {
            Some(SessionOffer {
                session_key: session_key(&scan.source.key.source_id, &offer.relative_path),
                resource_id: domain::identifiers::ResourceId::try_new(offer.resource_key.clone())
                    .ok()?,
            })
        })
        .collect();
    let models = report
        .models
        .iter()
        .map(|model| SessionModel {
            session_key: session_key(&scan.source.key.source_id, &model.relative_path),
            model: model.model.clone(),
        })
        .collect();
    (observations, sessions, offers, models)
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
            UsageParser::OpenCodeDatabase => {
                Ok(observe_opencode(scan, self.source_root(harness, source)))
            }
        }
    }
}

/// Reads `OpenCode`'s session database below the source's watch root.
///
/// Each scan queries the rows updated since the last complete scan (from the history start when
/// the matchable Resources changed, as for transcripts). A scan that reaches its row bound
/// records where it stopped as its scan time, so the next scan resumes there; coverage is
/// `Partial` until a scan reads everything. A missing database is `SourceMissing`; one that
/// cannot be read (locked, or an older layout without the session tables) is
/// `SourceUnreadable` and is retried on the next scan.
fn observe_opencode(
    scan: &UsageSourceScan,
    fallback_root: Option<PathBuf>,
) -> UsageObservationBatch {
    let observing_since_ms = observing_since_ms(scan);
    let database = scan
        .source
        .watch_roots
        .first()
        .cloned()
        .or(fallback_root)
        .map(|root| root.join(OPENCODE_DATABASE_FILE))
        .filter(|database| database.is_file());
    let Some(database) = database else {
        return unavailable_batch(scan, observing_since_ms, UsageCoverageReason::SourceMissing);
    };
    let resources = activity_resources(&scan.resources, scan.source.key.harness, true);
    let bindings = bindings_digest(&resources);
    let stored_bindings = scan.checkpoint.as_ref().and_then(|checkpoint| {
        serde_json::from_str::<TranscriptUsageCursor>(&checkpoint.cursor)
            .ok()
            .and_then(|cursor| cursor.bindings)
    });
    let last_scan_ms = scan
        .checkpoint
        .as_ref()
        .and_then(|checkpoint| checkpoint.last_scan_at_ms)
        .filter(|_| stored_bindings.as_deref() == Some(bindings.as_str()));
    let since_ms = clamped_since_ms(scan.history_start_ms, last_scan_ms);
    let Ok(found) =
        observe_opencode_database(&database, &resources, since_ms, OpenCodeLimits::default())
    else {
        return unavailable_batch(
            scan,
            observing_since_ms,
            UsageCoverageReason::SourceUnreadable,
        );
    };
    let (observations, sessions, offers, models) = batch_evidence(scan, &found.report);
    let coverage = if found.resume_from_ms.is_none() {
        UsageSourceCoverage::Complete {
            available_since_ms: Some(observing_since_ms),
            covered_through_ms: scan.observed_at_ms,
        }
    } else {
        UsageSourceCoverage::Partial {
            available_since_ms: Some(observing_since_ms),
            covered_through_ms: last_scan_ms,
            reason: UsageCoverageReason::Bounded,
        }
    };
    let cursor = TranscriptUsageCursor {
        continuation: None,
        bindings: Some(bindings),
    };
    UsageObservationBatch {
        source: scan.source.key.clone(),
        observations,
        sessions,
        offers,
        models,
        file_states: Vec::new(),
        checkpoint: UsageCheckpoint {
            source: scan.source.key.clone(),
            observer_version: 2,
            cursor: serde_json::to_string(&cursor).unwrap_or_else(|_| "{}".to_owned()),
            observing_since_ms,
            last_scan_at_ms: Some(found.resume_from_ms.unwrap_or(scan.observed_at_ms)),
            coverage,
        },
        resume_recommended: found.resume_from_ms.is_some(),
    }
}

/// The idempotency key of one session: hex SHA-256 of the source identity and the transcript's
/// source-relative path, so neither content nor an absolute path leaves the adapter.
fn session_key(source_id: &UsageSourceId, relative_path: &str) -> String {
    crate::fingerprint::sha256(format!("{}\0{relative_path}", source_id.as_str()))
}

/// Compact transcript source frontier.
#[derive(Debug, Default, Deserialize, Serialize)]
struct TranscriptUsageCursor {
    #[serde(default)]
    continuation: Option<ActivityContinuation>,
    /// [`bindings_digest`] of the Resources the transcripts were last matched against. `None`
    /// in a cursor written before the digest was recorded.
    #[serde(default)]
    bindings: Option<String>,
}

/// Hex SHA-256 of everything a scan can match: each Resource's key, native paths, agent names
/// and Skill names, in key order. It changes exactly when a transcript could match differently.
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
        models: Vec::new(),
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

/// Builds the Resources a scan may match. When `names_resources` (Claude Code), agents native to
/// or delivered into `harness` are also matchable by their slug, and every Skill by the names it
/// is listed under: its slug and the folder names it is delivered in.
fn activity_resources(
    resources: &[engine::usage::UsageResourceBinding],
    harness: HarnessId,
    names_resources: bool,
) -> Vec<ActivityResource> {
    let invokes_agents_by_name = names_resources;
    resources
        .iter()
        .filter_map(|resource| {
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
                vec![resource.slug.clone()]
            } else {
                Vec::new()
            };
            let skill_names = if names_resources && resource.kind == ResourceKind::Skill {
                let mut names = std::iter::once(resource.slug.clone())
                    .chain(
                        resource
                            .native_sources
                            .iter()
                            .map(|source| PathBuf::from(&source.logical_path))
                            .chain(
                                resource
                                    .installations
                                    .iter()
                                    .map(|installation| PathBuf::from(&installation.artifact_root)),
                            )
                            .filter_map(|path| Some(path.file_name()?.to_str()?.to_owned())),
                    )
                    .filter(|name| !name.is_empty())
                    .collect::<Vec<_>>();
                names.sort_unstable();
                names.dedup();
                names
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

fn clamped_since_ms(history_start_ms: Option<i64>, cursor_ms: Option<i64>) -> Option<i64> {
    match (history_start_ms, cursor_ms) {
        (Some(history), Some(cursor)) => Some(max(history, cursor)),
        (Some(history), None) => Some(history),
        (None, Some(cursor)) => Some(cursor),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::{
        identifiers::ResourceId,
        installation::{InstallationReceipt, InstallationStatus},
        resource::{ResourceKind, Scope},
    };
    use engine::usage::UsageChangedPath;
    use std::{fs, path::PathBuf};

    /// What the parser a spec names by `id` says, `false` for an unknown id.
    fn records_offered_skills(id: &str) -> bool {
        UsageParser::try_from(id.to_owned()).is_ok_and(UsageParser::records_offered_skills)
    }

    fn times_loads(id: &str) -> bool {
        UsageParser::try_from(id.to_owned()).is_ok_and(UsageParser::times_loads)
    }

    /// The enabled gateway's source for `harness`.
    fn source_for(
        gateway: &NativeUsageEvidenceGateway,
        harness: HarnessId,
    ) -> Result<UsageSourceDescriptor, &'static str> {
        gateway
            .source_catalog()
            .sources()
            .find(|source| source.key.harness == harness)
            .cloned()
            .ok_or("missing usage source")
    }

    #[test]
    fn catalog_declares_every_harness_and_each_usage_source() {
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home("/tmp/home"),
            supported_harnesses(),
        );
        let catalog = gateway.source_catalog();
        assert_eq!(catalog.harnesses.len(), supported_harnesses().len());
        assert!(catalog.validate().is_ok());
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
            ]
        );
    }

    /// `OpenCode`'s database: a completed `skill` tool call is a confirmed load at its own time
    /// and a top-level session is one session. A missing database is `SourceMissing`; one
    /// without the session tables is `SourceUnreadable`, never an error that stops the scan.
    #[test]
    fn opencode_database_reports_skill_calls_and_sessions() -> Result<(), Box<dyn std::error::Error>>
    {
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::OpenCode)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing OpenCode usage root")?;
        let mut review = agent_binding("review", HarnessId::OpenCode);
        review.kind = ResourceKind::Skill;
        let directory = review.installations[0].artifact_root.clone();
        let scan = |source: UsageSourceDescriptor, resources| UsageSourceScan {
            source,
            resources,
            checkpoint: None,
            file_states: Vec::new(),
            history_start_ms: None,
            observed_at_ms: 9_000,
            full_scan: true,
            changed_paths: Vec::new(),
        };

        let missing = gateway.observe(&scan(source.clone(), vec![review.clone()]))?;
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
        let old_layout = gateway.observe(&scan(source.clone(), vec![review.clone()]))?;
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
        let batch = gateway.observe(&scan(source, vec![review]))?;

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
        assert!(batch.validate().is_ok());
        assert!(!records_offered_skills(OPENCODE_SQLITE_PARSER));
        assert!(times_loads(OPENCODE_SQLITE_PARSER));
        Ok(())
    }

    /// Pi reports usage: a `/skill:name` block naming a Skill's file is a confirmed load, dated
    /// by its entry, and its session file is one session that records no offers.
    #[test]
    fn pi_sessions_report_skill_command_loads() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::Pi)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Pi usage root")?;
        let mut review = agent_binding("review", HarnessId::Pi);
        review.kind = ResourceKind::Skill;
        let skill_file = PathBuf::from(&review.installations[0].artifact_root);
        let session = root.join("--Users-me-project--/2026-11-20T10-00-00-000Z_0001.jsonl");
        fs::create_dir_all(session.parent().ok_or("missing session parent")?)?;
        let records = [
            serde_json::json!({
                "type": "session", "version": 3, "id": "0001",
                "timestamp": "2026-11-20T10:00:00.000Z", "cwd": "/Users/me/project"
            }),
            serde_json::json!({
                "type": "message", "id": "a1b2c3d4", "parentId": null,
                "timestamp": "2026-11-20T10:01:00.000Z",
                "message": {"role": "user", "content": [{"type": "text", "text": format!(
                    "<skill name=\"review\" location=\"{}\">\nBody\n</skill>",
                    skill_file.display()
                )}]}
            }),
        ];
        fs::write(
            &session,
            records
                .iter()
                .map(|record| record.to_string() + "\n")
                .collect::<String>(),
        )?;

        let batch = gateway.observe(&UsageSourceScan {
            source,
            resources: vec![review],
            checkpoint: None,
            file_states: Vec::new(),
            history_start_ms: None,
            observed_at_ms: 1_795_168_900_000,
            full_scan: true,
            changed_paths: Vec::new(),
        })?;

        let [observation] = batch.observations.as_slice() else {
            return Err(format!("one load expected, got {:?}", batch.observations).into());
        };
        assert_eq!(observation.harness, HarnessId::Pi);
        assert_eq!(observation.detection_method, "pi-skill-block-v1");
        assert_eq!(
            observation.confidence,
            engine::insights::activity::ActivityConfidence::Confirmed
        );
        assert_eq!(observation.observed_at_ms, 1_795_168_860_000);
        assert_eq!(batch.sessions.len(), 1);
        assert!(batch.offers.is_empty());
        assert!(batch.validate().is_ok());
        Ok(())
    }

    /// Cursor reports usage: a `Read` of a Skill's file in an agent transcript is an inferred
    /// load, its transcript one session, and nothing records what the session offered.
    #[test]
    fn cursor_transcripts_report_reads_of_skill_files() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::Cursor)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Cursor usage root")?;
        let mut review = agent_binding("review", HarnessId::Cursor);
        review.kind = ResourceKind::Skill;
        let skill_file = PathBuf::from(&review.installations[0].artifact_root);
        let transcript = root.join("Users-me-project/agent-transcripts/chat/chat.jsonl");
        fs::create_dir_all(transcript.parent().ok_or("missing transcript parent")?)?;
        fs::write(
            &transcript,
            serde_json::json!({
                "role": "assistant",
                "message": {"content": [
                    {"type": "tool_use", "name": "Read", "input": {"path": skill_file}}
                ]}
            })
            .to_string()
                + "\n",
        )?;

        let batch = gateway.observe(&UsageSourceScan {
            source,
            resources: vec![review],
            checkpoint: None,
            file_states: Vec::new(),
            history_start_ms: None,
            observed_at_ms: 2_000,
            full_scan: true,
            changed_paths: Vec::new(),
        })?;

        let [observation] = batch.observations.as_slice() else {
            return Err(format!("one load expected, got {:?}", batch.observations).into());
        };
        assert_eq!(observation.harness, HarnessId::Cursor);
        assert_eq!(observation.detection_method, "cursor-read-tool-path-v1");
        assert_eq!(
            observation.confidence,
            engine::insights::activity::ActivityConfidence::Inferred
        );
        assert_eq!(batch.sessions.len(), 1);
        assert!(batch.offers.is_empty());
        assert!(batch.validate().is_ok());
        assert!(!records_offered_skills(
            CURSOR_AGENT_TRANSCRIPTS_JSONL_PARSER
        ));
        assert!(!times_loads(CURSOR_AGENT_TRANSCRIPTS_JSONL_PARSER));
        assert!(times_loads(CLAUDE_CODE_PROJECTS_JSONL_PARSER));
        assert!(times_loads(CODEX_ROLLOUT_JSONL_PARSER));
        // Pi dates every entry, but no session lists the Skills it offered.
        assert!(times_loads(PI_SESSIONS_JSONL_PARSER));
        assert!(!records_offered_skills(PI_SESSIONS_JSONL_PARSER));
        Ok(())
    }

    #[test]
    fn filtered_catalog_remains_complete_and_exposes_only_enabled_sources() {
        let environment = HarnessEnvironment::for_home("/tmp/home");
        let disabled = NativeUsageEvidenceGateway::for_harnesses(environment.clone(), []);
        let disabled_catalog = disabled.source_catalog();
        assert_eq!(
            disabled_catalog.harnesses.len(),
            supported_harnesses().len()
        );
        assert!(disabled_catalog.validate().is_ok());
        assert_eq!(disabled_catalog.sources().count(), 0);

        let codex = NativeUsageEvidenceGateway::for_harnesses(
            environment,
            [HarnessId::Codex, HarnessId::Codex],
        );
        let codex_catalog = codex.source_catalog();
        assert_eq!(codex_catalog.harnesses.len(), supported_harnesses().len());
        assert!(codex_catalog.validate().is_ok());
        assert_eq!(codex_catalog.sources().count(), 1);
        assert_eq!(
            codex_catalog
                .sources()
                .next()
                .map(|source| source.key.harness),
            Some(HarnessId::Codex)
        );
    }

    #[test]
    fn localized_scan_without_complete_baseline_remains_partial_and_resumable()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::Codex)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Codex usage root")?;
        let relative_path = PathBuf::from("2026/08/22/rollout.jsonl");
        fs::create_dir_all(root.join(relative_path.parent().ok_or("missing rollout parent")?))?;
        fs::write(root.join(&relative_path), b"")?;

        let scan = UsageSourceScan {
            source,
            resources: Vec::new(),
            checkpoint: None,
            file_states: Vec::new(),
            history_start_ms: Some(100),
            observed_at_ms: 2_000,
            full_scan: false,
            changed_paths: vec![UsageChangedPath::try_new(relative_path)?],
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
    fn localized_scan_preserves_a_complete_baseline() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::Codex)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Codex usage root")?;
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
            source,
            resources: Vec::new(),
            checkpoint: Some(checkpoint.clone()),
            file_states: Vec::new(),
            history_start_ms: Some(100),
            observed_at_ms: 2_000,
            full_scan: false,
            changed_paths: vec![UsageChangedPath::try_new(relative_path)?],
        };
        let batch = gateway.observe(&scan)?;

        assert!(!batch.resume_recommended);
        assert_eq!(batch.checkpoint.last_scan_at_ms, Some(1_000));
        assert_eq!(batch.checkpoint.coverage, checkpoint.coverage);
        Ok(())
    }

    /// A checkpoint written by older Claude Code rules reads the history again, so loads those
    /// rules missed are found.
    #[test]
    fn older_claude_rules_read_the_history_again() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::ClaudeCode)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Claude Code usage root")?;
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
            source: source.clone(),
            resources: Vec::new(),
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
            file_states: Vec::new(),
            history_start_ms: None,
            observed_at_ms: 4_000_000_001_000,
            full_scan: false,
            changed_paths: Vec::new(),
        };
        let current = TranscriptFormat::ClaudeCodeProjects.observer_version();
        assert!(gateway.observe(&scan(current))?.sessions.is_empty());
        let batch = gateway.observe(&scan(current - 1))?;
        assert_eq!(batch.sessions.len(), 1);
        assert_eq!(batch.checkpoint.observer_version, current);
        Ok(())
    }

    #[test]
    fn serialized_cursor_stays_bounded_after_many_files() -> Result<(), Box<dyn std::error::Error>>
    {
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::Codex)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Codex usage root")?;
        for index in 0..130 {
            let relative_path = PathBuf::from(format!("2026/08/22/rollout-{index:03}.jsonl"));
            let path = root.join(&relative_path);
            fs::create_dir_all(path.parent().ok_or("missing rollout parent")?)?;
            fs::write(path, b"")?;
        }

        let mut checkpoint = None;
        for page in 0..10 {
            let batch = gateway.observe(&UsageSourceScan {
                source: source.clone(),
                resources: Vec::new(),
                checkpoint: checkpoint.clone(),
                file_states: Vec::new(),
                history_start_ms: Some(100),
                observed_at_ms: 2_000,
                full_scan: page == 0,
                changed_paths: Vec::new(),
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
        assert!(checkpoint.is_some());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn changed_file_scan_replays_from_zero_without_persisted_file_cursor()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::MetadataExt;

        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::Codex)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Codex usage root")?;
        let relative_path = PathBuf::from("2026/08/22/rollout.jsonl");
        let path = root.join(&relative_path);
        fs::create_dir_all(path.parent().ok_or("missing rollout parent")?)?;
        let skill_path = temporary.path().join("skill/SKILL.md");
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
            source,
            resources: vec![engine::usage::UsageResourceBinding {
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
            file_states: Vec::new(),
            history_start_ms: Some(100),
            observed_at_ms: 2_000,
            full_scan: false,
            changed_paths: vec![UsageChangedPath::try_new(relative_path)?],
        })?;

        assert_eq!(batch.observations.len(), 1);
        let cursor = serde_json::from_str::<serde_json::Value>(&batch.checkpoint.cursor)?;
        assert_eq!(cursor.get("continuation"), Some(&serde_json::Value::Null));
        assert_eq!(cursor.get("files"), None);
        Ok(())
    }

    fn agent_binding(slug: &str, harness: HarnessId) -> engine::usage::UsageResourceBinding {
        engine::usage::UsageResourceBinding {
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
    fn claude_code_source_observes_agents_delivered_to_claude_code()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::ClaudeCode)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Claude Code usage root")?;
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

        let batch = gateway.observe(&UsageSourceScan {
            source,
            resources: vec![
                agent_binding("reviewer", HarnessId::ClaudeCode),
                agent_binding("codex-only", HarnessId::Codex),
            ],
            checkpoint: None,
            file_states: Vec::new(),
            history_start_ms: None,
            observed_at_ms: 2_000,
            full_scan: true,
            changed_paths: Vec::new(),
        })?;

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
        assert!(batch.validate().is_ok());
        Ok(())
    }

    /// A Claude Code session's skill listing becomes offers keyed by the session's digest; a
    /// Kitling plugin's prefix (`kitling:review`) resolves to the Skill named `review`.
    #[test]
    fn claude_code_skill_listings_become_offers_of_the_session()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::ClaudeCode)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Claude Code usage root")?;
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
        let batch = gateway.observe(&UsageSourceScan {
            source,
            resources: vec![review],
            checkpoint: None,
            file_states: Vec::new(),
            history_start_ms: None,
            observed_at_ms: 2_000,
            full_scan: true,
            changed_paths: Vec::new(),
        })?;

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
        assert!(batch.validate().is_ok());
        assert!(records_offered_skills(CLAUDE_CODE_PROJECTS_JSONL_PARSER));
        assert!(records_offered_skills(CODEX_ROLLOUT_JSONL_PARSER));
        assert!(!records_offered_skills("unknown-parser"));
        Ok(())
    }

    /// A Codex session's model becomes a session model keyed by the session's digest: the
    /// model id crosses into the batch, the rollout's path and content do not.
    #[test]
    fn codex_turn_context_models_become_models_of_the_session()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::Codex)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Codex usage root")?;
        let relative = "2026/11/20/rollout-2026-11-20T10-00-00-019a.jsonl";
        let rollout = root.join(relative);
        fs::create_dir_all(rollout.parent().ok_or("missing rollout parent")?)?;
        fs::write(
            &rollout,
            [
                serde_json::json!({
                    "timestamp": "2026-11-20T10:00:00Z",
                    "type": "session_meta",
                    "payload": {"timestamp": "2026-11-20T10:00:00Z", "source": "cli"}
                }),
                serde_json::json!({
                    "timestamp": "2026-11-20T10:00:01Z",
                    "type": "turn_context",
                    "payload": {"turn_id": "turn-1", "cwd": "/private", "model": "gpt-5.5"}
                }),
            ]
            .map(|record| record.to_string() + "\n")
            .concat(),
        )?;
        let batch = gateway.observe(&UsageSourceScan {
            source,
            resources: Vec::new(),
            checkpoint: None,
            file_states: Vec::new(),
            history_start_ms: None,
            observed_at_ms: 2_000,
            full_scan: true,
            changed_paths: Vec::new(),
        })?;

        assert_eq!(
            batch.models,
            [SessionModel {
                session_key: crate::fingerprint::sha256(format!(
                    "{CODEX_USAGE_SOURCE_ID}\0{relative}"
                )),
                model: "gpt-5.5".to_owned(),
            }]
        );
        assert_eq!(batch.sessions[0].session_key, batch.models[0].session_key);
        assert_eq!(batch.validate(), Ok(()));
        Ok(())
    }

    /// A Resource added after the transcripts were first scanned still gets its earlier loads.
    /// The first scan had nothing to match, so the next scan that knows the Resource reads the
    /// history again; a scan with the same Resources after that reads only what is new.
    #[test]
    fn a_resource_added_after_the_first_scan_gets_its_earlier_loads()
    -> Result<(), Box<dyn std::error::Error>> {
        // 2026-10-01T00:00:00Z, after the session below.
        const FIRST_SCAN_MS: i64 = 1_790_812_800_000;
        let temporary = tempfile::tempdir()?;
        let gateway = NativeUsageEvidenceGateway::for_harnesses(
            HarnessEnvironment::for_home(temporary.path()),
            supported_harnesses(),
        );
        let source = source_for(&gateway, HarnessId::ClaudeCode)?;
        let root = source
            .watch_roots
            .first()
            .cloned()
            .ok_or("missing Claude Code usage root")?;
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
        let scan = |resources: Vec<engine::usage::UsageResourceBinding>,
                    previous: Option<&UsageObservationBatch>,
                    observed_at_ms: i64| {
            gateway.observe(&UsageSourceScan {
                source: source.clone(),
                resources,
                checkpoint: previous.map(|batch| batch.checkpoint.clone()),
                file_states: previous
                    .map(|batch| batch.file_states.clone())
                    .unwrap_or_default(),
                history_start_ms: None,
                observed_at_ms,
                full_scan: previous.is_none(),
                changed_paths: Vec::new(),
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
}
