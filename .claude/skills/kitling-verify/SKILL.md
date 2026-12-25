---
name: kitling-verify
description: Verify Kitling desktop app changes with sandboxed scenarios, screenshots, interactive kitling-bombadil sessions, and Bombadil property-based UI fuzzing. Use whenever you change, add, or review desktop UI (anything under apps/desktop/ or crates/), need a screenshot or 2×2 contact sheet of the app, want to check a route renders correctly, write or update a verify scenario, or run Bombadil fuzz/shrink tests.
---

# Verifying desktop changes

The full contract is `docs/agent-verification.md`. Never launch the desktop app outside
`cargo xtask verify` or `kitling-bombadil`: their sandboxes keep the real Library, Harness folders,
and Keychain untouched. For live edits a person watches, `cargo xtask hot-reload` is the one
exception (`docs/development.md`, Hot reload); it is never verification.

## The loop

1. Make the change. Put behavioral edge-case tests in fast `#[gpui::test]` route/presenter tests;
   avoid adding one-off `Seed` variants in `apps/desktop/src/verify_app.rs` just to screenshot a
   niche state.
2. Iterate fast, without gates:
   - Interactive sandbox (fastest for probing any state or flow):
     `cargo build -p kitling --bin kitling-bombadil --features bombadil`, then
     `kitling-bombadil session start --name dev --seed library`, `snapshot`, `click`/`hover`/`type`/`key`/`fault`,
     `screenshot --grid target/bombadil/grid.png` (one 2×2 light/dark × regular/compact PNG), and `stop`.
   - Registered shots: `cargo xtask verify --skip-gates --scenario 'settings/*'` (a glob that matches no
     registered scenario exits 2 and lists the ids), or `--adhoc <file>` (below).
   - Tests: only the ones you touched, `cargo test -p <crate> <name filter>` (the crate you
     changed: `desktop-features`, `desktop-app`, `desktop-ui`, `kitling`, …) or
     `cargo nextest run -p desktop-features --features verify -E 'test(/^routes::usage::/)'`
     (without `--features verify` it makes a second build). Never run the
     whole workspace suite while iterating.
   - Batch: finish every edit a route needs, then run its scenarios once; `cargo check -p
     <crate>` before a test build. Run long commands in the background and wait for their
     completion notice instead of `sleep`/`until` polling, and never retry `verify` in a loop
     (a run that failed because another session changed the tree is reported, not retried).
    Mid-task, read only the shots for the routes you changed; sweep `--scenario '*'` once at
    the end.
3. Finish with one `cargo xtask verify --changed`. Its gates are scoped to the change: fmt,
   clippy on every target of the changed packages, clippy on the workspace's plain build, then
   the tests of the changed packages and every package depending on them. A change confined to
   `crates/desktop-features/src/routes/<route>/` runs only those modules' tests plus the
   scenario registry's; shared code (`shell/`, `features/`, `verify/`, `main.rs`, …), a
   crate under `crates/`, `Cargo.toml`, or `Cargo.lock` widens it (the `verify: gate scope:`
   lines say what runs and why). Then it renders every scenario your diff touches in light and
   dark at compact and regular widths, and records `target/verify/last-pass`. Rerunning on an identical tree skips the gate steps that passed (`cached`);
   `--no-cache` forces them.
4. Read `target/verify/<run-id>/report.json` (the last line of output prints its path). Each
   result has `status`, `failures` (`expectation` vs `actual`), `a11y_summary`, `logs`, and
   `shot.path`; `gates` lists each step (passed or cached) and nextest's slowest tests.
5. Open every changed shot with the Read tool and look at it: layout, clipping, contrast, both
   themes, both widths. A passing status is not proof the screen looks right.
6. For UI changes, run the `ui-ux-review` skill on the shots before reporting done.
7. Exit codes: `0` pass, `4` a gate or frame failed, `7` a scenario
   errored (could not run; the report still lists every result), `2` usage or a refused cold
   build (too little disk for a new build directory). If verification cannot run here (no Metal
   device, for example), tell the user why.

`cargo xtask verify --full` checks the whole workspace (clippy on every target, every test under
nextest) and runs every scenario: CI runs it, and it belongs before merging, not after every
edit.

Never give parallel agents their own compiling worktrees: each worktree path gets its own
~30 GB build directory. Run code-changing agents one after another in one tree and run the full
gate once at the end.

