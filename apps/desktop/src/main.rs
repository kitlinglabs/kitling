#![allow(clippy::derive_partial_eq_without_eq)] // Generated GPUI actions cannot derive `Eq`.
#![allow(clippy::redundant_pub_crate)] // `pub(crate)` documents sibling APIs in this private binary module graph.

// The desktop binary is the DDD composition root. The domain model lives in `crates/domain` and
// its policy in `crates/engine`; the module tree mirrors the application, infrastructure, and
// presentation contexts on disk.
mod infrastructure;
#[cfg(any(test, feature = "verify"))]
#[cfg_attr(not(feature = "verify"), allow(dead_code))]
mod verify_app;

#[cfg(test)]
use desktop_app::library_status::{
    LibraryDataErrorKind, library_data_error_kind, library_watch_needs_retry,
};
#[cfg(test)]
use desktop_features::presenters::{display_scan_timestamp, source_scan_last_checked_label};
use desktop_features::shell::desktop_shell::fresh_library;

#[cfg(test)]
use desktop_features::features::harness_icons::icon_path as harness_icon_path;
use gpui::{App, AssetSource, SharedString};
use gpui_component::Theme;
use gpui_kit_assets::Assets as ComponentAssets;
use rust_embed::RustEmbed;
use std::borrow::Cow;
use std::{ffi::OsString, path::PathBuf};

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

#[cfg(test)]
use desktop_app::library_session::LibraryWatchStatus;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_features::shell::app_menu::install_menus;
use desktop_features::shell::app_window::open_main_window;
use desktop_features::shell::menu_bar::MenuBarHost;

/// Why a startup argument could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
enum StartupArgumentError {
    #[error("{0} requires a path")]
    MissingPath(&'static str),
}

/// Reads the path given to `flag` as `flag <path>` or `flag=<path>`; an empty path is an error.
fn flag_path(
    args: impl IntoIterator<Item = OsString>,
    flag: &'static str,
) -> std::result::Result<Option<PathBuf>, StartupArgumentError> {
    let mut args = args.into_iter().skip(1);
    while let Some(argument) = args.next() {
        let path = if argument == flag {
            args.next()
        } else {
            argument
                .to_str()
                .and_then(|argument| argument.strip_prefix(flag)?.strip_prefix('='))
                .map(OsString::from)
        };
        if argument == flag || path.is_some() {
            return path
                .filter(|path| !path.is_empty())
                .map(|path| Some(PathBuf::from(path)))
                .ok_or(StartupArgumentError::MissingPath(flag));
        }
    }
    Ok(None)
}

/// Applies the startup precedence without hiding an invalid explicit argument.
fn data_root_or_fallback(
    explicit: std::result::Result<Option<PathBuf>, StartupArgumentError>,
    fallback: Option<PathBuf>,
) -> std::result::Result<Option<PathBuf>, StartupArgumentError> {
    Ok(explicit?.or(fallback))
}

/// Who started the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Launch {
    /// The person opened the app.
    ByPerson,
    /// The login `LaunchAgent` started it.
    AtLogin,
}

/// What decides whether the first window opens as the process starts.
#[derive(Clone, Copy, Debug)]
struct StartupWindow {
    launch: Launch,
    menu_bar_ready: bool,
    /// Setup has not reached Done or Set up later, or the Library is new.
    setup_pending: bool,
    diagnostics: bool,
}

/// A person opening the app gets a window; only a login launch with Setup done stays in the
/// menu bar. Without a working status item there is no other way in, so the window opens.
const fn opens_window_at_startup(startup: StartupWindow) -> bool {
    !cfg!(target_os = "macos")
        || !startup.menu_bar_ready
        || startup.diagnostics
        || matches!(startup.launch, Launch::ByPerson)
        || startup.setup_pending
}

/// Runs `kitling-desktop verify …` and exits when `verify` is the first argument, before any
/// startup side effect: no log files, preferences, Harness registry, `LaunchAgent`, menu-bar host,
/// or Git service. A binary built without the `verify` feature refuses the request (exit 2)
/// instead of starting the app.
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

