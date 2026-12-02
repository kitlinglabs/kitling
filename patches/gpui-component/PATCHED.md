# Vendored gpui-component crates

| Crate | Upstream | Directory |
| --- | --- | --- |
| `gpui-component` | 0.12.0, `crates/component` of `longbridge/gpui-kit` tag `v0.12.0` (`7fa360ad951364126c9d76b4842e2765b054c19f`) | [gpui-component/](./gpui-component) |
| `gpui-base` | 0.12.0, `crates/base` of the same revision | [gpui-base/](./gpui-base) |

Each directory is the upstream crate directory at that revision, unchanged apart from the files
below. The package names and versions stay `0.12.0`, so the root
`[patch."https://github.com/longbridge/gpui-kit"]` table replaces the git crates for every
consumer (Kitling and the other crates of the repository). `gpui-kit-assets`,
`gpui-component-macros`, and `gpui-fps` are not modified and still come from the git source at the
same revision.

Both crates inherit `edition`, dependencies, and lints from the upstream workspace. The
[Cargo.toml](./Cargo.toml) next to them is a workspace root that copies the entries they use from
the upstream root manifest, with `gpui-base` as a path and `gpui-kit-assets` and
`gpui-component-macros` as the same git revision. That file is Kitling's; the crate manifests are
upstream's apart from the `theme-watch` feature (see [Features](#features)).

## Files changed

[0001-accessibility-hooks.patch](./0001-accessibility-hooks.patch) is the full diff against the
pristine crates (`a/` is pristine, `b/` is vendored; apply with `-p1`). Every widget change comes
with unit tests in the same file or module.

Upstream v0.12 ships much of what earlier versions of this patch added, so those parts are no
longer patched: disabled controls marked for assistive technology (`A11yDisabled`), roving focus in
`RadioGroup`, `Tabs` and `Toolbar`, named dialogs, alert dialogs, clipboards, popup menus and
command-palette rows, the sidebar as a tree, `FocusTrapContainer` forwarding the wrapped element's
accessibility, Focus on an input's field, measured command rows kept across re-renders, and
descriptions in `test_support` snapshots.

`gpui-base`:

- `src/roving_focus.rs` (new), `src/lib.rs`: `RovingFocus`, a single-Tab-stop keyboard model for
  composite controls Kitling builds itself (the version history list).
- `src/button.rs`, `src/lib.rs`: `Button::claim_activation_keys(bool)`. A claiming button gets the
  `ButtonActivation` key context, where `init` binds Enter and Space to `NoAction`, so the press
  reaches the button's keyboard click instead of an ancestor binding.
- `src/radio_group.rs`: `RadioGroup::accessibility_label`, `radio` and `radios`, forwarding to
  `aria_label`, `child` and `children`; upstream's group gives the radios their keyboard behavior.
- `src/dialog.rs`: `DialogTitle::accessibility_label` makes the title a named level 2 heading; the
  title is observed by `test_support`. A test checks the dialog is a named node holding focus.
- `src/popover.rs`, `src/lib.rs`: the trigger builder gets a `PopoverToggle`;
  `accessible_popup_trigger` and `Popover::accessible_trigger` mark a trigger has-popup and
  expanded and open it on accessibility Click. `Popover::content_role` and
  `Popover::accessibility_label` name the open surface.
- `src/test_support.rs`: snapshots leave out elements hidden from assistive technology
  (`aria_hidden`) and everything inside them; `ElementSnapshot::try_focused` with
  `FocusBindingMissed`; and focus is read when the snapshot is taken, through the patched
  `gpui-pre`'s `Window::focus_within` (from the semantic owner's binding when there is one), so a
  cached view's replayed elements report current focus.
- `src/text/inline_flow.rs`: a span that changes only weight or style (bold, italic) enters line
  breaking word by word, measured in its own face, so a `**Label:** text` line is not clipped.
- `src/toast.rs`, `src/sheet.rs`, `src/tooltip.rs`, `src/table.rs`: the collapsed `ToastStack`
  clips older toasts to the newest one's height and is a `Role::Region` named "Notifications"; the
  sheet host is a `Role::Dialog`; `TooltipOverlay::is_open`; `TableHead` and `TableCell`
  `accessibility_label`.

`gpui-component`:

