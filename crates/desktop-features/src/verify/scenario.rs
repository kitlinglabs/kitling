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

/// The fixture name that opens the sandbox Library (`--data-dir`, a copy of
/// `apps/desktop/tests/fixtures/library`) through the real supervisor.
pub const LIBRARY_FIXTURE: &str = "library";

/// A Kitling scenario.
pub type Scenario = gpui_verify::scenario::Scenario<ScenarioRoute, Seed, ReadFault>;

/// The routes a scenario can open on, by their JSON names.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScenarioRoute {
    /// Setup as a first run shows it: on its first step, with the choices still to make.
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
    /// The shell route this name opens.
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
    /// The JSON name, which is also the route part of registry ids.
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

/// What the Library holds before the first frame.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Seed {
    /// No Library is open; the shell shows an empty loaded Library. Prompts and Contexts show
    /// their first-item invitations; Usage and Evals wait for a Library.
    EmptyLibrary,
    /// The fixture Library with its database overwritten by bytes that are not one, so it
    /// can't be opened and the window shows its "couldn't open" screen.
    DamagedLibrary,
    /// No Library is open; the Resources page is loaded with `count` Skills named
    /// `Resource <index>` that no runtime backs (search and selection detail do nothing).
    Resources { count: usize },
    /// A real Library opened through the supervisor. The only name is [`LIBRARY_FIXTURE`].
    Fixture(String),
    /// The fixture Library with its eval runs and evals cleared: no skill has an eval or a run, so the
    /// Evals page is its picker.
    NoEvalRuns,
    /// The fixture Library before evals are set up, on a Mac with Claude Code and Codex
    /// installed: the Evals page is Set up evals. Every other seed starts set up (Claude Code
    /// on haiku, as the fixture's results ran).
    EvalsNotSetUp,
    /// [`Seed::EvalsNotSetUp`] on a Mac with no AI harness that can run evals.
    EvalsNoHarness,
    /// The fixture Library on a Mac where Claude Code was updated to 2.1.331 since its results
    /// ran on 2.1.330: they are stale.
    EvalsHarnessUpdated,
    /// The fixture Library with two more skills whose `evals/evals.json` Kitling can't read:
    /// Release notes, installed from Kitling's catalog (its source's own format), and the
    /// person's own Standup notes.
    UnreadableEvals,
    /// The fixture Library where Claude Code tried four versions of Code Review and left them
    /// unpublished, two of them evaluated against the published version (one better, one
    /// worse), then ran Code Review's published version itself, spending today's 1.2M tokens.
    AgentEvals,
    /// The fixture Library while an eval run Claude Code started holds Commit Message's eval
    /// lane, at trial 3 of 12 in Codex. No harness runs: the lane is held for the frame.
    AgentEvalRunning,
    /// The fixture Library while the person's own Standard run of Commit Message goes in
    /// Claude Code: 3 of 6 trials ended in its first four minutes, one failing
    /// `follows-conventional-commits`. No harness runs: the lane is held and the run shown for
    /// the frame.
    EvalsRunning,
    /// [`Seed::EvalsRunning`] in Claude Code and Codex side by side: 5 of 12 trials, the same
    /// case failing in both.
    EvalsRunningSeveralHarnesses,
    /// [`Seed::EvalsRunning`] paused: Claude Code hit its usage limit a minute ago, and the run
    /// resumes at 00:30 on the pinned clock (E7).
    EvalsPaused,
    /// [`Seed::EvalsRunning`] with a quick check of Code Review queued behind it (E5, E8).
    EvalsQueued,
    /// The fixture Library where Test Plan's first eval (three trigger cases and a task) was
    /// saved and quick-checked on Claude Code and haiku, one trial per case: triggers 2 of 3,
    /// task 1 of 1, nine minutes ago.
    EvalsQuickCheck,
    /// The fixture Library with Test Plan given a ten-case trigger eval (v2) and then a changed
    /// SKILL.md (v3), both run on Claude Code and haiku, three trials a case: v2 right 28 of 30,
    /// v3 21 of 30 with seven cases down, so v3 is worse than v2 (E10, Worse).
    EvalsWorse,
    /// The fixture Library with Release notes installed from Kitling's catalog with a
    /// three-case eval, run three times on each case, and its before-update check on. An
    /// update waited for its check, whose three trials of the update all timed out, so it
    /// waits for the person (E12, couldn't finish).
    EvalsUpdateUnfinished,
    /// [`Seed::EvalsUpdateUnfinished`] where the check's trials of the update ran, and one case
    /// failed once: too close to call, so the update waits for the person (E12).
    EvalsUpdateTooClose,
    /// [`Seed::EvalsUpdateUnfinished`] before its check ran: the update stays held, and its
    /// check goes for the frame, four minutes left. No harness runs.
    EvalsUpdateChecking,
    /// [`Seed::EvalsUpdateChecking`] whose check was stopped: the update stays held for a
    /// check that isn't running, so it waits for the person. No harness runs.
    EvalsUpdateCheckStopped,
    /// [`Seed::EvalsRunning`] as Commit Message's automatic run after a save (E11).
    EvalsCheckRunning,
    /// No Library is open, and Discover's catalog lists the sandbox's picks
    /// (`desktop_app::catalog::CatalogService::install_offline_with_picks`), so the picks, their
    /// ⟳, and how their refresh went are drawn above Popular.
    Picks,
    /// [`Seed::Picks`] over the fixture Library, which already installed the pick Release notes
    /// from Kitling's catalog: its card says "Added" in Install's place.
    PicksFollowed,
    /// The fixture Library with one Project, `comfy-app`, in the sandbox's home: a folder whose
    /// `.claude/skills/deploy` holds a skill with a script, adopted and not yet copied to the
    /// other agents. The shell opens on the Project's page.
    Project,
    /// The fixture Library on a Mac with Claude Code installed: the sandbox's home has a
    /// `~/.claude` folder, so Claude Code is detected, as on most people's first run.
    ClaudeCodeInstalled,
    /// A new person's first run on a Mac where Claude Code already holds two of their own
    /// skills in `~/.claude/skills` (`deploy` and `standup-notes`), and the Library is new and
    /// empty: Setup adds both.
    ClaudeCodeSkills,
    /// [`Seed::ClaudeCodeInstalled`] with Claude Code chosen, so the Library is delivered to it,
    /// and three of its sessions from the days before the sandbox's clock that use some skills
    /// and not others: Usage with real numbers.
    ClaudeCodeSessions,
    /// [`Seed::ClaudeCodeSessions`] with twelve sessions, enough for Usage to suggest deleting
    /// the skills none of them used (it waits for 10).
    ClaudeCodeManySessions,
    /// The fixture Library on a Mac with Claude Code and Codex installed and both chosen, so the
    /// Library is delivered to both: each skill is in two folders.
    ClaudeCodeAndCodex,
    /// The fixture Library on a Mac with Cursor and Pi installed and both chosen, where each
    /// already held its own copy of Code Review with the person's edits (`~/.cursor/skills` and
    /// `~/.pi/agent/skills`), adopted into the Library: Kitling leaves both alone, and Code
    /// Review's details list them.
    TakenCopies,
    /// The fixture Library on a Mac with Cursor installed and chosen, where Kitling delivered
    /// Code Review to Cursor, the Library then moved on to a newer version, and the person
    /// edited Cursor's copy before it was updated: both changed SKILL.md, so the edit waits on
    /// Code Review's details with Keep Cursor's and Use Kitling's version.
    EditedCopy,
    /// The fixture Library on a Mac with Claude Code installed and chosen, and a Skill also
    /// named Fix Lint, delivered into Kitling's plugin for Claude Code, where Claude Code would
    /// read the fixture's Fix Lint Command too (`skills/kitling/skills/fix-lint`): the Command's
    /// details name the Skill there.
    NameInUse,
    /// The fixture Library on a Mac with Pi installed and chosen, where `~/.pi/agent/skills`
    /// holds `old-notes`, a link to a folder that is gone: the check skips it, and Harnesses
    /// says so.
    BrokenLinks,
    /// The fixture Library on a Mac where an older Kitling left `impact-2` and `impact-3` beside
    /// Codex's own `impact` skill, all three the same bytes and adopted as one Skill: the
    /// one-time review "Copies Kitling made by mistake" shows once the Library opens.
    NumberedCopies,
    /// The fixture Library on a Mac with the six AI harnesses Kitling knows in full installed
    /// and all chosen, so the Library is delivered to each: the state the landing page's hero
    /// recording shows.
    EveryHarness,
    /// The fixture Library on a Mac with Gemini CLI and GitHub Copilot installed, which get only
    /// skills and stay off until switched on, and `~/.hermes/skills` holding four skills of an
    /// app Kitling doesn't know (L7, L8).
    MoreHarnesses,
    /// [`Seed::MoreHarnesses`] with Codex installed and chosen too, so Kitling writes
    /// `~/.agents/skills`, which both skills-only harnesses also read.
    SharedCodexFolder,
    /// [`Seed::MoreHarnesses`] where the person already added that app as Hermes in Settings ›
    /// Harnesses › Add a harness (`harnesses/hermes.toml`).
    CustomHarness,
    /// The fixture Library with Claude Code installed and chosen, and one plugin it installed
    /// (`release-tools` from the `acme` marketplace at `github.com/acme/plugins`, enabled). The
    /// sandbox has no git, so moving it into Kitling fails: a move that ends with a failure.
    ClaudeCodePlugins,
    /// [`Seed::ClaudeCodePlugins`] whose move into Kitling already ended and replaced the
    /// person's own Code Review with the plugin's (a newer version of it): on Setup's Move into
    /// Kitling row (the plugin moved), elsewhere in the summary sheet (`release-tools` also
    /// couldn't). The sandbox has no git, so the queue's end is set directly as the window opens.
    MoveReplacedSkill,
    /// [`Seed::ClaudeCodePlugins`] where a move of eight plugins into Kitling has read them all
    /// and its one review is open: two plugins ask about tool access, one about taken names,
    /// two bring the same skill, and four ask nothing. The sandbox has no git, so the plugins
    /// are read as samples as the window opens.
    MoveBatchedReview,
    /// [`Seed::ClaudeCodePlugins`] where a move of 19 plugins into Kitling, just chosen in the
    /// picker, is reading its seventh plugin: the review sheet says so with Add busy. The
    /// sandbox has no git, so the read is held as the window opens.
    MoveReading,
    /// [`Seed::MoveReading`] without its sheet, as when another sheet was open when it
    /// started: Settings' Move into Kitling row says how the move goes, its action busy.
    MoveReadingRow,
    /// [`Seed::Project`], with the Project's folder deleted after it was added, as when a
    /// repository moves.
    ProjectFolderMissing,
    /// [`Seed::Project`], with the Project's folder still there but not readable (mode `000`),
    /// as macOS privacy settings leave a repository under `~/Documents`.
    ProjectFolderUnreadable,
    /// The fixture Library with Codex chosen and its `~/.codex` folder not readable (mode
    /// `000`): a check of the harness folders cannot read it.
    HarnessUnreadable,
    /// The fixture Library on a Mac where this app's `kitling` command is installed and every
    /// AI harness's settings already register Kitling's MCP server.
    AgentConnected,
    /// [`Seed::Project`] in a git repository that committed it, with its skill changed since:
    /// a change waiting for the person to commit.
    ProjectChangesToCommit,
    /// The fixture Library with no Project, and a Claude Code session in the agent history of
    /// the home the sandboxed supervisor reads, run in its `comfy-app` folder: the sidebar
    /// suggests that folder as a Project.
    SuggestedProjects,
    /// The fixture Library, opened from an approval link (`kitling://approval/<id>`) as when
    /// the user opens the link an agent gave them.
    ApprovalLink(ApprovalLinkSeed),
    /// No Library is open, and the app is opened from a Discover link
    /// (`kitling://discover/…`), as when the user presses Open in Kitling on kitling.ai/skills.
    DiscoverLink(DiscoverLinkSeed),
    /// A Library and the Library file Export saves to or Import reads, which answers the save
    /// and open panels in place of the native ones.
    LibraryFile(LibraryFileSeed),
    /// The fixture Library, and a shared skill (`.zip`) in the sandbox's home that the app is
    /// asked to open as a `file://` URL (Open With in Finder): the Install sheet shows it.
    OpenArchive(OpenArchiveSeed),
    /// The fixture Library with marketplace clones in the sandbox's home, for Share and a
    /// Skill's Marketplace row (docs/marketplace-publishing-plan.md).
    Marketplace(MarketplaceSeed),
    /// The fixture Library with Release notes installed from Kitling's catalog and an update
    /// from it, applied or waiting as [`SourceUpdateSeed`] says (L5, What an update changed).
    SourceUpdate(SourceUpdateSeed),
    /// The fixture Library on a Mac where Kitling delivered a Skill to harness folders and the
    /// person then edited a copy there, as [`HarnessEditSeed`] says (L6, Edited in a harness).
    HarnessEdit(HarnessEditSeed),
    /// The fixture Library with what Help reads (L9–L11), as [`HelpSeed`] says.
    Help(HelpSeed),
}

