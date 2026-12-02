//! Reading a drawn frame, applying acts as real input events, and evaluating expectations.
//!
//! [`crate::driver::check`] runs a whole scenario with these; [`apply`] takes the way to enter
//! the window and settle it as its `step` closure, so a test can also drive one act directly.

use crate::driver::WindowGone;
use crate::frame::{Focus, FrameNode};
use crate::query::{Query, with_nearest};
use crate::report::Failure;
use crate::scenario::{Act, Expectation};
use gpui::{
    App, KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PlatformInput, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, Window, point,
    px,
};
use std::fmt;

/// The most Tab presses an `activate` act makes looking for its target.
const MAX_TABS: usize = 64;

/// The most wheel steps a `scroll_to` act turns looking for its target.
const MAX_SCROLL_STEPS: usize = 40;

/// How far one wheel step scrolls, in pixels.
const SCROLL_STEP: f32 = 120.;

/// How many matches an ambiguity error lists.
const LISTED_MATCHES: usize = 5;

/// Why an act could not be carried out. The scenario fails with this as the act's `actual`.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ActError {
    #[error("{}", with_nearest("no painted control matches", nearest))]
    NotFound { nearest: Vec<String> },
    #[error("{count} controls match ({}); narrow the query with `name` or `id`", matches.join(", "))]
    Ambiguous { count: usize, matches: Vec<String> },
    #[error("{0} has no observed focus binding, so keyboard focus on it cannot be confirmed")]
    FocusUnknown(String),
    #[error("{MAX_TABS} Tab presses never focused {0}")]
    FocusNotReached(String),
    #[error(transparent)]
    Window(#[from] WindowGone),
}

/// Reads every observed accessibility node of the window's last drawn frame.
pub fn frame_nodes(window: &Window) -> Vec<FrameNode> {
    let snapshots = gpui_base::test_support::snapshots(window);
    // A proxy (an input's frame) carries its editor's semantics and the bounds a person sees
    // and points at; it stands in for the editor, whose own bounds cover its whole text.
    let owners: Vec<&[gpui::ElementId]> = snapshots
        .iter()
        .filter_map(gpui_base::test_support::ElementSnapshot::semantic_owner)
        .collect();
    snapshots
        .iter()
        .filter(|snapshot| !owners.contains(&snapshot.path()))
        .map(FrameNode::from_snapshot)
        .collect()
}

/// The single painted node `query` matches.
fn one<'a>(query: &Query, nodes: &'a [FrameNode]) -> Result<&'a FrameNode, ActError> {
    let found = query.find(nodes);
    match found.as_slice() {
        [node] => Ok(node),
        [] => Err(ActError::NotFound {
            nearest: query.nearest(nodes),
        }),
        many => Err(ActError::Ambiguous {
            count: many.len(),
            matches: many
                .iter()
                .take(LISTED_MATCHES)
                .map(|node| node.describe())
                .collect(),
        }),
    }
}

/// A window input: entered with `&mut Window` and `&mut App` as the act's step closure gets them.
pub type Input<'a> = dyn FnMut(&mut Window, &mut App) -> Result<(), ActError> + 'a;

