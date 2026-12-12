//! Interactive Unix-socket session daemon & client so coding agents can drive a live sandboxed
//! Kitling session step by step (`start`, `snapshot`, `click`, `hover`, `type`, `key`, `scroll`,
//! `resize`, `theme`, `route`, `fault`, `clear-faults`, `clock`, `screenshot [--grid]`, `stop`).

use crate::app::{
    KitlingAction, KitlingBombadil, LaunchConfig, RouteChoice, ThemeChoice, WidthChoice,
    capture_contact_sheet,
};
use crate::sandbox::{BaseSeed, apply_sandbox_env, prepare_sandbox};
use anyhow::{Context as _, Result, bail};
use bombadil_gpui::action::{Action, ClickKind, StepMode, TargetQuery};
use bombadil_gpui::backend::{Backend, ScreenshotMode};
use bombadil_gpui::screenshot::encode_png;
use bombadil_gpui::session::Session;
use clap::{Args, Subcommand};
use desktop_app::verify_faults::{FaultAnswer, ReadFault, ReadName};
use gpui_verify::logs::LogCapture;
use gpui_verify::platform::SandboxedPlatform;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Debug, Subcommand)]
pub enum SessionCommand {
    /// Launch a background sandboxed interactive Kitling session.
    Start(StartArgs),
    /// Print the current UI observation (elements, texts, logs, rule violations).
    Snapshot(SessionRef),
    /// Click a control by id/role/label or exact coordinates.
    Click(ClickArgs),
    /// Move the pointer over a control or point without clicking.
    Hover(HoverArgs),
    /// Type text into the currently focused control.
    Type(TypeArgs),
    /// Press one or more space-separated GPUI keystrokes (`"cmd-k"`, `"tab"`, `"escape"`).
    Key(KeyArgs),
    /// Scroll at `(x, y)` by `(dx, dy)` logical pixels.
    Scroll(ScrollArgs),
    /// Resize the root window (`compact`, `regular`, or explicit `--width`/`--height`).
    Resize(ResizeArgs),
    /// Switch Light/Dark theme live.
    Theme(ThemeArgs),
    /// Navigate directly to a route.
    Route(RouteArgs),
    /// Inject a Library read/mutation fault.
    Fault(FaultArgs),
    /// Clear all injected faults.
    ClearFaults(SessionRef),
    /// Advance the simulated test clock by `ms` milliseconds.
    Clock(ClockArgs),
    /// Capture a PNG screenshot (or a 2×2 light/dark × regular/compact contact sheet with `--grid`).
    Screenshot(ScreenshotArgs),
    /// Cleanly stop the background session and delete its sandbox.
    Stop(SessionRef),
    /// Internal foreground daemon entrypoint spawned by `start`.
    #[command(hide = true)]
    Daemon(DaemonArgs),
}

#[derive(Debug, Args)]
pub struct SessionRef {
    #[arg(long, default_value = "default")]
    pub name: String,
}

#[derive(Debug, Args)]
pub struct StartArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    #[arg(long, value_enum, default_value_t = BaseSeed::Library)]
    pub seed: BaseSeed,
    #[arg(long)]
    pub library_copy: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = RouteChoice::Skills)]
    pub route: RouteChoice,
    #[arg(long, value_enum, default_value_t = ThemeChoice::Light)]
    pub theme: ThemeChoice,
    #[arg(long, value_enum, default_value_t = WidthChoice::Regular)]
    pub width: WidthChoice,
    /// Run headless (no Metal GPU) instead of offscreen Metal (disables screenshots).
    #[arg(long)]
    pub headless: bool,
}

#[derive(Debug, Args)]
pub struct DaemonArgs {
    #[arg(long)]
    pub socket: PathBuf,
    #[arg(long, value_enum, default_value_t = BaseSeed::Library)]
    pub seed: BaseSeed,
    #[arg(long)]
    pub library_copy: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = RouteChoice::Skills)]
    pub route: RouteChoice,
    #[arg(long, value_enum, default_value_t = ThemeChoice::Light)]
    pub theme: ThemeChoice,
    #[arg(long, value_enum, default_value_t = WidthChoice::Regular)]
    pub width: WidthChoice,
    #[arg(long)]
    pub headless: bool,
}

#[derive(Debug, Args)]
pub struct ClickArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    #[arg(long)]
    pub id: Option<String>,
    #[arg(long)]
    pub role: Option<String>,
    #[arg(long)]
    pub label: Option<String>,
    #[arg(long)]
    pub x: Option<f32>,
    #[arg(long)]
    pub y: Option<f32>,
    #[arg(long)]
    pub double: bool,
    #[arg(long)]
    pub right: bool,
    #[arg(long)]
    pub burst: bool,
}