Useful flags: `--no-shots` (semantic checks only), `--json` (report on stdout),
`--changed=<base>` (diff against a branch instead of `HEAD`).

## Writing scenarios

Scenarios are data in a `verify_scenarios.rs` beside the route's code, added to
`crates/desktop-features/src/verify/registry.rs`. Shape: `id` (`route/state`), `route`, `seed`
(`empty_library`, `resources { count }`, `fixture "library"`, a real Library), `acts` (`click`,
`activate`, `type`, `key`), `expect` (`present`, `absent`, `focused`, `disabled`, `count`).
Queries match painted accessibility nodes by `role` (ARIA-style names such as `button`,
`textbox`, `listitem`, or an accesskit name such as `listboxoption`), exact `name` (the label,
often longer than the visible text: copy it from `a11y_summary`), and/or `id`. A failure lists
`nearest:` candidates. Every frame opens its own copy of the fixture Library and a reset `HOME`,
so acts may create or delete freely. Confirmations (`window.prompt`) render in the window:
answer one with `{"click":{"role":"button","name":"Delete"}}` (its body is a `label` node
named by its text). Copy an existing scenario (`routes/resources/verify_scenarios.rs`) for
the Rust syntax: acts, queries, and expectations come from `gpui_verify` (`crates/gpui-verify`),
routes and seeds from `crates/desktop-features/src/verify/scenario.rs`. `cargo test -p kitling` runs every scenario's expectations too
(`verify::registry_tests`).

## Ad hoc runs

To probe a state without adding a scenario, write the same shape as JSON to a scratch file and
run `cargo xtask verify --skip-gates --adhoc <file>`:

```json
{"id":"adhoc/search","route":"resources","seed":{"fixture":"library"},
 "acts":[{"type":{"target":{"role":"textbox","name":"Search resources"},"text":"review"}}],
 "expect":[{"count":{"query":{"role":"listitem"},"count":3}},
           {"present":{"role":"listitem","name":"SQL Review, Skill in the Library"}}]}
```

Unknown fields are rejected (exit 2). If fixture scenarios report "schema version … is
unsupported", the generated fixture is stale: run `cargo xtask fixtures`.

## A copy of a real Library

To measure or check something on a person's own Library (timings, a large source, many
Skills), run an ad hoc scenario whose seed is `"library_copy"` on a copy of it:

```sh
cargo xtask verify --library-copy "$HOME/Library/Application Support/Kitling/Library" \
  --adhoc target/verify/library-copy-scenarios/<scenario>.json --runs 5 --release
```

Rules (`docs/agent-verification.md`, Library copies):

- Never open, copy, or delete anything in the real Library or its harness folders yourself;
  the command only reads them (an online backup and APFS clones into
  `target/verify/library-snapshot/`) and works on copies whose paths it rewrote into the
  sandbox.
- A run that exits 2 with "refusing the copy" found a place still naming somewhere outside the
  sandbox: stop and report it. Never work around the scan.
