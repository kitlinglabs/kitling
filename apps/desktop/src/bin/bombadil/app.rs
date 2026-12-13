//! Kitling implementation of [`bombadil_gpui::app::BombadilApp`] with grey-box observations
//! (`route`, `library_counts`, `rule_violations`, `logs`) and Kitling custom actions (`SetFault`,
//! `ClearFaults`, `SetTheme`, `SetRoute`, `OpenUrl`).

use crate::sandbox::{BaseSeed, SandboxPaths};
use anyhow::{Context as _, Result, bail};
use bombadil_gpui::action::{Action, StepMode};
use bombadil_gpui::app::{ActionOutcome, BombadilApp, Mounted};
use bombadil_gpui::screenshot::{ContactSheetFrames, downscale_logical, stitch_contact_sheet};
use bombadil_gpui::session::Session;
use clap::{Args, ValueEnum};
use desktop_app::navigation::Route;
use desktop_app::preferences::ThemePreference;
use desktop_app::verify_faults::{ReadFault, VerifyFaults};
use desktop_features::shell::desktop_shell::KitlingDesktop;
use desktop_features::verify::mount::{self, MountLibrary, MountPlan};
use gpui::{App, AssetSource, Bounds, Entity, Pixels, Size, Window, point, px, size};
use gpui_component::Root;
use gpui_kit_assets::Assets as ComponentAssets;
use gpui_verify::execute::frame_nodes;
use gpui_verify::frame::{FrameNode, contradiction_failures, naming_failures, rule_failures};
use gpui_verify::logs::LogCapture;
use image::RgbaImage;
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::cell::RefCell;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use storage::library_store::LibraryStore;

#[derive(RustEmbed)]
#[folder = "assets"]
#[exclude = "*.DS_Store"]
#[exclude = "*.mjs"]
#[exclude = "*.md"]
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path.is_empty() {
            return Ok(None);
        }
        if let Some(asset) = Self::get(path) {
            return Ok(Some(asset.data));
        }
        ComponentAssets.load(path)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        let mut assets: Vec<gpui::SharedString> = Self::iter()
            .filter(|entry| entry.starts_with(path))
            .map(gpui::SharedString::from)
            .collect();
        assets.extend(ComponentAssets.list(path)?);
        assets.sort();
        assets.dedup();
        Ok(assets)
    }
}

/// Initial or toggled appearance theme.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    #[default]
    Light,
    Dark,
}

impl ThemeChoice {
    #[must_use]
    pub const fn preference(self) -> ThemePreference {
        match self {
            Self::Light => ThemePreference::Light,
            Self::Dark => ThemePreference::Dark,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

/// Named viewport width presets matching Kitling's responsive breakpoints.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum WidthChoice {
    Compact,
    #[default]
    Regular,
}

impl WidthChoice {
    #[must_use]
    pub const fn dimensions(self) -> (f32, f32) {
        match self {
            Self::Compact => (720.0, 800.0),
            Self::Regular => (1280.0, 800.0),
        }
    }

    #[must_use]
    pub const fn size(self) -> Size<Pixels> {
        let (w, h) = self.dimensions();
        size(px(w), px(h))
    }
}

/// Serializable route name for CLI flags and Bombadil custom actions.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum RouteChoice {
    Setup,
    #[default]
    #[serde(alias = "resources")]
    #[value(alias = "resources")]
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

impl RouteChoice {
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

/// Kitling-specific custom actions accepted by [`KitlingBombadil`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum KitlingAction {
    /// Replace active [`VerifyFaults`] with `faults`.
    SetFaults { faults: Vec<ReadFault> },
    /// Clear all injected read/mutation faults.
    ClearFaults,
    /// Switch between Light and Dark theme live without remounting.
    SetTheme { theme: ThemeChoice },
    /// Navigate directly to a top-level route.
    SetRoute { route: RouteChoice },
    /// Open a Kitling URL (`kitling://...` approval/discover link).
    OpenUrl { url: String },
}

/// The launch flags `serve`, `session start`, and the session daemon share.
#[derive(Clone, Debug, Args)]
pub struct LaunchArgs {
    /// The sandbox's starting state.
    #[arg(long, value_enum, default_value_t = BaseSeed::Library)]
    pub seed: BaseSeed,
    /// The Library `--seed library-copy` copies into the sandbox.
    #[arg(long, required_if_eq("seed", "library-copy"))]
    pub library_copy: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = RouteChoice::Skills)]
    pub route: RouteChoice,
    #[arg(long, value_enum, default_value_t = ThemeChoice::Light)]
    pub theme: ThemeChoice,
    #[arg(long, value_enum, default_value_t = WidthChoice::Regular)]
    pub width: WidthChoice,
}

