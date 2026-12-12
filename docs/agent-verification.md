# Agent verification

How a coding agent verifies a change to the desktop app without a person: one command, a
machine-readable verdict, screenshots as evidence, no prompts, and no effect on the machine's
real Library or Harness folders.

```sh
cargo xtask verify --changed --json   # finishing a task: gates scoped to the change
cargo xtask verify --full --json      # locally before merging: the whole workspace
```

Runs never share a sandbox, but each worktree gets its own ~30 GB build in its `target/`
directory, so never give parallel agents their
own compiling worktrees: run code-changing agents one after another in one tree, and run the full
gate once at the end.

## Architecture

```
cargo xtask verify            orchestrator: gates, sandbox, scenario selection, report, baselines
 ├─ cargo test                semantic executor: every scenario's expectations under TestAppContext
 └─ kitling-desktop verify    pixel executor: same scenarios on real Metal, main thread, PNGs
       (feature `verify`)
crates/desktop-features/src/verify/   one scenario registry (data) shared by both executors
```

The mechanism is two app-agnostic crates; Kitling only supplies its hooks and settings:

- `crates/gpui-verify` (needs its `test-support` feature): the scenario model (`scenario`,
  `query`), the accessibility frame and its rules (`frame`), real input (`execute`), the one
  act-settle-check loop both executors share (`driver`), the sandbox guard (`sandbox`), the inert
  platform (`platform`), pristine frames (`pristine`), the runner (`runner::main`), and the
  semantic executor (`semantic::run_scenario`). An app plugs in by implementing
  `app::VerifyApp`; Kitling's is `apps/desktop/src/verify_app.rs` (`KitlingVerify`). See
  `crates/gpui-verify/README.md` to adopt it in another GPUI app.
- `crates/gpui-verify-xtask`: the orchestrator below (gates, sandbox, selection, baselines,
  report, stamp, Stop gate), configured by `xtask/src/commands/verify.rs` (`CONFIG`).

Why two executors: GPUI's macOS platform must be created on the main thread
(`MacPlatform::new` asserts it), and `cargo test` runs tests on worker threads. Real rendering
therefore runs in its own process; semantic checks also run in plain `cargo test`, so CI and
machines without a usable GPU still verify behavior.

## Safety rules (fail closed)

- The runner starts only when `KITLING_VERIFY_SANDBOX=<dir>` is set, `<dir>/.kitling-verify-sandbox`
  exists, `HOME`, `--data-dir`, and `--out` all exist and resolve (symlinks followed) inside
  `<dir>`, and every other variable naming a place Kitling reads or writes is unset or names a
  place inside `<dir>` (it need not exist yet; a relative or empty value is refused). Those are
  `KITLING_HARNESS_HOME`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `KITLING_SOCKET`, `KITLING_LOG_DIR`,
  `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, and every Harness spec root's override and `$VAR` fallback
  (`apps/desktop/src/verify_app.rs`, `path_variables`; checked by `gpui_verify::sandbox::admit`). Otherwise it exits 2, naming the
  variable. `--list` reads only the registry and needs none of this.
- The runner never runs the normal startup: no preferences, LaunchAgent reconcile, menu-bar host,
  `GitService`, update check, or account restore. It builds the shell through the side-effect-free
  `test_shell` constructor.
- Credentials come from an in-memory `CredentialStore`; the Keychain is never touched.
- Libraries open through a sandboxed supervisor (`ApplicationSupervisor::install_sandboxed`):
  Harness folders are looked for only under the sandbox `HOME`, no Harness receives deliveries,
  no `kitling.cli/1` socket is served, automatic source checks are off, and no native watch loop
  runs (watcher events never reach the deterministic scheduler). A library copy's run is the
  one exception, inside its sandbox only (see Library copies below).
- The process runs on the sandbox's ports (`apps/desktop/src/verify_app.rs`, `sandbox_host`,
  installed by `mount::prepare_app` as `desktop_app::host::Host`). Every app entry point that
  would reach the machine beyond the sandbox goes through a port, and the sandbox's adapter does
  nothing or fails with "unavailable in the verify sandbox": "Install" for the `kitling` command (never links `/usr/local/bin/kitling` or
  asks for administrator rights), "Connect" for Claude Code (never runs `claude mcp add`), "Open
  config file", the command line tools install (`xcode-select --install`), the system browser,
  the account service (an offline client: restore finds it unreachable and sign-in fails at
  once), and update checks
  (fail at once, so nothing is downloaded or installed). The `kitling` command is looked for only
  under the sandbox `HOME`, so the Settings frame never depends on the machine's
  `/usr/local/bin`. Codex's "Connect" writes its `config.toml` under the sandbox `HOME`.
- The runner wraps the macOS platform (`gpui_verify::platform::SandboxedPlatform`) so opening a URL
  (including links gpui-component opens itself), revealing a file in Finder, opening a file with
  its app, the clipboard, Keychain items, file panels, and restart do nothing. `cargo test`'s
  platform only records them.
- The app's network clients (`ureq`) do not use GPUI's HTTP client, so the fake one
  `VisualTestAppContext` installs stops nothing; the rules above are what keep requests in the
  process.
- Confirmations (`window.prompt`) render inside the window (`crates/desktop-features/src/shell/prompt.rs`,
  installed with `set_prompt_builder` by the app and the sandbox alike, so production shows the same
  in-window prompts), never as a native alert, so they appear in shots and acts
  can answer them: the dialog is an `alertdialog` named by its message, its body a `label` node
  named by its text (wrapped inside the dialog), and each choice a `button` named by its label.
  Enter picks the OK choice and Escape the cancel choice.
- Discover reads the real (production) catalog through a transport that is always offline
  (`CatalogService::install_offline`), so it shows its real offline state; nothing is fetched.
  A `refresh_catalog` fault fails a refresh instead (see Faults). This build's bundled catalog
  lists no picks, so Discover draws no picks section (and no ⟳ or refresh line); the `"picks"`
  seed lists the sandbox's own picks instead, signed by a fixed test key that only test and
  verify builds compile and no production key accepts
  (`CatalogService::install_offline_with_picks`).
- Every frame starts pristine (`gpui_verify::pristine`): `--data-dir` is only a
  template, each frame opens its own copy under `<sandbox>/frames/<frame>/library`, named like
  its screenshot (`settings-general.light.regular`) and removed when the frame ends, and `HOME` is snapshotted before the first frame and put back before each one, so
  a Resource created, deleted, or a preference saved in one frame never reaches the next.
- The `verify` feature enables `gpui/test-support` and is never part of a release bundle.

## Runner contract (`kitling-desktop verify`)

`verify` must be the first argument. Built with `cargo build -p kitling --features verify`.

```
kitling-desktop verify --sandbox <dir> --data-dir <dir> --out <dir>
    [--scenario <glob>]...      # default: all; glob over ids, `*` matches any run of characters
    [--adhoc <file.json>]       # run one Scenario read from JSON instead of the registry
    [--themes light,dark]       # default: both
    [--widths compact,regular]  # default: both; compact = 720x800, regular = 1280x800
    [--no-shots]                # semantic checks only, no Metal capture
    [--list]                    # print {"kind":"scenario","id":…} lines and exit 0; no sandbox needed
