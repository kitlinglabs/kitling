//! Every registered scenario: each route keeps its own in a `verify_scenarios.rs` beside its
//! code, and this concatenates them in a fixed order.

use crate::routes;
use crate::verify::scenario::Scenario;
use gpui_verify::scenario::InvalidScenarioId;

pub fn scenarios() -> Result<Vec<Scenario>, InvalidScenarioId> {
    Ok([
        routes::resources::verify_scenarios::scenarios()?,
        routes::search::verify_scenarios::scenarios()?,
        routes::instructions::verify_scenarios::scenarios()?,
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
