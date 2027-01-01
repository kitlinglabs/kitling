# Release guide

How to assemble local macOS bundles and cut signed, notarized public releases.

## Local bundle and package

```console
cargo xtask macos bundle    # build and assemble target/Kitling.app
cargo xtask macos verify    # verify the bundle
cargo xtask macos package   # bundle, then write a DMG and a dSYM ZIP under target/
```

Notes:

- Bundles use the `dist` profile (release with whole-program LTO: a smaller app for a slower build) unless `KITLING_PROFILE=debug` is set. Binaries land in `target/dist/`.
- `cargo xtask macos bundle` builds with `--no-default-features` to precompile Metal shaders, which requires Xcode's Metal toolchain (`xcodebuild -downloadComponent MetalToolchain`).
- Local bundles are stamped `ai.kitling.desktop.dev` and ad-hoc signed when `codesign` is available. Set `KITLING_SKIP_CODESIGN=1` to skip signing.
- Use `target/Kitling-<version>-macos-dSYM.zip` with `atos` to symbolicate crash reports.

Launch a local bundle against a scratch Library and scratch harness folders. Without `KITLING_HARNESS_HOME` it refuses to start, since the scratch Library would be delivered into your own `~/.claude`, `~/.codex` and other harness folders:

```console
open -n --env KITLING_HARNESS_HOME=/tmp/kitling-harness-home \
  target/Kitling.app --args --data-dir /tmp/kitling-library
```

## Cutting a GitHub Release

[release.yml](../.github/workflows/release.yml) first runs the CI workflow, then builds on a Blacksmith macOS runner (Apple Silicon / ARM64 only; no Intel builds):

1. Signs `Kitling.app`, its bundled `kitling` helper, and the DMG with a Developer ID Application certificate (`KITLING_BUNDLE_IDENTITY=production` + `KITLING_SIGNING_IDENTITY`).
2. Notarizes and staples the DMG with `xcrun notarytool` / `xcrun stapler`, then verifies it with `spctl`.
3. Signs the DMG and `SHA256SUMS` with `minisign`.
4. Publishes the ARM64 DMG, `SHA256SUMS`, and `.minisig` signatures to GitHub Releases using `GITHUB_TOKEN`, tagging the commit that was built. A manual publish fails if the version's release already exists.

To cut a release, bump the workspace `version` in [Cargo.toml](../Cargo.toml), push that commit, and push a matching `v`-prefixed tag (the workflow fails if the tag disagrees with `Cargo.toml`):

```console
git tag v0.3.0
git push origin v0.3.0
```

### Dry-run hosted build

Run the `Release` workflow manually via `workflow_dispatch` with **"Publish a GitHub Release after the build succeeds"** unchecked. The workflow uploads the signed, notarized DMG, checksums, and `.minisig` signatures as a workflow artifact, plus the dSYM as a separate 90-day artifact.

### Required GitHub Actions secrets

- `APPLE_CERTIFICATE_P12_BASE64`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`
- `APPLE_NOTARY_KEY_P8_BASE64`, `APPLE_NOTARY_KEY_ID`, `APPLE_NOTARY_ISSUER_ID`
- `MINISIGN_SECRET_KEY`, `MINISIGN_PASSWORD`
