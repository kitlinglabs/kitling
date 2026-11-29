//! Process-owned macOS menu-bar host.
//!
//! The status item is deliberately kept outside the GPUI view tree. It is created on the
//! application thread, forwards menu events through a bounded channel, and lets the foreground
//! GPUI app dispatch existing actions. The library engine remains unaware of `AppKit` or tray
//! library types.

use gpui::{
    App, BorrowAppContext, Global, Subscription, SystemNotification, SystemNotificationAction,
    SystemNotificationResponse, Task, ThermalState,
};
use std::path::PathBuf;

use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

use crate::actions::{NewResource, Quit, RefreshStatus, ShowResources, ShowSettings};
use crate::features::library_unavailable::UnavailableScreen;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::{LibrarySubscription, LibrarySubscriptionInterest};
use runtime::errors::SupervisorError;
use runtime::outcomes::LibraryStatusUpdate;

/// Why the menu-bar host could not install or bind its Library.
#[derive(Debug, thiserror::Error)]
pub enum MenuBarError {
    /// The native status menu could not be built.
    #[error("could not build the Kitling menu-bar menu: {0}")]
    Menu(String),
    /// The bundled menu-bar icon could not be decoded.
    #[error("could not load the Kitling menu-bar icon: {0}")]
    Icon(String),
    /// The native status item could not be created.
    #[error("could not create the Kitling status item: {0}")]
    StatusItem(String),
    /// The supervisor could not register the Library for status updates.
    #[error(transparent)]
    Library(#[from] SupervisorError),
}

const OPEN_ID: &str = "kitling.menu.open";
const NEW_RESOURCE_ID: &str = "kitling.menu.new-resource";
const REFRESH_ID: &str = "kitling.menu.refresh";
const SETTINGS_ID: &str = "kitling.menu.settings";
const QUIT_ID: &str = "kitling.menu.quit";

fn ensure_window(data_root: Option<&PathBuf>, fresh_library: bool, cx: &mut App) -> bool {
    if !cx.windows().is_empty() {
        cx.activate(true);
        return true;
    }
    match crate::shell::app_window::open_main_window(data_root.cloned(), fresh_library, cx) {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(error = %error, "failed to open Kitling window from the menu bar");
            false
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MenuBarAction {
    Open,
    NewResource,
    Refresh,
    Settings,
    Quit,
}

/// Small host-level state used to gate notifications. A refresh that leaves the same problem in
/// place must not repeatedly interrupt the user; only a transition into attention is notable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NotificationSnapshot {
    /// Everything that needs attention, interrupted changes included.
    attention_count: usize,
    /// Interrupted changes waiting for review, a part of `attention_count`.
    recovery_count: usize,
    has_error: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SparseNotification {
    /// Attention rose from nothing to what `NotificationSnapshot` counts.
    AttentionRaised(NotificationSnapshot),
    HostErrorRaised,
}

/// The notification a move from `previous` to `next` raises: one only on a rise into attention
/// or into an error. The first status after the Library binds (`previous` is `None`) only sets
/// the baseline: what needed attention before this launch was already there, and the window
/// shows it.
const fn sparse_notification(
    previous: Option<NotificationSnapshot>,
    next: NotificationSnapshot,
) -> Option<SparseNotification> {
    let Some(previous) = previous else {
        return None;
    };
    if !previous.has_error && next.has_error {
        Some(SparseNotification::HostErrorRaised)
    } else if previous.attention_count == 0 && next.attention_count > 0 && !next.has_error {
        Some(SparseNotification::AttentionRaised(next))
    } else {
        None
    }
}

/// The status menu, top to bottom; `None` is a separator. Opening Kitling comes first.
const STATUS_MENU: [Option<(MenuBarAction, &str)>; 7] = [
    Some((MenuBarAction::Open, "Open Kitling")),
    None,
    Some((MenuBarAction::NewResource, "New Resource")),
    Some((MenuBarAction::Refresh, "Refresh")),
    None,
    Some((MenuBarAction::Settings, "Settings")),
    Some((MenuBarAction::Quit, "Quit Kitling")),
];

impl MenuBarAction {
    const fn id(self) -> &'static str {
        match self {
            Self::Open => OPEN_ID,
            Self::NewResource => NEW_RESOURCE_ID,
            Self::Refresh => REFRESH_ID,
            Self::Settings => SETTINGS_ID,
            Self::Quit => QUIT_ID,
        }
    }

    fn from_menu_event(event: &MenuEvent) -> Option<Self> {
        match event.id().as_ref() {
            OPEN_ID => Some(Self::Open),
            NEW_RESOURCE_ID => Some(Self::NewResource),
            REFRESH_ID => Some(Self::Refresh),
            SETTINGS_ID => Some(Self::Settings),
            QUIT_ID => Some(Self::Quit),
            _ => None,
        }
    }
}

/// How often the menu bar tries again to open a Library another copy of Kitling owns, when no
/// window is open to do it.
const IN_USE_RETRY: std::time::Duration = std::time::Duration::from_secs(10);

/// Process-lifetime host for the `Kitling` status item.
pub struct MenuBarHost {
    tray_icon: tray_icon::TrayIcon,
    menu: Menu,
    refresh_item: MenuItem,
    /// The first entry while the Library can't be opened, saying why; out of the menu otherwise.
    unavailable_item: MenuItem,
    unavailable_separator: PredefinedMenuItem,
    /// Why the Library can't be opened, once the last open failed.
    unavailable: Option<UnavailableScreen>,
    library: Option<PathBuf>,
    fresh_library: bool,
    status_subscription: Option<LibrarySubscription>,
    status_task: Option<Task<()>>,
    notification_snapshot: Option<NotificationSnapshot>,
    thermal_subscription: Option<Subscription>,
    _event_task: Task<()>,
}

impl Global for MenuBarHost {}

impl MenuBarHost {
    /// Activates the open window, or opens one for the host's Library. `false` when no window
    /// could be opened.
    fn ensure_host_window(cx: &mut App) -> bool {
        let (data_root, fresh_library) = {
            let host = cx.global::<Self>();
            (host.library.clone(), host.fresh_library)
        };
        ensure_window(data_root.as_ref(), fresh_library, cx)
    }

    /// Opens the main window from the tray-only state and replays `action` in it. When a window
    /// is already open the action was dispatched to it first, so this fallback does nothing.
    pub fn open_window_for(action: &dyn gpui::Action, cx: &mut App) {
        if !cx.windows().is_empty() {
            return;
        }
        if !cx.has_global::<Self>() {
            return;
        }
        if Self::ensure_host_window(cx) {
            cx.dispatch_action(action);
        }
    }

    /// Brings the window forward (opening one from the tray-only state) and dispatches `action`
    /// in it, through its shell when it was already open (see
    /// [`crate::shell::editor_lifecycle::dispatch_to_shell`]). Without the menu-bar host, an
    /// open window is used; with none, nothing happens.
    pub(crate) fn show_in_window(action: &dyn gpui::Action, cx: &mut App) {
        let was_open = !cx.windows().is_empty();
        let shown = if cx.has_global::<Self>() {
            Self::ensure_host_window(cx)
        } else if was_open {
            cx.activate(true);
            true
        } else {
            false
        };
        if !shown {
            tracing::warn!("no Kitling window to open a link in");
        } else if was_open {
            crate::shell::editor_lifecycle::dispatch_to_shell(action, cx);
        } else {
            // A window opened just now has not drawn, so the shell can't be reached yet.
            cx.dispatch_action(action);
        }
    }

    pub fn fresh_library_for_next_window(cx: &App) -> bool {
        cx.has_global::<Self>() && cx.global::<Self>().fresh_library
    }

    pub fn mark_window_opened(cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.update_global::<Self, _>(|host, _| host.fresh_library = false);
        }
    }

    /// Installs the status item once and starts forwarding its actions to GPUI.
    ///
    /// # Errors
    ///
    /// Returns [`MenuBarError`] when the status menu or item could not be built.
    pub fn install(
        data_root: Option<PathBuf>,
        fresh_library: bool,
        cx: &mut App,
    ) -> Result<(), MenuBarError> {
        if cx.has_global::<Self>() {
            return Ok(());
        }
        // This also runs for platform logout/termination, where the explicit Quit action is
        // bypassed. GPUI runs every quit observer before it polls any shutdown future, so host
        // event delivery stops before the supervisor closes admission and drains its tasks.
        cx.on_app_quit(|cx| {
            Self::prepare_for_quit(cx);
            async {}
        })
        .detach();

        let (sender, receiver) = async_channel::bounded(8);
        MenuEvent::set_event_handler(Some(move |event| {
            if let Some(action) = MenuBarAction::from_menu_event(&event) {
                let _ = sender.try_send(action);
            }
        }));
        let (menu, refresh_item) = Self::build_menu()?;
        let tray_icon = Self::build_status_item(menu.clone())?;
        let event_task = Self::spawn_event_pump(receiver, cx);

        cx.on_system_notification_response(|response, cx| {
            route_notification_response(&response, cx);
        });

        let thermal_subscription = Self::follow_thermal_state(cx);

        cx.set_global(Self {
            tray_icon,
            menu,
            refresh_item,
            unavailable_item: MenuItem::new("", false, None),
            unavailable_separator: PredefinedMenuItem::separator(),
            unavailable: None,
            library: None,
            status_subscription: None,
            status_task: None,
            notification_snapshot: None,
            thermal_subscription: Some(thermal_subscription),
            fresh_library,
            _event_task: event_task,
        });
        if data_root.is_none() {
            cx.global::<Self>().refresh_item.set_enabled(false);
        }
        if let Some(data_root) = data_root {
            Self::bind_library(&data_root, cx);
        }
        Ok(())
    }

    /// The status menu and its Refresh item, which is disabled while no Library is chosen.
    fn build_menu() -> Result<(Menu, MenuItem), MenuBarError> {
        let menu = Menu::new();
        let mut refresh_item = None;
        for entry in STATUS_MENU {
            let appended = match entry {
                Some((action, label)) => {
                    let item = MenuItem::with_id(action.id(), label, true, None);
                    let appended = menu.append(&item);
                    if action == MenuBarAction::Refresh {
                        refresh_item = Some(item);
                    }
                    appended
                }
                None => menu.append(&PredefinedMenuItem::separator()),
            };
            appended.map_err(|error| MenuBarError::Menu(error.to_string()))?;
        }
        let refresh_item = refresh_item
            .ok_or_else(|| MenuBarError::Menu("the status menu has no Refresh item".into()))?;
        Ok((menu, refresh_item))
    }

    fn build_status_item(menu: Menu) -> Result<TrayIcon, MenuBarError> {
        TrayIconBuilder::new()
            .with_icon(status_icon()?)
            .with_icon_as_template(true)
            .with_tooltip("Kitling")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(true)
            .build()
            .map_err(|error| MenuBarError::StatusItem(error.to_string()))
    }

    /// Carries out the menu actions the native event handler forwards, on the GPUI thread.
    fn spawn_event_pump(receiver: async_channel::Receiver<MenuBarAction>, cx: &App) -> Task<()> {
        cx.spawn(async move |cx| {
            while let Ok(action) = receiver.recv().await {
                cx.update(|cx| match action {
                    MenuBarAction::Open => {
                        Self::ensure_host_window(cx);
                    }
                    MenuBarAction::NewResource => {
                        if Self::ensure_host_window(cx) {
                            cx.dispatch_action(&NewResource);
                        }
                    }
                    MenuBarAction::Refresh => {
                        let library = cx
                            .global::<Self>()
                            .status_subscription
                            .as_ref()
                            .map(|subscription| subscription.library_id().clone());
                        if let Some(library) = library {
                            let _ = cx
                                .global::<ApplicationSupervisor>()
                                .handle()
                                .request_refresh(&library);
                        }
                        cx.dispatch_action(&RefreshStatus);
                    }
                    MenuBarAction::Settings => {
                        if Self::ensure_host_window(cx) {
                            cx.dispatch_action(&ShowSettings);
                        }
                    }
                    MenuBarAction::Quit => cx.dispatch_action(&Quit),
                });
            }
        })
    }

    /// Tells the supervisor whether the Mac is thermally constrained, now and as that changes.
    fn follow_thermal_state(cx: &App) -> Subscription {
        let constrained = |cx: &App| {
            matches!(
                cx.thermal_state(),
                ThermalState::Fair | ThermalState::Serious | ThermalState::Critical
            )
        };
        cx.global::<ApplicationSupervisor>()
            .handle()
            .set_energy_constrained(constrained(cx));
        cx.on_thermal_state_change(move |cx| {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .set_energy_constrained(constrained(cx));
        })
    }

    /// Stops host-owned event delivery before the application quits.
    ///
    /// The opt-in `LaunchAgent` is intentionally preserved here: it represents the user's next
    /// login preference, not a keep-alive process. Disabling that preference is the only path
    /// that removes the user `LaunchAgent`.
    pub fn prepare_for_quit(cx: &mut App) {
        MenuEvent::set_event_handler::<fn(MenuEvent)>(None);
        if cx.has_global::<Self>() {
            cx.update_global::<Self, _>(|host, _| {
                host.status_subscription = None;
                host.status_task = None;
                host.thermal_subscription = None;
            });
        }
    }

    /// Binds the status projection to a process-owned library registration.
    ///
    /// Registration opens the Library off the foreground; the status task starts once it
    /// settles, and a failure is logged (the window reports its own registration failures).
    pub(crate) fn bind_library(data_root: &std::path::Path, cx: &mut App) {
        // Test windows run without the process's menu-bar host.
        if !cx.has_global::<Self>() {
            return;
        }
        let handle = cx.global::<ApplicationSupervisor>().handle();
        let already_bound = cx
            .global::<Self>()
            .library
            .as_deref()
            .is_some_and(|library| library == data_root);
        if already_bound {
            return;
        }
        let registration = handle.register_library_with_interest(
            cx,
            data_root,
            LibrarySubscriptionInterest::STATUS,
        );
        let current = data_root.to_path_buf();
        let bound = current.clone();
        let status_task = cx.spawn(async move |cx| {
            let subscription = match registration.await {
                Ok(subscription) => subscription,
                Err(error) => {
                    tracing::warn!(%error, "could not bind the Library to the menu bar");
                    let screen = UnavailableScreen::for_error(&error);
                    cx.update_global::<Self, _>(|host, cx| {
                        if host.library.as_ref() == Some(&bound) {
                            host.library = None;
                            host.show_unavailable(Some(screen), cx);
                        }
                    });
                    // With no window to wait for it, the menu bar opens it again itself.
                    if screen == UnavailableScreen::InUse {
                        cx.background_executor().timer(IN_USE_RETRY).await;
                        cx.update(|cx| {
                            let waiting = cx.global::<Self>().library.is_none()
                                && cx.global::<Self>().unavailable
                                    == Some(UnavailableScreen::InUse);
                            if waiting && cx.windows().is_empty() {
                                Self::bind_library(&bound, cx);
                            }
                        });
                    }
                    return;
                }
            };
            let mailbox = subscription.mailbox();
            cx.update_global::<Self, _>(|host, cx| {
                // The registration's empty model is no status yet; the first delivery sets the
                // notification baseline.
                host.refresh_item.set_enabled(true);
                host.status_subscription = Some(subscription);
                host.show_unavailable(None, cx);
            });
            // A status-only subscription's deliveries carry nothing but status.
            while let Some(update) = mailbox.recv().await.and_then(|delivery| delivery.status) {
                cx.update_global::<Self, _>(|host, cx| {
                    if let Some(notification) = host.apply_read_model_update(&update) {
                        crate::shell::editor_lifecycle::announce_unless_setup(notification, cx);
                    }
                });
            }
        });
        cx.update_global::<Self, _>(|host, _| {
            host.status_subscription = None;
            host.library = Some(current);
            host.notification_snapshot = None;
            host.status_task = Some(status_task);
        });
    }

    /// Says in the status item why the Library can't be opened, or stops saying it: a mark on
    /// the icon, the cause as the menu's first entry, and the icon's tooltip. A failure other
    /// than a Library owned elsewhere (which resolves itself) posts one notification, the first
    /// time it is seen; outside Setup, as every host notification.
    fn show_unavailable(&mut self, screen: Option<UnavailableScreen>, cx: &mut App) {
        if self.unavailable == screen {
            return;
        }
        let was_shown = self.unavailable.is_some();
        self.unavailable = screen;
        let icon = if screen.is_some() {
            marked_status_icon()
        } else {
            status_icon()
        };
        match icon {
            // A new icon is a template only when it says so, so macOS tints it like the others.
            Ok(icon) => {
                if let Err(error) = self.tray_icon.set_icon_with_as_template(Some(icon), true) {
                    tracing::warn!(%error, "could not change the menu-bar icon");
                }
            }
            Err(error) => tracing::warn!(%error, "could not draw the menu-bar icon"),
        }
        let Some(screen) = screen else {
            let _ = self.tray_icon.set_tooltip(Some("Kitling"));
            let _ = self.menu.remove(&self.unavailable_item);
            let _ = self.menu.remove(&self.unavailable_separator);
            return;
        };
        let (title, _) = screen.copy();
        self.unavailable_item.set_text(title);
        let _ = self
            .tray_icon
            .set_tooltip(Some(format!("Kitling: {title}")));
        if !was_shown {
            let inserted = self
                .menu
                .prepend(&self.unavailable_separator)
                .and_then(|()| self.menu.prepend(&self.unavailable_item));
            if let Err(error) = inserted {
                tracing::warn!(%error, "could not say in the menu bar why the Library is closed");
            }
        }
        // A window shows the screen itself; the notification is for the login launch.
        if cx.windows().is_empty()
            && let Some(notification) = unavailable_notification(screen)
        {
            crate::shell::editor_lifecycle::announce_unless_setup(notification, cx);
        }
    }

    fn apply_read_model_update(
        &mut self,
        update: &LibraryStatusUpdate,
    ) -> Option<SystemNotification> {
        match update {
            LibraryStatusUpdate::Updated(_) | LibraryStatusUpdate::ActivityUpdated(_) => {}
            LibraryStatusUpdate::ActivityUnavailable => {
                tracing::warn!("menu-bar activity refresh unavailable");
            }
            LibraryStatusUpdate::Error(error) => tracing::warn!(%error, "menu-bar refresh failed"),
        }
        self.refresh_item.set_enabled(true);
        status_notification(&mut self.notification_snapshot, update)
    }
}

/// The notification a status `update` raises, recorded in `snapshot`: one for each transition
/// into attention or an error (see [`sparse_notification`]), none while it stays.
pub(crate) fn status_notification(
    snapshot: &mut Option<NotificationSnapshot>,
    update: &LibraryStatusUpdate,
) -> Option<SystemNotification> {
    let (next, named) = match update {
        LibraryStatusUpdate::Updated(read_model)
        | LibraryStatusUpdate::ActivityUpdated(read_model) => (
            NotificationSnapshot {
                attention_count: read_model.attention_count,
                recovery_count: read_model
                    .recovery_operations
                    .len()
                    .min(read_model.attention_count),
                has_error: false,
            },
            AttentionNames::of(read_model),
        ),
        LibraryStatusUpdate::ActivityUnavailable => return None,
        LibraryStatusUpdate::Error(_) => (
            NotificationSnapshot {
                attention_count: 0,
                recovery_count: 0,
                has_error: true,
            },
            AttentionNames::default(),
        ),
    };
    let notification = sparse_notification(*snapshot, next);
    *snapshot = Some(next);
    notification.map(|notification| sparse_notification_payload(notification, &named))
}

/// The id of a status notification's Open button, which shows Resources.
const OPEN_ACTION: &str = "kitling.notification.open";

/// Handles a click on a Kitling notification, or on its action button, whether it came from
/// Notification Center or from the in-window toast shown when macOS won't deliver it: brings
/// the window forward (opening one from the menu bar) and shows what the notification is about.
pub(crate) fn route_notification_response(response: &SystemNotificationResponse, cx: &mut App) {
    let action: Box<dyn gpui::Action> = if response
        .tag
        .starts_with(crate::routes::evals::evals_view::EVAL_NOTIFICATION_PREFIX)
    {
        // A finished eval run's notification opens Evals, where its skill is selected.
        Box::new(crate::actions::ShowEvals)
    } else if crate::shell::source_notifications::is_update_notification(&response.tag)
        || response.action_id.as_deref()
            == Some(crate::shell::source_notifications::SHOW_UPDATE_ACTION)
    {
        // A daily update's notification, or its Show, opens the skill it is about.
        match crate::shell::source_notifications::update_notification_source(&response.tag) {
            Some(source_id) => Box::new(crate::actions::ShowUpdatedSource(source_id)),
            None => Box::new(ShowResources),
        }
    } else if response.tag == "kitling-attention" {
        // Open on the attention notification lists what needs a fix.
        Box::new(crate::actions::ShowResourcesNeedingAttention)
    } else if response.tag == "kitling-host-error"
        || response.tag == LIBRARY_UNAVAILABLE_TAG
        || response.action_id.as_deref() == Some(OPEN_ACTION)
    {
        Box::new(ShowResources)
    } else {
        return;
    };
    MenuBarHost::show_in_window(action.as_ref(), cx);
}

/// The fox-head glyph, drawn at 2x for its 18pt menu-bar height. As a template image macOS
/// tints it to match the menu bar, like the system's own status items.
const STATUS_ICON_PNG: &[u8] =
    include_bytes!("../../../../apps/desktop/assets/brand/kitling-menu-bar.png");

fn status_icon() -> Result<Icon, MenuBarError> {
    let (rgba, width, height) = decode_status_icon()?;
    Icon::from_rgba(rgba, width, height).map_err(|error| MenuBarError::Icon(error.to_string()))
}

/// The status icon with a mark at its top right, while the Library can't be opened. It stays a
/// template: the mark is a solid dot cut out from the glyph by a clear ring, so macOS tints it
/// with the rest.
fn marked_status_icon() -> Result<Icon, MenuBarError> {
    let (mut rgba, width, height) = decode_status_icon()?;
    mark_icon(&mut rgba, width, height);
    Icon::from_rgba(rgba, width, height).map_err(|error| MenuBarError::Icon(error.to_string()))
}

/// Draws the unavailable mark into `rgba`, a `width` by `height` template image.
fn mark_icon(rgba: &mut [u8], width: u32, height: u32) {
    let radius = f64::from(height) / 6.;
    let ring = radius + f64::from(height) / 18.;
    let centre_x = f64::from(width) - ring;
    let centre_y = ring;
    let (pixels, _) = rgba.as_chunks_mut::<4>();
    for (index, pixel) in pixels.iter_mut().enumerate() {
        let index = u32::try_from(index).unwrap_or(u32::MAX);
        let dx = f64::from(index % width) + 0.5 - centre_x;
        let dy = f64::from(index / width) + 0.5 - centre_y;
        let distance = dx.hypot(dy);
        if distance <= radius {
            *pixel = [0, 0, 0, 255];
        } else if distance <= ring {
            *pixel = [0, 0, 0, 0];
        }
    }
}

/// The tag of the notification that says the Library can't be opened.
const LIBRARY_UNAVAILABLE_TAG: &str = "kitling-library-unavailable";

/// The one notification a Library that can't be opened posts, with Open; none while another
/// copy of Kitling owns it, which resolves itself, or while it is only opening.
fn unavailable_notification(screen: UnavailableScreen) -> Option<SystemNotification> {
    let body = match screen {
        UnavailableScreen::Opening | UnavailableScreen::InUse => return None,
        UnavailableScreen::NewerKitling => "Update Kitling to open it.",
        UnavailableScreen::SyncedFolder | UnavailableScreen::CouldNotOpen => {
            "Open Kitling to see why."
        }
    };
    Some(SystemNotification {
        tag: LIBRARY_UNAVAILABLE_TAG.into(),
        title: "Kitling couldn’t open your Library".into(),
        body: body.into(),
        actions: vec![SystemNotificationAction {
            id: OPEN_ACTION.into(),
            label: "Open".into(),
        }],
    })
}

/// The status icon as RGBA pixels with its width and height.
fn decode_status_icon() -> Result<(Vec<u8>, u32, u32), MenuBarError> {
    let icon_error = |error: &dyn std::fmt::Display| MenuBarError::Icon(error.to_string());
    let mut decoder = png::Decoder::new(std::io::Cursor::new(STATUS_ICON_PNG));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|error| icon_error(&error))?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| icon_error(&"image too large"))?;
    let mut rgba = vec![0; size];
    let frame = reader
        .next_frame(&mut rgba)
        .map_err(|error| icon_error(&error))?;
    if frame.color_type != png::ColorType::Rgba {
        return Err(icon_error(&format!(
            "expected RGBA, found {:?}",
            frame.color_type
        )));
    }
    rgba.truncate(frame.buffer_size());
    Ok((rgba, frame.width, frame.height))
}

