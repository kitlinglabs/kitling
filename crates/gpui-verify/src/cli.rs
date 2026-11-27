//! The runner's command line (`<app> verify …`), parsed by hand into typed options.

use crate::scenario::{Appearance, WidthClass};
use std::ffi::OsString;
use std::path::PathBuf;

/// Why the command line could not be parsed. Every one exits with the usage code.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum UsageError {
    #[error("{0} requires a value")]
    MissingValue(&'static str),
    #[error("{0} is required")]
    MissingFlag(&'static str),
    #[error("{0} was given more than once")]
    Repeated(&'static str),
    #[error("unknown argument {0:?}")]
    Unknown(String),
    #[error("an argument is not valid UTF-8")]
    NotUtf8,
    #[error("unknown theme {0:?}; expected light or dark")]
    Theme(String),
    #[error("unknown width {0:?}; expected compact or regular")]
    Width(String),
    #[error("{0} needs at least one value")]
    EmptyList(&'static str),
    #[error("--adhoc cannot be combined with --scenario")]
    AdhocWithScenario,
}

/// What the runner was asked to do.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    /// Print each selected scenario's id and exit; touches no window and no sandbox.
    List(Selection),
    /// Run the selection in the sandbox.
    Run(RunOptions),
}

/// Which scenarios run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Selection {
    /// Registry scenarios matching any glob; all of them when there are none.
    Registry(Vec<String>),
    /// One scenario read from a JSON file.
    AdHoc(PathBuf),
}

/// Whether frames are captured to PNG.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Shots {
    Capture,
    Skip,
}

/// The sandbox paths as given; the sandbox guard resolves and checks them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxPaths {
    pub sandbox: PathBuf,
    pub data_dir: PathBuf,
    pub out: PathBuf,
}

/// A full run's options.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunOptions {
    pub paths: SandboxPaths,
    pub selection: Selection,
    pub themes: Vec<Appearance>,
    pub widths: Vec<WidthClass>,
    pub shots: Shots,
}

const SANDBOX: &str = "--sandbox";
const DATA_DIR: &str = "--data-dir";
const OUT: &str = "--out";
const SCENARIO: &str = "--scenario";
const ADHOC: &str = "--adhoc";
const THEMES: &str = "--themes";
const WIDTHS: &str = "--widths";
const NO_SHOTS: &str = "--no-shots";
const LIST: &str = "--list";

/// Parses the arguments after `verify`. Values are given as `--flag value` or `--flag=value`.
///
/// # Errors
///
/// Returns [`UsageError`] for an unknown, repeated, or incomplete argument.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Command, UsageError> {
    let mut sandbox = None;
    let mut data_dir = None;
    let mut out = None;
    let mut globs = Vec::new();
    let mut adhoc = None;
    let mut themes = None;
    let mut widths = None;
    let mut shots = Shots::Capture;
    let mut list = false;

    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        let argument = argument.into_string().map_err(|_| UsageError::NotUtf8)?;
        let (flag, inline) = match argument.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => {
                (flag.to_owned(), Some(value.to_owned()))
            }
            _ => (argument, None),
        };
        let mut value = |name: &'static str| -> Result<String, UsageError> {
            let value = match inline.clone() {
                Some(value) => value,
                None => args
                    .next()
                    .ok_or(UsageError::MissingValue(name))?
                    .into_string()
                    .map_err(|_| UsageError::NotUtf8)?,
            };
            if value.is_empty() {
                return Err(UsageError::MissingValue(name));
            }
            Ok(value)
        };
        match flag.as_str() {
            SANDBOX => set_once(&mut sandbox, SANDBOX, PathBuf::from(value(SANDBOX)?))?,
            DATA_DIR => set_once(&mut data_dir, DATA_DIR, PathBuf::from(value(DATA_DIR)?))?,
            OUT => set_once(&mut out, OUT, PathBuf::from(value(OUT)?))?,
            SCENARIO => globs.push(value(SCENARIO)?),
            ADHOC => set_once(&mut adhoc, ADHOC, PathBuf::from(value(ADHOC)?))?,
            THEMES => set_once(
                &mut themes,
                THEMES,
                parse_list(
                    &value(THEMES)?,
                    THEMES,
                    Appearance::parse,
                    UsageError::Theme,
                )?,
            )?,
            WIDTHS => set_once(
                &mut widths,
                WIDTHS,
                parse_list(
                    &value(WIDTHS)?,
                    WIDTHS,
                    WidthClass::parse,
                    UsageError::Width,
                )?,
            )?,
            NO_SHOTS if inline.is_none() => shots = Shots::Skip,
            LIST if inline.is_none() => list = true,
            _ => return Err(UsageError::Unknown(flag)),
        }
    }

    let selection = match adhoc {
        Some(_) if !globs.is_empty() => return Err(UsageError::AdhocWithScenario),
        Some(path) => Selection::AdHoc(path),
        None => Selection::Registry(globs),
    };
    if list {
        return Ok(Command::List(selection));
    }
    Ok(Command::Run(RunOptions {
        paths: SandboxPaths {
            sandbox: sandbox.ok_or(UsageError::MissingFlag(SANDBOX))?,
            data_dir: data_dir.ok_or(UsageError::MissingFlag(DATA_DIR))?,
            out: out.ok_or(UsageError::MissingFlag(OUT))?,
        },
        selection,
        themes: themes.unwrap_or_else(|| Appearance::ALL.to_vec()),
        widths: widths.unwrap_or_else(|| WidthClass::ALL.to_vec()),
        shots,
    }))
}

