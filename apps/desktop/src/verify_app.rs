//! Kitling as a `gpui_verify` app: the sandbox policy, the one-time setup, and how a frame
//! mounts the shell (docs/agent-verification.md).

use desktop_app::agent_setup::{
    AgentSetup, CLI_LINK_PATH, CliInstall, CliInstallError, McpClient, McpConnectError,
    McpConnection,
};
use desktop_app::verify_faults::ReadFault;
use desktop_features::features::library_unavailable::ShownLibraryFolder;
use desktop_features::shell::desktop_shell::KitlingDesktop;
use desktop_features::verify::mount::{self, MountLibrary, MountPlan};
use desktop_features::verify::registry;
use desktop_features::verify::scenario::{
    ApprovalLinkSeed, HelpSeed, LIBRARY_FILE_NAME, LIBRARY_FIXTURE, LibraryFileSeed,
    OpenArchiveSeed, ScenarioRoute, Seed, theme_preference,
};
use gpui::{App, AssetSource, Entity, Window};
use gpui_component::Root;
use gpui_verify::app::{FrameSpec, HookError, Mounted, RunnerIdentity, VerifyApp};
use gpui_verify::frame::FrameNode;
use gpui_verify::sandbox::SandboxPolicy;
use gpui_verify::scenario::{InvalidScenarioId, Scenario};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

const KITLING_PATH_VARIABLES: &[&str] = &[
    // Replaces HOME for Harness discovery and the agents' settings files.
    "KITLING_HARNESS_HOME",
    // The agents' own folders, read by the agent setup beside the Harness specs.
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    // The `kitling.cli/1` socket.
    runtime::ipc::SOCKET_ENV,
    // Log files.
    "KITLING_LOG_DIR",
    // Preferences and the Library on this Mac.
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
];

/// Why a frame cannot mount.
#[derive(Debug, thiserror::Error)]
#[error("unknown fixture {0:?}; the only fixture is {LIBRARY_FIXTURE:?}")]
struct UnknownFixture(String);

/// The verify sandbox's composition: every port inert (credentials in memory, no hosted
/// service, browser, Keychain, or native watch), agent setup confined to the sandbox's home,
/// running no program and writing no system folder, preferences in the sandbox's own files, and
/// the logs and Downloads of Help under `home`. Unit tests run under the real user's `HOME`, so
/// their preferences stay inert.
pub(crate) fn sandbox_host(home: &Path) -> desktop_app::host::Host {
    let preferences: Arc<dyn desktop_app::preferences::PreferenceStore> = if cfg!(test) {
        Arc::new(desktop_app::preferences::InertPreferences)
    } else {
        Arc::new(crate::infrastructure::preference_files::PreferenceFiles)
    };
    desktop_app::host::Host {
        agent_setup: Arc::new(
            crate::infrastructure::agent_connections::AgentConnections::sandboxed(),
        ),
        preferences,
        help: Arc::new(crate::infrastructure::help_files::LogFolder::under(home)),
        ..desktop_app::host::Host::inert()
    }
}

struct PreparedAgentSetup(Arc<dyn AgentSetup>);

impl gpui::Global for PreparedAgentSetup {}

fn seed_agent_setup(connected: bool, cx: &mut App) {
    if !cx.has_global::<PreparedAgentSetup>() {
        let prepared = desktop_app::host::Host::get(cx).agent_setup;
        cx.set_global(PreparedAgentSetup(prepared));
    }
    let prepared = cx.global::<PreparedAgentSetup>().0.clone();
    let mut host = desktop_app::host::Host::get(cx);
    host.agent_setup = if connected {
        Arc::new(ConnectedAgentSetup(prepared))
    } else {
        prepared
    };
    host.install(cx);
}

struct ConnectedAgentSetup(Arc<dyn AgentSetup>);

impl AgentSetup for ConnectedAgentSetup {
    fn cli_install(&self) -> CliInstall {
        CliInstall::Installed(CLI_LINK_PATH.into())
    }

    fn install_cli(&self) -> Result<std::path::PathBuf, CliInstallError> {
        self.0.install_cli()
    }

    fn settings_path(&self, client: McpClient) -> Option<std::path::PathBuf> {
        self.0.settings_path(client)
    }

    fn connection(&self, _: McpClient) -> McpConnection {
        McpConnection::Connected
    }

    fn open_settings_file(&self, client: McpClient) -> std::io::Result<()> {
        self.0.open_settings_file(client)
    }

    fn connect(&self, client: McpClient) -> Result<(), McpConnectError> {
        self.0.connect(client)
    }

    fn install_command_line_tools(&self) {
        self.0.install_command_line_tools();
    }

    fn uninstall_plugin(
        &self,
        harness: domain::harness::HarnessId,
        id: &str,
    ) -> Result<(), String> {
        self.0.uninstall_plugin(harness, id)
    }

    fn switch_plugin_skill(
        &self,
        harness: domain::harness::HarnessId,
        name: &str,
        enabled: bool,
    ) -> Result<(), String> {
        self.0.switch_plugin_skill(harness, name, enabled)
    }
}

pub(crate) struct KitlingVerify;

impl VerifyApp for KitlingVerify {
    type Route = ScenarioRoute;
    type Seed = Seed;
    type Fault = ReadFault;
    type Root = Root;
    type State = Entity<KitlingDesktop>;

    fn identity() -> RunnerIdentity {
        RunnerIdentity {
            program: "kitling-desktop verify",
            schema: "kitling.verify/1",
        }
    }

    fn sandbox_policy() -> SandboxPolicy {
        SandboxPolicy {
            env_var: "KITLING_VERIFY_SANDBOX",
            marker: ".kitling-verify-sandbox",
            path_variables: path_variables(),
        }
    }

    fn assets() -> Arc<dyn AssetSource> {
        Arc::new(crate::AppAssets)
    }

    fn scenarios() -> Result<Vec<Scenario<ScenarioRoute, Seed, ReadFault>>, InvalidScenarioId> {
        registry::scenarios()
    }

    fn prepare(home: &Path, cx: &mut App) -> Result<(), HookError> {
        // First: a library-copy sandbox installs its own supervisor, which `prepare_app` keeps.
        library_copy::prepare(home, cx)?;
        Ok(mount::prepare_app(sandbox_host(home), home, cx)?)
    }

    fn before_window(
        frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
        cx: &mut App,
    ) -> Result<(), HookError> {
        // Every seed writes into the home the sandboxed supervisor reads, which each frame
        // starts with pristine: the sandbox's `HOME` under the runner, the test's temporary home
        // under `cargo test`.
        let home = confined_home("a frame", cx)?;
        // The Library's folder lies in the run's sandbox, whose path names the checkout and the
        // run's time: details that name it show a fixed folder instead.
        cx.set_global(ShownLibraryFolder {
            folder: frame.data_dir.to_path_buf(),
            shown: "/Users/someone/Library/Application Support/Kitling/Library",
        });
        // The CLI socket's path names the run's sandbox and this Mac's temporary folder.
        cx.set_global(mount::ShownSocketPath(
            "/Users/someone/Library/Application Support/Kitling/run/kitling.sock",
        ));
        if frame.scenario.seed == Seed::LibraryCopy {
            return seed_library_copy(frame, &home, cx);
        }
        // Folders the frame makes unreadable, last, once nothing else in the seed can fail;
        // `unmount` makes them readable again so the next frame can reset the home.
        let mut unreadable = seed_data_dir(frame, &home)?;
        seed_library_file(frame, &home, cx)?;
        if let Seed::OpenArchive(seed) = frame.scenario.seed {
            write_shared_skill(seed, &home)?;
        }
        if let Seed::Marketplace(seed) = frame.scenario.seed {
            marketplace::seed(seed, frame.data_dir, &home, cx)?;
        }
        if frame.scenario.seed == Seed::ClaudeCodeSkills {
            // A new person: their Library is new and empty.
            std::fs::remove_dir_all(frame.data_dir)?;
            std::fs::create_dir(frame.data_dir)?;
        }
        restore_harness_configuration(cx);
        seed_agent_setup(frame.scenario.seed == Seed::AgentConnected, cx);
        seed_more_harnesses(&frame.scenario.seed, &home, cx)?;
        set_automatic_source_checks(
            matches!(
                frame.scenario.seed,
                Seed::ClaudeCodeSkills
                    | Seed::HarnessUnreadable
                    | Seed::BrokenLinks
                    | Seed::ClaudeCodePlugins
                    | Seed::ClaudeCodePluginTurnedOff
            ),
            cx,
        );
        seed_claude_code(
            match frame.scenario.seed {
                Seed::ClaudeCodeInstalled
                | Seed::ClaudeCodeSkills
                | Seed::ClaudeCodeSessions
                | Seed::ClaudeCodeManySessions
                | Seed::ClaudeCodeAndCodex
                | Seed::EveryHarness
                | Seed::ClaudeCodePlugins
                | Seed::ClaudeCodePluginTurnedOff
                | Seed::NameInUse => ClaudeCodeFolder::Installed,
                Seed::SuggestedProjects => ClaudeCodeFolder::Kept,
                _ => ClaudeCodeFolder::Absent,
            },
            cx,
        )?;
        seed_other_harnesses(
            matches!(
                frame.scenario.seed,
                Seed::EveryHarness | Seed::PermissionsUnreadable
            ),
            cx,
        )?;
        if let Seed::HarnessEdit(seed) = frame.scenario.seed {
            harness_edit::seed(seed, frame.data_dir, &home)?;
        }
        if frame.scenario.seed == Seed::BrokenLinks {
            seed_broken_link(&home)?;
        }
        seed_cursor_marketplace_plugin(&frame.scenario.seed, &home)?;
        seed_pi_packages(&frame.scenario.seed, &home)?;
        if frame.scenario.seed == Seed::NumberedCopies {
            seed_numbered_copies(frame.data_dir, &home)?;
        }
        if frame.scenario.seed == Seed::NameInUse {
            seed_name_in_use(frame.data_dir, &home)?;
        }
        if frame.scenario.seed == Seed::PermissionsUnreadable {
            seed_permissions_unreadable(frame.data_dir)?;
        }
        seed_agent_history(frame.scenario.seed == Seed::SuggestedProjects, cx)?;
        if frame.scenario.seed == Seed::ClaudeCodeSkills {
            seed_claude_code_skills(cx)?;
        }
        if frame.scenario.seed == Seed::ClaudeCodeSessions {
            seed_claude_code_sessions(3, cx)?;
        }
        if frame.scenario.seed == Seed::ClaudeCodeManySessions {
            seed_claude_code_sessions(12, cx)?;
        }
        if has_claude_code_plugins(&frame.scenario.seed) {
            seed_claude_code_plugins(cx)?;
            bring_in_plugins(
                frame.data_dir,
                frame.scenario.seed == Seed::ClaudeCodePluginTurnedOff,
                cx,
            )?;
        }
        seed_app_state(frame, &home, cx)?;
        seed_harness_homes(&frame.scenario.seed, &mut unreadable, cx)?;
        make_unreadable(&unreadable, cx)?;
        Ok(())
    }

    fn mount(
        frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
        window: &mut Window,
        cx: &mut App,
    ) -> Mounted<Root, Entity<KitlingDesktop>> {
        // `before_window` already rejected an unknown fixture; an unbacked shell stands in.
        let plan = plan(frame).unwrap_or_else(|_| MountPlan {
            route: frame.scenario.route.route(),
            library: MountLibrary::Unbacked { resources: 0 },
            theme: theme_preference(frame.appearance),
            faults: frame.scenario.faults.clone(),
            picks: false,
            project: None,
        });
        let (root, shell, shown) = mount::app_root(&plan, window, cx);
        if let Seed::ApprovalLink(link) = frame.scenario.seed {
            match approval_link_url(link, frame.data_dir) {
                Ok(url) => mount::open_url(&shell, url, window, cx),
                Err(error) => tracing::warn!(%error, "the seeded approval link found no request"),
            }
        }
        if let Seed::DiscoverLink(link) = &frame.scenario.seed {
            mount::open_url(&shell, link.url().to_owned(), window, cx);
        }
        if let Seed::OpenArchive(seed) = frame.scenario.seed {
            match confined_home("a frame", cx).map(|home| home.join(seed.file_name())) {
                Ok(zip) => {
                    if let Ok(url) = url::Url::from_file_path(&zip) {
                        mount::open_url(&shell, url.to_string(), window, cx);
                    } else {
                        tracing::warn!("the seeded zip has no file URL");
                    }
                }
                Err(error) => tracing::warn!(%error, "the seeded zip has no home"),
            }
        }
        choose_seeded_harnesses(&frame.scenario.seed, cx);
        if frame.scenario.seed == Seed::AgentEvalRunning {
            match commit_message_id(frame.data_dir) {
                Ok(resource_id) => mount::hold_agent_eval_run(&shell, resource_id, cx),
                Err(error) => tracing::warn!(%error, "the seeded agent run found no skill"),
            }
        }
        show_seeded_eval_run(&frame.scenario.seed, frame.data_dir, &shell, cx);
        // Settings reads the harnesses' plugins as it opens: as the person opening it after
        // the Library has read them.
        if (has_claude_code_plugins(&frame.scenario.seed)
            || frame.scenario.seed == Seed::PiPackages)
            && frame.scenario.route == ScenarioRoute::Settings
        {
            mount::settings_opened(&shell, window, cx);
        }
        Mounted {
            root,
            state: shell,
            seeded: shown.map_err(Into::into),
        }
    }

