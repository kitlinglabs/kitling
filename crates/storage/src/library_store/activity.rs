//! Input validation and transactional helpers for the activity ledger and token footprints.

use super::{
    ActivityObserverCursor, ActivityObserverFileScan, MAX_ACTIVITY_CURSOR_BYTES,
    MAX_ACTIVITY_FILE_PATH_BYTES, MAX_ACTIVITY_FILE_SCANS, MAX_ACTIVITY_STRING_BYTES,
    ResourceActivityEvent, ResourceTokenFootprint, UsageSessionModelRecord,
    UsageSessionOfferRecord, UsageSessionRecord, sqlite_error, sqlite_integer,
};
use crate::{LibraryError, validate_resource_id_shape};
use rusqlite::{Transaction, params};
use std::collections::HashSet;

pub(super) fn validate_activity_string(value: &str, field: &str) -> Result<(), LibraryError> {
    if value.trim().is_empty() {
        return Err(LibraryError::Invalid(format!(
            "activity {field} must not be empty"
        )));
    }
    if value.len() > MAX_ACTIVITY_STRING_BYTES {
        return Err(LibraryError::Invalid(format!(
            "activity {field} exceeds the {MAX_ACTIVITY_STRING_BYTES}-byte limit"
        )));
    }
    Ok(())
}

pub(super) fn parse_activity_history_start_ms(value: &str) -> Result<i64, LibraryError> {
    let value = value
        .parse::<i64>()
        .map_err(|_| LibraryError::Invalid("activity history baseline is not an integer".into()))?;
    if value < 0 {
        return Err(LibraryError::Invalid(
            "activity history baseline must not be negative".into(),
        ));
    }
    Ok(value)
}

fn validate_optional_activity_string(value: Option<&str>, field: &str) -> Result<(), LibraryError> {
    if let Some(value) = value {
        validate_activity_string(value, field)?;
    }
    Ok(())
}

pub(super) fn validate_activity_events(
    events: &[ResourceActivityEvent],
) -> Result<(), LibraryError> {
    let mut event_keys = HashSet::with_capacity(events.len());
    for event in events {
        validate_activity_string(&event.event_key, "event key")?;
        if !event_keys.insert(event.event_key.as_str()) {
            return Err(LibraryError::Invalid(format!(
                "activity batch repeats event key {}",
                event.event_key
            )));
        }
        validate_resource_id_shape(&event.resource_id)?;
        validate_activity_string(&event.harness, "harness")?;
        validate_activity_string(&event.source_id, "usage source")?;
        validate_optional_activity_string(event.scope.as_deref(), "scope")?;
        validate_activity_string(&event.confidence, "confidence")?;
        validate_activity_string(&event.detection_method, "detection method")?;
        validate_optional_activity_string(event.bundle_digest.as_deref(), "bundle digest")?;
        validate_optional_activity_string(event.tokenizer_profile.as_deref(), "tokenizer profile")?;
        if let Some(value) = event.instruction_tokens {
            i64::try_from(value).map_err(|_| {
                LibraryError::Invalid("activity instruction token count is too large".into())
            })?;
        }
    }
    Ok(())
}

/// Most sessions one activity batch may record: one per transcript file the batch scanned.
pub(super) const MAX_USAGE_SESSIONS_PER_BATCH: usize = MAX_ACTIVITY_FILE_SCANS;

/// Bytes in a session key: a lowercase hex SHA-256 digest.
const USAGE_SESSION_KEY_BYTES: usize = 64;

/// Most offers one activity batch may record: every session it read offering the engine's
/// bound of Resources.
const MAX_USAGE_SESSION_OFFERS_PER_BATCH: usize =
    MAX_USAGE_SESSIONS_PER_BATCH * engine::insights::activity::MAX_OFFERED_PER_SESSION;

/// Most models one activity batch may record: every session it read naming the engine's bound
/// of models.
const MAX_USAGE_SESSION_MODELS_PER_BATCH: usize =
    MAX_USAGE_SESSIONS_PER_BATCH * engine::insights::activity::MAX_MODELS_PER_SESSION;

