//! Durable timestamps: RFC 3339 text in domain types, `INTEGER` milliseconds in `SQLite`.
//!
//! Every `*_ms` column stores milliseconds since the Unix epoch, so the database compares and
//! orders instants numerically. Domain types and portable packages keep RFC 3339 strings;
//! conversion happens only here, at the storage boundary.

use crate::LibraryError;
use chrono::{DateTime, Utc};
use rusqlite::Row;

/// Parses an RFC 3339 timestamp into the milliseconds since the Unix epoch a `*_ms` column
/// stores.
///
/// Any offset is accepted and normalised to the same instant. Precision below a millisecond is
/// truncated; every timestamp Kitling writes ([`crate::utc_timestamp`]) has milliseconds.
///
/// # Errors
///
/// Returns [`LibraryError::Invalid`] when `value` is not RFC 3339 or is before the Unix epoch.
pub(crate) fn timestamp_ms(value: &str, field: &str) -> Result<i64, LibraryError> {
    let millis = DateTime::parse_from_rfc3339(value)
        .map_err(|error| {
            LibraryError::Invalid(format!(
                "{field} {value:?} is not an RFC 3339 time: {error}"
            ))
        })?
        .timestamp_millis();
    if millis < 0 {
        return Err(LibraryError::Invalid(format!(
            "{field} {value:?} is before the Unix epoch"
        )));
    }
    Ok(millis)
}

/// Formats stored milliseconds as the RFC 3339 UTC text, with milliseconds, that domain types
/// carry.
///
/// # Errors
///
/// Returns [`LibraryError::Invalid`] when `millis` is outside the range `chrono` represents.
pub(crate) fn timestamp_text(millis: i64) -> Result<String, LibraryError> {
    DateTime::<Utc>::from_timestamp_millis(millis)
        .map(crate::utc_timestamp)
        .ok_or_else(|| LibraryError::Invalid(format!("stored time {millis} ms is out of range")))
}

/// Reads the `*_ms` column at `index` as RFC 3339 text, for row mappers.
pub(crate) fn row_timestamp(row: &Row<'_>, index: usize) -> rusqlite::Result<String> {
    timestamp_text(row.get(index)?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Integer,
            Box::new(error),
        )
    })
}

/// The stored milliseconds an optimistic precondition expects.
///
/// `None`, bound as `NULL`, matches no row: text that is not a time Kitling could have stored
/// is a stale or foreign precondition, which is a conflict rather than an error.
pub(crate) fn expected_timestamp_ms(value: &str) -> Option<i64> {
    timestamp_ms(value, "expected timestamp").ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_seconds_round_trip_with_explicit_milliseconds() -> Result<(), LibraryError> {
        let millis = timestamp_ms("2026-08-23T00:00:00Z", "createdAt")?;
        assert_eq!(millis, 1_787_443_200_000);
        assert_eq!(timestamp_text(millis)?, "2026-08-23T00:00:00.000Z");
        Ok(())
    }

    #[test]
    fn sub_second_precision_survives_the_round_trip() -> Result<(), LibraryError> {
        let text = "2026-08-08T12:34:56.789Z";
        let millis = timestamp_ms(text, "updatedAt")?;
        assert_eq!(millis % 1_000, 789);
        assert_eq!(timestamp_text(millis)?, text);
        Ok(())
    }

    #[test]
    fn an_offset_normalises_to_the_same_utc_instant() -> Result<(), LibraryError> {
        let offset = timestamp_ms("2026-08-08T14:34:56.789+02:00", "updatedAt")?;
        let utc = timestamp_ms("2026-08-08T12:34:56.789Z", "updatedAt")?;
        assert_eq!(offset, utc);
        assert_eq!(timestamp_text(offset)?, "2026-08-08T12:34:56.789Z");
        Ok(())
    }

    #[test]
    fn precision_below_a_millisecond_is_truncated() -> Result<(), LibraryError> {
        let millis = timestamp_ms("2026-08-08T12:34:56.789999Z", "updatedAt")?;
        assert_eq!(timestamp_text(millis)?, "2026-08-08T12:34:56.789Z");
        Ok(())
    }

    #[test]
    fn unparseable_or_pre_epoch_text_is_refused() {
        for value in ["", "now", "2026-08-08", "1969-12-31T23:59:59Z"] {
            assert!(
                matches!(
                    timestamp_ms(value, "createdAt"),
                    Err(LibraryError::Invalid(_))
                ),
                "{value:?} must be refused"
            );
        }
    }

    #[test]
    fn utc_text_round_trips_through_milliseconds_unchanged() -> Result<(), LibraryError> {
        for millis in [0, 1, 999, 1_787_443_200_123, 4_102_444_800_000] {
            assert_eq!(timestamp_ms(&timestamp_text(millis)?, "at")?, millis);
        }
        Ok(())
    }
}
