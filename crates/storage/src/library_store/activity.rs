//! Input validation and transactional helpers for the activity ledger and token footprints.

use super::SqliteResultExt as _;
use super::{
    MAX_ACTIVITY_CURSOR_BYTES, MAX_ACTIVITY_FILE_SCANS, MAX_ACTIVITY_STRING_BYTES,
    ResourceTokenFootprint, sqlite_integer,
};
use crate::{LibraryError, validate_resource_id_shape};
use engine::{
    insights::activity::{ActivityObservation, SessionObservation, SessionOffer},
    usage::{UsageCheckpoint, UsageFileScanState},
};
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

pub(super) fn validate_activity_events(events: &[ActivityObservation]) -> Result<(), LibraryError> {
    let mut event_keys = HashSet::with_capacity(events.len());
    for event in events {
        validate_activity_string(&event.event_key, "event key")?;
        if !event_keys.insert(event.event_key.as_str()) {
            return Err(LibraryError::Invalid(format!(
                "activity batch repeats event key {}",
                event.event_key
            )));
        }
        validate_activity_string(&event.detection_method, "detection method")?;
        validate_optional_activity_string(event.bundle_digest.as_deref(), "bundle digest")?;
        if let Some(value) = event.instruction_tokens {
            i64::try_from(value).map_err(|_| {
                LibraryError::Invalid("activity instruction token count is too large".into())
            })?;
        }
    }
    Ok(())
}

pub(super) const MAX_USAGE_SESSIONS_PER_BATCH: usize = MAX_ACTIVITY_FILE_SCANS;

const MAX_USAGE_SESSION_OFFERS_PER_BATCH: usize =
    MAX_USAGE_SESSIONS_PER_BATCH * engine::insights::activity::MAX_OFFERED_PER_SESSION;

pub(super) fn validate_usage_session_offers(offers: &[SessionOffer]) -> Result<(), LibraryError> {
    if offers.len() > MAX_USAGE_SESSION_OFFERS_PER_BATCH {
        return Err(LibraryError::Invalid(
            "activity offer batch is too large".into(),
        ));
    }
    for offer in offers {
        offer
            .validate()
            .map_err(|error| LibraryError::Invalid(error.to_string()))?;
    }
    Ok(())
}

pub(super) fn validate_usage_sessions(sessions: &[SessionObservation]) -> Result<(), LibraryError> {
    if sessions.len() > MAX_USAGE_SESSIONS_PER_BATCH {
        return Err(LibraryError::Invalid(
            "activity session batch is too large".into(),
        ));
    }
    for session in sessions {
        session
            .validate()
            .map_err(|error| LibraryError::Invalid(error.to_string()))?;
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
        .context("prepare stale token footprint pruning")?;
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
        .context("prepare token footprint upsert")?;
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
            .context("prune stale token footprint")?;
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
                .context("record token footprint")?,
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

pub(super) fn validate_activity_cursor(cursor: &UsageCheckpoint) -> Result<(), LibraryError> {
    if cursor.cursor.len() > MAX_ACTIVITY_CURSOR_BYTES {
        return Err(LibraryError::Invalid(format!(
            "activity observer cursor exceeds the {MAX_ACTIVITY_CURSOR_BYTES}-byte limit"
        )));
    }
    Ok(())
}

pub(super) fn validate_activity_file_scans(
    file_scans: &[UsageFileScanState],
    cursor: Option<&UsageCheckpoint>,
) -> Result<(), LibraryError> {
    if file_scans.len() > MAX_ACTIVITY_FILE_SCANS {
        return Err(LibraryError::Invalid(
            "activity file scan batch is too large".into(),
        ));
    }
    let mut identities = HashSet::with_capacity(file_scans.len());
    for file_scan in file_scans {
        if file_scan.last_scanned_at_ms < 0 {
            return Err(LibraryError::Invalid(
                "activity file scan timestamp must not be negative".into(),
            ));
        }
        if cursor.is_some_and(|cursor| cursor.source != file_scan.source) {
            return Err(LibraryError::Invalid(
                "activity file scan source does not match cursor".into(),
            ));
        }
        if !identities.insert((&file_scan.source, &file_scan.relative_path)) {
            return Err(LibraryError::Invalid(
                "activity file scan batch repeats a path".into(),
            ));
        }
    }
    Ok(())
}