/// Carries out `act` as input events.
///
/// `step` runs one input inside the window, then runs every
/// ready task and draws until settled, so each input sees the frame the previous one produced.
/// The caller advances the clock by [`QUIET_PERIOD`] and settles again afterwards.
///
/// # Errors
///
/// Returns [`ActError`] when the act's target is missing, ambiguous, or unreachable, or when
/// `step` cannot enter the window.
pub fn apply(
    act: &Act,
    mut step: impl FnMut(&mut Input<'_>) -> Result<(), ActError>,
) -> Result<(), ActError> {
    match act {
        Act::Click(query) => step(&mut |window, cx| click(query, window, cx)),
        Act::Type { target, text } => {
            step(&mut |window, cx| click(target, window, cx))?;
            step(&mut |window, cx| {
                for character in text.chars() {
                    let key = character.to_string();
                    window.dispatch_keystroke(
                        Keystroke {
                            modifiers: Modifiers::default(),
                            key: key.clone(),
                            key_char: Some(key),
                        },
                        cx,
                    );
                }
                Ok(())
            })
        }
        Act::Activate(query) => {
            let mut focused = false;
            for _ in 0..=MAX_TABS {
                step(&mut |window, cx| {
                    let nodes = frame_nodes(window);
                    let node = one(query, &nodes)?;
                    match node.focus {
                        Focus::Focused => focused = true,
                        Focus::Unfocused => press(window, cx, "tab"),
                        Focus::Unknown => return Err(ActError::FocusUnknown(node.describe())),
                    }
                    Ok(())
                })?;
                if focused {
                    return step(&mut |window, cx| {
                        press_and_release(window, cx, "enter");
                        Ok(())
                    });
                }
            }
            let mut described = query.to_string();
            step(&mut |window, _| {
                if let Ok(node) = one(query, &frame_nodes(window)) {
                    described = node.describe();
                }
                Ok(())
            })?;
            Err(ActError::FocusNotReached(described))
        }
        Act::Key(keys) => {
            for keystroke in keys.keystrokes() {
                step(&mut |window, cx| {
                    window.dispatch_keystroke(keystroke.clone(), cx);
                    Ok(())
                })?;
            }
            Ok(())
        } // No input: the driver lets the time pass (`driver::check`).
        Act::WaitMs(_) => Ok(()),
        Act::ScrollTo(query) => scroll_to(query, &mut step),
    }
}

/// Turns the wheel over the largest painted scroll area (the page, not a sidebar) until the one
/// control `query` matches is painted wholly inside the viewport.
fn scroll_to(
    query: &Query,
    step: &mut impl FnMut(&mut Input<'_>) -> Result<(), ActError>,
) -> Result<(), ActError> {
    for _ in 0..MAX_SCROLL_STEPS {
        let mut reached = false;
        step(&mut |window, cx| {
            let nodes = frame_nodes(window);
            let viewport = gpui::Bounds::new(point(px(0.), px(0.)), window.viewport_size());
            if let [node] = query.find(&nodes).as_slice()
                && node.visible
                && node.bounds.top() >= viewport.top()
                && node.bounds.bottom() <= viewport.bottom()
            {
                reached = true;
                return Ok(());
            }
            // The part of each scroll area inside the window: an area may run past its bottom.
            let Some(area) = nodes
                .iter()
                .filter(|node| node.is_scroll_area())
                .map(|node| node.bounds.intersect(&viewport))
                .max_by(|a, b| {
                    let size = |area: &gpui::Bounds<gpui::Pixels>| {
                        f32::from(area.size.width) * f32::from(area.size.height)
                    };
                    size(a).total_cmp(&size(b))
                })
            else {
                return Err(ActError::NotFound {
                    nearest: query.nearest(&nodes),
                });
            };
            window.dispatch_event(
                PlatformInput::Scroll(ScrollEvent {
                    position: area.center(),
                    delta: ScrollDelta::Pixels(point(px(0.), px(-SCROLL_STEP))),
                    modifiers: Modifiers::default(),
                    touch_phase: TouchPhase::Moved,
                    source: ScrollSource::Pointer,
                }),
                cx,
            );
            Ok(())
        })?;
        if reached {
            return Ok(());
        }
    }
    let mut nearest = Vec::new();
    step(&mut |window, _| {
        nearest = query.nearest(&frame_nodes(window));
        Ok(())
    })?;
    Err(ActError::NotFound { nearest })
}

/// Moves the mouse to the center of the one control `query` matches, then presses and releases
/// the left button there.
fn click(query: &Query, window: &mut Window, cx: &mut App) -> Result<(), ActError> {
    let position = one(query, &frame_nodes(window))?.center();
    let modifiers = Modifiers::default();
    window.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers,
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
    Ok(())
}

/// Presses one keystroke written in GPUI's syntax; `keystroke` is always a valid literal here.
fn press(window: &mut Window, cx: &mut App, keystroke: &str) {
    if let Ok(keystroke) = Keystroke::parse_with_os(keystroke, cx.platform_info().os) {
        window.dispatch_keystroke(keystroke, cx);
    }
}

/// Presses `keystroke` and releases it, as a person does: a focused button clicks on the
/// release of Return or Space, so a press alone never activates it.
fn press_and_release(window: &mut Window, cx: &mut App, keystroke: &str) {
    if let Ok(keystroke) = Keystroke::parse_with_os(keystroke, cx.platform_info().os) {
        window.dispatch_keystroke(keystroke.clone(), cx);
        window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
    }
}

/// When a frame was drawn while a scenario ran: before its first act, while an act's input
/// settled, or after an act's quiet period.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Moment {
    /// Mounting settled, before any act.
    BeforeActs,
    /// One input of act `n` (counted from 0) settled.
    During(usize),
    /// Act `n` (counted from 0) settled after the quiet period.
    After(usize),
}

impl fmt::Display for Moment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BeforeActs => write!(f, "before any act"),
            Self::During(act) => write!(f, "during act {act}"),
            Self::After(act) => write!(f, "after act {act}"),
        }
    }
}