fn is_usage_session_key(key: &str) -> bool {
    key.len() == USAGE_SESSION_KEY_BYTES
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn validate_usage_session_offers(
    offers: &[UsageSessionOfferRecord],
) -> Result<(), LibraryError> {
    if offers.len() > MAX_USAGE_SESSION_OFFERS_PER_BATCH {
        return Err(LibraryError::Invalid(
            "activity offer batch is too large".into(),
        ));
    }
    for offer in offers {
        if !is_usage_session_key(&offer.session_key) {
            return Err(LibraryError::Invalid(
                "activity offer session key is not a hex digest".into(),
            ));
        }
        validate_activity_string(&offer.resource_id, "offered Resource")?;
    }
    Ok(())
}

pub(super) fn validate_usage_session_models(
    models: &[UsageSessionModelRecord],
) -> Result<(), LibraryError> {
    if models.len() > MAX_USAGE_SESSION_MODELS_PER_BATCH {
        return Err(LibraryError::Invalid(
            "activity model batch is too large".into(),
        ));
    }
    for model in models {
        if !is_usage_session_key(&model.session_key) {
            return Err(LibraryError::Invalid(
                "activity model session key is not a hex digest".into(),
            ));
        }
        if engine::insights::activity::model_id(&model.model) != Some(model.model.as_str()) {
            return Err(LibraryError::Invalid(
                "activity model must be a short plain-text model id".into(),
            ));
        }
    }
    Ok(())
}

pub(super) fn validate_usage_sessions(sessions: &[UsageSessionRecord]) -> Result<(), LibraryError> {
    if sessions.len() > MAX_USAGE_SESSIONS_PER_BATCH {
        return Err(LibraryError::Invalid(
            "activity session batch is too large".into(),
        ));
    }
    for session in sessions {
        if !is_usage_session_key(&session.session_key) {
            return Err(LibraryError::Invalid(
                "activity session key is not a hex digest".into(),
            ));
        }
        validate_activity_string(&session.harness, "harness")?;
        validate_activity_string(&session.source_id, "usage source")?;
        if session.started_at_ms < 0 {
            return Err(LibraryError::Invalid(
                "activity session start must not be negative".into(),
            ));
        }
    }
    Ok(())
}

pub(super) fn upsert_token_footprints_in_transaction(
    transaction: &Transaction<'_>,
    footprints: &[ResourceTokenFootprint],
) -> Result<usize, LibraryError> {
    let mut prune_statement = transaction
        .prepare_cached(
            "DELETE FROM resource_token_footprints
             WHERE resource_id = ?1
               AND bundle_digest = ?2
               AND harness = ?3
               AND scope = ?4
               AND target_identity = ?5
               AND tokenizer_profile = ?6
               AND adapter_contract_version = ?7
               AND primary_relative_path <> ?8",
        )
        .map_err(|source| sqlite_error("prepare stale token footprint pruning", source))?;
    let mut upsert_statement = transaction
        .prepare_cached(
            "INSERT INTO resource_token_footprints
             (resource_id, bundle_digest, harness, scope, target_identity,
              primary_relative_path, tokenizer_profile,
              adapter_contract_version, instruction_tokens, supporting_text_tokens,
              full_text_tokens, excluded_file_count, computed_at_ms, listing_tokens,
              listing_chars)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(resource_id, bundle_digest, harness, scope, target_identity,
                         primary_relative_path, tokenizer_profile, adapter_contract_version)
             DO UPDATE SET
                 instruction_tokens = excluded.instruction_tokens,
                 supporting_text_tokens = excluded.supporting_text_tokens,
                 full_text_tokens = excluded.full_text_tokens,
                 excluded_file_count = excluded.excluded_file_count,
                 computed_at_ms = excluded.computed_at_ms,
                 listing_tokens = excluded.listing_tokens,
                 listing_chars = excluded.listing_chars",
        )
        .map_err(|source| sqlite_error("prepare token footprint upsert", source))?;
    let mut written = 0_usize;
    for footprint in footprints {
        // A renderer contract can move the primary file without changing the Resource revision
        // or Target identity. Remove the old path in the same transaction as the replacement so
        // current-footprint reads cannot retain stale MAX candidates.
        prune_statement
            .execute(params![
                footprint.resource_id,
                footprint.bundle_digest,
                footprint.harness,
                footprint.scope,
                footprint.target_identity,
                footprint.tokenizer_profile,
                i64::from(footprint.adapter_contract_version),
                footprint.primary_relative_path,
            ])
            .map_err(|source| sqlite_error("prune stale token footprint", source))?;
        written = written.saturating_add(
            upsert_statement
                .execute(params![
                    footprint.resource_id,
                    footprint.bundle_digest,
                    footprint.harness,
                    footprint.scope,
                    footprint.target_identity,
                    footprint.primary_relative_path,
                    footprint.tokenizer_profile,
                    i64::from(footprint.adapter_contract_version),
                    sqlite_integer(footprint.instruction_tokens, "instruction tokens")?,
                    sqlite_integer(footprint.supporting_text_tokens, "supporting text tokens")?,
                    sqlite_integer(footprint.full_text_tokens, "full text tokens")?,
                    i64::from(footprint.excluded_file_count),
                    footprint.computed_at_ms,
                    footprint
                        .listing_tokens
                        .map(|value| sqlite_integer(value, "listing tokens"))
                        .transpose()?,
                    footprint
                        .listing_chars
                        .map(|value| sqlite_integer(value, "listing characters"))
                        .transpose()?,
                ])
                .map_err(|source| sqlite_error("record token footprint", source))?,
        );
    }
    Ok(written)
}

pub(super) fn validate_token_footprints(
    footprints: &[ResourceTokenFootprint],
) -> Result<(), LibraryError> {
    for footprint in footprints {
        validate_resource_id_shape(&footprint.resource_id)?;
        validate_optional_activity_string(Some(&footprint.bundle_digest), "bundle digest")?;
        validate_activity_string(&footprint.harness, "harness")?;
        validate_activity_string(&footprint.scope, "scope")?;
        validate_activity_string(&footprint.target_identity, "target identity")?;
        validate_activity_string(&footprint.primary_relative_path, "primary relative path")?;
        validate_activity_string(&footprint.tokenizer_profile, "tokenizer profile")?;
        for value in [
            footprint.instruction_tokens,
            footprint.supporting_text_tokens,
            footprint.full_text_tokens,
        ]
        .into_iter()
        .chain(footprint.listing_tokens)
        .chain(footprint.listing_chars)
        {
            i64::try_from(value)
                .map_err(|_| LibraryError::Invalid("token footprint count is too large".into()))?;
        }
    }
    Ok(())
}

pub(super) fn validate_activity_cursor(
    cursor: &ActivityObserverCursor,
) -> Result<(), LibraryError> {
    validate_activity_string(&cursor.harness, "harness")?;
    validate_activity_string(&cursor.source_id, "usage source")?;
    validate_activity_string(&cursor.status, "cursor status")?;
    if !matches!(
        cursor.status.as_str(),
        "complete" | "partial" | "unavailable" | "unsupported"
    ) {
        return Err(LibraryError::Invalid(
            "activity cursor status is invalid".into(),
        ));
    }
    if cursor.cursor_json.len() > MAX_ACTIVITY_CURSOR_BYTES {
        return Err(LibraryError::Invalid(format!(
            "activity observer cursor exceeds the {MAX_ACTIVITY_CURSOR_BYTES}-byte limit"
        )));
    }
    Ok(())
}

pub(super) fn validate_activity_file_scans(
    file_scans: &[ActivityObserverFileScan],
    cursor: Option<&ActivityObserverCursor>,
) -> Result<(), LibraryError> {
    if file_scans.len() > MAX_ACTIVITY_FILE_SCANS {
        return Err(LibraryError::Invalid(
            "activity file scan batch is too large".into(),
        ));
    }
    let mut identities = HashSet::with_capacity(file_scans.len());
    for file_scan in file_scans {
        validate_activity_string(&file_scan.harness, "harness")?;
        validate_activity_string(&file_scan.source_id, "usage source")?;
        if file_scan.relative_path.is_empty()
            || file_scan.relative_path.len() > MAX_ACTIVITY_FILE_PATH_BYTES
            || file_scan.relative_path.contains('\0')
            || std::path::Path::new(&file_scan.relative_path).is_absolute()
            || std::path::Path::new(&file_scan.relative_path)
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return Err(LibraryError::Invalid(
                "activity file scan path is unsafe".into(),
            ));
        }
        if file_scan.last_scanned_at_ms < 0 {
            return Err(LibraryError::Invalid(
                "activity file scan timestamp must not be negative".into(),
            ));
        }
        if cursor.is_some_and(|cursor| {
            cursor.harness != file_scan.harness || cursor.source_id != file_scan.source_id
        }) {
            return Err(LibraryError::Invalid(
                "activity file scan source does not match cursor".into(),
            ));
        }
        if !identities.insert((
            &file_scan.harness,
            &file_scan.source_id,
            &file_scan.relative_path,
        )) {
            return Err(LibraryError::Invalid(
                "activity file scan batch repeats a path".into(),
            ));
        }
    }
    Ok(())
}
