//! Side-effect-free shell builders shared by the presentation tests and both verify executors.
//!
//! They build the shell without preferences, update check, or account restore; the one-time app setup;
//! seeded Resource pages; and a window root that shows a scenario's route and Library.

use crate::routes::library::library_route::ResourcePageAcceptance;
use crate::shell::app_window::AppFrame;
use crate::shell::app_window::sidebar_surface_policy::SidebarSurfaceMode;
use crate::shell::desktop_shell::{KitlingDesktop, ShellStartup};
use desktop_app::navigation::Route;
use desktop_app::preferences::ThemePreference;
use domain::identifiers::ResourceId;
use gpui::{App, AppContext as _, Context, Entity, Styled as _, Window};
use gpui_component::{ActiveTheme as _, Root};
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum SeedError {
    #[error("seeded Resource id {id:?} is invalid: {source}")]
    InvalidId {
        id: String,
        source: domain::errors::ValidationError,
    },
    #[error("the Library route took the seeded page as {0:?}, not as its first page")]
    NotInitial(ResourcePageAcceptance),
    #[error("the sandbox's picks could not be signed: {0}")]
    Picks(#[from] domain::catalog::CatalogSignError),
}

/// Builds the shell through the side-effect-free constructor: no preference I/O, update check,
/// Library registration, or account restoration, so a test never opens the user's Library.
/// Without `data_root` the shell shows an empty loaded Library rather than the missing-folder
/// error state; with one it waits for the Library to be bound. The shell applies
/// `theme_preference` as it starts, as it would a saved preference, and seeds Setup's lifecycle
/// with `setup_lifecycle` (`Unseen` opens Setup on its first step, as a first launch does).
pub(crate) fn test_shell(
    data_root: Option<PathBuf>,
    theme_preference: ThemePreference,
    setup_lifecycle: runtime::preferences::SetupLifecycle,
) -> impl FnOnce(&mut Window, &mut Context<KitlingDesktop>) -> KitlingDesktop {
    move |window, cx| {
        let without_library = data_root.is_none();
        let mut setup_preferences = runtime::preferences::SetupPreferences::default();
        setup_preferences.lifecycle = setup_lifecycle;
        let shell = KitlingDesktop::from_startup(
            ShellStartup {
                data_root,
                freshness: crate::shell::desktop_shell::LibraryFreshness::Existing,
                sidebar_surface_mode: SidebarSurfaceMode::Solid,
                theme_preference,
                setup_preferences,
                setup_unfinished: false,
            },
            window,
            cx,
        );
        if without_library {
            // An empty loaded Library, not the missing-folder error page.
            shell.library.update(cx, |library, cx| {
                library
                    .session()
                    .update(cx, |session, _| session.open_mut().close());
                library.sync_gate(cx);
                cx.notify();
            });
        }
        shell
    }
}

/// Initializes gpui-component once per app, with motion reduced. Entrance animations run on
/// real time, not the test clock, and a test window redraws between a click's press and
/// release: a dialog still sliding in would move out from under a simulated click whenever the
/// machine is busy, so every animation settles on its first frame instead.
pub(crate) fn init(cx: &mut App) {
    if !cx.has_global::<gpui_component::Theme>() {
        gpui_component::init(cx);
        desktop_ui::primitives::button::init(cx);
    }
    cx.set_reduce_motion(true);
}

/// The app setup a scenario window needs, shared by both executors.
///
/// It installs components with motion
/// reduced, the Kitling themes, key bindings, the sandbox's ports (credentials in memory, no
/// hosted service, no other program run: `host`, which the verify binary composes), the
/// preferences its store holds, a supervisor confined to `home` (no CLI socket, no native watch
/// loop, Harness folders only under `home`), an offline catalog, and in-window confirmations
/// ([`crate::shell::prompt`], the same ones the app installs).
pub fn prepare_app(
    host: desktop_app::host::Host,
    home: &std::path::Path,
    cx: &mut App,
) -> anyhow::Result<()> {
    // Read here, on the foreground, once per verify run: the sandbox's few small files before
    // its first frame.
    let preferences = desktop_app::preference_writer::StoredPreferences::load(&*host.preferences);
    host.install(cx);
    desktop_app::preference_writer::install(preferences, cx);
    desktop_app::supervisor::ApplicationSupervisor::install_sandboxed(cx, home);
    // The real catalog over a transport that is always offline: Discover reaches its offline
    // state instead of waiting for a service that is not there.
    desktop_app::catalog::CatalogService::install_offline(cx);
    // Drafting an eval answers fixed cases: no Claude Code runs in the sandbox.
    desktop_app::eval_drafts::EvalDrafts::install_sandbox(cx);
    // Set up evals finds Claude Code and Codex installed: no harness runs in the sandbox.
    install_eval_harnesses(cx);
    // Relative times read a fixed instant, so a frame renders the same on every day.
    cx.set_global(crate::features::relative_time::PinnedClock(
        crate::features::relative_time::VERIFY_NOW_MS,
    ));
    init(cx);
    // Confirmations render inside the window: a native alert would block an unattended run,
    // and an in-window one shows in screenshots, with named buttons a scenario act answers.
    cx.set_prompt_builder(crate::shell::prompt::render_prompt);
    desktop_ui::theme::install(cx)?;
    cx.bind_keys(crate::keymap::app_key_bindings());
    Ok(())
}

pub fn install_eval_harnesses(cx: &mut App) {
    use domain::harness::HarnessId;
    let installed = vec![
        (HarnessId::ClaudeCode, "2.1.330"),
        (HarnessId::Codex, "0.98"),
    ];
    desktop_app::eval_harnesses::EvalHarnesses::install_fixed(installed, cx);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvalSetupSeed {
    SetUp,
    NotSetUp,
}

pub fn seed_eval_setup(seed: EvalSetupSeed, cx: &mut App) -> Result<(), String> {
    use runtime::preferences::eval_setup::{EvalModel, EvalSetup};
    // A frame's home starts pristine, so the stored setup is the one this frame seeds.
    desktop_app::preference_writer::reload_eval_setup(cx);
    if seed == EvalSetupSeed::SetUp {
        let haiku = EvalModel::new("haiku").map_err(|error| error.to_string())?;
        let setup = EvalSetup::new(
            std::collections::BTreeMap::from([(domain::harness::HarnessId::ClaudeCode, haiku)]),
            EvalModel::default_drafting(),
        )
        .map_err(|error| error.to_string())?;
        // Stored now, so the CLI host and a later frame read it; applied now, because the
        // store of a scenario test keeps nothing.
        desktop_app::host::Host::get(cx)
            .preferences
            .save_eval_setup(&setup)?;
        drop(desktop_app::preference_writer::set_eval_setup_with(
            setup,
            cx,
            |_| Ok(()),
        ));
    }
    Ok(())
}

pub(crate) fn seed_resource_page(
    view: &KitlingDesktop,
    count: usize,
    cx: &mut App,
) -> Result<(), SeedError> {
    seed_resource_page_with(view, count, |_| {}, cx)
}

pub(crate) fn seed_resource_page_with(
    view: &KitlingDesktop,
    count: usize,
    edit: impl Fn(&mut engine::read_models::ResourceListEntry),
    cx: &mut App,
) -> Result<(), SeedError> {
    view.library_route.update(cx, |route, cx| {
        let request = route.page_request(cx);
        let request = route.start_initial_resource_page_request(request);
        let mut page = engine::read_models::ResourcePage::empty(
            engine::ids::LibraryId::from_u128(1),
            engine::ids::Generation::default(),
            &request,
        );
        page.total_count = count;
        page.kind_counts = [count, 0, 0, 0];
        page.entries = (0..count)
            .map(|index| {
                let id = format!("resource-{index}");
                let slug =
                    domain::identifiers::ResourceSlug::try_new(id.clone()).map_err(|source| {
                        SeedError::InvalidId {
                            id: id.clone(),
                            source,
                        }
                    })?;
                let mut entry = engine::read_models::ResourceListEntry {
                    id: ResourceId::try_from(id.clone())
                        .map_err(|source| SeedError::InvalidId { id, source })?,
                    slug,
                    name: format!("Resource {index}"),
                    description: String::new(),
                    kind: domain::resource::ResourceKind::Skill,
                    file_count: 1,
                    source_count: 0,
                    tags: Vec::new(),
                    available_harnesses: Vec::new(),
                    plugin_harnesses: Vec::new(),
                    harness_source_status: None,
                    harness_installation_status: None,
                    insights: engine::insights::activity::ResourceInsightSummary::empty(
                        request.activity_window,
                    ),
                    head: None,
                    off: false,
                    origin_summary: None,
                    edited_in: None,
                };
                edit(&mut entry);
                Ok(entry)
            })
            .collect::<Result<_, SeedError>>()?;
        page.off_count = page.entries.iter().filter(|entry| entry.off).count();
        page.on_count = count - page.off_count;
        match route.accept_library_page(std::sync::Arc::new(page)) {
            ResourcePageAcceptance::Initial => Ok(()),
            other => Err(SeedError::NotInitial(other)),
        }
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MountLibrary {
    Unbacked { resources: usize },
    Opened(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountPlan {
    pub route: Route,
    pub library: MountLibrary,
    pub theme: ThemePreference,
    pub faults: Vec<desktop_app::verify_faults::ReadFault>,
    /// Discover's catalog lists the sandbox's picks instead of the bundled catalog's.
    pub picks: bool,
    pub project: Option<String>,
}

/// Builds a window root composed as the app composes its main window around a shell that
/// shows `plan`.
///
/// The root is `Root` over the app frame with its dialog, sheet, and notification layers.
/// The plan's read faults and catalog replace any earlier frame's before anything reads. Seeding and
/// Library registration start inside the window's build, before its first effects
/// flush, as the presentation tests' `mount` does; if seeding fails, the root is still returned
/// (the window must have one) with the error beside it. On [`Route::Setup`] the shell starts as
/// a first run, so Setup opens on its first step; every other route starts with setup complete.
pub fn app_root(
    plan: &MountPlan,
    window: &mut Window,
    cx: &mut App,
) -> (Entity<Root>, Entity<KitlingDesktop>, Result<(), SeedError>) {
    desktop_app::verify_faults::VerifyFaults::install(cx, &plan.faults);
    // Each frame installs its own catalog, so one frame's picks never reach the next.
    let catalog = if plan.picks {
        desktop_app::catalog::CatalogService::install_offline_with_picks(cx)
            .map_err(SeedError::from)
    } else {
        desktop_app::catalog::CatalogService::install_offline(cx);
        Ok(())
    };
    let data_root = match &plan.library {
        MountLibrary::Unbacked { .. } => None,
        MountLibrary::Opened(root) => Some(root.clone()),
    };
    let setup_lifecycle = if plan.route == Route::Setup {
        runtime::preferences::SetupLifecycle::Unseen
    } else {
        runtime::preferences::SetupLifecycle::Complete
    };
    let shell = cx.new(|cx| test_shell(data_root, plan.theme, setup_lifecycle)(window, cx));
    crate::shell::editor_lifecycle::register_window(&shell, window, cx);
    let shown = shell.update(cx, |view, cx| {
        match plan.library {
            MountLibrary::Unbacked { resources } if resources > 0 => {
                seed_resource_page(view, resources, cx)?;
            }
            MountLibrary::Unbacked { .. } => {}
            MountLibrary::Opened(_) => view
                .library
                .update(cx, |library, cx| library.start_library_watcher(window, cx)),
        }
        if view.route(cx) != plan.route {
            view.set_route(plan.route, window, cx);
        }
        if let Some(project_id) = &plan.project {
            view.show_project(project_id.clone(), window, cx);
        }
        Ok(())
    });
    let frame = cx.new(|cx| AppFrame::new(shell.clone(), cx));
    let root = cx.new(|cx| {
        let background = SidebarSurfaceMode::Solid.window_background(cx.theme().background);
        Root::new(frame, window, cx).bg(background)
    });
    (root, shell, catalog.and(shown))
}

/// Wraps an existing [`KitlingDesktop`] shell inside a fresh [`Root`] on `window` without
/// re-seeding or re-opening the Library (used when moving the live shell to a resized offscreen
/// window).
pub fn wrap_shell(
    shell: Entity<KitlingDesktop>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Root> {
    crate::shell::editor_lifecycle::register_window(&shell, window, cx);
    let frame = cx.new(|cx| AppFrame::new(shell, cx));
    cx.new(|cx| {
        let background = SidebarSurfaceMode::Solid.window_background(cx.theme().background);
        Root::new(frame, window, cx).bg(background)
    })
}

/// Opens `url` in `shell` as the app opens a URL the system hands it.
///
/// An approval link shows where its decision is made once the Library is read, a Discover link
/// shows its entry's page once the directory is read, and anything else is dropped.
pub fn open_url(shell: &Entity<KitlingDesktop>, url: String, window: &mut Window, cx: &mut App) {
    use crate::shell::approval_links::{AppLink, app_links};
    for link in app_links(vec![url]) {
        if let AppLink::SharedSkill(path) = link {
            // The sheet is a dialog, which needs the window's root in place: after this mount.
            let library = shell.read(cx).library.clone();
            window.defer(cx, move |window, cx| {
                library.update(cx, |library, cx| {
                    library
                        .install()
                        .clone()
                        .update(cx, |flow, cx| flow.open_archive_sheet(&path, window, cx));
                });
            });
            continue;
        }
        shell.update(cx, |shell, cx| match link {
            AppLink::Approval(link) => shell.open_approval_link(link, window, cx),
            AppLink::Discover(link) => shell.open_discover_link(link, window, cx),
            AppLink::SharedSkill(_) => {}
        });
    }
}

/// Applies `preference` to `window` live, as Settings does when switching Light/Dark theme.
pub fn set_theme(preference: ThemePreference, window: &mut Window, cx: &mut App) {
    crate::routes::settings::settings_route::SettingsRoute::apply_theme(preference, window, cx);
}

/// Returns the active route currently displayed by `shell`.
#[must_use]
pub fn current_route(shell: &Entity<KitlingDesktop>, cx: &App) -> Route {
    shell.read(cx).route(cx)
}

/// Switches `shell` to `route`, updating the active view and navigation state.
pub fn set_route(shell: &Entity<KitlingDesktop>, route: Route, window: &mut Window, cx: &mut App) {
    shell.update(cx, |view, cx| view.set_route(route, window, cx));
}

/// Stops the process-owned registration of the Library `shell` shows, as switching Library
/// does.
///
/// Closing a window alone keeps it registered (the app keeps serving it), and a copy of
/// the same Library (the next scenario's) is refused while the original is registered.
pub fn release_library(shell: &Entity<KitlingDesktop>, cx: &mut App) {
    let library = shell.read(cx).library.clone();
    let session = library.read(cx).session().clone();
    session.update(cx, |session, _| session.switch_library());
}

/// What the verify sandbox shows in place of the CLI socket's path in Settings › Agent access.
/// Never set in the app.
///
/// The real path names the run's sandbox (hashed into the socket's name) and this Mac's
/// temporary folder, so showing it would make every Agent access screenshot differ.
pub struct ShownSocketPath(pub &'static str);

impl gpui::Global for ShownSocketPath {}

#[cfg(test)]
#[path = "mount_tests.rs"]
mod tests;