- Keep the scenario files and everything the run writes out of the repository (they name the
  person's Resources): no `last-pass`, no CI. Put scenarios under `target/`.
- Start the scenario with a `wait_ms` (the copy's first open reconciles its harness folders),
  use `--release` for timings, and read the report's median and slowest, never one run.

## Screenshots

Committed pixel-exact baselines are not stored in the repository. Inspect fresh screenshots
directly with the Read tool — use `kitling-bombadil session screenshot --grid <out.png>` for a 2×2
overview across themes and widths, and a single-frame `screenshot <out.png>` when inspecting fine
typography or icons. Note: macOS traffic lights are drawn by WindowServer outside GPUI's Metal
surface, so offscreen captures omit them.

## Interactive sandbox (`kitling-bombadil session`)

Use `kitling-bombadil` to drive a live, fail-closed sandboxed Kitling window step by step without
adding new `Seed` variants or scenarios. Build once, write outputs under `target/bombadil/`:

```sh
cargo build -p kitling --bin kitling-bombadil --features bombadil
BIN=./target/debug/kitling-bombadil

"$BIN" session start --name dev --seed library --route resources --theme light --width regular
"$BIN" session snapshot --name dev
"$BIN" session click --name dev --role button --label "New resource"
"$BIN" session type --name dev "Release notes"
"$BIN" session key --name dev "escape"
"$BIN" session screenshot --name dev --grid target/bombadil/grid.png
"$BIN" session stop --name dev
```

- **Seeds** (`--seed`): `empty`, `library` (default; a copy of the generated fixture Library, so run `cargo xtask fixtures` if it is missing or stale), `first-run`, `damaged` (the fixture with its database damaged), `library-copy` (with `--library-copy <path>`: the database is snapshotted, every path it names is rewritten into the sandbox, and the copy is refused if one still names a place outside, as `cargo xtask verify --library-copy` does).
- **Routes** (`--route` / `route`): `setup`, `resources`, `prompts`, `contexts`, `discover`, `usage`, `evals`, `settings`.
- **Commands**:
  - `start [--name <id>] [--seed <seed>] [--route <route>] [--theme light|dark] [--width compact|regular] [--headless]`
  - `snapshot [--name <id>]` — JSON observation (`elements`, `texts`, `settled`, `app.route`, `app.library_counts`, `app.rule_violations`, `app.logs`).
  - `click [--name <id>] (--id <id> | --role <role> | --label <label> | --x <px> --y <px>) [--double] [--right] [--burst]`
  - `hover [--name <id>] --x <px> --y <px>`
  - `type [--name <id>] <text>` and `key [--name <id>] <chord>` (e.g. `"cmd-k"`, `"tab"`, `"cmd-3"`, `"escape"`).
  - `scroll [--name <id>] --x <px> --y <px> [--dx <px>] --dy <px>`
  - `resize [--name <id>] (--preset compact|regular | --width <px> --height <px>)`
  - `theme [--name <id>] light|dark` and `route [--name <id>] <route>`
  - `fault [--name <id>] --read <read> --answer hold|fail|busy [--times N] [--after N] [--after-rows]` and `clear-faults [--name <id>]`
  - `clock [--name <id>] <ms>` — advance the simulated test clock.
  - `screenshot [--name <id>] [--grid] <out.png>` — single frame, or 2×2 light/dark × regular/compact contact sheet with `--grid` (restores theme/width afterward).
  - `stop [--name <id>]` — always stop sessions when finished to remove the sandbox and socket.

## Property-based UI fuzzing (`bombadil`)

For autonomous exploration of unanticipated sequences, fault combinations, and compact/regular
transitions, drive `kitling-bombadil serve` (backed by `crates/bombadil-gpui`) with the external
`bombadil` CLI and `bombadil/kitling.spec.ts` (generic helpers live in `bombadil/gpui-defaults.ts`).
Every `serve` process re-execs inside an ephemeral fail-closed `TempDir` sandbox.

```sh
mkdir -p target/bombadil

# 1. Single time-bounded run (headless, ~100–190 steps/sec)
bombadil external test \
  --specification bombadil/kitling.spec.ts \
  --time-limit 30s \
  --output-path target/bombadil/test-run.bin \
  -- ./target/debug/kitling-bombadil serve --seed library

# 2. Multi-run fuzzing across short episodes
bombadil external fuzz \
  --specification bombadil/kitling.spec.ts \
  --time-limit-fuzz 60s --time-limit-run 10s \
  --output-path target/bombadil/fuzz-run.bin \
  -- ./target/debug/kitling-bombadil serve --seed library

# 3. Shrink a failing trace to a minimal reproducer
bombadil external shrink \
  --trace target/bombadil/test-run.bin \
  --specification bombadil/kitling.spec.ts \
  --property noRuleViolations \
  --output-path target/bombadil/shrunk.bin \
  -- ./target/debug/kitling-bombadil serve --seed library

# 4. Inspect a trace's actions and violations
bombadil trace target/bombadil/shrunk.bin
```

- **Built-in properties**: `alwaysSettles`, `noRuleViolations`, `noErrorLogs`, `neverAlertBesideEmptyState`, `refreshFailureNeverShowsFullLoadError`.
- **`serve` options**: `--seed <seed>`, `--route <route>`, `--theme light|dark`, `--width compact|regular`, `--screenshots` (attaches offscreen Metal PNGs to every trace state), `--dispatcher-seed <u64>`, `--defer-sheet-dismissals`.
- When adding new Bombadil generators in `bombadil/kitling.spec.ts`, keep action targets deterministic across runs (avoid raw UUIDs or dynamic element IDs) so `bombadil external shrink` reproduces reliably.
- Put all traces and screenshots under `target/bombadil/`; never commit `.bin` traces or ad-hoc PNGs.
