//! What ends a command early: Ctrl-C (SIGINT), SIGTERM, and a closed terminal (SIGHUP).
//!
//! Harness sessions and git run in process groups of their own, which no terminal signal
//! reaches, so whatever handles a signal here also ends them.

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use harnesses::process::kill_active_process_groups;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::eval::CANCELLED_EXIT_CODE;

/// The signals that stop this command.
fn stopping_signals() -> std::io::Result<Signals> {
    let mut signals = vec![SIGINT, SIGTERM];
    if !hangup_is_ignored() {
        signals.push(SIGHUP);
    }
    Signals::new(signals)
}

fn listen(listener: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("kitling-signals".to_owned())
        .spawn(listener)
        .map(drop)
}

/// Whether `kitling` runs under `nohup`, which a handler of our own would undo. A child inherits
/// what is ignored, so one that survives its own SIGHUP says so; reading it directly needs
/// `unsafe`.
fn hangup_is_ignored() -> bool {
    Command::new("/bin/sh")
        .args(["-c", "kill -HUP $$"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Ends the command at the first signal, its children (such as an in-process git fetch) first,
/// so none of them keeps writing after the process releases its file locks.
pub fn exit_with_children() {
    // Without the handler a signal still ends the command, only not its children.
    let _ = listen(|| {
        if let Ok(mut signals) = stopping_signals()
            && let Some(signal) = signals.forever().next()
        {
            kill_active_process_groups();
            std::process::exit(128 + signal);
        }
    });
}

/// A flag the first signal sets, passed to a run as its `cancel`: the runner then kills each
/// trial's process group and deletes its folders, so no agent session keeps running after
/// `kitling` stops. A second Ctrl-C or SIGTERM while the run winds down kills them and exits at
/// once; a second SIGHUP doesn't, since closing a terminal can send two.
pub fn interrupt_flag() -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let listening = stopping_signals().and_then(|mut signals| {
        listen(move || {
            for signal in signals.forever() {
                if flag.swap(true, Ordering::Relaxed) && signal != SIGHUP {
                    kill_active_process_groups();
                    std::process::exit(CANCELLED_EXIT_CODE);
                }
            }
        })
    });
    if let Err(error) = listening {
        eprintln!("kitling: Ctrl-C won't stop the trials cleanly: {error}");
    }
    cancel
}
