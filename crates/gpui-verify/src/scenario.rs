//! Scenarios as data: what to mount, what to do, and what the settled frame must show.
//!
//! An app names its routes, seeds, and faults with its own types ([`Route`], and any serde type
//! for the seed and the faults), so a scenario reads the same in Rust (beside the route it
//! covers) and in an ad hoc JSON file. Both executors run them through [`crate::driver::check`].
#![expect(
    clippy::empty_enums,
    reason = "`NoFault` is an uninhabited serde type, and `!` cannot derive `Deserialize`"
)]

use crate::query::Query;
use gpui::{Pixels, Size, px, size};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

/// A route a scenario can open on. Its [`Route::name`] is the route part of registry ids and,
/// by convention, its serde name in ad hoc JSON.
pub trait Route: Clone + fmt::Debug + PartialEq + Serialize + DeserializeOwned {
    /// The route's name: non-empty lowercase ASCII letters, digits, `-`, or `_`.
    fn name(&self) -> &str;
}

/// What an app's seed type must support: an app describes the state a frame starts from with
/// any serde type, such as an enum of fixtures.
pub trait Seed: Clone + fmt::Debug + PartialEq + Serialize + DeserializeOwned {}

impl<T: Clone + fmt::Debug + PartialEq + Serialize + DeserializeOwned> Seed for T {}

/// What an app's fault type must support.
///
/// An app describes what it makes go wrong while a frame runs (a read that answers busy, or
/// never answers) with any serde type. The app applies them itself as it mounts the frame; this
/// crate only carries them. [`NoFault`] is the type of an app that injects none.
pub trait Fault: Clone + fmt::Debug + PartialEq + Serialize + DeserializeOwned {}

impl<T: Clone + fmt::Debug + PartialEq + Serialize + DeserializeOwned> Fault for T {}

/// The fault type of an app that injects none: a scenario that lists a fault is rejected.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum NoFault {}

/// A scenario id: `route/state`, each part non-empty lowercase ASCII letters, digits, `-`, or
/// `_`. Screenshots are named after it.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ScenarioId(String);

/// Why a string is not a [`ScenarioId`].
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error(
    "scenario id {0:?} must be `route/state`: two non-empty parts of lowercase letters, digits, \
     `-`, or `_`, joined by one `/`"
)]
pub struct InvalidScenarioId(String);

impl TryFrom<String> for ScenarioId {
    type Error = InvalidScenarioId;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let part_ok = |part: &str| {
            !part.is_empty()
                && part.chars().all(|character| {
                    character.is_ascii_lowercase()
                        || character.is_ascii_digit()
                        || matches!(character, '-' | '_')
                })
        };
        match value.split_once('/') {
            Some((route, state)) if part_ok(route) && part_ok(state) => Ok(Self(value)),
            _ => Err(InvalidScenarioId(value)),
        }
    }
}

impl From<ScenarioId> for String {
    fn from(id: ScenarioId) -> Self {
        id.0
    }
}

impl ScenarioId {
    /// The id as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The file-name stem for this scenario's screenshots: the id with `/` as `-`.
    #[must_use]
    pub fn file_stem(&self) -> String {
        self.0.replace('/', "-")
    }

    /// The name of this scenario's frame in `appearance` at `width`, unique within a run and
    /// safe as one path component (`settings-general.light.regular`). It names the frame's
    /// screenshot and its own data copy, so neither depends on which frames ran before it.
    #[must_use]
    pub fn frame_name(&self, appearance: Appearance, width: WidthClass) -> String {
        format!(
            "{}.{}.{}",
            self.file_stem(),
            appearance.as_str(),
            width.as_str()
        )
    }
}

