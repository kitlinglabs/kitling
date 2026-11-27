# Vendored gpui-pre crates

| Crate | Upstream | crates.io SHA-256 (`.crate`) |
| --- | --- | --- |
| `gpui-pre` | 0.3.6, snapshot of `zed-industries/zed@bcf6582ce3500df93a8a39366640173e6786cea6` | `a0437c0b83e636a92bd1a39fa1d05fb632ae671289537497b35871ffbe231b84` |
| `gpui-pre-macos` | 0.3.6, same snapshot | `951d17e41a72067ad2d35c60e08a62e8ad7fa9400b41c802e26cfb459f6c05da` |

Each directory is the unpacked `.crate` from crates.io, unchanged apart from the files below. The
package names and versions stay `=0.3.6`, so the root `[patch.crates-io]` table replaces the
registry crates for every consumer (`gpui-component`, `gpui-kit-assets`, `gpui-fps`,
`gpui-pre-platform`, `gpui-updater-pre`, and Kitling).

## Files changed

[0001-sidebar-background.patch](./0001-sidebar-background.patch) is the full diff against the
pristine crates (`a/` is pristine, `b/` is vendored).

- `gpui-pre/src/platform.rs`: adds `WindowBackgroundAppearance::Sidebar`, the
  `WindowBackgroundAppearance::effective(sidebar_supported)` fallback to `Opaque`, and the
  `window_background_appearance_tests` module; and `constrain_to_screen` on `WindowOptions`
  (default `true`) and `WindowParams`, whether the platform may move and shrink the window to fit
  the screen.
- `gpui-pre/src/window.rs`: adds `Window::background_appearance()`, which returns the effective
  appearance the platform chose, and `Window::focus_within(&FocusHandle)`, whether the element
  tracking the handle is focused or contains focus in the most recently drawn frame. Unlike
  `FocusHandle::contains_focused` called while painting, it reads the frame as drawn, so an
  element a cached view replays reports current focus (`gpui-base`'s `test_support` snapshots
  and `gpui-verify` read focus through it). Passes `constrain_to_screen` to the platform.
- `gpui-pre/src/app/visual_test_context.rs`: `open_offscreen_window` opens its window with
  `constrain_to_screen: false`, so a `cargo xtask verify` frame keeps its size on a display
  smaller than it (a 1024x768 CI runner).
- `gpui-pre/src/elements/div.rs`: adds `StatefulInteractiveElement::aria_disabled(bool)` and the
  `AriaProperties::disabled` it sets, written to the accessibility node as `disabled`, so a
  control that is drawn but cannot act says so to assistive technology (`gpui-base`'s `Button`
  and `Switch` use it); and `aria_hidden(bool)`, written as `hidden`, which takes an element and
  everything inside it out of the accessibility tree (Kitling hides its window content behind an
  open dialog with it).
- `gpui-pre/src/window/a11y.rs`, `window/a11y/debug.rs`, `window/a11y/window_tests.rs` (new),
  `window.rs`, `element.rs`, `elements/div.rs`: accessibility for macOS screen readers.
  Every builder step (push, pop, leaf, bounds, focusable, active descendant) is appended to a
  per-frame history and action listeners to a per-frame list; `PrepaintStateIndex`/`PaintIndex`
  carry their lengths, and `reuse_prepaint`/`reuse_paint` replay a cached view's range (nodes
  cloned, listeners moved), so a cache hit keeps its nodes, ids, focus and actions. A frame drawn
  right after accessibility turns on redraws every cached view. Focus on an element without a
  node is reported on the innermost ancestor node; of several such elements tracking the focused
  handle, the innermost node wins, and an element's own node wins over any. An element with
  click listeners registers an
  accessibility Click that calls them with a keyboard `ClickEvent` (no hit test), unless it
  handles Click itself. `aria_has_popup`. `GlobalElementId::accesskit_node_id(_of)` is public.
  The debug JSON keys nodes by AccessKit id. Test hooks (`test-support`):
  `Window::force_a11y_active_for_tests`, `last_a11y_tree`, `dispatch_a11y_action`.
- `gpui-pre/src/platform.rs`, `gpui-pre/src/app.rs`, `gpui-pre/src/platform/test/platform.rs`,
  `gpui-pre/src/app/test_context.rs`: adds `Platform::on_system_notification_undeliverable`
  (default: never called) and `App::on_system_notification_undeliverable`, the handler that
  receives each notification `show_system_notification` could not deliver, on the main thread
  and never inside the `show_system_notification` call, so the app can show it in a window
  instead. The test platform hands a notification posted with no app identity to it from a
  foreground task, matching when it records notifications; one test covers it.
- `gpui-pre/src/platform.rs`, `gpui-pre-macos/src/window.rs`: `WindowCreationStep`,
  `set_window_creation_observer` and `report_window_creation_step`; the macOS window reports
  renderer ready, ordered front, and its first display link, which Kitling records as
  performance milestones.