/// A scenario's [`Expectation::Never`] queries, checked on every frame drawn, and where each
/// first matched.
///
/// The driver observes every settle round's frame, the final one included, so [`evaluate`]
/// leaves `Never` to this watch and nothing is reported twice.
#[derive(Debug)]
pub struct NeverWatch<'a> {
    watched: Vec<Watched<'a>>,
}

#[derive(Debug)]
struct Watched<'a> {
    expectation: &'a Expectation,
    query: &'a Query,
    /// The first sighting, as the failure's `actual`.
    seen: Option<String>,
}

impl<'a> NeverWatch<'a> {
    /// Watches every [`Expectation::Never`] among `expectations`.
    #[must_use]
    pub fn new(expectations: &'a [Expectation]) -> Self {
        let watched = expectations
            .iter()
            .filter_map(|expectation| match expectation {
                Expectation::Never(query) => Some(Watched {
                    expectation,
                    query,
                    seen: None,
                }),
                _ => None,
            })
            .collect();
        Self { watched }
    }

    /// Whether there is nothing to watch, so frames need not be read.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.watched.is_empty()
    }

    /// Checks one drawn frame, settle round `round` (counted from 1) at `moment`. Only the first
    /// sighting of each query is kept.
    pub fn observe(&mut self, nodes: &[FrameNode], moment: Moment, round: usize) {
        for watched in self
            .watched
            .iter_mut()
            .filter(|watched| watched.seen.is_none())
        {
            let found = watched.query.find(nodes);
            if !found.is_empty() {
                watched.seen = Some(format!(
                    "present {moment}, round {round}: {}",
                    listed(&found)
                ));
            }
        }
    }

    /// One failure per query seen on any observed frame.
    #[must_use]
    pub fn failures(self) -> Vec<Failure> {
        self.watched
            .into_iter()
            .filter_map(|watched| {
                watched.seen.map(|actual| Failure {
                    expectation: watched.expectation.to_string(),
                    actual,
                })
            })
            .collect()
    }
}

/// The failures among `expectations` on a frame whose nodes are `nodes`.
///
/// [`Expectation::Never`] spans every frame, not one, so it is left to [`NeverWatch`].
#[must_use]
pub fn evaluate(expectations: &[Expectation], nodes: &[FrameNode]) -> Vec<Failure> {
    expectations
        .iter()
        .filter_map(|expectation| {
            check(expectation, nodes).err().map(|actual| Failure {
                expectation: expectation.to_string(),
                actual,
            })
        })
        .collect()
}

