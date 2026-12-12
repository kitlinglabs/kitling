//! `kitling-bombadil`: Bombadil JSONL v0 external driver and interactive sandboxed agent session
//! CLI for Kitling.
//!
//! Runs completely outside production startup (`apps/desktop/src/main.rs`) and outside
//! `gpui-verify`'s scenario registry, always inside an ephemeral fail-closed `TempDir` sandbox.

mod app;
mod interactive;
mod sandbox;

use anyhow::{Context as _, Result};
use app::{KitlingBombadil, LaunchConfig, RouteChoice, ThemeChoice, WidthChoice};
use bombadil_gpui::backend::{Backend, ScreenshotMode, SheetDismissal};
use bombadil_gpui::protocol::run_jsonl;
use bombadil_gpui::session::Session;
use clap::{Args, Parser, Subcommand};
use gpui_verify::logs::LogCapture;
use gpui_verify::platform::SandboxedPlatform;
use sandbox::{BaseSeed, ensure_reexec_sandbox, prepare_sandbox};
use std::io;
use std::path::PathBuf;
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
    #[arg(long, value_enum, default_value_t = BaseSeed::Library)]
    seed: BaseSeed,
    #[arg(long)]
    library_copy: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = RouteChoice::Resources)]
    route: RouteChoice,
    #[arg(long, value_enum, default_value_t = ThemeChoice::Light)]
    theme: ThemeChoice,
    #[arg(long, value_enum, default_value_t = WidthChoice::Regular)]
    width: WidthChoice,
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
    if let Some(code) = ensure_reexec_sandbox()? {
        return Ok(code);
    }

    let logs = LogCapture::install().ok();
    let sandbox = prepare_sandbox(args.seed, args.library_copy.as_deref())?;
    let config = LaunchConfig {
        sandbox,
        seed: args.seed,
        route: args.route,
        theme: args.theme,
        width: args.width,
    };
    let app = KitlingBombadil::new(config, logs);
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
