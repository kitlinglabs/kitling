//! Where the person is in the app: the top-level destinations, as application state. The
//! shell renders them; the words it shows live with it.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Setup,
    /// The Library's Skills page, where the app opens.
    Skills,
    Agents,
    Commands,
    /// The user-wide instruction files (`CLAUDE.md`, `AGENTS.md`) and their editor.
    Instructions,
    /// One Project's page; which Project is the Library's workspace selection.
    Project,
    Prompts,
    Contexts,
    Discover,
    Usage,
    Evals,
    Settings,
}

impl Route {
    /// The pages that list the Library's Resources.
    #[must_use]
    pub const fn is_library(self) -> bool {
        matches!(
            self,
            Self::Skills | Self::Agents | Self::Commands | Self::Project
        )
    }
}

#[cfg(test)]
mod tests {
    use super::Route;

    #[test]
    fn the_resource_pages_are_the_library_and_instructions_are_their_own_page() {
        for route in [
            Route::Skills,
            Route::Agents,
            Route::Commands,
            Route::Project,
        ] {
            assert!(route.is_library(), "{route:?}");
        }
        for route in [Route::Instructions, Route::Prompts, Route::Settings] {
            assert!(!route.is_library(), "{route:?}");
        }
    }
}
