//! Modules are grouped on disk by the glossary's bounded contexts
//! (`docs/internals/00-glossary.md`); modules without a `#[path]` are the shared kernel. Module
//! paths do not name the context, so callers are unaffected by where a file lives.

#[macro_use]
mod model_support;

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

#[path = "sources/catalog.rs"]
pub mod catalog;
#[path = "sources/three_way.rs"]
pub mod three_way;
#[path = "sources/upstream.rs"]
pub mod upstream;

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

#[path = "usage/tokens.rs"]
pub mod tokens;
