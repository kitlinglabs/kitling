# Vendored gpui-component crates

| Crate | Upstream | Directory |
| --- | --- | --- |
| `gpui-component` | 0.6.6, `crates/component` of `longbridge/gpui-component` tag `v0.6.6` (`9765ae2c9a5eccfa13891248a445991e6f6a09d8`) | [gpui-component/](./gpui-component) |
| `gpui-base` | 0.6.6, `crates/base` of the same revision | [gpui-base/](./gpui-base) |

Each directory is the upstream crate directory at that revision, unchanged apart from the files
below. The package names and versions stay `0.6.6`, so the root
`[patch."https://github.com/longbridge/gpui-component"]` table replaces the git crates for every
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

`gpui-base`:

- `src/roving_focus.rs` (new), `src/lib.rs`: `RovingFocus`, the shared single-Tab-stop keyboard
  model for composite controls. The selected (or first enabled) item is the Tab stop; the arrow
  keys of the group's axis, Home, and End move focus, wrapping and skipping disabled items.
- `src/button.rs`, `src/lib.rs`: `Button::claim_activation_keys(bool)`. A claiming button gets the
  `ButtonActivation` key context, where `init` binds Enter and Space to `NoAction`. That outranks
  ancestor bindings for those keys, so the press reaches the button's native keyboard click.
  Default `false`, so an ancestor such as a dialog keeps Enter. A disabled button is also marked
  `aria_disabled` (from the patched `gpui-pre`), so assistive technology hears that it cannot act.
- `src/switch.rs`, `src/checkbox.rs`: a disabled switch or checkbox is marked `aria_disabled`, as
  a disabled button is.
- `src/dialog.rs`, `src/alert_dialog.rs`: `Dialog::accessibility_label` and
  `AlertDialog::accessibility_label` name the dialog node (`aria_label` on the host), so
  assistive technology announces which dialog opened. Unnamed by default.
- `src/radio_group.rs`, `src/radio.rs`: `RadioGroup::accessibility_label`, and `radio`/`radios`
  for radios that share roving focus; the arrow keys move focus and request the selection. Radios
  get their position in the set. `Radio`'s state fields become `pub(crate)` for the group.
- `src/toggle_group.rs`, `src/toggle.rs`: `ToggleGroup::accessibility_label`, and
  `toggle`/`toggles` with roving focus along the group's axis (focus only, no toggling).
  `Toggle::disabled` becomes `pub(crate)` for the group.
- `src/tabs.rs`: `Tab::track_focus` and `Tab::tab_stop`, so a compound tab list can make tabs
  focusable. The upstream TODO now names `Tabs` itself.
- The group roots register with `test_support()`, like the other base controls.
- `src/test_support.rs`: `snapshots` leaves out an element hidden from assistive technology
  (`aria_hidden`) and everything inside it, as the accessibility tree does, so a verify frame
  lists only what a screen reader can reach.
