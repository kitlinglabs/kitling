//! Fixture-only performance commands.
//!
//! A performance run never opens a Kitling Library database. It owns a generated fixture root
//! and records enough provenance to make a result useful without leaking the root path or file
//! contents.

mod artifact;
mod baseline;
mod discovery;
mod fixture;
mod native;
mod preflight;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Subcommand};

use self::{
    artifact::{diagnose, explain},
    baseline::{promote_baseline, verify},
    discovery::run_discovery,
    fixture::{load_manifest, run_fixture, validate_fixture_from_summary, validate_manifest},
    native::run_native_startup,
};
use super::{EXIT_USAGE, failure, label};
use crate::support::{
    fs::repo_root,
    provenance::{CACHE_STATES, validate_cache_state},
};

const SCHEMA_VERSION: u32 = 1;
const MAX_NATIVE_DURATION_MS: u64 = 120_000;
/// Checked-in fixture manifests, relative to the repository root.
const MANIFEST_DIRECTORY: &str = "xtask/performance/manifests";

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// List the scenarios.
    List,
    /// Recommend a checked-in fixture manifest, cache states, and tools for a scenario.
    Recommend {
        #[arg(long, value_parser = label)]
        scenario: String,
        /// Print JSON instead of a summary.
        #[arg(long)]
        json: bool,
    },
    /// Create, validate, or mutate a generated fixture.
    Fixture {
        #[command(subcommand)]
        command: FixtureCommand,
    },
    /// Run a scenario against a validated fixture and write result.json.
    Run(RunOptions),
    /// Compare an artifact with a baseline.
    Verify(VerifyOptions),
    /// Summarize what an artifact shows and what to check next.
    Diagnose {
        #[arg(long)]
        artifact: PathBuf,
    },
    /// Print a validated artifact.
    Explain {
        #[arg(long)]
        artifact: PathBuf,
    },
    /// Manage baselines.
    Baseline {
        #[command(subcommand)]
        command: BaselineCommand,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum FixtureCommand {
    /// Generate a fixture from a manifest into a new or empty directory.
    Create {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Check a fixture against its manifest.
    Validate {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        root: PathBuf,
    },
    /// Deterministically change one fixture file for an incremental run.
    Mutate {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        path: PathBuf,
        #[arg(long, value_parser = label)]
        mutation_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum BaselineCommand {
    /// Copy a successful artifact into baselines/<name>.json beside it.
    Promote {
        #[arg(long)]
        artifact: PathBuf,
        #[arg(long, value_parser = label)]
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct RunOptions {
    #[arg(long, value_parser = label)]
    pub scenario: String,
    #[arg(long)]
    pub fixture: PathBuf,
    #[arg(long)]
    pub output: PathBuf,
    /// `cold`, `warm_fs`, `warm_app`, or `incremental`.
    #[arg(long, default_value = "warm_fs")]
    pub cache_state: String,
    /// The app or executable native-startup profiles.
    #[arg(long)]
    pub app: Option<PathBuf>,
    /// The native-startup recording bound.
    #[arg(long, default_value_t = 10_000)]
    pub duration_ms: u64,
    /// Print the artifact instead of its file name.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct VerifyOptions {
    #[arg(long)]
    pub artifact: PathBuf,
    #[arg(long)]
    pub baseline: PathBuf,
    #[arg(long)]
    pub json: bool,
}

pub fn run(command: Command) -> Result<()> {
    match command {
        Command::List => {
            list();
            Ok(())
        }
        Command::Recommend { scenario, json } => recommend(&scenario, json),
        Command::Fixture { command } => run_fixture(command),
        Command::Run(options) => run_scenario(&options),
        Command::Verify(options) => verify(&options),
        Command::Diagnose { artifact } => diagnose(&artifact),
        Command::Explain { artifact } => explain(&artifact),
        Command::Baseline {
            command: BaselineCommand::Promote { artifact, name },
        } => promote_baseline(&artifact, &name),
    }
}

fn list() {
    println!("schema_version: {SCHEMA_VERSION}");
    println!(
        "discovery\tnative harness traversal\tsmall/medium/large/fanout\t30 samples\tfilesystem only"
    );
    println!(
        "first-observation\tunprimed native harness traversal\tsmall/medium/large/fanout\t30 samples\tfirst sample included"
    );
    println!(
        "source-recheck\tone known bundle invalidation\tsmall/medium/large/fanout\t30 samples\tprimed observations"
    );
    println!(
        "native-startup\tmacOS trace wrapper\tcontrolled fixture + explicit app\tbounded duration\txctrace"
    );
}

fn recommend(scenario: &str, json: bool) -> Result<()> {
    let (manifest_name, required_tools) = match scenario {
        "discovery" | "first-observation" | "source-recheck" => ("small", &["cargo"][..]),
        "native-startup" => ("medium", &["xcrun", "xctrace"][..]),
        _ => return Err(failure(EXIT_USAGE, "unknown scenario")),
    };
    let manifest_file = format!("{MANIFEST_DIRECTORY}/{manifest_name}.json");
    let manifest = load_manifest(&repo_root()?.join(&manifest_file))?;
    validate_manifest(&manifest)?;
    if json {
        let recommendation = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "scenario": scenario,
            "manifest_file": manifest_file,
            "fixture": manifest,
            "cache_states": CACHE_STATES,
            "required_tools": required_tools,
        });
        println!("{}", serde_json::to_string_pretty(&recommendation)?);
    } else {
        println!("scenario: {scenario}");
        println!("manifest: {manifest_file}");
        println!("cache states: {}", CACHE_STATES.join(", "));
        println!("required tools: {}", required_tools.join(", "));
    }
    Ok(())
}

fn run_scenario(options: &RunOptions) -> Result<()> {
    validate_cache_state(&options.cache_state)?;
    if options.scenario == "native-startup"
        && (options.duration_ms == 0 || options.duration_ms > MAX_NATIVE_DURATION_MS)
    {
        return Err(failure(
            EXIT_USAGE,
            "native profiling duration is outside the bounded range",
        ));
    }
    let validation = validate_fixture_from_summary(&options.fixture)?;
    match options.scenario.as_str() {
        "discovery" | "first-observation" | "source-recheck" => run_discovery(options, &validation),
        "native-startup" => run_native_startup(options, &validation),
        _ => Err(failure(EXIT_USAGE, "unknown scenario")),
    }
}