impl fmt::Display for ScenarioId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One scenario: a route in a seeded state, with the app's faults, driven by acts, then checked
/// on every theme and width.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
#[serde(bound(deserialize = "R: Route, S: Seed, F: Fault"))]
pub struct Scenario<R, S, F = NoFault> {
    /// `route/state`, unique in the registry.
    pub id: ScenarioId,
    /// The route the app opens on.
    pub route: R,
    /// What the app holds before the first frame.
    pub seed: S,
    /// What the app makes go wrong while the frame runs, whatever the seed.
    #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
    pub faults: Vec<F>,
    /// Interactions, in order, each followed by a settle.
    #[serde(default)]
    pub acts: Vec<Act>,
    /// Checks on the settled frame after the last act.
    #[serde(default)]
    pub expect: Vec<Expectation>,
    /// The widths the scenario runs at; empty runs it at every width the run asks for. For a
    /// state only one width shows, such as a sidebar a compact window hides.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub widths: Vec<WidthClass>,
}

impl<R: Route, S: Seed, F: Fault> Scenario<R, S, F> {
    /// A registry scenario `route/state` on `route` with `seed`, with no faults, acts, or
    /// expectations yet; the id's route part is always the route's name.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidScenarioId`] when `state` (or the route's name) is not a valid id part.
    pub fn new(route: R, state: &str, seed: S) -> Result<Self, InvalidScenarioId> {
        Ok(Self {
            id: ScenarioId::try_from(format!("{}/{state}", route.name()))?,
            route,
            seed,
            faults: Vec::new(),
            acts: Vec::new(),
            expect: Vec::new(),
            widths: Vec::new(),
        })
    }

    /// Runs the scenario only at `width`.
    #[must_use]
    pub fn only_at(mut self, width: WidthClass) -> Self {
        self.widths = vec![width];
        self
    }

    /// Whether the scenario runs at `width`.
    #[must_use]
    pub fn runs_at(&self, width: WidthClass) -> bool {
        self.widths.is_empty() || self.widths.contains(&width)
    }

    /// Adds a fault.
    #[must_use]
    pub fn fault(mut self, fault: F) -> Self {
        self.faults.push(fault);
        self
    }

    /// Adds an act.
    #[must_use]
    pub fn act(mut self, act: Act) -> Self {
        self.acts.push(act);
        self
    }

    /// Adds an expectation.
    #[must_use]
    pub fn expect(mut self, expectation: Expectation) -> Self {
        self.expect.push(expectation);
        self
    }
}

/// One interaction. Each runs to completion and the frame settles before the next.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Act {
    /// Presses and releases the left mouse button at the center of the one matching control.
    Click(Query),
    /// Moves keyboard focus to the one matching control with Tab, then presses and releases
    /// Enter (a button clicks on the release).
    Activate(Query),
    /// Clicks the one matching control, then types `text` one character at a time.
    Type { target: Query, text: String },
    /// Presses keystrokes, space-separated in GPUI's syntax (`enter`, `cmd-k`, `shift-tab`).
    Key(KeySequence),
    /// Lets this many milliseconds of test time pass with no input, as a person waiting: the
    /// clock advances in [`crate::driver::QUIET_PERIOD`] steps, settling after each, so a chain
    /// of timers (a retry after a backoff, then another) fires in order.
    WaitMs(u64),
    /// Turns the mouse wheel over the window's largest painted scroll area
    /// (`Role::ScrollView`), one step at a time, until the one matching control is painted
    /// wholly inside the viewport, as a person scrolls a long page to a control below it.
    ScrollTo(Query),
}

impl Act {
    /// A key act for a registered scenario, from a literal such as `"cmd-k"`. The literal is
    /// checked by [`validate_registry`] rather than here, so a route's scenario list keeps one
    /// error type.
    #[must_use]
    pub fn keys(keys: &'static str) -> Self {
        Self::Key(KeySequence(keys.to_owned()))
    }
}

/// A space-separated list of keystrokes, each valid in GPUI's syntax.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KeySequence(String);

/// Why a string is not a [`KeySequence`].
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InvalidKeySequence {
    #[error("a key act needs at least one keystroke")]
    Empty,
    #[error("{0:?} is not a keystroke; write e.g. `enter`, `escape`, `cmd-k`, `shift-tab`")]
    Keystroke(String),
}