    fn unmount(shell: Entity<KitlingDesktop>, cx: &mut App) {
        mount::release_library(&shell, cx);
        restore_unreadable(cx);
    }

    fn is_empty_state(node: &FrameNode) -> bool {
        node.role == Some(gpui::Role::Status)
            && (node.id == "empty"
                || node.id.ends_with("-empty")
                || node.id.ends_with("-empty-state"))
    }
}

/// [`Seed::LibraryCopy`]'s `before_window`: the frame's copy checked (it never mounts unless the
/// scan passes) and the app state every frame resets, without the other seeds' harness folders,
/// which would replace the copied ones.
fn seed_library_copy(
    frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
    home: &Path,
    cx: &mut App,
) -> Result<(), HookError> {
    library_copy::seed(frame.data_dir, home)?;
    let mut host = desktop_app::host::Host::get(cx);
    host.harness_specs = Some(home.join("Library/Application Support/Kitling/harnesses"));
    host.install(cx);
    restore_harness_configuration(cx);
    seed_agent_setup(false, cx);
    set_automatic_source_checks(false, cx);
    seed_app_state(frame, home, cx)
}

fn seed_app_state(
    frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
    home: &Path,
    cx: &mut App,
) -> Result<(), HookError> {
    desktop_app::preference_writer::reload_dismissed_project_suggestions(cx);
    desktop_app::preference_writer::reload_agent_access(cx);
    seed_help(&frame.scenario.seed, home, cx)?;
    mount::install_eval_harnesses(frame.scenario.seed.eval_harnesses(), cx);
    mount::seed_eval_setup(frame.scenario.seed.eval_setup(), cx)?;
    let plan = plan(frame)?;
    // Saved as the sandbox's theme preference (under its HOME), so the shell keeps it when
    // the window reports the system appearance; the app's own preference path applies it.
    desktop_app::preference_writer::set_theme(plan.theme, cx);
    Ok(())
}

fn show_seeded_eval_run(
    seed: &Seed,
    data_dir: &Path,
    shell: &Entity<KitlingDesktop>,
    cx: &mut App,
) {
    let harnesses = match seed {
        Seed::EvalsRunning
        | Seed::EvalsPaused
        | Seed::EvalsQueued
        | Seed::EvalsCheckRunning
        | Seed::EvalsUpdateChecking
        | Seed::EvalsUpdateCheckStopped => mount::SeededRunHarnesses::ClaudeCode,
        Seed::EvalsRunningSeveralHarnesses => mount::SeededRunHarnesses::ClaudeCodeAndCodex,
        _ => return,
    };
    let seeded = storage::library_store::LibraryStore::open(data_dir)
        .map_err(HookError::from)
        .and_then(|store| {
            if *seed == Seed::EvalsUpdateChecking {
                let (resource_id, head) = fixture_skill(&store, "Release notes")?;
                return Ok((resource_id, head, mount::SeededRunState::CheckingUpdate));
            }
            if *seed == Seed::EvalsUpdateCheckStopped {
                let (resource_id, head) = fixture_skill(&store, "Release notes")?;
                return Ok((resource_id, head, mount::SeededRunState::CheckStopped));
            }
            let (resource_id, head) = fixture_skill(&store, "Commit Message")?;
            let state = match seed {
                Seed::EvalsPaused => mount::SeededRunState::PausedOnLimit,
                Seed::EvalsQueued => mount::SeededRunState::Queuing {
                    resource_id: fixture_skill(&store, "Code Review")?.0,
                },
                Seed::EvalsCheckRunning => mount::SeededRunState::CheckingSave,
                _ => mount::SeededRunState::Going,
            };
            Ok((resource_id, head, state))
        });
    match seeded {
        Ok((resource_id, head, state)) => {
            mount::show_eval_run(shell, resource_id, head, harnesses, state, cx);
        }
        Err(error) => tracing::warn!(%error, "the seeded run found no skill"),
    }
}

fn seed_data_dir(
    frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
    home: &Path,
) -> Result<Vec<std::path::PathBuf>, HookError> {
    let mut unreadable = Vec::new();
    if frame.scenario.seed.has_project() {
        let folder = seed_project(frame.data_dir, home)?;
        match frame.scenario.seed {
            Seed::ProjectFolderMissing => std::fs::remove_dir_all(folder)?,
            Seed::ProjectFolderUnreadable => unreadable.push(folder),
            Seed::ProjectChangesToCommit => commit_then_change(&folder)?,
            _ => {}
        }
    }
    if frame.scenario.seed == Seed::NoEvalRuns {
        clear_evals(frame.data_dir)?;
    }
    if frame.scenario.seed == Seed::PicksFollowed {
        seed_followed_pick(frame.data_dir)?;
    }
    if frame.scenario.seed == Seed::UnreadableEvals {
        seed_unreadable_evals(frame.data_dir)?;
    }
    if frame.scenario.seed == Seed::AgentEvals {
        seed_agent_evals(frame.data_dir)?;
    }
    if frame.scenario.seed == Seed::SavedCopy {
        seed_saved_copy(frame.data_dir)?;
    }
    if frame.scenario.seed == Seed::EvalsQuickCheck {
        seed_quick_check(frame.data_dir)?;
    }
    if frame.scenario.seed == Seed::EvalsWorse {
        seed_worse(frame.data_dir)?;
    }
    let waiting = match frame.scenario.seed {
        Seed::EvalsUpdateUnfinished => Some(WaitingCheck::Unfinished),
        Seed::EvalsUpdateTooClose => Some(WaitingCheck::TooClose),
        Seed::EvalsUpdateChecking | Seed::EvalsUpdateCheckStopped => Some(WaitingCheck::Checking),
        _ => None,
    };
    if let Some(waiting) = waiting {
        seed_waiting_update(frame.data_dir, waiting)?;
    }
    if frame.scenario.seed == Seed::ApprovalLink(ApprovalLinkSeed::WaitingTools) {
        seed_waiting_tools(frame.data_dir)?;
    }
    if let Seed::SourceUpdate(seed) = frame.scenario.seed {
        source_update::seed(seed, frame.data_dir)?;
    }
    if frame.scenario.seed == Seed::DamagedLibrary {
        damage_library(frame.data_dir)?;
    }
    Ok(unreadable)
}

/// Replaces the Library's database, and its write-ahead log, with bytes that are no database,
/// as a disk error might: the Library can't be opened.
fn damage_library(library: &Path) -> Result<(), HookError> {
    let database = library.join("workspace.db");
    for sidecar in ["workspace.db-wal", "workspace.db-shm"] {
        let path = library.join(sidecar);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
    }
    std::fs::write(database, b"this is not a Kitling database")?;
    Ok(())
}

fn seed_harness_homes(
    seed: &Seed,
    unreadable: &mut Vec<std::path::PathBuf>,
    cx: &App,
) -> Result<(), HookError> {
    if !matches!(
        seed,
        Seed::HarnessUnreadable | Seed::ClaudeCodeAndCodex | Seed::SharedCodexFolder
    ) {
        return Ok(());
    }
    let home = cx
        .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .and_then(|supervisor| supervisor.handle().harness_home())
        .ok_or("the sandboxed supervisor reads no home")?;
    let codex = home.join(".codex");
    std::fs::create_dir_all(&codex)?;
    if *seed == Seed::HarnessUnreadable {
        unreadable.push(codex);
    }
    Ok(())
}

const fn has_claude_code_plugins(seed: &Seed) -> bool {
    matches!(
        seed,
        Seed::ClaudeCodePlugins | Seed::ClaudeCodePluginTurnedOff
    )
}

fn choose_seeded_harnesses(seed: &Seed, cx: &mut App) {
    use domain::harness::HarnessId;
    let chosen: &[HarnessId] = match seed {
        // Claude Code chosen, so its sessions and plugins are read.
        Seed::ClaudeCodeSessions
        | Seed::ClaudeCodeManySessions
        | Seed::ClaudeCodePlugins
        | Seed::ClaudeCodePluginTurnedOff
        | Seed::NameInUse => &[HarnessId::ClaudeCode],
        // Both chosen, so Kitling checks Pi's folder, where `Seed::BrokenLinks` left a broken link.
        Seed::BrokenLinks => &[HarnessId::Cursor, HarnessId::Pi],
        // Cursor chosen, so its marketplace plugins are read.
        Seed::CursorMarketplacePlugin => &[HarnessId::Cursor],
        // Pi chosen, so its packages are counted.
        Seed::PiPackages => &[HarnessId::Pi],
        // Chosen, so the copies Kitling delivered there are its to review.
        Seed::HarnessEdit(seed) => seed.harnesses(),
        Seed::ClaudeCodeAndCodex => &[HarnessId::ClaudeCode, HarnessId::Codex],
        // The four harnesses with distinct user command roots, so unreadable permissions hit all
        // four targets at once.
        Seed::PermissionsUnreadable => &[
            HarnessId::Codex,
            HarnessId::Cursor,
            HarnessId::OpenCode,
            HarnessId::Pi,
        ],
        // The six Kitling knows in full; the skills-only ones wait for Turn on.
        Seed::EveryHarness => &HarnessId::BUILT_IN[..6],
        // Codex chosen, so a check reads its folder, and Kitling writes the folder the
        // skills-only harnesses also read.
        Seed::HarnessUnreadable | Seed::SharedCodexFolder => &[HarnessId::Codex],
        _ => return,
    };
    let handle = cx
        .global::<desktop_app::supervisor::ApplicationSupervisor>()
        .handle();
    debug_assert!(chosen.iter().all(|harness| !harness.is_skills_only()));
    let _ = handle.configure_harnesses(cx, true, chosen.iter().copied());
}

fn plan(
    frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
) -> Result<MountPlan, UnknownFixture> {
    let library = match &frame.scenario.seed {
        Seed::EmptyLibrary | Seed::Picks | Seed::DiscoverLink(_) => {
            MountLibrary::Unbacked { resources: 0 }
        }
        Seed::Resources { count } => MountLibrary::Unbacked { resources: *count },
        Seed::Fixture(name) if name == LIBRARY_FIXTURE => {
            MountLibrary::Opened(frame.data_dir.to_path_buf())
        }
        Seed::Project
        | Seed::ProjectFolderMissing
        | Seed::ProjectFolderUnreadable
        | Seed::HarnessUnreadable
        | Seed::ProjectChangesToCommit
        | Seed::SuggestedProjects
        | Seed::ClaudeCodeInstalled
        | Seed::ClaudeCodeSkills
        | Seed::ClaudeCodeSessions
        | Seed::ClaudeCodeManySessions
        | Seed::ClaudeCodeAndCodex
        | Seed::BrokenLinks
        | Seed::CursorMarketplacePlugin
        | Seed::PiPackages
        | Seed::NumberedCopies
        | Seed::NameInUse
        | Seed::PermissionsUnreadable
        | Seed::EveryHarness
        | Seed::ClaudeCodePlugins
        | Seed::ClaudeCodePluginTurnedOff
        | Seed::AgentConnected
        | Seed::NoEvalRuns
        | Seed::EvalsNotSetUp
        | Seed::EvalsNoHarness
        | Seed::EvalsHarnessUpdated
        | Seed::UnreadableEvals
        | Seed::AgentEvals
        | Seed::SavedCopy
        | Seed::AgentEvalRunning
        | Seed::EvalsRunning
        | Seed::EvalsRunningSeveralHarnesses
        | Seed::EvalsPaused
        | Seed::EvalsQueued
        | Seed::EvalsQuickCheck
        | Seed::EvalsWorse
        | Seed::EvalsUpdateUnfinished
        | Seed::EvalsUpdateTooClose
        | Seed::EvalsUpdateChecking
        | Seed::EvalsUpdateCheckStopped
        | Seed::EvalsCheckRunning
        | Seed::PicksFollowed
        | Seed::ApprovalLink(_)
        | Seed::LibraryFile(_)
        | Seed::DamagedLibrary
        | Seed::OpenArchive(_)
        | Seed::Marketplace(_)
        | Seed::SourceUpdate(_)
        | Seed::HarnessEdit(_)
        | Seed::MoreHarnesses
        | Seed::SharedCodexFolder
        | Seed::Help(_)
        | Seed::CustomHarness
        | Seed::LibraryCopy => MountLibrary::Opened(frame.data_dir.to_path_buf()),
        Seed::Fixture(name) => return Err(UnknownFixture(name.clone())),
    };
    let project = frame
        .scenario
        .seed
        .has_project()
        .then(|| seeded_project_id(frame.data_dir))
        .flatten();
    Ok(MountPlan {
        route: frame.scenario.route.route(),
        library,
        theme: theme_preference(frame.appearance),
        faults: frame.scenario.faults.clone(),
        picks: matches!(frame.scenario.seed, Seed::Picks | Seed::PicksFollowed),
        project,
    })
}