/// What [`Seed::Help`] leaves for Help to read.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HelpSeed {
    /// A few log lines in `~/Library/Logs/Kitling`, one a warning naming a folder under home
    /// and a token: Report a problem and Save logs have something to show and save.
    Logs,
    /// [`HelpSeed::Logs`] where the session before this one didn't quit cleanly: the Library
    /// offers to report it.
    CrashedLastTime,
    /// The What's new version seen is an earlier one: this launch is the first since an
    /// update, so What's new shows.
    UpdatedFromEarlier,
    /// Kitling's release feed answers 404, as it does before the first release: the update
    /// check finds nothing published yet.
    ReleaseFeedNotPublished,
}

/// What [`Seed::HarnessEdit`]'s edit to a delivered copy left behind.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessEditSeed {
    /// Cursor's copy of Code Review was edited and taken in: the current version is "Edited
    /// in Cursor".
    TakenIn,
    /// Cursor's and Pi's copies of Code Review were each changed, differently.
    EditedDifferently,
    /// Cursor's copy of Release notes was edited, then an update from its source changed the
    /// same file.
    UpdateChangedSameFile,
    /// Cursor's copy of Code Review was changed into a file whose frontmatter isn't valid.
    Unreadable,
    /// Cursor's copy of Code Review was changed while agent writes are off.
    AgentWritesOff,
}

