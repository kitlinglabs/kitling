# Vendored accesskit_macos with VoiceOver fixes

GPUI exposes its accessibility tree on macOS through AccessKit's `accesskit_macos` adapter. Kitling
vendors it with one patch so VoiceOver reads headings and announces alerts and status lines:

- [accesskit_macos/](./accesskit_macos): `accesskit_macos` 0.26.3

The `[patch.crates-io]` table in the root [Cargo.toml](../../Cargo.toml) points the crate at this
directory, so `gpui-pre-macos` uses it. `patches/` is in `[workspace] exclude`, so `cargo fmt`,
clippy and workspace tests skip it. [PATCHED.md](./PATCHED.md) lists the upstream version,
checksum and every changed file. [0001-voiceover-fixes.patch](./0001-voiceover-fixes.patch) is the
diff from the pristine crate.

Check the graph with:

```sh
cargo tree -i accesskit_macos     # must print patches/accesskit_macos/accesskit_macos
cargo tree -d | grep accesskit    # no accesskit crate in two versions
```

## Run the vendored tests

The crate builds on its own, with the `Cargo.lock` it was published with. Keep its build under
Kitling's `target/` so it is removed with the rest:

```sh
CARGO_TARGET_DIR=target/vendored-accesskit-macos \
  cargo test --manifest-path patches/accesskit_macos/accesskit_macos/Cargo.toml
```

## Bump accesskit_macos

Bump it only when `gpui-pre-macos` requires a newer version. Then:

1. Download and unpack the pristine crate outside the repository:

   ```sh
   V=0.26.4   # the version gpui-pre-macos now requires
   WORK=$(mktemp -d)
   mkdir -p "$WORK/a"
   curl -sSfL "https://static.crates.io/crates/accesskit_macos/accesskit_macos-$V.crate" \
     -o "$WORK/accesskit_macos-$V.crate"
   shasum -a 256 "$WORK/accesskit_macos-$V.crate"
   tar -xzf "$WORK/accesskit_macos-$V.crate" -C "$WORK"
   mv "$WORK/accesskit_macos-$V" "$WORK/a/accesskit_macos"
   cp -R "$WORK/a" "$WORK/b"
   ```

2. Re-apply the patch to the copy and resolve any rejected hunks by hand, dropping what upstream
   has fixed:

   ```sh
   (cd "$WORK/b" && git apply --reject -p1 "$OLDPWD/patches/accesskit_macos/0001-voiceover-fixes.patch")
   ```

3. Replace the vendored directory and regenerate the patch:

   ```sh
   rm -rf patches/accesskit_macos/accesskit_macos
   cp -R "$WORK/b/accesskit_macos" patches/accesskit_macos/
   (cd "$WORK" && git diff --no-index --no-prefix a b) > patches/accesskit_macos/0001-voiceover-fixes.patch
   ```

4. Update [PATCHED.md](./PATCHED.md) (version, checksum, changed files), refresh the lockfile
   (`cargo update -p accesskit_macos`), run the vendored tests, and check a heading and a toast
   with VoiceOver.
