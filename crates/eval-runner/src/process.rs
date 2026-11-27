//! Runs one child for a trial, a judge or a probe.
//!
//! The child gets its own process group; stdout is read line by line under a deadline, a cancel
//! flag, and an early stop the caller decides. However the run ends (an exit, a stop, or a
//! panic in the caller), the whole group is killed before its leader is reaped, so no tool the
//! agent started outlives the trial.

use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use harnesses::trial::Next;

/// How often the loop checks the deadline and the cancel flag while no line arrives.
const POLL: Duration = Duration::from_millis(100);
/// How often the loop checks whether a child that closed stdout has exited.
const REAP_POLL: Duration = Duration::from_millis(5);
/// How long stderr may stay open once the group is killed (a process that left the group).
const STDERR_GRACE: Duration = Duration::from_millis(500);
/// The most stderr kept, for an infrastructure failure's detail.
const MAX_STDERR_BYTES: usize = 16 * 1024;
/// The longest stdout line kept; the rest of a longer line is read and dropped, so one line
/// can't hold unbounded memory.
pub const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Why the child stopped.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ending {
    /// It exited by itself.
    Exited,
    /// The caller asked to stop: it has what it needs.
    StoppedEarly,
    /// The deadline passed.
    TimedOut,
    /// The run was cancelled.
    Cancelled,
}

/// A finished child.
#[derive(Debug)]
pub struct Finished {
    pub ending: Ending,
    pub status: Option<ExitStatus>,
    pub stderr: String,
    /// Stdout lines longer than [`MAX_LINE_BYTES`], each passed on cut there.
    pub cut_lines: usize,
}

/// The child's stdin.
#[derive(Debug)]
pub enum Stdin<'a> {
    /// Nothing: stdin is null.
    Null,
    /// Written, then closed (a prompt on stdin).
    Once(&'a [u8]),
    /// A conversation such as ACP's JSON-RPC: these lines are written at once, each reply's
    /// lines after it, and stdin closes when stdout does.
    Conversation(Vec<String>),
}

/// What the caller does after a line: go on or stop, and lines to write (in a conversation).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Reply {
    pub next: Next,
    pub send: Vec<String>,
}

impl From<Next> for Reply {
    fn from(next: Next) -> Self {
        Self {
            next,
            send: Vec::new(),
        }
    }
}

