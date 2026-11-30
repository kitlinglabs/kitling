# Kitling

Kitling is a local-first native macOS app, written in Rust with GPUI, for managing reusable AI
skills, agents, commands, prompts, and context across Claude Code, Codex, Cursor, OpenCode,
DeepSeek, and Pi; skills also reach Gemini CLI, GitHub Copilot, Cline, Kiro, Amp, and any app
added in Settings › Harnesses › Add a harness (or as a user-defined Harness spec). Agents and
scripts use the `kitling` CLI or `kitling mcp`.
The local Library is a `workspace.db` using `database-schema-v22`. Portable packages use the
schema-v5 contract. [architecture.md](./architecture.md) describes both.

- [architecture.md](./architecture.md): design, crates, and safety model
- [glossary.md](./glossary.md): domain vocabulary
- [vision.md](./vision.md): product direction
- [DESIGN.md](./DESIGN.md): visual design
- [apps/desktop/README.md](./apps/desktop/README.md): desktop app specifics
- [apps/cli/README.md](./apps/cli/README.md): the `kitling` CLI and MCP server

## Repository

- `apps/desktop`: the GPUI app (`kitling` package, Cargo bin `kitling-desktop`, bundled as
  `Kitling.app/Contents/MacOS/Kitling`)
- `apps/cli`: the `kitling` CLI and MCP server (`kitling-cli` package, bundled as
  `Kitling.app/Contents/Helpers/kitling`)
- `crates/`: `domain`, `engine`, `storage`, `harnesses`, `runtime`, `protocol`
- `xtask/`: macOS bundle and package, fixture, perf, and size tooling (`cargo xtask`)
- `scripts/`: tester installer and docs drift check
- `patches/`: vendored, patched GPUI ([README](./patches/gpui-pre/README.md)) and
  `gpui-component` ([README](./patches/gpui-component/README.md))

The website at `kitling.app`, account sign-in and the planned sync service are developed outside
this repository; [docs/personal-sync-plan.md](./docs/personal-sync-plan.md) (The service) is the
contract the desktop relies on. The website copies `crates/runtime/catalog/kitling-directory.json`
and the brand files in `apps/desktop/brand/`; tell the website's maintainers when either changes.

## Run locally

Requirements: macOS and the Rust toolchain pinned in [rust-toolchain.toml](./rust-toolchain.toml)
(`rustup` installs it automatically).

```console
mkdir -p /tmp/kitling-library
cargo run --locked -p kitling -- --data-dir /tmp/kitling-library
```

Without `--data-dir`, the app opens the Library on this Mac
(`~/Library/Application Support/Kitling/Library`), creating it on first launch.

The fixture library at `apps/desktop/tests/fixtures/library` is not checked in. Generate it from
`apps/desktop/tests/fixtures/library-source` with `cargo xtask fixtures`; edit the source, not the
database. Copy it before passing it to `--data-dir`, because opening it in place rewrites it.

`--data-dir` only chooses the Library. Kitling still finds and delivers to the harness folders in
your home (`~/.claude`, `~/.codex`, …), so a test Library writes its skills and commands into your
real tools. Point `KITLING_HARNESS_HOME` at a scratch home to keep them there:

```console
cargo xtask fixtures
cp -R apps/desktop/tests/fixtures/library /tmp/kitling-fixture
mkdir -p /tmp/kitling-fixture-home
KITLING_HARNESS_HOME=/tmp/kitling-fixture-home cargo run --locked -p kitling -- --data-dir /tmp/kitling-fixture
```

Besides the library and the install targets you choose, the app writes:

- preferences, user Harness specs (`harnesses/*.toml`), and the CLI socket (`run/kitling.sock`)
  under `~/Library/Application Support/Kitling`
- logs under `~/Library/Logs/Kitling` (override with `KITLING_LOG_DIR`)
- the account credential to the macOS Keychain
- a LaunchAgent, if launch at login is enabled

One runtime owns a Library at a time (`.kitling-runtime.lock`). While the app is open, the
`kitling` CLI sends requests through the app's socket so they share its write queue; otherwise it
opens the Library in process. Don't write to a Library from any other tool.

## Validate

