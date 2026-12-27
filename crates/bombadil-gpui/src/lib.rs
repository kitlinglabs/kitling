//! Grey-box GPUI driver for [Bombadil](https://github.com/antithesishq/bombadil) and
//! interactive agent verification sessions.
//!
//! Apps plug in by implementing [`app::BombadilApp`] and running a [`session::Session`] in either
//! headless mode ([`backend::Backend::Headless`], zero GPU, parallel-safe) or offscreen platform
//! mode ([`backend::Backend::Offscreen`], real screenshots with native sheet compositing).
//!
//! All modules require GPUI's `test-support` feature (enabled via this crate's `test-support`
//! feature, never in release builds).

#![cfg(any(test, feature = "test-support"))]

pub mod action;
pub mod app;
pub mod backend;
pub mod dispatch;
pub mod error;
mod native_events;
pub mod observe;
pub mod protocol;
pub mod screenshot;
pub mod session;
pub mod settle;
