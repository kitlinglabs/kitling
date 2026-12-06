//! Activity and Usage persistence for one local Library.
//!
//! Activity observations, observer checkpoints, and rendered token footprints share one
//! transaction and one set of validation rules. This module implements the
//! [`super::LibraryStore`] activity entry points and owns their `SQLite` query shapes and decoders.

use super::SqliteResultExt as _;
use super::{
    ActivityWindow, LibraryError, LibraryStore, MAX_ACTIVITY_DAY_BUCKETS, MAX_ACTIVITY_EVENTS,
    ResourceActivityDay, ResourceTokenFootprint,
};
use chrono::Utc;
use domain::{harness::HarnessId, identifiers::ResourceId, resource::Scope};
use engine::{
    insights::activity::{
        ActivityConfidence, ActivityCoverage, ActivityObservation, HarnessSessionCount,
        ResourceInsightSummary, SessionObservation, SessionOffer,
    },
    usage::{
        UsageChangedPath, UsageCheckpoint, UsageCoverageReason, UsageFileScanState,
        UsageSourceCoverage, UsageSourceId, UsageSourceKey,
    },
};
use rusqlite::{OptionalExtension as _, params};

impl LibraryStore {
    /// Records a batch of deduplicated activity observations and, optionally, the observer cursor
    /// that produced them in one `SQLite` transaction.
    ///
    /// Event keys are the idempotency boundary. Replaying a batch after a crash is safe: existing
    /// keys are ignored and the cursor is advanced atomically with the inserts.
    pub fn record_activity_events(
        &mut self,
        events: &[ActivityObservation],
        cursor: Option<&UsageCheckpoint>,
    ) -> Result<usize, LibraryError> {
        self.record_activity_batch(events, &[], &[], cursor, &[])
    }

