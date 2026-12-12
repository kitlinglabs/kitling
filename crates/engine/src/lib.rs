//! A synchronous orchestration boundary for a `Kitling` library.
//!
//! The engine owns coordination policy, not persistence. A backend Interface supplies the
//! storage-specific load, refresh, and mutation implementation. This keeps GPUI and persistence
//! details out of the boundary while making operation identity, generation checks, cancellation,
//! and bounded admission consistent across callers.
//!
//! Modules are grouped on disk by the glossary's bounded contexts
//! (`docs/internals/00-glossary.md`) around the coordination core; module paths do not name the
//! context. Every public type lives in the module that owns it; the crate root only declares
//! modules:
//!
//! - [`ids`]: library, operation, and generation identities.
//! - [`coordinator`]: [`coordinator::LibraryCoordinator`], admission and publication.
//! - [`config`]: coordinator admission settings.
//! - [`commands`]: the typed command table, results, and dispatch.
//! - [`mutations`]: serialized mutation intents and committed outcomes.
//! - [`operation`]: operation lifecycle snapshots, contexts, and cancellation.
//! - [`read_models`]: bounded read models published to callers.
//! - [`queries`]: bounded query requests.
//! - [`recovery`]: recovery evidence and decisions.
//! - [`errors`]: typed coordinator, admission, and request errors.
//! - [`applications`]: the [`applications::LibraryBackend`] Interface the storage Adapter implements.
//! - [`library_runtime`]: per-library work classes and one-shot request types.
//! - [`responder`]: engine-owned one-shot response delivery for queued requests.
//! - [`ports`]: application ports implemented by storage and harness Adapters.
//! - [`project_trust`]: whether a Project's harness files may reach other harnesses.
//! - [`install_preview`]: what an install would do, and the review it binds to.
//! - [`source_review`]: the flagged rows of an upstream update and the answers Kitling applies.
//! - [`upstream`]: upstream sources: reviewed installs and updates, reads, and proposals.
//! - [`target_application`]: resolves one Resource and Target into reviewed Target work.
//! - [`canonical_bundle`]: verified canonical bytes shared by storage and harness Adapters.
//! - [`content`]: page requests and preconditions shared by Prompts and Context.
//! - [`prompts`]: native Prompt commands, mutations, and storage port.
//! - [`contexts`]: Context Collection and Document commands, mutations, and storage port.
//! - [`insights`]: Resource activity, deletion, ordering, and token-footprint read models.
//! - [`usage`]: cross-harness usage observation contracts and orchestration.
//! - [`eval_trial`], [`eval_ending`], [`eval_statistics`], [`eval_scoring`], [`eval_summary`],
//!   [`eval_run`], [`eval_checks`], [`eval_overview`]: evals of a skill's Revisions.

// The coordination core every context shares: identities, the command table and coordinator,
// operations, read models and queries, recovery, errors, and the ports Adapters implement.
pub mod applications;
pub mod canonical_bundle;
pub mod commands;
pub mod config;
pub mod coordinator;
pub mod errors;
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
#[cfg(test)]
mod test_support;

// Library context: Prompts, Contexts, the content page requests they share, and what a
// version changed (`library/`).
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

// Harnesses and delivery context: the Harness catalog, install previews and Target work,
// plugin provisioning and naming, Project trust, and one-click installs (`delivery/`).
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

// Sources context: upstream sources and their review, marketplace listings and follows
// (`sources/`).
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

// Evals context: trial events and grading, how a trial ended, statistics, the score, runs and
// checks, and the Evals page's read model (`evals/`).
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

// Usage context: usage observation and the Resource insights read models (`usage/`).
#[path = "usage/insights.rs"]
pub mod insights;
#[path = "usage/usage.rs"]
pub mod usage;