impl HarnessEditSeed {
    /// The harnesses the seed delivers to, chosen in the frame.
    #[must_use]
    pub const fn harnesses(self) -> &'static [domain::harness::HarnessId] {
        match self {
            Self::EditedDifferently => &[
                domain::harness::HarnessId::Cursor,
                domain::harness::HarnessId::Pi,
            ],
            _ => &[domain::harness::HarnessId::Cursor],
        }
    }
}

/// What [`Seed::SourceUpdate`]'s update brought to Release notes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceUpdateSeed {
    /// Applied: two lines added to SKILL.md, one rewritten, and its image's bytes changed.
    Applied,
    /// Applied: a new executable `scripts/check.sh`, and SKILL.md asking for a tool, whose
    /// permission was declined, so it is not allowed yet.
    Script,
    /// Applied: 260 new lines in SKILL.md, more than the first 200 shown.
    Long,
    /// Not applied: the person paused Release notes' updates, so the update waits for Use
    /// update.
    Waiting,
}

/// What [`Seed::Marketplace`] sets up. Clones are git repositories in the sandbox's home,
/// shown as `~/library/<name>`.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarketplaceSeed {
    /// Commit Message was added to `team-plugins` (a marketplace), and Kitling also knows
    /// `new-plugins` (no catalog yet), `app` (a repository with other code) and
    /// `remote-plugins` (a catalog of other repositories' plugins only).
    Candidates,
    /// Only `team-plugins` is known, and its manifests' version can't be raised, so adding a
    /// skill to it fails.
    Unwritable,
    /// Code Review was added to `team-plugins`, not committed yet.
    Waiting,
    /// Code Review was added to `team-plugins` and committed.
    Published,
    /// Code Review was added to `team-plugins`, then got a newer version.
    Behind,
    /// Code Review was added to `team-plugins`, then a file was added there.
    ChangedThere,
    /// Code Review was added to `team-plugins`, then its folder there was deleted.
    Missing,
    /// No marketplace is known; the folder pickers answer the empty folder `new-plugins`.
    EmptyFolder,
    /// Export a copy's save panel answers `code-review.zip` in the sandbox's home.
    ExportCopy,
    /// The Library follows `acme/team-plugins`, which installed Ship It, and its last check
    /// found two skills it does not follow yet.
    NewSkills,
}

