# Kitling design system

Kitling is a capable little companion for carrying an AI kit between tools. It should feel resourceful, warm, and exact. The visual signature is the orange fox: seated pose, asymmetric ears, cream mask, curled coral tail. Persimmon leads action; blackberry and oat give depth; teal is a small, purposeful signal.

Tagline: Your AI kit, everywhere.

## Sources of truth

- Colors, radii, and both themes: [theme.json](crates/desktop-ui/src/theme.json), registered and checked by [theme.rs](crates/desktop-ui/src/theme.rs). Views read semantic values through `cx.theme()`.
- Layout measurements: [tokens.rs](crates/desktop-ui/src/tokens.rs).
- Composition, state ownership, and promotion rules: [components README](crates/desktop-ui/README.md).
- Brand masters and exports: [apps/desktop/brand](apps/desktop/brand). Runtime assets embedded in the binary: [apps/desktop/assets](apps/desktop/assets).

When changing the system:

1. Update both Kitling Light and Kitling Dark.
2. Prefer an existing semantic token over a renderer-specific color.
3. Check default, hover, active, selected, disabled, focused, loading, empty, and error states in both modes.
4. Regenerate affected exports from their masters and inspect the smallest intended size.
5. Verify the bundled macOS app.

## Brand character

- Resourceful, not magical.
- Playful, not childish.
- Warm, not soft or vague.
- Compact, not cramped.
- Native and precise, not web chrome transplanted into macOS.

Use sentence case for labels, buttons, in-window menus, and headings (only the native macOS menu bar uses Title Case); keep proper names, acronyms, and authored resource names as written. Use plain verbs (add, check, open, fix, use). Foreground the selected harness, scope, health, affected files, and next action.

Use ellipses only for truncated text, never in action labels, placeholders, status messages, or more-options controls.

## Logo system

Logo art uses flat fills from its own palette: orange `#FF641F`, coral `#FF493A` (tail), cream `#FFF8ED`, espresso `#241E1B`, and facial ink `#4B2515`. Interface colors still come only from theme.json.

Marks: the seated fox is the primary mark, used at 64 px and larger; below that, use the fox head. Never redraw, distort, recolor facial features, add text or outlines, or bake in a shadow. Artwork canvases include their clear space; do not crop it away.

Wordmark: lowercase "kitling" in Nunito 850, outlined. Orange on light surfaces, cream on dark. Use the horizontal logo at 195 px wide or larger and the stacked logo at 180 px or larger. Do not set the name in an unrelated face and call it the logo.

App icon: the seated fox on a cream tile; transparent outer corners are intentional, so never apply a second rounded mask. The SVG is the master; the iconset and `icon.icns` are generated.

Landing imagery: social cards carry the wordmark, the tagline and the seated fox on the theme canvas. The website copies the brand files from `apps/desktop/brand/`; never edit the copies.

## Color roles

Values live in [theme.json](crates/desktop-ui/src/theme.json); eight-digit hex uses the last byte as alpha.

| Role | Use |
| --- | --- |
| Oat canvas | Window and page background |
| Parchment sidebar | Navigation sidebar and supporting regions |
| Cream list | Lists, tables, content wells |
| Raised surface | Panels, controls, popovers, active tabs |
| Muted surface | Secondary controls, icon wells |
| Ink / cream text | Primary text and icons |
| Muted text | Descriptions and metadata |
| Persimmon primary | Primary actions, progress, selection identity |
| Persimmon accent | Links, caret, focus-related emphasis |
| Brand orange | Non-text marks only: the selected-row edge, sidebar selection tint |
| Signal teal | Informational and portability signals |
| Chart 1–3 | Data series in charts only, in that order: orange, teal, violet |
| Hairline | Panel and window boundaries |
| Focus ring | Keyboard focus and active drop targets |

Brand orange `#FF641F` matches the logo but fails WCAG AA behind white text (about 2.9:1), so it never carries text: buttons, links, and orange text keep persimmon `#B94714`. Persimmon is the only general-purpose accent. Teal is narrower: harness, scope, portability, connection, or information. Never put a teal CTA beside a persimmon CTA at equal weight.