    /// Records observations, the sessions they were read with, the Resources those sessions
    /// offered, a source cursor, and its returned bounded file-state metadata atomically.
    ///
    /// An event without its own per-load token estimate takes the current footprint's
    /// ([`load_tokens_for_event`]). Session keys are kept once, so a rescanned transcript never
    /// counts twice; so are offers, per session and Resource. An offer of a Resource the Library
    /// no longer holds is dropped, as is an offer of a session not recorded. Events and sessions
    /// before the history baseline are skipped. A cursor whose observer version is newer than the
    /// stored one first drops the source's recorded events: newer rules read its history again.
    /// Returns how many events and sessions were newly recorded.
    #[allow(clippy::too_many_lines)]
    pub fn record_activity_batch(
        &mut self,
        events: &[ActivityObservation],
        sessions: &[SessionObservation],
        offers: &[SessionOffer],
        cursor: Option<&UsageCheckpoint>,
        file_scans: &[UsageFileScanState],
    ) -> Result<usize, LibraryError> {
        self.ensure_library_ready()?;
        super::activity::validate_activity_events(events)?;
        super::activity::validate_usage_sessions(sessions)?;
        super::activity::validate_usage_session_offers(offers)?;
        if let Some(cursor) = cursor {
            super::activity::validate_activity_cursor(cursor)?;
        }
        super::activity::validate_activity_file_scans(file_scans, cursor)?;
        if cursor.is_none() && !file_scans.is_empty() {
            return Err(LibraryError::Invalid(
                "activity file scans require a cursor".into(),
            ));
        }
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("begin activity event publication")?;
        let history_start_ms = history_start_ms_from_connection(&transaction)?;
        if let Some(cursor) = cursor {
            // Newer observer rules read the source's history again, keyed their own way: what
            // older rules recorded would count each load twice.
            transaction
                .execute(
                    "DELETE FROM resource_activity_events
                     WHERE harness = ?1 AND source_id = ?2
                       AND EXISTS (
                           SELECT 1 FROM activity_observer_cursors
                           WHERE harness = ?1 AND source_id = ?2 AND observer_version < ?3
                       )",
                    params![
                        cursor.source.harness.wire_value(),
                        cursor.source.source_id.as_str(),
                        i64::from(cursor.observer_version),
                    ],
                )
                .context("drop activity recorded by older observer rules")?;
        }
        let mut inserted = 0_usize;
        let mut insert_event = transaction
            .prepare_cached(
                "INSERT INTO resource_activity_events
                 (event_key, resource_id, harness, source_id, scope, observed_at_ms, bundle_digest,
                  confidence, detection_method, instruction_tokens, tokenizer_profile,
                  adapter_contract_version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(event_key) DO UPDATE SET
                     harness = excluded.harness,
                     source_id = excluded.source_id,
                     scope = excluded.scope,
                     observed_at_ms = excluded.observed_at_ms,
                     bundle_digest = excluded.bundle_digest,
                     confidence = excluded.confidence,
                     detection_method = excluded.detection_method,
                     instruction_tokens = excluded.instruction_tokens,
                     tokenizer_profile = excluded.tokenizer_profile,
                     adapter_contract_version = excluded.adapter_contract_version
                 WHERE resource_activity_events.confidence = 'inferred'
                   AND excluded.confidence = 'confirmed'",
            )
            .context("record activity event")?;
        for event in events {
            if history_start_ms.is_some_and(|start| event.observed_at_ms < start) {
                continue;
            }
            let (instruction_tokens, tokenizer_profile) =
                load_tokens_for_event(&transaction, event)?;
            inserted = inserted.saturating_add(
                insert_event
                    .execute(params![
                        event.event_key,
                        event.resource_id.as_str(),
                        event.harness.wire_value(),
                        event.source_id.as_str(),
                        event.scope.map(Scope::wire_value),
                        event.observed_at_ms,
                        event.bundle_digest,
                        confidence_wire(event.confidence),
                        event.detection_method,
                        instruction_tokens,
                        tokenizer_profile,
                        None::<i64>,
                    ])
                    .context("record activity event")?,
            );
        }
        drop(insert_event);
        for session in sessions {
            if history_start_ms.is_some_and(|start| session.started_at_ms < start) {
                continue;
            }
            inserted = inserted.saturating_add(
                transaction
                    .prepare_cached(
                        "INSERT INTO usage_sessions (session_key, harness, source_id, started_at_ms)
                         VALUES (?1, ?2, ?3, ?4)
                         ON CONFLICT(session_key) DO NOTHING",
                    )
                    .and_then(|mut statement| {
                        statement.execute(params![
                            session.session_key,
                            session.harness.wire_value(),
                            session.source_id.as_str(),
                            session.started_at_ms,
                        ])
                    })
                    .context("record usage session")?,
            );
        }
        for offer in offers {
            transaction
                .prepare_cached(
                    "INSERT INTO usage_session_offers (session_key, resource_id)
                     SELECT ?1, ?2
                     WHERE EXISTS (SELECT 1 FROM resources WHERE id = ?2)
                       AND EXISTS (SELECT 1 FROM usage_sessions WHERE session_key = ?1)
                     ON CONFLICT (session_key, resource_id) DO NOTHING",
                )
                .and_then(|mut statement| {
                    statement.execute(params![offer.session_key, offer.resource_id.as_str()])
                })
                .context("record usage session offer")?;
        }
        if let Some(cursor) = cursor {
            transaction
                .execute(
                    "INSERT INTO activity_observer_cursors
                     (harness, source_id, observer_version, cursor_json, observing_since_ms,
                      last_scan_at_ms, status)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(harness, source_id) DO UPDATE SET
                         observer_version = excluded.observer_version,
                         cursor_json = excluded.cursor_json,
                         observing_since_ms = excluded.observing_since_ms,
                         last_scan_at_ms = excluded.last_scan_at_ms,
                         status = excluded.status",
                    params![
                        cursor.source.harness.wire_value(),
                        cursor.source.source_id.as_str(),
                        i64::from(cursor.observer_version),
                        cursor.cursor,
                        cursor.observing_since_ms,
                        cursor.last_scan_at_ms,
                        cursor.coverage.status(),
                    ],
                )
                .context("record activity observer cursor")?;
            let mut record_scan = transaction
                .prepare_cached(
                    "INSERT INTO activity_observer_file_scans
                     (harness, source_id, relative_path, offset, device, inode, last_scanned_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(harness, source_id, relative_path) DO UPDATE SET
                         offset = excluded.offset,
                         device = excluded.device,
                         inode = excluded.inode,
                         last_scanned_at_ms = excluded.last_scanned_at_ms",
                )
                .context("record activity observer file scan")?;
            for file_scan in file_scans {
                let relative_path = file_scan.relative_path.as_path().to_string_lossy();
                record_scan
                    .execute(params![
                        file_scan.source.harness.wire_value(),
                        file_scan.source.source_id.as_str(),
                        relative_path.as_ref(),
                        super::sqlite_integer(file_scan.offset, "activity file scan offset")?,
                        super::sqlite_integer(file_scan.device, "activity file scan device")?,
                        super::sqlite_integer(file_scan.inode, "activity file scan inode")?,
                        file_scan.last_scanned_at_ms,
                    ])
                    .context("record activity observer file scan")?;
            }
            drop(record_scan);
            transaction
                .execute(
                    "DELETE FROM activity_observer_file_scans
                     WHERE harness = ?1 AND source_id = ?2
                       AND relative_path NOT IN (
                           SELECT relative_path
                           FROM activity_observer_file_scans
                           WHERE harness = ?1 AND source_id = ?2
                           ORDER BY last_scanned_at_ms DESC, relative_path DESC
                           LIMIT ?3
                       )",
                    params![
                        cursor.source.harness.wire_value(),
                        cursor.source.source_id.as_str(),
                        i64::try_from(super::MAX_ACTIVITY_FILE_SCANS).unwrap_or(i64::MAX),
                    ],
                )
                .context("prune activity observer file scans")?;
        }
        transaction
            .commit()
            .context("commit activity event publication")?;
        Ok(inserted)
    }

    /// Clears all local activity history and establishes a monotonic collection baseline.
    ///
    /// The activity events, sessions with the Resources they offered and the models they ran on,
    /// context snapshots, observer cursors, and baseline are committed in one transaction. Keep
    /// decisions stay: they are decisions, not history. First-seen times stay too: they are facts
    /// about the machine. A later clear cannot move the baseline backwards, which keeps a
    /// replayed or retried clear idempotent and prevents an older observer scan from
    /// repopulating deleted history.
    pub fn clear_activity_history(
        &mut self,
        effective_at_ms: i64,
    ) -> Result<(usize, i64), LibraryError> {
        if effective_at_ms < 0 {
            return Err(LibraryError::Invalid(
                "activity history baseline must not be negative".into(),
            ));
        }
        self.ensure_library_ready()?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("begin activity history clear")?;
        let existing_start_ms = history_start_ms_from_connection(&transaction)?;
        if let Some(effective_at_ms) =
            existing_start_ms.filter(|existing| effective_at_ms <= *existing)
        {
            transaction
                .commit()
                .context("commit idempotent activity history clear")?;
            return Ok((0, effective_at_ms));
        }
        let events_removed = transaction
            .execute("DELETE FROM resource_activity_events", [])
            .context("delete activity history")?;
        transaction
            .execute("DELETE FROM activity_observer_cursors", [])
            .context("clear activity observer cursors")?;
        transaction
            .execute("DELETE FROM activity_observer_file_scans", [])
            .context("clear activity observer file scans")?;
        transaction
            .execute("DELETE FROM usage_sessions", [])
            .context("clear usage sessions")?;
        transaction
            .execute("DELETE FROM usage_session_offers", [])
            .context("clear usage session offers")?;
        transaction
            .execute("DELETE FROM usage_context_snapshots", [])
            .context("clear context snapshots")?;
        super::meta_set(
            &transaction,
            super::ACTIVITY_HISTORY_START_KEY,
            &effective_at_ms.to_string(),
        )
        .context("record activity history baseline")?;
        transaction
            .commit()
            .context("commit activity history clear")?;
        Ok((events_removed, effective_at_ms))
    }

    pub fn activity_history_start_ms(&self) -> Result<Option<i64>, LibraryError> {
        history_start_ms_from_connection(&self.connection)
    }

    pub fn upsert_token_footprints(
        &mut self,
        footprints: &[ResourceTokenFootprint],
    ) -> Result<usize, LibraryError> {
        self.ensure_library_ready()?;
        super::activity::validate_token_footprints(footprints)?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("begin token footprint publication")?;
        let written =
            super::activity::upsert_token_footprints_in_transaction(&transaction, footprints)?;
        transaction
            .commit()
            .context("commit token footprint publication")?;
        Ok(written)
    }

    /// Replaces all cached footprints for the current revision of each listed Resource.
    ///
    /// Unlike [`Self::upsert_token_footprints`], this removes rows for Targets that are no longer
    /// available so a stale Target cannot inflate the current footprint projection. The delete
    /// and upsert share one transaction.
    pub fn replace_current_token_footprints(
        &mut self,
        resource_bundles: &[(String, String)],
        footprints: &[ResourceTokenFootprint],
    ) -> Result<usize, LibraryError> {
        self.ensure_library_ready()?;
        super::activity::validate_token_footprints(footprints)?;
        for (resource_id, bundle_digest) in resource_bundles {
            crate::validate_resource_id_shape(resource_id)?;
            super::activity::validate_activity_string(bundle_digest, "bundle digest")?;
        }
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("begin current token footprint replacement")?;
        {
            let mut stale_revision_statement = transaction
                .prepare_cached(
                    "DELETE FROM resource_token_footprints
                     WHERE resource_id = ?1 AND bundle_digest <> ?2",
                )
                .context("prepare stale revision footprint pruning")?;
            let mut current_revision_statement = transaction
                .prepare_cached(
                    "DELETE FROM resource_token_footprints
                     WHERE resource_id = ?1 AND bundle_digest = ?2",
                )
                .context("prepare token footprint pruning")?;
            for (resource_id, bundle_digest) in resource_bundles {
                stale_revision_statement
                    .execute(params![resource_id, bundle_digest])
                    .context("prune stale revision footprints")?;
                current_revision_statement
                    .execute(params![resource_id, bundle_digest])
                    .context("prune unavailable token footprints")?;
            }
        }
        let written =
            super::activity::upsert_token_footprints_in_transaction(&transaction, footprints)?;
        transaction
            .commit()
            .context("commit current token footprint replacement")?;
        Ok(written)
    }

    /// Reads all cached footprints for the current canonical revision of one Resource.
    ///
    /// The caller can select an exact Target identity and renderer key without rendering the
    /// canonical bundle again. Multiple rows are retained when a renderer changes its primary
    /// path; callers should select the newest row for an exact Target identity.
    pub fn current_token_footprints(
        &self,
        resource_id: &str,
        bundle_digest: &str,
    ) -> Result<Vec<ResourceTokenFootprint>, LibraryError> {
        crate::validate_resource_id_shape(resource_id)?;
        super::activity::validate_activity_string(bundle_digest, "bundle digest")?;
        super::query_vec(
            &self.connection,
            "SELECT resource_id, bundle_digest, harness, scope, target_identity,
                    primary_relative_path, tokenizer_profile, adapter_contract_version,
                    instruction_tokens, supporting_text_tokens, full_text_tokens,
                    excluded_file_count, computed_at_ms, listing_tokens, listing_chars
             FROM resource_token_footprints
             WHERE resource_id = ?1 AND bundle_digest = ?2
             ORDER BY computed_at_ms DESC, target_identity, primary_relative_path",
            params![resource_id, bundle_digest],
            "read current token footprints",
            |row| {
                Ok(ResourceTokenFootprint {
                    resource_id: row.get(0)?,
                    bundle_digest: row.get(1)?,
                    harness: row.get(2)?,
                    scope: row.get(3)?,
                    target_identity: row.get(4)?,
                    primary_relative_path: row.get(5)?,
                    tokenizer_profile: row.get(6)?,
                    adapter_contract_version: u32::try_from(row.get::<_, i64>(7)?).map_err(
                        |_| {
                            rusqlite::Error::FromSqlConversionFailure(
                                7,
                                rusqlite::types::Type::Integer,
                                "token renderer contract is outside u32 range".into(),
                            )
                        },
                    )?,
                    instruction_tokens: super::u64_from_i64_sql(row.get(8)?, 8)?,
                    supporting_text_tokens: super::u64_from_i64_sql(row.get(9)?, 9)?,
                    full_text_tokens: super::u64_from_i64_sql(row.get(10)?, 10)?,
                    excluded_file_count: u32::try_from(row.get::<_, i64>(11)?).map_err(|_| {
                        rusqlite::Error::FromSqlConversionFailure(
                            11,
                            rusqlite::types::Type::Integer,
                            "token excluded file count is outside u32 range".into(),
                        )
                    })?,
                    computed_at_ms: row.get(12)?,
                    listing_tokens: row
                        .get::<_, Option<i64>>(13)?
                        .map(|value| super::u64_from_i64_sql(value, 13))
                        .transpose()?,
                    listing_chars: row
                        .get::<_, Option<i64>>(14)?
                        .map(|value| super::u64_from_i64_sql(value, 14))
                        .transpose()?,
                })
            },
        )
    }

    pub fn has_missing_current_token_footprints(&self) -> Result<bool, LibraryError> {
        self.ensure_library_ready()?;
        self.connection
            .query_row(
                "SELECT EXISTS (
                     SELECT 1
                     FROM resources AS resource
                     WHERE resource.payload_json IS NOT NULL
                       AND NOT EXISTS (
                           SELECT 1
                           FROM resource_token_footprints AS footprint
                           JOIN resource_heads AS head
                             ON head.resource_id = footprint.resource_id
                           JOIN resource_revisions AS revision
                             ON revision.revision_id = head.revision_id
                            AND revision.bundle_digest = footprint.bundle_digest
                           WHERE footprint.resource_id = resource.id
                       )
                     LIMIT 1
                 )",
                [],
                |row| row.get::<_, bool>(0),
            )
            .context("check current token footprint coverage")
    }

    /// Counts the sessions each harness started within `window`, evaluated at `now_ms`.
    ///
    /// Only harnesses with at least one session appear, ordered by harness wire value. A harness
    /// absent from the result started none that were observed; whether that zero is complete
    /// depends on its observer coverage, which the caller reads separately.
    pub fn usage_session_counts(
        &self,
        window: ActivityWindow,
        now_ms: i64,
    ) -> Result<Vec<HarnessSessionCount>, LibraryError> {
        self.ensure_library_ready()?;
        super::query_vec(
            &self.connection,
            "SELECT harness, COUNT(*)
             FROM usage_sessions
             WHERE (?1 IS NULL OR started_at_ms >= ?1) AND started_at_ms <= ?2
             GROUP BY harness
             ORDER BY harness",
            params![window.cutoff_ms(now_ms), now_ms],
            "query usage session counts",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    super::u64_from_i64_sql(row.get(1)?, 1)?,
                ))
            },
        )?
        .into_iter()
        .map(|(harness, sessions)| {
            let harness = HarnessId::parse(&harness)
                .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            Ok(HarnessSessionCount { harness, sessions })
        })
        .collect()
    }

    /// The harness with the most recorded sessions started at or after `since_ms`; a tie goes to
    /// the one whose latest such session started last. `None` when there is none; rows naming a
    /// harness this build does not know are skipped.
    pub fn most_used_harness(&self, since_ms: i64) -> Result<Option<HarnessId>, LibraryError> {
        self.ensure_library_ready()?;
        let used_most = super::query_vec(
            &self.connection,
            "SELECT harness
             FROM usage_sessions
             WHERE started_at_ms >= ?1
             GROUP BY harness
             ORDER BY COUNT(*) DESC, MAX(started_at_ms) DESC, harness",
            params![since_ms],
            "query most used harness",
            |row| row.get::<_, String>(0),
        )?;
        Ok(used_most
            .iter()
            .find_map(|harness| HarnessId::parse(harness).ok()))
    }

    /// Reads all observer statuses so callers can derive honest cross-harness coverage.
    pub fn activity_observer_statuses(
        &self,
    ) -> Result<Vec<(String, String, String)>, LibraryError> {
        super::query_vec(
            &self.connection,
            "SELECT harness, source_id, status
             FROM activity_observer_cursors ORDER BY harness, source_id",
            [],
            "query activity observer statuses",
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
    }

    pub fn activity_observer_cursors(&self) -> Result<Vec<UsageCheckpoint>, LibraryError> {
        super::query_vec(
            &self.connection,
            "SELECT harness, source_id, observer_version, cursor_json, observing_since_ms,
                    last_scan_at_ms, status
             FROM activity_observer_cursors ORDER BY harness, source_id",
            [],
            "query activity observer cursors",
            observer_cursor_row,
        )?
        .into_iter()
        .map(decode_observer_cursor)
        .collect()
    }

    pub fn activity_observer_file_scans(&self) -> Result<Vec<UsageFileScanState>, LibraryError> {
        super::query_vec(
            &self.connection,
            "SELECT harness, source_id, relative_path, offset, device, inode, last_scanned_at_ms
             FROM activity_observer_file_scans
             ORDER BY harness, source_id, relative_path",
            [],
            "query activity observer file scans",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    super::u64_from_i64_sql(row.get(3)?, 3)?,
                    super::u64_from_i64_sql(row.get(4)?, 4)?,
                    super::u64_from_i64_sql(row.get(5)?, 5)?,
                    row.get::<_, i64>(6)?,
                ))
            },
        )?
        .into_iter()
        .map(
            |(harness, source_id, relative_path, offset, device, inode, last_scanned_at_ms)| {
                Ok(UsageFileScanState {
                    source: UsageSourceKey::new(
                        super::stored_harness(&harness)?,
                        UsageSourceId::try_new(source_id)
                            .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                    ),
                    relative_path: UsageChangedPath::try_new(relative_path)
                        .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                    offset,
                    device,
                    inode,
                    last_scanned_at_ms,
                })
            },
        )
        .collect()
    }

    fn decode_activity_summary_row(
        row: &rusqlite::Row<'_>,
        activity_window: ActivityWindow,
    ) -> rusqlite::Result<ResourceInsightSummary> {
        let load_count = row.get::<_, i64>(2)?;
        let token_sample_count = row.get::<_, i64>(3)?;
        let total_instruction_tokens = row.get::<_, i64>(4)?;
        let confirmed = row.get::<_, i64>(5)?;
        let harnesses_csv: Option<String> = row.get(6)?;
        let mut observed_harnesses: Vec<HarnessId> = harnesses_csv
            .as_deref()
            .into_iter()
            .flat_map(|csv| csv.split(','))
            .filter_map(|wire| HarnessId::parse(wire).ok())
            .collect();
        observed_harnesses.sort_by(|left, right| left.wire_value().cmp(right.wire_value()));
        Ok(ResourceInsightSummary {
            window: activity_window,
            first_observed_at_ms: row.get(0)?,
            last_observed_at_ms: row.get(1)?,
            load_count: u64::try_from(load_count).map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Integer,
                    "activity load count is negative".into(),
                )
            })?,
            token_sample_count: u64::try_from(token_sample_count).map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    3,
                    rusqlite::types::Type::Integer,
                    "activity token sample count is negative".into(),
                )
            })?,
            total_context_tokens: u64::try_from(total_instruction_tokens).map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    4,
                    rusqlite::types::Type::Integer,
                    "activity token total is negative".into(),
                )
            })?,
            average_tokens_per_load: (token_sample_count > 0).then(|| {
                u64::try_from(total_instruction_tokens).unwrap_or(0)
                    / u64::try_from(token_sample_count).unwrap_or(1)
            }),
            current_instruction_tokens: None,
            coverage: ActivityCoverage {
                observed_harnesses,
                confirmed_loads: u64::try_from(confirmed).unwrap_or(0),
                inferred_loads: u64::try_from(load_count.saturating_sub(confirmed)).unwrap_or(0),
                ..ActivityCoverage::default()
            },
        })
    }

    pub fn resource_activity_summary_at(
        &self,
        resource_id: &str,
        activity_window: ActivityWindow,
        harness: Option<&str>,
        now_ms: i64,
    ) -> Result<Option<ResourceInsightSummary>, LibraryError> {
        crate::validate_resource_id_shape(resource_id)?;
        self.ensure_library_ready()?;
        validate_harness(harness)?;
        let exists = self
            .connection
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM resources WHERE id = ?1)")
            .and_then(|mut statement| {
                statement.query_row(params![resource_id], |row| row.get::<_, i64>(0))
            })
            .context("check resource activity owner")?;
        if exists == 0 {
            return Ok(None);
        }
        let cutoff = activity_window.cutoff_ms(now_ms);
        let mut summary = self
            .connection
            .prepare_cached(
                "SELECT MIN(observed_at_ms), MAX(observed_at_ms), COUNT(*),
                        COUNT(instruction_tokens), COALESCE(SUM(instruction_tokens), 0),
                        COALESCE(SUM(confidence = 'confirmed'), 0),
                        GROUP_CONCAT(DISTINCT harness)
                 FROM resource_activity_events
                 WHERE resource_id = ?1
                   AND (?2 IS NULL OR observed_at_ms >= ?2)
                   AND observed_at_ms <= ?3
                   AND (?4 IS NULL OR harness = ?4)",
            )
            .and_then(|mut statement| {
                statement.query_row(params![resource_id, cutoff, now_ms, harness], |row| {
                    Self::decode_activity_summary_row(row, activity_window)
                })
            })
            .context("read resource activity summary")?;
        summary.current_instruction_tokens = self
            .connection
            .prepare_cached(
                "SELECT MAX(footprint.instruction_tokens)
                 FROM resource_token_footprints AS footprint
                 JOIN resource_heads AS head ON head.resource_id = footprint.resource_id
                 JOIN resource_revisions AS revision
                   ON revision.revision_id = head.revision_id
                 WHERE footprint.resource_id = ?1
                   AND revision.bundle_digest = footprint.bundle_digest",
            )
            .and_then(|mut statement| {
                statement.query_row(params![resource_id], |row| {
                    row.get::<_, Option<i64>>(0)?.map_or(Ok(None), |value| {
                        super::u64_from_i64_sql(value, 0).map(Some)
                    })
                })
            })
            .context("read current resource token footprint")?;
        Ok(Some(summary))
    }

    /// Reads bounded metadata-only activity events for one Resource.
    pub fn resource_activity_events(
        &self,
        resource_id: &str,
        activity_window: ActivityWindow,
        harness: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ActivityObservation>, LibraryError> {
        self.resource_activity_events_at(
            resource_id,
            activity_window,
            harness,
            limit,
            Utc::now().timestamp_millis(),
        )
    }

    pub fn resource_activity_events_at(
        &self,
        resource_id: &str,
        activity_window: ActivityWindow,
        harness: Option<&str>,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<ActivityObservation>, LibraryError> {
        crate::validate_resource_id_shape(resource_id)?;
        self.ensure_library_ready()?;
        validate_harness(harness)?;
        let cutoff = activity_window.cutoff_ms(now_ms);
        let limit = limit.clamp(1, MAX_ACTIVITY_EVENTS);
        super::query_vec(
            &self.connection,
            "SELECT event_key, resource_id, harness, source_id, scope, observed_at_ms, bundle_digest,
                    confidence, detection_method, instruction_tokens
             FROM resource_activity_events
             WHERE resource_id = ?1
               AND (?2 IS NULL OR observed_at_ms >= ?2)
               AND observed_at_ms <= ?3
               AND (?4 IS NULL OR harness = ?4)
             ORDER BY observed_at_ms DESC, event_key DESC
             LIMIT ?5",
            params![
                resource_id,
                cutoff,
                now_ms,
                harness,
                i64::try_from(limit).unwrap_or(i64::MAX)
            ],
            "query resource activity events",
            activity_event_row,
        )?
        .into_iter()
        .map(decode_activity_event)
        .collect()
    }

    pub fn resource_activity_days_at(
        &self,
        resource_id: &str,
        activity_window: ActivityWindow,
        harness: Option<&str>,
        now_ms: i64,
    ) -> Result<(Vec<ResourceActivityDay>, bool), LibraryError> {
        crate::validate_resource_id_shape(resource_id)?;
        self.ensure_library_ready()?;
        validate_harness(harness)?;
        let cutoff = activity_window.cutoff_ms(now_ms);
        let mut days = super::query_vec(
            &self.connection,
            "SELECT (observed_at_ms / ?1) * ?1 AS day_start_ms,
                    COUNT(*), COALESCE(SUM(instruction_tokens), 0)
             FROM resource_activity_events
             WHERE resource_id = ?2
               AND (?3 IS NULL OR observed_at_ms >= ?3)
               AND observed_at_ms <= ?4
               AND (?5 IS NULL OR harness = ?5)
             GROUP BY day_start_ms
             ORDER BY day_start_ms DESC
             LIMIT ?6",
            params![
                24_i64 * 60 * 60 * 1_000,
                resource_id,
                cutoff,
                now_ms,
                harness,
                i64::try_from(MAX_ACTIVITY_DAY_BUCKETS.saturating_add(1)).unwrap_or(i64::MAX),
            ],
            "query resource activity days",
            |row| {
                Ok(ResourceActivityDay {
                    day_start_ms: row.get(0)?,
                    load_count: super::u64_from_i64_sql(row.get(1)?, 1)?,
                    instruction_tokens: super::u64_from_i64_sql(row.get(2)?, 2)?,
                })
            },
        )?;
        let truncated = days.len() > MAX_ACTIVITY_DAY_BUCKETS;
        days.truncate(MAX_ACTIVITY_DAY_BUCKETS);
        Ok((days, truncated))
    }
}

/// Selects the per-load footprint of an activity event: the event's Resource and harness at the
/// observed bundle digest, or the Resource's head digest when the adapter observed none. A
/// footprint in the event's own scope wins; otherwise, and among equals, the largest estimate
/// wins, so the choice is deterministic. The v28 upgrade backfills older events with the same
/// rule ([`super::schema`]).
const EVENT_FOOTPRINT_QUERY: &str = "
    SELECT footprint.instruction_tokens, footprint.tokenizer_profile
    FROM resource_token_footprints AS footprint
    JOIN resource_heads AS head ON head.resource_id = footprint.resource_id
    JOIN resource_revisions AS revision ON revision.revision_id = head.revision_id
    WHERE footprint.resource_id = ?1
      AND footprint.harness = ?2
      AND footprint.bundle_digest = COALESCE(?3, revision.bundle_digest)
    ORDER BY (footprint.scope IS ?4) DESC, footprint.instruction_tokens DESC,
             footprint.tokenizer_profile
    LIMIT 1";

const fn confidence_wire(confidence: ActivityConfidence) -> &'static str {
    match confidence {
        ActivityConfidence::Confirmed => "confirmed",
        ActivityConfidence::Inferred => "inferred",
    }
}

