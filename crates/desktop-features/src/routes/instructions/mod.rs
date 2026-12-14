//! The Instructions page: the user-wide instruction files (`CLAUDE.md`, `AGENTS.md`) every
//! session of a harness loads, and their editor.

pub(crate) mod instructions_route;
pub(crate) mod instructions_view;
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub(crate) mod verify_scenarios;
