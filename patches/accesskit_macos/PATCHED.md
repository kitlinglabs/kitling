# Vendored accesskit_macos

| Crate | Upstream | crates.io SHA-256 (`.crate`) |
| --- | --- | --- |
| `accesskit_macos` | 0.27.2, `platforms/macos` of `AccessKit/accesskit@f3026222559c7f5f46d8f25cb7404de68eb149f0` | `123828ceeec755b05255e3976cb0852993202de98a0626c97dd8d34246991f84` |

The directory is the unpacked `.crate` from crates.io, unchanged apart from the files below. The
package name and version stay 0.27.2, so the root `[patch.crates-io]` table replaces the registry
crate for `gpui-pre-macos`.

## Files changed

[0001-voiceover-fixes.patch](./0001-voiceover-fixes.patch) is the full diff against the pristine
crate (`a/` is pristine, `b/` is vendored; apply with `-p1`).

- `src/node.rs`: `Role::Heading` maps to `AXHeading` instead of `AXGroup`, so VoiceOver reads
  headings as headings and its rotor lists them. Test `a_heading_is_an_ax_heading`.

Upstream 0.27 announces a live region by its label as well as its value, so the earlier
`src/event.rs` fix (toasts and status lines, which GPUI names with a label, were never spoken) is
no longer patched.

## Running the vendored tests

The crate is a `[patch]` target, not a workspace member, so CI doesn't run its tests. See
[README.md](./README.md#run-the-vendored-tests).
