# Kitling design system

Kitling is a capable companion for carrying an AI kit between tools: resourceful, warm, and exact. The visual signature is the seated orange fox (asymmetric ears, cream mask, curled coral tail). Persimmon leads action; blackberry/espresso and oat give depth; teal is a small, purposeful signal.

Tagline: **Your AI kit, everywhere.**

## Sources of truth

- **Colors, radii, and light/dark themes:** [theme.json](../../crates/desktop-ui/src/theme.json), registered and validated by [theme.rs](../../crates/desktop-ui/src/theme.rs). Views read semantic tokens through `cx.theme()`.
- **Layout measurements:** [tokens.rs](../../crates/desktop-ui/src/tokens.rs).
- **Component composition and accessibility:** [crates/desktop-ui/README.md](../../crates/desktop-ui/README.md).
- **Brand masters and embedded assets:** [apps/desktop/brand](../../apps/desktop/brand) and [apps/desktop/assets](../../apps/desktop/assets).

When changing tokens or primitives:

1. Update both **Kitling Light** and **Kitling Dark**.
2. Prefer an existing semantic token over introducing a new color.
3. Verify default, hover, active, selected, disabled, focused, loading, empty, and error states in both appearances.
4. Regenerate derived exports from masters and check them at their smallest intended size.

## Brand character and copy

- Resourceful, not magical; playful, not childish; warm, not vague; compact, not cramped.
- Native and precise—macOS conventions, not transplanted web chrome.
- **Sentence case** for labels, buttons, in-window menus, and headings (only the native macOS menu bar and status-bar menu use Title Case); keep proper names, acronyms, and user-authored resource names verbatim.
- Use plain verbs (`add`, `check`, `open`, `fix`, `use`). Foreground the selected harness, scope, health, affected files, and next action.
- Use ellipses (`…`) only for truncated text—never in action labels, placeholders, status lines, or more-options controls.
- Join pieces of text with words or punctuation (commas, parentheses, a colon, a new sentence), never with a middle dot or bullet glyph (`·`, `•`). Lists render one item per line, without bullet glyphs.

## Logo system

Logo artwork uses flat fills from its own palette: orange `#FF641F`, coral `#FF493A` (tail), cream `#FFF8ED`, espresso `#241E1B`, and facial ink `#4B2515`. Interface surfaces still read strictly from `theme.json`.

- **Marks:** Use the seated fox at 64 px and larger; below 64 px, use the fox head. Never redraw, distort, recolor facial features, add outlines/shadows, or crop built-in clear space.
- **Wordmark:** Lowercase `kitling` in outlined Nunito 850 (orange on light, cream on dark). Minimum widths: 195 px horizontal, 180 px stacked.
- **App icon:** Seated fox on a cream tile with intentional transparent outer corners—never apply a second rounded mask. The SVG is the master; `Kitling.iconset` and `icon.icns` are generated.

## Color roles

Values live in [theme.json](../../crates/desktop-ui/src/theme.json) (8-digit hex uses the final byte as alpha).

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
| Persimmon accent | Links, caret, focus emphasis |
| Brand orange | Non-text marks only (selected-row edge, sidebar tint) |
| Signal teal | Informational and portability signals |
| Chart 1–3 | Data series only: orange, teal, violet (in that order) |
| Hairline | Panel and window boundaries |
| Focus ring | Keyboard focus and active drop targets |

Constraints:

- **Brand orange `#FF641F` never carries text** (fails WCAG AA behind white at ~2.9:1). Buttons, links, and accent text use persimmon (`#B94714`).
- **One primary accent:** Persimmon is the only general-purpose CTA accent; never pair a teal CTA beside a persimmon CTA at equal weight.
- **Chart palette:** `chart.1`–`chart.3` mark data series only (never text, actions, or status). Series keep stable colors across filtering/ranking and always display printed names and values alongside color. Both modes must pass lightness, chroma, colorblind separation, and 3:1 contrast checks.
- **Semantic status:** `success.*`, `warning.*`, `danger.*`, and `info.*` carry meaning, never decoration. Core text, muted text, primary, and info pairs must pass WCAG AA for normal text.

