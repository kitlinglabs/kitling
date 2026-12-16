use super::*;
use crate::routes::usage::usage_presenters::tests::{overview, overview_with_candidates, row};
use crate::routes::usage::usage_presenters::{UsageHistory, usage_page};
use domain::resource::ResourceKind;
use engine::insights::usage_overview::HeldBack;

const DAY: i64 = 24 * 60 * 60 * 1_000;
const NOW: i64 = 400 * DAY;

fn summary_of(overview: &UsageOverview) -> Summary {
    usage_page(overview, &UsageHistory::Read, NOW)
        .summary
        .unwrap_or_else(|| panic!("usage can be judged, so the page summarises it"))
}

fn fixes(summary: &Summary) -> Vec<(Review, &str, Option<&str>, &str)> {
    summary
        .fixes
        .iter()
        .map(|fix| {
            (
                fix.review,
                fix.title.as_str(),
                fix.saves.as_deref(),
                fix.action.as_str(),
            )
        })
        .collect()
}

/// The fixes lead with what saves the most, each with its count, and a copy of a used one is
/// a fix of its own.
#[test]
fn fixes_lead_with_the_largest_saving() {
    let summary = summary_of(&overview_with_candidates());
    assert_eq!(
        fixes(&summary),
        [
            (
                Review::Unused,
                "3 resources went unused",
                Some("Up to 1.6k per session"),
                "Review 3"
            ),
            (
                Review::Copies,
                "1 unused copy of one you use",
                Some("Up to 90 per session"),
                "Review 1"
            ),
        ]
    );
    let page = usage_page(&overview_with_candidates(), &UsageHistory::Read, NOW);
    let loads = page.loads.as_ref().unwrap_or_else(|| panic!("rows load"));
    let copies = summary
        .group(loads, Review::Copies)
        .unwrap_or_else(|| panic!("the copies fix opens its list"));
    assert_eq!(copies.title, "Unused copies (1)");
    assert_eq!(
        copies
            .rows
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["review"]
    );
}

/// A turned-off Resource a harness still loads is a fix, not something Kitling can't judge:
/// its reason leaves the Not enough data list, which keeps the rest.
#[test]
fn what_still_loads_while_off_is_a_fix_of_its_own() {
    let mut overview = overview();
    let mut off = row("old-skill", ResourceKind::Skill, 700, None);
    off.verdict = UsageVerdict::HeldBack(HeldBack::Off);
    let mut new = row("new-skill", ResourceKind::Skill, 50, None);
    new.verdict = UsageVerdict::HeldBack(HeldBack::New);
    overview.listed.extend([off, new]);
    overview.listed_counts.not_judged.off = 1;
    overview.listed_counts.not_judged.new = 1;

    let summary = summary_of(&overview);
    assert_eq!(
        fixes(&summary),
        [(
            Review::StillLoading,
            "1 you turned off still load",
            Some("Up to 700 per session"),
            "Review 1"
        )]
    );
    let page = usage_page(&overview, &UsageHistory::Read, NOW);
    let loads = page.loads.as_ref().unwrap_or_else(|| panic!("rows load"));
    let waiting = summary
        .group(loads, Review::NotEnoughData)
        .unwrap_or_else(|| panic!("what can't be judged opens from the chart's legend"));
    assert_eq!(
        waiting
            .rows
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["new-skill"]
    );
    assert!(
        waiting.reasons.iter().all(|reason| !reason.contains("off")),
        "the off copies are their own fix: {:?}",
        waiting.reasons
    );
    assert_eq!(
        summary
            .legend
            .iter()
            .map(|link| (link.part, link.review, link.label.as_str()))
            .collect::<Vec<_>>(),
        [
            (
                BarPart::Instructions,
                Review::Instructions,
                "Instructions (1)"
            ),
            (
                BarPart::CantTell,
                Review::NotEnoughData,
                "Not enough data yet (1)"
            ),
        ]
    );
}

/// What was used shows most used first, with its trend as a share of its busiest slice and
/// what it costs at start and per use.
#[test]
fn what_was_used_shows_most_used_first_with_its_trend() {
    let mut overview = overview();
    overview.listed[1].verdict = UsageVerdict::Used {
        loads: 30,
        last_at_ms: NOW,
    };
    overview.listed[1].load_buckets = vec![0, 2, 4, 0, 1, 0, 0, 4];
    overview.listed[0].load_buckets.clear();
    let used = summary_of(&overview)
        .used
        .unwrap_or_else(|| panic!("two rows were used"));
    assert_eq!(used.heading, "Used in the last 30 days");
    assert_eq!(
        used.rows
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["deploy", "review"]
    );
    assert_eq!(
        used.rows[0].trend,
        [0., 0.5, 1., 0., 0.25, 0., 0., 1.],
        "each slice as a share of the busiest"
    );
    assert_eq!(used.rows[0].startup.as_deref(), Some("80 at start"));
    assert_eq!(used.rows[0].per_use.as_deref(), Some("6,200 per use"));
    assert!(used.rows[1].trend.is_empty(), "no timed loads, no trend");
    assert_eq!(used.capped, None);
}

/// While sessions are read nothing can be judged yet, so the page shows its lists instead.
#[test]
fn nothing_is_summarised_while_sessions_are_read() {
    let page = usage_page(&overview_with_candidates(), &UsageHistory::reading(), NOW);
    assert_eq!(page.summary, None);
}
