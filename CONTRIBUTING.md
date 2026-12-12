# Contributing to Kitling

Thanks for your interest in contributing to Kitling. Kitling is a local-first macOS desktop app and CLI written in Rust (GPUI). We keep the codebase lean and review carefully, so focused, well-verified changes are the fastest way to land a PR.

## Ways to help

- **Report bugs** in [GitHub Issues](https://github.com/kitlinglabs/kitling/issues) with concrete repro steps, your macOS/Kitling version, and which harnesses are involved.
- **Propose features or new harnesses** in [GitHub Discussions](https://github.com/kitlinglabs/kitling/discussions) before writing code.
- **Triage and test** existing issues and PRs—reproducing a bug or confirming a fix on another harness setup is hugely helpful.
- **Submit pull requests** for bug fixes, documentation fixes, tests, and agreed improvements.

## Before you open a PR

- **Discuss larger changes first.** Small bug fixes, test additions, and doc fixes need no prior discussion. For new features, UI changes, schema migrations, or architectural changes, start a Discussion or issue first so we agree on direction before you spend time implementing.
- **One problem per PR.** Keep each PR focused on a single bug or change, including the tests and doc updates that change requires. Put unrelated cleanups or refactors in separate PRs.
- **Follow the repo conventions:**
  - Read the [architecture overview](./docs/internals/01-architecture.md) and [glossary](./docs/internals/00-glossary.md) for crate boundaries and domain terminology.
  - Follow the [design system](./docs/internals/design-system.md) and [component conventions](./crates/desktop-ui/README.md) for desktop UI changes.
  - Follow [docs/testing.md](./docs/testing.md) for test patterns (exact error assertions, no real wall-clock waits).
  - Never edit `crates/storage/src/library_store/schema.sql` without a matching migration step in `crates/storage/src/library_store/migrations.rs` (see [storage & schema](./docs/internals/02-storage-and-schema.md)).

## Local development safely

Never run a dev build against your real Library or real harness folders unless you intend to modify them. Passing `--data-dir` only isolates the Library—set `KITLING_HARNESS_HOME` too so Kitling does not write into `~/.claude`, `~/.codex`, or other real tool folders:

```sh
mkdir -p /tmp/kitling-library /tmp/kitling-harness-home
KITLING_HARNESS_HOME=/tmp/kitling-harness-home \
  cargo run --locked -p kitling -- --data-dir /tmp/kitling-library
```

Full setup instructions—including fixtures, MCP dev testing, and build caches—are in [docs/development.md](./docs/development.md).

### Building with Forge (optional)

[Forge](https://github.com/0xtlt/forge) wraps Cargo with its own codegen backend and a shared build store. You don't need it: every `cargo` command in these docs works as written. If you use it for local builds:

- Run `forge build`, `run`, `test`, `check`, or `clippy` with the same flags as `cargo`.
- Replace `cargo xtask …` with `forge run --locked -p xtask -- …`. `forge xtask` and `forge nextest` silently use plain Cargo.
- Forge supports only exact Rust versions, so run `forge doctor` after `rust-toolchain.toml` changes.
- Use plain Cargo for app bundles and packages (`cargo xtask macos …`). CI and releases use it too.

## Verification expectations

In your PR description, describe how you verified the change and what you observed. "Tests pass" alone is not enough.

1. Run formatting, lints, repository checks, and tests covering your change:
   ```sh
   cargo fmt --all --check
   cargo clippy --workspace --all-targets --locked -- -D warnings
   cargo xtask arch
   cargo xtask refusals
   cargo xtask skills
   ./scripts/check-docs-sync.sh
   cargo nextest run --workspace --locked   # or scoped to the crate(s) you changed
   ```
2. **Desktop UI changes:** Run `cargo xtask verify --changed` (see [docs/agent-verification.md](./docs/agent-verification.md)) and include clear before/after screenshots uploaded directly to the PR description. Do not commit PR-only screenshots.
3. **AI-assisted contributions:** If a coding agent helped write your PR, note that in the PR description and make sure you personally reviewed, understood, and tested the final diff.

## Security issues

Do not open a public issue or PR for security vulnerabilities. Follow [SECURITY.md](./SECURITY.md) to report them privately.

## Forks and branding

Kitling's source code is [MIT-licensed](./LICENSE), which does not cover the Kitling name, wordmark, fox artwork, or app icon. If you distribute a fork or custom build, use your own branding and state clearly that it is unofficial. See [TRADEMARK.md](./TRADEMARK.md).
