//! Platform adapter for opening hosted account URLs in the user's browser.

use std::io;
use std::process::{Command, ExitStatus};
use std::thread::JoinHandle;

use desktop_app::account::AccountClientError;

pub fn open(url: &str) -> Result<(), AccountClientError> {
    launch(Command::new("open").arg(url))
        .map(drop)
        .map_err(|_| AccountClientError::BrowserUnavailable)
}

/// Starts `command` and collects its exit on a thread of its own. A child nobody waits for stays
/// in the process table until Kitling quits.
pub(super) fn launch(command: &mut Command) -> io::Result<JoinHandle<io::Result<ExitStatus>>> {
    let mut child = command.spawn()?;
    std::thread::Builder::new()
        .name("kitling-open".into())
        .spawn(move || child.wait())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launched_command_is_waited_for() -> io::Result<()> {
        let waited = launch(&mut Command::new("/usr/bin/true"))?;
        let exit = waited
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        assert!(exit.success());
        Ok(())
    }
}
