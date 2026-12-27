# Kitling components

How the native GPUI interface is composed and extended. Visual language and brand rules live in [design-system.md](../../docs/internals/design-system.md); colors live in [theme.json](src/theme.json); measurements live in [tokens.rs](src/tokens.rs).

Kitling keeps a small, typed, source-owned component layer on top of `gpui-component` and GPUI. The useful idea borrowed from shadcn is behavior primitives, semantic variants, composition, and source-owned customization, not React or Tailwind syntax.

## Layers

```text
gpui-component and GPUI      behavior, focus, overlays
        ↓
components/primitives        Kitling visual and interaction contracts
        ↓
features/                    product-specific compositions (presentation/features)
        ↓
routes/ and shell/           entities, workflow state, orchestration
```

- Primitives ([src/primitives/mod.rs](src/primitives/mod.rs)) express recurring Kitling contracts that are pure composition: the page header, the route empty state, the loading panel, status pills, the button roles and the icon button, `disclosure_button` for content shown in place, `quiet_open_button` for another place in the app, `external_link` for a web page, the `choice` option tile, the `Notice` banner, `copy_button` with one `CopiedFeedback` and one `COPIED_DURATION`, the `list_row_selection` option row, `tab_moves_focus` for multi-line fields, `sheet_footer`, `warning_line`, the `selectable_surface` style for selectable tiles and cards (corners, border, selected, hover, press, and focus fills; roles and activation stay with the caller), `heading`, which draws a heading's text and names it with the same text (AccessKit never names a heading from its content, so every `Role::Heading` needs an explicit label), and `document_accessibility`, which exposes a Markdown document's headings, paragraphs, list items, table cells, and code blocks to accessibility clients as plain text, markup stripped. They know no product vocabulary. Use `gpui-component` and `gpui-base` widgets directly (`Alert`, `Tag`, `form::Field`, `GroupBox`, `Spinner`, `empty::Empty`, `Button`, `sidebar::SidebarMenuItem`, `tab::TabBar`, `setting::SettingSection` and `SettingRow`, `menu::DropdownMenu`, `gpui_base::RadioGroup` and `Radio`, `Switch`, `Kbd`, `Separator`). Kitling vendors both crates with the ID, role, accessible name, and keyboard hooks it needs ([patches/gpui-component/](../../patches/gpui-component/README.md)). When a widget lacks one, add it to the vendored crate as an upstream-quality patch; do not wrap the widget to fill the gap. Name icon-only and custom-content buttons with `accessibility_label`.
- Features ([crates/desktop-features/src/features/mod.rs](../desktop-features/src/features/mod.rs)) live beside `routes/` and `shell/`, outside this leaf layer: `desktop-ui` imports nothing from the application, the routes, the shell, or the features (`cargo xtask arch` checks it). They compose primitives for one product concept, such as the sidebar sections and frame, harness icons, resource-kind icons and tiles, the content format selector, the collection route scaffold, and the brand spinner. They may use feature vocabulary but never own storage mutations, install policy, session lifecycle, or route state.
- Routes compose features and primitives. Route entities (for example `PromptView`, `ContextView`, `ResourceEditorState`, `LibraryRoute`) own `Entity<T>` input state, async tasks and subscriptions, domain callbacks, navigation and overlay lifecycle, and save, install, refresh, and mutation policy.
- The shell ([crates/desktop-features/src/shell/](../desktop-features/src/shell)) owns the window, `Root`, routing, navigation history, titlebar, and sidebar frame placement. None of that moves into `desktop-ui`. Behaviour lives on the entity that owns its state; the shell keeps only what spans several routes, such as recording a navigation or opening a global search result.

Components receive the state and callbacks they need and report interaction back. The parent is always the controlled owner of state.

A reusable `RenderOnce` element, icon registry, layout contract, or visual helper belongs in `components/`. A renderer that owns feature state or domain behavior stays beside its route.

## Component contract

- Stateless reusable elements use `RenderOnce`; stateful workflow entities stay in routes.
- Construct with a stable ID. Implement `ParentElement` for children, `Styled` when callers may refine the outer element, and `InteractiveElement` plus `StatefulInteractiveElement` when interactive.
- Apply defaults first and caller `StyleRefinement` last.
- Expose typed semantic variants (`Tone`, `ButtonRole`), not boolean style flags or raw palette values.
- Use `AnyElement` only at heterogeneous slot boundaries, not as the default return type.
- Do not import storage, engine, harness, or session policy.
- Use `cx.theme()` semantic roles only; no local hex colors. When a new meaning is needed, add a semantic token to both themes rather than borrowing the nearest color.

Example:

```rust
GroupBox::new()
    .fill()
    .content_style(tokens::panel_content_style(cx.theme()))
    .child(content)
```