fn check(expectation: &Expectation, nodes: &[FrameNode]) -> Result<(), String> {
    match expectation {
        Expectation::Present(query) => {
            if query.find(nodes).is_empty() {
                Err(with_nearest("absent", &query.nearest(nodes)))
            } else {
                Ok(())
            }
        }
        Expectation::Absent(query) => {
            let found = query.find(nodes);
            if found.is_empty() {
                Ok(())
            } else {
                Err(format!("present: {}", listed(&found)))
            }
        }
        // Checked across frames by `NeverWatch`, which sees this frame too.
        Expectation::Never(_) => Ok(()),
        Expectation::Count { query, count } => {
            let found = query.find(nodes);
            match found.len() {
                actual if actual == *count => Ok(()),
                0 => Err(with_nearest("0", &query.nearest(nodes))),
                actual => Err(format!("{actual}: {}", listed(&found))),
            }
        }
        Expectation::Focused(query) => {
            let node = one(query, nodes).map_err(|error| error.to_string())?;
            match node.focus {
                Focus::Focused => Ok(()),
                Focus::Unknown => Err(ActError::FocusUnknown(node.describe()).to_string()),
                Focus::Unfocused => {
                    let holder = nodes
                        .iter()
                        .find(|other| other.visible && other.focus == Focus::Focused);
                    Err(holder.map_or_else(
                        || "not focused; no observed control holds focus".to_owned(),
                        |holder| format!("not focused; focus is on {}", holder.describe()),
                    ))
                }
            }
        }
        Expectation::Disabled(query) => {
            let node = one(query, nodes).map_err(|error| error.to_string())?;
            if node.disabled == Some(true) {
                Ok(())
            } else {
                Err(format!("{} is enabled", node.describe()))
            }
        }
        Expectation::Selected(query) => {
            let node = one(query, nodes).map_err(|error| error.to_string())?;
            match node.selected {
                Some(true) => Ok(()),
                Some(false) => Err(format!("{} is not selected", node.describe())),
                None => Err(format!("{} exposes no selected state", node.describe())),
            }
        }
    }
}

