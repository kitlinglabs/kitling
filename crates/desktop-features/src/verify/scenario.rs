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
    Resources,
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
            Self::Resources => Route::Resources,
            Self::Prompts => Route::Prompts,
            Self::Contexts => Route::Contexts,
            Self::Discover => Route::Discover,
            Self::Usage => Route::Usage,
            Self::Evals => Route::Evals,
            Self::Settings => Route::Settings,
        }
    }
}

impl gpui_verify::scenario::Route for ScenarioRoute {
    fn name(&self) -> &str {
        match self {
            Self::Setup => "setup",
            Self::Resources => "resources",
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
    /// The fixture Library with its database overwritten by bytes that are not one, so it
    /// can't be opened and the window shows its "couldn't open" screen.
    DamagedLibrary,
    Resources {
        count: usize,
    },
    Fixture(String),
    NoEvalRuns,
    EvalsNotSetUp,
    EvalsNoHarness,
    EvalsHarnessUpdated,
    /// The fixture Library with two more skills whose `evals/evals.json` Kitling can't read:
    /// Release notes, installed from Kitling's catalog (its source's own format), and the
    /// person's own Standup notes.
    UnreadableEvals,
    AgentEvals,
    SavedCopy,
    AgentEvalRunning,
    EvalsRunning,
    EvalsRunningSeveralHarnesses,
    EvalsPaused,
    EvalsQueued,
    EvalsQuickCheck,
    EvalsWorse,
    /// The fixture Library with Release notes installed from Kitling's catalog with a
    /// three-case eval, run three times on each case, and its before-update check on. An
    /// update waited for its check, whose three trials of the update all timed out, so it
    /// waits for the person (E12, couldn't finish).
    EvalsUpdateUnfinished,
    EvalsUpdateTooClose,
    EvalsUpdateChecking,
    /// [`Seed::EvalsUpdateChecking`] whose check was stopped: the update stays held for a
    /// check that isn't running, so it waits for the person. No harness runs.
    EvalsUpdateCheckStopped,
    EvalsCheckRunning,
    Picks,
    PicksFollowed,
    Project,
    ClaudeCodeInstalled,
    ClaudeCodeSkills,
    ClaudeCodeSessions,
    ClaudeCodeManySessions,
    ClaudeCodeAndCodex,
    NameInUse,
    /// The fixture Library on a Mac with Codex, Cursor, `OpenCode`, and Pi chosen, plus a Command
    /// (`ai-daily`) whose frontmatter permissions cannot be read and arrived declined: not sent
    /// to any of the four harnesses until allowed.
    PermissionsUnreadable,
    BrokenLinks,
    NumberedCopies,
    EveryHarness,
    /// The fixture Library on a Mac with Gemini CLI and GitHub Copilot installed, which get only
    /// skills and stay off until switched on, and `~/.hermes/skills` holding four skills of an
    /// app Kitling doesn't know (L7, L8).
    MoreHarnesses,
    SharedCodexFolder,
    CustomHarness,
    /// The fixture Library with Claude Code installed and chosen, and two plugins it installed
    /// and enabled: `release-tools` from the `acme` marketplace (`github.com/acme/plugins`, with
    /// Claude Code's clone of it and the commit it installed), which Kitling brought into the
    /// Library before the window opened, as it does when the Library opens (its `Code Review`
    /// kept out by the fixture's own, its hooks and MCP servers left with Claude Code), and
    /// `scratchpad` from a marketplace in a folder, which can't be followed.
    ClaudeCodePlugins,
    ClaudeCodePluginTurnedOff,
    /// The fixture Library with Cursor chosen and Cursor's marketplace plugin `pstack` in its
    /// cache, holding a skill named like the fixture's `Code Review`: whether Cursor has it on, only
    /// Cursor's account knows.
    CursorMarketplacePlugin,
    /// The fixture Library with Pi chosen and two packages in its settings, whose skills Kitling
    /// can't read yet.
    PiPackages,
    ProjectFolderMissing,
    /// [`Seed::Project`], with the Project's folder still there but not readable (mode `000`),
    /// as macOS privacy settings leave a repository under `~/Documents`.
    ProjectFolderUnreadable,
    /// The fixture Library with Codex chosen and its `~/.codex` folder not readable (mode
    /// `000`): a check of the harness folders cannot read it.
    HarnessUnreadable,
    AgentConnected,
    ProjectChangesToCommit,
    SuggestedProjects,
    ApprovalLink(ApprovalLinkSeed),
    DiscoverLink(DiscoverLinkSeed),
    LibraryFile(LibraryFileSeed),
    OpenArchive(OpenArchiveSeed),
    Marketplace(MarketplaceSeed),
    SourceUpdate(SourceUpdateSeed),
    HarnessEdit(HarnessEditSeed),
    Help(HelpSeed),
    /// A copy of a person's own Library, made by `cargo xtask verify --library-copy`: its
    /// paths rewritten into the sandbox and scanned before the frame starts. Only ad hoc
    /// scenarios use it (they name the person's Resources): no registered scenario, no
    /// baseline, never CI. A frame refuses to mount it outside such a sandbox.
    LibraryCopy,
}

impl Seed {
    /// The fixture Library, [`LIBRARY_FIXTURE`].
    #[must_use]
    pub fn fixture() -> Self {
        Self::Fixture(LIBRARY_FIXTURE.to_owned())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HelpSeed {
    Logs,
    CrashedLastTime,
    UpdatedFromEarlier,
    ReleaseFeedNotPublished,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessEditSeed {
    TakenIn,
    Unreadable,
    Synced,
}

impl HarnessEditSeed {
    #[must_use]
    pub const fn harnesses(self) -> &'static [domain::harness::HarnessId] {
        match self {
            Self::Synced => &[
                domain::harness::HarnessId::Cursor,
                domain::harness::HarnessId::Pi,
            ],
            Self::TakenIn | Self::Unreadable => &[domain::harness::HarnessId::Cursor],
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceUpdateSeed {
    Applied,
    Script,
    Long,
    Waiting,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketplaceSeed {
    Candidates,
    /// Only `team-plugins` is known, and its manifests' version can't be raised, so adding a
    /// skill to it fails.
    Unwritable,
    Waiting,
    Published,
    Behind,
    ChangedThere,
    Missing,
    EmptyFolder,
    ExportCopy,
    NewSkills,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryFileSeed {
    Export,
    ExportInsideLibrary,
    ImportIntoNew,
    ImportIntoFull,
}

pub const LIBRARY_FILE_NAME: &str = "Moved.kitling-library";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenArchiveSeed {
    /// `Release Checklist.zip`: one skill folder the Library doesn't have.
    NewSkill,
    NameClash,
    TwoFolders,
}

impl OpenArchiveSeed {
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::NewSkill => "Release Checklist.zip",
            Self::NameClash | Self::TwoFolders => "Code Review.zip",
        }
    }

    #[must_use]
    pub const fn entries(self) -> &'static [(&'static str, &'static str, bool)] {
        const CHECKLIST: &str = "---\nname: Release Checklist\ndescription: Walks through a \
            release, step by step.\n---\n# Release checklist\n\nCheck the changelog, tag, \
            and publish.\n";
        const REVIEW: &str = "---\nname: Code Review\ndescription: Reviews a change the way \
            my team does.\n---\n# Code review\n\nRead the diff twice.\n";
        match self {
            Self::NewSkill => &[
                ("release-checklist/SKILL.md", CHECKLIST, false),
                (
                    "release-checklist/references/steps.md",
                    "1. Changelog\n2. Tag\n",
                    false,
                ),
            ],
            Self::NameClash => &[("code-review/SKILL.md", REVIEW, false)],
            Self::TwoFolders => &[
                ("code-review/SKILL.md", REVIEW, false),
                ("release-checklist/SKILL.md", CHECKLIST, false),
            ],
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalLinkSeed {
    WaitingTools,
    Answered,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoverLinkSeed {
    Skill,
    Collection,
    /// A repository the directory doesn't list.
    Missing,
}

impl DiscoverLinkSeed {
    #[must_use]
    pub const fn url(self) -> &'static str {
        match self {
            Self::Skill => "kitling://discover/mattpocock/skills/grill-me",
            Self::Collection => "kitling://discover/heygen-com/hyperframes",
            Self::Missing => "kitling://discover/acme/not-listed",
        }
    }
}

impl Seed {
    #[must_use]
    pub const fn has_project(&self) -> bool {
        matches!(
            self,
            Self::Project
                | Self::ProjectFolderMissing
                | Self::ProjectFolderUnreadable
                | Self::ProjectChangesToCommit
        )
    }

    #[must_use]
    pub const fn eval_setup(&self) -> super::mount::EvalSetupSeed {
        match self {
            Self::EvalsNotSetUp | Self::EvalsNoHarness => super::mount::EvalSetupSeed::NotSetUp,
            _ => super::mount::EvalSetupSeed::SetUp,
        }
    }

    #[must_use]
    pub const fn eval_harnesses(&self) -> super::mount::EvalHarnessesSeed {
        match self {
            Self::EvalsNoHarness => super::mount::EvalHarnessesSeed::None,
            Self::EvalsHarnessUpdated => super::mount::EvalHarnessesSeed::Updated,
            _ => super::mount::EvalHarnessesSeed::Installed,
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
        assert_eq!(scenario.route, ScenarioRoute::Resources);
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
        // An unknown read is invalid, as an unknown route is.
        let unknown = serde_json::from_str::<Scenario>(
            r#"{"id":"usage/x","route":"usage","seed":"empty_library",
                "faults":[{"read":"usage_overview","answer":"busy"}]}"#,
        );
        assert!(
            unknown
                .as_ref()
                .is_err_and(|error| error.to_string().contains("unknown read")),
            "{unknown:?}"
        );
        Ok(())
    }

    /// A person's Library is never a registered scenario's: those run in CI and record
    /// baselines.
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