impl TryFrom<String> for KeySequence {
    type Error = InvalidKeySequence;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.split_whitespace().next().is_none() {
            return Err(InvalidKeySequence::Empty);
        }
        if let Some(bad) = value
            .split_whitespace()
            .find(|part| gpui::Keystroke::parse_with_os(part, gpui::OperatingSystem::Mac).is_err())
        {
            return Err(InvalidKeySequence::Keystroke(bad.to_owned()));
        }
        Ok(Self(value))
    }
}

impl From<KeySequence> for String {
    fn from(keys: KeySequence) -> Self {
        keys.0
    }
}

impl KeySequence {
    /// The keystrokes, in order.
    #[must_use]
    pub fn keystrokes(&self) -> Vec<gpui::Keystroke> {
        self.0
            .split_whitespace()
            .filter_map(|part| {
                gpui::Keystroke::parse_with_os(part, gpui::OperatingSystem::Mac).ok()
            })
            .collect()
    }

    /// The sequence as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A check on the settled frame, or for [`Expectation::Never`], on every frame drawn. Queries
/// match painted nodes only.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Expectation {
    /// At least one node matches.
    Present(Query),
    /// No node matches.
    Absent(Query),
    /// No node matches on any frame drawn while the scenario runs: every settle round before,
    /// during, and after each act, not only the last frame. It catches a state that flashes
    /// past.
    Never(Query),
    /// Exactly one node matches and it holds keyboard focus.
    Focused(Query),
    /// Exactly one node matches and it is disabled.
    Disabled(Query),
    /// Exactly one node matches and it is selected (the current item of its set).
    Selected(Query),
    /// Exactly `count` nodes match.
    Count { query: Query, count: usize },
}

impl fmt::Display for Expectation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Present(query) => write!(f, "present({query})"),
            Self::Absent(query) => write!(f, "absent({query})"),
            Self::Never(query) => write!(f, "never({query})"),
            Self::Focused(query) => write!(f, "focused({query})"),
            Self::Disabled(query) => write!(f, "disabled({query})"),
            Self::Selected(query) => write!(f, "selected({query})"),
            Self::Count { query, count } => write!(f, "count({query}) == {count}"),
        }
    }
}

impl fmt::Display for Act {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Click(query) => write!(f, "click({query})"),
            Self::Activate(query) => write!(f, "activate({query})"),
            Self::Type { target, text } => write!(f, "type({target}, {text:?})"),
            Self::Key(keys) => write!(f, "key({:?})", keys.as_str()),
            Self::WaitMs(ms) => write!(f, "wait_ms({ms})"),
            Self::ScrollTo(query) => write!(f, "scroll_to({query})"),
        }
    }
}

/// A forced appearance; the system appearance never decides a frame.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Appearance {
    Light,
    Dark,
}

impl Appearance {
    /// Both, in report order.
    pub const ALL: [Self; 2] = [Self::Light, Self::Dark];

    /// The name used on the command line, in reports, and in screenshot names.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// Parses a command-line name.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|value| value.as_str() == name)
    }
}

/// A window width class. The app picks each class's size
/// ([`crate::app::VerifyApp::window_size`]); [`WidthClass::default_size`] is the default.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WidthClass {
    /// A narrow window, usually the app's minimum width.
    Compact,
    /// A typical desktop window.
    Regular,
}

impl WidthClass {
    /// Both, in report order.
    pub const ALL: [Self; 2] = [Self::Compact, Self::Regular];

    /// The name used on the command line, in reports, and in screenshot names.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Regular => "regular",
        }
    }

    /// Parses a command-line name.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|value| value.as_str() == name)
    }

    /// The default content size in logical pixels: 720x800 compact, 1280x800 regular.
    #[must_use]
    pub const fn default_size(self) -> Size<Pixels> {
        match self {
            Self::Compact => size(px(720.), px(800.)),
            Self::Regular => size(px(1280.), px(800.)),
        }
    }
}

