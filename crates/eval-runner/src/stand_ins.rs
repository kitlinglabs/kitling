//! Logging stand-ins for the CLIs a skill runs.
//!
//! A case lists the tools it stands in for; each becomes a small shell script first on the
//! trial's `PATH`. Every call appends one record to the trial's log and prints the case's reply,
//! so grading stays deterministic and the trial never reaches a real service.
//!
//! The log holds one record per call: the tool name and each argument, each followed by the
//! unit separator (0x1F), and the record ended by the record separator (0x1E). Arguments may
//! hold newlines, so lines can't separate records.

use std::fs;
use std::io::{self, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use domain::eval_suite::StandIn;
use engine::eval_trial::StandInCall;

pub const LOG_FILE: &str = "stand-ins.log";

/// The most of the log read back: thousands of calls. A call cut there is the last one read.
const MAX_LOG_BYTES: u64 = 16 * 1024 * 1024;

const UNIT: char = '\u{1f}';
const RECORD: char = '\u{1e}';

pub fn install(stand_ins: &[StandIn], bin: &Path, replies: &Path, log: &Path) -> io::Result<()> {
    fs::create_dir_all(bin)?;
    fs::create_dir_all(replies)?;
    for stand_in in stand_ins {
        let reply = replies.join(&stand_in.tool);
        fs::write(&reply, &stand_in.reply)?;
        // One write per call, so calls made at the same time don't mix in the log.
        // `/bin/cat` by its path: a bare `cat` would find a stand-in named `cat` and never end.
        let script = format!(
            "#!/bin/sh\n\
             call=$(printf '%s\\037' {tool} \"$@\")\n\
             printf '%s\\036' \"$call\" >> {log}\n\
             /bin/cat {reply}\n",
            tool = shell_quote(&stand_in.tool),
            log = shell_quote(&log.to_string_lossy()),
            reply = shell_quote(&reply.to_string_lossy()),
        );
        let path = bin.join(&stand_in.tool);
        fs::write(&path, script)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

/// Puts the stand-ins first again in a login shell. macOS's `/etc/zprofile` and `/etc/profile`
/// move the system folders to the front of `PATH`, so a harness that runs commands in a login
/// shell (Codex does) would find the real `git` first. These files in the trial's `home` run
/// after those; `bash` and `sh` both read `.profile`.
pub fn lead_login_shells(home: &Path, bin: &Path) -> io::Result<()> {
    let profile = format!(
        "export PATH={}:\"$PATH\"\n",
        shell_quote(&bin.to_string_lossy())
    );
    for name in [".zprofile", ".profile"] {
        fs::write(home.join(name), &profile)?;
    }
    Ok(())
}

#[must_use]
pub fn read_calls(log: &Path) -> Vec<StandInCall> {
    let mut bytes = Vec::new();
    if fs::File::open(log)
        .and_then(|log| log.take(MAX_LOG_BYTES).read_to_end(&mut bytes))
        .is_err()
    {
        return Vec::new();
    }
    // An argument may be any bytes; one that isn't UTF-8 mustn't lose the other calls.
    String::from_utf8_lossy(&bytes)
        .split(RECORD)
        .filter(|record| !record.is_empty())
        .filter_map(|record| {
            // Every field ends with the unit separator; past the last one there is nothing.
            let mut fields = record.strip_suffix(UNIT).unwrap_or(record).split(UNIT);
            let tool = fields.next()?.to_owned();
            Some(StandInCall {
                tool,
                arguments: fields.map(str::to_owned).collect(),
            })
        })
        .collect()
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use harnesses::trial::Next;

    use crate::process::{self, Ending, Stdin};

    #[test]
    fn a_stand_in_logs_its_call_and_prints_its_reply() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::TempDir::new()?;
        let log = folder.path().join(LOG_FILE);
        install(
            &[StandIn {
                tool: "gh".to_owned(),
                reply: br#"{"url":"https://example.test/pr/1"}"#.to_vec(),
            }],
            &folder.path().join("bin"),
            &folder.path().join("replies"),
            &log,
        )?;
        let output = Command::new(folder.path().join("bin/gh"))
            .args(["pr", "create", "--title", "it's\nmultiline", "", "a b"])
            .output()?;
        assert_eq!(output.stdout, br#"{"url":"https://example.test/pr/1"}"#);
        Command::new(folder.path().join("bin/gh")).output()?;
        assert_eq!(
            read_calls(&log),
            [
                StandInCall {
                    tool: "gh".to_owned(),
                    arguments: ["pr", "create", "--title", "it's\nmultiline", "", "a b"]
                        .map(str::to_owned)
                        .to_vec(),
                },
                StandInCall {
                    tool: "gh".to_owned(),
                    arguments: Vec::new(),
                }
            ]
        );
        Ok(())
    }

    #[test]
    fn an_argument_that_is_not_utf8_loses_no_call() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::ffi::OsStrExt as _;
        let folder = tempfile::TempDir::new()?;
        let log = folder.path().join(LOG_FILE);
        install(
            &[StandIn {
                tool: "gh".to_owned(),
                reply: Vec::new(),
            }],
            &folder.path().join("bin"),
            &folder.path().join("replies"),
            &log,
        )?;
        let gh = folder.path().join("bin/gh");
        Command::new(&gh).arg("status").output()?;
        Command::new(&gh)
            .arg(std::ffi::OsStr::from_bytes(b"a\xff"))
            .arg("ends in a newline\n")
            .output()?;
        let calls: Vec<Vec<String>> = read_calls(&log)
            .into_iter()
            .map(|call| call.arguments)
            .collect();
        assert_eq!(
            calls,
            [
                vec!["status".to_owned()],
                vec!["a\u{fffd}".to_owned(), "ends in a newline\n".to_owned()],
            ]
        );
        Ok(())
    }

    #[test]
    fn a_stand_in_named_cat_prints_its_reply_once() -> Result<(), Box<dyn std::error::Error>> {
        let folder = tempfile::TempDir::new()?;
        let bin = folder.path().join("bin");
        let log = folder.path().join(LOG_FILE);
        install(
            &[StandIn {
                tool: "cat".to_owned(),
                reply: b"meow".to_vec(),
            }],
            &bin,
            &folder.path().join("replies"),
            &log,
        )?;
        let mut printed = Vec::new();
        // The deadline ends the whole process group, should the stand-in ever call itself.
        let finished = process::run(
            Command::new(bin.join("cat"))
                .arg("notes.md")
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display())),
            Stdin::Null,
            Duration::from_secs(5),
            &AtomicBool::new(false),
            |line| {
                printed.push(line.to_owned());
                Next::Continue
            },
        )?;
        assert_eq!(finished.ending, Ending::Exited);
        assert_eq!(printed, ["meow"]);
        assert_eq!(
            read_calls(&log),
            [StandInCall {
                tool: "cat".to_owned(),
                arguments: vec!["notes.md".to_owned()],
            }]
        );
        Ok(())
    }
}
