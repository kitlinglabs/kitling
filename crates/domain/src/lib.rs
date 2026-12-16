//! `Kitling`'s current domain contract and pure domain helpers.
//!
//! Modules are grouped on disk by the glossary's bounded contexts
//! (`docs/internals/00-glossary.md`): Library, Harnesses and delivery, Sources, and Usage, around
//! a shared kernel. Module paths do not name the context, so callers are unaffected by where a
//! file lives.

#[macro_use]
mod model_support;

// Shared kernel: identifiers, errors, digests, and the encodings every context uses.
pub mod approval_link;
pub mod bundle_digest;
pub mod canonical_json;
pub mod digest;
pub mod discover_link;
pub mod errors;
pub mod identifiers;
pub mod issue;
#[cfg(test)]
mod model_tests;
pub mod text_relevance;

// Library context: Resources, Revisions and their lineage, drafts, Prompts and Contexts, and
// portable packages (`library/`).
#[path = "library/content_proposal.rs"]
pub mod content_proposal;
#[path = "library/draft.rs"]
pub mod draft;
#[path = "library/inputs.rs"]
pub mod inputs;
#[path = "library/library.rs"]
pub mod library;
#[path = "library/lineage.rs"]
pub mod lineage;
#[path = "library/portable_package.rs"]
pub mod portable_package;
#[path = "library/prompt_context.rs"]
pub mod prompt_context;
#[path = "library/resource.rs"]
pub mod resource;
#[path = "library/revision.rs"]
pub mod revision;
#[path = "library/skill_frontmatter.rs"]
pub mod skill_frontmatter;

// Harnesses and delivery context: Harness identity, Installations, discovery, reconciliation,
// and the trust rules a delivery is held to (`delivery/`).
#[path = "delivery/discovery.rs"]
pub mod discovery;
#[path = "delivery/harness.rs"]
pub mod harness;
#[path = "delivery/installation.rs"]
pub mod installation;
#[path = "delivery/reconciliation.rs"]
pub mod reconciliation;
#[path = "delivery/trust.rs"]
pub mod trust;

// Sources context: upstream sources, the Kitling catalog, and three-way merges (`sources/`).
#[path = "sources/catalog.rs"]
pub mod catalog;
#[path = "sources/three_way.rs"]
pub mod three_way;
#[path = "sources/upstream.rs"]
pub mod upstream;

// Evals context: a skill's eval suite, how its cases are read, and the counts-only records a
// run produces (`evals/`).
#[path = "evals/drafting.rs"]
pub mod eval_drafting;
#[path = "evals/result.rs"]
pub mod eval_result;
#[path = "evals/run.rs"]
pub mod eval_run;
#[path = "evals/suite.rs"]
pub mod eval_suite;
#[path = "evals/suite_reader.rs"]
pub mod eval_suite_reader;

// Usage context: token counts (`usage/`).
#[path = "usage/tokens.rs"]
pub mod tokens;
