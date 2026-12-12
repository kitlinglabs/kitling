---
name: kitling-verify
description: Verify Kitling desktop app changes with sandboxed scenarios and screenshots. Use whenever you change, add, or review desktop UI (anything under apps/desktop/ or crates/), need a screenshot of the app, want to check a route renders correctly, or write or update a verify scenario.
---

# Verifying desktop changes

The full contract is `docs/agent-verification.md`. Never launch the desktop app outside
`cargo xtask verify` or `kitling-bombadil`: their sandboxes keep the real Library, Harness folders,
and Keychain untouched.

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
     `cargo nextest run -p desktop-features -E 'test(/^routes::usage::/)'`. Never run the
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
typography or icons.
## Property-based UI fuzzing (Bombadil)

For autonomous exploration of unanticipated sequences, fault combinations, and compact/regular
transitions, run the external `bombadil` CLI against `kitling-bombadil serve` with
`bombadil/kitling.spec.ts` (backed by `crates/bombadil-gpui`).