- `src/button/button.rs`: `Button::claim_activation_keys`, `impl StatefulInteractiveElement for
  Button` (so GPUI's `aria_*` builders work on it), and a trigger's tooltip is dismissed while its
  popover or menu is open.
- `src/menu/dropdown_menu.rs`: a `Button` dropdown trigger is a menu button (has-popup Menu,
  expanded, Click opens it); the menu's popover has no role of its own.
- `src/popover.rs`: `Popover::accessible_trigger`, `content_role` and `accessibility_label`,
  forwarding to `gpui-base`.
- `src/dialog/dialog.rs`, `src/dialog/alert_dialog.rs`, `src/dialog/title.rs`:
  `Dialog::accessibility_label` and `AlertDialog::accessibility_label` name a dialog whose title
  is an element; an element title no longer clears that name. The title is a heading of that name.
- `src/root.rs`, `src/window_ext.rs`: `WindowState::close_dialog_by_focus` and
  `WindowState::is_top_dialog`, with `WindowExt` helpers of the same names, for apps with several
  dialogs open (a dialog playing its exit transition counts as closed). Opening a dialog or a
  sheet hides the window's tooltip. One test.
- `src/dialog/dialog.rs`: a top-anchored dialog's height is capped to the space below its top
  offset (`margin_top`, a tenth of the window by default), as in v0.6.6, so a tall dialog scrolls its
  body under the toolbar row instead of being moved up over it. Centered dialogs keep upstream's
  edge margins.
- `src/notification.rs`: `Notification::close_button_inline`, and the close button is named
  "Dismiss notification".
- `src/sidebar/menu.rs`, `src/sidebar/group.rs`: `SidebarMenuItem::id` (a stable element ID in
  place of the positional one) and `SidebarGroup::show_label(bool)`.
- `src/tab/tab_bar.rs`: `TabBar::accessibility_label` names the tab list.
- `src/table/table.rs`: `TableHead::accessibility_label` and `TableCell::accessibility_label`.
- `src/setting/section.rs` (new), `src/setting/mod.rs`: `SettingPanel` and `SettingRow`, the
  presentation of a setting group and row for settings outside a `Settings` page. (Upstream's own
  `SettingSection` is a navigation section of pages, hence the name.)
- `src/form/field.rs`, `src/form/tests.rs`: `Field::id`, `Field::error` (a `Role::Alert` row),
  `accessibility_label` and `accessibility_description`.
- `src/alert.rs`, `src/breadcrumb.rs`, `src/tag.rs`, `src/empty.rs`, `src/group_box.rs`,
  `src/spinner.rs`, `src/skeleton.rs`, `src/checkbox.rs`, `src/input/state.rs`: accessible names
  and roles (`Alert`, a `Role::List` breadcrumb, `Tag`/`Empty` roles, a named `Spinner`, `GroupBox`
  role and label), `Skeleton` holding still under reduced motion, `Checkbox::track_focus`, and
  `AnyInputState::set_value`/`set_placeholder`.
- `src/title_bar.rs`: a fullscreen macOS window keeps no left padding for the traffic lights.
- `Cargo.toml`, `src/theme/registry.rs`: the `theme-watch` feature (see [Features](#features)).

## Features

- `theme-watch` (`gpui-component`, off by default): makes `notify` an optional dependency and
  enables the file watcher behind `ThemeRegistry::watch_dir`. Without it, `watch_dir` keeps its
  signature, sets the themes directory, and loads the themes once, but does not reload them when a
  file changes. Kitling doesn't hot-reload themes and depends on `notify` 8 itself, so leaving the
  feature off compiles one `notify` instead of two (upstream pins 9).

Not gated: `lsp-types`. `gpui-base`'s input core uses it, not just the code editor:
`InputState::cursor_position` and `set_cursor_position` take and return `lsp_types::Position` (also
re-exported as `gpui_base::input::Position` and `gpui_component::input::Position`), `RopeExt`
converts offsets to it, the `Lsp` provider set is a field of every input's state, and diagnostics
convert from `lsp_types::Diagnostic`. A feature would have to replace `Position` with a local type,
changing those public signatures, and gate the provider fields, popovers, and inspector across
about a dozen files.

## Removed from the vendored copy

- `gpui-base/examples/` (the `native`, `wasm`, `showcase`, `motion`, and `shared` development
  examples). Upstream already excludes them from the published crate (`exclude = ["examples/"]`),
  they read fixtures from `crates/story`, and their own `Cargo.toml` files would join the vendored
  workspace. No library, build, or test code references them; only doc comments name
  `crates/base/examples/...`.

The two crates contain no images, GIFs, videos, or fonts. Some lib tests `include_bytes!` or
`include_str!` files that live elsewhere in the upstream repository
(`crates/assets/assets/icons`, `themes/aurora.json`, `README.md`, `examples/fixtures/test.md`); the
recipe in [README.md](./README.md#run-the-vendored-tests) copies them next to the crates.

## Running the vendored tests

These crates are `[patch]` targets, not workspace members, so CI doesn't run their tests. Kitling's
desktop tests exercise the hooks through the library widgets (role, name, selection, focus, and
keyboard activation). To run the crates' own lib tests, see
[README.md](./README.md#run-the-vendored-tests).
