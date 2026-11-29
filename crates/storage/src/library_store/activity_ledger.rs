//! Activity and Usage persistence for one local Library.
//!
//! Activity observations, observer checkpoints, and rendered token footprints share one
//! transaction and one set of validation rules. This module implements the
//! [`super::LibraryStore`] activity entry points and owns their `SQLite` query shapes and decoders.

use super::{
    ActivityObserverCursor, ActivityObserverFileScan, ActivityWindow, LibraryError, LibraryStore,
    MAX_ACTIVITY_DAY_BUCKETS, MAX_ACTIVITY_EVENTS, ResourceActivityDay, ResourceActivityEvent,
    ResourceTokenFootprint, UsageSessionModelRecord, UsageSessionOfferRecord, UsageSessionRecord,
};
use chrono::Utc;
use domain::harness::HarnessId;
use engine::insights::activity::{ActivityCoverage, HarnessSessionCount, ResourceInsightSummary};
use engine::insights::models_seen::{HarnessModelsSeen, MAX_MODELS_SEEN_PER_HARNESS};
use rusqlite::{OptionalExtension as _, params};

impl LibraryStore {
    /// Records a batch of deduplicated activity observations and, optionally, the observer cursor
    /// that produced them in one `SQLite` transaction.
    ///
    /// Event keys are the idempotency boundary. Replaying a batch after a crash is safe: existing
    /// keys are ignored and the cursor is advanced atomically with the inserts.
    ///
    /// # Errors
    ///
    /// Returns a storage error when an event, cursor, or transaction is invalid.
    pub fn record_activity_events(
        &mut self,
        events: &[ResourceActivityEvent],
        cursor: Option<&ActivityObserverCursor>,
    ) -> Result<usize, LibraryError> {
        self.record_activity_batch(events, &[], &[], &[], cursor, &[])
    }