```

Stdout is JSON Lines, schema `kitling.verify/1`. One line per scenario × theme × width:

```json
{"schema":"kitling.verify/1","kind":"result","scenario":"resources/empty","theme":"dark",
 "width":"compact","status":"pass","settled":true,
 "failures":[{"expectation":"present(button \"Add\")","actual":"absent; nearest: button \"Add skill\""}],
 "a11y_summary":["heading \"No skills yet\"","button \"Add\" focused"],
 "shot":{"path":"<out>/resources-empty.dark.compact.png","width":1440,"height":1600},
 "logs":["WARN …"]}
```

`status` is `pass`, `fail` (an act, expectation, rule, or settle failed), or `error` (the
scenario could not run: an unknown fixture, a window that would not open, a window smaller than
its width class, a shot that could not be written). Frame windows are opened offscreen and not
fitted to the display (`WindowOptions::constrain_to_screen: false` in the vendored gpui-pre), so
a 1280x800 frame keeps its size on a 1024x768 CI runner; if the platform still hands back a
smaller viewport, the frame is an `error` whose failure reads `display too small: asked for
1280x800, got 1024x642`, and no rules run against it. A failed act is reported as a failure
whose `expectation` is the act (`click(…)`);
the remaining acts and the expectations are then skipped, but the frame rules still run and the
shot is still taken. `shot` is `null` with `--no-shots`; its `width` and `height` are the PNG's
physical pixels (the window's logical size times the display scale, so 1440x1600 for a compact
frame at 2x). The last line is a summary:

```json
{"schema":"kitling.verify/1","kind":"summary","passed":7,"failed":1,"errored":0,"fingerprint":"macos-15.5/apple-m3/2x"}
```

Exit codes match xtask: `0` all pass, `4` any fail, `2` usage, an unreadable or invalid
`--adhoc` file, or sandbox refused, `7` runtime. When results include both `fail` and `error`,
the exit is `7`. Diagnostics go to stderr, never stdout.

## Scenarios

A scenario is data (`gpui_verify::scenario::Scenario`, with Kitling's routes and seeds in
`crates/desktop-features/src/verify/scenario.rs`): `id` (`route/state`, lowercase letters,
digits, `-`, `_`), `route`, `seed`, `faults` (optional), `acts`, `expect`. Each route keeps its scenarios beside its
code in a `verify_scenarios.rs` exposing `scenarios()`; `crates/desktop-features/src/verify/registry.rs`
concatenates them. Prompts and Contexts, whose views sit directly under `routes/`, share
`routes/verify_scenarios.rs`. New UI ships with a scenario.

| Route | Scenario | Seed | Checks |
|---|---|---|---|
| resources | `empty` | `empty_library` | search box and "New resource" twice (toolbar and empty-state action), no rows |
| resources | `populated` | `fixture "library"` | 11 rows, search box, two named rows |
| resources | `search` | `fixture "library"` | types "review": 3 rows (Code Review, SQL Review, API Design), Commit Message absent, "Clear search" present |
| resources | `select` | `fixture "library"` | clicks Code Review: headings "Code Review", "When agents use this", and "Instructions", and "Edit" (details beside the list at regular width, in its place at compact) |
| resources | `no-results` | `fixture "library"` | types "zzz": no rows, the empty state names the search, "Clear search" twice (field and empty-state action) |
| resources | `select-command` | `fixture "library"` | clicks Fix Lint: its description is labelled "Description", not "When agents use this" |
| resources | `filters-menu` | `fixture "library"` | Tab to "Filters", Enter: menu items "Resource" and "Harness" |
| resources | `loading` | `fixture "library"`, `read_resource_page` `hold` | status `resource-library-loading`; no error, no empty state |
| resources | `load-failed` | `fixture "library"`, `read_resource_page` `fail` | alert `resources-load-error` ("Couldn’t load resources") with "Try again"; no empty state |
| resources | `busy-recovers` | `fixture "library"`, `read_resource_page` `busy` `times: 3` | waits 4 s: the Code Review row; never "Try again", an alert, or `resources-load-error` on any frame |
| resources | `refresh-failed` | `fixture "library"`, `read_resource_page` `fail` `after_rows` | Refresh Status (`cmd-shift-r`): all 11 rows stay, status `resources-refresh-failed` ("Couldn’t refresh") with "Try again"; never `resources-load-error` |
| resources | `palette-loading` | `fixture "library"`, `read_prompt_page` `hold` | opens the palette (`cmd-k`), types "qqqq": no "No results" while one search is unanswered, no error |
| resources | `palette-load-failed` | `fixture "library"`, `read_prompt_page` `fail` | types "sql" in the palette: alert `global-search-prompt-error` with "Try again", and the SQL Review result stays |
| resources | `palette-busy-recovers` | `fixture "library"`, `read_prompt_page` `busy` `times: 3` | types "qqqq" in the palette, waits 4 s: "No results"; never the alert or "Try again" on any frame |
| resources | `detail-load-failed` | `fixture "library"`, `read_resource` `fail` | clicks Code Review: alert `resource-detail-load-error` ("Couldn’t open this item") with "Try again" |
| prompts | `empty` | `fixture "library"` | "New prompt" twice (toolbar and empty-state call to action) |
| prompts | `loading` | `fixture "library"`, `read_prompt_page` `hold` | status "Loading prompts"; no error, no empty state |
| prompts | `load-failed` | `fixture "library"`, `read_prompt_page` `fail` | alert `prompts-load-error` ("Couldn’t load prompts") with "Try again"; no empty state |
| prompts | `refresh-failed` | `fixture "library"`, `read_prompt_page` `fail` `after_rows` | writes and saves a prompt (`cmd-s`), adds a line and saves again, Escape: the one "Daily standup" row stays, status `prompts-refresh-failed` ("Couldn’t refresh") with "Try again"; never `prompts-load-error` |
| prompts | `busy-recovers` | `fixture "library"`, `read_prompt_page` `busy` `times: 3` | waits 4 s: the empty state (the fixture has no Prompts); never "Try again", an alert, or `prompts-load-error` on any frame |
| contexts | `empty` | `fixture "library"` | "New context" twice, "Import folder", "Copy the request" |
| contexts | `loading` | `fixture "library"`, `read_context_collections` `hold` | status "Loading contexts"; no error, no empty state |
| contexts | `load-failed` | `fixture "library"`, `read_context_collections` `fail` | alert `contexts-load-error` ("Couldn’t load contexts") with "Try again"; no empty state |
| contexts | `refresh-failed` | `fixture "library"`, `read_context_collections` `fail` `after_rows` | saves "Release prep", then "Scratch" (`cmd-n`), then deletes Scratch (More actions, Delete context, Delete), which returns a compact window to the list: the one "Release prep" row stays (open beside it at regular width), one status `contexts-refresh-failed` ("Couldn’t refresh") with "Try again"; never `contexts-load-error` or `context-refresh-failed` |
| contexts | `busy-recovers` | `fixture "library"`, `read_context_collections` `busy` `times: 3` | waits 4 s: the empty state (the fixture has no Contexts); never "Try again", an alert, or `contexts-load-error` on any frame |
| discover | `offline` | `empty_library` | search box, no "Loading picks" skeleton: the bundled catalog read offline (Discover's real offline state) |
| discover | `refresh-failed` | `picks`, `refresh_catalog` `fail` | the picks stay ("Install Release notes"), status `discover-refresh-failed` with "Try again"; no alert |
| discover | `in-your-library` | `fixture "library"` | types "code-review": mattpocock's code-review card shows `…-in-library` ("In your Library", the fixture's own Code Review); no "Install code-review" |
| discover | `in-your-library-page` | `fixture "library"` | opens that card: "Open in Library" and "Install code-review" (which asks Keep yours or Replace), and the caption saying so |
| usage | `overview` | `fixture "library"` | headings "Usage" and "What you can trim", range tabs, "Show Too early to tell · 10" |
| usage | `loading` | `fixture "library"`, overview read `hold` | status "Loading usage" (the skeleton); no error, no empty state |
| usage | `load-failed` | `fixture "library"`, overview read `fail` | the error (`usage-error`) with "Try again"; no skeleton, no empty state |
| usage | `refresh-failed` | `fixture "library"`, overview read `fail` `after: 4` | three visits away and back (`cmd-1 cmd-5`): the page's content stays, status "Couldn’t refresh" with "Try again"; no full-page error |
| usage | `busy-recovers` | `fixture "library"`, overview read `busy` `times: 4` | waits 4 s (`wait_ms`): content; never "Try again", `usage-error`, or `usage-refresh-failed` on any frame |
| evals | `loading` | `fixture "library"`, `read_eval_skills` `hold` | status `evals-loading`; no error, no empty state |
| evals | `load-failed` | `fixture "library"`, `read_eval_skills` `fail` | alert `evals-error` ("Couldn’t load eval results") with "Try again"; no loading panel, no empty state |
| evals | `refresh-failed` | `fixture "library"`, `read_eval_skills` `fail` `after: 4` | four visits away and back (`cmd-1 cmd-6`): the results stay, status `evals-refresh-failed` ("Couldn’t refresh") with "Try again"; no `evals-error` |
| evals | `busy-recovers` | `fixture "library"`, `read_eval_skills` `busy` `times: 4` | waits 4 s: the results; never "Try again", `evals-error`, or `evals-refresh-failed` on any frame |
| settings | `general` | `fixture "library"` | "Show in Finder", "Copy path", "Run setup again", "Clear history", switch "Open at login" |
| settings | `harnesses-load-failed` | `fixture "library"`, `refresh` `fail` | opens Harnesses: alert `harness-settings-load-error` ("Couldn’t check your harnesses") with "Try again"; no `harness-settings-loading` panel |
| settings | `harnesses-loading` | `fixture "library"`, `refresh` `hold` | opens Harnesses: the `harness-settings-loading` panel; no error |
| settings | `sources-loading` | `fixture "library"`, `read_upstream` `hold` | opens Sources: status `sources-loading`; no failure, no empty state |
| settings | `sources-load-failed` | `fixture "library"`, `read_upstream` `fail` | opens Sources: status `sources-failed` with "Try again"; no empty state |
| settings | `sources-busy-recovers` | `fixture "library"`, `read_upstream` `busy` `times: 3` | opens Sources, waits 4 s: the empty state (the fixture has no sources); never `sources-failed` or "Try again" on any frame |
| settings | `sources-refresh-failed` | `marketplace` `new_skills`, `read_upstream` `fail` `after_rows` | opens Sources, skips the new skills: the source's row stays, status `sources-failed` with "Try again" |

A `setup` scenario opens on Setup's first step, as a first run does; every other route starts
with setup complete.

### Seeds

- `"empty_library"`: no Library is open; the shell shows an empty loaded Library. Prompts,
  Contexts, and Usage show "Choose a Library" with this seed, so use the fixture for them.
- `{"resources":{"count":N}}`: no Library is open; the Resources page holds N Skills named
  `Resource <i>` that no runtime backs (search and selection detail do nothing).
- `"picks"`: no Library is open; Discover's catalog lists the sandbox's picks (four in Writing,
  one in Coding, from a repository that does not exist) in place of the bundled catalog's none.
- `{"fixture":"library"}`: a real Library opened through the sandboxed supervisor. The runner
  opens a fresh copy of `--data-dir` for every frame (xtask copies
  `apps/desktop/tests/fixtures/library` there; regenerate a stale one with
  `cargo xtask fixtures`), so acts may create, edit, or delete freely. The `cargo test`
  executor authors an equivalent Library from `library-source/fixture.json` into a temporary
  folder (each scenario opening its own copy), since the generated folder is not committed:
  names, kinds, descriptions, and tags match; ids and timestamps do not. It is the only fixture
  name; another is an `error`.
- `"claude_code_skills"`: a new person's first run. The Library is new and empty, and the
  sandbox's `~/.claude/skills` already holds `deploy` and `standup-notes`. Automatic source
  checks are on for this frame only, as in a real first run (the sandbox otherwise keeps them
  off), so choosing Claude Code in Setup scans its folder and adds both skills.
- `"library_copy"`: a copy of a person's own Library, made by
  `cargo xtask verify --library-copy` (below). Only ad hoc scenarios use it: they name the
  person's Resources, so no registered scenario may (`no_registered_scenario_opens_a_library_copy`),
  and a frame refuses it in any sandbox the copy did not make.

### Faults

`"faults"` makes Library reads go wrong while the frame runs, whatever the seed, so a route can
be put into its loading, error, and busy states:

```json
{"id":"usage/busy-recovers","route":"usage","seed":{"fixture":"library"},
 "faults":[{"read":"read_usage_overview","answer":"busy","times":2}]}
