//! Every registered scenario: each route keeps its own in a `verify_scenarios.rs` beside its
//! code, and this concatenates them in a fixed order.

use crate::routes;
use crate::verify::scenario::Scenario;
use gpui_verify::scenario::InvalidScenarioId;

/// Every registered scenario, grouped by route in sidebar order, then Setup.
///
/// # Errors
///
/// Returns [`InvalidScenarioId`] when a route registers a malformed state name; the registry
/// tests catch that before it can reach a run.
pub fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok([
        routes::resources::verify_scenarios::scenarios()?,
        routes::search::verify_scenarios::scenarios()?,
        routes::verify_scenarios::scenarios()?,
        routes::discover::verify_scenarios::scenarios()?,
        routes::usage::verify_scenarios::scenarios()?,
        routes::evals::verify_scenarios::scenarios()?,
        routes::settings::verify_scenarios::scenarios()?,
        routes::setup::verify_scenarios::scenarios()?,
    ]
    .into_iter()
    .flatten()
    .collect())
}
