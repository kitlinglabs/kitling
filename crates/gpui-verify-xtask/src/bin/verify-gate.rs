//! `verify-gate`: the Claude Code hooks behind the verify Stop gate.
//!
//! Run from the repository root with the hook's JSON on stdin:
//!
//! ```sh
//! verify-gate <edited|before-bash|after-bash|stop> --watch apps/desktop --watch crates \
//!     --command "cargo xtask verify"
//! ```
//!
//! The recording events never fail the tool call they observe: an error is a warning and exit 0.
//! `stop` exits 0 to allow stopping, 2 to block (reason on stderr), and 1 when it cannot decide.
//! It depends on no app crate, so deciding never compiles the code under review.

use std::io::Read as _;

use clap::{Parser, ValueEnum};
use gpui_verify_xtask::gate::{HookEvent, HookInput};

#[derive(Debug, Parser)]
struct Cli {
    event: Event,
    /// A repository-relative path whose changes need a passing verify run; repeatable.
    #[arg(long = "watch", required = true)]
    watch: Vec<String>,
    /// The verify command named in the block message.
    #[arg(long, default_value = "cargo xtask verify")]
    command: String,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Event {
    Edited,
    BeforeBash,
    AfterBash,
    Stop,
}

impl From<Event> for HookEvent {
    fn from(event: Event) -> Self {
        match event {
            Event::Edited => Self::Edited,
            Event::BeforeBash => Self::BeforeBash,
            Event::AfterBash => Self::AfterBash,
            Event::Stop => Self::Stop,
        }
    }
}

fn main() {
    let cli = Cli::parse();
    let event = HookEvent::from(cli.event);
    let watch: Vec<&str> = cli.watch.iter().map(String::as_str).collect();
    let mut stdin = String::new();
    // An unreadable or unparsable input has no session: a stop is then decided on the tree.
    let input: HookInput = std::io::stdin()
        .read_to_string(&mut stdin)
        .ok()
        .and_then(|_| serde_json::from_str(&stdin).ok())
        .unwrap_or_default();
    let result = std::env::current_dir()
        .map_err(anyhow::Error::from)
        .and_then(|root| gpui_verify_xtask::run_hook(&root, &watch, &cli.command, event, &input));
    let Err(error) = result else {
        return;
    };
    if event != HookEvent::Stop {
        eprintln!("verify-gate: WARNING: could not record {event:?}: {error:#}");
        return;
    }
    eprintln!("{error:#}");
    std::process::exit(gpui_verify_xtask::exit_code(&error).unwrap_or(1));
}
