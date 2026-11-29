//! Settings pages.

pub(crate) mod account_view;
pub(crate) mod agent_eval_budget;
pub(crate) mod agent_setup_view;
pub(crate) mod agents_settings;
pub(crate) mod evals_settings;
pub(crate) mod evals_settings_view;
pub(crate) mod harnesses_view;
pub(crate) mod kitling_skill_view;
pub(crate) mod plugin_name_settings;
pub(crate) mod request_rows;
pub(crate) mod settings_route;
pub(crate) mod settings_view;
pub(crate) mod sources_settings;
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub(crate) mod verify_scenarios;