- `gpui-pre/src/elements/div.rs`, `gpui-pre/src/gpui.rs`: `StatefulInteractiveElement::aria_live`
  and the `AriaProperties::live` it sets, written to the node as `live`; a `Role::Alert` with no
  `aria_live` is `Assertive`, every other role opts in (Kitling's status lines are `Polite`).
  `gpui::Live` is re-exported. One test.
- `gpui-pre/src/window/a11y.rs`, `gpui-pre/src/elements/div.rs`: each focusable record carries
  its element path (its `GlobalElementId`, or the id stack above it), and the "focused element
  has no accessibility node" log names that path. `A11y::set_focus` returns whether a node took
  focus, so the caller logs the miss with the path.
- `gpui-pre/src/elements/div.rs`: a `Div` with an id and an accessible label but no role (so it
  has no accessibility node and its label is never read) panics in `test-support` builds and
  logs one warning in other debug builds, naming the element and its source location.
- `gpui-pre/src/platform.rs`, `gpui-pre/src/window.rs`, `gpui-pre-macos/src/window.rs`:
  `NativeA11ySnapshot`/`NativeA11yElement`, `PlatformWindow::native_a11y_snapshot` (default
  `None`) and `Window::native_a11y_snapshot` (`test-support`): what the platform's
  accessibility API serves for the window. The macOS window asks its `GPUIView` through
  `NSAccessibility` (`accessibilityFocusedUIElement`, then `accessibilityChildren` down, each
  element's role, subrole, and title or label), as `VoiceOver` does; `gpui-verify` checks it
  (a dialog is an `AXWindow` with subrole `AXDialog`, so the subrole tells it from the window).
- `gpui-pre-macos/src/window.rs`: the AccessKit adapter attaches to `GPUIView`
  (`SubclassingAdapter::new` on the native view), the window's first responder, instead of the
  content view (`SubclassingAdapter::for_window`). AppKit resolves `AXFocusedUIElement` through
  the first responder, so the window, not the focused control, was reported as focused.
- `gpui-pre-macos/Cargo.toml`: enables the `NSVisualEffectView` feature of `objc2-app-kit`.
  (`Cargo.toml.orig` is the upstream workspace manifest and is left as published.)
- `gpui-pre-macos/src/window.rs`: replaces the `blurred_view` slot with one `background_effect`
  slot (`Blurred` or `Sidebar`). `Sidebar` installs an `NSVisualEffectView` with material
  `Sidebar`, blending `BehindWindow`, state `FollowsWindowActiveState`, width and height
  autoresizing, positioned below the content view. The view is removed when the appearance
  changes. If it can't be installed, the window falls back to `Opaque`. Adds three unit tests for
  the slot transitions and the fallback. Overrides `constrainFrameRect:toScreen:` in the window
  and panel classes: a window opened with `constrain_to_screen: false` (an `unconstrainedToScreen`
  ivar, set before `initWithContentRect:`) keeps its frame; every other window gets AppKit's.
- `gpui-pre-macos/src/platform.rs`, `gpui-pre-macos/src/system_notifications.rs`: implements
  `on_system_notification_undeliverable`. Outside an app bundle every notification goes to it.
  Authorization is an `Authorization` state machine on the main thread (unrequested, pending
  with the notifications waiting for the answer, granted, unavailable): the first post asks
  for authorization and waits, later ones wait too (a newer one with the same tag replaces the
  older; dismissing a tag drops it), and the completion handler sends the answer through the
  same channel as notification responses. Granted posts the waiting notifications and every
  later one; denied or failed (unsigned and ad-hoc signed builds get "notifications not
  allowed", logged once at `info`) hands them, and every later one, to the undeliverable
  handler. Adds three unit tests for the state machine.

`gpui-pre` and `gpui-pre-macos` have no other exhaustive `match` on `WindowBackgroundAppearance`.
The Linux, Windows and web backends are outside the macOS graph, so they are not vendored or
patched. Kitling ships only for macOS. A non-macOS build would need them patched too:
`gpui-pre-windows` matches the enum exhaustively in `set_background_appearance` and wouldn't
compile, and `gpui-pre-linux` would treat `Sidebar` as transparent instead of falling back to
`Opaque`. The old Zed patch (`effective(false)` in each backend) shows the fix.

## Running the vendored tests

These crates are `[patch]` targets, not workspace members, so CI doesn't run their tests. Their
published lib tests also need things the crates don't ship: `gpui-pre`'s `svg_renderer` tests
`include_bytes!` two fonts from Zed's monorepo (`../../../assets/fonts/...`), and both crates need
`--features test-support` (plus `runtime_shaders` for `gpui-pre-macos` without Xcode's Metal
toolchain). Cargo refuses `--features` for packages outside the workspace. To run them, see
[README.md](./README.md#run-the-vendored-tests).

## Removed from the vendored copy

- `gpui-pre/examples/image/black-cat-typing.gif` (4.3 MB). Only the `gif_viewer` and `opacity`
  examples load it at runtime; no library or test code references it. Restore it from the
  crates.io `.crate` if you need to run those examples.