/// Returns the per-load tokens to store for `event`: the adapter's own estimate when it gave one,
/// else the current rendered footprint, else unknown (`NULL`, never zero).
fn load_tokens_for_event(
    transaction: &rusqlite::Transaction<'_>,
    event: &ActivityObservation,
) -> Result<(Option<i64>, Option<String>), LibraryError> {
    if let Some(value) = event.instruction_tokens {
        return Ok((
            Some(super::sqlite_integer(
                value,
                "activity event instruction tokens",
            )?),
            None,
        ));
    }
    let footprint = transaction
        .prepare_cached(EVENT_FOOTPRINT_QUERY)
        .context("prepare activity event footprint")?
        .query_row(
            params![
                event.resource_id.as_str(),
                event.harness.wire_value(),
                event.bundle_digest,
                event.scope.map(Scope::wire_value)
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .context("read activity event footprint")?;
    Ok(footprint.map_or((None, None), |(tokens, profile)| {
        (Some(tokens), Some(profile))
    }))
}

fn history_start_ms_from_connection(
    connection: &rusqlite::Connection,
) -> Result<Option<i64>, LibraryError> {
    super::meta_get(connection, super::ACTIVITY_HISTORY_START_KEY)
        .context("read activity history baseline")?
        .map(|value| super::activity::parse_activity_history_start_ms(&value))
        .transpose()
}

fn validate_harness(harness: Option<&str>) -> Result<(), LibraryError> {
    if let Some(harness) = harness {
        super::activity::validate_activity_string(harness, "harness")?;
    }
    Ok(())
}

type ObserverCursorRow = (String, String, u32, String, i64, Option<i64>, String);

fn observer_cursor_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ObserverCursorRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        u32::try_from(row.get::<_, i64>(2)?).map_err(|_| {
            rusqlite::Error::FromSqlConversionFailure(
                2,
                rusqlite::types::Type::Integer,
                "observer version is outside u32 range".into(),
            )
        })?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
    ))
}

