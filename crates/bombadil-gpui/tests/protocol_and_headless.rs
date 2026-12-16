//! Integration tests for `bombadil-gpui`: headless GPUI driving, observation, JSONL v0
//! protocol round-trips, `not_applied` handling, and 2×2 contact-sheet stitching.

#![cfg(feature = "test-support")]

use bombadil_gpui::action::{
    Action, ClickKind, MAX_ADVANCE_CLOCK_MS, MAX_QUIET_MS, MAX_STEP_ROUNDS, StepMode, TargetQuery,
};
use bombadil_gpui::app::{ActionOutcome, BombadilApp, Mounted};
use bombadil_gpui::backend::Backend;
use bombadil_gpui::protocol::{PROTOCOL_VERSION, run_jsonl};
use bombadil_gpui::screenshot::{
    ContactSheetFrames, downscale_logical, encode_png, stitch_contact_sheet,
};
use bombadil_gpui::session::Session;
use gpui::{
    App, AppContext as _, AssetSource, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, Role, Size, StatefulInteractiveElement as _,
    Styled as _, Window, div, px, size,
};
use gpui_base::TestSupportExt as _;
use image::{Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Cursor;
use std::sync::Arc;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct CounterView {
    count: u32,
    hovered: bool,
    last_key: String,
    focus: FocusHandle,
}

impl CounterView {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            count: 0,
            hovered: false,
            last_key: String::new(),
            focus: cx.focus_handle(),
        }
    }
}

impl Render for CounterView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("counter-root")
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                this.last_key.push_str(&event.keystroke.key);
                cx.notify();
            }))
            .child(
                div()
                    .id("increment-btn")
                    .w(px(120.))
                    .h(px(40.))
                    .role(Role::Button)
                    .aria_label(format!("Increment ({})", self.count))
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        this.hovered = *hovered;
                        cx.notify();
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.count += 1;
                        cx.notify();
                    }))
                    .test_support(),
            )
    }
}

#[derive(Debug, Deserialize, Serialize)]
enum CounterCustom {
    Reset,
    /// Focuses the counter, so typed keys reach it.
    Focus,
}

#[derive(Debug, thiserror::Error)]
#[error("counter error")]
struct CounterError;

struct CounterApp {
    view: Option<Entity<CounterView>>,
}

impl CounterApp {
    const fn new() -> Self {
        Self { view: None }
    }
}

impl BombadilApp for CounterApp {
    type Root = CounterView;
    type CustomAction = CounterCustom;
    type Error = CounterError;

    fn name(&self) -> &'static str {
        "counter"
    }

    fn assets(&self) -> Arc<dyn AssetSource> {
        Arc::new(())
    }

    fn initial_size(&self) -> Size<Pixels> {
        size(px(400.), px(300.))
    }

    fn prepare(&mut self, _cx: &mut App) -> Result<(), Self::Error> {
        Ok(())
    }

    fn mount(&mut self, _window: &mut Window, cx: &mut App) -> Mounted<Self::Root, Self::Error> {
        let view = cx.new(CounterView::new);
        self.view = Some(view.clone());
        Mounted::ok(view)
    }

    fn observe_extra(&self, _window: &Window, cx: &App) -> Option<Value> {
        let view = self.view.as_ref()?;
        let state = view.read(cx);
        Some(json!({
            "count": state.count,
            "hovered": state.hovered,
            "last_key": state.last_key,
        }))
    }

    fn apply_custom(
        &mut self,
        action: Self::CustomAction,
        window: &mut Window,
        cx: &mut App,
    ) -> ActionOutcome {
        let Some(view) = &self.view else {
            return ActionOutcome::NotApplied("view not mounted".to_owned());
        };
        match action {
            CounterCustom::Reset => view.update(cx, |this, cx| {
                this.count = 0;
                cx.notify();
            }),
            CounterCustom::Focus => view.read(cx).focus.clone().focus(window, cx),
        }
        ActionOutcome::Applied
    }
}

