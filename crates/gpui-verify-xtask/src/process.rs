//! Child-process helpers for the gate steps and the runner: line reads that survive bytes that
//! are not UTF-8, and waits that never leave a child running or unreaped.

use std::{
    io::{self, BufRead as _, BufReader, Read},
    process::{Child, ExitStatus},
    thread,
    time::{Duration, Instant},
};

/// How often [`wait_within`] checks whether the child has exited.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Calls `on_line` with each line `reader` yields: its raw bytes (newline included) and its text
/// without the line ending, with any byte that is not UTF-8 replaced, so one stray byte never
/// ends the read.
///
/// # Errors
///
/// Returns the first read error.
pub fn for_each_line(reader: impl Read, mut on_line: impl FnMut(&[u8], &str)) -> io::Result<()> {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        let text = line.strip_suffix(b"\n").unwrap_or(&line);
        let text = text.strip_suffix(b"\r").unwrap_or(text);
        on_line(&line, &String::from_utf8_lossy(text));
    }
}

/// Kills `child` and reaps it, so an abandoned child neither keeps running nor lingers. Both
/// steps are best effort: a child that already exited refuses the kill but is still reaped.
pub fn kill_and_reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Waits up to `budget` for `child` to exit. Past the budget the child is killed and reaped,
/// and `None` is returned.
///
/// # Errors
///
/// Returns an error when the child's state cannot be read; the child is then killed and reaped.
pub fn wait_within(child: &mut Child, budget: Duration) -> io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + budget;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) => {}
            Err(error) => {
                kill_and_reap(child);
                return Err(error);
            }
        }
        let now = Instant::now();
        if now >= deadline {
            kill_and_reap(child);
            return Ok(None);
        }
        thread::sleep(POLL_INTERVAL.min(deadline - now));
    }
}

#[cfg(test)]
mod tests {
    use super::{for_each_line, wait_within};
    use std::time::Duration;

    #[test]
    fn lines_survive_bytes_that_are_not_utf8() -> std::io::Result<()> {
        let input: &[u8] = b"first\r\nbad \xff byte\nlast";
        let mut raw = Vec::new();
        let mut text = Vec::new();
        for_each_line(input, |bytes, line| {
            raw.extend_from_slice(bytes);
            text.push(line.to_owned());
        })?;
        assert_eq!(raw, input);
        assert_eq!(text, ["first", "bad \u{fffd} byte", "last"]);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_child_past_its_budget_is_killed_and_reaped() -> std::io::Result<()> {
        use std::os::unix::process::ExitStatusExt as _;
        let mut child = std::process::Command::new("sleep").arg("30").spawn()?;
        assert_eq!(wait_within(&mut child, Duration::ZERO)?, None);
        let reaped = child.try_wait()?;
        assert_eq!(reaped.and_then(|status| status.signal()), Some(9));
        Ok(())
    }
}
