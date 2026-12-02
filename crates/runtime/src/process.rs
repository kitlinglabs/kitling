//! Child-process pieces shared by every command Kitling runs: capped pipe reads, a reader
//! thread per pipe, and killing a whole process group.

use std::io::Read;
use std::sync::mpsc;

/// How many bytes one read takes from a pipe.
const READ_CHUNK: usize = 8 * 1024;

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
