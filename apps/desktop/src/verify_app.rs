//! Kitling as a `gpui_verify` app: the sandbox policy, the one-time setup, and how a frame
//! mounts the shell (docs/agent-verification.md).

use desktop_app::verify_faults::ReadFault;
use desktop_features::features::library_unavailable::ShownLibraryFolder;
use desktop_features::shell::desktop_shell::KitlingDesktop;
use desktop_features::verify::mount::{self, MountLibrary, MountPlan};
use desktop_features::verify::registry;
use desktop_features::verify::scenario::{LIBRARY_FIXTURE, ScenarioRoute, Seed, theme_preference};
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
        if frame.scenario.seed == Seed::DamagedLibrary {
            damage_library(frame.data_dir)?;
        }
        restore_harness_configuration(cx);
        set_automatic_source_checks(false, cx);
        let project_agents = match frame.scenario.seed {
            Seed::Project { agents } => Some(agents),
            _ => None,
        };
        seed_claude_code(
            project_agents.is_some() || frame.scenario.seed == Seed::ClaudeCodeInstalled,
            cx,
        )?;
        if let Some(agents) = project_agents {
            let project = seed_project(frame.data_dir, &home, agents)?;
            cx.set_global(SeededProject(project));
        }
        seed_app_state(frame, cx)
    }

    fn mount(
        frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
        window: &mut Window,
        cx: &mut App,
    ) -> Mounted<Root, Entity<KitlingDesktop>> {
        // `before_window` already rejected an unknown fixture; an unbacked shell stands in.
        let mut plan = plan(frame).unwrap_or_else(|_| MountPlan {
            route: frame.scenario.route.route(),
            library: MountLibrary::Unbacked { resources: 0 },
            theme: theme_preference(frame.appearance),
            faults: frame.scenario.faults.clone(),
            picks: false,
            project: None,
        });
        if matches!(frame.scenario.seed, Seed::Project { .. }) {
            plan.project = cx
                .try_global::<SeededProject>()
                .map(|project| project.0.clone());
        }
        let (root, shell, shown) = mount::app_root(&plan, window, cx);
        Mounted {
            root,
            state: shell,
            seeded: shown.map_err(Into::into),
        }
    }

    fn unmount(shell: Entity<KitlingDesktop>, cx: &mut App) {
        mount::release_library(&shell, cx);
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
    set_automatic_source_checks(false, cx);
    seed_app_state(frame, cx)
}

fn seed_app_state(
    frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
    cx: &mut App,
) -> Result<(), HookError> {
    desktop_app::preference_writer::reload_dismissed_project_suggestions(cx);
    desktop_app::preference_writer::reload_agent_access(cx);
    desktop_app::preference_writer::reload_whats_new_seen(cx);
    desktop_app::help::CrashNotice::install(None, cx);
    mount::install_eval_harnesses(cx);
    mount::seed_eval_setup(frame.scenario.seed.eval_setup(), cx)?;
    let plan = plan(frame)?;
    // Saved as the sandbox's theme preference (under its HOME), so the shell keeps it when
    // the window reports the system appearance; the app's own preference path applies it.
    desktop_app::preference_writer::set_theme(plan.theme, cx);
    Ok(())
}

/// Replaces the Library's database and its write-ahead log with bytes that are not a database,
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

fn plan(
    frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
) -> Result<MountPlan, UnknownFixture> {
    let library = match &frame.scenario.seed {
        Seed::EmptyLibrary => MountLibrary::Unbacked { resources: 0 },
        Seed::Resources { count } => MountLibrary::Unbacked { resources: *count },
        Seed::Fixture(name) if name == LIBRARY_FIXTURE => {
            MountLibrary::Opened(frame.data_dir.to_path_buf())
        }
        Seed::DamagedLibrary
        | Seed::EvalsNotSetUp
        | Seed::ClaudeCodeInstalled
        | Seed::Project { .. }
        | Seed::LibraryCopy => MountLibrary::Opened(frame.data_dir.to_path_buf()),
        Seed::Fixture(name) => return Err(UnknownFixture(name.clone())),
    };
    Ok(MountPlan {
        route: frame.scenario.route.route(),
        library,
        theme: theme_preference(frame.appearance),
        faults: frame.scenario.faults.clone(),
        picks: false,
        project: None,
    })
}

