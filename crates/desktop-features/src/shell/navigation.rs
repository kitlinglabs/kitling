//! Pure navigation value types and route semantics for the desktop shell.

use crate::routes::discover::discover_picks::DiscoverLocation;
use crate::routes::library::library_route::navigation::LibraryNavigationState;
use desktop_app::navigation::Route;
use engine::insights::activity::ActivityWindow;
use gpui::SharedString;
use gpui_component::{IconName, IconNamed as _};

pub(crate) const fn route_label(route: Route) -> &'static str {
    match route {
        Route::Setup => "Setup",
        Route::Resources => "Library",
        Route::Prompts => "Prompts",
        Route::Contexts => "Contexts",
        Route::Discover => "Discover",
        Route::Usage => "Usage",
        Route::Evals => "Evals",
        Route::Settings => "Settings",
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SettingsPage {
    General,
    Harnesses,
    Agents,
    Evals,
    Sources,
    Appearance,
    Account,
    About,
}

impl SettingsPage {
    pub(crate) const ALL: [Self; 8] = [
        Self::General,
        Self::Harnesses,
        Self::Agents,
        Self::Evals,
        Self::Sources,
        Self::Appearance,
        Self::Account,
        Self::About,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Harnesses => "Harnesses",
            Self::Agents => "Agent access",
            Self::Evals => "Evals",
            Self::Sources => "Sources",
            Self::Appearance => "Appearance",
            Self::Account => "Account",
            Self::About => "About",
        }
    }

    pub(crate) fn icon_path(self) -> SharedString {
        let name = match self {
            Self::General => IconName::Settings,
            Self::Harnesses => IconName::Network,
            Self::Agents => IconName::SquareTerminal,
            Self::Evals => return crate::features::sidebar::EVALS_ICON_PATH.into(),
            Self::Sources => IconName::Globe,
            Self::Appearance => IconName::Palette,
            Self::Account => IconName::User,
            Self::About => IconName::Info,
        };
        name.path()
    }
}

/// Complete user-visible location state that can be restored by Back/Forward.
///
/// Resource identity and inspector presentation belong here because the Library route alone is
/// not enough to reconstruct a selected resource and its inspector state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NavigationLocation {
    pub(crate) route: Route,
    pub(crate) settings_page: SettingsPage,
    pub(crate) resource_id: Option<domain::identifiers::ResourceId>,
    pub(crate) inspector_visible: bool,
    pub(crate) version_history: bool,
    pub(crate) library: LibraryNavigationState,
    pub(crate) prompt_query: String,
    pub(crate) prompt_id: Option<String>,
    pub(crate) context_query: String,
    pub(crate) context_collection_id: Option<String>,
    pub(crate) context_document_id: Option<String>,
    pub(crate) discover: DiscoverLocation,
    pub(crate) usage_window: ActivityWindow,
}

impl NavigationLocation {
    pub(crate) const fn initial(route: Route) -> Self {
        Self {
            route,
            settings_page: SettingsPage::General,
            resource_id: None,
            inspector_visible: false,
            version_history: false,
            library: LibraryNavigationState::initial(),
            prompt_query: String::new(),
            prompt_id: None,
            context_query: String::new(),
            context_collection_id: None,
            context_document_id: None,
            discover: DiscoverLocation::lists(),
            usage_window: crate::routes::usage::usage_presenters::DEFAULT_PERIOD,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_navigation_has_a_stable_page_order() {
        assert_eq!(
            SettingsPage::ALL.map(SettingsPage::label),
            [
                "General",
                "Harnesses",
                "Agent access",
                "Evals",
                "Sources",
                "Appearance",
                "Account",
                "About"
            ]
        );
        // Harnesses are not the Agent resource type, so they do not share its icon.
        assert_ne!(
            SettingsPage::Harnesses.icon_path(),
            crate::features::resource_components::resource_kind_icon(
                domain::resource::ResourceKind::Agent
            )
            .path()
        );
        assert_eq!(route_label(Route::Resources), "Library");
        assert_eq!(route_label(Route::Usage), "Usage");
        assert!(Route::Resources.is_library());
    }
}
