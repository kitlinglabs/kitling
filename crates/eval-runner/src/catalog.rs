//! A harness's own model catalog: the models it offers, each with the reasoning efforts it takes,
//! read from the harness itself without spending tokens (the spec's `[headless] model_catalog`).
//!
//! Claude Code answers its stream-json `initialize` control request with `models`; Codex prints
//! `codex debug models`. Each command runs with the user's own configuration, as the version
//! probe does, in an empty folder so no project's settings load.

use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use domain::eval_suite::EvalEffort;
use harnesses::spec::{HeadlessAuth, ModelCatalogKind};
use harnesses::trial::{Env, Next};
use serde_json::Value;

use super::environment::PASSED_THROUGH;
use super::probe::HarnessSetup;
use super::process::{self, Ending, Stdin};

const CATALOG_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    pub description: String,
    /// The efforts it takes, lowest first; empty when it takes none. `None`: the catalog doesn't
    /// say, so the spec's `effort_levels` apply.
    pub efforts: Option<Vec<EvalEffort>>,
    pub default_effort: Option<EvalEffort>,
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("the model list command couldn't run: {0}")]
    Command(#[from] std::io::Error),
    #[error("the model list command didn't answer in time")]
    TimedOut,
    #[error("the model list couldn't be read: {0}")]
    Unreadable(String),
}

/// The models `setup`'s harness offers, in its own order; none when its spec declares no
/// catalog. Runs the catalog command with the app's environment (`env`), so it runs off the UI
/// thread.
pub fn model_catalog(
    setup: &HarnessSetup,
    env: Env<'_>,
) -> Result<Vec<CatalogModel>, CatalogError> {
    let Some(catalog) = &setup.spec.model_catalog else {
        return Ok(Vec::new());
    };
    let folder = tempfile::tempdir()?;
    let mut command = Command::new(&setup.command);
    command
        .args(&catalog.args)
        .current_dir(folder.path())
        .env_clear()
        .envs(
            catalog_variables(&setup.spec.auth)
                .filter_map(|key| env(key).map(|value| (key, value))),
        );
    let stdin = catalog.stdin.as_ref().map(|line| format!("{line}\n"));
    let mut stdout = String::new();
    let finished = process::run(
        &mut command,
        stdin
            .as_ref()
            .map_or(Stdin::Null, |line| Stdin::Once(line.as_bytes())),
        CATALOG_TIMEOUT,
        &AtomicBool::new(false),
        |line| {
            stdout.push_str(line);
            stdout.push('\n');
            // Claude Code waits for more requests until stdin closes; its answer is enough.
            if catalog.kind == ModelCatalogKind::ClaudeInitialize
                && control_response(line).is_some()
            {
                Next::Stop
            } else {
                Next::Continue
            }
        },
    )?;
    let models = parse_catalog(catalog.kind, &stdout);
    if finished.ending == Ending::TimedOut && models.is_err() {
        return Err(CatalogError::TimedOut);
    }
    models
}

fn catalog_variables(auth: &HeadlessAuth) -> impl Iterator<Item = &str> {
    let auth_vars = match auth {
        HeadlessAuth::EnvKey { vars } => vars.as_slice(),
        HeadlessAuth::Inherit {} | HeadlessAuth::LinkFile { .. } => &[],
    };
    ["PATH", "HOME"]
        .into_iter()
        .chain(PASSED_THROUGH)
        .chain(auth_vars.iter().map(String::as_str))
}

pub fn parse_catalog(
    kind: ModelCatalogKind,
    stdout: &str,
) -> Result<Vec<CatalogModel>, CatalogError> {
    match kind {
        ModelCatalogKind::ClaudeInitialize => parse_claude_initialize(stdout),
        ModelCatalogKind::CodexDebugModels => parse_codex_debug_models(stdout),
        ModelCatalogKind::AgyModels => parse_agy_models(stdout),
    }
}

fn control_response(line: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(line).ok()?;
    (value.get("type")?.as_str()? == "control_response").then_some(value)
}

