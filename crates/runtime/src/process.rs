//! Child-process pieces shared by every command Kitling runs: capped pipe reads, a reader
//! thread per pipe, killing a whole process group, and running a command to a deadline.

use std::io::Read;
use std::os::unix::process::CommandExt as _;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How many bytes one read takes from a pipe.
const READ_CHUNK: usize = 8 * 1024;
/// How often [`run_with_deadline`] checks whether the child has exited.
const REAP_POLL: Duration = Duration::from_millis(5);
/// How long [`run_with_deadline`] waits for a pipe after the child exits before killing the
/// rest of its group (a grandchild may still hold the pipe open).
const PIPE_GRACE: Duration = Duration::from_secs(1);

/// Reads `pipe` to its end, keeping at most `limit` bytes.
pub fn read_all(pipe: Option<impl Read>, limit: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let Some(mut pipe) = pipe else {
        return kept;
    };
    let mut buffer = [0_u8; READ_CHUNK];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) | Err(_) => return kept,
            Ok(read) => {
                let room = limit.saturating_sub(kept.len());
                kept.extend_from_slice(&buffer[..read.min(room)]);
            }
        }
    }
}

/// Reads `pipe` (at most `limit` bytes kept) on its own thread; the result arrives on the
/// returned channel.
pub fn read_in_background(
    pipe: Option<impl Read + Send + 'static>,
    limit: usize,
) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(read_all(pipe, limit));
    });
    receiver
}

/// Kills every process in `group`.
pub fn kill_group(group: rustix::process::Pid) {
    let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
}

/// A command that exited before its deadline, with at most the cap of each pipe.
#[derive(Debug)]
pub struct Bounded {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Why [`run_with_deadline`] returned no exit status.
#[derive(Debug, thiserror::Error)]
pub enum BoundedError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("it did not finish within {} seconds", .0.as_secs())]
    Timeout(Duration),
}

/// Runs `command` with no stdin in its own process group, keeping at most `limit` bytes of
/// each of stdout and stderr; kills the whole group if it has not exited by `timeout`.
///
/// # Errors
///
/// Returns [`BoundedError::Io`] when it cannot start or be waited on and
/// [`BoundedError::Timeout`] when it ran out of time.
pub fn run_with_deadline(
    command: &mut Command,
    timeout: Duration,
    limit: usize,
) -> Result<Bounded, BoundedError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let group = rustix::process::Pid::from_child(&child);
    let stdout = read_in_background(child.stdout.take(), limit);
    let stderr = read_in_background(child.stderr.take(), limit);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= timeout => {
                // The leader is unreaped, so the group id cannot have been reused.
                kill_group(group);
                let _ = child.wait();
                return Err(BoundedError::Timeout(timeout));
            }
            Ok(None) => std::thread::sleep(REAP_POLL),
            Err(error) => {
                kill_group(group);
                let _ = child.wait();
                return Err(error.into());
            }
        }
    };
    let collect = |pipe: &mpsc::Receiver<Vec<u8>>| {
        pipe.recv_timeout(PIPE_GRACE)
            .or_else(|_| {
                kill_group(group);
                pipe.recv_timeout(PIPE_GRACE)
            })
            .unwrap_or_default()
    };
    let stdout = collect(&stdout);
    let stderr = collect(&stderr);
    Ok(Bounded {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_past_its_deadline_is_killed() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "exec sleep 30"]);
        assert!(matches!(
            run_with_deadline(&mut command, Duration::ZERO, 64),
            Err(BoundedError::Timeout(_))
        ));
    }

    #[test]
    fn output_is_capped() -> Result<(), BoundedError> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf 0123456789; printf abcdef >&2"]);
        let finished = run_with_deadline(&mut command, Duration::from_secs(60), 4)?;
        assert!(finished.status.success());
        assert_eq!(finished.stdout, b"0123");
        assert_eq!(finished.stderr, b"abcd");
        Ok(())
    }
}