- `src/test_support.rs`: `ElementSnapshot::description`, so tests can assert the accessibility
  description (such as a form field's helper text and error) alongside the label; and
  `ElementSnapshot::try_focused` with `FocusBindingMissed`, the non-panicking `focused`, so a
  tool such as `gpui-verify` can report a missed focus binding instead of crashing on it. Each
  registration keeps a weak handle to its observed focus binding, and `find` and `snapshots`
  read focus from it when the snapshot is taken (through the patched `gpui-pre`'s
  `Window::focus_within`), not while painting: painting sees the previous frame, and a cached
  view replays its elements without painting them again, so a focus fact recorded then went
  stale.
- `src/text/inline_flow.rs`: line breaking measures bold and italic spans in their own weight and
  style, word by word, instead of in the body face. A line that opened with bold text (a
  `**Label:** text` Markdown bullet) was shaped wider than it wrapped, so its end was clipped by
  the list item's `overflow_hidden` column.
- `src/toast.rs`: a collapsed `ToastStack` gives every older layer the newest toast's height and
  clips it to that (as Sonner does), so only a `collapsed_peek`-tall edge of each shows. A taller
  older toast used to stick out far behind the newest one, showing its text. Each item's natural
  height is still measured (on an unclipped inner wrapper) for the expanded layout, which is
  unchanged.
- `src/popover.rs`, `src/lib.rs`: the trigger builder gets a `PopoverToggle`;
  `accessible_popup_trigger` and `Popover::accessible_trigger` mark a trigger has-popup and
  expanded and open it on accessibility Click. `Popover::content_role` (a `Role::Dialog` by
  default, `None` for content that is its own control) and `Popover::accessibility_label` name
  the open surface, which is observed by `test_support` so its focus is seen.
- `src/dialog.rs`: `DialogTitle::accessibility_label` makes the title a named level 2 heading;
  the title is observed by `test_support`.
- `src/focus_trap.rs`: `FocusTrapContainer` forwards the wrapped element's accessibility role,
  properties and synthetic children. It takes the element's place and id, so a dialog host's
  node (role, name, focus) was missing from the tree.
- `src/radio.rs`: an enabled radio with `on_change` stays pressable when checked (pressing it
  changes nothing), so assistive technology can press the selected choice.
- `src/toast.rs`: the `ToastStack` is a `Role::Region` named "Notifications", so a screen reader
  can find the toasts, and focus inside it lands on a node.
- `src/sheet.rs`: the sheet host, which holds the sheet's focus, is a `Role::Dialog`, so a screen
  reader lands in a modal dialog when the sheet opens.
- `src/table.rs`: `TableHead::accessibility_label` and `TableCell::accessibility_label` name a
  header or data cell whose children don't say it alone (a number that needs its unit). One test.

`gpui-component`:

- `src/menu/dropdown_menu.rs`: a `Button` dropdown trigger is a menu button (has-popup Menu,
  expanded, Click opens it). `src/menu/popup_menu.rs`, `src/menu/menu_item.rs`: submenu items
  advertise has-popup and expanded, and a click (or accessibility Click) opens and focuses the
  submenu. `src/input/input.rs`: accessibility Focus and Click focus the input state's handle.
  `src/dialog/title.rs`, `src/dialog/dialog.rs`: the dialog title is a heading named by the
  dialog's `accessibility_label`. `src/popover.rs`: `Popover::content_role` and
  `Popover::accessibility_label` forward to `gpui-base`; a dropdown menu's popover has no role,
  since the menu inside it is the control.
- `src/tag.rs`: `Tag::id`, `Tag::role` (default `Role::Status`), and `Tag::accessibility_label`.
  The root always has an element ID (`"tag"` by default, as `GroupBox` does); only a tag given an
  ID is exposed to accessibility clients.
- `src/dialog/alert_dialog.rs`: `AlertDialog::accessibility_label` names the alert dialog, as
  `Dialog::accessibility_label` does.
- `src/alert.rs`: the alert is named by its title and message (a banner by its message only);
  `Alert::accessibility_label` overrides it.
- `src/spinner.rs`: `Spinner::accessibility_label` exposes a named `Role::ProgressIndicator`. The
  root gets the element ID `"spinner"`.
- `src/skeleton.rs`: `Skeleton` holds still under `App::reduce_motion` instead of pulsing, and
  requests no animation frame (tested like the Spinner's).
- `src/empty.rs`: `Empty::id`, `Empty::role` (default `Role::Status`), and
  `Empty::accessibility_label`. One test import line changes, because the module's new
  `InteractiveElement` import reaches the tests through `use super::*`.
- `src/group_box.rs`: `GroupBox::role` and `GroupBox::accessibility_label` (a labelled box
  defaults to `Role::Group`).
- `src/form/field.rs`, `src/form/tests.rs`: `Field::id` (kept over the form index),
  `Field::error` (a `Role::Alert` row below the field), `accessibility_label`, and
  `accessibility_description`. A field with a string label is a `Role::Group` named by it and
  described by its description and error.
- `src/clipboard.rs`: `Clipboard::accessibility_label`, defaulting to the tooltip text.
- `src/notification.rs`: a toast's icon-only close button is named "Dismiss notification", and
  the toast's alert is named by its title, else its message (a message under a title is its
  description). `Notification::close_button_inline` puts that close button beside the action,
  always visible, instead of in the corner on hover, for a toast that stays until dismissed.
- `src/title_bar.rs`: a fullscreen window keeps no left padding for the traffic lights it hides.
- `src/command/state.rs`, `src/command/item.rs`: a palette row is named by its item's label
  (`aria_label`), so a row drawn by a custom child is still announced. Reinstalling a model whose
  entries draw the same rows (`CommandEntry::draws_same_as`: same labels and state, and the same
  custom child by identity) keeps the measured row sizes instead of laying out every row on each
  host render.
- `src/button/button.rs`: `Button::claim_activation_keys` (forwards to `gpui-base`), and
  `impl StatefulInteractiveElement for Button`, so GPUI's `aria_*` builders (for example
  `aria_keyshortcuts`) work on it, and `Button::track_focus`, so a view can focus a button it
  owns the handle of (the first control of a detail that opens, or the control that opened it).
- `src/button/button.rs`, `src/menu/dropdown_menu.rs`: a `Button` made a `dropdown_menu`
  trigger drops its tooltip while its menu is open (the popover marks the trigger `selected`
  then) and dismisses one already shown or pending, so the tooltip never covers the menu.
