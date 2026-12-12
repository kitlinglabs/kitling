# Vendored gpui-pre crates

| Crate | Upstream | crates.io SHA-256 (`.crate`) |
| --- | --- | --- |
| `gpui-pre` | 0.3.15, snapshot of `zed-industries/zed@a36d4850f3c087bfef8a3552e2e15d72d97efdf4` | `933811cd383807da1024c6804f7edc070075d2459c36b2f6981e159f11407086` |
| `gpui-pre-macos` | 0.3.15, same snapshot | `2549aa2c7e494f6ddf9338c2773756aab7dc1770b3c13cb7e017a48c9e240d70` |

Each directory is the unpacked `.crate` from crates.io, unchanged apart from the files below. The
package names and versions stay `=0.3.15`, so the root `[patch.crates-io]` table replaces the
registry crates for every consumer (`gpui-component`, `gpui-kit-assets`, `gpui-fps`,
`gpui-pre-platform`, `gpui-updater-pre`, and Kitling).

## Files changed

[0001-sidebar-background.patch](./0001-sidebar-background.patch) is the full diff against the
pristine crates (`a/` is pristine, `b/` is vendored).

- `gpui-pre/src/platform.rs`: adds `WindowBackgroundAppearance::Sidebar` and `Sheet`, the
  `WindowBackgroundAppearance::effective(sidebar_supported)` fallback to `Opaque`, and the
  `window_background_appearance_tests` module; `WindowKind::Sheet(SheetOptions)` and
  `PlatformWindow::{present_sheet, begin_sheet_dismiss}` for native macOS
  sheets; and `constrain_to_screen` on `WindowOptions` (default `true`) and `WindowParams`,
  whether the platform may move and shrink the window to fit the screen.
- `gpui-pre/src/window.rs`: adds `Window::background_appearance()`, which returns the effective
  appearance the platform chose, `Window::sheet_parent()` / `Window::attached_sheet(&App)`, and
  `Window::focus_within(&FocusHandle)`, whether the element tracking the handle is focused or
  contains focus in the most recently drawn frame. Unlike `FocusHandle::contains_focused` called
  while painting, it reads the frame as drawn, so a control inside a cached view that was not
  painted again reports current focus (`gpui-base`'s `test_support` snapshots and `gpui-verify`
  read focus through it). Passes `constrain_to_screen` to the platform.
- `gpui-pre/src/app/visual_test_context.rs`: `open_offscreen_window` opens its window with
  `constrain_to_screen: false`, so a `cargo xtask verify` frame keeps its size on a display
  smaller than it (a 1024x768 CI runner).
- `gpui-pre/src/elements/div.rs`: adds `StatefulInteractiveElement::aria_hidden(bool)` and the
  `AriaProperties::hidden` it sets, written to the accessibility node as `hidden`, which takes an
  element and everything inside it out of the accessibility tree (Kitling hides its window
  content behind an open dialog with it).
- `gpui-pre/src/window/a11y.rs`, `window/a11y/debug.rs`, `window.rs`: test hooks
  (`test-support`): `Window::force_a11y_active_for_tests`, which turns accessibility on as a
  connected screen reader does, and `last_a11y_tree`, the last tree update built. A cached view
  that hits its cache is not painted, so upstream drops its accessibility nodes from that frame;
  Kitling draws its cached panes uncached while accessibility is active instead
  (`desktop_ui::primitives::cached_view::cached_unless_a11y`).
- `gpui-pre/src/platform.rs`, `gpui-pre/src/app.rs`, `gpui-pre/src/platform/test/platform.rs`,
  `gpui-pre/src/app/test_context.rs`: adds `Platform::on_system_notification_undeliverable`
  (default: never called) and `App::on_system_notification_undeliverable`, the handler that
  receives each notification `show_system_notification` could not deliver, on the main thread
  and never inside the `show_system_notification` call, so the app can show it in a window
  instead. The test platform hands a notification posted with no app identity to it from a
  foreground task, matching when it records notifications; one test covers it.
