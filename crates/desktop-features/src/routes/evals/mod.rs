//! The Evals route: each skill's score, and whether a change made it worse.

pub(crate) mod eval_setup;
pub(crate) mod eval_setup_view;
mod eval_sheet;
#[cfg(test)]
#[path = "eval_sheet_tests.rs"]
mod eval_sheet_tests;
mod eval_sheet_view;
mod evals_loading;
pub(crate) mod evals_presenters;
mod evals_render;
mod evals_render_parts;
pub(crate) mod evals_view;
pub(crate) mod model_picker;
mod run_notices;
mod run_popover;
mod run_popover_render;
#[cfg(test)]
#[path = "run_popover_tests.rs"]
mod run_popover_tests;
pub(crate) mod run_strip;
mod skill_picker;
mod skill_picker_render;
mod try_viewer;
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub(crate) mod verify_scenarios;
pub(crate) mod waiting_update;
