# Kitling desktop

The native GPUI app (`kitling` package). The Cargo binary is `kitling-desktop`; the bundle
executable is `Kitling`. It opens the local SQLite Library (`workspace.db`) through the GPUI-free
`runtime` crate, hosts the `kitling` CLI socket, and handles portable packages at an explicit
boundary. For run, validate, bundle, and release commands, see
[docs/development.md](../../docs/development.md) and [docs/release.md](../../docs/release.md).
For architecture and storage invariants, see
[01-architecture.md](../../docs/internals/01-architecture.md) and
[02-storage-and-schema.md](../../docs/internals/02-storage-and-schema.md).

## Development FPS monitor

The `dev-fps` feature adds an FPS monitor. Pass the feature before Cargo's `--`:

```sh
KITLING_HARNESS_HOME=/tmp/kitling-harness-home \
  cargo run --locked -p kitling --features dev-fps -- --data-dir /tmp/kitling-library
```

Toggle it with Command-Option-F or **View > FPS Monitor**.

## Build notes

- The default `runtime-shaders` feature compiles the Metal shaders at launch, so dev and CI builds
  don't need Xcode's separately downloaded Metal compiler. `cargo xtask macos bundle` builds
  release bundles with `--no-default-features`, which precompiles the shaders and needs that
  toolchain (`xcodebuild -downloadComponent MetalToolchain`).
- `cargo xtask macos bundle` assembles `target/Kitling.app` from `macos/Info.plist`,
  `macos/icon.icns`, and `macos/resources/` if it exists. Release signing uses `macos/Kitling.entitlements`.
- GPUI and `gpui-component` are vendored with small patches. See
  [patches/gpui-pre/README.md](../../patches/gpui-pre/README.md) and
  [patches/gpui-component/README.md](../../patches/gpui-component/README.md) (the patched widgets
  are listed in its [PATCHED.md](../../patches/gpui-component/PATCHED.md)). The accessibility
  tests read rendered roles and names through gpui-component's `test-support` feature, enabled for
  tests only.

## Visual system

[`crates/desktop-ui/src/theme.json`](../../crates/desktop-ui/src/theme.json) is the source of truth
for the light and dark tokens. In renderers, use semantic tokens from `cx.theme()`, not local hex
colors. For design guidance, see [design-system.md](../../docs/internals/design-system.md). For
component conventions, see [crates/desktop-ui/README.md](../../crates/desktop-ui/README.md).
