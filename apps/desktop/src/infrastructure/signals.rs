//! Routes POSIX termination signals (`SIGINT`, `SIGTERM`) into GPUI's clean quit path.
//!
//! Running the desktop app from a terminal (`cargo run --locked -p kitling`) or shutting down
//! macOS sends `SIGINT` or `SIGTERM`. Without a handler the default disposition kills the process
//! immediately, skipping `on_app_quit`, leaving the session marker and CLI socket behind, and
//! dropping buffered logs.
//!
//! The first signal triggers clean quit; a second signal exits immediately via
//! `signal_hook::flag::register_conditional_shutdown` so a wedged process can still be killed.

use async_channel::Receiver;

#[cfg(unix)]
pub(crate) struct SignalGuard {
    handle: signal_hook::iterator::Handle,
}

#[cfg(unix)]
impl Drop for SignalGuard {
    fn drop(&mut self) {
        self.handle.close();
    }
}

#[cfg(not(unix))]
pub(crate) struct SignalGuard;

#[cfg(unix)]
pub(crate) fn install() -> (Option<SignalGuard>, Receiver<i32>) {
    use signal_hook::consts::{SIGINT, SIGTERM};
    use signal_hook::iterator::Signals;
    use std::sync::{Arc, atomic::AtomicBool};

    let (sender, receiver) = async_channel::bounded(1);
    let already_signaled = Arc::new(AtomicBool::new(false));
    for (signal, exit_code) in [(SIGINT, 130), (SIGTERM, 143)] {
        // Order matters: the first signal sets `already_signaled`; the conditional shutdown
        // registered ahead of it exits immediately if a second signal arrives afterwards.
        let registered = signal_hook::flag::register_conditional_shutdown(
            signal,
            exit_code,
            Arc::clone(&already_signaled),
        )
        .and_then(|_| signal_hook::flag::register(signal, Arc::clone(&already_signaled)));
        if let Err(error) = registered {
            tracing::warn!(%error, signal, "could not register repeat-signal exit handler");
        }
    }
    let mut signals = match Signals::new([SIGINT, SIGTERM]) {
        Ok(signals) => signals,
        Err(error) => {
            tracing::warn!(%error, "could not install termination signal handler");
            return (None, receiver);
        }
    };
    let handle = signals.handle();
    let spawned = std::thread::Builder::new()
        .name("kitling-signals".to_owned())
        .spawn(move || {
            if let Some(signal) = signals.forever().next() {
                let _ = sender.try_send(signal);
            }
        });
    if let Err(error) = spawned {
        handle.close();
        tracing::warn!(%error, "could not spawn termination signal listener thread");
        return (None, receiver);
    }
    (Some(SignalGuard { handle }), receiver)
}

#[cfg(not(unix))]
pub(crate) fn install() -> (Option<SignalGuard>, Receiver<i32>) {
    let (_sender, receiver) = async_channel::bounded(1);
    (None, receiver)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead as _, BufReader, Write as _};

    #[test]
    #[ignore = "subprocess entry point for termination signal handling"]
    fn signal_child() {
        if std::env::var_os("KITLING_SIGNAL_TEST_CHILD").is_none() {
            return;
        }
        let (guard, receiver) = install();
        assert!(guard.is_some(), "signal handler must install");
        println!("ready");
        let _ = std::io::stdout().flush();
        let signal = receiver
            .recv_blocking()
            .unwrap_or_else(|error| panic!("expected signal: {error}"));
        println!("received={signal}");
        drop(guard);
    }

    #[test]
    fn sigterm_is_forwarded_to_the_clean_quit_channel() -> std::io::Result<()> {
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "infrastructure::signals::tests::signal_child",
                "--nocapture",
            ])
            .env("KITLING_SIGNAL_TEST_CHILD", "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("missing child stdout"))?;
        let mut lines = BufReader::new(stdout).lines();
        let mut ready = false;
        for line in lines.by_ref() {
            if line? == "ready" {
                ready = true;
                break;
            }
        }
        assert!(ready, "child exited before reporting ready");

        let status = std::process::Command::new("/bin/kill")
            .args(["-TERM", &child.id().to_string()])
            .status()?;
        assert!(status.success(), "kill -TERM failed: {status}");

        let mut received = None;
        for line in lines {
            let line = line?;
            if let Some(signal) = line.strip_prefix("received=") {
                received = Some(signal.to_owned());
            }
        }
        let exit = child.wait()?;
        assert!(exit.success(), "child exited abnormally: {exit}");
        assert_eq!(
            received.as_deref(),
            Some(signal_hook::consts::SIGTERM.to_string().as_str())
        );
        Ok(())
    }
}