Chart colors (`chart.1`–`chart.3`) mark data series and nothing else: never text, actions or status. A series keeps its color whatever is filtered or ranked, and its name and value are always printed beside it, so color never carries the meaning alone. Each mode's set passes the dataviz palette checks (lightness band, chroma floor, colorblind separation, 3:1 against the panel); re-run them before changing a value.

Status colors are semantic, not decorative: `success.*` for healthy or completed, `warning.*` for risk that can proceed, `danger.*` for destructive actions and failure, `info.*` (may use the teal family) for information. Core text, muted text, primary, and informational pairs must meet WCAG AA for normal text.

## Brand flare

Flare creates recognition without making the product a cartoon.

- Tail sweep: one broad, cropped, low-opacity curve, echoing the fox's curled tail, on heroes, onboarding, empty states, or launch. Never in dense lists, forms, or tables; never stacked.
- Teal tag: a small teal square, dot, rule, or label marking portable context. Not a universal badge.
- Mascot moments: setup, empty libraries, success, recovery guidance, About. The mascot never replaces a status icon, error explanation, or next action.

## Geometry and elevation

- Control and panel radii come from `radius` and `radius.lg` in theme.json. Brand art may use larger radii at landing-page scale.
- Borders are low-alpha semantic hairlines; shadows stay subordinate to surface contrast.
- Selected state uses the relevant `*.active.background`, not a brand-color outline.
- Focus uses `ring` with an unmistakable border.
- Tighter geometry inside a panel, larger at the boundary.

## Typography

Native app: macOS system family through GPUI, sentence case, sparing weight.

- `text_2xl`: the Settings title, the open Context's title, and empty-state titles.
- `text_xl`: the Library error heading.
- `text_lg`: route headings (the Prompts and Contexts page header) and the selected Resource or Prompt name.
- `text_sm`: normal interface copy.
- `text_xs`: metadata, counts, status labels, supporting descriptions.
- Medium or semibold: hierarchy and selected navigation.
- Theme mono: paths, commands, code-like content.

Landing page: Avenir Next where available, `system-ui` fallback. A geometric display face may carry wordmark scale; product copy stays readable and restrained.

## Layout

Spacing follows a compact 4 px rhythm. Row heights, sidebar width, list width limits, and panel padding are defined in [tokens.rs](crates/desktop-ui/src/tokens.rs); settings content width is set in [settings_view.rs](crates/desktop-features/src/routes/settings/settings_view.rs); the Library master-list sizing is in [desktop_shell.rs](crates/desktop-features/src/shell/desktop_shell.rs).

- The Library master list is a resizable pane sized as a share of the viewport within token limits; the inspector takes the remainder.
- Settings keeps its own navigation rail.
- The macOS toolbar reserves space for traffic lights and window dragging. Content starts below it and paints an opaque background.

## Component patterns

Segmented controls and tabs: a muted container with a raised selected item, shared geometry across type filters, harness scope, and appearance. Tabs are gpui-component's segmented `TabBar`; single-choice options are `choice` tiles in a `RadioGroup`. Both keep one Tab stop and move with the arrow keys.

Settings panels: one raised panel per conceptual group, inline errors, semantic status colors, no modals for routine preference changes.

Buttons: create them through `components::primitives::button::button` with a `ButtonRole` (`Primary`, `Neutral`, `Toolbar`, `Destructive`). Do not restyle action-button colors, shadows, or corners in feature views. Icon controls share the same height and radius and come from `button::icon_button`, whose tooltip and accessible name are the same label. Neutral covers secondary actions, Cancel, pagination, and sign out. Reserve destructive styling for deletion and clearing saved data. Every button needs hover, pressed, disabled, accessible-label, and keyboard-focus behavior.

Links, disclosures and quiet buttons: the control follows what it does. A control that opens a web page or the mail client is a `button::external_link` (persimmon, underlined, a trailing external-link icon, the URL as its tooltip, read as a link). One that shows or hides content in place is a `button::disclosure_button` (muted words led by a chevron that points right when closed and down when open; its label names what it reveals). One that goes to another place in the app is a `button::quiet_open_button` (muted words with a trailing right chevron). One that runs a command is a `button::button` with its `ButtonRole`. Only `external_link` uses the link look.