fn seed_library_file(
    frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
    home: &Path,
    cx: &mut App,
) -> Result<(), HookError> {
    use desktop_features::features::library_file::PanelAnswer;
    let Seed::LibraryFile(seed) = frame.scenario.seed else {
        if cx.has_global::<PanelAnswer>() {
            cx.remove_global::<PanelAnswer>();
        }
        return Ok(());
    };
    let library = frame.data_dir;
    // In `~/library`, the folder named for the frame's Library, as the marketplace clones are.
    let folder = home.join(
        library
            .file_name()
            .ok_or("the frame's Library has no folder name")?,
    );
    std::fs::create_dir_all(&folder)?;
    let file = folder.join(LIBRARY_FILE_NAME);
    let answer = match seed {
        LibraryFileSeed::Export => file,
        LibraryFileSeed::ExportInsideLibrary => library.join(LIBRARY_FILE_NAME),
        LibraryFileSeed::ImportIntoFull | LibraryFileSeed::ImportIntoNew => {
            library_backend::library_file::export_library_file(library, &file)?;
            if seed == LibraryFileSeed::ImportIntoNew {
                std::fs::remove_dir_all(library)?;
                std::fs::create_dir(library)?;
            }
            file
        }
    };
    cx.set_global(PanelAnswer(answer));
    Ok(())
}

fn write_shared_skill(seed: OpenArchiveSeed, home: &Path) -> Result<(), HookError> {
    use std::io::Write as _;
    std::fs::create_dir_all(home)?;
    let mut zip = zip::ZipWriter::new(std::fs::File::create(home.join(seed.file_name()))?);
    for (name, content, executable) in seed.entries() {
        zip.start_file(
            *name,
            zip::write::SimpleFileOptions::default().unix_permissions(if *executable {
                0o755
            } else {
                0o644
            }),
        )?;
        zip.write_all(content.as_bytes())?;
    }
    zip.finish()?;
    Ok(())
}

fn seed_waiting_tools(library: &Path) -> Result<(), HookError> {
    let resource_id = commit_message_id(library)?;
    storage::library_store::LibraryStore::open(library)?.request_permissions(
        resource_id.as_str(),
        "Commit Message",
        "agent:claude-code",
        domain::content_proposal::ProposedPermissions {
            requested: "---\nname: commit-message\nallowed-tools: Bash(git commit:*)\n---\n"
                .to_owned(),
            added: vec!["Bash(git commit:*)".to_owned()],
        },
    )?;
    Ok(())
}

fn approval_link_url(link: ApprovalLinkSeed, library: &Path) -> Result<String, HookError> {
    use domain::approval_link::ApprovalLink;
    let request_id = match link {
        ApprovalLinkSeed::Answered => "proposal-answered".to_owned(),
        ApprovalLinkSeed::WaitingTools => {
            storage::library_store::LibraryStore::open(library)?
                .content_proposals(10)?
                .into_iter()
                .find(|request| {
                    matches!(
                        request.change,
                        domain::content_proposal::ProposedChange::Permissions(_)
                    )
                })
                .ok_or("no permission request waits")?
                .id
        }
    };
    Ok(ApprovalLink::Permissions(request_id).url())
}

fn commit_message_id(library: &Path) -> Result<domain::identifiers::ResourceId, HookError> {
    Ok(fixture_skill(
        &storage::library_store::LibraryStore::open(library)?,
        "Commit Message",
    )?
    .0)
}

fn fixture_skill(
    store: &storage::library_store::LibraryStore,
    name: &str,
) -> Result<
    (
        domain::identifiers::ResourceId,
        domain::identifiers::RevisionId,
    ),
    HookError,
> {
    let skill = store
        .eval_skills()?
        .into_iter()
        .find(|skill| skill.name == name)
        .ok_or_else(|| format!("the fixture has no {name} skill with evals"))?;
    let head = skill
        .versions
        .first()
        .ok_or_else(|| format!("{name} has no version"))?
        .revision_id
        .clone();
    Ok((skill.resource_id, head))
}

fn seed_followed_pick(library: &Path) -> Result<(), HookError> {
    install_release_notes(library, Vec::new())
}

/// `evals/evals.json` that is not JSON, so Kitling can't read the skill's eval.
fn unreadable_eval_file() -> storage::authoring::AdoptedResourceFile {
    storage::authoring::AdoptedResourceFile {
        relative_path: "evals/evals.json".to_owned(),
        content: b"cases:\n  - not JSON\n".to_vec(),
        executable: false,
        media_type: "application/json".to_owned(),
    }
}

fn bundle_digest(
    files: &[storage::authoring::AdoptedResourceFile],
) -> domain::identifiers::BundleDigest {
    let manifest = files
        .iter()
        .map(|file| domain::resource::ResourceFile {
            relative_path: file.relative_path.clone(),
            digest: domain::digest::sha256_hex(&file.content),
            size: file.content.len() as u64,
            media_type: file.media_type.clone(),
            executable: file.executable,
        })
        .collect::<Vec<_>>();
    domain::identifiers::BundleDigest::of_manifest(&manifest)
}

fn clear_evals(library: &Path) -> Result<(), HookError> {
    let mut store = storage::library_store::LibraryStore::open(library)?;
    store.clear_eval_results()?;
    for skill in store.eval_skills_including_untested()? {
        if let (true, Some(head)) = (skill.has_suite, skill.head()) {
            storage::authoring::ResourceAuthoring::default().save_eval_suite(
                library,
                &skill.resource_id,
                &[],
                &head.revision_id,
                domain::revision::RevisionOrigin::EditedInKitling,
            )?;
        }
    }
    seed_recent_loads(&mut store)
}

fn seed_recent_loads(store: &mut storage::library_store::LibraryStore) -> Result<(), HookError> {
    const HOUR_MS: i64 = 60 * 60 * 1_000;
    const DAY_MS: i64 = 24 * HOUR_MS;
    let now = desktop_features::features::relative_time::VERIFY_NOW_MS;
    let skills = store.eval_skills_including_untested()?;
    let mut events = Vec::new();
    let source_id = engine::usage::UsageSourceId::try_new("verify-seed")?;
    for (name, loads, first_ago_ms) in [
        ("Commit Message", 41, HOUR_MS),
        ("Code Review", 27, HOUR_MS),
        ("SQL Review", 9, HOUR_MS),
        ("Test Plan", 3, HOUR_MS),
        ("Release Notes", 2, 10 * DAY_MS),
    ] {
        let Some(skill) = skills.iter().find(|skill| skill.name == name) else {
            continue;
        };
        for load in 0..loads {
            events.push(engine::insights::activity::ActivityObservation {
                event_key: format!("verify-load-{}-{load}", skill.resource_id.as_str()),
                resource_id: skill.resource_id.clone(),
                harness: domain::harness::HarnessId::ClaudeCode,
                source_id: source_id.clone(),
                scope: None,
                observed_at_ms: now - first_ago_ms - i64::from(load) * HOUR_MS,
                bundle_digest: None,
                confidence: engine::insights::activity::ActivityConfidence::Confirmed,
                detection_method: "verify-seed".to_owned(),
                instruction_tokens: None,
            });
        }
    }
    store.record_activity_events(&events, None)?;
    Ok(())
}

/// [`Seed::UnreadableEvals`]: Release notes from Kitling's catalog and the person's own Standup
/// notes, each with an `evals/evals.json` Kitling can't read.
fn seed_unreadable_evals(library: &Path) -> Result<(), HookError> {
    use storage::authoring::AdoptedResourceFile;
    use storage::authoring::folder_import::ImportedFolder;
    install_release_notes(library, vec![unreadable_eval_file()])?;
    let files = vec![
        AdoptedResourceFile {
            relative_path: "SKILL.md".to_owned(),
            content: b"---\nname: standup-notes\ndescription: Writes my standup notes from \
                       yesterday's commits.\n---\n\nList yesterday's commits as three bullets.\n"
                .to_vec(),
            executable: false,
            media_type: "text/markdown".to_owned(),
        },
        unreadable_eval_file(),
    ];
    let digest = bundle_digest(&files);
    storage::authoring::ResourceAuthoring::default().import_folder(
        library,
        ImportedFolder {
            name: "Standup notes".to_owned(),
            description: "Writes my standup notes from yesterday's commits.".to_owned(),
            kind: domain::resource::ResourceKind::Skill,
            invocation_policy: domain::resource::InvocationPolicy::default(),
            format: domain::resource::RepresentationFormat::AgentSkill,
            entrypoint_path: "SKILL.md".to_owned(),
            files,
            folder_name: "standup-notes".to_owned(),
        },
        &digest,
        None,
    )?;
    Ok(())
}

fn install_release_notes(
    library: &Path,
    extra: Vec<storage::authoring::AdoptedResourceFile>,
) -> Result<(), HookError> {
    install_release_notes_with(
        library,
        "---\nname: release-notes\ndescription: Writes release notes from merged changes.\n---\n\n\
         # Release notes\n",
        extra,
    )
}

fn install_release_notes_with(
    library: &Path,
    skill: &str,
    extra: Vec<storage::authoring::AdoptedResourceFile>,
) -> Result<(), HookError> {
    use domain::upstream::{CommitId, UpstreamName, UpstreamPin, UpstreamSourceKind};
    use storage::authoring::AdoptedResourceFile;
    use storage::authoring::folder_import::ImportedFolder;
    use storage::authoring::upstream::{
        MemberResource, UpstreamInstallInput, UpstreamInstallMember,
    };
    let mut files = vec![AdoptedResourceFile {
        relative_path: "SKILL.md".to_owned(),
        content: skill.as_bytes().to_vec(),
        executable: false,
        media_type: "text/markdown".to_owned(),
    }];
    files.extend(extra);
    let digest = bundle_digest(&files);
    storage::authoring::ResourceAuthoring::default().install_from_upstream(
        library,
        UpstreamInstallInput {
            source_id: domain::identifiers::UpstreamSourceId::try_new("source-release-notes")?,
            kind: UpstreamSourceKind::KitlingCatalog {
                entry: UpstreamName::parse("release-notes")?,
            },
            pin: UpstreamPin {
                commit: CommitId::parse(&"1".repeat(40))?,
                upstream_digest: digest.clone(),
            },
            members: vec![UpstreamInstallMember {
                upstream_path: None,
                folder: ImportedFolder {
                    name: "Release notes".to_owned(),
                    description: "Writes release notes from merged changes.".to_owned(),
                    kind: domain::resource::ResourceKind::Skill,
                    invocation_policy: domain::resource::InvocationPolicy::default(),
                    format: domain::resource::RepresentationFormat::AgentSkill,
                    entrypoint_path: "SKILL.md".to_owned(),
                    files,
                    folder_name: "release-notes".to_owned(),
                },
                expected_digest: digest,
                allowed: Vec::new(),
                declined: Vec::new(),
                excluded_targets: Vec::new(),
                becomes: MemberResource::New,
            }],
            request_id: None,
            approved_at_ms: 0,
            project_id: None,
        },
    )?;
    Ok(())
}

fn test_plan(
    library: &Path,
) -> Result<
    (
        domain::identifiers::ResourceId,
        domain::identifiers::RevisionId,
    ),
    HookError,
