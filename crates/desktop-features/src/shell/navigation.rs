//! Pure navigation value types and route semantics for the desktop shell.

use crate::routes::discover::discover_picks::DiscoverLocation;
use crate::routes::library::library_projection::KindFilter;
use crate::routes::library::library_route::navigation::LibraryNavigationState;
use desktop_app::navigation::Route;
use engine::insights::activity::ActivityWindow;
use gpui::SharedString;
use gpui_component::{IconName, IconNamed as _};

pub(crate) const fn route_label(route: Route) -> &'static str {
    match route {
        Route::Setup => "Setup",
        Route::Skills => "Skills",
        Route::Agents => "Agents",
        Route::Commands => "Commands",
        Route::Instructions => "Instructions",
        Route::Project => "Project",
        Route::Prompts => "Prompts",
        Route::Contexts => "Contexts",
        Route::Discover => "Discover",
        Route::Usage => "Usage",
        Route::Evals => "Evals",
        Route::Settings => "Settings",
    }
}

/// The one kind a single-kind Library page lists. A Project's page lists every kind, filtered by
/// its own tabs, and the other routes list no Resources.
pub(crate) const fn page_kind(route: Route) -> Option<KindFilter> {
    match route {
        Route::Skills => Some(KindFilter::Skill),
        Route::Agents => Some(KindFilter::Agent),
        Route::Commands => Some(KindFilter::Command),
        _ => None,
    }
}

/// The page that lists `kind` outside a Project: its single-kind Library page, or the
/// Instructions page for an instruction file.
pub(crate) const fn page_for_kind(kind: domain::resource::ResourceKind) -> Route {
    match kind {
        domain::resource::ResourceKind::Skill => Route::Skills,
        domain::resource::ResourceKind::Agent => Route::Agents,
        domain::resource::ResourceKind::Command => Route::Commands,
        domain::resource::ResourceKind::Instruction => Route::Instructions,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsPage {
    General,
    Appearance,
    Harnesses,
    Sources,
    Agents,
    Evals,
    Account,
    About,
}

impl SettingsPage {
    pub(crate) const APP_PAGES: [Self; 2] = [Self::General, Self::Appearance];
    pub(crate) const LIBRARY_PAGES: [Self; 4] =
        [Self::Harnesses, Self::Sources, Self::Agents, Self::Evals];
    pub(crate) const ACCOUNT_PAGES: [Self; 2] = [Self::Account, Self::About];

    pub(crate) fn all() -> impl Iterator<Item = Self> {
        [
            Self::APP_PAGES.as_slice(),
            Self::LIBRARY_PAGES.as_slice(),
            Self::ACCOUNT_PAGES.as_slice(),
        ]
        .into_iter()
        .flatten()
        .copied()
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Harnesses => "Harnesses",
            Self::Sources => "Sources",
            Self::Agents => "Agent access",
            Self::Evals => "Evals",
            Self::Account => "Account",
            Self::About => "About",
        }
    }

    /// Words people look for the page by, besides its label.
    pub(crate) const fn search_words(self) -> &'static str {
        match self {
            Self::General | Self::Harnesses | Self::Evals => "settings",
            Self::Appearance => "settings theme dark light mode",
            Self::Sources => "settings git repositories plugins updates",
            Self::Agents => "settings mcp command line cli connect",
            Self::Account => "settings sign in",
            Self::About => "settings version update help",
        }
    }

    pub(crate) const fn description(self) -> Option<&'static str> {
        match self {
            Self::General | Self::Appearance | Self::Account | Self::About => None,
            Self::Harnesses => Some("Choose which AI harnesses Kitling delivers your Library to."),
            Self::Sources => Some("Git repositories and plugins Kitling checks for updates."),
            Self::Agents => Some("Control how AI harnesses connect to and change your Library."),
            Self::Evals => Some("Default harnesses, models, and run limits for skill evals."),
        }
    }

    pub(crate) fn icon_path(self) -> SharedString {
        let name = match self {
            Self::General => IconName::Settings,
            Self::Appearance => IconName::Palette,
            Self::Harnesses => IconName::Network,
            Self::Sources => IconName::Globe,
            Self::Agents => IconName::SquareTerminal,
            Self::Evals => return crate::features::sidebar::EVALS_ICON_PATH.into(),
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
        let mut library = LibraryNavigationState::initial();
        if let Some(kind) = page_kind(route) {
            library.kind = kind;
        }
        Self {
            route,
            settings_page: SettingsPage::General,
            resource_id: None,
            inspector_visible: false,
            version_history: false,
            library,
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
            SettingsPage::all()
                .map(SettingsPage::label)
                .collect::<Vec<_>>(),
            vec![
                "General",
                "Appearance",
                "Harnesses",
                "Sources",
                "Agent access",
                "Evals",
                "Account",
                "About",
            ]
        );
        assert_ne!(
            SettingsPage::Harnesses.icon_path(),
            crate::features::resource_components::resource_kind_icon(
                domain::resource::ResourceKind::Agent
            )
            .path(),
            "Harnesses are not the Agent resource type, so they do not share its icon"
        );
        assert_eq!(route_label(Route::Skills), "Skills");
        assert_eq!(route_label(Route::Usage), "Usage");
    }

    #[test]
    fn each_single_kind_page_lists_its_kind_and_opens_on_it() {
        use domain::resource::ResourceKind;
        for (route, kind, resource) in [
            (Route::Skills, KindFilter::Skill, ResourceKind::Skill),
            (Route::Agents, KindFilter::Agent, ResourceKind::Agent),
            (Route::Commands, KindFilter::Command, ResourceKind::Command),
        ] {
            assert_eq!(page_kind(route), Some(kind));
            assert_eq!(page_for_kind(resource), route);
            assert_eq!(NavigationLocation::initial(route).library.kind, kind);
        }
        assert_eq!(page_kind(Route::Project), None);
        assert_eq!(page_kind(Route::Instructions), None);
    }

    #[test]
    fn an_instruction_opens_on_the_instructions_page_never_on_skills() {
        assert_eq!(
            page_for_kind(domain::resource::ResourceKind::Instruction),
            Route::Instructions
        );
    }
}
