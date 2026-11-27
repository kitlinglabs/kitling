# Vendored accesskit_macos

| Crate | Upstream | crates.io SHA-256 (`.crate`) |
| --- | --- | --- |
| `accesskit_macos` | 0.26.3, `platforms/macos` of `AccessKit/accesskit@c88605b96d04431f9c3c792464a0f2f253480e94` | `ce02dc63b43f0c9296af9ac946312a2dc8814427d7a64d2d600971dac55b6076` |

The directory is the unpacked `.crate` from crates.io, unchanged apart from the files below. The
package name and version stay 0.26.3, so the root `[patch.crates-io]` table replaces the registry
crate for `gpui-pre-macos`.

## Files changed

[0001-voiceover-fixes.patch](./0001-voiceover-fixes.patch) is the full diff against the pristine
crate (`a/` is pristine, `b/` is vendored; apply with `-p1`).

- `src/node.rs`: `Role::Heading` maps to `AXHeading` instead of `AXGroup`, so VoiceOver reads
  headings as headings and its rotor lists them. Test `a_heading_is_an_ax_heading`.
- `src/event.rs`: a live region announces its value, or, for an `Alert` or `Status` node without a
  value, its label (`live_region_text`), when it is added or its text changes. Upstream announced
  only nodes with a value, and GPUI names alerts and status lines with a label, so toasts and
  status lines were never spoken. A labelled node outside a live region is still silent. Tests
  `an_added_labelled_alert_queues_an_announcement` and
  `a_labelled_node_outside_a_live_region_is_not_announced`.

## Running the vendored tests

The crate is a `[patch]` target, not a workspace member, so CI doesn't run its tests. See
[README.md](./README.md#run-the-vendored-tests).
