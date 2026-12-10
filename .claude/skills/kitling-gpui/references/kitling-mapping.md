# Translating GPUI Kit guides into Kitling code

The guides in `upstream/` target applications that depend on the `gpui-kit` umbrella crate.
Kitling depends on `gpui` (the patched `gpui-pre`), `gpui-component`, and `gpui-base` directly, so
every `gpui_kit::` path in those guides needs translating. The APIs behind the paths are the same
crates at the same revision unless a row below says otherwise.

## Crate paths

| Upstream guide | Kitling |
| --- | --- |
| `use gpui_kit::*;` | `use gpui::*;` (or named imports from `gpui`) |
| `gpui_kit::prelude::FluentBuilder` | `gpui::prelude::FluentBuilder` |
| `gpui_kit::component::…` | `gpui_component::…` |
| `gpui_kit::base::…` | `gpui_base::…` |
| `gpui_kit::assets::Assets` | `gpui_kit_assets::Assets`, wrapped by Kitling's `AppAssets` in `apps/desktop/src/main.rs` |
| `gpui_kit::platform` | `gpui_platform` |
| `gpui_kit::actions!(ns, [A, B])` | `gpui::actions!(ns, [A, B])`; app-wide actions live in `crates/desktop-features/src/actions.rs` |
| `gpui_kit::Global`, `gpui_kit::Role`, other GPUI types | the same name under `gpui::` |

## Application setup

| Upstream guide | Kitling |
| --- | --- |
| `gpui_kit::application()` | `gpui_platform::application()` in `apps/desktop/src/main.rs` |
| `gpui_kit::init(cx)` | `gpui_component::init(cx)`, which also initializes `gpui-base` |
| `gpui_kit::open_window(options, cx, build)` | `cx.open_window(options, …)` returning `gpui_component::Root::new(view, window, cx)`. Only the shell opens windows (`crates/desktop-features/src/shell/app_window.rs`); routes and features never do. |

`Root` is the first view of every window. Dialogs, sheets, notifications, and tooltips use its
layers through `gpui_component::WindowExt`; never add a second portal or focus system.

## Tests

| Upstream guide | Kitling |
| --- | --- |
| `#[gpui_kit::test]` | `#[gpui::test]` |
| `gpui_kit::TestAppContext` | `gpui::TestAppContext` |
| `gpui_kit::open_window` in a test | `cx.update(gpui_component::init);` then `cx.add_window_view(…)`, which returns the view and a `VisualTestContext` |
| `TestWindowExt::find`, `TestQueryExt` | `desktop_ui::rendered_node(window, id)` after `window.draw(cx).clear(cx)`; for scoped or repeated ids, `gpui_base::test_support::{find, find_all}` |
| `ElementSnapshot` | `gpui_base::test_support::ElementSnapshot` (same type) |
| `TestEventExt` key presses | `desktop_ui::press(cx, "enter")` for a keyboard click; `cx.simulate_keystrokes("cmd-s")` for bindings |
| `TestInput` typing | `cx.simulate_input("text")` on the focused input |
| `TestEventExt` clicks | `cx.simulate_click(position, Modifiers::none())`, with the position from `cx.debug_bounds("id")` |
| Pixel or layout review | a `cargo xtask verify` scenario (`kitling-verify` skill) |

Rules for what to assert and how to wait: `docs/testing.md`.

## APIs that exist only in Kitling's patched crates

Upstream guides never mention these; `patches/gpui-pre/PATCHED.md` and
`patches/gpui-component/PATCHED.md` describe each one. The most used:

- GPUI: `StatefulInteractiveElement::aria_hidden`, `Window::focus_within`,
  `WindowBackgroundAppearance::Sidebar`, `WindowOptions::constrain_to_screen`,
  `App::on_system_notification_undeliverable`.
- gpui-component: `Dialog::accessibility_label`, `WindowExt::close_dialog_by_focus` and
  `is_top_dialog`, `Notification::close_button_inline`, `SidebarMenuItem::id`,
  `SidebarGroup::show_label`, `Field::id` / `error` / `accessibility_label`,
  `TableHead` / `TableCell::accessibility_label`, `Checkbox::track_focus`.

Kitling's own public-API helpers that earlier patches provided (`RovingFocus`, `SettingRow`,
`ClaimActivationKeys`, `AnyInputStateExt`, observed status wrappers) live in
`crates/desktop-ui/src/primitives/`.

## Guidance Kitling replaces

- **Design Guides** (`gpui-kit-design-guides`): Kitling follows `docs/internals/design-system.md`, `theme.json`, and
  `crates/desktop-ui/README.md` instead.
- **gpui-kit.com and `llms.txt`**: they document the latest release; use the vendored source.
- **Upstream contribution rules** in the coding guides (public API sections in PR descriptions,
  `gpui-base` change restrictions): they govern the GPUI Kit repository, not Kitling. The state
  ownership, `ElementId`, builder-style, and naming rules still apply.