#[test]
fn headless_session_drives_clicks_hover_resize_and_custom_actions() -> TestResult {
    let mut session = Session::open(CounterApp::new(), Backend::headless(7))?;

    let initial = session.observe()?;
    assert!(initial.observation.settled);
    assert_eq!(initial.observation.viewport, [400.0, 300.0]);
    assert_eq!(
        initial
            .observation
            .app
            .as_ref()
            .and_then(|v| v["count"].as_u64()),
        Some(0)
    );
    let button = initial
        .observation
        .elements
        .iter()
        .find(|el| el.id == "increment-btn")
        .ok_or("increment button not observed")?;
    assert_eq!(button.role.as_deref(), Some("button"));
    assert!(button.interactive);

    // Click by semantic target.
    let after_click = session.step(Action::ClickTarget {
        target: TargetQuery {
            id: Some("increment-btn".to_owned()),
            role: Some("button".to_owned()),
            label: None,
        },
        kind: ClickKind::Single,
        step: StepMode::default(),
    })?;
    assert_eq!(after_click.outcome, ActionOutcome::Applied);
    assert_eq!(
        after_click
            .observation
            .app
            .as_ref()
            .and_then(|v| v["count"].as_u64()),
        Some(1)
    );

    // Click by exact path in Burst mode.
    let path = button.path.clone();
    let after_burst = session.step(Action::ClickElement {
        path: path.clone(),
        kind: ClickKind::Single,
        step: StepMode::Burst { rounds: 1 },
    })?;
    assert_eq!(
        after_burst
            .observation
            .app
            .as_ref()
            .and_then(|v| v["count"].as_u64()),
        Some(2)
    );

    // Hover element.
    let after_hover = session.step(Action::HoverElement {
        path,
        step: StepMode::default(),
    })?;
    assert_eq!(
        after_hover
            .observation
            .app
            .as_ref()
            .and_then(|v| v["hovered"].as_bool()),
        Some(true)
    );

    // Custom Reset action.
    let after_reset = session.step(Action::Custom {
        action: CounterCustom::Reset,
        step: StepMode::default(),
    })?;
    assert_eq!(
        after_reset
            .observation
            .app
            .as_ref()
            .and_then(|v| v["count"].as_u64()),
        Some(0)
    );

    // Resize updates viewport.
    let after_resize = session.step(Action::Resize {
        width: 720.0,
        height: 800.0,
        step: StepMode::default(),
    })?;
    assert_eq!(after_resize.observation.viewport, [720.0, 800.0]);

    // Stale/missing target reports NotApplied cleanly.
    let missed = session.step(Action::ClickTarget {
        target: TargetQuery {
            id: Some("does-not-exist".to_owned()),
            role: None,
            label: None,
        },
        kind: ClickKind::Single,
        step: StepMode::default(),
    })?;
    assert!(matches!(missed.outcome, ActionOutcome::NotApplied(_)));

    session.close();
    Ok(())
}

#[test]
fn jsonl_protocol_round_trip_and_monotonic_timestamps() -> TestResult {
    let mut session = Session::open(CounterApp::new(), Backend::headless(11))?;

    let requests = [
        json!({
            "type": "apply_action",
            "action": {
                "ClickTarget": {
                    "target": { "id": "increment-btn", "role": "button" }
                }
            }
        }),
        json!({
            "type": "apply_action",
            "action": { "UnknownVariant": {} }
        }),
        json!({ "type": "terminate" }),
    ]
    .into_iter()
    .map(|value| value.to_string())
    .collect::<Vec<_>>()
    .join("\n")
        + "\n";

    let mut out = Vec::new();
    run_jsonl(&mut session, Cursor::new(requests.as_bytes()), &mut out)?;
    session.close();

    let lines: Vec<Value> = String::from_utf8(out)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;

    assert_eq!(
        lines.len(),
        4,
        "initialized + initial state + 2 action states"
    );
    assert_eq!(lines[0]["type"], "initialized");
    assert_eq!(lines[0]["protocol"], PROTOCOL_VERSION);
    assert_eq!(lines[0]["name"], "counter");

    assert_eq!(lines[1]["type"], "state");
    assert_eq!(lines[1]["state"]["app"]["count"], 0);
    assert!(lines[1].get("not_applied").is_none());

    assert_eq!(lines[2]["type"], "state");
    assert_eq!(lines[2]["state"]["app"]["count"], 1);
    assert!(lines[2].get("not_applied").is_none());

    assert_eq!(lines[3]["type"], "state");
    assert!(
        lines[3]["not_applied"]
            .as_str()
            .is_some_and(|reason| reason.contains("unsupported action"))
    );

    let ts1 = lines[1]["timestamp_us"].as_u64().ok_or("missing ts1")?;
    let ts2 = lines[2]["timestamp_us"].as_u64().ok_or("missing ts2")?;
    let ts3 = lines[3]["timestamp_us"].as_u64().ok_or("missing ts3")?;
    assert!(ts1 <= ts2 && ts2 <= ts3);
    Ok(())
}