impl LaunchArgs {
    /// The launch of a session in the admitted `sandbox`.
    #[must_use]
    pub const fn config(&self, sandbox: SandboxPaths) -> LaunchConfig {
        LaunchConfig {
            sandbox,
            seed: self.seed,
            route: self.route,
            theme: self.theme,
            width: self.width,
        }
    }

    /// Appends these flags to `cmd`, spelled as clap parses them.
    pub fn forward(&self, cmd: &mut Command) {
        for (flag, value) in [
            ("--seed", self.seed.to_possible_value()),
            ("--route", self.route.to_possible_value()),
            ("--theme", self.theme.to_possible_value()),
            ("--width", self.width.to_possible_value()),
        ] {
            // Every launch value has a spelling: none is skipped on the command line.
            if let Some(value) = value {
                cmd.arg(flag).arg(value.get_name());
            }
        }
        if let Some(copy) = &self.library_copy {
            cmd.arg("--library-copy").arg(copy);
        }
    }
}

/// Launch options for [`KitlingBombadil`].
#[derive(Clone, Debug)]
pub struct LaunchConfig {
    pub sandbox: SandboxPaths,
    pub seed: BaseSeed,
    pub route: RouteChoice,
    pub theme: ThemeChoice,
    pub width: WidthChoice,
}

/// Kitling mounted inside `bombadil-gpui`.
pub struct KitlingBombadil {
    config: LaunchConfig,
    shell: Option<Entity<KitlingDesktop>>,
    active_faults: Vec<ReadFault>,
    theme: ThemeChoice,
    logs: Option<LogCapture>,
    /// The sandbox's Library as `library_counts` reads it: opened once, on the first
    /// observation that finds its database, or why it could not be.
    counts: RefCell<Option<Result<LibraryStore, String>>>,
}

impl KitlingBombadil {
    #[must_use]
    pub const fn new(config: LaunchConfig, logs: Option<LogCapture>) -> Self {
        let theme = config.theme;
        Self {
            config,
            shell: None,
            active_faults: Vec::new(),
            theme,
            logs,
            counts: RefCell::new(None),
        }
    }

    #[must_use]
    pub const fn theme(&self) -> ThemeChoice {
        self.theme
    }

    /// How many Resources, Prompts, and Contexts the sandbox's Library holds, or why they can't
    /// be read; `None` when the seed opens no Library.
    fn library_counts(&self) -> Option<Value> {
        if self.config.seed == BaseSeed::Empty {
            return None;
        }
        let mut counts = self.counts.borrow_mut();
        if counts.is_none() {
            let library = &self.config.sandbox.library;
            // Opening would create a missing database; the shell has not made it yet.
            if !LibraryStore::database_path(library).is_file() {
                return Some(json!({ "error": "the Library has no database yet" }));
            }
            *counts = Some(LibraryStore::open(library).map_err(|error| error.to_string()));
        }
        let read = match counts.as_mut()? {
            Ok(store) => page_counts(store).map_err(|error| error.to_string()),
            Err(error) => Err(error.clone()),
        };
        Some(read.unwrap_or_else(|error| json!({ "error": error })))
    }
}