/// The Resources an attention notification names: the first few by name, and how many need a
/// fix in all.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct AttentionNames {
    names: Vec<String>,
    total: usize,
}

impl AttentionNames {
    fn of(read_model: &engine::read_models::LibraryStatusReadModel) -> Self {
        Self {
            names: read_model.attention_names.clone(),
            total: read_model.attention_resource_count,
        }
    }
}

fn sparse_notification_payload(
    notification: SparseNotification,
    named: &AttentionNames,
) -> SystemNotification {
    let (tag, title, body): (&str, String, String) = match notification {
        SparseNotification::AttentionRaised(snapshot) => {
            let (title, body) = attention_copy(snapshot, named);
            ("kitling-attention", title, body)
        }
        SparseNotification::HostErrorRaised => (
            "kitling-host-error",
            "Kitling refresh needs attention".to_owned(),
            "Open Kitling to check your Library and AI harnesses.".to_owned(),
        ),
    };
    SystemNotification {
        tag: tag.into(),
        title: title.into(),
        body: body.into(),
        actions: vec![SystemNotificationAction {
            id: OPEN_ACTION.into(),
            label: "Open".into(),
        }],
    }
}

/// The title and body of the attention notification: which Library items need a fix (a
/// skill's folder gone, a harness copy changed or out of date), named when `named` knows them
/// ("pdf, xlsx and 3 more need a fix"), else counted, and how many interrupted changes wait for
/// review.
fn attention_copy(snapshot: NotificationSnapshot, named: &AttentionNames) -> (String, String) {
    let recoveries = snapshot.recovery_count;
    let items = snapshot.attention_count.saturating_sub(recoveries);
    let items_title = |count: usize| match (named.names.as_slice(), named.total) {
        ([name], 1) => format!("{name} needs a fix"),
        ([first, second], 2) => format!("{first} and {second} need a fix"),
        ([first, second], total) if total > 2 => {
            format!("{first}, {second} and {} more need a fix", total - 2)
        }
        _ if count == 1 => "1 Library item needs a fix".to_owned(),
        _ => format!("{count} Library items need a fix"),
    };
    let recoveries_phrase = |count: usize| match count {
        1 => "1 interrupted change needs review".to_owned(),
        count => format!("{count} interrupted changes need review"),
    };
    match (items, recoveries) {
        (items, 0) => (
            items_title(items),
            "A skill's folder is missing, or a copy in an AI harness changed or is out of date."
                .to_owned(),
        ),
        (0, recoveries) => (
            recoveries_phrase(recoveries),
            "Kitling stopped partway through a change. Open Kitling to review it.".to_owned(),
        ),
        (items, recoveries) => (
            items_title(items),
            format!("And {}.", recoveries_phrase(recoveries)),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AttentionNames, MenuBarAction, NotificationSnapshot, SparseNotification,
        sparse_notification,
    };

    use super::sparse_notification_payload;

    #[test]
    fn status_icon_is_a_2x_template_glyph() -> Result<(), super::MenuBarError> {
        let (rgba, width, height) = super::decode_status_icon()?;
        // 18pt tall at 2x, so macOS draws it pixel for pixel.
        assert_eq!((width, height), (40, 36));
        // A template image carries its shape in alpha only: every visible pixel is black.
        let (pixels, rest) = rgba.as_chunks::<4>();
        assert!(rest.is_empty());
        assert!(
            pixels
                .iter()
                .filter(|pixel| pixel[3] > 0)
                .all(|pixel| pixel[..3] == [0, 0, 0])
        );
        assert!(pixels.iter().any(|pixel| pixel[3] == 0));
        Ok(())
    }

    /// While the Library can't be opened the icon carries a dot at its top right, cut out from
    /// the glyph by a clear ring, and stays a template macOS tints.
    #[test]
    fn the_unavailable_mark_is_a_template_dot_at_the_top_right() -> Result<(), super::MenuBarError>
    {
        let (mut rgba, width, height) = super::decode_status_icon()?;
        super::mark_icon(&mut rgba, width, height);
        let alpha = |x: u32, y: u32| rgba[((y * width + x) * 4 + 3) as usize];
        // 40 by 36: the dot's radius is 6 and its ring 2 more, so its centre is at (32, 8).
        assert_eq!(alpha(32, 8), 255, "the dot is drawn");
        assert_eq!(alpha(39, 8), 0, "the ring clears the glyph around it");
        let (pixels, _) = rgba.as_chunks::<4>();
        assert!(
            pixels
                .iter()
                .filter(|pixel| pixel[3] > 0)
                .all(|pixel| pixel[..3] == [0, 0, 0])
        );
        Ok(())
    }

    /// A Library owned elsewhere waits quietly; any other reason it can't be opened posts one
    /// notification whose Open shows the window.
    #[test]
    fn only_a_library_that_needs_the_person_notifies() {
        use crate::features::library_unavailable::UnavailableScreen;
        assert!(super::unavailable_notification(UnavailableScreen::InUse).is_none());
        assert!(super::unavailable_notification(UnavailableScreen::Opening).is_none());
        let notification = super::unavailable_notification(UnavailableScreen::CouldNotOpen)
            .unwrap_or_else(|| panic!("a Library that couldn't open notifies"));
        assert_eq!(notification.tag.as_ref(), super::LIBRARY_UNAVAILABLE_TAG);
        assert_eq!(notification.actions[0].id.as_ref(), super::OPEN_ACTION);
    }

    #[test]
    fn menu_actions_have_stable_ids() {
        assert_eq!(MenuBarAction::Open.id(), "kitling.menu.open");
        assert_eq!(MenuBarAction::NewResource.id(), "kitling.menu.new-resource");
        assert_eq!(MenuBarAction::Refresh.id(), "kitling.menu.refresh");
        assert_eq!(MenuBarAction::Settings.id(), "kitling.menu.settings");
        assert_eq!(MenuBarAction::Quit.id(), "kitling.menu.quit");
    }

    /// The status item's first entry opens the window; its other entries follow.
    #[test]
    fn the_status_menu_opens_kitling_first() {
        assert_eq!(
            super::STATUS_MENU[0],
            Some((MenuBarAction::Open, "Open Kitling"))
        );
        assert_eq!(
            super::STATUS_MENU
                .iter()
                .flatten()
                .filter(|(action, _)| *action == MenuBarAction::Open)
                .count(),
            1
        );
    }

    fn snapshot(attention_count: usize, has_error: bool) -> NotificationSnapshot {
        NotificationSnapshot {
            attention_count,
            recovery_count: 0,
            has_error,
        }
    }

    #[test]
    fn sparse_notifications_only_fire_on_attention_or_error_transitions() {
        let clear = snapshot(0, false);
        assert_eq!(sparse_notification(None, clear), None);
        assert_eq!(
            sparse_notification(Some(clear), snapshot(1, false)),
            Some(SparseNotification::AttentionRaised(snapshot(1, false)))
        );
        assert_eq!(
            sparse_notification(Some(snapshot(1, false)), snapshot(2, false)),
            None
        );
        assert_eq!(
            sparse_notification(Some(clear), snapshot(0, true)),
            Some(SparseNotification::HostErrorRaised)
        );
        assert_eq!(
            sparse_notification(Some(snapshot(0, true)), snapshot(0, true)),
            None
        );
    }

    /// The first status after launch is the baseline: attention or an error already there is
    /// not news, so nothing fires.
    #[test]
    fn the_first_status_after_launch_raises_nothing() {
        assert_eq!(sparse_notification(None, snapshot(2, false)), None);
        assert_eq!(sparse_notification(None, snapshot(2, true)), None);
    }

    #[test]
    fn sparse_notifications_prioritize_new_host_errors_over_attention() {
        assert_eq!(
            sparse_notification(Some(snapshot(0, false)), snapshot(2, true)),
            Some(SparseNotification::HostErrorRaised)
        );
        assert_eq!(
            sparse_notification(Some(snapshot(2, true)), snapshot(3, true)),
            None
        );
        assert_eq!(
            sparse_notification(Some(snapshot(2, true)), snapshot(2, false)),
            None
        );
    }

    #[test]
    fn native_notification_payloads_are_generic_and_actionable() {
        let attention = sparse_notification_payload(
            SparseNotification::AttentionRaised(snapshot(1, false)),
            &AttentionNames::default(),
        );
        assert_eq!(attention.tag, "kitling-attention");
        assert_eq!(attention.actions[0].id, "kitling.notification.open");
        assert_eq!(attention.actions[0].label, "Open");
        assert!(!attention.body.contains('/'));

        let error = sparse_notification_payload(
            SparseNotification::HostErrorRaised,
            &AttentionNames::default(),
        );
        assert_eq!(error.tag, "kitling-host-error");
        assert_eq!(error.actions[0].label, "Open");
    }

    /// The attention notification says how many items and what kind, not only that something
    /// needs attention.
    #[test]
    fn the_attention_notification_says_what_needs_a_fix_and_how_many() {
        let copy = |attention_count, recovery_count| {
            let notification = sparse_notification_payload(
                SparseNotification::AttentionRaised(NotificationSnapshot {
                    attention_count,
                    recovery_count,
                    has_error: false,
                }),
                &AttentionNames::default(),
            );
            (
                notification.title.to_string(),
                notification.body.to_string(),
            )
        };
        assert_eq!(
            copy(1, 0),
            (
                "1 Library item needs a fix".to_owned(),
                "A skill's folder is missing, or a copy in an AI harness changed or is out of date."
                    .to_owned()
            )
        );
        assert_eq!(copy(3, 0).0, "3 Library items need a fix");
        assert_eq!(
            copy(1, 1),
            (
                "1 interrupted change needs review".to_owned(),
                "Kitling stopped partway through a change. Open Kitling to review it.".to_owned()
            )
        );
        assert_eq!(
            copy(4, 2),
            (
                "2 Library items need a fix".to_owned(),
                "And 2 interrupted changes need review.".to_owned()
            )
        );
    }

    /// The attention notification names the first Resources that need a fix and counts the
    /// rest ("pdf, xlsx and 3 more need a fix"), so it says what to look at.
    #[test]
    fn the_attention_notification_names_the_first_items() {
        let title = |names: &[&str], total: usize, recovery_count: usize| {
            sparse_notification_payload(
                SparseNotification::AttentionRaised(NotificationSnapshot {
                    attention_count: total + recovery_count,
                    recovery_count,
                    has_error: false,
                }),
                &AttentionNames {
                    names: names.iter().map(|name| (*name).to_owned()).collect(),
                    total,
                },
            )
            .title
            .to_string()
        };
        assert_eq!(title(&["pdf"], 1, 0), "pdf needs a fix");
        assert_eq!(title(&["pdf", "xlsx"], 2, 0), "pdf and xlsx need a fix");
        assert_eq!(
            title(&["pdf", "xlsx"], 5, 0),
            "pdf, xlsx and 3 more need a fix"
        );
        assert_eq!(title(&["pdf"], 1, 2), "pdf needs a fix");
    }

    fn attention(count: usize) -> runtime::outcomes::LibraryStatusUpdate {
        let mut status = engine::read_models::LibraryStatusReadModel::empty(
            engine::ids::LibraryId::from_u128(1),
        );
        status.attention_count = count;
        runtime::outcomes::LibraryStatusUpdate::Updated(std::sync::Arc::new(status))
    }

    /// Every transition into attention after launch posts, not only the first: nothing but the
    /// transition rule holds a notification back. Attention present at launch posts nothing.
    #[gpui::test]
    fn each_separate_attention_transition_posts_a_notification(cx: &gpui::TestAppContext) {
        let mut snapshot = None;
        cx.update(|cx| {
            cx.set_app_identity("app.kitling.test", "Kitling");
            for update in [
                attention(1),
                attention(2),
                attention(0),
                attention(1),
                attention(0),
                attention(2),
            ] {
                if let Some(notification) = super::status_notification(&mut snapshot, &update) {
                    crate::shell::notifications::show(notification, cx);
                }
            }
        });
        let posted: Vec<_> = cx
            .shown_system_notifications()
            .into_iter()
            .map(|notification| notification.tag)
            .collect();
        assert_eq!(posted, ["kitling-attention", "kitling-attention"]);
    }
}
