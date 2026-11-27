//! The harnesses integration tests as one binary: each `tests/*.rs` file would be its own
//! crate, compiled with its own copy of `common` and linked separately.

mod common;
mod custom_harness;
mod install;
mod recovery;
mod removal;
mod shared_agents_folder;
mod shared_delivery;
mod trust_flags_corpus;