fn parse_claude_initialize(stdout: &str) -> Result<Vec<CatalogModel>, CatalogError> {
    let response = stdout
        .lines()
        .find_map(control_response)
        .ok_or_else(|| CatalogError::Unreadable("Claude Code didn't answer initialize".into()))?;
    let answer = &response["response"];
    if answer["subtype"].as_str() == Some("error") {
        return Err(CatalogError::Unreadable(
            answer["error"]
                .as_str()
                .unwrap_or("initialize failed")
                .to_owned(),
        ));
    }
    let models = answer["response"]["models"]
        .as_array()
        .ok_or_else(|| CatalogError::Unreadable("initialize answered without models".into()))?;
    Ok(models
        .iter()
        .filter_map(|model| {
            let id = model["value"].as_str().filter(|id| !id.is_empty())?;
            (id != "default").then(|| CatalogModel {
                id: id.to_owned(),
                name: name(&model["displayName"], id),
                description: model["description"].as_str().unwrap_or_default().to_owned(),
                efforts: Some(efforts(
                    model["supportedEffortLevels"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                )),
                default_effort: None,
            })
        })
        .collect())
}

fn parse_codex_debug_models(stdout: &str) -> Result<Vec<CatalogModel>, CatalogError> {
    let catalog: Value = serde_json::from_str(stdout)
        .map_err(|error| CatalogError::Unreadable(format!("codex debug models: {error}")))?;
    let models = catalog["models"]
        .as_array()
        .ok_or_else(|| CatalogError::Unreadable("codex debug models has no models".into()))?;
    let mut listed: Vec<(i64, CatalogModel)> = models
        .iter()
        .filter(|model| model["visibility"].as_str() == Some("list"))
        .filter_map(|model| {
            let id = model["slug"].as_str().filter(|id| !id.is_empty())?;
            Some((
                model["priority"].as_i64().unwrap_or(i64::MAX),
                CatalogModel {
                    id: id.to_owned(),
                    name: name(&model["display_name"], id),
                    description: model["description"].as_str().unwrap_or_default().to_owned(),
                    efforts: Some(efforts(
                        model["supported_reasoning_levels"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|level| level["effort"].as_str()),
                    )),
                    default_effort: model["default_reasoning_level"]
                        .as_str()
                        .and_then(|word| EvalEffort::new(word).ok()),
                },
            ))
        })
        .collect();
    listed.sort_by_key(|(priority, _)| *priority);
    Ok(listed.into_iter().map(|(_, model)| model).collect())
}

fn parse_agy_models(stdout: &str) -> Result<Vec<CatalogModel>, CatalogError> {
    let models: Vec<CatalogModel> = stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (id, display_name) = trimmed.split_once('\t')?;
            let id = id.trim();
            if id.is_empty() {
                return None;
            }
            let display_name = display_name.trim();
            Some(CatalogModel {
                id: id.to_owned(),
                name: if display_name.is_empty() {
                    id.to_owned()
                } else {
                    display_name.to_owned()
                },
                description: String::new(),
                efforts: Some(Vec::new()),
                default_effort: None,
            })
        })
        .collect();
    if models.is_empty() {
        return Err(CatalogError::Unreadable(
            "agy models printed no models".into(),
        ));
    }
    Ok(models)
}

fn name(value: &Value, id: &str) -> String {
    value
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(id)
        .to_owned()
}

