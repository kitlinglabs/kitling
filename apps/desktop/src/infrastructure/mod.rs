//! Infrastructure adapters: host preferences, credentials, filesystem watching, logging, and
//! performance instrumentation.

pub(crate) mod agent_connections;
pub(crate) mod appearance_preferences;
pub(crate) mod github_client;
pub(crate) mod harness_specs;
pub(crate) mod help_files;
pub(crate) mod hosted_account;
pub(crate) mod keychain_credentials;
pub(crate) mod library_watch;
pub(crate) mod logging;
pub(crate) mod performance;
pub(crate) mod preference_files;
pub(crate) mod releases;
pub(crate) mod session_marker;
pub(crate) mod setup_preference;
pub(crate) mod signals;
pub(crate) mod system_browser;
pub(crate) mod system_editors;
