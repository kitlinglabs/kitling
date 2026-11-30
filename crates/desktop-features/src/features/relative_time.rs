//! How long ago something happened, in the words each screen uses. One formatter, so every
//! screen rounds the same way and a time in the future reads as now.

use gpui::{App, Global};

const MINUTE_MS: i64 = 60_000;

/// 2026-01-04 00:00 UTC: the time the verify sandbox reads, three days after the fixture's
/// eval runs, so a frame says the same "… days ago" on every day it is rendered.
pub const VERIFY_NOW_MS: i64 = 1_767_484_800_000;

/// A wall clock fixed at one instant, which [`now_ms`] reads in place of the system's.
#[derive(Clone, Copy, Debug)]
pub struct PinnedClock(pub i64);

impl Global for PinnedClock {}

/// The time pages read relative times against, in milliseconds since the epoch: the system
/// clock, or the instant a [`PinnedClock`] holds.
pub(crate) fn now_ms(cx: &App) -> i64 {
    cx.try_global::<PinnedClock>().map_or_else(
        || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| {
                    i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
                })
        },
        |clock| clock.0,
    )
}

/// The zone pages read a clock time in ("Resumes at 15:00"): UTC under a [`PinnedClock`], so a
/// verify frame reads the same everywhere, else the Mac's own.
pub(crate) fn zone(cx: &App) -> chrono::FixedOffset {
    use chrono::Offset as _;
    if cx.has_global::<PinnedClock>() {
        chrono::Utc.fix()
    } else {
        chrono::Local::now().offset().fix()
    }
}

/// Today's date in [`zone`] at [`now_ms`]: the pinned day under a [`PinnedClock`], so a verify
/// frame that shows a date reads the same on every day it is rendered.
pub(crate) fn today(cx: &App) -> chrono::NaiveDate {
    chrono::DateTime::from_timestamp_millis(now_ms(cx)).map_or_else(
        || chrono::Local::now().date_naive(),
        |now| now.with_timezone(&zone(cx)).date_naive(),
    )
}

const HOUR: i64 = 60;
const DAY: i64 = 24 * HOUR;

/// How a screen words a time ago.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AgoStyle {
    /// "just now", "5m ago", "2h ago", "3d ago": a compact status line (a source's last check).
    Short,
    /// "just now", "a minute ago", "3 minutes ago", "an hour ago", "yesterday", "3 days ago": in
    /// a sentence (when an eval ran).
    Words,
    /// "today", "yesterday", "3 days ago": a day is enough (when a Resource was last used).
    Days,
}

/// How long before `now_ms` `then_ms` was, in `style`, counted in whole units.
pub(crate) fn ago(then_ms: i64, now_ms: i64, style: AgoStyle) -> String {
    let minutes = now_ms.saturating_sub(then_ms).max(0) / MINUTE_MS;
    match style {
        AgoStyle::Short => match minutes {
            0 => "just now".to_owned(),
            minutes if minutes < HOUR => format!("{minutes}m ago"),
            minutes if minutes < 2 * DAY => format!("{}h ago", minutes / HOUR),
            minutes => format!("{}d ago", minutes / DAY),
        },
        AgoStyle::Words => match minutes {
            0 => "just now".to_owned(),
            1 => "a minute ago".to_owned(),
            minutes if minutes < HOUR => format!("{minutes} minutes ago"),
            minutes if minutes < 2 * HOUR => "an hour ago".to_owned(),
            minutes if minutes < DAY => format!("{} hours ago", minutes / HOUR),
            minutes if minutes < 2 * DAY => "yesterday".to_owned(),
            minutes => format!("{} days ago", minutes / DAY),
        },
        AgoStyle::Days => match minutes / DAY {
            0 => "today".to_owned(),
            1 => "yesterday".to_owned(),
            days => format!("{days} days ago"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{AgoStyle, ago};

    const MINUTE: i64 = 60_000;
    const NOW: i64 = 1_000 * 24 * 60 * MINUTE;

    /// Each style's words at every boundary it rounds at, as the screens using it showed them.
    #[test]
    fn each_style_words_its_boundaries() {
        let table: [(i64, &str, &str, &str); 14] = [
            // minutes ago, Short, Words, Days
            (-5, "just now", "just now", "today"),
            (0, "just now", "just now", "today"),
            (1, "1m ago", "a minute ago", "today"),
            (2, "2m ago", "2 minutes ago", "today"),
            (59, "59m ago", "59 minutes ago", "today"),
            (60, "1h ago", "an hour ago", "today"),
            (119, "1h ago", "an hour ago", "today"),
            (120, "2h ago", "2 hours ago", "today"),
            (1_439, "23h ago", "23 hours ago", "today"),
            (1_440, "24h ago", "yesterday", "yesterday"),
            (2_879, "47h ago", "yesterday", "yesterday"),
            (2_880, "2d ago", "2 days ago", "2 days ago"),
            (4_319, "2d ago", "2 days ago", "2 days ago"),
            (4_320, "3d ago", "3 days ago", "3 days ago"),
        ];
        for (minutes, short, words, days) in table {
            let then = NOW - minutes * MINUTE;
            assert_eq!(ago(then, NOW, AgoStyle::Short), short, "{minutes} Short");
            assert_eq!(ago(then, NOW, AgoStyle::Words), words, "{minutes} Words");
            assert_eq!(ago(then, NOW, AgoStyle::Days), days, "{minutes} Days");
        }
    }
}