## Brand flare

Use flare sparingly so Kitling stays focused:

- **Tail sweep:** One broad, cropped, low-opacity curve echoing the fox's tail on onboarding, empty states, or brand heroes. Never in dense lists, forms, or tables; never stacked.
- **Teal tag:** Small square, dot, rule, or label marking portable context—not a universal badge.
- **Mascot moments:** Setup, empty libraries, recovery, About. Never replace a status icon, error explanation, or concrete next action.

## Geometry, typography, and layout

- **Radii & elevation:** Control and panel radii come from `radius` / `radius.lg` in `theme.json` (tighter inside panels, larger at boundaries). Borders are low-alpha hairlines; shadows stay subordinate to surface contrast. Selected states use `*.active.background`, never a brand-color outline; focus uses `ring`.
- **Typography:** macOS system font through GPUI (`text_2xl` / `text_xl` / `text_lg` for major headings, `text_sm` for body/interface copy, `text_xs` for metadata and status, theme mono for paths and commands).
- **Layout:** Compact 4 px rhythm defined in [tokens.rs](../../crates/desktop-ui/src/tokens.rs). The macOS toolbar reserves space for traffic lights and dragging; content paints opaque themed surfaces below it.
- **Document pages:** An item's details are one open canvas with no toolbar bar or hairline above them: the title with its actions beside it, one bar of metadata chips, the description as a muted lead line, any exceptions as rows, a hairline, then the document. Compact, a quiet `← Skills` link sits above the title. Build one from `features::document_canvas`. Resource details, Instructions, Prompts, Contexts, an item in Discover, and a skill's evals follow this.
- **Index pages:** A page that lists things (Skills, Discover, a Project, Usage, Evals) has one quiet toolbar: its name and count on the left, search and page actions on the right, and no search or filter while the page is empty. Controls for the whole page go there; controls for one item or section go beside it. Where the page creates one kind of thing, a labelled `New …` button ends the toolbar (`collection_route::new_button`), and a sort says what it is (`Sort: Name`, `menu::sort_button`). Beside details, a list too narrow for one row puts its search under its name (Prompts, Contexts) or keeps only icons with tooltips (the Library). The magnifier is the page's search; Quick open has its own glyph. Filters by content are a segmented control in the canvas above the list, with counts as plain numbers (`All 4`). Rows have no box around them: a faint inset hairline (`document_canvas::row_hairline`) between, and a hover that reaches the page's edges.
- **Settings and Setup pages:** No toolbar. A row whose title says it all is one line; describe only what the title can't. List only what is on this Mac, and put what is not, and what few people need, behind a disclosure. A step or page offers one way on, never two buttons that do the same.
- **Say it once:** An action or status the page already shows is not repeated around it: the sidebar's footer leaves out Finish setup while the page offers it, and no toast repeats what the open details say.
- **Page edges:** Every page's content starts and ends at `PAGE_GUTTER`, and text lines up with the page name above it. Controls that come and go (a row's checkbox) sit in the gutter, so they never move text.

## Component patterns

- **Buttons:** Always construct via `components::primitives::button::button` with a `ButtonRole` (`Primary`, `Neutral`, `Toolbar`, `Destructive`), or `button::icon_button` (matching tooltip and accessible name). Never restyle button colors, shadows, or corners in feature views.
- **Links, disclosures, and navigation:** Match the primitive to the action:
  - `button::external_link` — opens a web page or mail client (persimmon, underlined, trailing external-link icon, `Role::Link`). Only external links use underlined link styling.
  - `button::disclosure_button` — expands/collapses content in place (muted text + leading chevron).
  - `button::quiet_open_button` — navigates elsewhere in the app (muted text + trailing chevron).
  - `button::chip_button` and `button::quiet_chip_button` — a document's metadata chips: filled for the fact a person acts on most (who has it, which opens what to type in each), without fill for the rest (version, add tag).