#[allow(clippy::too_many_lines)] // The app's composition, in start-up order.
fn main() {
    run_verify_and_exit_if_requested();
    // One id names this session in its first log record and in the session marker, so the next
    // launch can find the lines of a session that didn't quit cleanly.
    let session_id = uuid::Uuid::new_v4().to_string();
    let logging = infrastructure::logging::initialize(&session_id);
    let session_marker = infrastructure::session_marker::SessionMarker::in_support_folder();
    let unclean_exit = std::thread::spawn(move || {
        infrastructure::session_marker::SessionMarker::in_support_folder()
            .and_then(|marker| marker.begin(&session_id))
    });
    // Every preference is read once, on its own thread while the platform starts; the writer is
    // installed from what it read before anything reads a preference.
    let preference_store: std::sync::Arc<dyn desktop_app::preferences::PreferenceStore> =
        std::sync::Arc::new(infrastructure::preference_files::PreferenceFiles);
    let stored_preferences = {
        let store = std::sync::Arc::clone(&preference_store);
        std::thread::spawn(move || desktop_app::preference_writer::StoredPreferences::load(&*store))
    };
    let performance_output = match flag_path(std::env::args_os(), "--performance-output") {
        Ok(output) => output,
        Err(error) => {
            tracing::warn!(error = %error, "invalid Kitling performance arguments");
            None
        }
    };
    infrastructure::performance::initialize(performance_output.as_deref());
    desktop_app::diagnostics::install(&infrastructure::performance::PerformanceDiagnostics);
    desktop_app::diagnostics::event(desktop_app::diagnostics::Milestone::ProcessEntry);
    // Custom Harness specs must be registered before any Harness environment is resolved.
    let _harness_registry = infrastructure::harness_specs::install_harness_registry();
    let explicit_data_dir = flag_path(std::env::args_os(), "--data-dir");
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
    // Capture this before the menu-bar host registers the Library and creates its index database.
    let initial_fresh_library = fresh_library(data_root.as_deref());
    let app = gpui_platform::application().with_assets(AppAssets);
    // URLs the system asks the app to open (approval links, `kitling://approval/<id>`). They can
    // arrive before the app runs, when a link launches it, so they wait in a channel until the
    // app reads them.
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
        // Dropping the guard flushes the log, so it is the last step of shutdown; removing the
        // session marker just before says this session quit cleanly.
        desktop_app::supervisor::AfterShutdown::install(cx, move || {
            if let Some(marker) = &session_marker {
                marker.end();
            }
            drop(logging);
        });
        desktop_app::help::CrashNotice::install(
            unclean_exit
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            cx,
        );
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
        // Probed once now, off the foreground, so Settings › Evals and the first run start
        // from an answer rather than a wait.
        desktop_app::eval_harnesses::EvalHarnesses::warm(cx);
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
        // Confirmations render inside the window, drawn from the app's dialog parts.
        cx.set_prompt_builder(desktop_features::shell::prompt::render_prompt);

        let menu_bar_result = MenuBarHost::install(data_root.clone(), initial_fresh_library, cx);
        if menu_bar_result.is_ok() {
            desktop_app::diagnostics::event(desktop_app::diagnostics::Milestone::MenuBarReady);
        }
        if let Err(error) = &menu_bar_result {
            tracing::warn!(error = %error, "failed to install the Kitling menu-bar host");
        }

        let launch = if std::env::args_os()
            .skip(1)
            .any(|argument| argument == infrastructure::setup_preference::LAUNCHED_AT_LOGIN_ARG)
        {
            Launch::AtLogin
        } else {
            Launch::ByPerson
        };
        if opens_window_at_startup(StartupWindow {
            launch,
            menu_bar_ready: menu_bar_result.is_ok(),
            setup_pending: host_preferences.is_setup_unfinished() || initial_fresh_library,
            diagnostics: desktop_app::diagnostics::enabled(),
        }) && let Err(error) = open_main_window(data_root, initial_fresh_library, cx)
        {
            tracing::warn!(error = %error, "failed to open Kitling window");
            MenuBarHost::prepare_for_quit(cx);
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

/// The production adapters behind every application port; `preferences` is the store the
/// preferences were read from at startup.
fn production_host(
    preferences: std::sync::Arc<dyn desktop_app::preferences::PreferenceStore>,
) -> desktop_app::host::Host {
    use std::sync::Arc;
    let hosted = Arc::new(infrastructure::hosted_account::HostedAccountClient::from_environment());
    desktop_app::host::Host {
        library_watcher: Arc::new(infrastructure::library_watch::NativeLibraryWatcher::native()),
        open_browser: Arc::new(infrastructure::system_browser::open),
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

/// Parses a test literal into a validated identifier, panicking on an invalid fixture.
#[cfg(test)]
pub(crate) fn test_id<T>(value: impl Into<String>) -> T
where
    T: TryFrom<String, Error = domain::errors::ValidationError>,
{
    T::try_from(value.into()).unwrap_or_else(|error| panic!("invalid test identifier: {error}"))
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
