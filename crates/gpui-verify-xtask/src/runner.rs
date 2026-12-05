//! The runner contract (`<app> verify`): arguments in, JSON Lines in the app's schema out.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command as ProcessCommand, Stdio},
    thread,
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::process::{for_each_line, kill_and_reap, wait_within};
use crate::{EXIT_RUNTIME, EXIT_USAGE, Shots, failure};

/// The runner's exit code for usage errors or a refused sandbox.
const RUNNER_EXIT_USAGE: i32 = 2;
/// The runner's exit code when any scenario failed.
const RUNNER_EXIT_FAILURES: i32 = 4;
/// The runner's exit code for a runtime failure, including any scenario that errored.
const RUNNER_EXIT_RUNTIME: i32 = 7;

/// The outcome of one scenario × theme × width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    Fail,
    Error,
}

/// One expectation, rule, or settle failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub expectation: String,
    pub actual: String,
}

/// A captured screenshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shot {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// One `kind: "result"` line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioResult {
    pub scenario: String,
    pub theme: String,
    pub width: String,
    pub status: Status,
    #[serde(default)]
    pub settled: bool,
    #[serde(default)]
    pub failures: Vec<Failure>,
    #[serde(default)]
    pub a11y_summary: Vec<String>,
    #[serde(default)]
    pub shot: Option<Shot>,
    #[serde(default)]
    pub logs: Vec<String>,
}

/// The final `kind: "summary"` line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub passed: u32,
    pub failed: u32,
    pub errored: u32,
    /// Machine rendering fingerprint; absent when no shot was taken.
    #[serde(default)]
    pub fingerprint: Option<String>,
}

/// A parsed stdout line.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Line {
    Result(ScenarioResult),
    Summary(Summary),
}

#[derive(Deserialize)]
struct Envelope {
    schema: String,
}

/// Parses one stdout line, rejecting other schemas.
///
/// # Errors
///
/// Returns an error when the line is not a `schema` result or summary.
pub fn parse_line(schema: &str, line: &str) -> Result<Line> {
    let envelope: Envelope =
        serde_json::from_str(line).with_context(|| format!("runner wrote non-JSON: {line}"))?;
    anyhow::ensure!(
        envelope.schema == schema,
        "runner wrote schema {}, expected {schema}",
        envelope.schema
    );
    serde_json::from_str(line).with_context(|| format!("runner wrote an invalid line: {line}"))
}

/// Everything the runner reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerOutput {
    pub results: Vec<ScenarioResult>,
    pub summary: Summary,
}

/// Collects parsed lines into results and the summary that must close them.
///
/// # Errors
///
/// Returns an error when a line is invalid or the summary is missing or not last.
pub fn collect<I, S>(schema: &str, lines: I) -> Result<RunnerOutput>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut results = Vec::new();
    let mut summary = None;
    for line in lines {
        let line = line.as_ref().trim();
        if line.is_empty() {
            continue;
        }
        anyhow::ensure!(summary.is_none(), "runner wrote a line after its summary");
        match parse_line(schema, line)? {
            Line::Result(result) => results.push(result),
            Line::Summary(value) => summary = Some(value),
        }
    }
    let summary = summary.context("runner exited without a summary line")?;
    Ok(RunnerOutput { results, summary })
}

/// Which theme × width frames the runner renders for each scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frames {
    /// Both themes at both widths.
    Every,
    /// One frame: the light theme at the regular width (a timing run, where every frame
    /// costs a fresh copy of the data).
    LightRegular,
}

/// How to invoke the runner.
pub struct Invocation<'a> {
    pub config: &'a Config,
    pub binary: &'a Path,
    pub sandbox: &'a Path,
    pub home: &'a Path,
    pub data_dir: &'a Path,
    pub out: &'a Path,
    pub scenarios: &'a [String],
    pub adhoc: Option<&'a Path>,
    pub shots: Shots,
    pub frames: Frames,
}

impl Invocation<'_> {
    fn arguments(&self) -> Vec<std::ffi::OsString> {
        let mut arguments: Vec<std::ffi::OsString> = vec![
            "verify".into(),
            "--sandbox".into(),
            self.sandbox.into(),
            "--data-dir".into(),
            self.data_dir.into(),
            "--out".into(),
            self.out.into(),
        ];
        for scenario in self.scenarios {
            arguments.push("--scenario".into());
            arguments.push(scenario.into());
        }
        if let Some(adhoc) = self.adhoc {
            arguments.push("--adhoc".into());
            arguments.push(adhoc.into());
        }
        if self.shots == Shots::Skip {
            arguments.push("--no-shots".into());
        }
        if self.frames == Frames::LightRegular {
            arguments.extend(["--themes", "light", "--widths", "regular"].map(Into::into));
        }
        arguments
    }
}

