//! Durable timestamps: RFC 3339 text in domain types, `INTEGER` milliseconds in `SQLite`.
//!
//! Every `*_ms` column stores milliseconds since the Unix epoch, so the database compares and
//! orders instants numerically. Domain types and portable packages keep RFC 3339 strings;
//! conversion happens only here, at the storage boundary.

use crate::LibraryError;
use chrono::{DateTime, Utc};
use rusqlite::Row;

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

pub(crate) fn timestamp_text(millis: i64) -> Result<String, LibraryError> {
    DateTime::<Utc>::from_timestamp_millis(millis)
        .map(crate::utc_timestamp)
        .ok_or_else(|| LibraryError::Invalid(format!("stored time {millis} ms is out of range")))
}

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
    fn text_is_stored_as_utc_milliseconds() -> Result<(), LibraryError> {
        for (text, millis, stored) in [
            (
                "2026-08-23T00:00:00Z",
                1_787_443_200_000,
                "2026-08-23T00:00:00.000Z",
            ),
            (
                "2026-08-08T14:34:56.789+02:00",
                1_786_192_496_789,
                "2026-08-08T12:34:56.789Z",
            ),
            (
                "2026-08-08T12:34:56.789999Z",
                1_786_192_496_789,
                "2026-08-08T12:34:56.789Z",
            ),
        ] {
            assert_eq!(timestamp_ms(text, "createdAt")?, millis, "{text}");
            assert_eq!(timestamp_text(millis)?, stored, "{text}");
        }
        Ok(())
    }

    /// The latest instant RFC 3339's four-digit year can write.
    const LAST_STORABLE_MS: i64 = 253_402_300_799_999;
    const DAY_MS: i64 = 86_400_000;

    proptest::proptest! {
        #[test]
        fn stored_milliseconds_round_trip_through_utc_text(millis in 0..=LAST_STORABLE_MS) {
            let text = timestamp_text(millis)?;
            proptest::prop_assert_eq!(timestamp_ms(&text, "at")?, millis);
        }

        #[test]
        fn any_offset_names_the_same_utc_instant(
            millis in DAY_MS..=LAST_STORABLE_MS - DAY_MS,
            offset_minutes in -1439..=1439_i32,
        ) {
            let (Some(offset), Some(instant)) = (
                chrono::FixedOffset::east_opt(offset_minutes * 60),
                DateTime::<Utc>::from_timestamp_millis(millis),
            ) else {
                return Err(proptest::test_runner::TestCaseError::fail("generated out of range"));
            };
            let text = instant
                .with_timezone(&offset)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            proptest::prop_assert_eq!(timestamp_ms(&text, "updatedAt")?, millis);
        }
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
}