/// Which Library and Library file [`Seed::LibraryFile`] sets up.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryFileSeed {
    /// The fixture Library; Export saves `Moved.kitling-library` in the sandbox's home.
    Export,
    /// The fixture Library; Export's file would go inside the Library's own folder.
    ExportInsideLibrary,
    /// A new, empty Library; Import reads a Library file made from the fixture.
    ImportIntoNew,
    /// The fixture Library, which already has skills; Import reads a Library file made from it.
    ImportIntoFull,
}

/// The name of the Library file a [`Seed::LibraryFile`] frame saves or reads.
pub const LIBRARY_FILE_NAME: &str = "Moved.kitling-library";

/// Which shared skill [`Seed::OpenArchive`] opens.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenArchiveSeed {
    /// `Release Checklist.zip`: one skill folder the Library doesn't have.
    NewSkill,
    /// `Code Review.zip`: a skill named Code Review, as the fixture's, with other files.
    NameClash,
    /// `Code Review.zip` holding two skill folders, which Kitling refuses.
    TwoFolders,
}

impl OpenArchiveSeed {
    /// The zip's file name in the sandbox's home.
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::NewSkill => "Release Checklist.zip",
            Self::NameClash | Self::TwoFolders => "Code Review.zip",
        }
    }

    /// The zip's entries: `(name, content, executable)`.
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