## Accessibility contract

Every interactive component defines a stable ID, role, accessible name, keyboard activation, visible focus tied to `ring`, and selected, disabled, busy, or invalid semantics where applicable. Tests assert them against the rendered frame with `components::rendered_node` (gpui-base's test observation, which every gpui-component control registers), and drive the keyboard with `components::press`. Icon-only controls always have both an accessible label and a tooltip. State never relies on color alone. These states are part of the contract and must be checked in both appearances.

- `on_click` is the single activation path for pointer and focused-keyboard input: GPUI turns an unmodified Enter or Space, pressed and released on the focused control, into a keyboard click, and a disabled control never invokes it. The buttons in [button.rs](src/primitives/button.rs) claim both keys, so a page, list or grid that binds them never takes the press; any other button inside such a region calls `claim_activation_keys()`. Sidebar items are `SidebarMenuItem`s, which are Tab stops activated the same way. Dropdown menus use `gpui_component::menu::DropdownMenu`, which opens from Enter or Space and restores trigger focus on dismissal.
- Single-choice options are `choice` tiles in a `gpui_base::RadioGroup` (added with `radios`), or a segmented `tab::TabBar` for views of one surface. Both own roving tab focus (the selected option is the only Tab stop) and wrapping arrow, Home, and End navigation that moves the selection; the route owns the selected value.
- A container that keeps focus and marks an active descendant (the Library list and grid, the prompt grid) binds Enter (and Space, for the prompt grid) to `OpenSelectedResource` in its own key context, because the keyboard click reaches only the focused element. Global search is a `gpui_component::command::Command` palette, which owns its query field, highlight, and Enter/Escape/arrow keys.
- Dialogs, sheets, and notifications use `gpui-component`'s `Root` layers. Do not add a second portal or focus system.

## Composition rules

- Prefer an existing `gpui-component` or `gpui-base` behavior primitive over rebuilding interaction with raw `div()`. Compose it for Kitling semantics; change its behavior only in the vendored crate, for a clear accessibility or product requirement.
- Assemble larger UI from focused pieces. A settings section is a surface, heading, rows, separators, and feedback, not a mega-component.
- Compound components separate trigger, state owner, content surface, title and description, footer actions, and layering.
- Do not create a universal `Card` or `Container` that only wraps `div()`. Extract when a component owns a stable visual, interaction, accessibility, or composition contract.
- `EmptyState` is for a genuinely empty collection, a collection-wide no-results state with a recovery action, or a blocking prerequisite. Compact child lists and inline search misses use local status copy.

## Settings pages and menus

Settings pages share one structure so every page reads the same:

- Every row is a `SettingRow` (with `leading` when a picture leads it) inside `settings_panel`
  (in `desktop-features`, `features::settings_layout`) or, for a page with one group,
  `settings_group`. Rows are separated by
  `Separator`s inside the group, not by their own borders.
- Pages have a title and no description; a group has a small heading and a description only when
  it adds something the rows do not say.
- Controls in a row share `CONTROL_HEIGHT`. Use a segmented `choice` group for two or three
  short, self-explanatory options; use a vertical `choice` list with a line per option when the
  options need explaining.
- A row's status goes in its description with `status_line`; its trailing side holds actions
  only. Pills (`badge`) are for lists.
- In-window menus (dropdowns, context menus) use sentence case like buttons
  ("Sign in", "Check for updates"), and show the shortcut by giving the item its action and the
  menu an `action_context`. Only the native macOS menu bar and status-bar menu use Title Case.
  No label carries a trailing ellipsis.

## Promotion ladder

1. Start with a local render helper when the structure is unique.
2. Promote to a feature component when one feature has a stable internal contract.
3. Promote to a primitive when multiple features share the same visual and interaction contract.
4. Push behavior into a lower-level primitive only when focus, keyboard, accessibility, or state semantics must be unified.

Repeated code is a signal to investigate, not proof that two components should be one. Similar-looking rows with different domain behavior stay separate.

## Do not

- Move route or workflow state into shared components.
- Introduce a JavaScript-style global component context.
- Use style overrides to bypass a missing semantic variant.
- Let local colors or one-off interaction recipes spread through feature views.

## Definition of done

- Clear semantic purpose and ownership boundary.
- Applicable states defined: default, hover, active, selected, disabled, focused, loading, empty, error.
- Semantic tokens in both themes.
- Keyboard and accessibility behavior preserved.
- Callers compose content and actions without reaching into internals.
- Feature state stays in the owning route or entity.
- Focused Rust tests and native visual and accessibility checks pass.
- The change removes a repeated contract rather than just moving markup.

See also [apps/desktop/README.md](../../apps/desktop/README.md) and [01-architecture.md](../../docs/internals/01-architecture.md).