fn set_once<T>(slot: &mut Option<T>, flag: &'static str, value: T) -> Result<(), UsageError> {
    if slot.replace(value).is_some() {
        return Err(UsageError::Repeated(flag));
    }
    Ok(())
}

/// Parses a comma-separated list, keeping the first occurrence of each value.
fn parse_list<T: PartialEq>(
    value: &str,
    flag: &'static str,
    parse: impl Fn(&str) -> Option<T>,
    unknown: impl Fn(String) -> UsageError,
) -> Result<Vec<T>, UsageError> {
    let mut items = Vec::new();
    for name in value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let item = parse(name).ok_or_else(|| unknown(name.to_owned()))?;
        if !items.contains(&item) {
            items.push(item);
        }
    }
    if items.is_empty() {
        return Err(UsageError::EmptyList(flag));
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<OsString> {
        line.split_whitespace().map(OsString::from).collect()
    }

    const REQUIRED: &str = "--sandbox /s --data-dir /s/library --out /s/out";

    #[test]
    fn a_minimal_run_defaults_to_every_scenario_theme_and_width_with_shots() {
        assert_eq!(
            parse(args(REQUIRED)),
            Ok(Command::Run(RunOptions {
                paths: SandboxPaths {
                    sandbox: "/s".into(),
                    data_dir: "/s/library".into(),
                    out: "/s/out".into(),
                },
                selection: Selection::Registry(Vec::new()),
                themes: vec![Appearance::Light, Appearance::Dark],
                widths: vec![WidthClass::Compact, WidthClass::Regular],
                shots: Shots::Capture,
            }))
        );
    }

    #[test]
    fn every_option_is_read_in_either_spelling() {
        let Ok(Command::Run(options)) = parse(args(&format!(
            "{REQUIRED} --scenario resources/* --scenario=settings/general \
             --themes=dark --widths regular,compact,regular --no-shots"
        ))) else {
            panic!("the options parse");
        };
        assert_eq!(
            options.selection,
            Selection::Registry(vec!["resources/*".into(), "settings/general".into()])
        );
        assert_eq!(options.themes, [Appearance::Dark]);
        assert_eq!(options.widths, [WidthClass::Regular, WidthClass::Compact]);
        assert_eq!(options.shots, Shots::Skip);
    }

    #[test]
    fn listing_needs_no_sandbox_and_keeps_the_selection() {
        assert_eq!(
            parse(args("--list --scenario settings/*")),
            Ok(Command::List(Selection::Registry(vec![
                "settings/*".into()
            ])))
        );
        assert_eq!(
            parse(args("--adhoc /s/a.json --list")),
            Ok(Command::List(Selection::AdHoc("/s/a.json".into())))
        );
    }

    #[test]
    fn malformed_command_lines_are_usage_errors() {
        let cases = [
            ("--sandbox /s --data-dir /s/l", UsageError::MissingFlag(OUT)),
            ("--sandbox", UsageError::MissingValue(SANDBOX)),
            (
                "--sandbox= --data-dir /d --out /o",
                UsageError::MissingValue(SANDBOX),
            ),
            ("--sandbox /a --sandbox /b", UsageError::Repeated(SANDBOX)),
            ("--themes sepia", UsageError::Theme("sepia".into())),
            ("--widths wide", UsageError::Width("wide".into())),
            ("--themes ,", UsageError::EmptyList(THEMES)),
            ("--frobnicate", UsageError::Unknown("--frobnicate".into())),
            ("--no-shots=yes", UsageError::Unknown("--no-shots".into())),
            (
                "--adhoc /a.json --scenario x/*",
                UsageError::AdhocWithScenario,
            ),
        ];
        for (line, expected) in cases {
            assert_eq!(parse(args(line)), Err(expected), "{line}");
        }
    }
}