```

- `read`: a Library command kind in snake_case (`LibraryCommand::ReadUsageOverview` is
  `read_usage_overview`; the Resource list's page read is `read_resource_page` and a
  Resource's detail read `read_resource`; the Evals overview, several commands in one read, is
  `read_eval_skills`; the Settings → Sources list is `read_upstream`), or one of the Prompt and Context reads, which are not Library
  commands: `read_prompt_page` (the Prompt list), `read_prompt` (one Prompt),
  `read_context_collections` (the Context list), `read_context_documents` (a Context's notes
  list), `read_context_collection` (one Context), `read_context_document` (one note), and
  `render_context` (a Context rendered for loading). Two more are not reads the window waits
  on: `refresh` (the Library's indexed refresh, whose failure is the Library status error
  Settings → Harnesses and the sync line show; a held one reports nothing) and
  `refresh_catalog` (Discover fetching newer picks; any answer fails it as a host answering
  with an error does, where the sandbox's own transport is only offline). `draft_eval` is the
  Add eval sheet's draft: the sandbox never runs Claude Code and answers fixed cases, while a
  faulted draft fails with the fault's words, or never answers for `hold`. A Resource's version
  list (`read_resource_revisions`, the details' Versions fact and the version history) and a
  version's files (`read_revision_files`, the version history's comparison) answer through
  their own reply. `mutate` is not a read: it is any change a window submits to the Library
  (a Delete, Turn off, Keep, a save); `busy` and `fail` refuse it as a write that failed (the
  view shows the Library as it is again, with the change's own notice), and `hold` leaves it
  submitted, so its expected result (a row gone, a row Off) stays on screen.
  An unknown name makes the scenario invalid, as an unknown route does.
- `answer`: `busy` (the read fails with `FailureClass::Busy`, as when admission is full),
  `fail` (`FailureClass::Storage`), or `hold` (the read never answers; its task parks without
  a wake, so the frame still settles).
- `times` (default: every matching read) and `after` (default 0): the first `after` matching
  reads answer normally, then `times` of them answer the fault, then they answer normally again.
  Each fault counts every read of its kind; with several on one read, the first that applies
  answers.
- `after_rows` (default `false`): only re-reads match, reads of a query the store already
  holds rows for (a list with at least one entry, or a detail already read). Reads before that
  neither answer the fault nor count toward `after` or `times`, so a `refresh-failed` scenario
  can fail the re-read after a change however many reads opening the route took. Only the
  query store's reads (Resource, Prompt, Context, Sources) have rows; a direct read never matches.

The verify mount installs them as `desktop_app::verify_faults::VerifyFaults` (a gpui global,
compiled only for tests and the `verify` feature, never into a release) before the window
opens, and the desktop's reads consult them where they run. Direct reads go through
`supervisor::proposals::execute_direct` (Usage, project trust, install previews, approvals,
marketplace sharing). Resource page and detail, Prompt, and Context reads run on the
supervisor's lanes for the query store: `ControllerLane::fault_query`
(`supervisor/controller/query_admission.rs`) answers a faulted one before it runs, settling its
query with the busy or failed error through `LibraryQueryStore::complete_read`, or never
settling it for `hold`. The Sources list's read is answered the same way where it runs
(`supervisor/sources.rs`), and the Evals overview's in `supervisor/evals.rs`. `ControllerLane::fault_work` (`supervisor/controller.rs`) answers a
faulted version's files read through its reply, publishes a faulted `refresh` as a failed
reconcile's status, and publishes a faulted `mutate` as a failed write. The catalog refresh
consults them in `CatalogService::refresh`.

Count from what the route really does: a route may read more than once as it opens (Usage reads
again on every Library status update), and how many of those land before the first frame
settles depends on task order. Fault all of them or none rather than one by position.

### Acts

Every act is real input dispatched to the window (`Window::dispatch_event` /
`dispatch_keystroke`), so hit testing, focus, and key bindings behave as for a person.

- `{"click": <query>}`: mouse move, press, and release at the center of the one matching control.
- `{"activate": <query>}`: presses Tab (up to 64 times) until the one matching control reports
  focus, then Enter. Fails when the control has no observed focus binding.
- `{"type": {"target": <query>, "text": "…"}}`: clicks the target, then types each character.
- `{"key": "cmd-k escape"}`: keystrokes in GPUI's syntax, space-separated, each validated when
  the scenario is read.
- `{"wait_ms": 1000}`: no input; the test clock advances by that many milliseconds in 100 ms
  steps, settling after each, so a chain of timers (a busy read's retries after 250 ms, then
  500 ms) fires in order.
- `{"scroll_to": <query>}`: turns the mouse wheel over the window's largest painted scroll area
  (a `scrollview`, such as Settings' `settings-scroll`), one 120 px step at a time (up to
  40), until the one matching control is painted wholly inside the viewport: how a scenario
  reaches a control below the fold of a long page. Expectations then see the scrolled frame.

An act's target must match exactly one painted control: none fails with `nearest:` candidates,
several fails listing them. After each input the executor runs ready tasks and draws until
nothing is queued (at most 50 rounds); after each act it also advances the test clock by 100 ms,
so input debounces (40 ms) fire but tooltip delays do not. Only `wait_ms` lets more time pass.

### Expectations

Checked on the settled frame after the last act:
`{"present": <query>}`, `{"absent": <query>}`, `{"focused": <query>}` (exactly one match, and it
holds focus), `{"disabled": <query>}` (exactly one match, and it is disabled),
`{"selected": <query>}` (exactly one match, and it is the selected item of its set, such as the
current sidebar item), `{"count": {"query": <query>, "count": N}}`. Focus is read from the frame
as drawn, so a control inside a cached view reports it too.

`{"never": <query>}` is checked on every frame drawn while the scenario runs, not only the last:
the frames settling after mount, during each act's input, and after each act's quiet period,
including the frame after every task (GPUI's test mode redraws a dirty window as each update's
effects flush). It catches a state that flashes past, such as an error shown while a busy read
retries. A failure names the first frame that matched, by when and settle round:
`never(button "Try again")` → `present after act 0, round 2: button "Try again"` (or
`before any act, round 1`, `during act 1, round 1`; acts count from 0). Frames are read this way
only in scenarios that have a `never`, so other scenarios cost nothing extra. Like the other
expectations, it is skipped when an act fails.

### Queries

`{"role": "…", "name": "…", "id": "…"}`, at least one field. Queries see the nodes
`.test_support()` observes (gpui-base's accessibility snapshot), and only painted ones: a row
scrolled out of a list or a hidden pane does not match.

- `role`: one of the ARIA-style names below, or any lowercased accesskit role name
  (`listboxoption`, `textinput`, `label`, `image`, …), which matches that role alone. An unknown
  name is rejected when the scenario is read, listing the valid ones.

  | Name | Matches accesskit roles |
  |---|---|
  | `button` | button, defaultbutton |
  | `textbox` | textinput, searchinput, multilinetextinput, emailinput, passwordinput, numberinput, phonenumberinput, urlinput, editablecombobox |
  | `listitem` | listitem, listboxoption, treeitem |
  | `heading` | heading |
  | `link` | link |
  | `checkbox` | checkbox, menuitemcheckbox |
  | `radio` | radiobutton, menuitemradio |
  | `tab` | tab |
  | `menuitem` | menuitem, menuitemcheckbox, menuitemradio |
  | `switch` | switch |
  | `combobox` | combobox, editablecombobox |
  | `option` | listboxoption, menulistoption |

  Reports (`a11y_summary`, failures) name roles by their accesskit names.
- `name`: the accessible label, exact and case-sensitive. Labels are often longer than the
  visible text: a Resource row is `"Code Review, Skill in the Library"`. Copy names from
  `a11y_summary`.
- `id`: the last element id of the node's path as GPUI displays it (`resource-search-control`).

A failed query reports up to three `nearest:` candidates: painted nodes with the query's role
(any role if it gives none) ranked by edit distance from the queried name (or id).

Rules checked on every scenario's settled frame: every interactive control has a name, and
every painted one lies inside the viewport. A collection row (list row, grid cell, tree item)
or a link cut by the top or bottom edge is allowed, like a row scrolled out entirely: scrolling
reaches it, and so is a control inside one or on its line. So is a control the top or bottom
edge cuts inside an observed scroll area (`Role::ScrollView`, such as Settings'
`settings-scroll`): a form at the end of a long page. A row running past the side, or any
other control cut by any edge, fails. A painted `alert` and a painted empty state
never show together (`rule: an alert and an empty state never show together`): a failed read is
not an empty one. Which nodes are empty states is the app's call, through
`VerifyApp::is_empty_state` (the default marks none, which turns the rule off); Kitling marks
`status` nodes whose id is `empty` or ends in `-empty` or `-empty-state` (`desktop_ui`'s
`EmptyState` ids, such as `prompts-empty-state`, and inline ones such as `contexts-list-empty`).
A frame that never settles fails with `not settled`.
Every observed element meets the naming rules too: headings, dialogs, alerts and status regions
are named (a heading's text child does not name it; its label does); no name carries a
decoration glyph (`✓ ⚑ ‖ |`) or leading Markdown markup, except code; and a labelled element has
a role (`rule: a labelled element has a role`). Verify does not force accessibility on, so cached
views render as they do without a screen reader attached; keyboard focus is checked through the
`focused` expectations and the frame summary, not through the AccessKit tree.
Warnings and errors logged while a scenario runs are reported in `logs`.

### Executors

- `cargo test -p kitling`: `apps/desktop/src/verify_app_tests.rs` runs every registered
  scenario through `gpui_verify::semantic::run_scenario` under `TestAppContext` (light theme,
  regular width, no Metal), one test per route (a route with many scenarios has several, each
  running a share) so they run in parallel, and fails listing each scenario's failures, among
  them a last frame whose headings do not outline the page. `every_route_has_a_scenario_test`
  fails when a route with scenarios has no test, and `every_part_of_a_route_has_a_test` when a
  share of one has none. Each test authors the fixture Library into a temporary folder beside the home
  it prepares the app with, and every scenario starts pristine there as under the runner
  (`gpui_verify::pristine`: that home put back as before the first scenario, and its own copy
  of the Library), so a seed written into the home never reaches the next scenario. It also checks the
  registry with `gpui_verify::scenario::validate_registry` (unique ids, ids that start with their
  route, valid key literals), which the runner repeats before every run.
- `kitling-desktop verify`: the same scenarios on Metal, every theme × width, with PNGs.

Both run `gpui_verify::driver::check` (the act, settle, and evaluate loop) over a `Driver`
(`VisualTestContext` or the runner's `PlatformWindow`), and mount through `KitlingVerify`
(`crates/desktop-features/src/verify/mount.rs`: `prepare_app`, `app_root`, `release_library`).

### Ad hoc scenarios

The same shape as JSON. Unknown fields anywhere are rejected (exit 2, naming the field):

```json
{"id":"adhoc/search","route":"resources","seed":{"fixture":"library"},
 "acts":[{"type":{"target":{"role":"textbox","name":"Search resources"},"text":"review"}}],
 "expect":[{"count":{"query":{"role":"listitem"},"count":3}},
           {"present":{"role":"listitem","name":"SQL Review, Skill in the Library"}}]}