    /// Records observations, the sessions they were read with, the Resources those sessions
    /// offered and the models they ran on, a source cursor, and its returned bounded file-state
    /// metadata atomically.
    ///
    /// An event without its own per-load token estimate takes the current footprint's
    /// ([`load_tokens_for_event`]). Session keys are kept once, so a rescanned transcript never
    /// counts twice; so are offers, per session and Resource, and models, per session and model.
    /// An offer of a Resource the Library no longer holds is dropped, as is an offer or model of
    /// a session not recorded. Events and sessions before the history baseline are skipped. A
    /// cursor whose observer version is newer than the stored one first drops the source's
    /// recorded events: newer rules read its history again. Returns how many events and sessions
    /// were newly recorded.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the events, sessions, cursor, file metadata, or transaction
    /// is invalid.
    #[allow(clippy::too_many_lines)]
    pub fn record_activity_batch(
        &mut self,
        events: &[ResourceActivityEvent],
        sessions: &[UsageSessionRecord],
        offers: &[UsageSessionOfferRecord],
        models: &[UsageSessionModelRecord],
        cursor: Option<&ActivityObserverCursor>,
        file_scans: &[ActivityObserverFileScan],
    ) -> Result<usize, LibraryError> {
        self.ensure_library_ready()?;
        super::activity::validate_activity_events(events)?;
        super::activity::validate_usage_sessions(sessions)?;
        super::activity::validate_usage_session_offers(offers)?;
        super::activity::validate_usage_session_models(models)?;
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
            .map_err(|source| super::sqlite_error("begin activity event publication", source))?;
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
                        cursor.harness,
                        cursor.source_id,
                        i64::from(cursor.observer_version),
                    ],
                )
                .map_err(|source| {
                    super::sqlite_error("drop activity recorded by older observer rules", source)
                })?;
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
            .map_err(|source| super::sqlite_error("record activity event", source))?;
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
                        event.resource_id,
                        event.harness,
                        event.source_id,
                        event.scope,
                        event.observed_at_ms,
                        event.bundle_digest,
                        event.confidence,
                        event.detection_method,
                        instruction_tokens,
                        tokenizer_profile,
                        event.adapter_contract_version.map(i64::from),
                    ])
                    .map_err(|source| super::sqlite_error("record activity event", source))?,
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
                            session.harness,
                            session.source_id,
                            session.started_at_ms,
                        ])
                    })
                    .map_err(|source| super::sqlite_error("record usage session", source))?,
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
                    statement.execute(params![offer.session_key, offer.resource_id])
                })
                .map_err(|source| super::sqlite_error("record usage session offer", source))?;
        }
        for model in models {
            transaction
                .prepare_cached(
                    "INSERT INTO usage_session_models (session_key, model)
                     SELECT ?1, ?2
                     WHERE EXISTS (SELECT 1 FROM usage_sessions WHERE session_key = ?1)
                     ON CONFLICT (session_key, model) DO NOTHING",
                )
                .and_then(|mut statement| {
                    statement.execute(params![model.session_key, model.model])
                })
                .map_err(|source| super::sqlite_error("record usage session model", source))?;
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
                        cursor.harness,
                        cursor.source_id,
                        i64::from(cursor.observer_version),
                        cursor.cursor_json,
                        cursor.observing_since_ms,
                        cursor.last_scan_at_ms,
                        cursor.status,
                    ],
                )
                .map_err(|source| super::sqlite_error("record activity observer cursor", source))?;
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
                .map_err(|source| {
                    super::sqlite_error("record activity observer file scan", source)
                })?;
            for file_scan in file_scans {
                record_scan
                    .execute(params![
                        file_scan.harness,
                        file_scan.source_id,
                        file_scan.relative_path,
                        super::sqlite_integer(file_scan.offset, "activity file scan offset")?,
                        super::sqlite_integer(file_scan.device, "activity file scan device")?,
                        super::sqlite_integer(file_scan.inode, "activity file scan inode")?,
                        file_scan.last_scanned_at_ms,
                    ])
                    .map_err(|source| {
                        super::sqlite_error("record activity observer file scan", source)
                    })?;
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
                        cursor.harness,
                        cursor.source_id,
                        i64::try_from(super::MAX_ACTIVITY_FILE_SCANS).unwrap_or(i64::MAX),
                    ],
                )
                .map_err(|source| {
                    super::sqlite_error("prune activity observer file scans", source)
                })?;
        }
        transaction
            .commit()
            .map_err(|source| super::sqlite_error("commit activity event publication", source))?;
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
    ///
    /// # Errors
    ///
    /// Returns a storage validation error for a negative timestamp or when the transaction cannot
    /// commit.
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
            .map_err(|source| super::sqlite_error("begin activity history clear", source))?;
        let existing_start_ms = history_start_ms_from_connection(&transaction)?;
        if let Some(effective_at_ms) =
            existing_start_ms.filter(|existing| effective_at_ms <= *existing)
        {
            transaction.commit().map_err(|source| {
                super::sqlite_error("commit idempotent activity history clear", source)
            })?;
            return Ok((0, effective_at_ms));
        }
        let events_removed = transaction
            .execute("DELETE FROM resource_activity_events", [])
            .map_err(|source| super::sqlite_error("delete activity history", source))?;
        transaction
            .execute("DELETE FROM activity_observer_cursors", [])
            .map_err(|source| super::sqlite_error("clear activity observer cursors", source))?;
        transaction
            .execute("DELETE FROM activity_observer_file_scans", [])
            .map_err(|source| super::sqlite_error("clear activity observer file scans", source))?;
        transaction
            .execute("DELETE FROM usage_sessions", [])
            .map_err(|source| super::sqlite_error("clear usage sessions", source))?;
        transaction
            .execute("DELETE FROM usage_session_offers", [])
            .map_err(|source| super::sqlite_error("clear usage session offers", source))?;
        transaction
            .execute("DELETE FROM usage_session_models", [])
            .map_err(|source| super::sqlite_error("clear usage session models", source))?;
        transaction
            .execute("DELETE FROM usage_context_snapshots", [])
            .map_err(|source| super::sqlite_error("clear context snapshots", source))?;
        super::meta_set(
            &transaction,
            super::ACTIVITY_HISTORY_START_KEY,
            &effective_at_ms.to_string(),
        )
        .map_err(|source| super::sqlite_error("record activity history baseline", source))?;
        transaction
            .commit()
            .map_err(|source| super::sqlite_error("commit activity history clear", source))?;
        Ok((events_removed, effective_at_ms))
    }

    /// Reads the library-wide activity collection baseline, if history has been cleared.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the baseline metadata is malformed or cannot be read.
    pub fn activity_history_start_ms(&self) -> Result<Option<i64>, LibraryError> {
        history_start_ms_from_connection(&self.connection)
    }

    /// Upserts cached token footprints in one bounded transaction.
    ///
    /// # Errors
    ///
    /// Returns a storage error when a footprint is invalid or the transaction cannot commit.
    pub fn upsert_token_footprints(
        &mut self,
        footprints: &[ResourceTokenFootprint],
    ) -> Result<usize, LibraryError> {
        self.ensure_library_ready()?;
        super::activity::validate_token_footprints(footprints)?;
        let transaction = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|source| super::sqlite_error("begin token footprint publication", source))?;
        let written =
            super::activity::upsert_token_footprints_in_transaction(&transaction, footprints)?;
        transaction
            .commit()
            .map_err(|source| super::sqlite_error("commit token footprint publication", source))?;
        Ok(written)
    }

    /// Replaces all cached footprints for the current revision of each listed Resource.
    ///
    /// Unlike [`Self::upsert_token_footprints`], this removes rows for Targets that are no longer
    /// available so a stale Target cannot inflate the current footprint projection. The delete
    /// and upsert share one transaction.
    ///
    /// # Errors
    ///
    /// Returns a storage error when a Resource identity is invalid or the transaction cannot
    /// commit.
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
            .map_err(|source| {
                super::sqlite_error("begin current token footprint replacement", source)
            })?;
        {
            let mut stale_revision_statement = transaction
                .prepare_cached(
                    "DELETE FROM resource_token_footprints
                     WHERE resource_id = ?1 AND bundle_digest <> ?2",
                )
                .map_err(|source| {
                    super::sqlite_error("prepare stale revision footprint pruning", source)
                })?;
            let mut current_revision_statement = transaction
                .prepare_cached(
                    "DELETE FROM resource_token_footprints
                     WHERE resource_id = ?1 AND bundle_digest = ?2",
                )
                .map_err(|source| super::sqlite_error("prepare token footprint pruning", source))?;
            for (resource_id, bundle_digest) in resource_bundles {
                stale_revision_statement
                    .execute(params![resource_id, bundle_digest])
                    .map_err(|source| {
                        super::sqlite_error("prune stale revision footprints", source)
                    })?;
                current_revision_statement
                    .execute(params![resource_id, bundle_digest])
                    .map_err(|source| {
                        super::sqlite_error("prune unavailable token footprints", source)
                    })?;
            }
        }
        let written =
            super::activity::upsert_token_footprints_in_transaction(&transaction, footprints)?;
        transaction.commit().map_err(|source| {
            super::sqlite_error("commit current token footprint replacement", source)
        })?;
        Ok(written)
    }

    /// Reads all cached footprints for the current canonical revision of one Resource.
    ///
    /// The caller can select an exact Target identity and renderer key without rendering the
    /// canonical bundle again. Multiple rows are retained when a renderer changes its primary
    /// path; callers should select the newest row for an exact Target identity.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Resource identity or indexed query is invalid.
    pub fn current_token_footprints(
        &self,
        resource_id: &str,
        bundle_digest: &str,
    ) -> Result<Vec<ResourceTokenFootprint>, LibraryError> {
        crate::validate_resource_id_shape(resource_id)?;
        super::activity::validate_activity_string(bundle_digest, "bundle digest")?;
        self.connection
            .prepare_cached(
                "SELECT resource_id, bundle_digest, harness, scope, target_identity,
                        primary_relative_path, tokenizer_profile, adapter_contract_version,
                        instruction_tokens, supporting_text_tokens, full_text_tokens,
                        excluded_file_count, computed_at_ms, listing_tokens, listing_chars
                 FROM resource_token_footprints
                 WHERE resource_id = ?1 AND bundle_digest = ?2
                 ORDER BY computed_at_ms DESC, target_identity, primary_relative_path",
            )
            .map_err(|source| super::sqlite_error("prepare current token footprint query", source))?
            .query_map(params![resource_id, bundle_digest], |row| {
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
            })
            .map_err(|source| super::sqlite_error("read current token footprints", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| super::sqlite_error("decode current token footprints", source))
    }

    /// Returns whether any indexed Resource lacks a token footprint for its current revision.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the indexed query cannot be executed.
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
            .map_err(|source| super::sqlite_error("check current token footprint coverage", source))
    }

    /// Counts the sessions each harness started within `window`, evaluated at `now_ms`.
    ///
    /// Only harnesses with at least one session appear, ordered by harness wire value. A harness
    /// absent from the result started none that were observed; whether that zero is complete
    /// depends on its observer coverage, which the caller reads separately.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the session table cannot be read or names an invalid
    /// harness.
    pub fn usage_session_counts(
        &self,
        window: ActivityWindow,
        now_ms: i64,
    ) -> Result<Vec<HarnessSessionCount>, LibraryError> {
        self.ensure_library_ready()?;
        self.connection
            .prepare_cached(
                "SELECT harness, COUNT(*)
                 FROM usage_sessions
                 WHERE (?1 IS NULL OR started_at_ms >= ?1) AND started_at_ms <= ?2
                 GROUP BY harness
                 ORDER BY harness",
            )
            .map_err(|source| super::sqlite_error("prepare usage session counts", source))?
            .query_map(params![window.cutoff_ms(now_ms), now_ms], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    super::u64_from_i64_sql(row.get(1)?, 1)?,
                ))
            })
            .map_err(|source| super::sqlite_error("query usage session counts", source))?
            .map(|row| {
                let (harness, sessions) = row
                    .map_err(|source| super::sqlite_error("decode usage session count", source))?;
                let harness = HarnessId::parse(&harness)
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?;
                Ok(HarnessSessionCount { harness, sessions })
            })
            .collect()
    }

    /// The models each harness's recorded sessions ran on, and the harness used most since
    /// `since_ms`.
    ///
    /// A harness's models are ordered by the latest start of a session that ran each, recent
    /// first (ties by model id), at most [`MAX_MODELS_SEEN_PER_HARNESS`]. The harness used most
    /// started the most sessions at or after `since_ms`; a tie goes to the one whose latest such
    /// session started last. Rows naming a harness this build does not know are skipped.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the session tables cannot be read.
    pub fn harness_models_seen(&self, since_ms: i64) -> Result<HarnessModelsSeen, LibraryError> {
        self.ensure_library_ready()?;
        let mut seen = HarnessModelsSeen::default();
        let models = self
            .connection
            .prepare_cached(
                "SELECT harness, model FROM (
                     SELECT session.harness AS harness, used.model AS model,
                            ROW_NUMBER() OVER (
                                PARTITION BY session.harness
                                ORDER BY MAX(session.started_at_ms) DESC, used.model
                            ) AS position
                     FROM usage_session_models AS used
                     JOIN usage_sessions AS session ON session.session_key = used.session_key
                     GROUP BY session.harness, used.model
                 )
                 WHERE position <= ?1
                 ORDER BY harness, position",
            )
            .map_err(|source| super::sqlite_error("prepare harness models seen", source))?
            .query_map(
                params![i64::try_from(MAX_MODELS_SEEN_PER_HARNESS).unwrap_or(i64::MAX)],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(|source| super::sqlite_error("query harness models seen", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| super::sqlite_error("decode harness model seen", source))?;
        for (harness, model) in models {
            if let Ok(harness) = HarnessId::parse(&harness) {
                seen.models.entry(harness).or_default().push(model);
            }
        }
        let used_most = self
            .connection
            .prepare_cached(
                "SELECT harness
                 FROM usage_sessions
                 WHERE started_at_ms >= ?1
                 GROUP BY harness
                 ORDER BY COUNT(*) DESC, MAX(started_at_ms) DESC, harness",
            )
            .map_err(|source| super::sqlite_error("prepare most used harness", source))?
            .query_map(params![since_ms], |row| row.get::<_, String>(0))
            .map_err(|source| super::sqlite_error("query most used harness", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| super::sqlite_error("decode most used harness", source))?;
        seen.most_used = used_most
            .iter()
            .find_map(|harness| HarnessId::parse(harness).ok());
        Ok(seen)
    }

    /// Reads all observer statuses so callers can derive honest cross-harness coverage.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the cursor table cannot be read.
    pub fn activity_observer_statuses(
        &self,
    ) -> Result<Vec<(String, String, String)>, LibraryError> {
        self.connection
            .prepare(
                "SELECT harness, source_id, status
                 FROM activity_observer_cursors ORDER BY harness, source_id",
            )
            .map_err(|source| super::sqlite_error("prepare activity observer statuses", source))?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|source| super::sqlite_error("query activity observer statuses", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| super::sqlite_error("decode activity observer statuses", source))
    }

    /// Reads every per-source observer checkpoint.
    ///
    /// # Errors
    ///
    /// Returns a storage error when a checkpoint cannot be decoded.
    pub fn activity_observer_cursors(&self) -> Result<Vec<ActivityObserverCursor>, LibraryError> {
        self.connection
            .prepare(
                "SELECT harness, source_id, observer_version, cursor_json, observing_since_ms,
                        last_scan_at_ms, status
                 FROM activity_observer_cursors ORDER BY harness, source_id",
            )
            .map_err(|source| super::sqlite_error("prepare activity observer cursors", source))?
            .query_map([], observer_cursor_from_row)
            .map_err(|source| super::sqlite_error("query activity observer cursors", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| super::sqlite_error("decode activity observer cursors", source))
    }

    /// Reads every persisted source-local file scan state.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the file-scan ledger cannot be queried or decoded.
    pub fn activity_observer_file_scans(
        &self,
    ) -> Result<Vec<ActivityObserverFileScan>, LibraryError> {
        self
            .connection
            .prepare(
                "SELECT harness, source_id, relative_path, offset, device, inode, last_scanned_at_ms
                 FROM activity_observer_file_scans
                 ORDER BY harness, source_id, relative_path",
            )
            .map_err(|source| super::sqlite_error("prepare activity observer file scans", source))?
            .query_map([], |row| {
                Ok(ActivityObserverFileScan {
                    harness: row.get(0)?,
                    source_id: row.get(1)?,
                    relative_path: row.get(2)?,
                    offset: super::u64_from_i64_sql(row.get(3)?, 3)?,
                    device: super::u64_from_i64_sql(row.get(4)?, 4)?,
                    inode: super::u64_from_i64_sql(row.get(5)?, 5)?,
                    last_scanned_at_ms: row.get(6)?,
                })
            })
            .map_err(|source| super::sqlite_error("query activity observer file scans", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| super::sqlite_error("decode activity observer file scans", source))
    }

    /// Reads complete confidence and harness coverage aggregates against one captured clock.
    fn resource_activity_coverage_at(
        &self,
        resource_id: &str,
        activity_window: ActivityWindow,
        harness: Option<&str>,
        now_ms: i64,
    ) -> Result<(u64, u64, Vec<String>), LibraryError> {
        let cutoff = activity_window.cutoff_ms(now_ms);
        let (total, confirmed) = self
            .connection
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(confidence = 'confirmed'), 0)
                 FROM resource_activity_events
                 WHERE resource_id = ?1
                   AND (?2 IS NULL OR observed_at_ms >= ?2)
                   AND observed_at_ms <= ?3
                   AND (?4 IS NULL OR harness = ?4)",
                params![resource_id, cutoff, now_ms, harness],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .map_err(|source| super::sqlite_error("read resource activity coverage", source))?;
        let mut harnesses = self
            .connection
            .prepare(
                "SELECT DISTINCT harness
                 FROM resource_activity_events
                 WHERE resource_id = ?1
                   AND (?2 IS NULL OR observed_at_ms >= ?2)
                   AND observed_at_ms <= ?3
                   AND (?4 IS NULL OR harness = ?4)
                 ORDER BY harness",
            )
            .map_err(|source| {
                super::sqlite_error("prepare resource activity harness coverage", source)
            })?
            .query_map(params![resource_id, cutoff, now_ms, harness], |row| {
                row.get(0)
            })
            .map_err(|source| {
                super::sqlite_error("query resource activity harness coverage", source)
            })?
            .collect::<Result<Vec<String>, _>>()
            .map_err(|source| {
                super::sqlite_error("decode resource activity harness coverage", source)
            })?;
        harnesses.shrink_to_fit();
        Ok((
            u64::try_from(confirmed).unwrap_or(0),
            u64::try_from(total.saturating_sub(confirmed)).unwrap_or(0),
            harnesses,
        ))
    }

    /// Returns an activity summary evaluated against one captured clock value.
    ///
    /// The coverage status depends on the usage observers and is left for the caller to decide.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Resource identity, harness lens, or query is invalid.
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
        let cutoff = activity_window.cutoff_ms(now_ms);
        let mut summary = self
            .connection
            .query_row(
                "SELECT MIN(observed_at_ms), MAX(observed_at_ms), COUNT(*),
                        COUNT(instruction_tokens), COALESCE(SUM(instruction_tokens), 0)
                 FROM resource_activity_events
                 WHERE resource_id = ?1
                   AND (?2 IS NULL OR observed_at_ms >= ?2)
                   AND observed_at_ms <= ?3
                   AND (?4 IS NULL OR harness = ?4)",
                params![resource_id, cutoff, now_ms, harness],
                |row| {
                    let load_count = row.get::<_, i64>(2)?;
                    let token_sample_count = row.get::<_, i64>(3)?;
                    let total_instruction_tokens = row.get::<_, i64>(4)?;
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
                        total_context_tokens: u64::try_from(total_instruction_tokens).map_err(
                            |_| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    4,
                                    rusqlite::types::Type::Integer,
                                    "activity token total is negative".into(),
                                )
                            },
                        )?,
                        average_tokens_per_load: (token_sample_count > 0).then(|| {
                            u64::try_from(total_instruction_tokens).unwrap_or(0)
                                / u64::try_from(token_sample_count).unwrap_or(1)
                        }),
                        current_instruction_tokens: None,
                        coverage: ActivityCoverage::default(),
                    })
                },
            )
            .map_err(|source| super::sqlite_error("read resource activity summary", source))?;
        let (confirmed_loads, inferred_loads, observed_harnesses) =
            self.resource_activity_coverage_at(resource_id, activity_window, harness, now_ms)?;
        summary.coverage = ActivityCoverage {
            observed_harnesses: observed_harnesses
                .iter()
                .filter_map(|harness| HarnessId::parse(harness).ok())
                .collect(),
            confirmed_loads,
            inferred_loads,
            ..ActivityCoverage::default()
        };
        let exists = self
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM resources WHERE id = ?1)",
                params![resource_id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|source| super::sqlite_error("check resource activity owner", source))?;
        summary.current_instruction_tokens = self
            .connection
            .query_row(
                "SELECT MAX(footprint.instruction_tokens)
                 FROM resource_token_footprints AS footprint
                 JOIN resource_heads AS head ON head.resource_id = footprint.resource_id
                 JOIN resource_revisions AS revision
                   ON revision.revision_id = head.revision_id
                 WHERE footprint.resource_id = ?1
                   AND revision.bundle_digest = footprint.bundle_digest",
                params![resource_id],
                |row| {
                    row.get::<_, Option<i64>>(0)?.map_or(Ok(None), |value| {
                        super::u64_from_i64_sql(value, 0).map(Some)
                    })
                },
            )
            .map_err(|source| {
                super::sqlite_error("read current resource token footprint", source)
            })?;
        Ok((exists != 0).then_some(summary))
    }

    /// Reads bounded metadata-only activity events for one Resource. The caller can map these
    /// storage records into the engine's typed confidence/harness model without exposing prompt
    /// or transcript contents to the storage layer.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Resource identity, harness lens, or query is invalid.
    pub fn resource_activity_events(
        &self,
        resource_id: &str,
        activity_window: ActivityWindow,
        harness: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ResourceActivityEvent>, LibraryError> {
        self.resource_activity_events_at(
            resource_id,
            activity_window,
            harness,
            limit,
            Utc::now().timestamp_millis(),
        )
    }

    /// Reads bounded activity events against one captured clock value.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Resource identity, harness lens, or query is invalid.
    pub fn resource_activity_events_at(
        &self,
        resource_id: &str,
        activity_window: ActivityWindow,
        harness: Option<&str>,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<ResourceActivityEvent>, LibraryError> {
        crate::validate_resource_id_shape(resource_id)?;
        self.ensure_library_ready()?;
        validate_harness(harness)?;
        let cutoff = activity_window.cutoff_ms(now_ms);
        let limit = limit.clamp(1, MAX_ACTIVITY_EVENTS);
        self
            .connection
            .prepare(
                "SELECT event_key, resource_id, harness, source_id, scope, observed_at_ms, bundle_digest,
                        confidence, detection_method, instruction_tokens, tokenizer_profile,
                        adapter_contract_version
                 FROM resource_activity_events
                 WHERE resource_id = ?1
                   AND (?2 IS NULL OR observed_at_ms >= ?2)
                   AND observed_at_ms <= ?3
                   AND (?4 IS NULL OR harness = ?4)
                 ORDER BY observed_at_ms DESC, event_key DESC
                 LIMIT ?5",
            )
            .map_err(|source| super::sqlite_error("prepare resource activity events", source))?
            .query_map(
                params![
                    resource_id,
                    cutoff,
                    now_ms,
                    harness,
                    i64::try_from(limit).unwrap_or(i64::MAX)
                ],
                activity_event_from_row,
            )
            .map_err(|source| super::sqlite_error("query resource activity events", source))?
            .map(|event| event.map_err(|source| super::sqlite_error("decode resource activity event", source)))
            .collect()
    }

    /// Reads complete UTC-day activity aggregates without the bounded event-detail limit.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Resource identity, harness lens, or query is invalid.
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
        self.connection
            .prepare(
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
            )
            .map_err(|source| super::sqlite_error("prepare resource activity day query", source))?
            .query_map(
                params![
                    24_i64 * 60 * 60 * 1_000,
                    resource_id,
                    cutoff,
                    now_ms,
                    harness,
                    i64::try_from(MAX_ACTIVITY_DAY_BUCKETS.saturating_add(1)).unwrap_or(i64::MAX),
                ],
                |row| {
                    Ok(ResourceActivityDay {
                        day_start_ms: row.get(0)?,
                        load_count: super::u64_from_i64_sql(row.get(1)?, 1)?,
                        instruction_tokens: super::u64_from_i64_sql(row.get(2)?, 2)?,
                    })
                },
            )
            .map_err(|source| super::sqlite_error("query resource activity days", source))?
            .map(|day| {
                day.map_err(|source| super::sqlite_error("decode resource activity day", source))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(|mut days| {
                let truncated = days.len() > MAX_ACTIVITY_DAY_BUCKETS;
                days.truncate(MAX_ACTIVITY_DAY_BUCKETS);
                (days, truncated)
            })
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

/// Returns the per-load tokens to store for `event`: the adapter's own estimate when it gave one,
/// else the current rendered footprint, else unknown (`NULL`, never zero).
fn load_tokens_for_event(
    transaction: &rusqlite::Transaction<'_>,
    event: &ResourceActivityEvent,
) -> Result<(Option<i64>, Option<String>), LibraryError> {
    if let Some(value) = event.instruction_tokens {
        return Ok((
            Some(super::sqlite_integer(
                value,
                "activity event instruction tokens",
            )?),
            event.tokenizer_profile.clone(),
        ));
    }
    let footprint = transaction
        .prepare_cached(EVENT_FOOTPRINT_QUERY)
        .map_err(|source| super::sqlite_error("prepare activity event footprint", source))?
        .query_row(
            params![
                event.resource_id,
                event.harness,
                event.bundle_digest,
                event.scope
            ],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(|source| super::sqlite_error("read activity event footprint", source))?;
    Ok(footprint.map_or_else(
        || (None, event.tokenizer_profile.clone()),
        |(tokens, profile)| (Some(tokens), Some(profile)),
    ))
}

fn history_start_ms_from_connection(
    connection: &rusqlite::Connection,
) -> Result<Option<i64>, LibraryError> {
    super::meta_get(connection, super::ACTIVITY_HISTORY_START_KEY)
        .map_err(|source| super::sqlite_error("read activity history baseline", source))?
        .map(|value| super::activity::parse_activity_history_start_ms(&value))
        .transpose()
}

fn validate_harness(harness: Option<&str>) -> Result<(), LibraryError> {
    if let Some(harness) = harness {
        super::activity::validate_activity_string(harness, "harness")?;
    }
    Ok(())
}

fn observer_cursor_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ActivityObserverCursor> {
    Ok(ActivityObserverCursor {
        harness: row.get(0)?,
        source_id: row.get(1)?,
        observer_version: u32::try_from(row.get::<_, i64>(2)?).map_err(|_| {
            rusqlite::Error::FromSqlConversionFailure(
                2,
                rusqlite::types::Type::Integer,
                "observer version is outside u32 range".into(),
            )
        })?,
        cursor_json: row.get(3)?,
        observing_since_ms: row.get(4)?,
        last_scan_at_ms: row.get(5)?,
        status: row.get(6)?,
    })
}

fn activity_event_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ResourceActivityEvent> {
    Ok(ResourceActivityEvent {
        event_key: row.get(0)?,
        resource_id: row.get(1)?,
        harness: row.get(2)?,
        source_id: row.get(3)?,
        scope: row.get(4)?,
        observed_at_ms: row.get(5)?,
        bundle_digest: row.get(6)?,
        confidence: row.get(7)?,
        detection_method: row.get(8)?,
        instruction_tokens: row
            .get::<_, Option<i64>>(9)?
            .map(|value| super::u64_from_i64_sql(value, 9))
            .transpose()?,
        tokenizer_profile: row.get(10)?,
        adapter_contract_version: row
            .get::<_, Option<i64>>(11)?
            .map(|value| {
                u32::try_from(value).map_err(|_| {
                    rusqlite::Error::FromSqlConversionFailure(
                        11,
                        rusqlite::types::Type::Integer,
                        "adapter contract version is outside u32 range".into(),
                    )
                })
            })
            .transpose()?,
    })
}