#[derive(Debug, Args)]
pub struct HoverArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    #[arg(long)]
    pub x: f32,
    #[arg(long)]
    pub y: f32,
}

#[derive(Debug, Args)]
pub struct TypeArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    pub text: String,
}

#[derive(Debug, Args)]
pub struct KeyArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    pub chord: String,
}

#[derive(Debug, Args)]
pub struct ScrollArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    #[arg(long)]
    pub x: f32,
    #[arg(long)]
    pub y: f32,
    #[arg(long, default_value_t = 0.0)]
    pub dx: f32,
    #[arg(long)]
    pub dy: f32,
}

#[derive(Debug, Args)]
pub struct ResizeArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    #[arg(long, value_enum)]
    pub preset: Option<WidthChoice>,
    #[arg(long)]
    pub width: Option<f32>,
    #[arg(long)]
    pub height: Option<f32>,
}

#[derive(Debug, Args)]
pub struct ThemeArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    #[arg(value_enum)]
    pub theme: ThemeChoice,
}

#[derive(Debug, Args)]
pub struct RouteArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    #[arg(value_enum)]
    pub route: RouteChoice,
}

#[derive(Debug, Args)]
pub struct FaultArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    #[arg(long)]
    pub read: String,
    #[arg(long)]
    pub answer: String,
    #[arg(long)]
    pub times: Option<u32>,
    #[arg(long, default_value_t = 0)]
    pub after: u32,
    #[arg(long)]
    pub after_rows: bool,
}

#[derive(Debug, Args)]
pub struct ClockArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    pub ms: u64,
}

#[derive(Debug, Args)]
pub struct ScreenshotArgs {
    #[arg(long, default_value = "default")]
    pub name: String,
    pub out: PathBuf,
    /// Capture all 4 variants (light/dark × regular/compact) into one 2×2 contact sheet.
    #[arg(long)]
    pub grid: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum WireCommand {
    Ping,
    Snapshot,
    Action { action: Action<KitlingAction> },
    Screenshot { out: PathBuf, grid: bool },
    Stop,
}

fn socket_path(name: &str) -> Result<PathBuf> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        bail!("session name {name:?} must contain only [A-Za-z0-9_-]");
    }
    Ok(std::env::temp_dir().join(format!("kitling-bombadil-{name}.sock")))
}

pub fn run(command: SessionCommand) -> Result<()> {
    match command {
        SessionCommand::Start(args) => start_session(&args),
        SessionCommand::Daemon(args) => run_daemon(&args),
        SessionCommand::Snapshot(s) => print_response(&s.name, &WireCommand::Snapshot),
        SessionCommand::Screenshot(args) => {
            let out = if args.out.is_absolute() {
                args.out
            } else {
                std::env::current_dir()?.join(args.out)
            };
            print_response(
                &args.name,
                &WireCommand::Screenshot {
                    out,
                    grid: args.grid,
                },
            )
        }
        SessionCommand::Stop(s) => print_response(&s.name, &WireCommand::Stop),
        other => {
            let (name, action) = action_from_command(other)?;
            print_response(&name, &WireCommand::Action { action })
        }
    }
}

fn action_from_command(command: SessionCommand) -> Result<(String, Action<KitlingAction>)> {
    let step = StepMode::default();
    match command {
        SessionCommand::Click(args) => Ok(click_action(args)),
        SessionCommand::Hover(args) => Ok((
            args.name,
            Action::HoverPoint {
                x: args.x,
                y: args.y,
                step,
            },
        )),
        SessionCommand::Type(args) => Ok((
            args.name,
            Action::TypeText {
                text: args.text,
                step,
            },
        )),
        SessionCommand::Key(args) => Ok((
            args.name,
            Action::Key {
                chord: args.chord,
                step,
            },
        )),
        SessionCommand::Scroll(args) => Ok((
            args.name,
            Action::Scroll {
                x: args.x,
                y: args.y,
                dx: args.dx,
                dy: args.dy,
                step,
            },
        )),
        SessionCommand::Resize(args) => {
            let (width, height) = match (args.preset, args.width, args.height) {
                (Some(preset), _, _) => preset.dimensions(),
                (None, Some(w), Some(h)) => (w, h),
                _ => bail!("provide --preset compact|regular or both --width and --height"),
            };
            Ok((
                args.name,
                Action::Resize {
                    width,
                    height,
                    step,
                },
            ))
        }
        SessionCommand::Theme(args) => Ok((
            args.name,
            Action::Custom {
                action: KitlingAction::SetTheme { theme: args.theme },
                step,
            },
        )),
        SessionCommand::Route(args) => Ok((
            args.name,
            Action::Custom {
                action: KitlingAction::SetRoute { route: args.route },
                step,
            },
        )),
        SessionCommand::Fault(args) => fault_action(args),
        SessionCommand::ClearFaults(s) => Ok((
            s.name,
            Action::Custom {
                action: KitlingAction::ClearFaults,
                step,
            },
        )),
        SessionCommand::Clock(args) => Ok((args.name, Action::AdvanceClock { ms: args.ms })),
        SessionCommand::Start(_)
        | SessionCommand::Daemon(_)
        | SessionCommand::Snapshot(_)
        | SessionCommand::Screenshot(_)
        | SessionCommand::Stop(_) => bail!("non-action command routed to action_from_command"),
    }
}