```

## Orchestrator (`cargo xtask verify`)

```
cargo xtask verify [--changed[=<base>]] [--scenario <glob>]... [--adhoc <file>]
                   [--update-baselines] [--no-shots] [--skip-gates] [--no-cache] [--json]
cargo xtask verify --full [--update-baselines] [--no-shots] [--no-cache] [--json]
```

1. Disk guard: before any build, `cargo metadata` names this workspace's build directory. If it
   does not exist yet (a cold build, about 30 GB) and its volume has less than
   `CONFIG.disk.cold_build_min_free_gib` (40 GiB) free, the run exits 2 explaining how to free
   space (`cargo clean` in trees no longer used, or removing worktrees you have finished with).
   A warm build under `warm_build_min_free_gib` (10 GiB) only warns. Skipped
   when `CI` is set.
2. Gates, failing fast, at one of two levels. `--skip-gates` skips them while iterating on one
   scenario (such a run never stamps).

   | Default (`--changed`, or no flag) | `--full` (locally, before merging) |
   |---|---|
   | `cargo fmt --all --check` | same |
   | `cargo xtask arch`: dependencies point inward ([01-architecture.md](internals/01-architecture.md)); known violations are ratcheted in `xtask/arch-allowlist.toml`, so after a fix run `cargo xtask arch --prune` | same |
   | `cargo xtask refusals`: no new test assert accepts any error (`assert!(x.is_err())`, [testing.md](testing.md)); the count left is ratcheted in `xtask/src/commands/refusals.rs` (`KNOWN`), so after a fix lower it to the count the check prints | same |
   | `cargo xtask skills`: the agent skills in `.claude/skills` match the repository (a copied upstream guide is from the pinned `gpui-component` rev, and the repository paths and Rust items the skills name exist); after a gpui-component bump run `.claude/skills/kitling-gpui/scripts/sync-upstream.sh` | same |
   | `cargo clippy -p <changed packages> --all-targets --locked -- -D warnings` | `cargo clippy --workspace --all-targets …` |
   | `cargo clippy --workspace --locked -- -D warnings` (the plain build: catches test-support-only code leaking into it, without code generation) | same |
   | the scoped tests (below) | `cargo nextest run --workspace --locked` |
   | the scenarios `--changed` selects | every scenario |

   Scope (`CONFIG.tests`, decided by `gpui_verify_xtask`'s `scope::select` and printed as
   `verify: gate scope: …` lines and `gate_scope` in the report): the diff against `<base>`
   (default `HEAD`, uncommitted and untracked files included, baselines ignored) maps each path
   to the workspace package whose directory holds it (`cargo metadata --no-deps`). A changed
   package is linted with every target; it and every workspace package that depends on it,
   directly or not, are tested. A path in `CONFIG.tests.workspace_wide` (`Cargo.toml`,
   `Cargo.lock`, `rust-toolchain.toml`, `.cargo/`, `patches/`) checks the whole workspace, as
   `--full` does; a path in no package (docs, scripts) needs no test.

   `desktop-features` (the presentation crate) is module-scoped: a changed `.rs` file under
   `crates/desktop-features/src/` selects the tests under its module (`src/` and `.rs` stripped,
   `mod.rs` and a `tests.rs` file mapping to their directory, a `foo_tests.rs` sibling to `foo`,
   and a file included with `#[path]` to its includer). A change to its shared modules
   (`CONFIG.tests.module_scoped[].shared`: `lib.rs`, `actions.rs`, `keymap.rs`, `presenters.rs`,
   `features/`, `shell/`, `verify/`, `routes/mod.rs`, …), any other file of the package, or a
   change to a crate it depends on runs its whole suite. `kitling` (the binary: composition
   root, infrastructure, and `verify_app`, whose test runs every scenario) depends on it, so its
   suite runs too.

   Tests run under `cargo nextest run` when `cargo nextest --version` succeeds, with a filterset
   such as `-E '(package(desktop-features) & test(/^routes::usage::usage_view::/))'`; otherwise under `cargo test` with name filters, after a
   one-line hint to install nextest. Either way they run with a throwaway `HOME` inside the run
   directory (`CARGO_HOME` and `RUSTUP_HOME` pinned to the real ones first). Under nextest the
   ten slowest tests are printed after the step and listed under `gates[].slowest` in the
   report.

   Cache: each passed step is recorded in `target/verify/gates.json`, keyed by its full command
   line (so a different scope is a different step) and the tree (`HEAD` plus a SHA-256 of the
   whole repository's diff and untracked files, ignoring the baselines). A later run on an
   identical tree prints `verify: gate <name> cached` and skips it, so a rerun or
   `--update-baselines` after a passing run does not run the gates again. Any tree change drops
   every entry; a step that passed while the tree changed is not recorded. `--no-cache` runs
   every step (and records them again).
3. Sandbox: `target/verify/<run-id>/` holding `home/`, `data/` (filled by `CONFIG.prepare_data`:
   a copy of `apps/desktop/tests/fixtures/library`, validated and regenerated when its schema is
   stale, which the runner gets as `--data-dir`),
   `out/`, and the marker file. `run-id` includes the worktree name, so parallel runs never
   share files. The runner runs with a cleared environment: only `PATH`, `TMPDIR`,
   `RUST_BACKTRACE`, and `RUST_LOG` are inherited, plus `HOME=<sandbox>/home` and
   `KITLING_VERIFY_SANDBOX`.
   Before creating it, the run prunes older run directories in two tiers, both counts including
   this run: the newest `CONFIG.retained_runs` (10) stay whole; older ones up to the newest
   `CONFIG.retained_reports` (50) are stripped to `report.json` and `out/` (the shots the report
   names), so a batch of runs keeps every report; older ones still are removed. `last-pass`,
   `gates.json`, `gate-blocks`, and anything not named like a run id are never touched. Each
   whole run holds its own staged runner (`<binary>-verify`): `std::fs::copy` stages it as an
   APFS clone, which costs nothing until the next build replaces `target/debug`'s binary, after
   which the run's copy is the only owner of those blocks (about 130 MB per whole run; a
   stripped run is its `out/`, 1–18 MB).