> {
    let store = storage::library_store::LibraryStore::open(library)?;
    let skill = store
        .eval_skills_including_untested()?
        .into_iter()
        .find(|skill| skill.name == "Test Plan")
        .ok_or("the fixture has no Test Plan skill")?;
    let head = skill
        .head()
        .ok_or("Test Plan has no version")?
        .revision_id
        .clone();
    Ok((skill.resource_id, head))
}

const fn metrics(input: u64, output: u64, duration_ms: u64) -> domain::eval_result::TrialMetrics {
    domain::eval_result::TrialMetrics {
        input_tokens: Some(input),
        output_tokens: Some(output),
        commands: 0,
        duration_ms,
    }
}

fn loaded_or_not(passes: bool) -> domain::eval_result::TrialOutcome {
    use domain::eval_result::{GraderFailure, TrialOutcome};
    if passes {
        TrialOutcome::Pass
    } else {
        TrialOutcome::Fail {
            failed: vec![GraderFailure {
                check: "the skill loaded".to_owned(),
                observed: "it didn't load the skill".to_owned(),
            }],
        }
    }
}

fn seeded_trial(
    case: &domain::eval_suite::EvalCase,
    trial_no: u32,
    outcome: domain::eval_result::TrialOutcome,
    metrics: domain::eval_result::TrialMetrics,
) -> engine::eval_records::EvalTrialRecord {
    engine::eval_records::EvalTrialRecord {
        effort: None,
        case_id: case.id.clone(),
        kind: domain::eval_suite::TrialKind::of(case),
        trial_no,
        outcome,
        metrics,
        transcript: engine::eval_records::Transcript::NotKept,
        steps: Vec::new(),
        case_digest: case.digest(),
        model: Some("haiku".to_owned()),
        judge_model: None,
    }
}

fn seeded_arm(
    arm: domain::eval_result::Arm,
    suite: &domain::eval_suite::EvalSuite,
    delivered: domain::eval_suite::DeliveredDigest,
    trials: Vec<engine::eval_records::EvalTrialRecord>,
) -> engine::eval_records::EvalArmRecord {
    engine::eval_records::EvalArmRecord {
        asked_effort: None,
        arm,
        harness: domain::harness::HarnessId::ClaudeCode,
        model: "haiku".to_owned(),
        asked_model: Some("haiku".to_owned()),
        harness_version: "2.1.330".to_owned(),
        suite_digest: suite.digest().clone(),
        delivered_digest: delivered,
        trials,
    }
}

fn head(
    store: &storage::library_store::LibraryStore,
    resource_id: &domain::identifiers::ResourceId,
) -> Result<domain::identifiers::RevisionId, HookError> {
    Ok(store
        .resource_head(resource_id)?
        .ok_or_else(|| format!("{resource_id} has no head"))?
        .revision_id)
}

fn loaded_eval(
    store: &storage::library_store::LibraryStore,
    resource_id: &domain::identifiers::ResourceId,
    revision: &domain::identifiers::RevisionId,
) -> Result<
    (
        domain::eval_suite::EvalSuite,
        domain::eval_suite::DeliveredDigest,
    ),
    HookError,
> {
    let loaded = runtime::evals::loaded_head(store.eval_revision(resource_id, revision)?)?;
    let suite = loaded
        .suite
        .ok_or_else(|| format!("{resource_id}'s eval doesn't read"))?;
    let delivered = loaded
        .delivered
        .ok_or_else(|| format!("{resource_id} delivers nothing"))?;
    Ok((suite, delivered))
}

fn eval_case_files<'a>(
    cases: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>,
) -> Vec<(String, Vec<u8>)> {
    cases
        .into_iter()
        .flat_map(|(case, prompt, grader)| {
            [
                (
                    format!("evals/{case}/prompt.md"),
                    prompt.as_bytes().to_vec(),
                ),
                (
                    format!("evals/{case}/graders/01.md"),
                    grader.as_bytes().to_vec(),
                ),
            ]
        })
        .collect()
}

fn seeded_run(
    id: &str,
    resource_id: domain::identifiers::ResourceId,
    minutes_ago: (i64, i64),
    trigger: domain::eval_run::EvalTrigger,
    started_by: Option<&str>,
    arms: Vec<engine::eval_records::EvalArmRecord>,
) -> Result<engine::eval_records::EvalRunRecord, HookError> {
    let now = desktop_features::features::relative_time::VERIFY_NOW_MS;
    Ok(engine::eval_records::EvalRunRecord {
        run_id: domain::eval_run::EvalRunId::try_new(id)?,
        resource_id,
        started_at_ms: now - minutes_ago.0 * 60_000,
        finished_at_ms: now - minutes_ago.1 * 60_000,
        trigger,
        started_by: started_by.map(str::to_owned),
        status: domain::eval_run::EvalRunStatus::Done,
        arms,
        reused: Vec::new(),
    })
}

fn seed_quick_check(library: &Path) -> Result<(), HookError> {
    use domain::eval_result::Arm;
    const CASES: [(&str, &str, &str, bool); 4] = [
        (
            "loads-for-a-release-checklist",
            "Write a test plan for the release checklist in RELEASE.md.",
            "---\ntype: skill_loaded\nexpect: should-load\n---\n",
            true,
        ),
        (
            "loads-for-acceptance-criteria",
            "What should we check before shipping the new login flow?",
            "---\ntype: skill_loaded\nexpect: should-load\n---\n",
            false,
        ),
        (
            "ignores-a-css-question",
            "Why does my flexbox column overflow its container?",
            "---\ntype: skill_loaded\nexpect: should-not-load\n---\n",
            true,
        ),
        (
            "plans-the-login-flow",
            "Plan the tests for the login flow described in docs/login.md.",
            "---\ntype: llm\ncriteria: The plan covers a failed login and a locked account.\n---\n",
            true,
        ),
    ];
    let (resource_id, revision) = test_plan(library)?;
    let files = eval_case_files(
        CASES
            .iter()
            .map(|(case, prompt, grader, _)| (*case, *prompt, *grader)),
    );
    storage::authoring::ResourceAuthoring::default().save_eval_suite(
        library,
        &resource_id,
        &files,
        &revision,
        domain::revision::RevisionOrigin::EditedInKitling,
    )?;
    let mut store = storage::library_store::LibraryStore::open(library)?;
    let revision = head(&store, &resource_id)?;
    let (suite, delivered) = loaded_eval(&store, &resource_id, &revision)?;
    let trials = suite
        .cases()
        .iter()
        .map(|case| {
            let passes = CASES
                .iter()
                .any(|(id, _, _, passes)| *id == case.id.as_str() && *passes);
            seeded_trial(
                case,
                1,
                loaded_or_not(passes),
                metrics(30_000, 2_500, 135_000),
            )
        })
        .collect();
    let run = seeded_run(
        "seeded-quick-check",
        resource_id,
        (10, 1),
        domain::eval_run::EvalTrigger::Manual,
        None,
        vec![seeded_arm(
            Arm::Revision(revision),
            &suite,
            delivered,
            trials,
        )],
    )?;
    record_run(&mut store, &run)?;
    Ok(())
}

const WORSE_CASES: [(&str, &str, u32, u32); 10] = [
    (
        "loads-for-a-release",
        "Write a test plan for this release.",
        3,
        3,
    ),
    (
        "loads-for-a-bug-fix",
        "What should we test for this bug fix?",
        3,
        3,
    ),
    (
        "loads-for-a-checklist",
        "Turn RELEASE.md into a test checklist.",
        3,
        3,
    ),
    (
        "loads-for-login",
        "Plan the tests for the new login flow.",
        3,
        2,
    ),
    (
        "loads-for-payments",
        "How do we test the payments change?",
        3,
        2,
    ),
    (
        "loads-for-a-migration",
        "Plan tests for the database migration.",
        3,
        2,
    ),
    (
        "loads-for-an-api",
        "Which tests does the new API endpoint need?",
        3,
        2,
    ),
    (
        "loads-for-search",
        "Write test cases for the search page.",
        3,
        2,
    ),
    (
        "loads-for-uploads",
        "What could break in file uploads? Plan tests.",
        2,
        1,
    ),
    (
        "loads-for-signup",
        "Plan acceptance tests for signup.",
        2,
        1,
    ),
];

fn add_test_plan_line(
    library: &Path,
    resource_id: &domain::identifiers::ResourceId,
    authoring: &storage::authoring::ResourceAuthoring,
) -> Result<domain::identifiers::RevisionId, HookError> {
    let store = storage::library_store::LibraryStore::open(library)?;
    let resource = store
        .resource(resource_id.as_str())?
        .ok_or("Test Plan is not in the Library")?;
    let before = head(&store, resource_id)?;
    drop(store);
    authoring.update_resource(
        library,
        domain::inputs::UpdateResourceInput::of(
            &resource,
            format!(
                "{}\n\nOnly plan tests when asked for a plan.\n",
                resource.entrypoint_content
            ),
        ),
        &domain::lineage::Precondition::HeadAndBundle {
            head: before.clone(),
            bundle_digest: resource.bundle_digest.clone(),
        },
    )?;
    Ok(before)
}

