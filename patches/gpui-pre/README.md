# Vendored GPUI (gpui-pre) with the sidebar-background patch

Kitling gets GPUI from crates.io as the `gpui-pre-*` snapshot crates, the same ones
`gpui-component` depends on. Two of them are vendored here with one patch. It adds the macOS
`NSVisualEffectView` sidebar backdrop (`WindowBackgroundAppearance::Sidebar`), and the hooks
that accessibility and `cargo xtask verify` rely on: `StatefulInteractiveElement::aria_disabled`,
which marks a control disabled for assistive technology, `aria_hidden`, which hides a subtree
from it (the window behind a dialog), `Window::focus_within`, which reads
focus from the frame as drawn (so a control inside a cached view reports it too), and
`WindowOptions::constrain_to_screen`, which lets verify's offscreen windows keep their size on a
display smaller than them:

- [gpui-pre/](./gpui-pre): `gpui-pre` 0.3.15
- [gpui-pre-macos/](./gpui-pre-macos): `gpui-pre-macos` 0.3.15

The `[patch.crates-io]` table in the root [Cargo.toml](../../Cargo.toml) points both crates at
these directories, so everything in the graph uses them. They are listed in `[workspace] exclude`,
so `cargo fmt`, clippy and workspace tests skip them. [PATCHED.md](./PATCHED.md) lists the upstream
versions, checksums and every changed file. [0001-sidebar-background.patch](./0001-sidebar-background.patch)
is the diff from the pristine crates.

`apps/desktop` has a test, `vendored_gpui_pre_patch_provides_the_sidebar_backdrop` in
`src/presentation/shell/app_window.rs`, that stops compiling if the patch isn't in effect.

Check the graph with:

```sh
cargo tree -i gpui-pre          # must print patches/gpui-pre/gpui-pre
cargo tree -i gpui-pre-macos    # must print patches/gpui-pre/gpui-pre-macos
cargo tree -d | grep -E '^gpui' # no gpui crate in two versions
```

## Bump gpui-pre

`gpui-component` pins every `gpui-pre-*` crate to an exact version (`=0.3.x`). Bump gpui-pre only
together with a `gpui-component` release that requires the new version. Then:

1. Download and unpack the pristine crates outside the repository:

   ```sh
   V=0.3.7   # the version gpui-component now requires
   WORK=$(mktemp -d)
   mkdir -p "$WORK/a"
   for c in gpui-pre gpui-pre-macos; do
     curl -sSfL "https://static.crates.io/crates/$c/$c-$V.crate" -o "$WORK/$c-$V.crate"
     shasum -a 256 "$WORK/$c-$V.crate"
     tar -xzf "$WORK/$c-$V.crate" -C "$WORK"
     mv "$WORK/$c-$V" "$WORK/a/$c"
   done
   # Not part of the vendored copy (see PATCHED.md), so not part of the diff either.
   rm -f "$WORK/a/gpui-pre/examples/image/black-cat-typing.gif"
   cp -R "$WORK/a" "$WORK/b"
   ```

2. Re-apply the patch to the copy and resolve any rejected hunks by hand:

   ```sh
   (cd "$WORK/b" && git apply --reject -p1 "$OLDPWD/patches/gpui-pre/0001-sidebar-background.patch")
   ```

   Search the new sources for new exhaustive matches on `WindowBackgroundAppearance` in both
   crates, and handle `Sidebar` there.

3. Replace the vendored directories and regenerate the patch:

   ```sh
   rm -rf patches/gpui-pre/gpui-pre patches/gpui-pre/gpui-pre-macos
   cp -R "$WORK/b/gpui-pre" "$WORK/b/gpui-pre-macos" patches/gpui-pre/
   (cd "$WORK" && git diff --no-index --no-prefix a b) > patches/gpui-pre/0001-sidebar-background.patch
   ```

4. Update [PATCHED.md](./PATCHED.md) (version, snapshot commit from
   `[package.metadata.gpui-pre]` in `gpui-pre/Cargo.toml`, checksums, changed files).
5. Set `gpui` and `gpui_platform` in [apps/desktop/Cargo.toml](../../apps/desktop/Cargo.toml) to
   the new `=` version, bump the `gpui-component` `rev`, then refresh the lockfile and commit it:

   ```sh
   cargo update -p gpui-pre -p gpui-pre-macos -p gpui-component
   cargo tree -i gpui-pre
   cargo tree -d | grep -E '^gpui'
   ```

6. Run the vendored tests (below), the workspace checks from CI, and open the app to check the
   sidebar backdrop.

If `gpui-pre-macos` stops being the crate that owns the macOS window, vendor the crate that does,
and add it to `[patch.crates-io]`.

## Run the vendored tests

The published lib tests need two fonts from Zed's monorepo and `--features`, which Cargo refuses
for crates outside the workspace. Run them from a throwaway workspace:

```sh
REPO=$PWD
T=$(mktemp -d)
mkdir -p "$T/crates" "$T/assets/fonts/ibm-plex-sans" "$T/assets/fonts/lilex"
cp -R patches/gpui-pre/gpui-pre patches/gpui-pre/gpui-pre-macos "$T/crates/"
cp Cargo.lock rust-toolchain.toml "$T/"
Z=https://raw.githubusercontent.com/zed-industries/zed/a36d4850f3c087bfef8a3552e2e15d72d97efdf4/assets/fonts
curl -sSfL "$Z/ibm-plex-sans/IBMPlexSans-Regular.ttf" -o "$T/assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf"
curl -sSfL "$Z/lilex/Lilex-Regular.ttf" -o "$T/assets/fonts/lilex/Lilex-Regular.ttf"
cat > "$T/Cargo.toml" <<'EOF'
[workspace]
resolver = "2"
members = ["crates/gpui-pre", "crates/gpui-pre-macos"]

[patch.crates-io]
gpui-pre = { path = "crates/gpui-pre" }
gpui-pre-macos = { path = "crates/gpui-pre-macos" }
EOF
# The published crate's tests import `util_macros::perf` without declaring it; stand in for it.
mkdir -p "$T/crates/util_macros/src"
printf '[package]\nname = "util_macros"\nversion = "0.1.0"\nedition = "2024"\n\n[lib]\nproc-macro = true\n' > "$T/crates/util_macros/Cargo.toml"
cat > "$T/crates/util_macros/src/lib.rs" <<'RS'
use proc_macro::TokenStream;

#[proc_macro_attribute]
pub fn perf(_: TokenStream, item: TokenStream) -> TokenStream {
    let mut out: TokenStream = "#[test]".parse().expect("valid attribute");
    out.extend(item);
    out
}
RS
printf '\n[dev-dependencies.util_macros]\npath = "../util_macros"\n' >> "$T/crates/gpui-pre/Cargo.toml"
cd "$T"
cargo test -p gpui-pre --lib --features test-support
cargo test -p gpui-pre-macos --lib --features test-support,runtime_shaders
cd "$REPO"
```

Use the Zed commit from PATCHED.md for the font URLs.