4. Selection: `--changed` maps the diff against `<base>` to scenario globs.
   `crates/desktop-features/src/routes/<route>/**` selects that route's scenarios; anything else under
   `crates/desktop-features/src/`, `theme.json`, or an unknown desktop path selects all
   (`CONFIG.selection`). No desktop change selects none (the gates still run). No flag, or
   `--full`, selects all. Globs resolve against `kitling-desktop verify --list`: a derived route
   prefix with no registered scenario selects all, and an explicit `--scenario` glob that
   matches nothing exits 2 listing the ids. The runner is built and listed before the gates, so
   a mistyped glob fails in seconds.
5. Run the runner, stream its lines, and write `target/verify/<run-id>/report.json`
   (`{ "schema", "ok", "selection", "gate_scope", "gates": [{"name", "command", "status":
   "passed"|"cached", "seconds", "slowest"}], "results": [...], "summary": {...},
   "baselines": [...] }`). Runner exit 7 with a complete summary still writes the report
   (`ok: false`) before xtask exits 7. A runner still going after `CONFIG.runner_timeout`
   (30 minutes) is killed and xtask exits 7 without a report.
6. Baselines: `apps/desktop/tests/visual-baselines/<scenario-with-dashes>.<theme>.<width>.png`
   plus `manifest.json` (`{"fingerprint": "…"}`). Compared only when the fingerprint matches;
   otherwise `skipped`. A pixel differs when any channel differs by more than 8; a shot fails when
   more than 0.1% of its pixels differ, and a diff PNG is written beside it.
   `--update-baselines` rewrites them and the manifest, and refuses (exit 4, nothing written)
   unless every frame passed.
