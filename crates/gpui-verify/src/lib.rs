//! Sandboxed, scenario-driven verification of GPUI apps, built for coding agents.
//!
//! A [`scenario::Scenario`] is data: the route an app opens on, a seed, real input acts
//! (click, Tab-activate, type, keys), and expectations over the settled frame's accessibility
//! snapshot (`gpui_base::test_support`). Two executors run the same scenarios:
//!
//! - [`semantic::run_scenario`], inside `cargo test` under `TestAppContext` (no GPU), so CI and
//!   machines without a usable GPU still check behavior;
//! - [`runner::main`], a mode of the app's own binary, on the real platform (GPUI's macOS
//!   platform must be created on the main thread), offscreen, with a PNG per frame and one
//!   JSON line per scenario × theme × width on stdout.
//!
//! An app plugs in through [`app::VerifyApp`]: what to prepare once, how to mount a frame, and
//! its sandbox policy. The runner refuses to start outside a marked sandbox directory
//! ([`sandbox::admit`]) and wraps the platform so URLs, Finder, the clipboard, and the Keychain
//! are never reached ([`platform::SandboxedPlatform`]).
//!
//! Every module needs GPUI's test support: enable the `test-support` feature (a dev-only
//! feature of the app, never part of a release build).

#![cfg(any(test, feature = "test-support"))]

pub mod app;
pub mod ax;
#[cfg(target_os = "macos")]
pub mod ax_native;
pub mod cli;
pub mod driver;
pub mod execute;
pub mod frame;
pub mod logs;
pub mod platform;
pub mod pristine;
pub mod query;
pub mod report;
pub mod runner;
pub mod sandbox;
pub mod scenario;
pub mod semantic;
