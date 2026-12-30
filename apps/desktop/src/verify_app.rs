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
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
#[error("unknown fixture {0:?}; the only fixture is {LIBRARY_FIXTURE:?}")]
struct UnknownFixture(String);

/// Every port inert or confined to `home`. Unit tests run under the real user's `HOME`, so their
/// preferences stay inert.
pub(crate) fn sandbox_host(home: &Path) -> desktop_app::host::Host {
    let preferences: Arc<dyn desktop_app::preferences::PreferenceStore> = if cfg!(test) {
        Arc::new(desktop_app::preferences::InertPreferences)
    } else {
        Arc::new(crate::infrastructure::preference_files::PreferenceFiles)
    };
    desktop_app::host::Host {
        agent_setup: Arc::new(
            crate::infrastructure::agent_connections::AgentConnections::sandboxed(home),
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
            path_variables: seeds::path_variables(),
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
        // The sandbox's path names the checkout and the run's time, so shots show a fixed one.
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
            seeds::damage_library(frame.data_dir)?;
        }
        restore_harness_configuration(cx);
        set_automatic_source_checks(false, cx);
        let project_agents = match frame.scenario.seed {
            Seed::Project { agents } => Some(agents),
            _ => None,
        };
        seed_claude_code(
            project_agents.is_some()
                || matches!(
                    frame.scenario.seed,
                    Seed::ClaudeCodeInstalled
                        | Seed::SameNameInTwoHarnesses
                        | Seed::OtherVersionInCodex
                        | Seed::ClaudeCodeChosen
                        | Seed::ClaudeCodeFound
                        | Seed::SetupLeftOnSources
                        | Seed::DeliveringEmptyLibrary
                        | Seed::EvalsNotSetUp
                ),
            cx,
        )?;
        let codex_skills = match frame.scenario.seed {
            Seed::SameNameInTwoHarnesses => Some(".agents/skills"),
            Seed::OtherVersionInCodex => Some(".codex/skills"),
            _ => None,
        };
        seed_same_name(codex_skills, cx)?;
        if frame.scenario.seed == Seed::OtherVersionInCodex {
            std::fs::write(home.join(".claude/CLAUDE.md"), "Prefer small commits.\n")?;
        }
        // A confirmed Setup offered every harness it found, so no frame shows the new-harness
        // toast but the one that asks for it.
        let every_harness =
            engine::harness_catalog::harnesses_to_mask(domain::harness::HarnessId::BUILT_IN);
        match frame.scenario.seed {
            Seed::ClaudeCodeChosen | Seed::DeliveringEmptyLibrary | Seed::EvalsNotSetUp => {
                choose_harnesses(&seeded_harness(), every_harness, cx);
            }
            Seed::OtherVersionInCodex => choose_harnesses(
                &harnesses_named(&["claude-code", "codex"]),
                every_harness,
                cx,
            ),
            Seed::LibraryOnly => choose_harnesses(&[], every_harness, cx),
            Seed::ClaudeCodeFound => choose_harnesses(&[], 0, cx),
            Seed::SetupLeftOnSources => {
                choose_harnesses(&seeded_harness(), every_harness, cx);
                desktop_app::preference_writer::change_setup(
                    desktop_app::preference_writer::SetupPreferenceChange::Step(
                        runtime::preferences::SavedSetupStep::Sources,
                    ),
                    cx,
                )
                .detach();
            }
            _ => {}
        }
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
        // `before_window` already rejected an unknown fixture.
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

/// Never mounts unless the copy's scan passes, and seeds no harness folders, which would replace
/// the copied ones.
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
    // Saved as a preference so the shell keeps it when the window reports the system appearance.
    desktop_app::preference_writer::set_theme(plan.theme, cx);
    Ok(())
}

fn plan(
    frame: &FrameSpec<'_, ScenarioRoute, Seed, ReadFault>,
) -> Result<MountPlan, UnknownFixture> {
    let library = match &frame.scenario.seed {
        Seed::EmptyLibrary | Seed::LibraryOnly | Seed::DeliveringEmptyLibrary => {
            MountLibrary::Unbacked { resources: 0 }
        }
        Seed::Resources { count } => MountLibrary::Unbacked { resources: *count },
        Seed::Fixture(name) if name == LIBRARY_FIXTURE => {
            MountLibrary::Opened(frame.data_dir.to_path_buf())
        }
        Seed::DamagedLibrary
        | Seed::EvalsNotSetUp
        | Seed::ClaudeCodeInstalled
        | Seed::SameNameInTwoHarnesses
        | Seed::OtherVersionInCodex
        | Seed::ClaudeCodeChosen
        | Seed::ClaudeCodeFound
        | Seed::SetupLeftOnSources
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
    saved: runtime::preferences::SetupPreferences,
}

impl gpui::Global for InitialHarnessConfiguration {}

/// Both outlive a frame, so a frame that saves choices never leaks them into a later one.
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
        let saved = desktop_app::preference_writer::load_setup(cx).0;
        cx.set_global(InitialHarnessConfiguration {
            confirmed,
            enabled,
            saved,
        });
    }
    let initial = cx.global::<InitialHarnessConfiguration>();
    let (confirmed, enabled) = (initial.confirmed, initial.enabled.clone());
    let saved = initial.saved;
    let _ = handle.configure_harnesses(cx, confirmed, enabled);
    let (current, _) = desktop_app::preference_writer::load_setup(cx);
    if current != saved {
        desktop_app::preference_writer::restore_setup(saved, cx).detach();
    }
}