fn efforts<'a>(words: impl Iterator<Item = &'a str>) -> Vec<EvalEffort> {
    words
        .filter_map(|word| EvalEffort::new(word).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn efforts(words: &[&str]) -> Vec<EvalEffort> {
        words
            .iter()
            .map(|word| {
                EvalEffort::new(*word).unwrap_or_else(|_| panic!("{word} is an effort word"))
            })
            .collect()
    }

    #[test]
    fn claude_code_lists_its_models_but_default_in_order() -> Result<(), CatalogError> {
        let models = parse_catalog(
            ModelCatalogKind::ClaudeInitialize,
            include_str!("catalog/claude-initialize.jsonl"),
        )?;
        let all = Some(efforts(&["low", "medium", "high", "xhigh", "max"]));
        assert_eq!(
            models,
            [
                CatalogModel {
                    id: "opus".to_owned(),
                    name: "Opus 5.5".to_owned(),
                    description: "For complex work and everyday tasks".to_owned(),
                    efforts: all.clone(),
                    default_effort: None,
                },
                CatalogModel {
                    id: "sonnet".to_owned(),
                    name: "Sonnet 5.5".to_owned(),
                    description: "Most efficient for simpler tasks".to_owned(),
                    efforts: all,
                    default_effort: None,
                },
                CatalogModel {
                    id: "claude-haiku-4-5-20251001".to_owned(),
                    name: "Haiku 4.5".to_owned(),
                    description: "Fastest for quick answers".to_owned(),
                    efforts: Some(Vec::new()),
                    default_effort: None,
                },
                CatalogModel {
                    id: "claude-opus-4-6".to_owned(),
                    name: "Opus 4.6".to_owned(),
                    description: "Best for everyday, complex tasks".to_owned(),
                    efforts: Some(efforts(&["low", "medium", "high", "max"])),
                    default_effort: None,
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn a_claude_answer_without_models_or_with_odd_efforts_reads_as_it_can() {
        assert!(matches!(
            parse_catalog(
                ModelCatalogKind::ClaudeInitialize,
                r#"{"type":"system","subtype":"init"}"#
            ),
            Err(CatalogError::Unreadable(_))
        ));
        let Ok(models) = parse_catalog(
            ModelCatalogKind::ClaudeInitialize,
            concat!(
                r#"{"type":"system"}"#,
                "\n",
                r#"{"type":"control_response","response":{"subtype":"success","response":{"models":[{"value":"x","supportedEffortLevels":["High","low",""]},{"displayName":"no id"}]}}}"#,
            ),
        ) else {
            panic!("a catalog");
        };
        assert_eq!(
            models,
            [CatalogModel {
                id: "x".to_owned(),
                name: "x".to_owned(),
                description: String::new(),
                efforts: Some(efforts(&["low"])),
                default_effort: None,
            }]
        );
    }

    #[test]
    fn codex_lists_its_listed_models_by_priority() -> Result<(), CatalogError> {
        let models = parse_catalog(
            ModelCatalogKind::CodexDebugModels,
            include_str!("catalog/codex-debug-models.json"),
        )?;
        assert_eq!(
            models
                .iter()
                .map(|model| (model.id.as_str(), model.name.as_str()))
                .collect::<Vec<_>>(),
            [
                ("gpt-5.6-sol", "GPT-5.6-Sol"),
                ("gpt-5.6-luna", "GPT-5.6-Luna"),
                ("gpt-5.5", "GPT-5.5"),
            ]
        );
        assert_eq!(
            models[0],
            CatalogModel {
                id: "gpt-5.6-sol".to_owned(),
                name: "GPT-5.6-Sol".to_owned(),
                description: "Latest frontier agentic coding model.".to_owned(),
                efforts: Some(efforts(&["low", "medium", "high", "xhigh", "max", "ultra"])),
                default_effort: efforts(&["low"]).pop(),
            }
        );
        assert_eq!(
            models[2].efforts,
            Some(efforts(&["low", "medium", "high", "xhigh"]))
        );
        assert_eq!(
            models[2].default_effort.as_ref().map(EvalEffort::as_str),
            Some("medium")
        );
        assert!(matches!(
            parse_catalog(ModelCatalogKind::CodexDebugModels, "not json"),
            Err(CatalogError::Unreadable(_))
        ));
        Ok(())
    }

    #[test]
    fn agy_lists_tab_separated_models_in_order() -> Result<(), CatalogError> {
        let stdout = "gemini-4-neon-high\tGemini 4 Neon (High)\n\
                      gemini-4-neon-low\tGemini 4 Neon (Low)\n\
                      claude-sonnet-5-5-medium\tClaude Sonnet 5.5 (Medium)\n";
        let models = parse_catalog(ModelCatalogKind::AgyModels, stdout)?;
        assert_eq!(models.len(), 3);
        assert_eq!(
            models[0],
            CatalogModel {
                id: "gemini-4-neon-high".to_owned(),
                name: "Gemini 4 Neon (High)".to_owned(),
                description: String::new(),
                efforts: Some(Vec::new()),
                default_effort: None,
            }
        );
        assert_eq!(models[2].id, "claude-sonnet-5-5-medium");
        assert!(matches!(
            parse_catalog(ModelCatalogKind::AgyModels, "not tab separated\n"),
            Err(CatalogError::Unreadable(_))
        ));
        Ok(())
    }

    fn stand_in(
        folder: &std::path::Path,
        harness: domain::harness::HarnessId,
        name: &str,
        body: &str,
    ) -> std::io::Result<HarnessSetup> {
        use std::os::unix::fs::PermissionsExt as _;
        let path = folder.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(HarnessSetup {
            harness,
            spec: harnesses::spec::spec(harness)
                .headless
                .as_ref()
                .unwrap_or_else(|| panic!("a headless spec")),
            command: path,
            version: "1.0.0".to_owned(),
            user_configuration: None,
        })
    }

    #[test]
    fn each_catalog_command_is_run_with_its_arguments_and_stdin()
    -> Result<(), Box<dyn std::error::Error>> {
        let bin = tempfile::tempdir()?;
        let env = |name: &str| -> Option<std::ffi::OsString> {
            (name == "PATH").then(|| "/usr/bin:/bin".into())
        };
        // Claude Code answers the request it reads, then waits for stdin to close.
        let claude = stand_in(
            bin.path(),
            domain::harness::HarnessId::ClaudeCode,
            "claude",
            r#"read -r request
case "$request" in *'"subtype":"initialize"'*) ;; *) exit 1 ;; esac
echo '{"type":"control_response","response":{"subtype":"success","response":{"models":[{"value":"opus","displayName":"Opus 5.5"}]}}}'
cat >/dev/null"#,
        )?;
        assert_eq!(
            model_catalog(&claude, &env)?
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["opus"]
        );
        let codex = stand_in(
            bin.path(),
            domain::harness::HarnessId::Codex,
            "codex",
            r#"[ "$1 $2" = "debug models" ] || exit 1
echo '{"models":[{"slug":"gpt-5.6-luna","visibility":"list","priority":3}]}'"#,
        )?;
        assert_eq!(
            model_catalog(&codex, &env)?
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["gpt-5.6-luna"]
        );
        let pi = stand_in(bin.path(), domain::harness::HarnessId::Pi, "pi", "exit 1")?;
        assert_eq!(model_catalog(&pi, &env)?, []);
        Ok(())
    }
}