fn page_counts(store: &mut LibraryStore) -> Result<Value, storage::LibraryError> {
    let resources = store
        .indexed_resource_page(
            &engine::queries::ResourcePageRequest::new(0, 1, "", None),
            None,
        )?
        .total_count;
    let content = engine::content::ContentPageRequest {
        query: String::new(),
        offset: 0,
        limit: 1,
    };
    Ok(json!({
        "resources": resources,
        "prompts": store.prompt_page(&content)?.total_count,
        "contexts": store.context_collection_page(&content)?.total_count,
    }))
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct KitlingAppError(String);

impl BombadilApp for KitlingBombadil {
    type Root = Root;
    type CustomAction = KitlingAction;
    type Error = KitlingAppError;

    fn name(&self) -> &'static str {
        "kitling"
    }

    fn assets(&self) -> Arc<dyn AssetSource> {
        Arc::new(AppAssets)
    }

    fn initial_size(&self) -> Size<Pixels> {
        self.config.width.size()
    }

    fn prepare(&mut self, cx: &mut App) -> Result<(), Self::Error> {
        mount::prepare_app(
            desktop_app::host::Host::inert(),
            &self.config.sandbox.home,
            cx,
        )
        .map_err(|error| KitlingAppError(error.to_string()))
    }

    fn mount(&mut self, window: &mut Window, cx: &mut App) -> Mounted<Self::Root, Self::Error> {
        let route = if self.config.seed == BaseSeed::FirstRun {
            Route::Setup
        } else {
            self.config.route.route()
        };
        let library = match self.config.seed {
            BaseSeed::Empty => MountLibrary::Unbacked { resources: 0 },
            BaseSeed::Library | BaseSeed::FirstRun | BaseSeed::Damaged | BaseSeed::LibraryCopy => {
                MountLibrary::Opened(self.config.sandbox.library.clone())
            }
        };
        let plan = MountPlan {
            route,
            library,
            theme: self.theme.preference(),
            faults: self.active_faults.clone(),
            picks: false,
            project: None,
        };
        let (root, shell, seeded) = mount::app_root(&plan, window, cx);
        self.shell = Some(shell);
        Mounted {
            root,
            ready: seeded.map_err(|error| KitlingAppError(error.to_string())),
        }
    }

    fn remount(&mut self, window: &mut Window, cx: &mut App) -> Mounted<Self::Root, Self::Error> {
        if let Some(shell) = self.shell.clone() {
            mount::set_theme(self.theme.preference(), window, cx);
            return Mounted::ok(mount::wrap_shell(shell, window, cx));
        }
        self.mount(window, cx)
    }

    fn unmount(&mut self, cx: &mut App) {
        if let Some(shell) = self.shell.take() {
            mount::release_library(&shell, cx);
        }
    }

    fn observe_extra(&self, window: &Window, cx: &App) -> Option<Value> {
        let route = self
            .shell
            .as_ref()
            .map(|shell| format!("{:?}", mount::current_route(shell, cx)).to_lowercase());
        let nodes = frame_nodes(window);
        let viewport = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
        let mut violations: Vec<Value> = rule_failures(&nodes, viewport)
            .into_iter()
            .chain(naming_failures(&nodes))
            .chain(contradiction_failures(&nodes, is_empty_state))
            .map(|failure| {
                json!({
                    "expectation": failure.expectation,
                    "actual": failure.actual,
                })
            })
            .collect();
        violations.sort_by(|a, b| a["expectation"].as_str().cmp(&b["expectation"].as_str()));

        let logs = self.logs.as_ref().map_or_default(LogCapture::take);
        let (errors, warns): (Vec<String>, Vec<String>) = logs
            .into_iter()
            .partition(|line| line.starts_with("ERROR "));

        Some(json!({
            "route": route,
            "theme": self.theme.as_str(),
            "active_faults": self.active_faults,
            "library_counts": self.library_counts(),
            "rule_violations": violations,
            "logs": {
                "errors": errors,
                "warns": warns,
            },
        }))
    }

    fn apply_custom(
        &mut self,
        action: Self::CustomAction,
        window: &mut Window,
        cx: &mut App,
    ) -> ActionOutcome {
        match action {
            KitlingAction::SetFaults { faults } => {
                self.active_faults.clone_from(&faults);
                VerifyFaults::install(cx, &faults);
            }
            KitlingAction::ClearFaults => {
                self.active_faults.clear();
                VerifyFaults::install(cx, &[]);
            }
            KitlingAction::SetTheme { theme } => {
                self.theme = theme;
                mount::set_theme(theme.preference(), window, cx);
            }
            KitlingAction::SetRoute { route } => {
                let Some(shell) = &self.shell else {
                    return ActionOutcome::NotApplied("shell not mounted".to_owned());
                };
                mount::set_route(shell, route.route(), window, cx);
            }
            KitlingAction::OpenUrl { url } => {
                let Some(shell) = &self.shell else {
                    return ActionOutcome::NotApplied("shell not mounted".to_owned());
                };
                mount::open_url(shell, url, window, cx);
            }
        }
        ActionOutcome::Applied
    }
}

