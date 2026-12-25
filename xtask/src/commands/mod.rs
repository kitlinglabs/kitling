pub mod arch;
pub mod catalog;
pub mod fixtures;
pub mod hot_reload;
pub mod macos;
pub mod mutants;
pub mod performance;
pub mod refusals;
pub mod size;
pub mod skills;
pub mod verify;
pub mod verify_library_copy;

use anyhow::Result;
use clap::{Parser, Subcommand};

pub const EXIT_USAGE: u8 = 2;
/// The artifacts cannot be compared.
pub const EXIT_INCOMPATIBLE: u8 = 3;
pub const EXIT_REGRESSION: u8 = 4;
pub const EXIT_TOOL_UNAVAILABLE: u8 = 5;
pub const EXIT_INVALID_ARTIFACT: u8 = 6;
pub const EXIT_RUNTIME: u8 = 7;

#[derive(Debug)]
pub struct CommandFailure {
    pub code: u8,
    pub message: String,
}

impl std::fmt::Display for CommandFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CommandFailure {}

pub fn failure(code: u8, message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(CommandFailure {
        code,
        message: message.into(),
    })
}

pub fn error_code(error: &anyhow::Error) -> i32 {
    error
        .downcast_ref::<CommandFailure>()
        .map(|failure| i32::from(failure.code))
        .or_else(|| gpui_verify_xtask::exit_code(error))
        .unwrap_or(1)
}

/// Kitling repository maintenance tasks.
#[derive(Debug, Parser)]
#[command(name = "cargo xtask", bin_name = "cargo xtask")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Check that dependencies point inward.
    Arch(arch::Options),
    /// Sign the Kitling catalog with a private key kept outside the repository.
    Catalog {
        #[command(subcommand)]
        command: catalog::Command,
    },
    /// Regenerate the desktop Library fixture from its checked-in text sources.
    Fixtures,
    /// Run the desktop app on a throwaway Library and patch edited view code into it.
    HotReload(hot_reload::Options),
    /// Build, verify, or package the macOS app bundle.
    Macos {
        #[command(subcommand)]
        command: macos::Command,
    },
    /// Mutation testing for one package (cargo-mutants, in place, under nextest); never a gate.
    Mutants(mutants::Options),
    /// Fixture-only performance evidence.
    Perf {
        #[command(subcommand)]
        command: performance::Command,
    },
    /// Executable and macOS bundle size reports.
    Size {
        #[command(subcommand)]
        command: size::Command,
    },
    /// Check that tests match the error a refusal returns, not any error.
    Refusals,
    /// Check that the agent skills in `.claude/skills` still match the repository.
    Skills,
    /// Verify desktop changes: gates, sandboxed scenarios, and screenshots.
    Verify(verify::VerifyArgs),
    /// Check `target/verify/last-pass` against the tree (`--check`) or decide a Stop (`--gate`).
    #[command(hide = true)]
    VerifyStamp(gpui_verify_xtask::StampOptions),
}

pub fn run(command: Command) -> Result<()> {
    match command {
        Command::Arch(options) => arch::run(&options),
        Command::Catalog { command } => catalog::run(command),
        Command::Fixtures => fixtures::run(),
        Command::HotReload(options) => hot_reload::run(&options),
        Command::Macos { command } => macos::run(command),
        Command::Mutants(options) => mutants::run(&options),
        Command::Perf { command } => performance::run(command),
        Command::Refusals => refusals::run(),
        Command::Size { command } => size::run(command),
        Command::Skills => skills::run(),
        Command::Verify(args) => verify::run(&args),
        Command::VerifyStamp(options) => verify::check_stamp(&options),
    }
}

pub fn label(value: &str) -> std::result::Result<String, String> {
    if !value.is_empty()
        && value.len() <= 64
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
    {
        Ok(value.to_owned())
    } else {
        Err("expected 1-64 ASCII letters, digits, `-`, `_`, or `.`".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::{Cli, Command, EXIT_USAGE, macos, performance, size};
    use clap::{CommandFactory, Parser};

    #[test]
    fn the_cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_the_documented_tasks() -> anyhow::Result<()> {
        assert!(matches!(
            Cli::try_parse_from(["xtask", "macos", "package"])?.command,
            Command::Macos {
                command: macos::Command::Package
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["xtask", "fixtures"])?.command,
            Command::Fixtures
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "xtask",
                "perf",
                "run",
                "--scenario",
                "discovery",
                "--fixture",
                "fixture",
                "--output",
                "result",
            ])?
            .command,
            Command::Perf {
                command: performance::Command::Run(_)
            }
        ));
        assert!(matches!(
            Cli::try_parse_from([
                "xtask",
                "size",
                "evidence",
                "--stage",
                "B1",
                "--scenario",
                "discovery",
                "--cache-state",
                "warm_fs",
                "--size-report",
                "size.json",
                "--output",
                "evidence",
            ])?
            .command,
            Command::Size {
                command: size::Command::Evidence(size::EvidenceOptions {
                    performance_artifact: None,
                    ..
                })
            }
        ));
        Ok(())
    }

    #[test]
    fn usage_errors_exit_2() {
        for arguments in [
            &["xtask", "linux", "bundle"][..],
            &["xtask", "macos", "bundle", "extra"],
            &["xtask", "fixtures", "extra"],
            &["xtask", "perf", "run", "--scenario", "discovery"],
            &["xtask", "perf", "recommend", "--scenario", "../escape"],
            &["xtask", "perf", "baseline", "promote", "--artifact", "a"],
            &["xtask", "size", "report", "--binary", "b", "--package", "p"],
            &[
                "xtask",
                "perf",
                "run",
                "--scenario",
                "discovery",
                "--fixture",
                "f",
                "--output",
                "o",
                "--cache-sttae",
                "cold",
            ],
        ] {
            let error = Cli::try_parse_from(arguments)
                .err()
                .map(|error| error.exit_code());
            assert_eq!(error, Some(i32::from(EXIT_USAGE)), "{arguments:?}");
        }
    }
}