fn click_action(args: ClickArgs) -> (String, Action<KitlingAction>) {
    let kind = if args.right {
        ClickKind::Right
    } else if args.double {
        ClickKind::Double
    } else {
        ClickKind::Single
    };
    let step = if args.burst {
        StepMode::Burst { rounds: 1 }
    } else {
        StepMode::default()
    };
    let action = match (args.x, args.y) {
        (Some(x), Some(y)) => Action::ClickPoint { x, y, kind, step },
        _ => Action::ClickTarget {
            target: TargetQuery {
                id: args.id,
                role: args.role,
                label: args.label,
            },
            kind,
            step,
        },
    };
    (args.name, action)
}

fn fault_action(args: FaultArgs) -> Result<(String, Action<KitlingAction>)> {
    let read = ReadName::try_from(args.read).map_err(|e| anyhow::anyhow!("{e}"))?;
    let answer: FaultAnswer = serde_json::from_value(Value::String(args.answer))
        .context("answer must be busy, fail, or hold")?;
    let fault = ReadFault {
        read,
        answer,
        times: args.times,
        after: args.after,
        after_rows: args.after_rows,
    };
    Ok((
        args.name,
        Action::Custom {
            action: KitlingAction::SetFaults {
                faults: vec![fault],
            },
            step: StepMode::default(),
        },
    ))
}