```console
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

CI ([ci.yml](./.github/workflows/ci.yml)) runs these three on macOS, with tests under a throwaway
`HOME` so they can't reach real Harness folders, and runs `cargo deny check` on Linux.

`scripts/check-docs-sync.sh` checks documentation links and schema version names. CI doesn't run
it; run it locally. The Codex stop hook runs the same docs drift check. You have to trust new or
changed project hooks through Codex's `/hooks` command before they run.

## Build and package

```console
cargo xtask macos bundle    # build and assemble target/Kitling.app
cargo xtask macos verify    # verify the bundle
cargo xtask macos package   # bundle, then write a ZIP, a DMG, and a dSYM ZIP under target/
```

Bundles use the release profile unless `KITLING_PROFILE=debug` is set. Local bundles are stamped
`ai.kitling.desktop.dev` and ad-hoc signed when `codesign` is available. Set
`KITLING_SKIP_CODESIGN=1` to skip signing. Use `target/Kitling-<version>-macos-dSYM.zip` with
`atos` to symbolicate crash reports.

Launch a bundle against a specific library:

```console
open -n target/Kitling.app --args --data-dir /path/to/kitling-library
```

## Tester releases

[release.yml](./.github/workflows/release.yml) runs CI, then builds on one `macos-latest` runner.
It publishes Apple Silicon (ARM64) ZIP and DMG assets with SHA-256 checksums to the public
[kitling/releases](https://github.com/kitling/releases) repository, using the `RELEASES_TOKEN`
secret (a fine-grained token with Contents read and write on that repository only). It doesn't
publish Intel builds. The assets are unsigned and not notarized. Tester builds update themselves
from those GitHub Releases through `gpui-updater-pre`, which checks the published checksum.

To cut a release, set the workspace `version` in [Cargo.toml](./Cargo.toml), push that commit,
then push a matching tag. The workflow fails if the tag doesn't match the Cargo version:

```console
git tag v0.1.0
git push origin v0.1.0
```

To test the hosted build without publishing, run the `Tester Release` workflow manually and
leave "Publish a GitHub Release after the build succeeds" unchecked. The workflow uploads the
ZIPs, DMGs, and checksums as a workflow artifact, and the dSYM as a separate artifact.

Testers install with [scripts/install-kitling-tester.sh](./scripts/install-kitling-tester.sh):

```console
chmod +x install-kitling-tester.sh
./install-kitling-tester.sh
```

The script downloads the latest release ZIP for the Mac's architecture and verifies its checksum.
After confirmation, it installs `Kitling.app` to `/Applications`, or to `~/Applications` when
`/Applications` isn't writable. It then removes the quarantine attribute and opens the app.

## Release signing

Before distributing beyond testers:

1. Generate a minisign key pair (`minisign -G`). Store the secret key and password as CI secrets,
   and sign `SHA256SUMS` and the assets in the release workflow.
2. Embed the public key in the app, and switch
   [updater.rs](./crates/desktop-app/src/updater.rs) from `Verification::Checksum` to
   `Verification::Strict`.
3. Add a Developer ID Application certificate (`.p12` and password) as CI secrets, and import it
   into a temporary keychain. Build with
   `KITLING_SIGNING_IDENTITY="Developer ID Application: <Name> (<TEAMID>)"` and
   `KITLING_BUNDLE_IDENTITY=production` instead of `KITLING_SKIP_CODESIGN=1`. The xtask then
   signs with `--options runtime --timestamp` and `apps/desktop/macos/Kitling.entitlements`.
4. Add App Store Connect API credentials (key ID, issuer ID, `.p8` key) as CI secrets. Before
   computing checksums, run `xcrun notarytool submit --wait` on the DMG, then
   `xcrun stapler staple`.

## Build cache

Each worktree builds into its own `target/` (final outputs and compiler intermediates), so
removing a worktree frees its build. For parallel agents or CI workers, give each one its own
target directory:

```console
CARGO_TARGET_DIR="${TMPDIR:-/tmp/}kitling-cargo-target-$AGENT_ID" \
CARGO_INCREMENTAL=0 \
cargo test --locked --workspace --all-targets
```

Before you delete build caches, stop any running Cargo processes.

## Dependencies and size

```console
cargo tree --locked -p kitling --duplicates
cargo tree --locked -p kitling --features dev-fps -e features
cargo build --locked -p kitling --timings
```

`cargo tree -d` must not show a `gpui` crate twice. For how GPUI and `gpui-component` are sourced,
patched and bumped, see [patches/gpui-pre/README.md](./patches/gpui-pre/README.md) and
[patches/gpui-component/README.md](./patches/gpui-component/README.md). For release-bundle size
reports, see [docs/performance.md](./docs/performance.md).