/// Which approval link [`Seed::ApprovalLink`] opens.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalLinkSeed {
    /// Claude's change to Commit Message asked for a tool, which waits as a request; the link
    /// names that request.
    WaitingTools,
    /// The link names a request that was already answered.
    Answered,
}

/// Which Discover link [`Seed::DiscoverLink`] opens, from the bundled directory.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoverLinkSeed {
    /// One skill of a repository with several: its page, among them.
    Skill,
    /// A repository of several skills: their list.
    Collection,
    /// A repository the directory doesn't list.
    Missing,
}

impl DiscoverLinkSeed {
    /// The link the frame opens.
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
    /// Whether the frame's Library holds the seeded `comfy-app` Project.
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

    /// Whether the frame starts with evals set up.
    #[must_use]
    pub const fn eval_setup(&self) -> super::mount::EvalSetupSeed {
        match self {
            Self::EvalsNotSetUp | Self::EvalsNoHarness => super::mount::EvalSetupSeed::NotSetUp,
            _ => super::mount::EvalSetupSeed::SetUp,
        }
    }

    /// Which AI harnesses Set up evals finds in the frame.
    #[must_use]
    pub const fn eval_harnesses(&self) -> super::mount::EvalHarnessesSeed {
        match self {
            Self::EvalsNoHarness => super::mount::EvalHarnessesSeed::None,
            Self::EvalsHarnessUpdated => super::mount::EvalHarnessesSeed::Updated,
            _ => super::mount::EvalHarnessesSeed::Installed,
        }
    }
}

/// The saved theme preference that forces `appearance`: the shell applies it as it starts,
/// setting both the app's window appearance and the component theme.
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
}