fn seed_worse(library: &Path) -> Result<(), HookError> {
    use domain::eval_result::Arm;
    let files = eval_case_files(WORSE_CASES.iter().map(|(case, prompt, _, _)| {
        (
            *case,
            *prompt,
            "---\ntype: skill_loaded\nexpect: should-load\n---\n",
        )
    }));
    let (resource_id, revision) = test_plan(library)?;
    let authoring = storage::authoring::ResourceAuthoring::default();
    authoring.save_eval_suite(
        library,
        &resource_id,
        &files,
        &revision,
        domain::revision::RevisionOrigin::EditedInKitling,
    )?;
    let before = add_test_plan_line(library, &resource_id, &authoring)?;
    let mut store = storage::library_store::LibraryStore::open(library)?;
    let after = head(&store, &resource_id)?;
    let mut arms = Vec::new();
    for (revision, version) in [(before, 0), (after, 1)] {
        let (suite, delivered) = loaded_eval(&store, &resource_id, &revision)?;
        let trials = suite
            .cases()
            .iter()
            .flat_map(|case| {
                let passes = WORSE_CASES
                    .iter()
                    .find(|(id, ..)| *id == case.id.as_str())
                    .map_or(0, |(_, _, v2, v3)| if version == 0 { *v2 } else { *v3 });
                (1..=3).map(move |trial_no| {
                    seeded_trial(
                        case,
                        trial_no,
                        loaded_or_not(trial_no <= passes),
                        metrics(9_000, 400, 20_000),
                    )
                })
            })
            .collect();
        arms.push(seeded_arm(
            Arm::Revision(revision),
            &suite,
            delivered,
            trials,
        ));
    }
    let run = seeded_run(
        "seeded-worse",
        resource_id,
        (25, 1),
        domain::eval_run::EvalTrigger::Manual,
        None,
        arms,
    )?;
    record_run(&mut store, &run)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WaitingCheck {
    Unfinished,
    TooClose,
    Checking,
}

fn markdown(path: String, content: impl Into<Vec<u8>>) -> storage::authoring::AdoptedResourceFile {
    storage::authoring::AdoptedResourceFile {
        relative_path: path,
        content: content.into(),
        executable: false,
        media_type: "text/markdown".to_owned(),
    }
}

fn release_notes_eval_files() -> Vec<storage::authoring::AdoptedResourceFile> {
    const CASES: [(&str, &str); 3] = [
        (
            "lists-merged-changes",
            "Write release notes for the changes merged this week.",
        ),
        (
            "groups-by-area",
            "Group this release's changes by the part of the app they touch.",
        ),
        (
            "names-breaking-changes",
            "Write release notes that put the breaking changes first.",
        ),
    ];
    eval_case_files(CASES.iter().map(|(case, prompt)| {
        (
            *case,
            *prompt,
            "---\ntype: regex\npattern: Release notes\n---\n",
        )
    }))
    .into_iter()
    .map(|(path, content)| markdown(path, content))
    .collect()
}

fn seed_waiting_update(library: &Path, waiting: WaitingCheck) -> Result<(), HookError> {
    use domain::eval_result::{Arm, InfrastructureReason, TrialOutcome};
    use engine::eval_records::{CheckSwitch, EvalChecks};
    let eval_files = release_notes_eval_files();
    install_release_notes(library, eval_files.clone())?;
    let mut store = storage::library_store::LibraryStore::open(library)?;
    let (resource_id, revision) = fixture_skill(&store, "Release notes")?;
    let head_revision = revision.clone();
    let (suite, delivered) = loaded_eval(&store, &resource_id, &revision)?;
    let trial = |case: &domain::eval_suite::EvalCase, trial_no, outcome| {
        seeded_trial(case, trial_no, outcome, metrics(20_000, 1_500, 90_000))
    };
    let arm = |arm, delivered, trials| seeded_arm(arm, &suite, delivered, trials);
    // The version in use passed every case every time: what its check asks of an update.
    let tested = seeded_run(
        "seeded-release-notes",
        resource_id.clone(),
        (60, 50),
        domain::eval_run::EvalTrigger::Manual,
        None,
        vec![arm(
            Arm::Revision(revision),
            delivered,
            suite
                .cases()
                .iter()
                .flat_map(|case| (1..=3).map(move |n| trial(case, n, TrialOutcome::Pass)))
                .collect(),
        )],
    )?;
    record_run(&mut store, &tested)?;
    // The update has no Revision until it applies; its check reused the version's trials and
    // ran the update's once each: all timed out, or one case failed (too close to call).
    let update = domain::identifiers::RevisionId::try_new(format!("sha256:{}", "6".repeat(64)))?;
    let update_outcome = |index: usize| match waiting {
        WaitingCheck::TooClose if index == 0 => TrialOutcome::Fail { failed: Vec::new() },
        WaitingCheck::TooClose | WaitingCheck::Checking => TrialOutcome::Pass,
        WaitingCheck::Unfinished => TrialOutcome::Infrastructure {
            reason: InfrastructureReason::TimedOut { seconds: 300 },
        },
    };
    let check = seeded_run(
        "seeded-update-check",
        resource_id.clone(),
        (20, 4),
        domain::eval_run::EvalTrigger::BeforeUpdate,
        None,
        vec![arm(
            Arm::Revision(update),
            domain::eval_suite::DeliveredDigest::try_new(format!("sha256:{}", "7".repeat(64)))?,
            suite
                .cases()
                .iter()
                .enumerate()
                .map(|(index, case)| trial(case, 1, update_outcome(index)))
                .collect(),
        )],
    )?;
    if waiting != WaitingCheck::Checking {
        record_run(&mut store, &check)?;
    }
    // While its check goes for the frame (`show_eval_run`), the switch reads off, so the
    // Library's runs don't also start that check for real when they read the held update.
    let before_update = if waiting == WaitingCheck::Checking {
        CheckSwitch::Off
    } else {
        CheckSwitch::On
    };
    store.set_eval_checks(
        &resource_id,
        &EvalChecks {
            before_update,
            ..EvalChecks::default()
        },
    )?;
    drop(store);
    release_notes_update_arrives(library, &resource_id, head_revision, eval_files)?;
    // Its check ended without applying the update: it waits for the person. A check still to
    // run leaves it held.
    let waits = match waiting {
        WaitingCheck::Unfinished => Some(engine::upstream::FollowUpdates::Unfinished),
        WaitingCheck::TooClose => Some(engine::upstream::FollowUpdates::TooClose),
        WaitingCheck::Checking => None,
    };
    if let Some(waits) = waits {
        storage::authoring::upstream::set_upstream_updates(library, &resource_id, waits)?;
    }
    Ok(())
}

fn release_notes_update_arrives(
    library: &Path,
    resource_id: &domain::identifiers::ResourceId,
    head: domain::identifiers::RevisionId,
    eval_files: Vec<storage::authoring::AdoptedResourceFile>,
) -> Result<(), HookError> {
    let store = storage::library_store::LibraryStore::open(library)?;
    let canonical_digest = store
        .resource(resource_id.as_str())?
        .ok_or("Release notes is not in the Library")?
        .bundle_digest
        .clone();
    let source = store
        .upstream_source("source-release-notes")?
        .ok_or("Release notes follows no source")?;
    drop(store);
    storage::authoring::upstream::set_upstream_updates(
        library,
        resource_id,
        engine::upstream::FollowUpdates::HeldForCheck,
    )?;
    let mut incoming = vec![markdown(
        "SKILL.md".to_owned(),
        "---\nname: release-notes\ndescription: Writes release notes from merged changes.\n---\n\n\
         # Release notes\n\nGroup the changes by area.\n",
    )];
    incoming.extend(eval_files);
    storage::authoring::ResourceAuthoring::default().resolve_upstream(
        library,
        storage::authoring::upstream::UpstreamResolveInput {
            source_id: source.id,
            base_pin: source.pin,
            pin: domain::upstream::UpstreamPin {
                commit: domain::upstream::CommitId::parse(&"2".repeat(40))?,
                upstream_digest: bundle_digest(&incoming),
            },
            members: vec![storage::authoring::upstream::UpstreamResolveMember {
                resource_id: resource_id.clone(),
                precondition: domain::lineage::Precondition::HeadAndBundle {
                    head,
                    bundle_digest: canonical_digest,
                },
                decisions: vec![domain::three_way::FileDecision {
                    relative_path: "SKILL.md".to_owned(),
                    aspect: domain::three_way::FileAspect::Content,
                    choice: domain::three_way::FileChoice::Canonical,
                }],
                incoming,
                allowed: Vec::new(),
                declined: Vec::new(),
            }],
            approved_at_ms: 0,
            repoint: None,
        },
    )?;
    Ok(())
}

fn seed_saved_copy(library: &Path) -> Result<(), HookError> {
    use domain::harness::HarnessId;
    use domain::lineage::Precondition;
    use domain::resource::{
        NativeSourceRef, RepresentationFormat, Scope, SourceOwnership, SourceStatus,
    };
    use storage::authoring::{AdoptedResourceFile, ResourceAuthoring, SavedCopyOutcome};

    let store = storage::library_store::LibraryStore::open(library)?;
    let (resource_id, first_head) = fixture_skill(&store, "Code Review")?;
    let resource = store
        .resource(resource_id.as_str())?
        .ok_or("Code Review is not in the fixture")?;
    drop(store);

    let authoring = ResourceAuthoring::default();
    let v2_content = resource.entrypoint_content.replace(
        "Quote the lines you are talking about.",
        "Quote the lines and files you are talking about.",
    );
    authoring.update_resource(
        library,
        domain::inputs::UpdateResourceInput::of(&resource, v2_content.clone()),
        &Precondition::Head(first_head),
    )?;
    let revision = head(
        &storage::library_store::LibraryStore::open(library)?,
        &resource.id,
    )?;
    let cursor_content = v2_content.replace(
        "4. Point out naming or structure that will confuse the next reader.",
        "4. Point out naming, structure, or API changes that will confuse the next reader.\n5. Check that database migrations stay backward-compatible.",
    );
    let source = NativeSourceRef {
        id: "source-cursor".into(),
        harness: HarnessId::Cursor,
        scope: Scope::User,
        project_id: None,
        logical_path: "~/.cursor/skills/code-review".into(),
        real_path: "~/.cursor/skills/code-review".into(),
        format: RepresentationFormat::AgentSkill,
        adopted_digest: "bundle".into(),
        delivered_bundle_digest: None,
        status: SourceStatus::InSync,
        ownership: SourceOwnership::Uncommitted,
        approved_digest: None,
        observed_digest: None,
    };
    let SavedCopyOutcome::Saved(_) = authoring.save_copy_revision(
        library,
        &resource_id,
        &revision,
        (&source, HarnessId::Cursor),
        vec![AdoptedResourceFile {
            relative_path: "SKILL.md".into(),
            content: cursor_content.into_bytes(),
            executable: false,
            media_type: "text/markdown".into(),
        }],
    )?
    else {
        return Err("seeding Cursor saved copy did not record a new revision".into());
    };
    Ok(())
}

#[allow(clippy::too_many_lines)] // One seed, read top to bottom.
fn seed_agent_evals(library: &Path) -> Result<(), HookError> {
    use domain::eval_result::{Arm, GraderFailure, TrialOutcome};
    use domain::lineage::Precondition;
    use engine::eval_records::{AgentEvalSpend, AgentEvalSpendEntry, EvalArmRecord};
    const AGENT: &str = "agent:claude-code";
    let store = storage::library_store::LibraryStore::open(library)?;
    let (resource_id, published_head) = fixture_skill(&store, "Code Review")?;
    let resource = store
        .resource(resource_id.as_str())?
        .ok_or("Code Review is not in the fixture")?;
    let template = store
        .eval_runs(Some(&resource_id), 1)?
        .into_iter()
        .next()
        .ok_or("Code Review has no run in the fixture")?;
    let template = template
        .arms
        .into_iter()
        .find(|arm| arm.arm == Arm::Revision(published_head.clone()))
        .ok_or("Code Review's run did not test its published version")?;
    drop(store);
    let authoring = storage::authoring::ResourceAuthoring::default();
    let mut attempts = Vec::new();
    for attempt in 1..=4 {
        attempts.push(authoring.save_attempt(
            library,
            domain::inputs::UpdateResourceInput::of(
                &resource,
                format!("{}\n\nAttempt {attempt}.\n", resource.entrypoint_content),
            ),
            &Precondition::Head(published_head.clone()),
            AGENT,
        )?);
    }
    // Each arm delivers its own version's files, as a run records them, so the page keeps the
    // published version's results apart from the attempts'.
    let mut store = storage::library_store::LibraryStore::open(library)?;
    let delivered = |revision: &domain::identifiers::RevisionId| -> Result<_, HookError> {
        runtime::evals::loaded_head(store.eval_revision(&resource_id, revision)?)?
            .delivered
            .ok_or_else(|| HookError::from("a seeded version delivers nothing"))
    };
    let digests = [
        delivered(&published_head)?,
        delivered(attempts[1].revision_id())?,
        delivered(attempts[2].revision_id())?,
    ];
    // A comparison decides a measure only across enough cases of its kind (one alone, or the
    // fixture's three, is too close to call), so the attempts' runs repeat each case under
    // five more ids.
    let repeated = |mut arm: EvalArmRecord| -> Result<EvalArmRecord, HookError> {
        let mut again = Vec::new();
        for copy in 2..=6 {
            for trial in &arm.trials {
                again.push(engine::eval_records::EvalTrialRecord {
                    case_id: domain::eval_suite::CaseId::try_new(format!(
                        "{}-{copy}",
                        trial.case_id
                    ))?,
                    ..trial.clone()
                });
            }
        }
        arm.trials.extend(again);
        Ok(arm)
    };
    let arm = |revision: &domain::identifiers::RevisionId, passes: bool| {
        let delivered_digest = if revision == attempts[1].revision_id() {
            digests[1].clone()
        } else if revision == attempts[2].revision_id() {
            digests[2].clone()
        } else {
            digests[0].clone()
        };
        let mut arm = EvalArmRecord {
            arm: Arm::Revision(revision.clone()),
            delivered_digest,
            ..template.clone()
        };
        // Ten trials of each case, so the comparisons are certain rather than too close.
        let mut trials = Vec::new();
        for trial in &template.trials {
            if trials
                .iter()
                .any(|kept: &engine::eval_records::EvalTrialRecord| kept.case_id == trial.case_id)
            {
                continue;
            }
            for trial_no in 1..=10 {
                let mut trial = trial.clone();
                trial.trial_no = trial_no;
                trial.transcript = engine::eval_records::Transcript::NotKept;
                trials.push(trial);
            }
        }
        arm.trials = trials;
        for trial in &mut arm.trials {
            trial.outcome = if passes {
                TrialOutcome::Pass
            } else {
                TrialOutcome::Fail {
                    failed: vec![GraderFailure {
                        check: "the review names the bug".to_owned(),
                        observed: "the review missed the bug".to_owned(),
                    }],
                }
            };
            trial.metrics.input_tokens = Some(18_000);
            trial.metrics.output_tokens = Some(2_000);
        }
        arm
    };
    // The sandbox's pinned clock, which the Evals page reads these runs' ages against.
    let now = desktop_features::features::relative_time::VERIFY_NOW_MS;
    let run = |id: &str, minutes_ago: i64, arms| {
        seeded_run(
            id,
            resource_id.clone(),
            (minutes_ago + 1, minutes_ago),
            domain::eval_run::EvalTrigger::Agent,
            Some(AGENT),
            arms,
        )
    };
    // The second attempt did better than the published version, the third worse.
    record_run(
        &mut store,
        &run(
            "seeded-agent-better",
            30,
            vec![
                repeated(arm(&published_head, false))?,
                repeated(arm(attempts[1].revision_id(), true))?,
            ],
        )?,
    )?;
    record_run(
        &mut store,
        &run(
            "seeded-agent-worse",
            20,
            vec![
                repeated(arm(&published_head, true))?,
                repeated(arm(attempts[2].revision_id(), false))?,
            ],
        )?,
    )?;
    let published = run(
        "seeded-agent-published",
        2,
        vec![arm(&published_head, true)],
    )?;
    record_run(&mut store, &published)?;
    store.record_agent_eval_spend(&AgentEvalSpendEntry {
        day: runtime::agent_spend::spend_day(&chrono::Local::now()),
        actor: AGENT.to_owned(),
        run_id: published.run_id,
        spent: AgentEvalSpend {
            tokens: 1_200_000,
            usd_micros: None,
        },
        recorded_at_ms: now,
    })?;
    Ok(())
}

fn record_run(
    store: &mut storage::library_store::LibraryStore,
    run: &engine::eval_records::EvalRunRecord,
) -> Result<(), HookError> {
    use engine::eval_records::{EvalArmKey, EvalRunBegin, EvalRunEnd, EvalTrialWrite};
    let cells = run.arms.iter().flat_map(|arm| {
        arm.trials.iter().map(|trial| engine::eval_run::EvalCell {
            arm: arm.arm.clone(),
            harness: arm.harness,
            case_id: trial.case_id.clone(),
            trial_no: trial.trial_no,
        })
    });
    store.begin_eval_run(&EvalRunBegin {
        run_id: run.run_id.clone(),
        resource_id: run.resource_id.clone(),
        started_at_ms: run.started_at_ms,
        trigger: run.trigger,
        started_by: run.started_by.clone(),
        planned: cells.collect(),
        reused: Vec::new(),
    })?;
    for arm in &run.arms {
        for trial in &arm.trials {
            store.record_eval_trial(&EvalTrialWrite {
                run_id: run.run_id.clone(),
                ended_at_ms: run.finished_at_ms,
                arm: EvalArmKey {
                    asked_effort: None,
                    arm: arm.arm.clone(),
                    harness: arm.harness,
                    model: arm.model.clone(),
                    asked_model: arm.asked_model.clone(),
                    harness_version: arm.harness_version.clone(),
                    suite_digest: arm.suite_digest.clone(),
                    delivered_digest: arm.delivered_digest.clone(),
                },
                trial: trial.clone(),
            })?;
        }
    }
    store.finish_eval_run(&EvalRunEnd {
        run_id: run.run_id.clone(),
        finished_at_ms: run.finished_at_ms,
        status: run.status,
    })?;
    Ok(())
}

#[derive(Default)]
struct UnreadableFolders(Vec<std::path::PathBuf>);

impl gpui::Global for UnreadableFolders {}

fn make_unreadable(folders: &[std::path::PathBuf], cx: &mut App) -> Result<(), HookError> {
    use std::os::unix::fs::PermissionsExt as _;
    for folder in folders {
        cx.default_global::<UnreadableFolders>()
            .0
            .push(folder.clone());
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o000))?;
    }
    Ok(())
}

