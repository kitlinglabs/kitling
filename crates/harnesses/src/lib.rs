//! Harness rendering and confined, transactional tracked installation workflows.

mod activity;
pub mod adapter;
pub mod atomic_fs;
pub mod bundle_entries;
pub mod capabilities;
pub mod capability;
pub mod catalog;
pub mod command_path;
pub mod configuration;
pub mod delivered_name;
pub mod discovery;
pub mod error;
pub mod file_approvals;
pub mod filesystem;
pub mod fingerprint;
pub mod folder_import;
pub mod inventory;
pub mod invocation_keys;
pub mod kitling_plugin;
pub mod leftovers;
pub mod linked_delivery;
pub mod marketplace;
pub mod marketplace_publish;
pub mod plugins;
pub mod process;
pub mod project_exclude;
pub mod project_ownership;
pub mod runtime;
pub mod session_folders;
mod shared_delivery;
pub mod skill_archive;
pub mod skill_placeholders;
pub mod spec;
#[cfg(test)]
mod spec_parity_tests;
#[cfg(test)]
pub(crate) mod test_fixtures;
pub mod trial;
pub mod trust_flags;
pub mod upstream_archive;
pub mod usage;
pub mod workflow;

pub(crate) fn receipt_targets(
    receipt: &domain::installation::InstallationReceipt,
    target: &domain::installation::HarnessTarget,
) -> bool {
    (&receipt.target_id, receipt.harness, receipt.scope)
        == (&target.id, target.harness, target.scope)
}

#[cfg(test)]
pub(crate) fn test_id<T>(value: impl Into<String>) -> T
where
    T: TryFrom<String, Error = domain::errors::ValidationError>,
{
    T::try_from(value.into()).unwrap_or_else(|error| panic!("invalid test identifier: {error}"))
}
