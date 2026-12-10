---
name: kitling-gpui
description: This skill should be used when writing, changing, reviewing, or testing Kitling's desktop UI code built on GPUI and gpui-component (GPUI Kit), for example "add a button to the settings page", "build a new route view", "open a dialog or sheet", "add a keybinding", "fix focus or Tab order", "make this list virtual", "spawn a background task from a view", "write a #[gpui::test]", or questions about Entity, Render, RenderOnce, Context, Window, actions, subscriptions, themes, or any gpui_component or gpui_base API. It pins answers to the exact GPUI and gpui-component versions Kitling builds against.
---

# GPUI and gpui-component in Kitling

Kitling builds against pinned, patched versions of GPUI and gpui-component, not their latest
releases. Training data, gpui-kit.com, and the `zed` and `gpui-kit` clones at HEAD all describe
different APIs. Answer every API question from the sources below, in this order, and never from
memory.

## Sources of truth

1. **Kitling's own code.** Find an existing route, feature, or primitive that already does the
   thing, and follow it. Composition rules: `crates/desktop-ui/README.md`. Visual language:
   `docs/internals/design-system.md`. Words: `docs/internals/00-glossary.md`.
2. **The vendored crates Kitling compiles.**
   - GPUI: `patches/gpui-pre/gpui-pre/src` (macOS backend: `patches/gpui-pre/gpui-pre-macos`).
   - gpui-component: `patches/gpui-component/gpui-component/src`.
   - gpui-base (unstyled behavior, `Root`, focus, `test_support`): `patches/gpui-component/gpui-base/src`.
   - What Kitling patched in each, and why: `patches/gpui-pre/PATCHED.md` and
     `patches/gpui-component/PATCHED.md`. Kitling-only APIs (`aria_hidden`, `Window::focus_within`,
     `WindowBackgroundAppearance::Sidebar`, `Dialog::accessibility_label`, `SidebarMenuItem::id`,
     and others) are listed there and exist nowhere upstream.
3. **GPUI Kit's own agent guides at the pinned revision**, in `references/upstream/`. They are
   written for the `gpui_kit` umbrella crate, which Kitling does not use: translate every path
   with `references/kitling-mapping.md` before copying code.
4. **The full upstream tree at the pinned revision** (`<checkout>` below), for the story gallery
   (`<checkout>/crates/story`) and examples, which are not vendored. Cargo keeps it at
   `~/.cargo/git/checkouts/gpui-kit-*/<first 7 characters of the rev>/`; the rev is the
   `gpui-component` entry in the root `Cargo.toml`.

Use `../zed` and `../gpui-kit` only to answer "has upstream changed or fixed this since our pin?",
and never copy an API from them. `../zed/AGENTS.md` holds rules for Zed contributors; only its GPUI
section describes GPUI, and none of its repository rules apply in Kitling.

## Workflow

1. Locate the layer the change belongs to (`crates/desktop-ui/README.md`, "Layers"):
   - `crates/desktop-ui/src/primitives/`: reusable `RenderOnce` elements with a Kitling contract.
   - `crates/desktop-features/src/features/`: compositions for one product concept.
   - `crates/desktop-features/src/routes/` and `crates/desktop-features/src/shell/`: entities,
     workflow state, overlays.
2. Search for a precedent in that layer (`rg` the component or method name under `crates/`).
3. Before adding UI, check the modules in `crates/desktop-ui/src/primitives/` for an existing
   primitive (`button`, `controls`, `empty_state`, `setting_row`, `roving_focus`, `status`, …).
4. Confirm the exact signature in the vendored source ("Sources of truth", item 2). Read the
   method, not only its doc comment: builder methods, required `ElementId`s, and stateful
   `Entity<…State>` owners differ between versions.
5. Read the matching upstream guide (table below) for the mechanism, then translate it with
   `references/kitling-mapping.md`.
6. Write the change in the existing builder style: one fluent chain, conditions through `when`,
   `when_some`, and `map`; colors only through `cx.theme()`; measurements from
   `crates/desktop-ui/src/tokens.rs`.