/// Runs the runner inside the sandbox with a cleared environment (see [`environment`]),
/// passing stderr through and parsing stdout with [`interpret`]. A runner still going after
/// [`Config::runner_timeout`] is killed.
///
/// # Errors
///
/// Returns the failures [`interpret`] describes, or a runtime failure when the runner cannot
/// be started or read, or runs past its timeout.
pub fn run(invocation: &Invocation<'_>) -> Result<RunnerOutput> {
    let mut child = ProcessCommand::new(invocation.binary)
        .args(invocation.arguments())
        .env_clear()
        .envs(environment(
            std::env::vars_os(),
            invocation.home,
            invocation.sandbox,
            invocation.config.sandbox_env,
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("could not start {}", invocation.binary.display()))?;
    let Some(stdout) = child.stdout.take() else {
        kill_and_reap(&mut child);
        anyhow::bail!("runner stdout was not piped");
    };
    // Read on a thread so this one can enforce the timeout.
    let reader = thread::spawn(move || {
        let mut lines = Vec::new();
        for_each_line(stdout, |_, line| lines.push(line.to_owned())).map(|()| lines)
    });
    let timeout = invocation.config.runner_timeout;
    let status = wait_within(&mut child, timeout).context("could not wait for the runner")?;
    let Some(status) = status else {
        // The reader thread ends when the killed runner's stdout closes; nothing waits for it.
        return Err(failure(
            EXIT_RUNTIME,
            format!(
                "runner did not finish within {}s and was killed; see its stderr above",
                timeout.as_secs()
            ),
        ));
    };
    let lines = reader
        .join()
        .map_err(|_| anyhow::anyhow!("the runner stdout reader panicked"))?
        .context("could not read runner stdout")?;
    interpret(invocation.config.schema, status.code(), &lines)
}

/// Variables the runner inherits from xtask; everything else is dropped, so nothing pointing at
/// the real machine (an agent's config folder, a socket, `XDG_*`, a stray sandbox variable)
/// reaches it.
///
/// - `PATH`: the conventional minimum for any child process; the runner spawns no tools, but
///   system frameworks may look up helpers through it.
/// - `TMPDIR`: macOS's per-user temporary directory, which `std::env::temp_dir` and system
///   frameworks (Metal's shader cache among them) read.
/// - `RUST_BACKTRACE`, `RUST_LOG`: diagnostics only.
///
/// Locale variables are left out on purpose so shots do not vary with the caller's locale.
const INHERITED: [&str; 4] = ["PATH", "TMPDIR", "RUST_BACKTRACE", "RUST_LOG"];

/// The runner's whole environment.
///
/// [`INHERITED`] variables taken from `parent`, then `HOME` pointed at the sandbox home and
/// `sandbox_env` at the sandbox. The caller clears the inherited environment before applying it.
pub fn environment(
    parent: impl IntoIterator<Item = (OsString, OsString)>,
    home: &Path,
    sandbox: &Path,
    sandbox_env: &str,
) -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = parent
        .into_iter()
        .filter(|(key, _)| INHERITED.iter().any(|inherited| key == inherited))
        .collect();
    environment.push(("HOME".into(), home.into()));
    environment.push((sandbox_env.into(), sandbox.into()));
    environment
}

/// Maps the runner's exit `code` and stdout `lines` to its output.
///
/// Exit `0` and `4` yield the parsed output (failures are in the results). Exit `7` does too
/// when stdout holds a complete report, because an errored scenario exits 7 after reporting
/// every frame; the errors are then in the results and the summary.
///
/// # Errors
///
/// Returns a usage failure for exit 2 and a runtime failure for any other exit, a crash, an
/// exit 7 without a complete report, or exit 0 or 4 with output that breaks the contract.
pub fn interpret(schema: &str, code: Option<i32>, lines: &[String]) -> Result<RunnerOutput> {
    match code {
        Some(0 | RUNNER_EXIT_FAILURES) => collect(schema, lines).map_err(|error| {
            failure(
                EXIT_RUNTIME,
                format!("runner output broke the contract: {error:#}"),
            )
        }),
        Some(RUNNER_EXIT_RUNTIME) => collect(schema, lines).map_err(|error| {
            failure(
                EXIT_RUNTIME,
                format!(
                    "runner failed with exit {RUNNER_EXIT_RUNTIME} before reporting \
                     ({error:#}); see its stderr above"
                ),
            )
        }),
        Some(RUNNER_EXIT_USAGE) => Err(failure(
            EXIT_USAGE,
            "runner refused its arguments or sandbox (exit 2); see its stderr above",
        )),
        Some(code) => Err(failure(
            EXIT_RUNTIME,
            format!("runner failed with exit {code}; see its stderr above"),
        )),
        None => Err(failure(EXIT_RUNTIME, "runner was killed by a signal")),
    }
}

