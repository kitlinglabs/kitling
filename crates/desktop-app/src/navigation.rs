//! Where the person is in the app: the top-level destinations, as application state. The
//! shell renders them; the words it shows live with it.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Setup,
    Resources,
    Prompts,
    Contexts,
    Discover,
    Usage,
    Evals,
    Settings,
}

impl Route {
    #[must_use]
    pub const fn is_library(self) -> bool {
        matches!(self, Self::Resources)
    }
}