fn start_session(args: &StartArgs) -> Result<()> {
    let sock = socket_path(&args.name)?;
    if sock.exists() {
        if send_command(&sock, &WireCommand::Ping).is_ok() {
            bail!(
                "session {:?} is already running at {}",
                args.name,
                sock.display()
            );
        }
        let _ = fs::remove_file(&sock);
    }

    let sandbox_dir = tempfile::Builder::new()
        .prefix(&format!("kitling-session-{}-", args.name))
        .tempdir()
        .context("create session sandbox")?;
    let root = sandbox_dir.keep();
    let home = root.join("home");
    let data = root.join("data");
    fs::create_dir_all(&home)?;
    fs::create_dir_all(&data)?;

    let exe = std::env::current_exe().context("resolve kitling-bombadil executable")?;
    let mut cmd = Command::new(exe);
    cmd.args(["session", "daemon", "--socket"])
        .arg(&sock)
        .args(["--seed", seed_flag(args.seed)])
        .args(["--route", route_flag(args.route)])
        .args(["--theme", args.theme.as_str()])
        .args(["--width", width_flag(args.width)]);
    if let Some(copy) = &args.library_copy {
        cmd.arg("--library-copy").arg(copy);
    }
    if args.headless {
        cmd.arg("--headless");
    }
    apply_sandbox_env(&mut cmd, &root, &home);
    let log_file = fs::File::create(root.join("daemon.stderr.log"))?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file));

    let mut child = cmd.spawn().context("spawn session daemon")?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if send_command(&sock, &WireCommand::Ping).is_ok() {
            println!(
                "{}",
                json!({
                    "ok": true,
                    "name": args.name,
                    "pid": child.id(),
                    "socket": sock,
                    "sandbox": root,
                })
            );
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            let stderr = fs::read_to_string(root.join("daemon.stderr.log")).unwrap_or_default();
            let _ = fs::remove_dir_all(&root);
            bail!("session daemon exited early ({status}): {stderr}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let stderr = fs::read_to_string(root.join("daemon.stderr.log")).unwrap_or_default();
    let _ = fs::remove_dir_all(&root);
    bail!("timed out waiting for session {:?}: {stderr}", args.name);
}

fn run_daemon(args: &DaemonArgs) -> Result<()> {
    let logs = LogCapture::install().ok();
    let sandbox = prepare_sandbox(args.seed, args.library_copy.as_deref())?;
    let sandbox_root = sandbox.root.clone();
    let config = LaunchConfig {
        sandbox,
        seed: args.seed,
        route: args.route,
        theme: args.theme,
        width: args.width,
    };
    let app = KitlingBombadil::new(config, logs);
    let backend = if args.headless {
        Backend::headless(0)
    } else {
        Backend::Offscreen {
            platform: Rc::new(SandboxedPlatform::new(gpui_platform::current_platform(
                false,
            ))),
            screenshots: ScreenshotMode::OnDemand,
        }
    };
    let mut session = Session::open(app, backend).context("open interactive Kitling session")?;

    if args.socket.exists() {
        let _ = fs::remove_file(&args.socket);
    }
    let listener = UnixListener::bind(&args.socket)
        .with_context(|| format!("bind session socket {}", args.socket.display()))?;

    for incoming in listener.incoming() {
        let Ok(mut stream) = incoming else {
            continue;
        };
        let mut line = String::new();
        let mut reader = BufReader::new(&stream);
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<WireCommand>(&line) {
            Ok(WireCommand::Ping) => json!({ "ok": true }),
            Ok(WireCommand::Snapshot) => match session.observe() {
                Ok(out) => json!({ "ok": true, "observation": out.observation }),
                Err(error) => json!({ "ok": false, "error": error.to_string() }),
            },
            Ok(WireCommand::Action { action }) => match session.step(action) {
                Ok(out) => json!({
                    "ok": true,
                    "not_applied": out.outcome.not_applied_reason(),
                    "observation": out.observation,
                }),
                Err(error) => json!({ "ok": false, "error": error.to_string() }),
            },
            Ok(WireCommand::Screenshot { out, grid }) => {
                match save_screenshot(&mut session, &out, grid) {
                    Ok((width, height)) => json!({
                        "ok": true,
                        "path": out,
                        "width": width,
                        "height": height,
                        "grid": grid,
                    }),
                    Err(error) => json!({ "ok": false, "error": error.to_string() }),
                }
            }
            Ok(WireCommand::Stop) => {
                let _ = write_json_line(&mut stream, &json!({ "ok": true, "stopped": true }));
                break;
            }
            Err(error) => json!({ "ok": false, "error": format!("invalid command: {error}") }),
        };
        let _ = write_json_line(&mut stream, &response);
    }

    session.close();
    let _ = fs::remove_file(&args.socket);
    let _ = fs::remove_dir_all(&sandbox_root);
    Ok(())
}

fn save_screenshot(
    session: &mut Session<KitlingBombadil>,
    out: &Path,
    grid: bool,
) -> Result<(u32, u32)> {
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    let image = if grid {
        capture_contact_sheet(session)?
    } else {
        session
            .capture_rgba()?
            .ok_or_else(|| anyhow::anyhow!("screenshots disabled in headless session"))?
    };
    let dims = image.dimensions();
    let png = encode_png(&image)?;
    fs::write(out, png).with_context(|| format!("write screenshot {}", out.display()))?;
    Ok(dims)
}

fn print_response(name: &str, command: &WireCommand) -> Result<()> {
    let sock = socket_path(name)?;
    let value = send_command(&sock, command)?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    if value.get("ok").and_then(Value::as_bool) == Some(false) {
        let msg = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("session command failed");
        bail!("{msg}");
    }
    Ok(())
}

fn send_command(sock: &Path, command: &WireCommand) -> Result<Value> {
    let mut stream = UnixStream::connect(sock)
        .with_context(|| format!("connect to session socket {}", sock.display()))?;
    write_json_line(&mut stream, &serde_json::to_value(command)?)?;
    let mut response = String::new();
    let mut reader = BufReader::new(stream);
    reader.read_line(&mut response)?;
    serde_json::from_str(&response).context("parse daemon response")
}

fn write_json_line(stream: &mut UnixStream, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *stream, value)?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    Ok(())
}

const fn seed_flag(seed: BaseSeed) -> &'static str {
    match seed {
        BaseSeed::Empty => "empty",
        BaseSeed::Library => "library",
        BaseSeed::FirstRun => "first-run",
        BaseSeed::Damaged => "damaged",
        BaseSeed::LibraryCopy => "library-copy",
    }
}

const fn route_flag(route: RouteChoice) -> &'static str {
    match route {
        RouteChoice::Setup => "setup",
        RouteChoice::Skills => "skills",
        RouteChoice::Agents => "agents",
        RouteChoice::Commands => "commands",
        RouteChoice::Instructions => "instructions",
        RouteChoice::Prompts => "prompts",
        RouteChoice::Contexts => "contexts",
        RouteChoice::Discover => "discover",
        RouteChoice::Usage => "usage",
        RouteChoice::Evals => "evals",
        RouteChoice::Settings => "settings",
    }
}

const fn width_flag(width: WidthChoice) -> &'static str {
    match width {
        WidthChoice::Compact => "compact",
        WidthChoice::Regular => "regular",
    }
}
