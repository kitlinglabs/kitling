//! Kitling's scenario vocabulary: the routes a scenario opens on and the Library states it
//! starts from.
//!
//! Its faults are `desktop_app::verify_faults::ReadFault`s, applied where the desktop reads.
//! The scenario model itself (acts, queries, expectations) is `gpui_verify`'s.

use desktop_app::navigation::Route;
use desktop_app::preferences::ThemePreference;
use desktop_app::verify_faults::ReadFault;
use gpui_verify::scenario::Appearance;
use serde::{Deserialize, Serialize};

pub const LIBRARY_FIXTURE: &str = "library";

pub type Scenario = gpui_verify::scenario::Scenario<ScenarioRoute, Seed, ReadFault>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioRoute {
    Setup,
    /// The Library opens on its Skills page; `resources` names it in older scenario files.
    #[serde(alias = "resources")]
    Skills,
    Agents,
    Commands,
    Instructions,
    Prompts,
    Contexts,
    Discover,
    Usage,
    Evals,
    Settings,
}

impl ScenarioRoute {
    #[must_use]
    pub const fn route(self) -> Route {
        match self {
            Self::Setup => Route::Setup,
            Self::Skills => Route::Skills,
            Self::Agents => Route::Agents,
            Self::Commands => Route::Commands,
            Self::Instructions => Route::Instructions,
            Self::Prompts => Route::Prompts,
            Self::Contexts => Route::Contexts,
            Self::Discover => Route::Discover,
            Self::Usage => Route::Usage,
            Self::Evals => Route::Evals,
            Self::Settings => Route::Settings,
        }
    }
}

impl std::fmt::Display for ScenarioRoute {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(gpui_verify::scenario::Route::name(self))
    }
}

/// Parses a route as scenario files name it, aliases included, so a command line and a
/// scenario file accept the same names.
impl std::str::FromStr for ScenarioRoute {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        serde_json::from_value(serde_json::Value::String(name.to_owned()))
            .map_err(|error| error.to_string())
    }
}

impl gpui_verify::scenario::Route for ScenarioRoute {
    fn name(&self) -> &str {
        match self {
            Self::Setup => "setup",
            Self::Skills => "skills",
            Self::Agents => "agents",
            Self::Commands => "commands",
            Self::Instructions => "instructions",
            Self::Prompts => "prompts",
            Self::Contexts => "contexts",
            Self::Discover => "discover",
            Self::Usage => "usage",
            Self::Evals => "evals",
            Self::Settings => "settings",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Seed {
    EmptyLibrary,
    /// The fixture Library with its database overwritten by non-SQLite bytes, so it can't be
    /// opened and the window shows its "couldn't open" recovery screen.
    DamagedLibrary,
    Resources {
        count: usize,
    },
    Fixture(String),
    /// The fixture Library delivering to Claude Code, its evals not set up yet.
    EvalsNotSetUp,
    ClaudeCodeInstalled,
    /// Claude Code and Codex installed, each with a `release-check` skill of its own content.
    SameNameInTwoHarnesses,
    /// Both chosen in a confirmed Setup, `release-check` from Claude Code in the Library and
    /// another version of it in Codex's own folder, and Claude Code's instructions in both.
    OtherVersionInCodex,
    /// Claude Code installed and chosen in a confirmed Setup, as for a person who has set up.
    ClaudeCodeChosen,
    /// An empty Library whose Setup is confirmed with no harness chosen: Library only.
    LibraryOnly,
    /// An empty Library delivering to Claude Code, installed and chosen.
    DeliveringEmptyLibrary,
    /// Claude Code installed after a confirmed Setup that chose none, and never offered: the
    /// new-harness toast offers it.
    ClaudeCodeFound,
    /// Claude Code installed and chosen, and Setup left unfinished on Sources: it reopens there.
    SetupLeftOnSources,
    /// The fixture Library open on a Project that adds two skills and this many agents.
    Project {
        agents: usize,
    },
    /// A copy of a person's own Library, made by `cargo xtask verify --library-copy`: its
    /// paths rewritten into the sandbox and scanned before the frame starts. Only ad hoc
    /// scenarios use it (they name the person's Resources): no registered scenario, never CI.
    /// A frame refuses to mount it outside such a sandbox.
    LibraryCopy,
}

impl Seed {
    #[must_use]
    pub fn fixture() -> Self {
        Self::Fixture(LIBRARY_FIXTURE.to_owned())
    }

    #[must_use]
    pub const fn eval_setup(&self) -> super::mount::EvalSetupSeed {
        match self {
            Self::EvalsNotSetUp => super::mount::EvalSetupSeed::NotSetUp,
            _ => super::mount::EvalSetupSeed::SetUp,
        }
    }
}

#[must_use]
pub const fn theme_preference(appearance: Appearance) -> ThemePreference {
    match appearance {
        Appearance::Light => ThemePreference::Light,
        Appearance::Dark => ThemePreference::Dark,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_verify::scenario::Act;

    #[test]
    fn kitling_ad_hoc_json_reads_its_routes_and_seeds() -> Result<(), serde_json::Error> {
        let scenario: Scenario = serde_json::from_str(
            r#"{"id":"adhoc/search","route":"resources","seed":{"fixture":"library"},
                "acts":[{"key":"cmd-k"}]}"#,
        )?;
        assert_eq!(scenario.route, ScenarioRoute::Skills);
        assert_eq!(scenario.seed, Seed::Fixture(LIBRARY_FIXTURE.to_owned()));
        assert!(matches!(scenario.acts[0], Act::Key(_)));
        let empty: Scenario = serde_json::from_str(
            r#"{"id":"adhoc/empty","route":"settings","seed":"empty_library"}"#,
        )?;
        assert_eq!(empty.seed, Seed::EmptyLibrary);
        let seeded: Scenario = serde_json::from_str(
            r#"{"id":"adhoc/rows","route":"resources","seed":{"resources":{"count":3}}}"#,
        )?;
        assert_eq!(seeded.seed, Seed::Resources { count: 3 });
        let faulted: Scenario = serde_json::from_str(
            r#"{"id":"usage/busy-recovers","route":"usage","seed":{"fixture":"library"},
                "faults":[{"read":"read_usage_overview","answer":"busy","times":2}]}"#,
        )?;
        assert_eq!(
            faulted.faults,
            [ReadFault::new(
                engine::commands::OperationKind::ReadUsageOverview,
                desktop_app::verify_faults::FaultAnswer::Busy
            )
            .times(2)]
        );
        let unknown = serde_json::from_str::<Scenario>(
            r#"{"id":"usage/x","route":"usage","seed":"empty_library",
                "faults":[{"read":"usage_overview","answer":"busy"}]}"#,
        );
        assert!(
            unknown
                .as_ref()
                .is_err_and(|error| error.to_string().contains("unknown read")),
            "an unknown read is invalid, as an unknown route is: {unknown:?}"
        );
        Ok(())
    }

    #[test]
    fn no_registered_scenario_opens_a_library_copy() {
        let scenarios = crate::verify::registry::scenarios()
            .unwrap_or_else(|error| panic!("registry: {error}"));
        let copies: Vec<&str> = scenarios
            .iter()
            .filter(|scenario| scenario.seed == Seed::LibraryCopy)
            .map(|scenario| scenario.id.as_str())
            .collect();
        assert_eq!(copies, Vec::<&str>::new());
    }
}