fn decode_observer_cursor(
    (harness, source_id, observer_version, cursor, observing_since_ms, last_scan_at_ms, status): ObserverCursorRow,
) -> Result<UsageCheckpoint, LibraryError> {
    let harness = super::stored_harness(&harness)?;
    let source_id = UsageSourceId::try_new(source_id)
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let coverage = match status.as_str() {
        "complete" => UsageSourceCoverage::Complete {
            available_since_ms: Some(observing_since_ms),
            covered_through_ms: last_scan_at_ms.ok_or_else(|| {
                LibraryError::Invalid("complete activity checkpoint has no high-water mark".into())
            })?,
        },
        "partial" => UsageSourceCoverage::Partial {
            available_since_ms: Some(observing_since_ms),
            covered_through_ms: last_scan_at_ms,
            reason: UsageCoverageReason::Bounded,
        },
        "unavailable" => UsageSourceCoverage::Unavailable {
            reason: UsageCoverageReason::SourceUnreadable,
        },
        "unsupported" => UsageSourceCoverage::Unsupported,
        status => {
            return Err(LibraryError::Invalid(format!(
                "unknown activity coverage status {status}"
            )));
        }
    };
    Ok(UsageCheckpoint {
        source: UsageSourceKey::new(harness, source_id),
        observer_version,
        cursor,
        observing_since_ms,
        last_scan_at_ms,
        coverage,
    })
}

type ActivityEventRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    i64,
    Option<String>,
    String,
    String,
    Option<u64>,
);

fn activity_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ActivityEventRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
        row.get::<_, Option<i64>>(9)?
            .map(|value| super::u64_from_i64_sql(value, 9))
            .transpose()?,
    ))
}

fn decode_activity_event(
    (
        event_key,
        resource_id,
        harness,
        source_id,
        scope,
        observed_at_ms,
        bundle_digest,
        confidence,
        detection_method,
        instruction_tokens,
    ): ActivityEventRow,
) -> Result<ActivityObservation, LibraryError> {
    let confidence = match confidence.as_str() {
        "confirmed" => ActivityConfidence::Confirmed,
        "inferred" => ActivityConfidence::Inferred,
        other => {
            return Err(LibraryError::Invalid(format!(
                "indexed activity confidence {other} is invalid"
            )));
        }
    };
    Ok(ActivityObservation {
        event_key,
        resource_id: ResourceId::try_new(resource_id)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?,
        harness: super::stored_harness(&harness)?,
        source_id: UsageSourceId::try_new(source_id)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?,
        scope: scope.as_deref().map(super::stored_scope).transpose()?,
        observed_at_ms,
        bundle_digest,
        confidence,
        detection_method,
        instruction_tokens,
    })
}
