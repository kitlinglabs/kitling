//! Platform adapter for opening hosted account URLs in the user's browser.

use std::process::Command;

use desktop_app::account::AccountClientError;

pub fn open(url: &str) -> Result<(), AccountClientError> {
    Command::new("open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|_| AccountClientError::BrowserUnavailable)
}
