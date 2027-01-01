#![expect(
    clippy::redundant_pub_crate,
    reason = "`pub(crate)` documents sibling APIs in this private binary module graph"
)]

mod infrastructure;
#[cfg(any(test, feature = "verify"))]
#[cfg_attr(
    not(feature = "verify"),
    expect(
        dead_code,
        reason = "verify runner entrypoints are unused when compiled only for unit tests"
    )
)]
mod verify_app;

use desktop_features::shell::desktop_shell::fresh_library;

#[cfg(test)]
use desktop_features::features::harness_icons::icon_path as harness_icon_path;
use gpui::{App, AssetSource, SharedString};
use gpui_component::Theme;
use gpui_kit_assets::Assets as ComponentAssets;
use rust_embed::RustEmbed;
use std::borrow::Cow;
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

#[derive(RustEmbed)]
#[folder = "assets"]
#[exclude = "*.DS_Store"]
#[exclude = "*.mjs"]
#[exclude = "*.md"]
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if let Some(asset) = Self::get(path) {
            return Ok(Some(asset.data));
        }
        ComponentAssets.load(path)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut assets = Self::iter()
            .filter_map(|asset| asset.starts_with(path).then(|| asset.into()))
            .collect::<Vec<_>>();
        assets.extend(ComponentAssets.list(path)?);
        assets.sort();
        assets.dedup();
        Ok(assets)
    }
}

