//! `kitling eval <folder>` end to end with a fake `claude`: a shell script that prints scripted
//! stream-json. No real harness runs.

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

use crate::support::IsolatedHome;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// How the fake `claude` answers each try.
#[derive(Clone, Copy)]
enum Fake {
    LoadsTheSkill,
    SignedOut,
    /// Presses Ctrl-C on `kitling`, then runs on.
    Interrupted,
    /// Closes the terminal `kitling` runs in, then runs on.
    HungUp,
    /// The same, but then loads the skill.
    HungUpThenLoads,
}

const LOADS: &str = r#"printf '%s\n' '{"type":"system","subtype":"init","model":"haiku"}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Skill","input":{"skill":"kitling:haiku-writer"}}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"ok","usage":{"input_tokens":10,"output_tokens":5}}'"#;
const SIGNED_OUT: &str = r#"printf '%s\n' '{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login","usage":{"input_tokens":0,"output_tokens":0}}'"#;

impl Fake {
    fn script(self) -> String {
        match self {
            Self::LoadsTheSkill => LOADS.to_owned(),
            Self::SignedOut => SIGNED_OUT.to_owned(),
            Self::Interrupted => "kill -INT $PPID\nexec sleep 30".to_owned(),
            Self::HungUp => "kill -HUP $PPID\nexec sleep 30".to_owned(),
            Self::HungUpThenLoads => format!("kill -HUP $PPID\n{LOADS}"),
        }
    }
}

struct Eval {
    isolated: IsolatedHome,
    skill: PathBuf,
    bin: PathBuf,
}

impl Eval {
    fn new() -> std::io::Result<Self> {
        let isolated = IsolatedHome::new()?;
        let skill = isolated.root().join("haiku-writer");
        let bin = isolated.root().join("bin");
        std::fs::create_dir_all(&bin)?;
        std::fs::create_dir_all(isolated.root().join("tmp"))?;
        std::fs::create_dir_all(skill.join("evals/asks/graders"))?;
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: haiku-writer\ndescription: Writes haiku. Use when the user asks for a haiku.\n---\n\n# Haiku\n",
        )?;
        std::fs::write(skill.join("evals/asks/prompt.md"), "Write a haiku.")?;
        std::fs::write(
            skill.join("evals/asks/graders/loads.md"),
            "---\ntype: tool_used\ntool: Skill\n---\n",
        )?;
        Ok(Self {
            isolated,
            skill,
            bin,
        })
    }

    fn run(&self, fake: Fake) -> std::io::Result<Output> {
        self.command(fake)?.output()
    }

    fn command(&self, fake: Fake) -> std::io::Result<Command> {
        let claude = self.bin.join("claude");
        std::fs::write(
            &claude,
            format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.330 (Claude Code)'; exit 0; fi\necho $$ > '{}'\n{}\n",
                self.started().display(),
                fake.script()
            ),
        )?;
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))?;
        let mut command = self.isolated.kitling();
        command
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env("TMPDIR", self.isolated.root().join("tmp"))
            .args(["--json", "eval"])
            .arg(&self.skill)
            .args(["--model", "haiku", "--trials", "1", "--write-results"])
            .stdin(Stdio::null());
        Ok(command)
    }

    /// Where the last `claude` started wrote its process ID.
    fn started(&self) -> PathBuf {
        self.isolated.root().join("started")
    }

    fn claude_is_running(&self) -> std::io::Result<bool> {
        let pid = std::fs::read_to_string(self.started())?;
        let probe = Command::new("/bin/kill")
            .args(["-0", pid.trim()])
            .output()?;
        Ok(probe.status.success())
    }
}

fn results(skill: &Path) -> std::io::Result<BTreeMap<PathBuf, Vec<u8>>> {
    let folder = skill.join("evals/results");
    if !folder.exists() {
        return Ok(BTreeMap::new());
    }
    std::fs::read_dir(folder)?
        .map(|entry| {
            let path = entry?.path();
            let content = std::fs::read(&path)?;
            Ok((path, content))
        })
        .collect()
}

#[test]
fn a_run_that_failed_or_was_stopped_says_so_and_keeps_the_earlier_results() -> TestResult {
    let eval = Eval::new()?;
    let ended = |output: &Output| -> Result<(Option<i32>, Value), serde_json::Error> {
        let report: Value = serde_json::from_slice(&output.stdout)?;
        Ok((output.status.code(), report["runStatus"].clone()))
    };
    let done = eval.run(Fake::LoadsTheSkill)?;
    assert_eq!(ended(&done)?, (Some(0), "done".into()), "{done:?}");
    let written = results(&eval.skill)?;
    assert_eq!(written.len(), 1);

    for (fake, code, status, said) in [
        (
            Fake::SignedOut,
            1,
            "failed",
            "the run failed: no try could finish",
        ),
        (
            Fake::Interrupted,
            130,
            "cancelled",
            "the run was stopped before it finished",
        ),
        (
            Fake::HungUp,
            130,
            "cancelled",
            "the run was stopped before it finished",
        ),
    ] {
        let output = eval.run(fake)?;
        assert_eq!(ended(&output)?, (Some(code), status.into()), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(said), "{stderr}");
        assert_eq!(results(&eval.skill)?, written, "{status}");
        assert!(!eval.claude_is_running()?, "{status}");
        assert_eq!(
            std::fs::read_dir(eval.isolated.root().join("tmp"))?.count(),
            0,
            "{status}"
        );
    }
    Ok(())
}

#[test]
fn a_run_under_nohup_goes_on_when_its_terminal_closes() -> TestResult {
    let eval = Eval::new()?;
    let kitling = eval.command(Fake::HungUpThenLoads)?;
    let output = Command::new("/bin/sh")
        .args(["-c", r#"trap '' HUP; exec "$0" "$@""#])
        .arg(kitling.get_program())
        .args(kitling.get_args())
        .envs(
            kitling
                .get_envs()
                .filter_map(|(name, value)| value.map(|value| (name, value))),
        )
        .stdin(Stdio::null())
        .output()?;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report["runStatus"], "done", "{report}");
    Ok(())
}
