//! Where the person is in the app: the top-level destinations, as application state. The
//! shell renders them; the words it shows live with it.

/// The top-level destinations of the desktop app.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Setup,
    Resources,
    Prompts,
    Contexts,
    /// Kitling picks, then (later) other sources.
    Discover,
    /// What each harness loads before the person types, and which Resources cost the most.
    Usage,
    /// Whether a change to a skill made it worse: each version's score in every harness.
    Evals,
    Settings,
}

impl Route {
    #[must_use]
    pub const fn is_library(self) -> bool {
        matches!(self, Self::Resources)
    }
}
