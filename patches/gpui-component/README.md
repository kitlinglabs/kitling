# Vendored gpui-component with accessibility hooks

Kitling uses `gpui-component` (GPUI Kit) v0.12.0. Two of its crates are vendored here with the
few hooks Kitling cannot build on Kit's public API (test observation, stacked dialogs, toast and
dialog layout fixes, table and field labels). What Kitling can build on public API lives in
`crates/desktop-ui/src/primitives/` instead:

- [gpui-component/](./gpui-component): `gpui-component` 0.12.0 (styled components)
- [gpui-base/](./gpui-base): `gpui-base` 0.12.0 (unstyled behavior primitives)

The `[patch."https://github.com/longbridge/gpui-kit"]` table in the root
[Cargo.toml](../../Cargo.toml) points both crates at these directories. `patches/` is in
`[workspace] exclude`, so `cargo fmt`, clippy, and workspace tests skip them; the
[Cargo.toml](./Cargo.toml) here is only the workspace root they inherit `edition`, dependencies,
and lints from. [PATCHED.md](./PATCHED.md) lists the upstream revision and every changed file.
[0001-accessibility-hooks.patch](./0001-accessibility-hooks.patch) is the diff from the pristine
crates.

The patch also adds one Cargo feature to `gpui-component`, off by default: `theme-watch`, which
makes `notify` optional so Kitling compiles only its own `notify` 8. Nothing in the repository
enables it. [PATCHED.md](./PATCHED.md#features) explains it and why `lsp-types` stays a required
dependency.

Upstream pull requests: not yet submitted. The patch is written to be split into one pull request
per widget, following upstream's CONTRIBUTING.md (one change per pull request, existing builder
style, tests beside the code).

Check the graph with:

```sh
cargo tree -i gpui-base           # must print patches/gpui-component/gpui-base
cargo tree -i gpui-component      # must print patches/gpui-component/gpui-component
cargo tree -d | grep -E '^gpui'   # no gpui-component crate twice
cargo tree -p kitling -e normal -i notify   # one version, Kitling's own
```

Check that the gated code still compiles with the features on (this resolves the vendored
workspace on its own, with the patched GPUI from its `[patch.crates-io]`, and leaves an untracked
`patches/gpui-component/Cargo.lock`; delete it):

```sh
cargo check --manifest-path patches/gpui-component/gpui-component/Cargo.toml --all-features
```

## Bump gpui-component

1. Check out the new tag outside the repository and copy the pristine crates twice:

   ```sh
   TAG=v0.12.1
   WORK=$(mktemp -d)
   git clone --depth 1 --branch "$TAG" https://github.com/longbridge/gpui-kit "$WORK/src"
   git -C "$WORK/src" rev-parse HEAD            # the new rev
   mkdir -p "$WORK/a"
   cp -R "$WORK/src/crates/component" "$WORK/a/gpui-component"
   cp -R "$WORK/src/crates/base" "$WORK/a/gpui-base"
   rm -rf "$WORK/a/gpui-base/examples"
   cp -R "$WORK/a" "$WORK/b"
   ```

2. Re-apply the patch to the copy and resolve any rejected hunks by hand:

   ```sh
   (cd "$WORK/b" && git apply --reject -p1 "$OLDPWD/patches/gpui-component/0001-accessibility-hooks.patch")
   ```

   Drop the hunks upstream has merged. Compare `$WORK/src/Cargo.toml`'s `[workspace.dependencies]`
   and `[workspace.lints]` with [Cargo.toml](./Cargo.toml) and copy any new entry the two crates use.

3. Replace the vendored directories and regenerate the patch:

   ```sh
   rm -rf patches/gpui-component/gpui-component patches/gpui-component/gpui-base
   cp -R "$WORK/b/gpui-component" "$WORK/b/gpui-base" patches/gpui-component/
   (cd "$WORK" && git diff --no-index --no-prefix a b) > patches/gpui-component/0001-accessibility-hooks.patch
   ```

4. Set the new `rev` for every `gpui-component` git dependency in the root
   [Cargo.toml](../../Cargo.toml) and in [Cargo.toml](./Cargo.toml) here, and the new `version` in
   both files if it changed. If the tag moves GPUI to a new `gpui-pre`, bump
   [patches/gpui-pre](../gpui-pre/README.md) in the same change. Then:

   ```sh
   cargo update -p gpui-component -p gpui-base -p gpui-kit-assets -p gpui-fps
   cargo tree -i gpui-base
   cargo tree -d | grep -E '^gpui'
   ```

5. Refresh the agent guides from the new revision, then check
   `.claude/skills/kitling-gpui/references/kitling-mapping.md` against the new tag (renamed
   `gpui_kit::` paths, new test helpers, hooks this patch no longer needs):

   ```sh
   .claude/skills/kitling-gpui/scripts/sync-upstream.sh
   ```

6. Update [PATCHED.md](./PATCHED.md), run the vendored tests (below), the workspace checks from
   CI, and open the app to check the sidebar, settings, menus, and focus rings.

## Run the vendored tests

The lib tests need files from elsewhere in the upstream repository, and the observation-based
assertions need `--features test-support`, which Cargo refuses for crates outside the workspace.
Run them from a throwaway workspace that mirrors the upstream layout:

```sh
REPO=$PWD
REV=7fa360ad951364126c9d76b4842e2765b054c19f
T=$(mktemp -d)
git clone --quiet https://github.com/longbridge/gpui-kit "$T/upstream"
git -C "$T/upstream" checkout --quiet "$REV"
mkdir -p "$T/crates/assets/assets" "$T/themes" "$T/examples/fixtures"
cp -R patches/gpui-component/gpui-component "$T/crates/component"
cp -R patches/gpui-component/gpui-base "$T/crates/base"
cp -R "$T/upstream/crates/assets/assets/icons" "$T/crates/assets/assets/"
cp "$T/upstream/themes/aurora.json" "$T/themes/"
cp "$T/upstream/examples/fixtures/test.md" "$T/examples/fixtures/"
cp "$T/upstream/README.md" Cargo.lock rust-toolchain.toml "$T/"
sed -e 's#members = \["gpui-base", "gpui-component"\]#members = ["crates/base", "crates/component"]#' \
    -e 's#{ path = "gpui-base"#{ path = "crates/base"#' \
    -e "s#{ path = \"../gpui-pre/#{ path = \"$REPO/patches/gpui-pre/#" \
    patches/gpui-component/Cargo.toml > "$T/Cargo.toml"
cd "$T"
cargo test -p gpui-base -p gpui-component --lib
cargo test -p gpui-base -p gpui-component --lib --features gpui-component/test-support,gpui-base/test-support
cargo clippy -p gpui-base -p gpui-component --lib --tests -- -D warnings
cd "$REPO"
```

The manifest's `[patch.crates-io]` lines (pointed at the repository by the last `sed`) make the
throwaway build use the same patched GPUI as Kitling; `gpui-base` needs it for
`Window::focus_within`. To reuse Kitling's build cache, also copy its
`[profile.dev.package."*"]` section and point `CARGO_BUILD_BUILD_DIR` at the same build
directory.
