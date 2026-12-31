//! A synchronous orchestration boundary for a `Kitling` library.
//!
//! The engine owns coordination policy, not persistence. A backend Interface supplies the
//! storage-specific load, refresh, and mutation implementation. This keeps GPUI and persistence
//! details out of the boundary while making operation identity, generation checks, cancellation,
//! and bounded admission consistent across callers.
//!
//! Modules are grouped on disk by the glossary's bounded contexts
//! (`docs/internals/00-glossary.md`); module paths do not name the context. The crate root only
//! declares modules.

pub mod applications;
pub mod canonical_bundle;
pub mod commands;
pub mod config;
pub mod coordinator;
pub mod errors;
pub mod folder_access;
pub mod ids;
pub mod library_runtime;
pub mod mutation_effects;
pub mod mutations;
pub mod operation;
pub mod ports;
pub mod queries;
pub mod read_models;
pub mod recovery;
pub mod responder;
pub mod setup;
#[cfg(test)]
mod test_support;

#[path = "library/content.rs"]
pub mod content;
#[path = "library/context_import.rs"]
pub mod context_import;
#[path = "library/contexts.rs"]
pub mod contexts;
#[path = "library/prompts.rs"]
pub mod prompts;
#[path = "library/revision_changes.rs"]
pub mod revision_changes;

#[path = "delivery/harness_catalog.rs"]
pub mod harness_catalog;
#[path = "delivery/install_preview.rs"]
pub mod install_preview;
#[path = "delivery/one_click.rs"]
pub mod one_click;
#[path = "delivery/plugin_name.rs"]
pub mod plugin_name;
#[path = "delivery/plugin_provision.rs"]
pub mod plugin_provision;
#[path = "delivery/project_trust.rs"]
pub mod project_trust;
#[path = "delivery/target_application.rs"]
pub mod target_application;

#[path = "sources/marketplace.rs"]
pub mod marketplace;
#[path = "sources/marketplace_follow.rs"]
pub mod marketplace_follow;
#[path = "sources/publication.rs"]
pub mod publication;
#[path = "sources/source_review.rs"]
pub mod source_review;
#[path = "sources/upstream.rs"]
pub mod upstream;

#[path = "evals/checks.rs"]
pub mod eval_checks;
#[path = "evals/ending.rs"]
pub mod eval_ending;
#[path = "evals/estimate.rs"]
pub mod eval_estimate;
#[path = "evals/overview.rs"]
pub mod eval_overview;
#[path = "evals/records.rs"]
pub mod eval_records;
#[path = "evals/reuse.rs"]
pub mod eval_reuse;
#[path = "evals/run.rs"]
pub mod eval_run;
#[path = "evals/scoring.rs"]
pub mod eval_scoring;
#[path = "evals/statistics.rs"]
pub mod eval_statistics;
#[path = "evals/summary.rs"]
pub mod eval_summary;
#[path = "evals/trial.rs"]
pub mod eval_trial;

#[path = "usage/insights.rs"]
pub mod insights;
#[path = "usage/usage.rs"]
pub mod usage;
