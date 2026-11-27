//! Agent verification (see `docs/agent-verification.md`).
//!
//! The side-effect-free shell builders shared with the presentation tests and the binary's
//! `verify_app::KitlingVerify` (Kitling's hooks for `gpui_verify`) and the scenario registry.

pub mod mount;
pub mod registry;
pub mod scenario;