/// One `kind: "scenario"` line printed by `--list`.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum ListLine {
    Scenario { id: String },
}

/// Parses `--list` output into scenario ids, in registry order.
///
/// # Errors
///
/// Returns an error when a line is not a `schema` scenario line.
pub fn parse_scenario_ids<I, S>(schema: &str, lines: I) -> Result<Vec<String>>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut ids = Vec::new();
    for line in lines {
        let line = line.as_ref().trim();
        if line.is_empty() {
            continue;
        }
        let envelope: Envelope = serde_json::from_str(line)
            .with_context(|| format!("runner listed non-JSON: {line}"))?;
        anyhow::ensure!(
            envelope.schema == schema,
            "runner listed schema {}, expected {schema}",
            envelope.schema
        );
        let ListLine::Scenario { id } = serde_json::from_str(line)
            .with_context(|| format!("runner listed an invalid line: {line}"))?;
        ids.push(id);
    }
    Ok(ids)
}

/// Asks the runner for every registered scenario id (`<app> verify --list`). Listing
/// reads only the registry, but it runs under the same cleared environment as a real run.
///
/// # Errors
///
/// Returns a runtime failure when the runner cannot start, exits non-zero, or lists invalid
/// lines.
pub fn list(config: &Config, binary: &Path, home: &Path, sandbox: &Path) -> Result<Vec<String>> {
    let output = ProcessCommand::new(binary)
        .args(["verify", "--list"])
        .env_clear()
        .envs(environment(
            std::env::vars_os(),
            home,
            sandbox,
            config.sandbox_env,
        ))
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("could not start {}", binary.display()))?;
    if !output.status.success() {
        return Err(failure(
            EXIT_RUNTIME,
            format!(
                "`{} verify --list` failed with {}; see its stderr above",
                config.binary, output.status
            ),
        ));
    }
    parse_scenario_ids(
        config.schema,
        String::from_utf8_lossy(&output.stdout).lines(),
    )
    .map_err(|error| {
        failure(
            EXIT_RUNTIME,
            format!("runner list broke the contract: {error:#}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{Line, Status, collect, environment, interpret, parse_line, parse_scenario_ids};
    use crate::{EXIT_RUNTIME, exit_code};

    const SCHEMA: &str = "kitling.verify/1";
    const SANDBOX_ENV: &str = "KITLING_VERIFY_SANDBOX";
    use std::{ffi::OsString, path::Path};

    const RESULT: &str = r#"{"schema":"kitling.verify/1","kind":"result","scenario":"resources/empty","theme":"dark","width":"compact","status":"fail","settled":true,"failures":[{"expectation":"present(button \"Add\")","actual":"absent; nearest: button \"Add skill\""}],"a11y_summary":["heading \"No skills yet\""],"shot":{"path":"/out/resources-empty.dark.compact.png","width":720,"height":800},"logs":["WARN x"]}"#;
    const NO_SHOT: &str = r#"{"schema":"kitling.verify/1","kind":"result","scenario":"settings/general","theme":"light","width":"regular","status":"pass","settled":true,"failures":[],"a11y_summary":[],"shot":null,"logs":[]}"#;
    const SUMMARY: &str = r#"{"schema":"kitling.verify/1","kind":"summary","passed":1,"failed":1,"errored":0,"fingerprint":"macos-15.5/apple-m3/2x"}"#;

    #[test]
    fn parses_the_documented_lines() -> anyhow::Result<()> {
        let Line::Result(result) = parse_line(SCHEMA, RESULT)? else {
            anyhow::bail!("expected a result");
        };
        assert_eq!(result.status, Status::Fail);
        assert_eq!(result.failures.len(), 1);
        assert_eq!(result.shot.map(|shot| shot.width), Some(720));
        let Line::Summary(summary) = parse_line(SCHEMA, SUMMARY)? else {
            anyhow::bail!("expected a summary");
        };
        assert_eq!(
            summary.fingerprint.as_deref(),
            Some("macos-15.5/apple-m3/2x")
        );
        Ok(())
    }

    #[test]
    fn collects_results_until_the_summary() -> anyhow::Result<()> {
        let output = collect(SCHEMA, [RESULT, "", NO_SHOT, SUMMARY])?;
        assert_eq!(output.results.len(), 2);
        assert!(output.results[1].shot.is_none());
        assert_eq!(output.summary.failed, 1);
        Ok(())
    }

    #[test]
    fn rejects_contract_violations() {
        assert!(parse_line(SCHEMA, "warning: not json").is_err());
        assert!(
            parse_line(
                SCHEMA,
                &SUMMARY.replace("kitling.verify/1", "kitling.verify/2")
            )
            .is_err()
        );
        assert!(parse_line(SCHEMA, r#"{"schema":"kitling.verify/1","kind":"other"}"#).is_err());
        assert!(collect(SCHEMA, [RESULT]).is_err(), "missing summary");
        assert!(
            collect(SCHEMA, [SUMMARY, RESULT]).is_err(),
            "line after summary"
        );
    }

    #[test]
    fn the_runner_environment_keeps_only_the_allowlist() {
        let parent = [
            ("PATH", "/usr/bin:/bin"),
            ("TMPDIR", "/var/folders/t/"),
            ("RUST_BACKTRACE", "1"),
            ("HOME", "/Users/someone"),
            ("KITLING_HARNESS_HOME", "/Users/someone/.claude"),
            ("CLAUDE_CONFIG_DIR", "/Users/someone/.claude"),
            ("KITLING_SOCKET", "/tmp/kitling.sock"),
            ("KITLING_VERIFY_SANDBOX", "/elsewhere"),
            ("CARGO_TARGET_DIR", "/elsewhere/target"),
        ]
        .map(|(key, value)| (OsString::from(key), OsString::from(value)));
        let mut built = environment(parent, Path::new("/s/home"), Path::new("/s"), SANDBOX_ENV);
        built.sort();
        let expected: Vec<(OsString, OsString)> = [
            ("HOME", "/s/home"),
            ("KITLING_VERIFY_SANDBOX", "/s"),
            ("PATH", "/usr/bin:/bin"),
            ("RUST_BACKTRACE", "1"),
            ("TMPDIR", "/var/folders/t/"),
        ]
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .into();
        assert_eq!(built, expected);
    }

    #[test]
    fn an_errored_run_keeps_its_results() -> anyhow::Result<()> {
        let errored = SUMMARY.replace(r#""errored":0"#, r#""errored":1"#);
        let lines = [RESULT.to_owned(), errored];
        let output = interpret(SCHEMA, Some(7), &lines)?;
        assert_eq!(output.results.len(), 1);
        assert_eq!(output.summary.errored, 1);

        let crashed = interpret(SCHEMA, Some(7), &["panicked".to_owned()]);
        assert_eq!(
            crashed.as_ref().map_err(exit_code).err().flatten(),
            Some(i32::from(EXIT_RUNTIME))
        );
        let no_summary = interpret(SCHEMA, Some(7), &[RESULT.to_owned()]);
        assert_eq!(
            no_summary.as_ref().map_err(exit_code).err().flatten(),
            Some(i32::from(EXIT_RUNTIME))
        );
        Ok(())
    }

    #[test]
    fn parses_the_scenario_list() -> anyhow::Result<()> {
        let ids = parse_scenario_ids(
            SCHEMA,
            [
                r#"{"schema":"kitling.verify/1","kind":"scenario","id":"resources/empty"}"#,
                "",
                r#"{"schema":"kitling.verify/1","kind":"scenario","id":"settings/general"}"#,
            ],
        )?;
        assert_eq!(ids, ["resources/empty", "settings/general"]);
        assert!(parse_scenario_ids(SCHEMA, [SUMMARY]).is_err());
        assert!(
            parse_scenario_ids(
                SCHEMA,
                [r#"{"schema":"kitling.verify/2","kind":"scenario","id":"resources/empty"}"#]
            )
            .is_err()
        );
        Ok(())
    }
}