- `gpui-pre/src/app.rs`, `gpui-pre/src/platform/test/platform.rs`,
  `gpui-pre/src/platform/test/window.rs`, `gpui-pre/src/app/test_context.rs`: raises
  `SHUTDOWN_TIMEOUT` from 200 ms to 2,500 ms so background quit drains (CLI IPC socket drain and
  eval child process teardown) can complete cleanly before GPUI cuts off `on_app_quit` futures;
  adds `attached_sheets` tracking, `App::attached_sheet`, `App::sheet_parent`,
  `App::sheets_above` and `App::topmost_sheet` (which read only app state, so they work while a
  window is leased), `App::remove_sheet` (with deferred `pending_window_removals` for re-entrant
  dismissal while a sheet window is leased), deferred sheet presentation after first draw
  (`present_sheet`), animated sheet dismissal (`begin_sheet_dismiss`; the sheet stays in its slot
  until the completion handler calls `finalize_removed_window`), parent-close cascade (a leased
  sheet closes when its update ends), `TestPlatform` sheet active-window restoration,
  `TestAppContext::{defer_sheet_dismissals, complete_sheet_dismissals}` (the test platform
  dismisses sheets asynchronously, as macOS does), and `VisualTestContext` keystroke routing to
  the topmost attached sheet. Two tests cover the deferred dismissal and the leased-sheet cascade.
- `gpui-pre/src/platform.rs`, `gpui-pre-macos/src/window.rs`: `WindowCreationStep`,
  `set_window_creation_observer` and `report_window_creation_step`; the macOS window reports
  renderer ready, ordered front, and its first display link, which Kitling records as
  performance milestones.
- `gpui-pre-macos/src/window.rs`: the AccessKit adapter attaches to `GPUIView`
  (`SubclassingAdapter::new` on the native view), the window's first responder, instead of the
  content view (`SubclassingAdapter::for_window`). AppKit resolves `AXFocusedUIElement` through
  the first responder, so the window, not the focused control, was reported as focused.
- `gpui-pre-macos/src/window.rs`: replaces the `blurred_view` slot with one `background_effect`
  slot (`Blurred`, `Sidebar`, or `Sheet`). `Sidebar` installs an `NSVisualEffectView` with
  material `Sidebar` and `Sheet` installs material `Sheet` (falling back to `Opaque` when
  installation fails), blending `BehindWindow`, state
  `FollowsWindowActiveState`, width and height autoresizing, positioned below the content view.
  Adds `SHEET_CLASS` (`GPUISheet`, an `NSPanel` subclass opened `Titled | FullSizeContentView`,
  plus `Resizable` when asked, with `canBecomeMainWindow` `NO`), `WindowKind::Sheet` parent
  lookup, a `SheetState` per window (detached, offscreen, presented, dismissing), deferred
  `beginSheet:completionHandler:`, animated `endSheet:` (only when the parent's `attachedSheet`
  is this window), offscreen verify guard, and `active_window` support for sheet windows. Overrides
  `constrainFrameRect:toScreen:` in the window and panel classes: a window opened with
  `constrain_to_screen: false` (an `unconstrainedToScreen` ivar, set before
  `initWithContentRect:`) keeps its frame; every other window gets AppKit's.
- `gpui-pre-macos/src/platform.rs`, `gpui-pre-macos/src/system_notifications.rs`: implements
  `on_system_notification_undeliverable`. Outside an app bundle every notification goes to it.
  Authorization is an `Authorization` state machine owned by the notification worker thread
  (unrequested, pending with the notifications waiting for the answer, granted, unavailable): the
  first post asks for authorization and waits, later ones wait too (a newer one with the same tag
  replaces the older; dismissing a tag drops it), and the completion handler sends the answer to
  the worker as `NotificationCommand::Authorized`. Granted posts the waiting notifications and
  every later one; denied or failed (unsigned and ad-hoc signed builds get "notifications not
  allowed", logged once at `info`) hands them, and every later one, to the undeliverable handler
  on the main thread (`CenterEvent::Undeliverable`, through the same channel as responses). Adds
  three unit tests for the state machine and one for the no-bundle path.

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
