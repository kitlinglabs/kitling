//! The shell facts window chrome renders: the route, whether the sidebar is collapsed, the
//! sidebar surface, and Back/Forward history. Chrome views observe this entity directly, so a
//! change re-renders exactly the views that show it.
//!
//! It also carries the shell root's focus handle. Chrome dispatches the shell's actions on it, so
//! a click reaches the shell whatever holds focus: `Window::dispatch_action` starts at the
//! focused element and reaches nothing when no element has focus.

use crate::shell::app_window::sidebar_surface_policy::SidebarSurfaceMode;
use crate::shell::navigation::NavigationLocation;
use desktop_app::navigation::Route;
use desktop_app::navigation_history::NavigationHistory;
use desktop_ui::tokens::SIDEBAR_EXPANDED_WIDTH;
use gpui::{Context, FocusHandle, Pixels, px};

/// Below this window width the primary sidebar hides unless the person shows it. Above it the
/// sidebar leaves at least 620 px of content, enough for every list-and-detail route's panes.
pub(crate) const SIDEBAR_AUTO_HIDE_WIDTH: f32 = SIDEBAR_EXPANDED_WIDTH + 620.;

/// Whether the window is narrow enough that the primary sidebar hides unless the person shows it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum WindowWidth {
    /// Narrower than [`SIDEBAR_AUTO_HIDE_WIDTH`]: the sidebar would crowd the content.
    Narrow,
    #[default]
    Wide,
}

impl WindowWidth {
    pub(crate) fn of(width: Pixels) -> Self {
        if width < px(SIDEBAR_AUTO_HIDE_WIDTH) {
            Self::Narrow
        } else {
            Self::Wide
        }
    }
}

/// Whether the primary sidebar takes width.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SidebarVisibility {
    Shown,
    Hidden,
}

impl SidebarVisibility {
    const fn toggled(self) -> Self {
        match self {
            Self::Shown => Self::Hidden,
            Self::Hidden => Self::Shown,
        }
    }
}

/// The sidebar's visibility at each window width. A narrow window starts with it hidden and a
/// wide one with it shown; the sidebar toggle changes only the current width's choice, so a
/// person's choice holds until they change it, and resizing back restores the other width's.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SidebarChoices {
    narrow: SidebarVisibility,
    wide: SidebarVisibility,
}

impl Default for SidebarChoices {
    fn default() -> Self {
        Self {
            narrow: SidebarVisibility::Hidden,
            wide: SidebarVisibility::Shown,
        }
    }
}

impl SidebarChoices {
    const fn at(self, width: WindowWidth) -> SidebarVisibility {
        match width {
            WindowWidth::Narrow => self.narrow,
            WindowWidth::Wide => self.wide,
        }
    }

    const fn toggle(&mut self, width: WindowWidth) {
        match width {
            WindowWidth::Narrow => self.narrow = self.narrow.toggled(),
            WindowWidth::Wide => self.wide = self.wide.toggled(),
        }
    }
}

pub(crate) struct ShellState {
    route: Route,
    window_width: WindowWidth,
    sidebar: SidebarChoices,
    surface_mode: SidebarSurfaceMode,
    history: NavigationHistory<NavigationLocation>,
    /// The handle the shell root tracks; actions dispatched on it reach the root's handlers.
    root_focus: FocusHandle,
}

impl ShellState {
    pub(crate) fn new(
        route: Route,
        surface_mode: SidebarSurfaceMode,
        root_focus: FocusHandle,
    ) -> Self {
        Self {
            route,
            window_width: WindowWidth::default(),
            sidebar: SidebarChoices::default(),
            surface_mode,
            history: NavigationHistory::new(NavigationLocation::initial(route)),
            root_focus,
        }
    }

    /// The shell root's focus handle. `FocusHandle::dispatch_action` on it reaches the root's
    /// action handlers whatever element holds focus.
    pub(crate) const fn root_focus(&self) -> &FocusHandle {
        &self.root_focus
    }

    pub(crate) const fn route(&self) -> Route {
        self.route
    }

    /// Whether the primary sidebar is hidden at the window's current width.
    pub(crate) fn sidebar_collapsed(&self) -> bool {
        self.sidebar.at(self.window_width) == SidebarVisibility::Hidden
    }

    pub(crate) const fn surface_mode(&self) -> SidebarSurfaceMode {
        self.surface_mode
    }

    pub(crate) const fn history(&self) -> &NavigationHistory<NavigationLocation> {
        &self.history
    }

    pub(crate) fn set_route(&mut self, route: Route, cx: &mut Context<Self>) {
        if self.route != route {
            self.route = route;
            cx.notify();
        }
    }

    /// Shows or hides the sidebar at the window's current width.
    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar.toggle(self.window_width);
        cx.notify();
    }

    /// Follows the window's width: crossing [`SIDEBAR_AUTO_HIDE_WIDTH`] applies that width's
    /// sidebar choice.
    pub(crate) fn set_window_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        let width = WindowWidth::of(width);
        if self.window_width != width {
            self.window_width = width;
            cx.notify();
        }
    }

    /// Records a user transition from `previous` to `current`. Watcher reconciliation and other
    /// non-navigation updates may have changed the visible state without touching history, so a
    /// stale current entry is replaced first and Back returns to what was actually visible.
    pub(crate) fn record_navigation(
        &mut self,
        previous: NavigationLocation,
        current: NavigationLocation,
        cx: &mut Context<Self>,
    ) {
        let replaced = self.history.current() != &previous;
        if replaced {
            self.history.replace(previous);
        }
        let index = self.history.current_index();
        self.history.push(current);
        if replaced || self.history.current_index() != index {
            cx.notify();
        }
    }

    /// Rewrites the current entry to what the window shows, without moving through the history.
    pub(crate) fn replace_current(&mut self, location: NavigationLocation, cx: &mut Context<Self>) {
        if self.history.current() != &location {
            self.history.replace(location);
            cx.notify();
        }
    }

    pub(crate) fn go_back(&mut self, cx: &mut Context<Self>) -> Option<NavigationLocation> {
        let location = self.history.go_back();
        if location.is_some() {
            cx.notify();
        }
        location
    }

    pub(crate) fn go_forward(&mut self, cx: &mut Context<Self>) -> Option<NavigationLocation> {
        let location = self.history.go_forward();
        if location.is_some() {
            cx.notify();
        }
        location
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A narrow window starts with the sidebar hidden and a wide one with it shown; the toggle
    /// changes only the current width's choice, and each width keeps its own.
    #[test]
    fn each_window_width_keeps_its_own_sidebar_choice() {
        let mut choices = SidebarChoices::default();
        assert_eq!(choices.at(WindowWidth::Narrow), SidebarVisibility::Hidden);
        assert_eq!(choices.at(WindowWidth::Wide), SidebarVisibility::Shown);
        choices.toggle(WindowWidth::Narrow);
        assert_eq!(choices.at(WindowWidth::Narrow), SidebarVisibility::Shown);
        assert_eq!(choices.at(WindowWidth::Wide), SidebarVisibility::Shown);
        choices.toggle(WindowWidth::Wide);
        assert_eq!(choices.at(WindowWidth::Wide), SidebarVisibility::Hidden);
        assert_eq!(choices.at(WindowWidth::Narrow), SidebarVisibility::Shown);
    }

    #[test]
    fn the_compact_verify_width_is_narrow_and_the_regular_one_wide() {
        assert_eq!(WindowWidth::of(px(720.)), WindowWidth::Narrow);
        assert_eq!(WindowWidth::of(px(1280.)), WindowWidth::Wide);
    }
}
