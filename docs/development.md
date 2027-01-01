# Development guide

How to build, run, validate, and debug Kitling locally.

## Requirements

- macOS (Apple Silicon)
- Rust toolchain pinned in [rust-toolchain.toml](../rust-toolchain.toml) (`rustup` installs it automatically)
- `cargo-nextest` (optional locally, used in CI)
- [Forge](https://github.com/0xtlt/forge) (optional, local builds only): see [CONTRIBUTING.md](../CONTRIBUTING.md#building-with-forge-optional)

## Repository layout

- `apps/desktop`: the GPUI app (`kitling` package, Cargo bin `kitling-desktop`, bundled as `Kitling.app/Contents/MacOS/Kitling`)
- `apps/cli`: the `kitling` CLI and MCP server (`kitling-cli` package, bundled as `Kitling.app/Contents/Helpers/kitling`)
- `crates/`: `domain`, `engine`, `storage`, `library-backend`, `harnesses`, `eval-runner`, `runtime`, `protocol`, `desktop-ui`, `desktop-app`, `desktop-features`, `gpui-verify`, `gpui-verify-xtask`, `bombadil-gpui`
- `xtask/`: macOS bundle/package, architecture/refusal/skill checks, fixtures, perf, and visual verification (`cargo xtask`)
- `scripts/`: directory refresh, docs link check, and verification helpers
- `patches/`: vendored, patched GPUI ([README](../patches/gpui-pre/README.md)) and `gpui-component` ([README](../patches/gpui-component/README.md))

## Run locally

Pass `--data-dir` to isolate the Library **and** `KITLING_HARNESS_HOME` to isolate harness directories. With `--data-dir` alone the app refuses to start: it would deliver that Library into your real `~/.claude`, `~/.codex`, and other harness folders.

```console
mkdir -p /tmp/kitling-library /tmp/kitling-harness-home
KITLING_HARNESS_HOME=/tmp/kitling-harness-home \
  cargo run --locked -p kitling -- --data-dir /tmp/kitling-library
```

Without `--data-dir`, the app opens the Library on this Mac (`~/Library/Application Support/Kitling/Library`), creating it on first launch.

### Using the fixture Library

The fixture Library at `apps/desktop/tests/fixtures/library` is generated rather than checked in. Build it from `apps/desktop/tests/fixtures/library-source` (edit the source, not the generated database) and always copy it before opening, because opening rewrites it in place:

```console
cargo xtask fixtures
cp -R apps/desktop/tests/fixtures/library /tmp/kitling-fixture
mkdir -p /tmp/kitling-fixture-home
KITLING_HARNESS_HOME=/tmp/kitling-fixture-home \
  cargo run --locked -p kitling -- --data-dir /tmp/kitling-fixture
```

### Local state written by the app

Besides the Library and the harness targets you enable, the app writes:

- Preferences, user harness specs (`harnesses/*.toml`), and the CLI socket (`run/kitling.sock`) under `~/Library/Application Support/Kitling`
- Logs under `~/Library/Logs/Kitling` (override with `KITLING_LOG_DIR`)
- Account credentials to the macOS Keychain (when signed in)
- A LaunchAgent if launch at login is enabled

One runtime owns a Library at a time (`.kitling-runtime.lock`). While the app is open, `kitling` sends requests over the app's Unix socket so they share its write queue; otherwise it opens the Library in process. Do not modify a Library with external SQLite tools while Kitling is running.

### Hot reload

`cargo xtask hot-reload` runs a debug build of the app and patches your edits into it while it runs, usually a few seconds after you save. The app keeps its state: the open page, sheets, and selection stay as they are.

```console
cargo install dioxus-cli --version 0.7.12 --locked
cargo xtask hot-reload
```

It always runs on a throwaway home folder and a copy of the fixture Library (`--empty` starts with an empty one), never your real Library or harness folders. Each launch starts at Setup. The first build takes a few minutes and about 4.5 GB in `target/hot-reload`, which you can delete at any time.

- **Patched:** code that runs on each render, in `apps/desktop`, `desktop-features`, and `desktop-ui`: layout, colors, copy, conditions, and handlers created in `render`.
- **Needs a restart:** changed struct fields or function signatures, and code that has already run, such as `new()`, subscriptions, and keybindings. If the app misbehaves after a patch, restart before looking for a bug.

Hot reload is for trying things out. It doesn't replace `cargo xtask verify`.

### Development FPS monitor

Enable the `dev-fps` feature (before Cargo's `--`) and toggle it with Command-Option-F or **View › FPS Monitor**:

```console
KITLING_HARNESS_HOME=/tmp/kitling-harness-home \
  cargo run --locked -p kitling --features dev-fps -- --data-dir /tmp/kitling-library
```

## Test the MCP server against a dev build

Agents reach Kitling through `kitling mcp` (`kitling-cli`). Without `--library`, it targets `~/Library/Application Support/Kitling/Library`, not the dev app's `--data-dir`. If the running app does not serve that Library, the CLI opens it in process—so a dev session can accidentally touch your real Library.

1. Run the dev app on a fixed scratch Library and harness home:

   ```console
   rm -rf /tmp/kitling-dev /tmp/kitling-dev-home
   mkdir -p /tmp/kitling-dev-home
   KITLING_HARNESS_HOME=/tmp/kitling-dev-home \
     cargo run -p kitling --bin kitling-desktop -- --data-dir /tmp/kitling-dev
   ```

   If you are also testing GitHub App flows, set `KITLING_GITHUB_CLIENT_ID` and `KITLING_GITHUB_APP_SLUG` for your dev GitHub App.

2. Build the CLI from the same tree (`cargo run -p kitling` builds only the app, so the CLI can lag behind):

   ```console
   cargo build -p kitling-cli
   ```

3. Register a dev MCP server targeting that scratch Library with `--require-app`:

   ```console
   claude mcp add kitling-dev -- "$PWD/target/debug/kitling" --library /tmp/kitling-dev --require-app mcp
   ```

   `--require-app` makes the server fail with `app_unavailable` when the dev app is closed instead of opening the Library itself. Disable any other `kitling` MCP server in `/mcp` while testing.

4. Start a new agent session (MCP servers load at startup) and call the tools.

Note: a dev build and an installed Kitling share `~/Library/Application Support/Kitling/run/kitling.sock` (override with `KITLING_SOCKET`). Run only one at a time unless overridden.

## Validate

```console
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy -p kitling --all-targets --locked --features dev-fps -- -D warnings
cargo clippy -p kitling --all-targets --locked --features verify -- -D warnings
cargo xtask arch
cargo xtask refusals
cargo xtask skills
./scripts/check-docs-sync.sh
cargo nextest run --workspace --locked   # or: cargo test --workspace --locked
```

CI ([ci.yml](../.github/workflows/ci.yml)) runs formatting, clippy, repository checks, docs link checks, and `cargo nextest` on macOS (under a throwaway `HOME`), plus `cargo deny check` on Linux. It runs only when started by hand or by the release workflow, never on a push or pull request. Visual verification (`cargo xtask verify`) runs locally only; see [agent-verification.md](./agent-verification.md).

## Build cache

Each git worktree builds into its own `target/` (~30 GB for a cold build). Avoid creating extra compiling worktrees unless needed; if running parallel CI workers, isolate their target directories:

```console
CARGO_TARGET_DIR="${TMPDIR:-/tmp/}kitling-cargo-target-$WORKER_ID" \
CARGO_INCREMENTAL=0 \
cargo test --locked --workspace --all-targets
```

Stop any running Cargo processes before deleting build caches.

## Dependencies and size

```console
cargo tree --locked -p kitling --duplicates
cargo tree --locked -p kitling --features dev-fps -e features
cargo build --locked -p kitling --timings
```

`cargo tree -d` must not show a `gpui` crate twice. For how GPUI and `gpui-component` are sourced, patched, and bumped, see [patches/gpui-pre/README.md](../patches/gpui-pre/README.md) and [patches/gpui-component/README.md](../patches/gpui-component/README.md). For binary size and benchmark workflows, see [performance.md](./performance.md).