7. `target/verify/last-pass` (`{"head", "diff_sha256", "scope"}`: `HEAD` plus a SHA-256 of the
   `apps/desktop` and `crates` diff and untracked files) is written only when the gates ran, the
   selection was complete, at least one frame ran (unless no scenario was needed), screenshots
   were captured (a `--no-shots` run that had frames never stamps), and the tree did not change
   during the run. Under `--update-baselines` that check ignores the baseline
   folder, then the full tree is stamped. `scope` is `changed` for the default gates and `full`
   for `--full`; `cargo xtask verify-stamp --check` and the Stop gate accept either for the
   current tree (a stamp without `scope`, from before scopes, counts as `full`).

Exit codes: `0` pass, `2` usage (or a refused cold build), `4` a gate or frame failed or a
baseline regressed, `6` an artifact could not be written, `7` a scenario or the runner could not
run.

### Library copies (`--library-copy`)

```
cargo xtask verify --library-copy <library> --adhoc <scenario.json>
                   [--runs N] [--release] [--fresh-snapshot] [--json]
```

Runs one ad hoc scenario whose seed is `"library_copy"` on a copy of a real Library (a
person's own, such as `~/Library/Application Support/Kitling/Library`), `N` times (default 5),
each on a fresh copy, and reports the app's own timings (see
[performance.md](performance.md#library-copy-timing-runs)). The Library stores absolute paths
into its person's home (Installation receipts, Targets' install roots, Native sources, a
symlink a link-only source left), and the sandbox's `HOME` does not change paths already in
the database, so a plain copy would let a frame delete the person's real harness files. The
rules:

1. **Only read the real Library and home.** The database is snapshotted with SQLite's online
   backup from a read-only connection (consistent while the app writes), the rest of the
   Library folder is cloned (`cp -c`, APFS clones), once, into
   `target/verify/library-snapshot/` (git-ignored). Other databases in the folder (an
   upgrade's backup) and lock files stay behind. `--fresh-snapshot` takes it again.
2. **Clone only the harness folders the Library names**: each Installation receipt's
   artifact root and each Native source, the symlinks beside them, and the folders those
   links point into (a link-only source into `~/.claude/plugins/...`), followed until none is
   left; Targets' install roots are made empty. Never a whole harness home. A copy never
   writes through a copied link: a destination under a symlink is skipped, and one that exists
   is refused.
3. **Point every path at the sandbox.** Each run clones the snapshot into
   `target/verify/library-copy-<time>/run-<n>/`, then rewrites every text value of every
   ordinary table (`storage::library_copy::rewrite_database`; triggers set aside and put back
   in one transaction; length-prefixed usage keys keep their lengths) and every symlink's
   target: the Library's own folder to the copy, the real home to the sandbox's home. Plans
   are read after the rewrite (artifact ids are digests of their paths), never reused.
4. **Fail closed.** `storage::library_copy::scan` trusts no list of columns: it reads every
   text and blob value of every table, and every symlink in the copy and its home. Any mention
   of the real home (in any letter case, JSON-escaped or not) that does not continue into the
   sandbox, any value, JSON string, or length-prefixed segment that is an absolute or `~`
   path outside the sandbox, any `..` climbing out of it, any other database file in the
   copy: one hit refuses the run with exit 2 before the runner starts, listing the first 20.
   The runner checks again before every frame (it points the frame's own copy at its folder,
   then scans it, and the frame never mounts if anything is outside), and refuses a
   `"library_copy"` scenario in any sandbox without the copy's `library-copy.json`.
5. **Keep it local.** Shots and reports show the person's Resource names: a copy run never
   compares or records baselines, never stamps `last-pass`, never runs in CI, and nothing from
   it is committed. After each run only its `out/` (shots) and `performance.jsonl` stay; the
   copied Library and home are removed.

What differs from the other runs, so the copy behaves as the app does:

- The harnesses the copy has Targets for are chosen (configured as the person had), so
  deletes and Turn off reach the copied harness folders in the sandbox's home.
- The native `FSEvents` watcher runs (`ApplicationSupervisor::install_sandboxed_watching`),
  but only on the sandbox's folders: it refuses a root outside the sandbox.
- The app's performance ledger is written to `<run>/performance.jsonl`.
- One frame per run: the light theme at the regular width.
- `--release` builds the runner in release (a cold build of its own the first time); timings
  from a debug build mislead.

The copy's first open reconciles its harness folders before the first frame settles, which
takes a while on a large Library, so start a timing scenario with a `wait_ms` long enough for
that to finish. If the rewrite cannot be made safe for some Library, Export Library → Import
into a sandbox Library is the fallback: safe by construction, but without receipts, so
removing harness copies goes unmeasured.

### Two speeds

- Iterating: `cargo xtask verify --skip-gates --scenario '<route>/*'` (or `--adhoc <file>`) for
  shots in seconds, and filtered tests: `cargo test -p kitling <name>` or
  `cargo nextest run -p kitling -E 'test(/<module path>/)'`.
- Finishing: one `cargo xtask verify --changed`, which stamps `last-pass` (scope `changed`).
- Before merging: `cargo xtask verify --full` locally.

## Agent integration

- `CLAUDE.md` tells agents to iterate with `--skip-gates` and filtered tests, finish with one
  `cargo xtask verify --changed`, read every changed shot, and never give parallel agents their
  own compiling worktrees.
- `.claude/skills/kitling-verify/SKILL.md` covers the loop, writing scenarios, ad hoc runs, and
  baseline updates.
- `scripts/verify-gate.sh` and the `verify-gate` binary
  (`crates/gpui-verify-xtask/src/bin/verify-gate.rs`) implement a Claude Code Stop gate that
  blocks a session until `last-pass` matches its tree. `.claude/settings.json` wires them
  (`PreToolUse`/`PostToolUse` on Bash and edits, and `Stop`).

  Records live in `target/verify/sessions/<session>/`. Without a session id (an old hook, or
  `cargo xtask verify-stamp --gate` run by hand) a stop is decided on the tree alone, with the
  counter in `target/verify/gate-blocks`.
- Visual verification (`cargo xtask verify`) runs locally only. CI (`.github/workflows/ci.yml`)
  installs cargo-nextest (`taiki-e/install-action`, pinned by commit) and runs `cargo fmt`,
  `cargo clippy` (workspace, `dev-fps` and `verify`), `cargo xtask arch`/`refusals`/`skills`, `cargo nextest`,
  and `cargo deny`.

## Later

A live-app driver (`ui.tree`, `ui.act`, `ui.shot`, `ui.idle` on the `kitling.cli/1` socket, behind
the same feature) for flows that need real I/O. It reuses the scenario query, act, and expectation
types.