fn restore_unreadable(cx: &mut App) {
    use std::os::unix::fs::PermissionsExt as _;
    let folders = std::mem::take(&mut cx.default_global::<UnreadableFolders>().0);
    for folder in folders {
        if let Err(error) =
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755))
        {
            tracing::warn!(%error, folder = %folder.display(), "an unreadable seed stayed locked");
        }
    }
}

struct InitialHarnessConfiguration {
    confirmed: bool,
    enabled: Vec<domain::harness::HarnessId>,
    saved: engine::harness_catalog::HarnessConfigurationSnapshot,
}

impl gpui::Global for InitialHarnessConfiguration {}

/// Puts the supervisor's harness configuration, and the saved Setup choice, back to what they
/// were before the first frame: both outlive a frame, and a frame that chooses harnesses
/// (`Seed::ClaudeCodeSessions`, Run setup again) must not leave a later first run with its
/// choices already made.
fn restore_harness_configuration(cx: &mut App) {
    let Some(handle) = cx
        .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .map(desktop_app::supervisor::ApplicationSupervisor::handle)
    else {
        return;
    };
    if !cx.has_global::<InitialHarnessConfiguration>() {
        let (confirmed, enabled) = {
            let configuration = cx
                .global::<desktop_app::supervisor::ApplicationSupervisor>()
                .harness_availability()
                .read(cx)
                .read_model();
            (
                configuration.confirmed,
                configuration
                    .harnesses
                    .iter()
                    .filter(|harness| harness.enabled)
                    .map(|harness| harness.harness)
                    .collect(),
            )
        };
        let saved = desktop_app::preference_writer::load_setup(cx)
            .0
            .harness_configuration()
            .snapshot();
        cx.set_global(InitialHarnessConfiguration {
            confirmed,
            enabled,
            saved,
        });
    }
    let initial = cx.global::<InitialHarnessConfiguration>();
    let (confirmed, enabled) = (initial.confirmed, initial.enabled.clone());
    let saved = initial.saved.clone();
    let _ = handle.configure_harnesses(cx, confirmed, enabled);
    // The saved Setup choice too: it applies to the desired preferences at once, and a frame
    // (Run setup again) that saved its own must not leave it for the next.
    let (current, _) = desktop_app::preference_writer::load_setup(cx);
    if current.harness_configuration().snapshot() != saved {
        desktop_app::preference_writer::change_setup(
            desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
                confirmed: saved.confirmed,
                enabled_mask: engine::harness_catalog::harnesses_to_mask(
                    saved.enabled_harnesses.iter().copied(),
                ),
            },
            cx,
        )
        .detach();
    }
}

