//! The ports this process reaches the machine through, installed by the composition root.
//!
//! `main.rs` installs the production adapters and the verify app installs the sandbox's. With
//! nothing installed (tests) every port is inert, so a call site cannot forget the sandbox: an
//! adapter is reachable only by being installed.

use std::sync::{Arc, Mutex, PoisonError};

use gpui::{App, Global};

use crate::account::{AccountClient, CredentialStore, CredentialStoreError};
use crate::account_session::{BrowserSignIn, OfflineAccountClient, OpenBrowser};
use crate::agent_setup::{AgentSetup, InertAgentSetup};
use crate::github_connection::GitHubClient;
use crate::library_watch::{LibraryWatcher, ManualWatcher};
use crate::preferences::{InertPreferences, PreferenceStore};
use crate::updater::{Releases, SandboxedSource};

#[derive(Clone)]
pub struct Host {
    pub library_watcher: Arc<dyn LibraryWatcher>,
    pub open_browser: OpenBrowser,
    pub editors: Arc<dyn crate::editors::Editors>,
    pub account_client: Arc<dyn AccountClient>,
    pub browser_sign_in: Option<Arc<dyn BrowserSignIn>>,
    pub account_credentials: Arc<dyn CredentialStore>,
    pub github_client: Option<Arc<dyn GitHubClient>>,
    pub github_credentials: Arc<dyn CredentialStore>,
    pub releases: Releases,
    pub agent_setup: Arc<dyn AgentSetup>,
    pub preferences: Arc<dyn PreferenceStore>,
    pub harness_specs: Option<std::path::PathBuf>,
    pub help: Arc<dyn crate::help::HelpFiles>,
}

impl Global for Host {}

impl Host {
    #[must_use]
    pub fn inert() -> Self {
        Self {
            library_watcher: Arc::new(ManualWatcher),
            open_browser: Arc::new(|_: &str| {
                tracing::info!("verify sandbox: not opening the browser");
                Ok(())
            }),
            editors: Arc::new(crate::editors::InertEditors),
            account_client: Arc::new(OfflineAccountClient),
            browser_sign_in: None,
            account_credentials: Arc::new(MemoryCredentialStore::default()),
            github_client: None,
            github_credentials: Arc::new(MemoryCredentialStore::default()),
            releases: Arc::new(|| Box::new(SandboxedSource)),
            agent_setup: Arc::new(InertAgentSetup),
            preferences: Arc::new(InertPreferences),
            harness_specs: None,
            help: Arc::new(crate::help::InertHelpFiles),
        }
    }

    pub fn install(self, cx: &mut App) {
        cx.set_global(self);
    }

    pub fn get(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_else(Self::inert)
    }
}

#[derive(Debug, Default)]
pub(crate) struct MemoryCredentialStore {
    value: Mutex<Option<String>>,
}

impl CredentialStore for MemoryCredentialStore {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        Ok(self
            .value
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone())
    }

    fn save(&self, token: &str) -> Result<(), CredentialStoreError> {
        *self.value.lock().unwrap_or_else(PoisonError::into_inner) = Some(token.to_owned());
        Ok(())
    }

    fn clear(&self) -> Result<(), CredentialStoreError> {
        *self.value.lock().unwrap_or_else(PoisonError::into_inner) = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn an_installed_inert_host_keeps_credentials_in_memory(cx: &gpui::TestAppContext) {
        cx.update(|cx| {
            Host::inert().install(cx);
            let account = Host::get(cx).account_credentials;
            let github = Host::get(cx).github_credentials;
            assert!(Host::get(cx).github_client.is_none());
            assert!(Host::get(cx).browser_sign_in.is_none());
            assert_eq!(account.load(), Ok(None));
            assert_eq!(account.save("token"), Ok(()));
            assert_eq!(
                Host::get(cx).account_credentials.load(),
                Ok(Some("token".to_owned())),
                "every read of the installed host shares its stores"
            );
            assert_eq!(
                github.load(),
                Ok(None),
                "each credential has its own store, as each has its own Keychain item"
            );
            assert_eq!(account.clear(), Ok(()));
            assert_eq!(account.load(), Ok(None));
        });
    }
}