- `src/root.rs` (and `gpui-base`'s `src/tooltip.rs`): `Root::open_dialog` and
  `Root::open_sheet_at` hide the window's tooltip, so one shown when a modal opens without a
  pointer move (a shortcut, an accessibility press, a dialog opened later by a queue) never
  stays above it; the covered trigger then reads as not hovered, so it doesn't come back while
  the modal is open. `gpui-base`'s `TooltipOverlay::is_open` (showing or waiting out its delay)
  lets the two `root.rs` tests check it, for a dialog and a sheet.
- `src/dialog/dialog.rs`: `Dialog::accessibility_label`, forwarded to the `gpui-base` dialog
  (or alert dialog) it renders, and kept by a dialog opened from a trigger. The title is any
  element, so the dialog cannot take its name from it; callers pass the title's text.
- `src/sidebar/menu.rs`: `SidebarMenuItem::id` and `SidebarMenuItem::accessibility_label`. The item
  is a `Role::Button` named by its label, `selected` when active, `expanded` for an open submenu,
  a Tab stop, and activates on Enter and Space through its click handler. Pointer presses don't
  focus it. The item clips its overflow, which hid the framework's outside focus ring, so a
  focused item draws a 2 px `ring` border inside its own bounds (debug selector
  `sidebar-item-focus-ring`).
- `src/menu/menu_item.rs`, `src/menu/popup_menu.rs`: `MenuItemElement::role`, default
  `Role::MenuItem`; a `PopupMenu` separator is a `Role::Splitter`, not an unnamed menu item.
- `src/sidebar/group.rs`: `SidebarGroup::show_label(bool)`. The group is a `Role::Group` named by
  its label, whether or not the heading row is shown.
- `src/tab/tab_bar.rs`, `src/tab/tab.rs`: `TabBar::accessibility_label`, and roving focus through
  `RovingFocus`: the selected tab is the Tab stop, Left, Right, Home, and End move focus and select,
  and Enter and Space activate the focused tab. A focused tab draws the focus ring.
- `src/setting/section.rs` (new), `src/setting/group.rs`, `src/setting/item.rs`,
  `src/setting/mod.rs`: `SettingSection` and `SettingRow`, the public presentation of a setting
  group and a setting row, for settings outside a `Settings` page. `SettingGroup` and `SettingItem`
  now render through them with the same styling. Sections are named groups with a level 2
  heading; rows are groups named by their title and described by their description.
- `src/input/state.rs`: `AnyInputState::set_value` and `AnyInputState::set_placeholder`, so code
  that holds any input kind sets its text or placeholder without matching on the variant.
  `set_value` leaves an input that already holds the value untouched (caret, selection, and undo
  history); a one-time-code input has no placeholder.
- `src/breadcrumb.rs`: `Breadcrumb::id` (default `"breadcrumb"`, scoping the items' positional
  IDs) and `Breadcrumb::accessibility_label` (default `"Breadcrumb"`). The breadcrumb is a named
  `Role::List`, so its `Role::ListItem` items have a container.
- `src/menu/popup_menu.rs`, `src/menu/menu_item.rs`: `PopupMenuItem::description` (a secondary
  line under an item's label, announced as its description), `PopupMenuItem::tooltip`, and
  `PopupMenuItem::accessibility_label` for element items. An item given a checked state
  (`PopupMenuItem::checked`, or a `menu_with_check*` builder) is a check item: a
  `Role::MenuItemCheckBox` that reports `toggled` true or false, so an unchecked one is announced
  as not checked rather than as a plain item. The `Item` and `ElementItem` variants gain fields
  (`description`, `tooltip` and `checkable`, plus `label` on `ElementItem`), which breaks code that builds those variants with struct literals.
  Down from an unselected menu, and its wrap from the last item, select the first item that can
  be confirmed (as Up already selects the last), so a menu that starts with a label or a disabled
  header item does not land Enter on it.
- `src/root.rs`, `src/window_ext.rs`: `Root::close_dialog_by_focus` and `Root::is_top_dialog`,
  with `WindowExt` helpers of the same names. A dialog is named by its focus handle (the one
  focused when it opens). Closing the top dialog works as `close_dialog`; closing a dialog under
  another one leaves focus where it is, and the dialog right above it, if it would have returned
  focus into the closed one, returns it where the closed one would have. `close_dialog` can only
  close the top dialog, so an app with several dialogs open could close the wrong one.
- `src/checkbox.rs`: `Checkbox::track_focus`, so a view can focus a checkbox it owns the handle
  of (the first choice of a step that opens).
- `src/menu/popup_menu.rs`, `src/menu/dropdown_menu.rs`, `src/button/button.rs`:
  `PopupMenu::accessibility_label` names the menu; a dropdown menu without one takes its
  trigger's accessible name (its accessibility label, else its label), so "More actions" opens
  a menu named "More actions". One test.
- `src/table/table.rs`: `TableHead::accessibility_label` and `TableCell::accessibility_label`,
  forwarded to `gpui-base`.
- `Cargo.toml`, `src/theme/registry.rs`: the `theme-watch` feature (see [Features](#features)).

## Features

- `theme-watch` (`gpui-component`, off by default): makes `notify` an optional dependency and
  enables the file watcher behind `ThemeRegistry::watch_dir`. Without it, `watch_dir` keeps its
  signature, sets the themes directory, and loads the themes once, but does not reload them when a
  file changes. Kitling doesn't hot-reload themes and depends on `notify` 8 itself, so leaving the
  feature off compiles one `notify` instead of two (upstream pins 7).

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