#[test]
fn wire_numbers_above_their_maximum_are_not_applied() -> TestResult {
    let mut session = Session::open(CounterApp::new(), Backend::headless(13))?;
    let click = |step: Value| json!({ "ClickTarget": { "target": { "id": "increment-btn" }, "step": step } });
    let cases = [
        (
            json!({ "AdvanceClock": { "ms": MAX_ADVANCE_CLOCK_MS + 1 } }),
            "advance_clock ms",
        ),
        (
            click(json!({ "kind": "settled", "max_rounds": MAX_STEP_ROUNDS + 1 })),
            "max_rounds",
        ),
        (
            click(json!({ "kind": "settled", "quiet_ms": MAX_QUIET_MS + 1 })),
            "quiet_ms",
        ),
        (
            click(json!({ "kind": "burst", "rounds": MAX_STEP_ROUNDS + 1 })),
            "burst rounds",
        ),
    ];
    let mut requests: Vec<String> = cases
        .iter()
        .map(|(action, _)| json!({ "type": "apply_action", "action": action }).to_string())
        .collect();
    // At the maximum, the action applies.
    requests.push(
        json!({
            "type": "apply_action",
            "action": click(json!({ "kind": "burst", "rounds": MAX_STEP_ROUNDS })),
        })
        .to_string(),
    );
    requests.push(json!({ "type": "terminate" }).to_string());

    let mut out = Vec::new();
    run_jsonl(
        &mut session,
        Cursor::new(requests.join("\n").into_bytes()),
        &mut out,
    )?;
    session.close();
    let states: Vec<Value> = String::from_utf8(out)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;

    // `initialized`, the initial state, then one state per action.
    assert_eq!(states.len(), 2 + cases.len() + 1);
    for ((_, named), state) in cases.iter().zip(&states[2..]) {
        let reason = state["not_applied"].as_str().unwrap_or_default();
        assert!(
            reason.starts_with(named) && reason.contains("is above the maximum"),
            "{named}: {state}"
        );
        assert_eq!(state["state"]["app"]["count"], 0, "{named} was applied");
    }
    let applied = &states[2 + cases.len()];
    assert_eq!(applied.get("not_applied"), None, "{applied}");
    assert_eq!(applied["state"]["app"]["count"], 1);
    Ok(())
}

#[test]
fn contact_sheet_stitches_four_quadrants_and_encodes_png() -> TestResult {
    let make = |w, h, color| RgbaImage::from_pixel(w, h, Rgba(color));
    let frames = ContactSheetFrames {
        light_regular: make(120, 80, [240, 240, 240, 255]),
        light_compact: make(60, 80, [220, 220, 220, 255]),
        dark_regular: make(120, 80, [20, 20, 24, 255]),
        dark_compact: make(60, 80, [30, 30, 36, 255]),
    };

    let stitched = stitch_contact_sheet(&frames);
    assert_eq!(stitched.dimensions(), (228, 208));

    let downscaled = downscale_logical(&stitched, 2.0);
    assert_eq!(downscaled.dimensions(), (114, 104));

    let png = encode_png(&stitched)?;
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    Ok(())
}

/// Double clicks, typing, key chords, scrolling and the clock reach the app as a person's input
/// would: each click of a double click counts, every typed character and chord arrives as a
/// keystroke, a scroll outside the window is refused, and advancing the clock settles.
#[test]
fn headless_session_types_presses_scrolls_and_advances_the_clock() -> TestResult {
    let mut session = Session::open(CounterApp::new(), Backend::headless(7))?;
    let app_value = |step: &bombadil_gpui::session::StepOutput, key: &str| {
        step.observation
            .app
            .as_ref()
            .map_or_default(|app| app[key].clone())
    };

    let double = session.step(Action::ClickPoint {
        x: 60.,
        y: 20.,
        kind: ClickKind::Double,
        step: StepMode::default(),
    })?;
    assert_eq!(double.outcome, ActionOutcome::Applied);
    assert_eq!(app_value(&double, "count"), json!(2));

    session.step(Action::Custom {
        action: CounterCustom::Focus,
        step: StepMode::default(),
    })?;
    let typed = session.step(Action::TypeText {
        text: "ab".to_owned(),
        step: StepMode::default(),
    })?;
    assert_eq!(app_value(&typed, "last_key"), json!("ab"));
    let pressed = session.step(Action::Key {
        chord: "x y".to_owned(),
        step: StepMode::default(),
    })?;
    assert_eq!(app_value(&pressed, "last_key"), json!("abxy"));

    let outside = session.step(Action::Scroll {
        x: 1000.,
        y: 20.,
        dx: 0.,
        dy: -40.,
        step: StepMode::default(),
    })?;
    assert!(
        matches!(outside.outcome, ActionOutcome::NotApplied(ref reason) if reason.contains("outside viewport")),
        "{:?}",
        outside.outcome
    );
    let inside = session.step(Action::Scroll {
        x: 60.,
        y: 20.,
        dx: 0.,
        dy: -40.,
        step: StepMode::default(),
    })?;
    assert_eq!(inside.outcome, ActionOutcome::Applied);

    let later = session.step(Action::AdvanceClock { ms: 250 })?;
    assert_eq!(later.outcome, ActionOutcome::Applied);
    assert!(later.observation.settled);
    Ok(())
}
