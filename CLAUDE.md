# Kitling

## Verifying desktop changes

After changing anything under `apps/desktop/` or `crates/`, finish with one
`cargo xtask verify --changed` and read every changed screenshot it reports. If verification
genuinely cannot run (for example, no Metal device), tell the user so.

Three speeds:

- Explore & visually check interactively: build once (`cargo build -p kitling --bin kitling-bombadil --features bombadil`), then drive a sandboxed session (`kitling-bombadil session start/snapshot/click/hover/type/key/fault/screenshot --grid/stop`) to inspect any state across light/dark and compact/regular without adding a new `Seed` or scenario.
- Iterate: `cargo xtask verify --skip-gates --scenario '<route>/*'` (or `--adhoc <file>`) for
  shots, and filtered tests in the crate you changed (`desktop-features`, `desktop-app`,
  `desktop-ui`, `kitling`, …): `cargo test -p <crate> <name>` or
  `cargo nextest run -p <crate> -E 'test(/<module path>/)'` (add `--features verify` for
  `desktop-features`, so it reuses the runner's build). Never run the whole workspace
  suite while iterating.
- Finish: one `cargo xtask verify --changed`. Its gates lint and test only what the change
  reaches (it prints the scope), and steps that already passed on the identical tree are
  cached. `cargo xtask verify --full` (whole workspace, every scenario) is for CI and before
  merging.
- Property-based fuzzing (on demand / nightly): `bombadil external fuzz --specification bombadil/kitling.spec.ts -- ./target/debug/kitling-bombadil serve --seed library` explores unanticipated interaction sequences, fault combinations, and compact/regular transitions against LTL properties.
While iterating, keep each round trip short:

- Finish every edit a route needs, then run its scenarios once. One edit per verify run costs a
  build and a render each time.
- `cargo check -p <crate>` before tests: it catches type errors in seconds, before a test build.
- Run long commands in the background. If nothing else is left to do, end your turn: the
  completion notice starts your next one. Never wait with `sleep`, `until` or `while` loops.
- GitHub CI is not part of finishing: the local `verify` run is the check. After a push or a new
  pull request, give the link and stop. Never start, watch or wait for CI, also when asked whether
  a pull request is ready: say what the local run showed.
- Never retry `cargo xtask verify` in a loop. If it fails because the tree changed during the
  run (another session is editing), stop and report instead.
- Mid-task, read only the regressed, missing, and new shots a run reports. Sweep every scenario
  (`--scenario '*'`, 7–11 minutes) once, at the end of the task.

Never give parallel agents their own compiling worktrees: each new worktree path is a cold
~30 GB build. Run code-changing agents one after another in this tree, and run the full gate
once at the end.

Other sessions may edit this tree at the same time. Never verify, revert, or fix files you did
not change; only verify changes your own session made.

- Contract: `docs/agent-verification.md`. Workflow: the `kitling-verify` skill.
- Writing tests: `docs/testing.md` (assert exact outcomes, no real waits, keep crash and sandbox
  tests).
- Never run the desktop app outside `cargo xtask verify` or `kitling-bombadil` (both run inside fail-closed sandboxes). The one exception is `cargo xtask hot-reload`, which runs it on a throwaway home folder and Library; never run `dx` or the app it builds directly.
- The `verify` and `bombadil` cargo features (`gpui/test-support`, `kitling-desktop verify`, `kitling-bombadil`) are dev-only and never part of a release bundle.

## GPUI and gpui-component

<!-- kitling-gpui:start -->
Kitling builds against patched, pinned GPUI (`patches/gpui-pre`) and gpui-component
(`patches/gpui-component`). Before writing, changing, or reviewing UI code, load the `kitling-gpui`
skill and answer API questions from the vendored source it points to. Never answer from memory,
gpui-kit.com, or upstream HEAD clones of Zed or GPUI Kit: they describe other versions.
<!-- kitling-gpui:end -->

## Product docs and documentation rules

- `vision.md`: what Kitling is for. Unbuilt parts are marked **(planned)** or **(later)**.
- `docs/internals/01-architecture.md` (and sibling `02`–`05` docs): durable boundaries, invariants,
  and cross-cutting traps. If a doc disagrees with code, the code wins; rewrite or remove stale text.
- `docs/internals/00-glossary.md`: shared domain vocabulary for code and product copy.
- `docs/internals/design-system.md`: brand, color, typography, and UI primitive rules.
- `docs/development.md` and `docs/release.md`: local dev, MCP testing, and macOS release runbooks.
- Keep internal docs lean: do not enumerate struct fields, methods, schema version numbers,
  control flow, or per-PR changelogs in prose, and do not commit new implementation plans or
  scratch notes (track work in GitHub Issues/Discussions).

## Library database

The schema is frozen at version 31 (2026-11-30, ahead of the first release): never change `crates/storage/src/library_store/schema.sql` in place. Every change edits `schema.sql`, bumps `DATABASE_SCHEMA_VERSION`, and adds one step to `MIGRATIONS` in `crates/storage/src/library_store/migrations.rs` (its module docs list the rules). A step starts from the previous version as it was frozen: version 31 is `crates/storage/tests/fixtures/schemas/v31.sql`, not an older build's `schema.sql`. Steps a Library has already run, `v31.sql`, and the Libraries in `crates/storage/tests/fixtures/libraries/` are never edited.
