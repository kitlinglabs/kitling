# Kitling

## Verifying desktop changes

After changing anything under `apps/desktop/` or `crates/`, finish with one
`cargo xtask verify --changed` and read every changed screenshot it reports. If verification
genuinely cannot run (for example, no Metal device), tell the user so.

Two speeds:

- Iterate: `cargo xtask verify --skip-gates --scenario '<route>/*'` (or `--adhoc <file>`) for
  shots, and filtered tests in the crate you changed (`desktop-features`, `desktop-app`,
  `desktop-ui`, `kitling`, …): `cargo test -p <crate> <name>` or
  `cargo nextest run -p <crate> -E 'test(/<module path>/)'`. Never run the whole workspace
  suite while iterating.
- Finish: one `cargo xtask verify --changed`. Its gates lint and test only what the change
  reaches (it prints the scope), and steps that already passed on the identical tree are
  cached. `cargo xtask verify --full` (whole workspace, every scenario) is for CI and before
  merging.

Never give parallel agents their own compiling worktrees: each new worktree path is a cold
~30 GB build. Run code-changing agents one after another in this tree, and run the full gate
once at the end.

Other sessions may edit this tree at the same time. Never verify, revert, or fix files you did
not change; only verify changes your own session made.

- Contract: `docs/agent-verification.md`. Workflow: the `kitling-verify` skill.
- Writing tests: `docs/testing.md` (assert exact outcomes, no real waits, keep crash and sandbox
  tests).
- Never run the desktop app outside the verify sandbox.
- The `verify` cargo feature (`gpui/test-support`, the `kitling-desktop verify` runner) is
  dev-only and never part of a release bundle.

## Product docs: which one to trust

- `vision.md`: what Kitling is for. Unbuilt parts are marked **(planned)** or **(later)**.
- `architecture.md`: how the built parts work. If it disagrees with the code, the code wins; fix
  the doc.
- `glossary.md`: the words to use in code and product copy.
- `docs/*-plan.md`: planned work, each with a dated Status section saying what is built.
- Removed plans live only in git history (most were removed in `1dc5073f`). Never cite one as
  current, and never describe a feature from memory or an old plan: read the code first.

## Library database

Until the first release, change `crates/storage/src/library_store/schema.sql` in place and bump nothing. From the first release on, every change edits `schema.sql`, bumps `DATABASE_SCHEMA_VERSION`, and adds one step to `MIGRATIONS` in `crates/storage/src/library_store/migrations.rs` (its module docs list the rules). Shipped steps and the Libraries in `crates/storage/tests/fixtures/libraries/` are never edited.
