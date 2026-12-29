//! How long ago something happened, in the words each screen uses. One formatter, so every
//! screen rounds the same way and a time in the future reads as now.

use gpui::{App, Global};

const MINUTE_MS: i64 = 60_000;

pub const VERIFY_NOW_MS: i64 = 1_767_484_800_000;

#[derive(Clone, Copy, Debug)]
pub struct PinnedClock(pub i64);

impl Global for PinnedClock {}

pub(crate) fn now_ms(cx: &App) -> i64 {
    cx.try_global::<PinnedClock>()
        .map_or_else(runtime::now_ms, |clock| clock.0)
}

pub(crate) fn zone(cx: &App) -> chrono::FixedOffset {
    use chrono::Offset as _;
    if cx.has_global::<PinnedClock>() {
        chrono::Utc.fix()
    } else {
        chrono::Local::now().offset().fix()
    }
}

pub(crate) fn today(cx: &App) -> chrono::NaiveDate {
    chrono::DateTime::from_timestamp_millis(now_ms(cx)).map_or_else(
        || chrono::Local::now().date_naive(),
        |now| now.with_timezone(&zone(cx)).date_naive(),
    )
}

/// The time to compare a date with, in the zone dates show in.
pub(crate) fn local_now(cx: &App) -> chrono::DateTime<chrono::Local> {
    chrono::DateTime::from_timestamp_millis(now_ms(cx))
        .map_or_else(chrono::Local::now, |now| now.with_timezone(&chrono::Local))
}

const HOUR: i64 = 60;
const DAY: i64 = 24 * HOUR;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AgoStyle {
    Short,
    Words,
    Days,
}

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

    #[test]
    fn each_style_words_its_boundaries() {
        let table: [(i64, &str, &str, &str); 14] = [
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

    fn fewest_minutes_ago_meant_by(text: &str) -> Option<i64> {
        let (count, unit) = match text {
            "just now" | "today" => return Some(0),
            "a minute ago" => return Some(1),
            "an hour ago" => return Some(60),
            "yesterday" => return Some(24 * 60),
            _ => {
                let amount = text.strip_suffix(" ago")?;
                amount.split_at(amount.find(|digit: char| !digit.is_ascii_digit())?)
            }
        };
        let minutes = match unit.trim_start() {
            "m" | "minutes" => 1,
            "h" | "hours" => 60,
            "d" | "days" => 24 * 60,
            _ => return None,
        };
        count.parse::<i64>().ok()?.checked_mul(minutes)
    }

    proptest::proptest! {
        #[test]
        fn a_longer_wait_never_reads_as_a_shorter_one(
            sooner in 0..200_000_000_000_i64,
            more in 0..200_000_000_000_i64,
            style in proptest::sample::select(vec![
                AgoStyle::Short,
                AgoStyle::Words,
                AgoStyle::Days,
            ]),
        ) {
            let least = |elapsed: i64| fewest_minutes_ago_meant_by(&ago(NOW - elapsed, NOW, style));
            let (shorter, longer) = (least(sooner), least(sooner + more));
            proptest::prop_assert!(shorter.is_some() && shorter <= longer);
            proptest::prop_assert!(longer.is_some_and(|minutes| minutes * MINUTE <= sooner + more));
            proptest::prop_assert_eq!(ago(NOW + sooner, NOW, style), ago(NOW, NOW, style));
        }
    }
}
