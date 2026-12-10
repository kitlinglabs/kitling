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

pub(crate) const SIDEBAR_AUTO_HIDE_WIDTH: f32 = SIDEBAR_EXPANDED_WIDTH + 620.;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum WindowWidth {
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

    pub(crate) const fn root_focus(&self) -> &FocusHandle {
        &self.root_focus
    }

    pub(crate) const fn route(&self) -> Route {
        self.route
    }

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

    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar.toggle(self.window_width);
        cx.notify();
    }

    pub(crate) fn set_window_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        let width = WindowWidth::of(width);
        if self.window_width != width {
            self.window_width = width;
            cx.notify();
        }
    }

    pub(crate) fn record_navigation(
        &mut self,
        previous: NavigationLocation,
        current: NavigationLocation,
        cx: &mut Context<Self>,
    ) {
        // Setup is never kept in Back/Forward history once the person leaves it.
        if previous.route == Route::Setup && current.route != Route::Setup {
            self.history.replace_and_truncate(current);
            cx.notify();
            return;
        }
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

    pub(crate) fn replace_current(&mut self, location: NavigationLocation, cx: &mut Context<Self>) {
        if self.history.current() != &location {
            self.history.replace(location);
            cx.notify();
        }
    }

    pub(crate) fn go_back(&mut self, cx: &mut Context<Self>) -> Option<NavigationLocation> {
        let location = if self.history.current().route == Route::Setup {
            self.history.pop_current_and_go_back()
        } else {
            self.history.go_back()
        };
        if location.is_some() {
            cx.notify();
        }
        location
    }

    pub(crate) fn discard_current_and_go_back(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<NavigationLocation> {
        let location = self.history.pop_current_and_go_back();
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