fn set_automatic_source_checks(enabled: bool, cx: &App) {
    if let Some(supervisor) = cx.try_global::<desktop_app::supervisor::ApplicationSupervisor>() {
        supervisor.handle().set_automatic_source_checks(enabled, cx);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClaudeCodeFolder {
    Installed,
    Kept,
    /// Removed, so `seed_project`'s folder doesn't make Claude Code installed.
    Absent,
}

fn seed_claude_code(folder: ClaudeCodeFolder, cx: &App) -> Result<(), HookError> {
    if folder == ClaudeCodeFolder::Kept {
        return Ok(());
    }
    let home = confined_home("Claude Code", cx)?;
    let config = home.join(".claude");
    if folder == ClaudeCodeFolder::Installed {
        std::fs::create_dir_all(&config)?;
        return Ok(());
    }
    match std::fs::remove_dir_all(&config) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

const OTHER_HARNESS_FOLDERS: [&str; 5] =
    [".codex", ".cursor", ".config/opencode", ".dsh", ".pi/agent"];

fn seed_other_harnesses(installed: bool, cx: &App) -> Result<(), HookError> {
    let home = confined_home("AI harnesses", cx)?;
    for folder in OTHER_HARNESS_FOLDERS {
        let path = home.join(folder);
        if installed {
            std::fs::create_dir_all(&path)?;
        } else if let Err(error) = std::fs::remove_dir_all(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    Ok(())
}

/// The folders of Gemini CLI and GitHub Copilot, which [`Seed::MoreHarnesses`] makes so both
/// are detected, and of an app Kitling doesn't know, holding [`HERMES_SKILLS`].
const MORE_HARNESS_FOLDERS: [&str; 3] = [".gemini", ".copilot", ".hermes"];

const HERMES_SKILLS: [&str; 4] = ["deploy", "standup-notes", "review", "release-notes"];

const CRASHED_SESSION: &str = "5f0c1d2e-8a41-4c7e-9b3a-2d6f1e0a7c55";

/// Writes the logs a [`Seed::Help`] frame reads and sets its What's new version seen, crash
/// notice and release source; every other frame has no logs, no crash notice, the sandbox's
/// release source, and the version seen its preferences hold (none in a fresh home, so What's
/// new is only recorded).
fn seed_help(seed: &Seed, home: &Path, cx: &mut App) -> Result<(), HookError> {
    let help = match seed {
        Seed::Help(help) => Some(*help),
        _ => None,
    };
    if matches!(help, Some(HelpSeed::Logs | HelpSeed::CrashedLastTime)) {
        let logs = home.join("Library/Logs/Kitling");
        std::fs::create_dir_all(&logs)?;
        std::fs::write(logs.join("kitling.log"), help_log(home))?;
    }
    if help == Some(HelpSeed::UpdatedFromEarlier) {
        desktop_app::preference_writer::set_whats_new_seen("0.0.9", cx);
    } else {
        desktop_app::preference_writer::reload_whats_new_seen(cx);
    }
    let mut host = desktop_app::host::Host::get(cx);
    host.releases = if help == Some(HelpSeed::ReleaseFeedNotPublished) {
        Arc::new(|| Box::new(UnpublishedReleaseFeed))
    } else {
        desktop_app::host::Host::inert().releases
    };
    host.install(cx);
    desktop_app::help::CrashNotice::install(
        (help == Some(HelpSeed::CrashedLastTime)).then(|| desktop_app::help::UncleanExit {
            session_id: CRASHED_SESSION.to_owned(),
            panic: None,
        }),
        cx,
    );
    Ok(())
}

struct UnpublishedReleaseFeed;

impl gpui_updater::UpdateSource for UnpublishedReleaseFeed {
    fn fetch_latest(&self) -> gpui_updater::Result<gpui_updater::Release> {
        Err(gpui_updater::Error::Http(
            "GET https://api.github.com/repos/kitlinglabs/kitling/releases/latest -> 404"
                .to_owned(),
        ))
    }
}

fn help_log(home: &Path) -> String {
    let home = home.display();
    [
        format!(
            r#"{{"timestamp":"2026-11-30T09:12:03.120Z","level":"INFO","fields":{{"message":"Kitling logging initialized","session_id":"{CRASHED_SESSION}","process_id":4121,"version":"0.1.0"}},"target":"kitling::infrastructure::logging"}}"#
        ),
        r#"{"timestamp":"2026-11-30T09:12:04.002Z","level":"INFO","fields":{"message":"Harness registry loaded","custom":0},"target":"kitling::infrastructure::harness_specs"}"#.to_owned(),
        format!(
            r#"{{"timestamp":"2026-11-30T09:14:41.530Z","level":"WARN","fields":{{"message":"failed to read a harness folder","error":"permission denied","path":"{home}/.codex/skills","token":"ghp_0123456789abcdefABCDEF0123456789"}},"target":"harnesses::inventory"}}"#
        ),
        r#"{"timestamp":"2026-11-30T09:15:02.871Z","level":"ERROR","fields":{"message":"Rust panic observed","location":"crates/runtime/src/library.rs:412:9"},"target":"kitling::infrastructure::logging"}"#.to_owned(),
        r#"{"timestamp":"2026-11-30T10:01:00.000Z","level":"INFO","fields":{"message":"Kitling logging initialized","session_id":"9b7e4c10-2f3d-4e5a-8c6b-1a0d9f8e7b62","process_id":5230,"version":"0.1.0"},"target":"kitling::infrastructure::logging"}"#.to_owned(),
        r#"{"timestamp":"2026-11-30T10:01:01.410Z","level":"INFO","fields":{"message":"Library opened","resources":11},"target":"runtime::library"}"#.to_owned(),
        String::new(),
    ]
    .join("\n")
}

/// Cursor's marketplace plugin `pstack`, downloaded into Cursor's cache, holding a skill named
/// like the fixture's `Code Review`; every other frame starts without Cursor's plugins.
fn seed_cursor_marketplace_plugin(seed: &Seed, home: &Path) -> Result<(), HookError> {
    let plugins = home.join(".cursor/plugins");
    if let Err(error) = std::fs::remove_dir_all(&plugins)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    if *seed != Seed::CursorMarketplacePlugin {
        return Ok(());
    }
    write_files(
        &plugins.join("cache/cursor-public/pstack/397c8660"),
        &[
            (".cache-complete", ""),
            (
                ".cursor-plugin/plugin.json",
                r#"{"name": "pstack", "skills": "./skills/"}"#,
            ),
            (
                "skills/code-review/SKILL.md",
                "---\nname: code-review\ndescription: Review a branch the pstack way\n---\n\n# Review\n",
            ),
        ],
    )
}

/// Pi's settings with two packages it installed; every other frame starts without them.
fn seed_pi_packages(seed: &Seed, home: &Path) -> Result<(), HookError> {
    let settings = home.join(".pi/agent/settings.json");
    if let Err(error) = std::fs::remove_file(&settings)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    if *seed != Seed::PiPackages {
        return Ok(());
    }
    write_files(
        &home.join(".pi/agent"),
        &[(
            "settings.json",
            r#"{"packages": ["git:github.com/acme/pi-skills", "npm:@acme/pi-tools"]}"#,
        )],
    )
}

fn seed_more_harnesses(seed: &Seed, home: &Path, cx: &mut App) -> Result<(), HookError> {
    let specs = home.join("Library/Application Support/Kitling/harnesses");
    let mut host = desktop_app::host::Host::get(cx);
    host.harness_specs = Some(specs.clone());
    host.install(cx);
    let wanted = matches!(
        seed,
        Seed::MoreHarnesses | Seed::SharedCodexFolder | Seed::CustomHarness
    );
    for folder in MORE_HARNESS_FOLDERS
        .iter()
        .map(|folder| home.join(folder))
        .chain([specs.clone()])
    {
        if let Err(error) = std::fs::remove_dir_all(&folder)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
    }
    if !wanted {
        return Ok(());
    }
    for folder in &MORE_HARNESS_FOLDERS[..2] {
        std::fs::create_dir_all(home.join(folder))?;
    }
    for skill in HERMES_SKILLS {
        let folder = home.join(".hermes/skills").join(skill);
        std::fs::create_dir_all(&folder)?;
        std::fs::write(
            folder.join("SKILL.md"),
            format!("---\nname: {skill}\ndescription: A skill Hermes reads.\n---\n\n# {skill}\n"),
        )?;
    }
    if *seed == Seed::CustomHarness {
        let draft = runtime::custom_harness::HarnessDraft {
            name: "Hermes".to_owned(),
            skills_folder: "~/.hermes/skills".to_owned(),
            project_folder: ".hermes/skills".to_owned(),
        };
        runtime::custom_harness::save(&specs, home, &draft, None, &[])
            .map_err(|error| format!("couldn't save the seeded Hermes spec: {error}"))?;
    }
    Ok(())
}

/// The home the sandboxed supervisor reads, refused unless it is the sandbox's or a temporary
/// one: seeding `what` there must never touch the real user's folders.
fn confined_home(what: &str, cx: &App) -> Result<std::path::PathBuf, HookError> {
    let home = cx
        .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .and_then(|supervisor| supervisor.handle().harness_home())
        .ok_or("the sandboxed supervisor reads no home")?;
    let sandbox = std::env::var_os("KITLING_VERIFY_SANDBOX").map(std::path::PathBuf::from);
    let confined = sandbox.is_some_and(|sandbox| home.starts_with(sandbox))
        || home.starts_with(std::env::temp_dir());
    if !confined {
        return Err(format!(
            "refusing to seed {what} in {}: it is neither the sandbox's nor a temporary home",
            home.display()
        )
        .into());
    }
    Ok(home)
}

/// Whether the preference files this process resolves from its `HOME` (the
/// `runtime::preferences::save_*` functions without a home) lie under the frame's `home`: under
/// the runner the sandbox's `HOME` is the frame's; under `cargo test` it is the real user's,
/// which a seed must never write. A seed writes those files only when this holds, and otherwise
/// writes under `home` itself (`runtime::preferences::*_in`).
pub(crate) fn process_preferences_in(home: &Path) -> bool {
    runtime::preferences::support_directory().is_some_and(|support| support.starts_with(home))
}

fn seed_claude_code_skills(cx: &App) -> Result<(), HookError> {
    let home = cx
        .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .and_then(|supervisor| supervisor.handle().harness_home())
        .ok_or("the sandboxed supervisor reads no home")?;
    let skills = home.join(".claude/skills");
    let deploy = skills.join("deploy");
    std::fs::create_dir_all(deploy.join("scripts"))?;
    std::fs::write(deploy.join("SKILL.md"), SEEDED_SKILL)?;
    std::fs::write(deploy.join("scripts/run.sh"), "#!/bin/sh\necho deploy\n")?;
    let standup = skills.join("standup-notes");
    std::fs::create_dir_all(&standup)?;
    std::fs::write(
        standup.join("SKILL.md"),
        "---\nname: standup-notes\ndescription: Write today's standup from yesterday's commits\n---\n\n# Standup notes\n",
    )?;
    Ok(())
}

const RELEASE_TOOLS_COMMIT: &str = "f8c5e7a1dcb71b10cb74586224b5401f3de5db28";

fn write_files(folder: &Path, files: &[(&str, &str)]) -> Result<(), HookError> {
    for (path, text) in files {
        let path = folder.join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, text)?;
    }
    Ok(())
}

/// Two plugins Claude Code installed and enabled, in the `~/.claude` that [`seed_claude_code`]
/// made, as `claude plugin install` records them:
///
/// - `release-tools` from the `acme` marketplace (`github.com/acme/plugins`), with Claude Code's
///   clone of the marketplace and the commit it installed: Kitling brings it in. It holds the
///   skill `changelog`, a `Code Review` of its own (the fixture's stays the person's), hooks,
///   and an MCP server.
/// - `scratchpad` from `my-tools`, a marketplace in a folder: it stays in Claude Code.
fn seed_claude_code_plugins(cx: &App) -> Result<(), HookError> {
    let home = cx
        .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .and_then(|supervisor| supervisor.handle().harness_home())
        .ok_or("the sandboxed supervisor reads no home")?;
    let config = home.join(".claude");
    let plugins = config.join("plugins");
    let release_tools = plugins.join("cache/acme/release-tools/f8c5e7a");
    write_files(
        &release_tools,
        &[
            (
                ".claude-plugin/plugin.json",
                r#"{"name": "release-tools", "hooks": "./hooks/hooks.json"}"#,
            ),
            ("hooks/hooks.json", r#"{"hooks": {}}"#),
            (".mcp.json", r#"{"mcpServers": {}}"#),
            (
                "skills/changelog/SKILL.md",
                "---\nname: changelog\ndescription: Write the changelog for a release\n---\n\n# Changelog\n",
            ),
            (
                "skills/code-review/SKILL.md",
                "---\nname: Code Review\ndescription: Review a pull request\n---\n\n# Review\n\nRead the diff.\n",
            ),
        ],
    )?;
    let clone = plugins.join("marketplaces/acme");
    write_files(
        &clone,
        &[(
            ".claude-plugin/marketplace.json",
            r#"{"name": "acme", "plugins": [{"name": "release-tools", "source": "./plugins/release-tools"}]}"#,
        )],
    )?;
    let scratchpad = plugins.join("cache/my-tools/scratchpad/0.1.0");
    write_files(
        &scratchpad,
        &[
            (".claude-plugin/plugin.json", r#"{"name": "scratchpad"}"#),
            (
                "skills/scratch/SKILL.md",
                "---\nname: scratch\ndescription: Keep notes while you work\n---\n\n# Scratch\n",
            ),
        ],
    )?;
    std::fs::write(
        plugins.join("installed_plugins.json"),
        serde_json::json!({
            "version": 2,
            "plugins": {
                "release-tools@acme": [{
                    "scope": "user",
                    "installPath": release_tools,
                    "version": "f8c5e7a",
                    "gitCommitSha": RELEASE_TOOLS_COMMIT,
                }],
                "scratchpad@my-tools": [{ "scope": "user", "installPath": scratchpad }],
            }
        })
        .to_string(),
    )?;
    std::fs::write(
        plugins.join("known_marketplaces.json"),
        serde_json::json!({
            "acme": {
                "source": { "source": "github", "repo": "acme/plugins" },
                "installLocation": clone,
            },
            "my-tools": {
                "source": { "source": "directory", "path": home.join("my-tools") },
            },
        })
        .to_string(),
    )?;
    std::fs::write(
        config.join("settings.json"),
        serde_json::json!({
            "enabledPlugins": { "release-tools@acme": true, "scratchpad@my-tools": true }
        })
        .to_string(),
    )?;
    Ok(())
}

/// Brings `release-tools` into the Library `library` as the app does (an observation, then one
/// adoption run) before the window opens, so the frame never waits on the run; with
/// `turn_off`, then turns it off in Claude Code's settings, which the frame's own observation
/// finds.
fn bring_in_plugins(library: &Path, turn_off: bool, cx: &App) -> Result<(), HookError> {
    use domain::harness::HarnessId;
    use engine::commands::{CommandResult, LibraryCommand};
    let home = cx
        .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .and_then(|supervisor| supervisor.handle().harness_home())
        .ok_or("the sandboxed supervisor reads no home")?;
    let coordinator = engine::coordinator::LibraryCoordinator::new(
        engine::ids::LibraryId::from_u128(1),
        library_backend::SqliteLibraryBackend::with_harness_configuration(
            library,
            harnesses::inventory::HarnessEnvironment::for_home(&home),
            harnesses::configuration::HarnessConfiguration::new(true, [HarnessId::ClaudeCode]),
        ),
        engine::config::CoordinatorConfig::default(),
    );
    coordinator.execute(LibraryCommand::ObservePlugins {
        generation: coordinator.current_generation()?,
    })?;
    let CommandResult::PluginsAdopted { pass } =
        coordinator.execute(LibraryCommand::AdoptHarnessPlugins {
            generation: coordinator.current_generation()?,
            update: true,
        })?
    else {
        return Err("the adoption run did not complete".into());
    };
    if pass.adopted != 1 {
        return Err(format!("{} plugins were brought in, not 1", pass.adopted).into());
    }
    drop(coordinator);
    if turn_off {
        std::fs::write(
            home.join(".claude/settings.json"),
            serde_json::json!({
                "enabledPlugins": { "release-tools@acme": false, "scratchpad@my-tools": true }
            })
            .to_string(),
        )?;
    }
    Ok(())
}

fn seed_claude_code_sessions(count: u32, cx: &App) -> Result<(), HookError> {
    let home = cx
        .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .and_then(|supervisor| supervisor.handle().harness_home())
        .ok_or("the sandboxed supervisor reads no home")?;
    let folder = home.join(".claude/projects/-kitling-verify-usage");
    std::fs::create_dir_all(&folder)?;
    let listing = |session: u32, day: u32| {
        serde_json::json!({
            "type": "attachment",
            "uuid": format!("listing-{session}"),
            "timestamp": format!("2026-01-0{day}T10:00:00Z"),
            "attachment": {
                "type": "skill_listing",
                "isInitial": true,
                "names": [
                    "kitling:api-design", "kitling:code-review", "kitling:commit-message",
                    "kitling:release-notes", "kitling:sql-review", "kitling:test-plan"
                ],
            }
        })
    };
    let used = |day: u32, skill: &str| {
        serde_json::json!({
            "type": "assistant",
            "uuid": format!("use-{day}-{skill}"),
            "timestamp": format!("2026-01-0{day}T10:05:00Z"),
            "message": {"content": [{
                "type": "tool_use",
                "id": format!("toolu-{day}-{skill}"),
                "name": "Skill",
                "input": {"skill": format!("kitling:{skill}")}
            }]}
        })
    };
    for session in 1..=count {
        let (day, skills) = match session {
            1 => (1, vec!["code-review"]),
            2 => (2, vec!["code-review", "sql-review"]),
            _ => (3, vec![]),
        };
        let lines = std::iter::once(listing(session, day))
            .chain(skills.into_iter().map(|skill| used(day, skill)))
            .fold(String::new(), |mut lines, line| {
                lines.push_str(&line.to_string());
                lines.push('\n');
                lines
            });
        std::fs::write(folder.join(format!("session-{session}.jsonl")), lines)?;
    }
    Ok(())
}

const SEEDED_SESSION_FOLDER: &str = "-kitling-verify-comfy-app";

/// Whether the agent history `Seed::SuggestedProjects` needs is there: a Claude Code session
/// run in `comfy-app`, a folder in the home the sandboxed supervisor reads, so the sidebar
/// suggests it. Every other frame's home, pristine, has no session.
///
/// The home is the supervisor's own (`install_sandboxed`'s): the sandbox's `HOME` under the
/// runner, a temporary folder under `cargo test`. Anything else is refused, so a seed never
/// writes a real user's home.
fn seed_agent_history(wanted: bool, cx: &App) -> Result<(), HookError> {
    let home = confined_home("agent history", cx)?;
    // Under the runner every frame starts with no folder dismissed; the preferences live in the
    // sandbox there. Unit tests read inert preferences, and the process's support folder is the
    // real user's, which a seed never writes.
    if process_preferences_in(&home) {
        runtime::preferences::save_dismissed_project_suggestions(&[])?;
    }
    if !wanted {
        return Ok(());
    }
    let sessions = home.join(".claude/projects").join(SEEDED_SESSION_FOLDER);
    let folder = home.join("comfy-app");
    std::fs::create_dir_all(&folder)?;
    // A repository of its own, as a project is: the runner's sandbox lies inside another
    // repository, which the suggestion would otherwise resolve to.
    let initialized = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(&folder)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if !initialized.success() {
        return Err(format!("git init failed in the seeded project: {initialized}").into());
    }
    std::fs::create_dir_all(&sessions)?;
    let record = serde_json::json!({
        "type": "user",
        "cwd": folder,
        "sessionId": "seeded",
    });
    std::fs::write(sessions.join("seeded.jsonl"), format!("{record}\n"))?;
    Ok(())
}

const SEEDED_SKILL: &str =
    "---\nname: deploy\ndescription: Deploy the app to staging\n---\n\n# Deploy\n";

fn seed_broken_link(home: &Path) -> Result<(), HookError> {
    let skills = home.join(".pi/agent/skills");
    std::fs::create_dir_all(&skills)?;
    let link = skills.join("old-notes");
    std::os::unix::fs::symlink(skills.join("gone/old-notes"), link)?;
    Ok(())
}

fn seed_numbered_copies(library: &Path, home: &Path) -> Result<(), HookError> {
    for folder in ["impact", "impact-2", "impact-3"] {
        let copy = home.join(".codex/skills").join(folder);
        std::fs::create_dir_all(&copy)?;
        std::fs::write(
            copy.join("SKILL.md"),
            "---\nname: impact\ndescription: Review a change's impact\n---\n\n# Impact\n",
        )?;
    }
    adopt_harness_folders(library, home, [domain::harness::HarnessId::Codex])
}

fn seed_name_in_use(library: &Path, home: &Path) -> Result<(), HookError> {
    use domain::resource::ResourceKind;
    use engine::commands::{CommandResult, LibraryCommand};
    storage::authoring::ResourceAuthoring::default().create_resource(
        library,
        domain::inputs::CreateResourceInput {
            name: "fix-lint".to_owned(),
            description: "Fix the lint findings in a change.".to_owned(),
            kind: ResourceKind::Skill,
            content: "# Fix lint\n\nRun the linter and fix what it reports.\n".to_owned(),
            tags: Vec::new(),
            invocation_policy: domain::resource::InvocationPolicy::default(),
        },
    )?;
    let skill_id = storage::library_store::LibraryStore::open(library)?
        .authoritative_snapshot()?
        .resources
        .into_iter()
        .find(|resource| resource.kind == ResourceKind::Skill && resource.name == "fix-lint")
        .ok_or("the Fix Lint skill was not created")?
        .id
        .clone();
    let host = runtime::harness_host::HarnessHost::at_home(
        home,
        true,
        [domain::harness::HarnessId::ClaudeCode],
    );
    let runtime = host.open_library(engine::ids::LibraryLocation {
        id: engine::ids::LibraryId::from_u128(1),
        root: library.to_path_buf(),
    })?;
    let generation = || runtime.coordinator().current_generation();
    runtime.execute(LibraryCommand::ObservePlugins {
        generation: generation()?,
    })?;
    let CommandResult::Resource { detail, .. } = runtime.execute(LibraryCommand::ReadResource {
        generation: generation()?,
        resource_id: skill_id.clone(),
    })?
    else {
        return Err("reading the Fix Lint skill returned another result".into());
    };
    let claude = detail
        .targets
        .iter()
        .find(|target| {
            target.harness == domain::harness::HarnessId::ClaudeCode
                && target.scope == domain::resource::Scope::User
        })
        .ok_or("Claude Code is not a Target")?;
    let CommandResult::TargetInstallPlan { plan, .. } =
        runtime.execute(LibraryCommand::PrepareInstallPlan {
            generation: generation()?,
            resource_id: skill_id,
            target_id: claude.id.to_string(),
            expected_target_root: claude
                .install_root(ResourceKind::Skill)
                .to_string_lossy()
                .into_owned(),
            precondition: detail.precondition(),
            targets: None,
        })?
    else {
        return Err("planning the Fix Lint skill returned another result".into());
    };
    runtime.execute(LibraryCommand::Mutate {
        generation: generation()?,
        mutation: engine::mutations::LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
        },
    })?;
    Ok(())
}

fn seed_permissions_unreadable(library: &Path) -> Result<(), HookError> {
    use domain::trust::{ApprovalKind, FileApproval};
    use domain::upstream::{CommitId, UpstreamName, UpstreamPin, UpstreamSourceKind};
    use storage::authoring::AdoptedResourceFile;
    use storage::authoring::folder_import::ImportedFolder;
    use storage::authoring::upstream::{
        MemberResource, UpstreamInstallInput, UpstreamInstallMember,
    };

    let content = "---\ndescription: Generate AI daily/weekly news report from Reddit communities\n\
                   allowed-tools: [Bash, Read\n---\n\n# AI Daily\n\n\
                   Summarize the latest AI news threads from the requested timeframe.\n";
    let files = vec![AdoptedResourceFile {
        relative_path: "ai-daily.md".to_owned(),
        content: content.as_bytes().to_vec(),
        executable: false,
        media_type: "text/markdown".to_owned(),
    }];
    let digest = bundle_digest(&files);
    let declined = vec![FileApproval {
        path: "ai-daily.md".to_owned(),
        digest: domain::digest::sha256_hex(content.as_bytes()),
        kind: ApprovalKind::Permissions,
    }];
    storage::authoring::ResourceAuthoring::default().install_from_upstream(
        library,
        UpstreamInstallInput {
            source_id: domain::identifiers::UpstreamSourceId::try_new("source-ai-daily")?,
            kind: UpstreamSourceKind::KitlingCatalog {
                entry: UpstreamName::parse("ai-daily")?,
            },
            pin: UpstreamPin {
                commit: CommitId::parse(&"1".repeat(40))?,
                upstream_digest: digest.clone(),
            },
            members: vec![UpstreamInstallMember {
                upstream_path: None,
                folder: ImportedFolder {
                    name: "ai-daily".to_owned(),
                    description: "Generate AI daily/weekly news report from Reddit communities"
                        .to_owned(),
                    kind: domain::resource::ResourceKind::Command,
                    invocation_policy: domain::resource::InvocationPolicy::default(),
                    format: domain::resource::RepresentationFormat::ClaudeCommandMarkdown,
                    entrypoint_path: "ai-daily.md".to_owned(),
                    files,
                    folder_name: "ai-daily".to_owned(),
                },
                expected_digest: digest,
                allowed: Vec::new(),
                declined,
                excluded_targets: Vec::new(),
                becomes: MemberResource::New,
            }],
            request_id: None,
            approved_at_ms: 0,
            project_id: None,
        },
    )?;
    Ok(())
}

fn adopt_harness_folders<const N: usize>(
    library: &Path,
    home: &Path,
    harnesses: [domain::harness::HarnessId; N],
) -> Result<(), HookError> {
    use engine::commands::{CommandResult, LibraryCommand};
    let host = runtime::harness_host::HarnessHost::at_home(home, true, harnesses);
    let runtime = host.open_library(engine::ids::LibraryLocation {
        id: engine::ids::LibraryId::from_u128(1),
        root: library.to_path_buf(),
    })?;
    let CommandResult::SourceRefresh { result, .. } =
        runtime.execute(LibraryCommand::ObserveSources {
            generation: runtime.coordinator().current_generation()?,
            request: engine::library_runtime::SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("observing the harness folders returned another result".into());
    };
    let candidates = result
        .candidates
        .into_iter()
        .map(|candidate| candidate.candidate)
        .collect::<Vec<_>>();
    runtime.execute(LibraryCommand::Mutate {
        generation: runtime.coordinator().current_generation()?,
        mutation: engine::mutations::LibraryMutation::AdoptNativeResources {
            candidates: candidates.into_boxed_slice(),
        },
    })?;
    Ok(())
}

fn seed_project(library: &Path, home: &Path) -> Result<std::path::PathBuf, HookError> {
    use engine::commands::{CommandResult, LibraryCommand};
    use engine::mutations::LibraryMutation;
    let skill = home.join("comfy-app/.claude/skills/deploy");
    std::fs::create_dir_all(skill.join("scripts"))?;
    std::fs::create_dir_all(home.join(".claude"))?;
    std::fs::write(skill.join("SKILL.md"), SEEDED_SKILL)?;
    let script = skill.join("scripts/run.sh");
    std::fs::write(&script, "#!/bin/sh\necho deploy\n")?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    }
    let host = runtime::harness_host::HarnessHost::at_home(
        home,
        true,
        domain::harness::HarnessId::BUILT_IN,
    );
    let runtime = host.open_library(engine::ids::LibraryLocation {
        id: engine::ids::LibraryId::from_u128(1),
        root: library.to_path_buf(),
    })?;
    let mutate = |mutation| -> Result<CommandResult, HookError> {
        let generation = runtime.coordinator().current_generation()?;
        Ok(runtime.execute(LibraryCommand::Mutate {
            generation,
            mutation,
        })?)
    };
    mutate(LibraryMutation::AddProject {
        input: domain::inputs::AddProjectInput {
            name: "comfy-app".into(),
            path: home.join("comfy-app").display().to_string(),
        },
    })?;
    let CommandResult::SourceRefresh { result, .. } =
        runtime.execute(LibraryCommand::ObserveSources {
            generation: runtime.coordinator().current_generation()?,
            request: engine::library_runtime::SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("observing the project's sources returned another result".into());
    };
    let candidates = result
        .candidates
        .into_iter()
        .map(|candidate| candidate.candidate)
        .collect::<Vec<_>>();
    mutate(LibraryMutation::AdoptNativeResources {
        candidates: candidates.into_boxed_slice(),
    })?;
    Ok(home.join("comfy-app"))
}

fn commit_then_change(project: &Path) -> Result<(), HookError> {
    let git = |args: &[&str]| -> Result<(), HookError> {
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=Kitling Verify",
                "-c",
                "user.email=verify@example.invalid",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .current_dir(project)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("git {args:?} failed in the seeded project: {status}").into())
        }
    };
    git(&["init", "--quiet"])?;
    git(&["add", "."])?;
    git(&["commit", "--quiet", "-m", "Add deploy skill"])?;
    std::fs::write(
        project.join(".claude/skills/deploy/SKILL.md"),
        SEEDED_SKILL.replace("# Deploy", "# Deploy to staging and production"),
    )?;
    Ok(())
}

fn seeded_project_id(library: &Path) -> Option<String> {
    storage::library_store::LibraryStore::open(library)
        .and_then(|mut store| store.authoritative_snapshot())
        .ok()?
        .projects
        .into_iter()
        .next()
        .map(|project| project.id)
}

fn path_variables() -> BTreeSet<String> {
    let mut names: BTreeSet<String> = KITLING_PATH_VARIABLES
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    for spec in harnesses::spec::registry::HarnessRegistry::current().specs() {
        for root in spec.roots.values() {
            names.extend(root.env.iter().cloned());
            names.extend(root.default.iter().filter_map(|candidate| {
                let variable = candidate.strip_prefix('$')?;
                Some(variable.split('/').next().unwrap_or(variable).to_owned())
            }));
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn the_variables_kitling_and_every_harness_read_are_checked() {
        let names = path_variables();
        for name in [
            "KITLING_HARNESS_HOME",
            "KITLING_SOCKET",
            "KITLING_LOG_DIR",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            // Harness spec root overrides.
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "OPENCODE_CONFIG_DIR",
            "DSH_HOME",
            "DSH_AGENTS_HOME",
            "PI_CODING_AGENT_DIR",
        ] {
            assert!(names.contains(name), "{name} is not checked: {names:?}");
        }
    }

    #[test]
    fn usage_errors_exit_with_the_usage_code_before_touching_the_platform() {
        let main = |args: &[&str]| {
            gpui_verify::runner::main::<KitlingVerify>(args.iter().map(OsString::from))
        };
        assert_eq!(main(&["--frobnicate"]), gpui_verify::report::EXIT_USAGE);
        // A run outside any sandbox is refused before a window could open.
        assert_eq!(
            main(&["--sandbox", "/", "--data-dir", "/", "--out", "/"]),
            gpui_verify::report::EXIT_USAGE
        );
    }
}

#[path = "verify_app_source_update.rs"]
mod source_update;

#[path = "verify_app_harness_edit.rs"]
mod harness_edit;

#[path = "verify_app_marketplace.rs"]
mod marketplace;

#[path = "verify_app_library_copy.rs"]
mod library_copy;

#[cfg(test)]
#[path = "verify_app_tests.rs"]
mod registry_tests;