/// The harness [`seed_claude_code`] installs, by its spec id.
fn seeded_harness() -> Vec<domain::harness::HarnessId> {
    harnesses_named(&["claude-code"])
}

fn harnesses_named(ids: &[&str]) -> Vec<domain::harness::HarnessId> {
    ids.iter()
        .filter_map(|id| domain::harness::HarnessId::parse(id).ok())
        .collect()
}

/// The next frame's [`restore_harness_configuration`] puts it back.
fn choose_harnesses(chosen: &[domain::harness::HarnessId], offered: u16, cx: &mut App) {
    let Some(handle) = cx
        .try_global::<desktop_app::supervisor::ApplicationSupervisor>()
        .map(desktop_app::supervisor::ApplicationSupervisor::handle)
    else {
        return;
    };
    let _ = handle.configure_harnesses(cx, true, chosen.iter().copied());
    let mask = engine::harness_catalog::harnesses_to_mask(chosen.iter().copied());
    desktop_app::preference_writer::change_setup(
        desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
            confirmed: true,
            enabled_mask: mask,
            offered_mask: offered | mask,
        },
        cx,
    )
    .detach();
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

/// Codex beside Claude Code, both connected to Kitling, and one skill name with other content in
/// each, Codex's in `codex_skills`; `None` leaves Codex and both connections out.
fn seed_same_name(codex_skills: Option<&str>, cx: &App) -> Result<(), HookError> {
    let home = confined_home("Codex", cx)?;
    seed_harness_command(&home, "codex", codex_skills.is_some())?;
    for folder in [".codex", ".agents"] {
        match std::fs::remove_dir_all(home.join(folder)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    let claude_settings = home.join(".claude.json");
    match std::fs::remove_file(&claude_settings) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let Some(codex_skills) = codex_skills else {
        return Ok(());
    };
    std::fs::write(
        claude_settings,
        r#"{"mcpServers":{"kitling":{"command":"kitling","args":["mcp"]}}}"#,
    )?;
    std::fs::create_dir_all(home.join(".codex"))?;
    std::fs::write(
        home.join(".codex/config.toml"),
        "[mcp_servers.kitling]\ncommand = \"kitling\"\nargs = [\"mcp\"]\n",
    )?;
    // Setup shows when each was edited, so the days are fixed: 2025-03-04 and 2025-05-06.
    for (folder, body, edited) in [
        (".claude/skills", "Run the tests, then tag.", 1_741_089_600),
        (codex_skills, "Tag, then run the tests.", 1_746_532_800),
    ] {
        let skill = home.join(folder).join("release-check");
        std::fs::create_dir_all(&skill)?;
        let path = skill.join("SKILL.md");
        std::fs::write(
            &path,
            format!("---\nname: release-check\ndescription: Check a release.\n---\n\n{body}\n"),
        )?;
        std::fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(edited))?;
    }
    Ok(())
}

struct SeededProject(String);

impl gpui::Global for SeededProject {}

/// Two skills and `agents` agents, as adding its folder and checking its files would.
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

/// Refused unless it is the sandbox's or a temporary one, so seeding never touches the real
/// user's folders.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn usage_errors_exit_with_the_usage_code_before_touching_the_platform() {
        let main = |args: &[&str]| {
            gpui_verify::runner::main::<KitlingVerify>(args.iter().map(OsString::from))
        };
        assert_eq!(main(&["--frobnicate"]), gpui_verify::report::EXIT_USAGE);
        assert_eq!(
            main(&["--sandbox", "/", "--data-dir", "/", "--out", "/"]),
            gpui_verify::report::EXIT_USAGE,
            "a run outside any sandbox is refused before a window could open"
        );
    }
}

#[path = "verify_app_library_copy.rs"]
mod library_copy;

#[path = "verify_app_seeds.rs"]
pub(crate) mod seeds;

#[cfg(test)]
#[path = "verify_app_tests.rs"]
mod registry_tests;