7. Test and verify (below).

## Rules that differ from upstream guides

- Kitling depends on `gpui`, `gpui-component`, and `gpui-base` directly. Never add a `gpui-kit`
  dependency or write `gpui_kit::` paths.
- `crates/desktop-ui` imports nothing from routes, the shell, features, or the application.
  `cargo xtask arch` enforces it.
- Visual decisions follow `docs/internals/design-system.md` and `theme.json`, not GPUI Kit's Design Guides. Use semantic
  theme roles only; add a token to both Kitling themes when a new meaning is needed.
- Interactive elements meet the accessibility contract in `crates/desktop-ui/README.md`
  ("Accessibility contract"): stable ID, role, accessible name, keyboard activation, focus ring.
- Change gpui-component or GPUI behavior only in the vendored crate, for a clear accessibility or
  product requirement, following the patch procedure in that crate's `patches/*/README.md`
  (regenerate the `.patch` file and update `PATCHED.md` in the same change).

## Testing

Follow `docs/testing.md`. The common shape:

```rust
#[gpui::test]
fn saving_marks_the_editor_clean(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|window, cx| EditorView::new(window, cx));
    // Drive input with cx.simulate_* or desktop_ui::press(cx, "enter"), then assert on the
    // owning entity, or on the frame as drawn:
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let save = desktop_ui::rendered_node(window, "save-button");
        assert_eq!(save.role(), Some(Role::Button));
    });
}
```

`gpui_kit::test` (`TestQueryExt`, `TestInput`, `TestEventExt`, `TestWindowExt`) does not exist in
Kitling; `references/kitling-mapping.md` lists the replacements. Finish desktop changes with
`cargo xtask verify --changed` (the `kitling-verify` skill).

## Upstream guide index

Each file starts with a contents line.

| Topic | File |
| --- | --- |
| Rules for agents, state ownership, public API, naming | `references/upstream/references/coding-guides.md` (grep `^## `) |
| Component families: constructor, state owner, events | `references/upstream/references/conventions.md` |
| Full compiled view with state, subscriptions, overlays | `references/upstream/references/recipes.md` |
| Component catalog with import paths | `references/upstream/UPSTREAM-SKILL.md`, "Component Catalog" |
| Setup and component examples | `references/upstream/references/usage.md` |
| Actions and keybindings | `references/upstream/references/gpui/action.md` |
| Async and background tasks | `references/upstream/references/gpui/async.md` |
| `App`, `Window`, `Context<T>`, `AsyncApp` | `references/upstream/references/gpui/context.md` |
| Entities | `references/upstream/references/gpui/entity.md`, deep dives `entity-*.md` beside it |
| Events and subscriptions | `references/upstream/references/gpui/event.md` |
| Focus and keyboard navigation | `references/upstream/references/gpui/focus-handle.md` |
| Global state | `references/upstream/references/gpui/global.md` |
| Layout and styling | `references/upstream/references/gpui/layout-style.md` |
| `ElementId` | `references/upstream/references/gpui/element-id.md` |
| Custom `Element` | `references/upstream/references/gpui/element.md`, deep dives `element-*.md` beside it |
| Testing | `references/upstream/references/gpui/test.md`, `test-reference.md`, `test-examples.md` beside it |

Ignore the upstream instructions to fetch gpui-kit.com: the site documents the latest release.

## Additional resources

- **`references/kitling-mapping.md`**: translate `gpui_kit::` paths, app setup, and test helpers
  from the upstream guides into Kitling code.
- **`references/upstream/`**: GPUI Kit's own skill (`<checkout>/skills/gpui-kit`) at the
  revision in `references/upstream/REVISION`, unchanged (Apache-2.0,
  `references/upstream/LICENSE-APACHE`). Never edit it by hand.
- **`scripts/sync-upstream.sh`**: refresh `references/upstream/` from the pinned revision after a
  gpui-component bump. `cargo xtask skills`, a `cargo xtask verify` gate, fails while the copy
  and `Cargo.toml` disagree, and when a path or Rust item this skill names no longer exists.