- **Segmented controls & tabs:** Muted container with a raised selected item (`TabBar` for view switches, `RadioGroup` of `choice` tiles for single-choice options, or `indicated_choice` rows with a leading radio mark when the options stack as plain text; single Tab stop with arrow-key navigation).
- **Library rows:** The title on the left, the plugin or repository it came from muted on the right (nothing for a person's own item), and one line of description below. An item that needs the person's decision keeps its description and has a warning icon after its name, whose tooltip says why; one line above the list counts them, and its Review lists only those, each with the reason in place of the description and the ways on beside it. The name harnesses use stays in the tooltip and the detail pane, and shows in a row only when a search matched nothing else.
- **Settings panels:** One raised panel per conceptual group, inline errors, no modals for routine preferences.
- **Harness marks:** Always render through the shared harness icon component (which handles light/dark variants) paired with the harness's name—never standalone. Two places are the exception, rendering a compact overlapping avatar stack with per-disc hover tooltips and a comma-joined group accessible label: the Resource details' harnesses chip, whose popover pairs each mark with its name, and the primary sidebar footer's harnesses button (a smaller stack beside its count, which names the count for assistive technology); list rows continue to highlight only exceptions rather than repeating every harness icon.

## Light and dark mode

Light mode is warm daylight (never sterile white); dark mode is warm espresso matching `#241E1B` (never pure black). Dimensions and hierarchy stay identical across modes.

The native window exposes macOS sidebar translucency (`WindowBackgroundAppearance::Sidebar`) in the sidebar and toolbar band while painting opaque themed surfaces for lists and detail panes, falling back to solid surfaces when macOS enables Reduce Transparency. Avoid blur in scrolling regions.

## Asset inventory

| Asset | Path |
| --- | --- |
| Seated fox master (transparent) | [kitling-avatar.png](../../apps/desktop/brand/kitling-avatar.png) |
| Fox head master | [kitling-fox-head.svg](../../apps/desktop/brand/kitling-fox-head.svg) |
| macOS app icon master & PNG | [kitling-app-icon.svg](../../apps/desktop/brand/kitling-app-icon.svg), [kitling-app-icon.png](../../apps/desktop/brand/kitling-app-icon.png) |
| macOS iconset & bundle icon | [Kitling.iconset](../../apps/desktop/macos/Kitling.iconset), [icon.icns](../../apps/desktop/macos/icon.icns) |
| Wordmark masters (light & dark) | [kitling-wordmark-light.svg](../../apps/desktop/brand/kitling-wordmark-light.svg), [kitling-wordmark-dark.svg](../../apps/desktop/brand/kitling-wordmark-dark.svg) |
| Web favicons & social cards | [apps/desktop/brand/web](../../apps/desktop/brand/web) |
| Embedded runtime avatar & marks | [apps/desktop/assets/brand](../../apps/desktop/assets/brand), [apps/desktop/assets/harnesses](../../apps/desktop/assets/harnesses) |

## Accessibility

- Tie focus-visible borders to `ring`; preserve roles, accessible names, selected states, keyboard navigation, and shortcuts.
- Never convey harness, kind, or status by color alone.
- Pair every empty or error state with a concrete next action; show async actions as busy/disabled while in flight.
- Keep layout stable across theme switches, loading, and refresh; respect `prefers-reduced-motion`.

## Avoid

- Blue or purple AI gradients.
- Pure black dark mode or stark white light mode everywhere.
- Teal primary buttons or competing accent CTAs.
- Mascot art in list rows, alerts, or status badges.
- Local hex colors inside GPUI renderers.
- Borders around every element or decorative cards that add no hierarchy.
- All-caps copy, title-case in-window headings, or underlined text for non-web actions.
- Lookalike replacements for native macOS controls.
