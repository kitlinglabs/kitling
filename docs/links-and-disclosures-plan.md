# Links, disclosures and quiet buttons plan

Drafted 2026-12-06. Kitling draws 16 controls with gpui-component's link variant
(`Button::link()`): underlined persimmon text that VoiceOver reads as a link
(`patches/gpui-component/gpui-component/src/button/button.rs:854-860` sets `Role::Link`).
Only three of them go to a web page. The rest show or hide content, go somewhere in the app, or
run a command, so they look and read as links while acting as buttons. The same "Show details"
label is drawn three different ways. This plan gives each kind of control one primitive in
`crates/desktop-ui` and moves every caller to it.

## Status (2026-12-07)

Built: all six phases. `external_link` is the only caller of `.link()`; every disclosure,
in-app destination and command listed below uses its primitive.

## The rule

| What the control does | Control | Role | Look |
| --- | --- | --- | --- |
| Opens a web page or mail client | `button::external_link` | Link | Persimmon, underlined, trailing external-link icon, URL tooltip |
| Shows or hides content in place | `button::disclosure_button` | Button, expanded state | Muted text, leading chevron: right when closed, down when open |
| Goes to another place in the app | `button::quiet_open_button` | Button | Muted text, trailing right chevron |
| Runs a command | `button::button(id, ButtonRole::…)` | Button | Existing roles |

After this work, the only place that calls `.link()` directly is `external_link`.

