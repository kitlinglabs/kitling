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

/// The process's ports.
#[derive(Clone)]
pub struct Host {
    /// Starts each Library's filesystem watch.
    pub library_watcher: Arc<dyn LibraryWatcher>,
    /// Opens a URL in the system browser.
    pub open_browser: OpenBrowser,
    /// The hosted account service.
    pub account_client: Arc<dyn AccountClient>,
    /// The browser sign-in; `None` signs in nowhere.
    pub browser_sign_in: Option<Arc<dyn BrowserSignIn>>,
    /// Where the hosted account's credential is kept.
    pub account_credentials: Arc<dyn CredentialStore>,
    /// GitHub; `None` is unavailable.
    pub github_client: Option<Arc<dyn GitHubClient>>,
    /// Where the GitHub user token is kept.
    pub github_credentials: Arc<dyn CredentialStore>,
    /// Where this build's releases come from.
    pub releases: Releases,
    /// The `kitling` command, the AI tools' MCP settings, and the programs they run.
    pub agent_setup: Arc<dyn AgentSetup>,
    /// Where preferences and the login item are kept.
    pub preferences: Arc<dyn PreferenceStore>,
    /// The folder of the person's own harness specs (`harnesses/` in Kitling's support folder),
    /// which Settings › Harnesses › Add a harness writes; `None`: nowhere to save one.
    pub harness_specs: Option<std::path::PathBuf>,
    /// The logs, the Downloads folder Save logs writes to, and this Mac's version (Report a
    /// problem, Save logs).
    pub help: Arc<dyn crate::help::HelpFiles>,
}

impl Global for Host {}

impl Host {
    /// Every port inert: no hosted service, browser, Keychain, other program, or native watch
    /// is reached. Credentials live in this value's memory and start empty.
    #[must_use]
    pub fn inert() -> Self {
        Self {
            library_watcher: Arc::new(ManualWatcher),
            open_browser: Arc::new(|_: &str| {
                tracing::info!("verify sandbox: not opening the browser");
                Ok(())
            }),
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

    /// Installs `self` as the process's ports. Install before anything reads them.
    pub fn install(self, cx: &mut App) {
        cx.set_global(self);
    }

    /// The installed ports, or [`Host::inert`] when none are.
    pub fn get(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_else(Self::inert)
    }
}

/// A credential held only in this process's memory.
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
            // Every read of the installed host shares its stores.
            assert_eq!(
                Host::get(cx).account_credentials.load(),
                Ok(Some("token".to_owned()))
            );
            // Each credential has its own store, as each has its own Keychain item.
            assert_eq!(github.load(), Ok(None));
            assert_eq!(account.clear(), Ok(()));
            assert_eq!(account.load(), Ok(None));
        });
    }
}