fn is_empty_state(node: &FrameNode) -> bool {
    node.role == Some(gpui::Role::Status)
        && (node.id == "empty" || node.id.ends_with("-empty") || node.id.ends_with("-empty-state"))
}

/// Captures a 2×2 contact sheet (`light/dark` × `regular/compact`) of the current live state,
/// downscaled to 1× logical pixels, then restores the session's theme and viewport size, even
/// when a capture failed. A failed restore is reported.
pub fn capture_contact_sheet(session: &mut Session<KitlingBombadil>) -> Result<RgbaImage> {
    if !session.can_capture() {
        bail!("a contact sheet needs an offscreen GPU session; start one without --headless");
    }
    let theme = session.app().theme();
    let [width, height] = session.root_viewport()?;
    let scale = session.scale_factor()?;
    let frames = capture_variants(session, scale);
    let restored = resize_to(session, width, height).and_then(|()| {
        apply(
            session,
            Action::Custom {
                action: KitlingAction::SetTheme { theme },
                step: StepMode::default(),
            },
        )
    });
    match (frames, restored) {
        (Ok(frames), Ok(())) => Ok(stitch_contact_sheet(&frames)),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(restore)) => {
            Err(restore.context("restore the session after the contact sheet"))
        }
        (Err(error), Err(restore)) => {
            Err(error.context(format!("restoring the session also failed: {restore:#}")))
        }
    }
}

fn capture_variants(
    session: &mut Session<KitlingBombadil>,
    scale: f32,
) -> Result<ContactSheetFrames> {
    let mut capture = |theme: ThemeChoice, width: WidthChoice| -> Result<RgbaImage> {
        let (w, h) = width.dimensions();
        resize_to(session, w, h)?;
        apply(
            session,
            Action::Custom {
                action: KitlingAction::SetTheme { theme },
                step: StepMode::default(),
            },
        )?;
        let image = session
            .capture_rgba()?
            .context("the offscreen session returned no screenshot")?;
        Ok(downscale_logical(&image, scale))
    };
    // Grouped by width, so the window is resized only once between them.
    let light_regular = capture(ThemeChoice::Light, WidthChoice::Regular)?;
    let dark_regular = capture(ThemeChoice::Dark, WidthChoice::Regular)?;
    let dark_compact = capture(ThemeChoice::Dark, WidthChoice::Compact)?;
    let light_compact = capture(ThemeChoice::Light, WidthChoice::Compact)?;
    Ok(ContactSheetFrames {
        light_regular,
        light_compact,
        dark_regular,
        dark_compact,
    })
}

/// Resizes the root window to `width` × `height` unless it already is.
fn resize_to(session: &mut Session<KitlingBombadil>, width: f32, height: f32) -> Result<()> {
    let [current_width, current_height] = session.root_viewport()?;
    if (current_width - width).abs() <= 0.5 && (current_height - height).abs() <= 0.5 {
        return Ok(());
    }
    apply(
        session,
        Action::Resize {
            width,
            height,
            step: StepMode::default(),
        },
    )
}

/// Steps `action`, failing when the session did not apply it.
fn apply(session: &mut Session<KitlingBombadil>, action: Action<KitlingAction>) -> Result<()> {
    let described = format!("{action:?}");
    let output = session.step(action)?;
    if let Some(reason) = output.outcome.not_applied_reason() {
        bail!("{described} was not applied: {reason}");
    }
    Ok(())
}
