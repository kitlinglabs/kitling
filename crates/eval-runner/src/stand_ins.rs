//! Logging stand-ins for the CLIs a skill runs (docs/evals-plan.md, Stand-in tools).
//!
//! A case lists the tools it stands in for; each becomes a small shell script first on the
//! trial's `PATH`. Every call appends one record to the trial's log and prints the case's reply,
//! so grading stays deterministic and the trial never reaches a real service.
//!
//! The log holds one record per call: the tool name and each argument, each followed by the
//! unit separator (0x1F), and the record ended by the record separator (0x1E). Arguments may
//! hold newlines, so lines can't separate records.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use domain::eval_suite::StandIn;
use engine::eval_trial::StandInCall;

/// The log file's name in the trial folder.
pub const LOG_FILE: &str = "stand-ins.log";

const UNIT: char = '\u{1f}';
const RECORD: char = '\u{1e}';

/// Writes each stand-in into `bin`, logging to `log` and replying from `replies`.
///
/// # Errors
///
/// Returns an I/O error when a script or reply can't be written.
pub fn install(stand_ins: &[StandIn], bin: &Path, replies: &Path, log: &Path) -> io::Result<()> {
    fs::create_dir_all(bin)?;
    fs::create_dir_all(replies)?;
    for stand_in in stand_ins {
        let reply = replies.join(&stand_in.tool);
        fs::write(&reply, &stand_in.reply)?;
        let script = format!(
            "#!/bin/sh\n\
             {{ printf '%s\\037' {tool} \"$@\"; printf '\\036'; }} >> {log}\n\
             cat {reply}\n",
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

/// The calls in a stand-in log; a missing log means no calls.
#[must_use]
pub fn read_calls(log: &Path) -> Vec<StandInCall> {
    let Ok(text) = fs::read_to_string(log) else {
        return Vec::new();
    };
    text.split(RECORD)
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
}