struct InitialHarnessConfiguration {
    confirmed: bool,
    enabled: Vec<domain::harness::HarnessId>,
    saved: engine::harness_catalog::HarnessConfigurationSnapshot,
}

impl gpui::Global for InitialHarnessConfiguration {}

/// Puts the supervisor's harness configuration, and the saved Setup choice, back to what they
/// were before the first frame: both outlive a frame, so a frame that saves choices never leaks
/// them into a later first run.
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

fn seed_harness_command(home: &Path, command: &str, installed: bool) -> Result<(), HookError> {
    let bin = home.join(".local/bin").join(command);
    if installed {
        if let Some(parent) = bin.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&bin, "#!/bin/sh\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
        }
        return Ok(());
    }
    match std::fs::remove_file(&bin) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

fn seed_claude_code(installed: bool, cx: &App) -> Result<(), HookError> {
    let home = confined_home("Claude Code", cx)?;
    let config = home.join(".claude");
    if installed {
        std::fs::create_dir_all(&config)?;
        seed_harness_command(&home, "claude", true)?;
        return Ok(());
    }
    seed_harness_command(&home, "claude", false)?;
    match std::fs::remove_dir_all(&config) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// The Project [`seed_project`] added for the frame being mounted.
struct SeededProject(String);

impl gpui::Global for SeededProject {}

/// Adds a Project with two skills and `agents` agents to the Library in `library`, as adding its
/// folder and checking its files would. Returns its id. `home` is confined to the sandbox.
fn seed_project(library: &Path, home: &Path, agents: usize) -> Result<String, HookError> {
    use engine::commands::{CommandResult, LibraryCommand};
    use engine::mutations::{LibraryMutation, MutationOutcome};
    let folder = home.join("git/storefront");
    match std::fs::remove_dir_all(&folder) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    for (name, description) in [
        (
            "checkout-flow",
            "Change the checkout without breaking payments.",
        ),
        (
            "storefront-theme",
            "Follow the storefront's colors, type and spacing.",
        ),
    ] {
        let skill = folder.join(".claude/skills").join(name);
        std::fs::create_dir_all(&skill)?;
        std::fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n"),
        )?;
    }
    std::fs::create_dir_all(folder.join(".claude/agents"))?;
    for index in 1..=agents {
        std::fs::write(
            folder.join(format!(".claude/agents/release-checker-{index}.md")),
            format!(
                "---\nname: release-checker-{index}\ndescription: Checks a release before it ships.\n---\n\nCheck the release.\n"
            ),
        )?;
    }
    let coordinator = engine::coordinator::LibraryCoordinator::new(
        engine::ids::LibraryId::from_u128(1),
        library_backend::SqliteLibraryBackend::new(
            library,
            harnesses::inventory::HarnessEnvironment::for_home(home),
        ),
        engine::config::CoordinatorConfig::default(),
    );
    let CommandResult::Mutation {
        outcome: MutationOutcome::Project { project_id, .. },
        ..
    } = coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AddProject {
            input: domain::inputs::AddProjectInput {
                name: "storefront".into(),
                path: folder.display().to_string(),
            },
        },
    })?
    else {
        return Err("the project was not added".into());
    };
    let CommandResult::SourceRefresh { result, .. } =
        coordinator.execute(LibraryCommand::ObserveSources {
            generation: coordinator.current_generation()?,
            request: engine::library_runtime::SourceRefreshRequest::full_scan(),
        })?
    else {
        return Err("the project's files were not read".into());
    };
    let candidates = result
        .candidates
        .into_iter()
        .map(|candidate| candidate.candidate)
        .collect::<Box<[_]>>();
    coordinator.execute(LibraryCommand::Mutate {
        generation: coordinator.current_generation()?,
        mutation: LibraryMutation::AdoptNativeResources { candidates },
    })?;
    Ok(project_id)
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

#[path = "verify_app_library_copy.rs"]
mod library_copy;

#[cfg(test)]
#[path = "verify_app_tests.rs"]
mod registry_tests;
