//! `kitling-bombadil`: Bombadil JSONL v0 external driver and interactive sandboxed agent session
//! CLI for Kitling.
//!
//! Runs completely outside production startup (`apps/desktop/src/main.rs`) and outside
//! `gpui-verify`'s scenario registry, always inside an ephemeral fail-closed sandbox
//! ([`sandbox`]).

mod app;
mod interactive;
mod sandbox;
#[path = "../../verify_app_seeds.rs"]
#[expect(
    clippy::redundant_pub_crate,
    reason = "shared with kitling-desktop, where these items are visible to the whole crate"
)]
mod seeds;

use anyhow::{Context as _, Result};
use app::{KitlingBombadil, LaunchArgs};
use bombadil_gpui::backend::{Backend, ScreenshotMode, SheetDismissal};
use bombadil_gpui::protocol::run_jsonl;
use bombadil_gpui::session::Session;
use clap::{Args, Parser, Subcommand};
use gpui_verify::logs::LogCapture;
use gpui_verify::platform::SandboxedPlatform;
use std::io;
use std::process::ExitCode;
use std::rc::Rc;

#[derive(Debug, Parser)]
#[command(
    name = "kitling-bombadil",
    about = "Sandboxed Bombadil GPUI driver and interactive agent session CLI for Kitling"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Speak Bombadil's JSONL v0 external-driver protocol on stdin/stdout.
    Serve(ServeArgs),
    /// Drive a persistent sandboxed Kitling session interactively (for coding agents).
    Session {
        #[command(subcommand)]
        command: interactive::SessionCommand,
    },
}

#[derive(Debug, Args)]
struct ServeArgs {
    #[command(flatten)]
    launch: LaunchArgs,
    /// Render offscreen Metal screenshots and attach raw PNG blobs to every state message.
    #[arg(long)]
    screenshots: bool,
    /// Seed for GPUI's headless `TestDispatcher`.
    #[arg(long, default_value_t = 0)]
    dispatcher_seed: u64,
    /// Defer headless sheet dismissals to test asynchronous macOS sheet teardown races.
    #[arg(long)]
    defer_sheet_dismissals: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Serve(args) => match run_serve(&args) {
            Ok(code) => code,
            Err(error) => {
                eprintln!("kitling-bombadil serve: {error:#}");
                ExitCode::FAILURE
            }
        },
        Command::Session { command } => match interactive::run(command) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("kitling-bombadil session: {error:#}");
                ExitCode::FAILURE
            }
        },
    }
}

fn run_serve(args: &ServeArgs) -> Result<ExitCode> {
    if let Some(code) =
        sandbox::reexec_in_sandbox(args.launch.seed, args.launch.library_copy.as_deref())?
    {
        return Ok(code);
    }
    let sandbox = sandbox::admit().context("refusing to serve outside a bombadil sandbox")?;

    let logs = LogCapture::install().ok();
    let app = KitlingBombadil::new(args.launch.config(sandbox), logs);
    let backend = if args.screenshots {
        Backend::Offscreen {
            platform: Rc::new(SandboxedPlatform::new(gpui_platform::current_platform(
                false,
            ))),
            screenshots: ScreenshotMode::EveryState,
        }
    } else {
        Backend::Headless {
            dispatcher_seed: args.dispatcher_seed,
            sheet_dismissal: if args.defer_sheet_dismissals {
                SheetDismissal::Deferred
            } else {
                SheetDismissal::Immediate
            },
        }
    };

    let mut session = Session::open(app, backend).context("open Kitling Bombadil session")?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let result = run_jsonl(&mut session, stdin.lock(), stdout.lock());
    session.close();
    result.context("run Bombadil JSONL protocol")?;
    Ok(ExitCode::SUCCESS)
}