/// Spawns `command` in a new process group, writes `stdin`, and feeds each stdout line to
/// `on_line` until the child exits, `on_line` asks to stop, `deadline` passes or `cancel` is
/// set. Stdin is written on its own thread, so a child that writes before it reads cannot
/// deadlock the run.
///
/// # Errors
///
/// Returns the spawn error when the command cannot start.
pub fn run<R: Into<Reply>>(
    command: &mut Command,
    stdin: Stdin<'_>,
    deadline: Duration,
    cancel: &AtomicBool,
    mut on_line: impl FnMut(&str) -> R,
) -> std::io::Result<Finished> {
    command
        .stdin(if matches!(stdin, Stdin::Null) {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = ChildGroup::spawn(command)?;
    // The readers start before anything is written, so neither side can fill a pipe the other
    // is not draining.
    let cut_lines = Arc::new(AtomicUsize::new(0));
    let lines = read_lines(group.child.stdout.take(), Arc::clone(&cut_lines));
    let stderr = read_stderr(group.child.stderr.take());
    let mut writer = write_in_background(group.child.stdin.take());
    match (&writer, stdin) {
        (Some(open), Stdin::Conversation(first)) => send(open, &first),
        (Some(open), Stdin::Once(bytes)) => {
            if !bytes.is_empty() {
                let _ = open.send(bytes.to_vec());
            }
            writer = None;
        }
        _ => {}
    }
    let started = Instant::now();
    let mut stdout_open = true;
    let ending = loop {
        if cancel.load(Ordering::Relaxed) {
            break Ending::Cancelled;
        }
        let Some(left) = deadline.checked_sub(started.elapsed()) else {
            break Ending::TimedOut;
        };
        if !stdout_open {
            // Stdout is closed but the child may run on: wait for it under the same deadline.
            if group.leader_exited() {
                break Ending::Exited;
            }
            std::thread::sleep(left.min(REAP_POLL));
            continue;
        }
        match lines.recv_timeout(left.min(POLL)) {
            Ok(line) => {
                let reply = on_line(&line).into();
                if let Some(open) = &writer {
                    send(open, &reply.send);
                }
                if reply.next == Next::Stop {
                    break Ending::StoppedEarly;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                stdout_open = false;
                writer = None;
            }
        }
    };
    drop(writer);
    let status = group.finish();
    let stderr = stderr.recv_timeout(STDERR_GRACE).unwrap_or_default();
    Ok(Finished {
        ending,
        status,
        stderr,
        cut_lines: cut_lines.load(Ordering::Relaxed),
    })
}

/// Writes `lines`, each followed by a newline, in one batch.
fn send(writer: &mpsc::Sender<Vec<u8>>, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let bytes = lines
        .iter()
        .flat_map(|line| line.bytes().chain(*b"\n"))
        .collect();
    let _ = writer.send(bytes);
}

/// A child leading its own process group. The group is signalled only while the leader is
/// unreaped (running or a zombie), so its id cannot have been reused by an unrelated group.
/// Dropping it, on a panic or an early return, kills the group and reaps the leader.
struct ChildGroup {
    child: Child,
    reaped: bool,
}

impl ChildGroup {
    fn spawn(command: &mut Command) -> std::io::Result<Self> {
        let child = command.process_group(0).spawn()?;
        Ok(Self {
            child,
            reaped: false,
        })
    }

    /// Whether the leader has exited, leaving it unreaped so the group id stays reserved.
    fn leader_exited(&self) -> bool {
        let options = rustix::process::WaitIdOptions::EXITED
            | rustix::process::WaitIdOptions::NOHANG
            | rustix::process::WaitIdOptions::NOWAIT;
        // An error means there is nothing to wait for; `finish` then kills before it reaps.
        !matches!(
            rustix::process::waitid(rustix::process::WaitId::Pid(self.pid()), options),
            Ok(None)
        )
    }

    /// Kills whatever is left of the group (stragglers the leader started, or the leader
    /// itself), then reaps the leader.
    fn finish(&mut self) -> Option<ExitStatus> {
        if self.reaped {
            return None;
        }
        let _ = rustix::process::kill_process_group(self.pid(), rustix::process::Signal::KILL);
        self.reaped = true;
        self.child.wait().ok()
    }

    fn pid(&self) -> rustix::process::Pid {
        rustix::process::Pid::from_child(&self.child)
    }
}

impl Drop for ChildGroup {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// Sends each stdout line, without its line ending and read as UTF-8 with any invalid bytes
/// replaced, counting in `cut_lines` the lines cut at [`MAX_LINE_BYTES`].
fn read_lines(stdout: Option<ChildStdout>, cut_lines: Arc<AtomicUsize>) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    if let Some(stdout) = stdout {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            while let Ok(Some(cut)) = read_capped_line(&mut reader, &mut line, MAX_LINE_BYTES) {
                if cut {
                    cut_lines.fetch_add(1, Ordering::Relaxed);
                }
                if sender
                    .send(String::from_utf8_lossy(&line).into_owned())
                    .is_err()
                {
                    break;
                }
            }
        });
    }
    receiver
}

/// Reads one line into `line` (cleared first) without its `\n` or `\r\n`, keeping at most
/// `cap` bytes and reading past the rest. `None` at the end of input; else whether it was cut.
fn read_capped_line(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    cap: usize,
) -> std::io::Result<Option<bool>> {
    line.clear();
    let limit = u64::try_from(cap).unwrap_or(u64::MAX).saturating_add(1);
    if reader.by_ref().take(limit).read_until(b'\n', line)? == 0 {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        return Ok(Some(false));
    }
    if line.len() <= cap {
        // The last line, with no newline after it.
        return Ok(Some(false));
    }
    line.truncate(cap);
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            break;
        }
        if let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
            reader.consume(end + 1);
            break;
        }
        let length = buffer.len();
        reader.consume(length);
    }
    Ok(Some(true))
}

/// Keeps the first [`MAX_STDERR_BYTES`] of stderr and drains the rest, so a child that writes
/// more never meets a closed pipe.
fn read_stderr(stderr: Option<ChildStderr>) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    if let Some(mut stderr) = stderr {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = (&mut stderr)
                .take(MAX_STDERR_BYTES as u64)
                .read_to_end(&mut bytes);
            let _ = std::io::copy(&mut stderr, &mut std::io::sink());
            let _ = sender.send(String::from_utf8_lossy(&bytes).into_owned());
        });
    }
    receiver
}

/// Writes each batch sent on the returned channel to `stdin`; dropping every sender closes it.
fn write_in_background(stdin: Option<ChildStdin>) -> Option<mpsc::Sender<Vec<u8>>> {
    let mut pipe = stdin?;
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        for bytes in receiver {
            // A child that exits without reading leaves a broken pipe; its output says why.
            if pipe.write_all(&bytes).and_then(|()| pipe.flush()).is_err() {
                return;
            }
        }
    });
    Some(sender)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(input: &[u8], cap: usize) -> Vec<(String, bool)> {
        let mut reader = std::io::BufReader::with_capacity(4, input);
        let mut line = Vec::new();
        let mut read = Vec::new();
        while let Ok(Some(cut)) = read_capped_line(&mut reader, &mut line, cap) {
            read.push((String::from_utf8_lossy(&line).into_owned(), cut));
        }
        read
    }

    #[test]
    fn a_long_line_is_cut_at_the_cap_and_the_next_line_is_whole() {
        assert_eq!(
            lines(b"abcdefghij\r\nok\nlast", 4),
            [
                ("abcd".to_owned(), true),
                ("ok".to_owned(), false),
                ("last".to_owned(), false)
            ]
        );
        assert_eq!(lines(b"abcd\n", 4), [("abcd".to_owned(), false)]);
        assert_eq!(lines(b"\xff\n", 4), [("\u{fffd}".to_owned(), false)]);
    }
}