Tags: a tag on an item is a `button::tag_button` pill (muted fill, no border, full radius, `text_xs`), so it reads as a label and not an action, while it still opens its tag and takes keyboard focus.

Harness marks: always go through the shared harness icon component, which picks light or dark assets. Views never choose appearance-specific assets. Every enabled harness has every Resource, so the Library never restates that: rows and the detail pane show no harness marks for a Resource that is everywhere. Only an exception is shown, in words ("Not in Claude Code" on a row; "Not sent to Cursor · Send", or "Claude Code plugin" in the Source row, in the detail pane). A mark always sits beside its harness's name, as in the harness filter chip and Settings, never alone.

## Light and dark mode

Light mode is warm daylight, not plain white. Dark mode is warm espresso, matching the logo's dark tile (`#241E1B`): brown-black canvas and lists, espresso sidebar and raised regions, saturated brand colors only for emphasis. Hierarchy and dimensions stay identical across modes.

The native window uses GPUI's macOS sidebar material, exposed through the sidebar and the toolbar band, as in Finder and Mail; lists, the results row, and details paint opaque themed surfaces. When macOS asks for solid surfaces (for example, Reduce Transparency), the sidebar paints its themed color instead. Floating menus may use supported translucency. Avoid blur in scrolling content.

The website follows `prefers-color-scheme` with its own neutral surfaces, and keeps theme.json's status and chart colours and radii. Change those together.

## Asset inventory

| Asset | Path |
| --- | --- |
| Seated fox master (transparent) | [kitling-avatar.png](apps/desktop/brand/kitling-avatar.png) |
| Fox head master | [kitling-fox-head.svg](apps/desktop/brand/kitling-fox-head.svg) |
| macOS icon master and PNG | [kitling-app-icon.svg](apps/desktop/brand/kitling-app-icon.svg), [kitling-app-icon.png](apps/desktop/brand/kitling-app-icon.png) |
| macOS iconset and bundle icon (`build-icns.mjs`) | [Kitling.iconset](apps/desktop/macos/Kitling.iconset), [icon.icns](apps/desktop/macos/icon.icns) |
| Wordmark masters (outlined Nunito 850, orange and cream) | [kitling-wordmark-light.svg](apps/desktop/brand/kitling-wordmark-light.svg), [kitling-wordmark-dark.svg](apps/desktop/brand/kitling-wordmark-dark.svg) |
| Favicons, touch icon and social cards (`build-web.mjs`, then `build-favicon.mjs`) | [brand/web](apps/desktop/brand/web) |
| Runtime avatar and spinner | [assets/brand](apps/desktop/assets/brand) |
| Harness marks (the six full harnesses, Codex and Cursor dark variants, the skills-only Gemini CLI, GitHub Copilot, Cline, Kiro and Amp, and `custom.svg` for one the person added) | [assets/harnesses](apps/desktop/assets/harnesses) |

## Accessibility

- Tie focus-visible borders to `ring`.
- Preserve roles, labels, selected states, keyboard navigation, and shortcuts.
- Never convey harness, resource kind, or status by color alone.
- Pair every empty or error state with a concrete next action.
- Show async actions as disabled or busy while work runs.
- Keep layout stable across mode switches, loading, and refresh.
- Give meaningful artwork alt text; mark decorative sweeps decorative.
- Tail sweeps may drift only on brand surfaces and must be static under `prefers-reduced-motion`.

## Avoid

- Blue or purple AI gradients, sparkles, magic wands, robots.
- Pure black dark mode or pure white everywhere in light mode.
- Teal primary buttons or competing accents.
- Mascot art in working rows, alerts, or status badges.
- Local hex colors in GPUI renderers.
- Borders around every element; decorative cards that add no hierarchy.
- All-caps copy or title case headings.
- Lookalike replacements for native macOS controls.
- Underlined text for anything but a web page.
