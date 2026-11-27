# gpui-verify

Sandboxed, scenario-driven verification of a GPUI app, built so a coding agent can check a UI
change on its own: one command, a machine-readable verdict, and screenshots as evidence.

- **Scenarios are data**: a route, a seed, the app's own faults (carried, applied by the app),
  real input acts (`click`, Tab-`activate`, `type`, `key`, `wait_ms`), and expectations over the settled frame's accessibility snapshot (`present`,
  `absent`, `focused`, `disabled`, `count`). Queries name controls by role and accessible name,
  so a failure can say what the frame shows instead (`absent; nearest: button "Add skill"`).
- **Two executors, one loop** (`driver::check`): `semantic::run_scenario` under `cargo test`
  (no GPU), and `runner::main` on the real platform, offscreen, every theme × width, one PNG and
  one JSON line per frame.
- **Fail-closed sandbox**: the runner refuses to start outside a marked directory, checks every
  path variable the app reads, and wraps the platform so URLs, Finder, the clipboard, and the
  Keychain are never reached. Every frame starts from a pristine copy of the data and `HOME`.
- **Frame rules** on every frame: every interactive control is named and lies inside the
  viewport. The AccessKit tree's rules (`ax`) check focus, operability, names (headings,
  dialogs, alerts, status regions, table cells and headers), live alerts, and that a labelled
  element has a role. On macOS the pixel runner also walks what `NSAccessibility` serves
  (`ax_native`): the focused element is the tree's focus, not the window (a dialog, `AXWindow`
  with subrole `AXDialog`, is not the window); every role is an `AX` role; every menu is named.

`gpui-verify-xtask` is the matching `cargo xtask verify` orchestrator: gates scoped to the
change by default (fmt, clippy on the changed packages and the plain workspace build, the tests
of the changed packages and their dependents, narrowed to changed modules where the app says it
can be, under cargo-nextest when installed) or the whole workspace with `--full`, a cache of
passed gate steps per tree, a disk-space guard before cold builds, a sandbox, scenario selection
from the diff, visual baselines, a report, and a Stop-hook gate for coding agents.

## Requirements

- `gpui` with `test-support` (this crate's `test-support` feature turns it on), and views
  registered with gpui-base's `.test_support()` (gpui-component's widgets are). Without
  registered elements a frame has no nodes, so nothing can be queried.
- The runner must own the main thread (GPUI's macOS platform asserts it), so it runs as a mode
  of the app's own binary.

## Adopting it

1. Depend on it behind a dev-only feature, and for tests:

   ```toml
   [features]
   verify = ["dep:gpui-verify", "gpui-verify/test-support", "gpui/test-support"]

   [dependencies]
   gpui-verify = { version = "…", optional = true }

   [dev-dependencies]
   gpui-verify = { version = "…", features = ["test-support"] }
   ```

2. Name your routes and seeds, and implement `app::VerifyApp`:

   ```rust
   #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
   #[serde(rename_all = "snake_case")]
   enum Screen { Home, Settings }

   impl gpui_verify::scenario::Route for Screen {
       fn name(&self) -> &str {
           match self { Self::Home => "home", Self::Settings => "settings" }
       }
   }

   #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
   #[serde(rename_all = "snake_case")]
   enum Seed { Empty, Fixture }

   struct MyApp;

   impl VerifyApp for MyApp {
       type Route = Screen;
       type Seed = Seed;
       // Or the app's own serde type, applied in `mount` (a read that answers busy).
       type Fault = gpui_verify::scenario::NoFault;
       type Root = gpui_component::Root;
       type State = ();
       fn identity() -> RunnerIdentity {
           RunnerIdentity { program: "my-app verify", schema: "my-app.verify/1" }
       }
       fn sandbox_policy() -> SandboxPolicy {
           SandboxPolicy {
               env_var: "MY_APP_VERIFY_SANDBOX",
               marker: ".my-app-verify-sandbox",
               path_variables: ["MY_APP_DATA_DIR"].map(String::from).into(),
           }
       }
       fn assets() -> Arc<dyn AssetSource> { Arc::new(Assets) }
       fn scenarios() -> Result<Vec<Scenario<Screen, Seed>>, InvalidScenarioId> { … }
       fn prepare(home: &Path, cx: &mut App) -> Result<(), HookError> {
           // Themes, key bindings, and every seam that keeps the app in the sandbox:
           // in-memory credentials, no network, no other program run.
           …
       }
       fn mount(frame: &FrameSpec<'_, Screen, Seed>, window: &mut Window, cx: &mut App)
           -> Mounted<Root, ()> { … }
   }
   ```

   Keep the effects GPUI does not route through the platform (your HTTP clients, spawned
   programs, credential stores) behind a seam that `prepare` switches off.

3. Run the runner first thing in `main`, before any startup side effect:

   ```rust
   if std::env::args_os().nth(1).is_some_and(|arg| arg == "verify") {
       std::process::exit(gpui_verify::runner::main::<MyApp>(std::env::args_os().skip(2)));
   }
   ```

4. Check every scenario in `cargo test`, each frame starting from a pristine `HOME` and its own
   copy of the data, as under the runner:

   ```rust
   #[gpui::test]
   fn every_scenario_passes(cx: &TestAppContext) {
       let scenarios = MyApp::scenarios().unwrap();
       gpui_verify::scenario::validate_registry(&scenarios).unwrap();
       let pristine = gpui_verify::pristine::Pristine::capture(root, home, data).unwrap();
       cx.update(|cx| MyApp::prepare(home, cx)).unwrap();
       for scenario in &scenarios {
           let failures = gpui_verify::semantic::run_scenario::<MyApp>(scenario, &pristine, cx);
           …
       }
   }
   ```

5. Add `gpui-verify-xtask` to your xtask with a `config::Config` (package, features, binary,
   schema, sandbox variable and marker, baseline folder, verified paths, route-to-scenario
   rules, test scoping (`TestRules`: workspace-wide paths, and per module-scoped package its
   source directory, shared infrastructure, and always-run modules), the disk guard's
   thresholds, and how to fill the data template), and wire `run` and `check_stamp` to
   `cargo xtask verify` and `cargo xtask verify-stamp`.

6. For a coding agent, register a Stop hook that runs `cargo xtask verify-stamp --gate` (exit 2
   blocks with the reason on stderr; it gives up after 3 blocks on an unchanged tree; a pass at
   either gate level covers the tree) and tell the agent to iterate with `--skip-gates`, finish
   with one `cargo xtask verify --changed`, and read the changed screenshots. Run
   `cargo xtask verify --full` in CI.

## Runner contract

`<app> verify --sandbox <dir> --data-dir <dir> --out <dir> [--scenario <glob>]...
[--adhoc <file.json>] [--themes light,dark] [--widths compact,regular] [--no-shots] [--list]`

Stdout is JSON Lines in the app's schema: one `result` line per scenario × theme × width, then
one `summary` line with a fingerprint (`<os>-<version>/<chip>/<scale>x`) that decides whether
two runs' pixels are comparable. Exit codes: `0` all pass, `4` any fail, `2` usage or refused
sandbox, `7` a frame or the runner could not run.

## Pinned to one GPUI

`platform::SandboxedPlatform` implements GPUI's whole `Platform` trait and the settle loop
reads the test dispatcher's queue, so the crate tracks one GPUI release exactly (`=` pin).
