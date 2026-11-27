//! The runner's stdout: JSON Lines, each naming the app's schema
//! ([`crate::app::RunnerIdentity::schema`]).

use serde::Serialize;

/// Exit code for a bad command line or a refused sandbox.
pub const EXIT_USAGE: i32 = 2;
/// Exit code when any scenario failed.
pub const EXIT_REGRESSION: i32 = 4;
/// Exit code when any scenario could not run, or the runner itself could not.
pub const EXIT_RUNTIME: i32 = 7;

/// How a scenario × theme × width ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pass,
    /// An expectation, rule, or settle failed.
    Fail,
    /// The scenario could not run.
    Error,
}

/// One unmet expectation or rule.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Failure {
    pub expectation: String,
    pub actual: String,
}

/// A captured screenshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Shot {
    pub path: String,
    pub width: u32,
    pub height: u32,
}

/// One scenario × theme × width.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ResultLine {
    pub schema: &'static str,
    pub kind: &'static str,
    pub scenario: String,
    pub theme: &'static str,
    pub width: &'static str,
    pub status: Status,
    pub settled: bool,
    pub failures: Vec<Failure>,
    pub a11y_summary: Vec<String>,
    pub shot: Option<Shot>,
    pub logs: Vec<String>,
}

/// The run's last line.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct Summary {
    pub passed: usize,
    pub failed: usize,
    pub errored: usize,
}

impl Summary {
    /// Counts `status`.
    pub const fn record(&mut self, status: Status) {
        match status {
            Status::Pass => self.passed += 1,
            Status::Fail => self.failed += 1,
            Status::Error => self.errored += 1,
        }
    }

    /// The exit code: 7 when any scenario could not run, else 4 when any failed, else 0.
    #[must_use]
    pub const fn exit_code(&self) -> i32 {
        if self.errored > 0 {
            EXIT_RUNTIME
        } else if self.failed > 0 {
            EXIT_REGRESSION
        } else {
            0
        }
    }
}

#[derive(Serialize)]
struct SummaryLine<'a> {
    schema: &'static str,
    kind: &'static str,
    passed: usize,
    failed: usize,
    errored: usize,
    fingerprint: &'a str,
}

#[derive(Serialize)]
struct ScenarioLine<'a> {
    schema: &'static str,
    kind: &'static str,
    id: &'a str,
}

/// The `result` line's JSON.
#[must_use]
pub fn result_line(line: &ResultLine) -> String {
    to_line(line)
}

/// The `summary` line's JSON.
#[must_use]
pub fn summary_line(schema: &'static str, summary: &Summary, fingerprint: &str) -> String {
    to_line(&SummaryLine {
        schema,
        kind: "summary",
        passed: summary.passed,
        failed: summary.failed,
        errored: summary.errored,
        fingerprint,
    })
}

/// A `--list` line's JSON.
#[must_use]
pub fn scenario_line(schema: &'static str, id: &str) -> String {
    to_line(&ScenarioLine {
        schema,
        kind: "scenario",
        id,
    })
}

fn to_line(value: &impl Serialize) -> String {
    // These types hold only strings, numbers, and enums, which always serialize.
    serde_json::to_string(value)
        .unwrap_or_else(|error| format!(r#"{{"kind":"error","error":{:?}}}"#, error.to_string()))
}

/// Builds a result line for `scenario` with the schema and kind filled in.
#[must_use]
pub fn result(
    schema: &'static str,
    scenario: &str,
    theme: &'static str,
    width: &'static str,
) -> ResultLine {
    ResultLine {
        schema,
        kind: "result",
        scenario: scenario.to_owned(),
        theme,
        width,
        status: Status::Error,
        settled: false,
        failures: Vec::new(),
        a11y_summary: Vec::new(),
        shot: None,
        logs: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SCHEMA: &str = "app.verify/1";

    #[test]
    fn a_result_line_has_the_contract_shape() -> Result<(), serde_json::Error> {
        let mut line = result(SCHEMA, "resources/empty", "dark", "compact");
        line.status = Status::Fail;
        line.settled = true;
        line.failures.push(Failure {
            expectation: "present(button \"Add\")".into(),
            actual: "absent".into(),
        });
        line.a11y_summary
            .push("button \"Add skill\" focused".into());
        line.shot = Some(Shot {
            path: "/s/out/resources-empty.dark.compact.png".into(),
            width: 720,
            height: 800,
        });
        line.logs.push("WARN app: slow".into());
        let value: serde_json::Value = serde_json::from_str(&result_line(&line))?;
        assert_eq!(
            value,
            json!({
                "schema": "app.verify/1", "kind": "result", "scenario": "resources/empty",
                "theme": "dark", "width": "compact", "status": "fail", "settled": true,
                "failures": [{"expectation": "present(button \"Add\")", "actual": "absent"}],
                "a11y_summary": ["button \"Add skill\" focused"],
                "shot": {"path": "/s/out/resources-empty.dark.compact.png", "width": 720, "height": 800},
                "logs": ["WARN app: slow"]
            })
        );
        // Without shots, `shot` is present and null.
        line.shot = None;
        let value: serde_json::Value = serde_json::from_str(&result_line(&line))?;
        assert_eq!(value["shot"], serde_json::Value::Null);
        Ok(())
    }

    #[test]
    fn summary_and_list_lines_have_the_contract_shape() -> Result<(), serde_json::Error> {
        let mut summary = Summary::default();
        for status in [Status::Pass, Status::Pass, Status::Fail] {
            summary.record(status);
        }
        let value: serde_json::Value =
            serde_json::from_str(&summary_line(SCHEMA, &summary, "macos-15.5/apple-m3/2x"))?;
        assert_eq!(
            value,
            json!({"schema": "app.verify/1", "kind": "summary", "passed": 2, "failed": 1,
                   "errored": 0, "fingerprint": "macos-15.5/apple-m3/2x"})
        );
        let value: serde_json::Value =
            serde_json::from_str(&scenario_line(SCHEMA, "settings/general"))?;
        assert_eq!(
            value,
            json!({"schema": "app.verify/1", "kind": "scenario", "id": "settings/general"})
        );
        Ok(())
    }

    #[test]
    fn errors_outrank_failures_in_the_exit_code() {
        let mut summary = Summary::default();
        summary.record(Status::Pass);
        assert_eq!(summary.exit_code(), 0);
        summary.record(Status::Fail);
        assert_eq!(summary.exit_code(), 4);
        summary.record(Status::Error);
        assert_eq!(summary.exit_code(), 7);
    }
}