fn listed(found: &[&FrameNode]) -> String {
    let mut shown: Vec<String> = found
        .iter()
        .take(LISTED_MATCHES)
        .map(|node| node.describe())
        .collect();
    if found.len() > LISTED_MATCHES {
        shown.push(format!("and {} more", found.len() - LISTED_MATCHES));
    }
    shown.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::RoleName;
    use gpui::{Bounds, point, px, size};

    fn node(role: gpui::Role, label: &str, y: f32) -> FrameNode {
        FrameNode {
            role: Some(role),
            label: Some(label.to_owned()),
            id: String::new(),
            bounds: Bounds::new(point(px(0.), px(y)), size(px(10.), px(10.))),
            visible: true,
            focus: Focus::Unfocused,
            disabled: None,
            selected: None,
        }
    }

    fn actuals(expectations: &[Expectation], nodes: &[FrameNode]) -> Vec<String> {
        evaluate(expectations, nodes)
            .into_iter()
            .map(|failure| format!("{} => {}", failure.expectation, failure.actual))
            .collect()
    }

    #[test]
    fn met_expectations_report_nothing() {
        let mut search = node(gpui::Role::TextInput, "Search resources", 0.);
        search.focus = Focus::Focused;
        let mut save = node(gpui::Role::Button, "Save", 10.);
        save.disabled = Some(true);
        let mut usage = node(gpui::Role::Button, "Usage", 40.);
        usage.selected = Some(true);
        let nodes = [
            search,
            save,
            usage,
            node(gpui::Role::ListBoxOption, "Code Review", 20.),
            node(gpui::Role::ListBoxOption, "SQL Review", 30.),
        ];
        let expectations = [
            Expectation::Present(Query::role(RoleName::Textbox)),
            Expectation::Absent(Query::name("Gone")),
            Expectation::Focused(Query::role(RoleName::Textbox)),
            Expectation::Disabled(Query::name("Save")),
            Expectation::Selected(Query::name("Usage")),
            Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 2,
            },
        ];
        assert_eq!(actuals(&expectations, &nodes), Vec::<String>::new());
    }

    #[test]
    fn unmet_expectations_say_what_the_frame_shows_instead() {
        let mut search = node(gpui::Role::TextInput, "Search resources", 0.);
        search.focus = Focus::Focused;
        let nodes = [
            search,
            node(gpui::Role::Button, "Add skill", 10.),
            node(gpui::Role::ListBoxOption, "Code Review", 20.),
        ];
        let expectations = [
            Expectation::Present(Query::role(RoleName::Button).named("Add")),
            Expectation::Absent(Query::role(RoleName::Listitem)),
            Expectation::Focused(Query::name("Add skill")),
            Expectation::Disabled(Query::name("Add skill")),
            Expectation::Count {
                query: Query::role(RoleName::Listitem),
                count: 2,
            },
            Expectation::Focused(Query::name("Missing")),
        ];
        assert_eq!(
            actuals(&expectations, &nodes),
            [
                "present(button \"Add\") => absent; nearest: button \"Add skill\"",
                "absent(listitem) => present: listboxoption \"Code Review\"",
                "focused(\"Add skill\") => not focused; focus is on textinput \"Search resources\"",
                "disabled(\"Add skill\") => button \"Add skill\" is enabled",
                "count(listitem) == 2 => 1: listboxoption \"Code Review\"",
                "focused(\"Missing\") => no painted control matches; nearest: button \"Add skill\", \
                 listboxoption \"Code Review\", textinput \"Search resources\"",
            ]
        );
    }

    /// A `Never` query fails on the first frame it matches, however briefly, and says when.
    #[test]
    fn a_never_expectation_reports_the_first_frame_it_matched() {
        let retry = Query::role(RoleName::Button).named("Try again");
        let expectations = [
            Expectation::Never(retry.clone()),
            Expectation::Never(Query::name("Not seen")),
            Expectation::Absent(retry),
        ];
        let mut watch = NeverWatch::new(&expectations);
        let content = [node(gpui::Role::Label, "Content", 0.)];
        let flashed = [node(gpui::Role::Button, "Try again", 0.)];
        watch.observe(&content, Moment::BeforeActs, 1);
        watch.observe(&flashed, Moment::After(0), 2);
        watch.observe(&flashed, Moment::After(1), 1);
        watch.observe(&content, Moment::After(1), 2);
        // The final frame no longer shows it, so `Absent` passes and `evaluate` skips `Never`.
        assert_eq!(actuals(&expectations, &content), Vec::<String>::new());
        assert_eq!(
            watch
                .failures()
                .into_iter()
                .map(|failure| format!("{} => {}", failure.expectation, failure.actual))
                .collect::<Vec<_>>(),
            ["never(button \"Try again\") => present after act 0, round 2: button \"Try again\""]
        );
    }

    /// The final frame is one of the observed frames: a node shown only there still fails, once.
    #[test]
    fn a_never_expectation_fails_once_for_a_node_on_the_final_frame_only() {
        let expectations = [Expectation::Never(Query::name("Error"))];
        let mut watch = NeverWatch::new(&expectations);
        let last = [node(gpui::Role::Alert, "Error", 0.)];
        watch.observe(&[], Moment::BeforeActs, 1);
        watch.observe(&last, Moment::BeforeActs, 2);
        assert_eq!(actuals(&expectations, &last), Vec::<String>::new());
        assert_eq!(
            watch.failures(),
            [Failure {
                expectation: "never(\"Error\")".to_owned(),
                actual: "present before any act, round 2: alert \"Error\"".to_owned(),
            }]
        );
        assert!(NeverWatch::new(&[Expectation::Absent(Query::name("Error"))]).is_empty());
    }

    #[test]
    fn a_selected_expectation_names_an_unselected_or_stateless_match() {
        let mut prompts = node(gpui::Role::Button, "Prompts", 0.);
        prompts.selected = Some(false);
        let nodes = [prompts, node(gpui::Role::Button, "Help", 10.)];
        let expectations = [
            Expectation::Selected(Query::name("Prompts")),
            Expectation::Selected(Query::name("Help")),
        ];
        assert_eq!(
            actuals(&expectations, &nodes),
            [
                "selected(\"Prompts\") => button \"Prompts\" is not selected",
                "selected(\"Help\") => button \"Help\" exposes no selected state",
            ]
        );
    }

    #[test]
    fn an_act_target_must_be_exactly_one_painted_control() {
        let nodes = [
            node(gpui::Role::Button, "Edit", 0.),
            node(gpui::Role::Button, "Edit", 10.),
        ];
        assert_eq!(
            one(&Query::name("Edit"), &nodes)
                .err()
                .map(|error| error.to_string()),
            Some(
                "2 controls match (button \"Edit\", button \"Edit\"); narrow the query with \
                 `name` or `id`"
                    .to_owned()
            )
        );
        assert!(matches!(
            one(&Query::name("Edi"), &nodes),
            Err(ActError::NotFound { .. })
        ));
    }

    mod observed {
        use super::super::frame_nodes;
        use crate::frame::FrameNode;
        use gpui::{Context, IntoElement, Render, TestAppContext, Window, div, prelude::*};

        fn named<'a>(nodes: &'a [FrameNode], id: &str) -> &'a FrameNode {
            nodes
                .iter()
                .find(|node| node.id == id)
                .unwrap_or_else(|| panic!("{id} is not observed"))
        }

        /// A disabled button tells assistive technology it cannot act, as it looks.
        #[gpui::test]
        fn a_disabled_button_is_disabled_for_assistive_technology(cx: &mut TestAppContext) {
            struct Buttons;
            impl Render for Buttons {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    div()
                        .child(gpui_base::Button::new("off").child("Save").disabled(true))
                        .child(gpui_base::Button::new("on").child("Save"))
                }
            }
            let (_, cx) = cx.add_window_view(|_, _| Buttons);
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let nodes = frame_nodes(window);
                assert_eq!(named(&nodes, "off").disabled, Some(true));
                assert_eq!(named(&nodes, "on").disabled, None);
            });
        }

        /// Activate presses and releases Return, so a button, which clicks on release, acts.
        #[gpui::test]
        fn activate_clicks_a_button_from_the_keyboard(cx: &mut TestAppContext) {
            use crate::query::{Query, RoleName};
            use crate::scenario::Act;
            use std::{cell::Cell, rc::Rc};
            struct Back(Rc<Cell<usize>>, gpui::FocusHandle);
            impl Render for Back {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    let clicks = self.0.clone();
                    // The app's root moves focus on Tab; this bare window does it itself.
                    div()
                        .track_focus(&self.1)
                        .on_key_down(|event, window, cx| {
                            if event.keystroke.key == "tab" {
                                window.focus_next(cx);
                            }
                        })
                        .child(
                            gpui_base::Button::new("back")
                                .accessibility_label("Back")
                                .child("Back")
                                .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
                        )
                }
            }
            let clicks = Rc::new(Cell::new(0));
            let (_, cx) = cx.add_window_view(|window, cx| {
                let root = cx.focus_handle();
                root.focus(window, cx);
                Back(clicks.clone(), root)
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let activated = super::super::apply(
                &Act::Activate(Query::role(RoleName::Button).named("Back")),
                |input| {
                    cx.update(|window, cx| {
                        input(window, cx)?;
                        window.draw(cx).clear(cx);
                        Ok(())
                    })
                },
            );
            assert_eq!(activated, Ok(()));
            assert_eq!(clicks.get(), 1);
        }

        /// Scroll to turns the wheel over the page's scroll area until a button below the fold
        /// is painted inside the window.
        #[gpui::test]
        fn scroll_to_brings_a_control_below_the_fold_into_view(cx: &mut TestAppContext) {
            use crate::query::{Query, RoleName};
            use crate::scenario::Act;
            use gpui_base::TestSupportExt as _;
            struct Page;
            impl Render for Page {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    div().size_full().child(
                        div()
                            .id("page")
                            .test_support()
                            .role(gpui::Role::ScrollView)
                            .size_full()
                            .overflow_y_scroll()
                            .child(div().h(gpui::px(3000.)))
                            .child(
                                gpui_base::Button::new("below")
                                    .accessibility_label("Below")
                                    .child("Below"),
                            ),
                    )
                }
            }
            let (_, cx) = cx.add_window_view(|_, _| Page);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let below = Query::role(RoleName::Button).named("Below");
            let scrolled = super::super::apply(&Act::ScrollTo(below.clone()), |input| {
                cx.update(|window, cx| {
                    input(window, cx)?;
                    window.draw(cx).clear(cx);
                    Ok(())
                })
            });
            assert_eq!(scrolled, Ok(()));
            cx.update(|window, _| {
                let nodes = super::super::frame_nodes(window);
                let found = below.find(&nodes);
                let [node] = found.as_slice() else {
                    panic!("one Below: {found:?}");
                };
                assert!(
                    node.bounds.bottom() <= window.viewport_size().height,
                    "{node:?}"
                );
            });
        }
    }
}
