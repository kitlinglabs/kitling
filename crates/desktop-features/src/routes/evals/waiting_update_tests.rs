use desktop_app::eval_runs::WaitingUpdate;
use domain::eval_run::EvalTrigger;
use domain::harness::HarnessId;
use engine::eval_checks::{HowUnfinished, UnfinishedTrials};
use engine::eval_run::RunPause;
use engine::upstream::PauseReason;

use super::*;
use crate::routes::evals::evals_presenters::tests::{card, summary};
use crate::routes::evals::run_strip::tests::{live_run, shown};

fn utc() -> chrono::FixedOffset {
    use chrono::Offset as _;
    chrono::Utc.fix()
}

/// Release notes' update waiting on v5's check of its 8 cases on Claude Code, sonnet.
fn waiting(because: PauseReason) -> WaitingUpdate {
    WaitingUpdate {
        because,
        head: 5,
        cases: 8,
        runs_on: vec![(HarnessId::ClaudeCode, "sonnet".to_owned())],
        failing: None,
        unfinished: None,
        check_stopped: false,
    }
}

const FOUR_MIN: i64 = 4 * 60_000;

/// The row and card of `waiting` with `trigger`'s run of it four minutes in, paused for
/// `pause` when given.
fn read(
    waiting: &WaitingUpdate,
    trigger: EvalTrigger,
    pause: Option<RunPause>,
    cx: &mut gpui::TestAppContext,
) -> (Option<String>, Option<UpdateCheckBanner>) {
    let card = card(summary(Some(86), None, Vec::new()), false);
    let runs = shown(&card, live_run(false), trigger, cx);
    runs.update(cx, |runs, cx| runs.show_paused(pause, FOUR_MIN, cx));
    runs.read_with(cx, |runs, _| {
        let run = runs.current();
        (
            library_row(waiting, run, FOUR_MIN, utc()),
            library_banner(waiting, run, FOUR_MIN, utc()),
        )
    })
}

/// While its check runs, the Library row says the update waits and for how long, and the card
/// says what the check runs, where, and the time left (E12).
#[gpui::test]
fn an_update_waiting_on_its_running_check_says_what_runs_and_how_long(
    cx: &mut gpui::TestAppContext,
) {
    let checking = waiting(PauseReason::Checking);
    assert_eq!(
        read(&checking, EvalTrigger::BeforeUpdate, None, cx),
        (
            Some("Update waits: checking · about 4 min".to_owned()),
            Some(UpdateCheckBanner {
                title: "Update to v6 waits for its check".to_owned(),
                body: "Running the 8 cases v5 passed every time, in Claude Code, sonnet. About \
                       4 min left."
                    .to_owned(),
                checking: true,
                actions: Vec::new(),
            }),
        )
    );
    let limit = RunPause::UsageLimit {
        harness: HarnessId::ClaudeCode,
        resumes_at_ms: 15 * 60 * 60_000,
    };
    assert_eq!(
        read(&checking, EvalTrigger::BeforeUpdate, Some(limit), cx),
        (
            Some("Update waits: check paused until 15:00".to_owned()),
            Some(UpdateCheckBanner {
                title: "Update to v6 waits for its check".to_owned(),
                body: "Update waits: check paused until 15:00 (Claude Code usage limit)."
                    .to_owned(),
                checking: false,
                actions: Vec::new(),
            }),
        )
    );
    // The person's own run of the skill is no check: the update still waits for its own.
    let every_case = WaitingUpdate {
        cases: 0,
        ..checking
    };
    assert_eq!(
        read(&every_case, EvalTrigger::Manual, None, cx),
        (
            Some("Update waits: checking".to_owned()),
            Some(UpdateCheckBanner {
                title: "Update to v6 waits for its check".to_owned(),
                body: "Its check runs every case, in Claude Code, sonnet.".to_owned(),
                checking: false,
                actions: Vec::new(),
            }),
        )
    );
}

/// A check that held its update says why, with what the person can do: worse (See cases),
/// too close to call (See cases), or couldn't finish (Run check again), each with Use the
/// update anyway. Paused or edited updates are the follow banner's.
#[test]
fn a_held_update_says_why_and_what_the_person_can_do() {
    let held = |because, failing, unfinished| {
        let waiting = WaitingUpdate {
            failing,
            unfinished,
            ..waiting(because)
        };
        (
            library_row(&waiting, None, 0, utc()),
            library_banner(&waiting, None, 0, utc())
                .map(|banner| (banner.title, banner.body, banner.actions)),
        )
    };
    let see_or_use = vec![
        UpdateCheckAction::SeeCases,
        UpdateCheckAction::UseUpdateAnyway,
    ];
    assert_eq!(
        held(PauseReason::Regressed, Some(2), None),
        (
            Some("Update waits: fails 2 cases v5 passed".to_owned()),
            Some((
                "v6 fails 2 cases v5 passed.".to_owned(),
                "The update didn't apply.".to_owned(),
                see_or_use.clone(),
            )),
        )
    );
    assert_eq!(
        held(PauseReason::Regressed, None, None)
            .1
            .map(|banner| banner.0),
        Some("v6 did worse than v5.".to_owned())
    );
    assert_eq!(
        held(PauseReason::TooClose, Some(1), None),
        (
            Some("Update waits: too close to call".to_owned()),
            Some((
                "Update waits: too close to call.".to_owned(),
                "1 case v5 passed every time now fails.".to_owned(),
                see_or_use,
            )),
        )
    );
    let timed_out = UnfinishedTrials {
        count: 3,
        how: HowUnfinished::TimedOut,
    };
    assert_eq!(
        held(PauseReason::Unfinished, None, Some(timed_out)),
        (
            Some("Update waits: 3 trials timed out".to_owned()),
            Some((
                "Update waits: 3 trials timed out.".to_owned(),
                "A trial that never finishes counts as failed, so the update doesn't apply on \
                 its own."
                    .to_owned(),
                vec![
                    UpdateCheckAction::RunCheckAgain,
                    UpdateCheckAction::UseUpdateAnyway,
                ],
            )),
        )
    );
    assert_eq!(held(PauseReason::Chosen, None, None), (None, None));
    assert_eq!(
        [
            UpdateCheckAction::SeeCases,
            UpdateCheckAction::RunCheckAgain,
            UpdateCheckAction::UseUpdateAnyway
        ]
        .map(UpdateCheckAction::label),
        ["See cases", "Run check again", "Use the update anyway"]
    );
}

/// A check that was stopped, or couldn't start, isn't running: the row and card say so, with
/// Run check again and Use the update anyway, never "Its check runs …".
#[test]
fn a_stopped_check_says_so_and_offers_to_run_it_again_or_take_the_update() {
    let stopped = WaitingUpdate {
        check_stopped: true,
        ..waiting(PauseReason::Checking)
    };
    assert_eq!(
        library_row(&stopped, None, 0, utc()).as_deref(),
        Some("Update waits: check stopped")
    );
    assert_eq!(
        library_banner(&stopped, None, 0, utc()),
        Some(UpdateCheckBanner {
            title: "Check stopped".to_owned(),
            body: "The update to v6 waits. Its check stopped before it finished.".to_owned(),
            checking: false,
            actions: vec![
                UpdateCheckAction::RunCheckAgain,
                UpdateCheckAction::UseUpdateAnyway,
            ],
        })
    );
}