/// The scenarios whose id matches any of `globs`; every scenario when `globs` is empty.
#[must_use]
pub fn select<R, S, F>(
    scenarios: Vec<Scenario<R, S, F>>,
    globs: &[String],
) -> Vec<Scenario<R, S, F>> {
    if globs.is_empty() {
        return scenarios;
    }
    scenarios
        .into_iter()
        .filter(|scenario| {
            globs
                .iter()
                .any(|glob| glob_matches(glob, scenario.id.as_str()))
        })
        .collect()
}

/// Whether `id` matches `glob`, where `*` matches any run of characters (including `/`) and
/// every other character matches itself.
#[must_use]
pub fn glob_matches(glob: &str, id: &str) -> bool {
    let mut parts = glob.split('*');
    let Some(first) = parts.next() else {
        return id.is_empty();
    };
    let Some(mut rest) = id.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        // No `*`: the whole id must equal the glob.
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// Why a scenario registry is invalid.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InvalidRegistry {
    #[error("{0} is registered twice")]
    Duplicate(ScenarioId),
    #[error("{id} does not start with its route's name {route:?}")]
    RouteMismatch { id: ScenarioId, route: String },
    #[error("{id}: {source}")]
    Keys {
        id: ScenarioId,
        source: InvalidKeySequence,
    },
}

