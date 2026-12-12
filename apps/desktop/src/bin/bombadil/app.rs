//! Kitling implementation of [`bombadil_gpui::app::BombadilApp`] with grey-box observations
//! (`route`, `library_counts`, `rule_violations`, `logs`) and Kitling custom actions (`SetFault`,
//! `ClearFaults`, `SetTheme`, `SetRoute`, `OpenUrl`).

use crate::sandbox::{BaseSeed, SandboxPaths};
use anyhow::{Result, anyhow};
use bombadil_gpui::app::{ActionOutcome, BombadilApp, Mounted};
use bombadil_gpui::screenshot::{ContactSheetFrames, downscale_logical, stitch_contact_sheet};
use bombadil_gpui::session::Session;
use clap::ValueEnum;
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
use std::sync::Arc;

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
        }
    }

    #[must_use]
    pub const fn theme(&self) -> ThemeChoice {
        self.theme
    }

    fn library_counts(&self) -> Option<Value> {
        if matches!(self.config.seed, BaseSeed::Empty | BaseSeed::Damaged) {
            return None;
        }
        let mut store =
            storage::library_store::LibraryStore::open(&self.config.sandbox.library).ok()?;
        let resource_req = engine::queries::ResourcePageRequest::new(0, 1, "", None);
        let resources = store
            .indexed_resource_page(&resource_req, None)
            .ok()
            .map(|page| page.total_count);
        let content_req = engine::content::ContentPageRequest {
            query: String::new(),
            offset: 0,
            limit: 1,
        };
        let prompts = store
            .prompt_page(&content_req)
            .ok()
            .map(|page| page.total_count);
        let contexts = store
            .context_collection_page(&content_req)
            .ok()
            .map(|page| page.total_count);
        Some(json!({
            "resources": resources,
            "prompts": prompts,
            "contexts": contexts,
        }))
    }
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
/// downscaled to 1× logical pixels, and restores the session's original theme and viewport size.
pub fn capture_contact_sheet(session: &mut Session<KitlingBombadil>) -> Result<RgbaImage> {
    let original_theme = session.app().theme();
    let [orig_w, orig_h] = session.root_viewport()?;
    let scale = session.scale_factor()?;

    let capture_variant = |session: &mut Session<KitlingBombadil>,
                           theme: ThemeChoice,
                           width: WidthChoice|
     -> Result<RgbaImage> {
        let (w, h) = width.dimensions();
        let [cur_w, cur_h] = session.root_viewport()?;
        if (cur_w - w).abs() > 0.5 || (cur_h - h).abs() > 0.5 {
            let _ = session.step(bombadil_gpui::action::Action::Resize {
                width: w,
                height: h,
                step: bombadil_gpui::action::StepMode::default(),
            })?;
        }
        let _ = session.step(bombadil_gpui::action::Action::Custom {
            action: KitlingAction::SetTheme { theme },
            step: bombadil_gpui::action::StepMode::default(),
        })?;
        let img = session
            .capture_rgba()?
            .ok_or_else(|| anyhow!("contact sheet requires an offscreen GPU session"))?;
        Ok(downscale_logical(&img, scale))
    };

    // Group by width so we only resize once (regular -> compact -> original).
    let light_regular = capture_variant(session, ThemeChoice::Light, WidthChoice::Regular)?;
    let dark_regular = capture_variant(session, ThemeChoice::Dark, WidthChoice::Regular)?;
    let dark_compact = capture_variant(session, ThemeChoice::Dark, WidthChoice::Compact)?;
    let light_compact = capture_variant(session, ThemeChoice::Light, WidthChoice::Compact)?;
    let frames = ContactSheetFrames {
        light_regular,
        light_compact,
        dark_regular,
        dark_compact,
    };

    // Restore session state cleanly so interactive exploration continues uninterrupted.
    let [cur_w, cur_h] = session.root_viewport()?;
    if (cur_w - orig_w).abs() > 0.5 || (cur_h - orig_h).abs() > 0.5 {
        let _ = session.step(bombadil_gpui::action::Action::Resize {
            width: orig_w,
            height: orig_h,
            step: bombadil_gpui::action::StepMode::default(),
        });
    }
    let _ = session.step(bombadil_gpui::action::Action::Custom {
        action: KitlingAction::SetTheme {
            theme: original_theme,
        },
        step: bombadil_gpui::action::StepMode::default(),
    });
    Ok(stitch_contact_sheet(&frames))
}
