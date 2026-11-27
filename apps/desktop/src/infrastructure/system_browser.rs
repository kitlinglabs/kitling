//! Platform adapter for opening hosted account URLs in the user's browser.

use std::process::Command;

use desktop_app::account::AccountClientError;

/// Opens an external URL using the default browser: the production `OpenBrowser` port.
///
/// # Errors
///
/// Returns [`AccountClientError::BrowserUnavailable`] when the platform opener cannot be started.
pub fn open(url: &str) -> Result<(), AccountClientError> {
    Command::new("open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|_| AccountClientError::BrowserUnavailable)
}