/// Checks what registering scenarios in Rust cannot guarantee.
///
/// Ids are unique, each starts with its route's name, and every [`Act::keys`] literal is valid GPUI keystroke syntax. Call it from a
/// test over the app's registry; the runner also calls it before running anything.
///
/// # Errors
///
/// Returns the first [`InvalidRegistry`] found.
pub fn validate_registry<R: Route, S, F>(
    scenarios: &[Scenario<R, S, F>],
) -> Result<(), InvalidRegistry> {
    let mut seen = BTreeSet::new();
    for scenario in scenarios {
        if !seen.insert(scenario.id.as_str()) {
            return Err(InvalidRegistry::Duplicate(scenario.id.clone()));
        }
        if !scenario
            .id
            .as_str()
            .starts_with(&format!("{}/", scenario.route.name()))
        {
            return Err(InvalidRegistry::RouteMismatch {
                id: scenario.id.clone(),
                route: scenario.route.name().to_owned(),
            });
        }
        for act in &scenario.acts {
            if let Act::Key(keys) = act {
                KeySequence::try_from(keys.as_str().to_owned()).map_err(|source| {
                    InvalidRegistry::Keys {
                        id: scenario.id.clone(),
                        source,
                    }
                })?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::RoleName;

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum TestRoute {
        Resources,
        Settings,
    }

    impl Route for TestRoute {
        fn name(&self) -> &str {
            match self {
                Self::Resources => "resources",
                Self::Settings => "settings",
            }
        }
    }

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case", deny_unknown_fields)]
    enum TestSeed {
        Empty,
        Fixture(String),
    }

    type TestScenario = Scenario<TestRoute, TestSeed>;

    fn scenario(route: TestRoute, state: &str) -> TestScenario {
        Scenario::new(route, state, TestSeed::Empty).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn globs_match_any_run_of_characters_and_nothing_else() {
        let cases = [
            ("resources/empty", "resources/empty", true),
            ("resources/empty", "resources/empty-ish", false),
            ("resources/*", "resources/empty", true),
            ("resources/*", "settings/general", false),
            ("*", "settings/general", true),
            ("*/general", "settings/general", true),
            ("*e*", "settings/general", true),
            ("re*ed", "resources/populated", true),
            ("re*ed", "resources/populated/x", false),
            // `ab*ba` must not let the prefix and suffix overlap.
            ("ab*ba", "aba", false),
            ("ab*ba", "abba", true),
            ("", "", true),
            ("", "x", false),
        ];
        for (glob, id, expected) in cases {
            assert_eq!(glob_matches(glob, id), expected, "{glob} vs {id}");
        }
    }

    #[test]
    fn selection_keeps_registry_order_and_defaults_to_everything() {
        let all = vec![
            scenario(TestRoute::Resources, "empty"),
            scenario(TestRoute::Settings, "general"),
            scenario(TestRoute::Settings, "about"),
        ];
        let ids = |scenarios: Vec<TestScenario>| -> Vec<String> {
            scenarios
                .into_iter()
                .map(|scenario| scenario.id.to_string())
                .collect()
        };
        assert_eq!(select(all.clone(), &[]).len(), 3);
        assert_eq!(
            ids(select(all.clone(), &["settings/*".to_owned()])),
            ["settings/general", "settings/about"]
        );
        assert!(select(all, &["nothing/*".to_owned()]).is_empty());
    }

    #[test]
    fn a_registry_with_duplicate_ids_or_bad_keys_is_invalid() {
        let good = vec![
            scenario(TestRoute::Resources, "empty").act(Act::keys("cmd-k escape")),
            scenario(TestRoute::Settings, "general"),
        ];
        assert_eq!(validate_registry(&good), Ok(()));

        let duplicate = vec![
            scenario(TestRoute::Settings, "general"),
            scenario(TestRoute::Settings, "general"),
        ];
        assert!(matches!(
            validate_registry(&duplicate),
            Err(InvalidRegistry::Duplicate(_))
        ));

        let bad_keys = vec![scenario(TestRoute::Resources, "x").act(Act::keys("enter-tab"))];
        assert!(matches!(
            validate_registry(&bad_keys),
            Err(InvalidRegistry::Keys { .. })
        ));

        let mut mismatched = scenario(TestRoute::Resources, "x");
        mismatched.route = TestRoute::Settings;
        assert!(matches!(
            validate_registry(&[mismatched]),
            Err(InvalidRegistry::RouteMismatch { .. })
        ));
    }

    #[test]
    fn ids_are_route_state_pairs() {
        for good in ["resources/empty", "settings/general", "adhoc/search-2_b"] {
            assert!(ScenarioId::try_from(good.to_owned()).is_ok(), "{good}");
        }
        for bad in [
            "resources",
            "a/b/c",
            "/x",
            "x/",
            "Resources/empty",
            "a b/c",
            "",
        ] {
            assert!(ScenarioId::try_from(bad.to_owned()).is_err(), "{bad}");
        }
    }

    #[test]
    fn ad_hoc_json_reads_the_contract_shape() -> Result<(), serde_json::Error> {
        let scenario: TestScenario = serde_json::from_str(
            r#"{"id":"adhoc/search","route":"resources","seed":{"fixture":"library"},
                "acts":[{"type":{"target":{"role":"textbox","name":"Search resources"},"text":"review"}},
                        {"click":{"role":"listitem","name":"Code Review, Skill in the Library"}},
                        {"activate":{"id":"save"}},
                        {"key":"cmd-k escape"},
                        {"wait_ms":750}],
                "expect":[{"count":{"query":{"role":"listitem"},"count":2}},
                          {"present":{"role":"button","name":"Edit"}},
                          {"absent":{"name":"Gone"}},
                          {"never":{"role":"button","name":"Try again"}},
                          {"focused":{"role":"textbox"}},
                          {"disabled":{"role":"button","name":"Save"}},
                          {"selected":{"role":"button","name":"Usage"}}]}"#,
        )?;
        assert_eq!(scenario.route, TestRoute::Resources);
        assert_eq!(scenario.seed, TestSeed::Fixture("library".to_owned()));
        assert_eq!((scenario.acts.len(), scenario.expect.len()), (5, 7));
        assert_eq!(scenario.acts[4], Act::WaitMs(750));
        assert!(scenario.faults.is_empty());
        assert_eq!(scenario.id.file_stem(), "adhoc-search");
        assert_eq!(
            scenario.expect[0].to_string(),
            "count(listitem) == 2",
            "expectations describe themselves for failure lines"
        );
        assert_eq!(
            scenario.expect[3],
            Expectation::Never(Query::role(RoleName::Button).named("Try again"))
        );
        assert_eq!(
            scenario.expect[3].to_string(),
            "never(button \"Try again\")"
        );
        let Act::Type { target, .. } = &scenario.acts[0] else {
            panic!("the first act types");
        };
        assert_eq!(target.role, Some(RoleName::Textbox));

        // A scenario survives a round trip, so ad hoc files can be written from registry ones.
        let json = serde_json::to_string(&scenario)?;
        assert_eq!(serde_json::from_str::<TestScenario>(&json)?, scenario);

        let empty: TestScenario =
            serde_json::from_str(r#"{"id":"adhoc/empty","route":"settings","seed":"empty"}"#)?;
        assert_eq!(empty.seed, TestSeed::Empty);
        assert!(empty.acts.is_empty());
        Ok(())
    }

    /// An app's own fault type, as an app names what its reads answer.
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case", deny_unknown_fields)]
    struct TestFault {
        read: String,
        times: Option<u32>,
    }

    #[test]
    fn faults_are_the_apps_type_and_none_are_accepted_without_one() -> Result<(), serde_json::Error>
    {
        let json = r#"{"id":"x/y","route":"resources","seed":"empty",
                       "faults":[{"read":"page","times":2}]}"#;
        let faulted: Scenario<TestRoute, TestSeed, TestFault> = serde_json::from_str(json)?;
        assert_eq!(
            faulted.faults,
            [TestFault {
                read: "page".to_owned(),
                times: Some(2),
            }]
        );
        let json_again = serde_json::to_string(&faulted)?;
        assert_eq!(
            serde_json::from_str::<Scenario<TestRoute, TestSeed, TestFault>>(&json_again)?,
            faulted
        );
        // An app without a fault type rejects any fault, and an unknown field in one.
        assert!(serde_json::from_str::<TestScenario>(json).is_err());
        let unknown = r#"{"id":"x/y","route":"resources","seed":"empty",
                          "faults":[{"read":"page","answer":"busy"}]}"#;
        let error = serde_json::from_str::<Scenario<TestRoute, TestSeed, TestFault>>(unknown)
            .err()
            .map_or_default(|error| error.to_string());
        assert!(error.contains("unknown field `answer`"), "{error}");
        Ok(())
    }

    #[test]
    fn malformed_ad_hoc_json_is_rejected_with_the_reason() {
        let error = |json: &str| {
            serde_json::from_str::<TestScenario>(json)
                .err()
                .map_or_default(|error| error.to_string())
        };
        let base = r#""id":"x/y","route":"resources","seed":"empty""#;
        assert!(error(&format!("{{{base},\"expects\":[]}}")).contains("unknown field `expects`"));
        assert!(error(r#"{"id":"x/y","route":"nowhere","seed":"empty"}"#).contains("nowhere"));
        assert!(error(r#"{"id":"x","route":"resources","seed":"empty"}"#).contains("route/state"));
        assert!(
            error(&format!("{{{base},\"expect\":[{{\"present\":{{}}}}]}}"))
                .contains("at least one of")
        );
        assert!(
            error(&format!(
                "{{{base},\"expect\":[{{\"present\":{{\"role\":\"textbox\",\"label\":\"x\"}}}}]}}"
            ))
            .contains("unknown field `label`")
        );
        assert!(
            error(&format!("{{{base},\"acts\":[{{\"key\":\"enter-tab\"}}]}}"))
                .contains("keystroke")
        );
        assert!(
            error(&format!(
                "{{{base},\"expect\":[{{\"present\":{{\"role\":\"textbox2\"}}}}]}}"
            ))
            .contains("textbox")
        );
    }
}