use desktop_app::supervisor::ApplicationSupervisor;
use desktop_features::shell::app_menu::install_menus;
use desktop_features::shell::app_window::{install_window_creation_observer, open_main_window};
use desktop_features::shell::menu_bar::MenuBarHost;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum StartupArgumentError {
    #[error("{0} requires a path")]
    MissingPath(&'static str),
}

fn parse_flag_value(
    argument: &OsString,
    args: &mut impl Iterator<Item = OsString>,
    flag: &'static str,
) -> Option<std::result::Result<PathBuf, StartupArgumentError>> {
    let path = if argument == flag {
        args.next()
    } else {
        argument
            .to_str()
            .and_then(|argument| argument.strip_prefix(flag)?.strip_prefix('='))
            .map(OsString::from)
    };
    if argument == flag || path.is_some() {
        Some(
            path.filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .ok_or(StartupArgumentError::MissingPath(flag)),
        )
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StartupArgs {
    data_dir: std::result::Result<Option<PathBuf>, StartupArgumentError>,
    performance_output: std::result::Result<Option<PathBuf>, StartupArgumentError>,
    launch: Launch,
    /// The first argument that means nothing here.
    unknown: Option<OsString>,
}

const USAGE: &str = "\
Usage: kitling-desktop [--data-dir <path>] [--performance-output <file>]

  --data-dir <path>             Open the Library in this folder; needs KITLING_HARNESS_HOME
  --performance-output <file>   Write performance records to this file
  -h, --help                    Show this help";

/// What to print, to stdout or stderr, and exit with instead of opening the app: opening it on a
/// mistyped option would open the person's own Library, and another Library would be delivered
/// into the person's own harness folders, where its items stay.
fn refusal(
    args: &StartupArgs,
    library_on_this_mac: Option<&Path>,
    harness_home: Option<&OsStr>,
) -> Option<(i32, String)> {
    let Some(unknown) = &args.unknown else {
        let Ok(Some(data_dir)) = &args.data_dir else {
            return None;
        };
        let is_safe = harness_home.is_some_and(|home| !home.is_empty())
            || library_on_this_mac == Some(data_dir.as_path());
        return (!is_safe).then(|| {
            (
                2,
                format!(
                    "kitling-desktop: {} would be delivered into your own ~/.claude, ~/.codex and \
                     other harness folders.\n\nSet KITLING_HARNESS_HOME to a scratch folder, or to \
                     your home folder if you mean that:\n\n  KITLING_HARNESS_HOME=/tmp/kitling-harness-home \
                     kitling-desktop --data-dir {}",
                    data_dir.display(),
                    data_dir.display()
                ),
            )
        });
    };
    if unknown == "--help" || unknown == "-h" {
        return Some((0, USAGE.to_owned()));
    }
    Some((
        2,
        format!(
            "kitling-desktop: unexpected argument {}\n\n{USAGE}",
            unknown.to_string_lossy()
        ),
    ))
}

/// macOS and Xcode pass their own single-dash options: `-psn_0_1234`, or a preference and its
/// value, such as `-ApplePersistenceIgnoreState YES`.
fn is_from_the_system(argument: &OsString) -> bool {
    let argument = argument.to_string_lossy();
    ["-psn_", "-Apple", "-NS"]
        .iter()
        .any(|prefix| argument.starts_with(prefix))
}

impl StartupArgs {
    fn parse(args: impl IntoIterator<Item = OsString>) -> Self {
        let mut args = args.into_iter().skip(1).peekable();
        let mut unknown = None;
        let mut data_dir = None;
        let mut performance_output = None;
        let mut launch = Launch::ByPerson;
        while let Some(argument) = args.next() {
            if argument == infrastructure::setup_preference::LAUNCHED_AT_LOGIN_ARG {
                launch = Launch::AtLogin;
                continue;
            }
            if data_dir.is_none()
                && let Some(parsed) = parse_flag_value(&argument, &mut args, "--data-dir")
            {
                data_dir = Some(parsed);
                continue;
            }
            if performance_output.is_none()
                && let Some(parsed) = parse_flag_value(&argument, &mut args, "--performance-output")
            {
                performance_output = Some(parsed);
                continue;
            }
            if is_from_the_system(&argument) {
                args.next_if(|value| !value.to_string_lossy().starts_with('-'));
                continue;
            }
            unknown.get_or_insert(argument);
        }
        Self {
            data_dir: data_dir.transpose(),
            performance_output: performance_output.transpose(),
            launch,
            unknown,
        }
    }
}

fn data_root_or_fallback(
    explicit: std::result::Result<Option<PathBuf>, StartupArgumentError>,
    fallback: Option<PathBuf>,
) -> std::result::Result<Option<PathBuf>, StartupArgumentError> {
    Ok(explicit?.or(fallback))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launch {
    ByPerson,
    AtLogin,
}
#[derive(Clone, Copy, Debug)]
struct StartupWindow {
    launch: Launch,
    menu_bar_ready: bool,
    setup_pending: bool,
    diagnostics: bool,
}

const fn opens_window_at_startup(startup: StartupWindow) -> bool {
    !cfg!(target_os = "macos")
        || !startup.menu_bar_ready
        || startup.diagnostics
        || matches!(startup.launch, Launch::ByPerson)
        || startup.setup_pending
}

/// Runs before any startup side effect. A binary built without the `verify` feature refuses the
/// request (exit 2) instead of starting the app.
fn run_verify_and_exit_if_requested() {
    if std::env::args_os()
        .nth(1)
        .is_none_or(|argument| argument != "verify")
    {
        return;
    }
    #[cfg(feature = "verify")]
    std::process::exit(gpui_verify::runner::main::<verify_app::KitlingVerify>(
        std::env::args_os().skip(2),
    ));
    #[cfg(not(feature = "verify"))]
    {
        eprintln!(
            "kitling-desktop verify: this binary was built without the `verify` feature; \
             build it with `cargo build -p kitling --features verify`"
        );
        std::process::exit(2);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "the desktop composition root wires subsystems in start-up order"
)]
fn main() {
    run_verify_and_exit_if_requested();
    let startup_args = StartupArgs::parse(std::env::args_os());
    // Before any startup side effect.
    if let Some((code, message)) = refusal(
        &startup_args,
        runtime::preferences::library_on_this_mac().as_deref(),
        std::env::var_os("KITLING_HARNESS_HOME").as_deref(),
    ) {
        if code == 0 {
            println!("{message}");
        } else {
            eprintln!("{message}");
        }
        std::process::exit(code);
    }
    // Shared by the first log record and the session marker, so the next launch can find the
    // lines of a session that didn't quit cleanly.
    let session_id = uuid::Uuid::new_v4().to_string();
    let session_marker = infrastructure::session_marker::SessionMarker::in_support_folder();
    let panic_record_path = session_marker
        .as_ref()
        .map(infrastructure::session_marker::SessionMarker::panic_path);
    let logging = infrastructure::logging::initialize(&session_id, panic_record_path);
    let (signal_guard, termination_signals) = infrastructure::signals::install();
    let (unclean_exit_tx, unclean_exit_rx) = async_channel::bounded(1);
    let (marker_done_tx, marker_done_rx) = async_channel::bounded::<()>(1);
    {
        let marker = session_marker.clone();
        std::thread::spawn(move || {
            let _done = marker_done_tx;
            let previous = marker.and_then(|marker| marker.begin(&session_id));
            let _ = unclean_exit_tx.send_blocking(previous);
        });
    }
    // Every preference is read once, on its own thread while the platform starts; the writer is
    // installed from what it read before anything reads a preference.
    let preference_store: std::sync::Arc<dyn desktop_app::preferences::PreferenceStore> =
        std::sync::Arc::new(infrastructure::preference_files::PreferenceFiles);
    let stored_preferences = {
        let store = std::sync::Arc::clone(&preference_store);
        std::thread::spawn(move || desktop_app::preference_writer::StoredPreferences::load(&*store))
    };
    let performance_output = match startup_args.performance_output {
        Ok(output) => output,
        Err(error) => {
            tracing::warn!(error = %error, "invalid Kitling performance arguments");
            None
        }
    };
    infrastructure::performance::initialize(performance_output.as_deref());
    desktop_app::diagnostics::install(&infrastructure::performance::PerformanceDiagnostics);
    install_window_creation_observer();
    desktop_app::diagnostics::event(desktop_app::diagnostics::Milestone::ProcessEntry);
    // Custom Harness specs must be registered before any Harness environment is resolved.
    let _harness_registry = infrastructure::harness_specs::install_harness_registry();
    let explicit_data_dir = startup_args.data_dir;
    let data_root = match data_root_or_fallback(
        explicit_data_dir.clone(),
        runtime::preferences::library_on_this_mac(),
    ) {
        Ok(data_root) => data_root,
        Err(error) => {
            tracing::warn!(error = %error, "invalid Kitling startup arguments");
            None
        }
    };
    let launch = startup_args.launch;
    // Capture this before the menu-bar host registers the Library and creates its index database.
    let initial_fresh_library = fresh_library(data_root.as_deref());
    let app = gpui_platform::application().with_assets(AppAssets);
    // A link that launches the app arrives before the app runs, so URLs wait in a channel.
    let (open_urls, opened_urls) = async_channel::unbounded::<Vec<String>>();
    app.on_open_urls(move |urls| {
        let _ = open_urls.try_send(urls);
    });
    let reopen_data_root = data_root.clone();
    app.on_reopen(move |cx| {
        let fresh_library = MenuBarHost::fresh_library_for_next_window(cx);
        if cx.windows().is_empty()
            && let Err(error) = open_main_window(reopen_data_root.clone(), fresh_library, cx)
        {
            tracing::warn!(error = %error, "failed to reopen Kitling window");
        }
    });
    app.run(move |cx: &mut App| {
        // This single quit hook waits for every drain, then drops `CleanShutdownGuard` so the
        // log flushes last.
        desktop_app::shutdown::ShutdownDrain::install(cx);
        let mut clean_shutdown = Some(infrastructure::session_marker::CleanShutdownGuard::new(
            session_marker,
            logging,
            signal_guard,
        ));
        cx.on_app_quit(move |cx| {
            let wait = desktop_app::shutdown::prepare_wait(cx);
            let mut guard = clean_shutdown.take();
            if let Some(guard) = &mut guard {
                guard.mark_clean_quit();
            }
            let marker_done = marker_done_rx.clone();
            async move {
                let _guard = guard;
                let _ = marker_done.recv().await;
                if let Some(wait) = wait {
                    wait.wait().await;
                }
            }
        })
        .detach();
        // Route SIGINT / SIGTERM into GPUI's normal quit path so `cargo run` Ctrl-C and OS
        // termination flush logs, unlink the CLI socket, and clear the session marker.
        cx.spawn(async move |cx| {
            if let Ok(signal) = termination_signals.recv().await {
                tracing::info!(signal, "termination signal received; quitting Kitling");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        desktop_app::help::CrashNotice::install(None, cx);
        cx.spawn(async move |cx| {
            if let Ok(Some(previous)) = unclean_exit_rx.recv().await {
                cx.update(|cx| desktop_app::help::CrashNotice::install(Some(previous), cx));
            }
        })
        .detach();
        production_host(preference_store).install(cx);
        let stored_preferences = stored_preferences
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        let (host_preferences, host_preference_error) = stored_preferences.setup();
        let host_preference_error = host_preference_error.map(str::to_owned);
        desktop_app::preference_writer::install(stored_preferences, cx);
        // Registered for the whole process lifetime, so the subscription is detached.
        cx.on_system_wake(|cx| {
            if cx.has_global::<ApplicationSupervisor>() {
                cx.global::<ApplicationSupervisor>().handle().rearm_all(cx);
            }
        })
        .detach();
        desktop_app::diagnostics::event(desktop_app::diagnostics::Milestone::AppRunEntered);
        gpui_component::init(cx);
        desktop_ui::primitives::button::init(cx);
        desktop_app::diagnostics::event(desktop_app::diagnostics::Milestone::ComponentInitComplete);
        cx.set_app_identity("ai.kitling.desktop", "Kitling");
        // A saved but unreadable preference fails closed: automatic delivery writes to no
        // Harness until the user confirms the configuration again.
        let harness_configuration = if host_preference_error.is_some() {
            harnesses::configuration::HarnessConfiguration::new(true, [])
        } else {
            host_preferences.harness_configuration()
        };
        // `git` is looked for only when a source is fetched, never here.
        desktop_app::supervisor::sources::GitService::install(
            explicit_data_dir.ok().flatten().as_deref(),
            cx,
        );
        ApplicationSupervisor::install(
            cx,
            runtime::harness_host::HarnessHost::process(harness_configuration),
            host_preferences.automatic_source_checks,
        );
        desktop_app::diagnostics::event(desktop_app::diagnostics::Milestone::SupervisorRegistered);
        desktop_app::catalog::CatalogService::install(cx);
        desktop_app::eval_drafts::EvalDrafts::install(cx);
        desktop_app::eval_harnesses::EvalHarnesses::install(cx);
        // Only warm eval harness probes once Setup has completed so first-run launch never
        // spawns harness CLIs before the user chooses their harnesses.
        if host_preferences.is_completed() {
            desktop_app::eval_harnesses::EvalHarnesses::warm(cx);
        }
        if let Some(error) = host_preference_error {
            tracing::warn!(error = %error, "failed to load Kitling host preferences");
        } else {
            // Reconciling may rewrite the LaunchAgent plist, so it runs off the foreground.
            cx.background_executor().spawn(async move {
                if let Err(error) =
                    infrastructure::setup_preference::reconcile_launch_at_login(host_preferences.launch_at_login)
                {
                    tracing::warn!(error = %error, "failed to reconcile Kitling launch-at-login");
                }
            })
            .detach();
        }
        if let Err(error) = desktop_ui::theme::install(cx) {
            tracing::warn!(error = %error, "failed to install the Kitling themes");
        }
        Theme::sync_system_appearance(None, cx);
        cx.on_action(desktop_features::keymap::quit);
        cx.bind_keys(desktop_features::keymap::app_key_bindings());
        install_menus(cx);
        desktop_features::shell::notifications::install(cx);
        desktop_features::shell::source_notifications::install(cx);
        cx.set_prompt_builder(desktop_features::shell::prompt::render_prompt);

        let menu_bar_result = MenuBarHost::install(data_root.clone(), initial_fresh_library, cx);
        if menu_bar_result.is_ok() {
            desktop_app::diagnostics::event(desktop_app::diagnostics::Milestone::MenuBarReady);
        }
        if let Err(error) = &menu_bar_result {
            tracing::warn!(error = %error, "failed to install the Kitling menu-bar host");
        }

        if opens_window_at_startup(StartupWindow {
            launch,
            menu_bar_ready: menu_bar_result.is_ok(),
            setup_pending: host_preferences.is_setup_unfinished()
                || initial_fresh_library.is_fresh(),
            diagnostics: desktop_app::diagnostics::enabled(),
        }) && let Err(error) = open_main_window(data_root, initial_fresh_library, cx)
        {
            tracing::warn!(error = %error, "failed to open Kitling window");
            cx.quit();
        }
        // Read for the process lifetime, so the task is detached.
        cx.spawn(async move |cx| {
            while let Ok(urls) = opened_urls.recv().await {
                cx.update(|cx| desktop_features::shell::approval_links::open_urls(urls, cx));
            }
        })
        .detach();
    });
}

fn production_host(
    preferences: std::sync::Arc<dyn desktop_app::preferences::PreferenceStore>,
) -> desktop_app::host::Host {
    use std::sync::Arc;
    let hosted = Arc::new(infrastructure::hosted_account::HostedAccountClient::from_environment());
    desktop_app::host::Host {
        library_watcher: Arc::new(infrastructure::library_watch::NativeLibraryWatcher::native()),
        open_browser: Arc::new(infrastructure::system_browser::open),
        editors: Arc::new(infrastructure::system_editors::SystemEditors::default()),
        account_client: hosted.clone(),
        browser_sign_in: Some(Arc::new(
            infrastructure::hosted_account::HostedBrowserSignIn(hosted),
        )),
        account_credentials: Arc::new(
            infrastructure::keychain_credentials::PlatformCredentialStore,
        ),
        github_client: infrastructure::github_client::HttpGitHubClient::from_environment().map(
            |client| Arc::new(client) as Arc<dyn desktop_app::github_connection::GitHubClient>,
        ),
        github_credentials: Arc::new(infrastructure::keychain_credentials::GITHUB_TOKENS),
        releases: Arc::new(infrastructure::releases::github_releases),
        agent_setup: Arc::new(infrastructure::agent_connections::AgentConnections::machine()),
        preferences,
        harness_specs: runtime::custom_harness::spec_directory(),
        help: Arc::new(infrastructure::help_files::LogFolder::machine()),
    }
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