This follows Apple's HIG guidance on [buttons](https://developer.apple.com/design/human-interface-guidelines/buttons)
("A button initiates an instantaneous action") and
[disclosure controls](https://developer.apple.com/design/human-interface-guidelines/disclosure-controls)
(a triangle that points right when closed and down when open, with a label that names what it
reveals). It also follows the vendored GPUI Kit guide
(`.agents/skills/kitling-gpui/references/upstream/references/coding-guides.md:461-468`), which
keeps links for browser and mail targets.

## Phase 1: primitives (`crates/desktop-ui/src/primitives/button.rs`)

All three new functions build on what is already in `button.rs`. Nothing new goes into
gpui-component, and none of these is a new component type.

1. **Share the quiet look.** Pull the `ButtonCustomVariant` out of `quiet_button` (`button.rs:92-102`)
   into a private `fn quiet_variant(cx: &App) -> ButtonCustomVariant`. `quiet_button` calls it,
   and so does `RefreshStatus` (step 5).
2. **`disclosure_button`.**
   ```rust
   /// A labelled chevron that shows or hides the content beneath it.
   ///
   /// The label names what it reveals ("1 kept as yours"), not the act ("Show details").
   pub fn disclosure_button(
       id: impl Into<ElementId>,
       label: impl Into<SharedString>,
       open: bool,
       cx: &App,
   ) -> Button {
       quiet_button(id, cx)
           .label(label)
           .icon(if open { IconName::ChevronDown } else { IconName::ChevronRight })
           .aria_expanded(open)
   }
   ```
   `open: bool` matches `Collapsible::open(bool)`, `Button::aria_expanded(bool)` and the two
   local `disclosure` helpers it replaces. A two-variant enum would add a second convention for
   the same state, which every caller already keeps as a `bool`.
3. **`quiet_open_button`.** This is `quiet_button` with a label and a trailing
   `Icon::new(IconName::ChevronRight).xsmall()`. It is promoted from the Versions fact
   (`routes/resources/resource_detail_facts.rs:588-598`), which then calls it.
4. **`external_link`.**
   ```rust
   /// Text that opens `url` in the browser: the link look and role, a trailing external-link
   /// icon, the URL as its tooltip, and "<label>, opens in your browser" as its name.
   pub fn external_link(
       id: impl Into<ElementId>,
       label: impl Into<SharedString>,
       url: impl Into<SharedString>,
   ) -> Button
   ```
   The caller still provides `on_click`: Settings and Setup call `cx.open_url`, while What's new
   goes through `Host::open_browser` so tests can see it. A caller that needs a different spoken
   name, such as "Get Claude Code, opens in your browser", calls `.accessibility_label(...)`
   afterwards, and the last call wins.
5. **`RefreshStatus` retry** (`primitives/refresh_status.rs:72-77`). Drop
   `.ghost().text_color(muted).text_decoration_1()` and apply `quiet_variant(cx)`. The callers
   (`collection_route.rs:319`, `context_view_render.rs:912`, `discover_view.rs:1262`,
   `evals_render.rs:1724`, `library_collection_view.rs:1099`, `resource_detail_header.rs:410`)
   don't change.
6. **Tests** in `primitives/button_tests.rs`, following
   `icon_button_is_a_named_focusable_button_activated_by_enter_and_space`:
   - A `disclosure_button` is a `Role::Button` named by its label. `expanded()` reads `Some(false)`
     and then `Some(true)` after a click. Enter toggles it.
   - An `external_link` is a `Role::Link` named "<label>, opens in your browser".
   - A `quiet_open_button` is a `Role::Button` named by its label.

## Phase 2: disclosures

Each of these calls `disclosure_button`. When the old label was "Show details" next to a line
of text, that line becomes the label.

| Place | Today | After |
| --- | --- | --- |
| Settings › Sources, `sources_settings.rs:552-583` | `muted_line("1 kept as yours")` plus a "Show details" link | `disclosure_button(("source-row-kept-details", index), kept_line(n), open, cx)`; the separate `muted_line` goes |
| Settings › Harnesses, `harnesses_view.rs:796-820` | The plugins note line plus a "Show details" link | `disclosure_button` labelled with that line; `copy::SHOW_DETAILS` and `HIDE_DETAILS` in `harness_presenters.rs:178` go if nothing else uses them |
| Evals, quality value, `evals_render.rs:805` | `link("evals-see-checks", "{value} ›")` | `disclosure_button("evals-see-checks", stat.value, open.checks, cx)`, keeping `.accessibility_label(copy::SEE_CHECKS)` |
| Evals, failure text, `evals_render.rs:1082` | `link(.., MORE / LESS)` | `disclosure_button(.., MORE / LESS, expanded, cx)` |
| Evals, `evals_render_parts.rs:357` (`disclosure`) and the versions toggle at `evals_render.rs:913` | Ghost Neutral `app_button` with a chevron | The trigger becomes `disclosure_button`; the `Collapsible` around it stays |
| Usage trim list, `usage_render.rs:376` | "Show all …" / `SHOW_FEWER` link | `disclosure_button` with the same labels |
| Share sheet, `share_sheet_view.rs:45` (`disclosure`) | A hand-built `gpui_base::Button` with chevron, focus border and text styles | Deleted; callers use `disclosure_button` |
| Settings › Advanced, `settings_view.rs:1084` | Ghost small button with a chevron | `disclosure_button` |
| Install sheet `install_sheet_view.rs:357`, project trust `project_trust_sheet.rs:76`, Add from Git `add_from_git_view.rs:369`, Library unavailable `library_unavailable.rs:279-292` | Neutral bordered "Show details" button (Library unavailable uses an up/down chevron) | `disclosure_button` with the same presenter labels (`details_label`, `trust_project_details_label`) |

After this phase, `evals_render_parts::link` has no callers; delete it. When a disclosure sits
under text it should line up with, the call site pulls it left with `.ml_neg_2p5()`, as
`evals_render_parts.rs:369-371` already does for its ghost padding.

## Phase 3: in-app destinations

| Place | After |
| --- | --- |
| Sources member count, `sources_settings.rs:603-629` | `quiet_open_button(("source-row-members", index), line, cx)`, keeping `members_line_label` as its accessible name |
| Library "Set up harnesses", `library_collection_view.rs:468-476` | `quiet_open_button("library-set-up-harnesses", SET_UP_HARNESSES, cx)` |
| Prompt "Connect one in Settings → Agent access", `prompt_view_render.rs:603-610` | `quiet_open_button("prompt-agent-access-link", "Connect one in Agent access", cx)`: the chevron replaces "Settings →" |
| Usage resource names, `usage_render.rs:1259-1275` (`open_link`, used at `:696` and `:925`) | `open_link` is built on `quiet_open_button`, keeping `.max_w_full()`, the truncation wrapper and the evidence tooltip; aligned to the column with `.ml_neg_2()` |

## Phase 4: commands

| Place | After |
| --- | --- |
| Harnesses broken links "Show in Finder", `harnesses_view.rs:562-574` | `app_button(.., ButtonRole::Neutral)` with `help_presenters::SHOW_IN_FINDER`, the same as General's "Show in Finder" (`settings_view.rs:1155`) |
| Refresh retry | Done in Phase 1, step 5 |

## Phase 5: web destinations

| Place | After |
| --- | --- |
| `features/harness_install.rs:21-33` (`install_link`, used by Settings › Harnesses and Setup) | `external_link(id, GET_IT, url).accessibility_label(install_link_label(name))` plus `on_click` |
| What's new "Read all changes", `whats_new.rs:178-190` | `external_link("whats-new-read-all", READ_ALL_CHANGES, url)` plus the existing `on_click` |

Both keep their element IDs, `Role::Link` and spoken names. Size: neither sets one today, and
neither will afterwards.

## Phase 6: documentation

- `DESIGN.md` › Component patterns: add a paragraph with the four-row rule from "The rule"
  above, and add "underlined text for anything but a web page" to Avoid.
- `crates/desktop-ui/README.md`, line 19: add `disclosure_button`, `quiet_open_button` and
  `external_link` to the list of primitives.
- `quiet_button`'s doc (`button.rs:87-91`): send a fact's value that opens something to
  `quiet_open_button`.

## Tests and scenarios to update

These assertions describe the old role and change with it.

| File | Change |
| --- | --- |
| `routes/settings/sources_settings.rs:1152` | `Role::Link` → `Role::Button` |
| `routes/settings/verify_scenarios.rs:150, 159, 172` | `Query::role(RoleName::Link).named(SHOW_DETAILS/HIDE_DETAILS)` → `Query::button(<the line>)`. For `harness-plugins-adopted`, the `Role::Note` expectation at `:151-153` moves to the button |
| `routes/settings/verify_scenarios.rs:190` | → `Query::button("Show 1 skill from release-tools in the Library")` |
| `routes/settings/verify_scenarios.rs:234` | → `Query::button("Show in Finder: 1 broken link in ~/.pi/agent/skills")`; the button keeps its accessibility label |
| `routes/evals/verify_scenarios.rs:314, 532` | → `Query::button("See checks")` |
| `routes/resources/verify_scenarios.rs:37, 171` | → `Query::button(SET_UP_HARNESSES)` |
| `routes/usage/verify_scenarios.rs:127` | → `Query::button("Code Review")` |
| `routes/resources/verify_scenarios.rs:1088-1099` | No change: those are already `Query::button` |
| `routes/settings/verify_scenarios.rs:253, 611`, `routes/setup/verify_scenarios.rs:54` | No change: those controls stay links |

No new route-level tests: the primitive tests cover the contract, and the scenarios cover each
caller.

## Order and verification

Do the work in this tree, one phase after another; don't use parallel worktrees (see `AGENTS.md`).

1. Phase 1: `cargo check -p desktop-ui`, then `cargo test -p desktop-ui button`.
2. After each of Phases 2–5: `cargo check -p desktop-features`, the tests in the files that
   phase touched (`cargo test -p desktop-features sources_settings`, `usage_view`, `evals`,
   `prompt_view_lifecycle`), and the affected scenarios with `--skip-gates`:
   `settings/*`, `evals/*`, `usage/*`, `resources/*`, `setup/*`, and `discover/*` for the
   refresh retry.
3. At the end: one `cargo xtask verify --changed`, reading every changed screenshot in both
   appearances.

## Risks

- **Row height.** `quiet_button` is a compact control 28 px tall (`CONTROL_HEIGHT`), while
  `.link()` buttons have no padding. The Sources and Harnesses rows, and the Usage name column,
  can grow taller. Read their shots; where a row grows, give that call site `.xsmall()`, as
  `resource_detail_facts.rs:592` does, rather than changing the primitive.
- **Muted disclosures in sheets.** In the Install, Project trust and Add from Git sheets, a
  bordered Neutral "Show details" becomes a borderless muted chevron. That is quieter, and it
  is what the HIG's disclosure triangle looks like. Check that it still reads as a control in
  the dark appearance.
- **Website recordings.** `../cloud/scripts/build-app-media.ts` renders the scenarios in
  `routes/{resources,evals,discover}/verify_scenarios.rs`. No scenario is renamed, but the
  Library harness notice, the Evals quality value and the Discover retry will look different
  in the next rendering.
- **Copy.** Two labels change: "Connect one in Settings → Agent access" becomes "Connect one in
  Agent access", and the Sources and Harnesses "Show details" become their own lines. Check
  both against `glossary.md`.
