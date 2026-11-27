# Library clarity: shared folders, delete, receive and select plan

Drafted 2026-11-24. Five changes that make what Kitling does to the user's files visible before
it happens, and one likely correctness bug found while researching them. The prompt was a review
of a competitor's skills feature (Orca, an agent IDE: a filesystem browser for skill folders with
cloud share links). Kitling does not copy its model; this plan takes the ideas that fit Kitling's
Library, undo and no-hosting rules, and checks each against the code first.

## Status (2026-11-24)

Phases 0–5 and both "Found along the way" fixes built 2026-11-24, uncommitted. A full
`cargo xtask verify --changed` (2026-11-25, 00:08) passed its fmt, clippy and test gates and 646
scenario frames; four Settings › Agents frames failed ("Check again" outside the viewport) from
another session's "Teach your agents" panel. Baselines for this plan's scenarios (every
`resources/*` but `discover-link-*`, and `usage/delete-bulk`) were then recorded: 272 frames,
204 files. Four consecutive full runs on 2026-11-25 (the last at 03:43) passed every gate
(fmt, arch, clippy, tests) and 646 scenario frames, with every baseline of this plan's scenarios
matching. Their only failures and baseline differences are another session's: four Settings ›
Agents frames ("Check again" outside the viewport, from its "Teach your agents" panel), its 16
Settings › Agents baselines, and 18 missing baselines for its scenarios (`discover-link-*`,
`settings/agents-kitling-skill-on`, `setup/existing-skills`). Baselines are not updated: the
Resources differences are the toolbar's new Select button, and the new scenarios have none yet.
The search field's minimum width dropped from 160 to 120 px so the toolbar stays one row at
720 px. The open questions were taken with their proposed answers
(evals travel in an export; a name clash offers Keep both and Replace yours; Delete is the only
bulk action); say otherwise to change them.

**Phase 0 (done 2026-11-24):**

1. Confirmed: Cursor, DeepSeek and Pi read Codex's `~/.agents/skills` copy of a "don't use on
   its own" Skill as usable on its own
   (`harnesses/tests/integration/shared_agents_folder.rs`, ignored until Phase 1).
2. Confirmed: `codex:user:user` and `deepseek:user:shared-agents` both write
   `~/.agents/skills/<slug>`. DeepSeek's delivery rewrites `SKILL.md`, deletes Codex's
   `agents/openai.yaml`, and leaves Codex Modified (same file, two ignored tests).
3. Codex ignores unknown `SKILL.md` frontmatter (its `SkillFrontmatter` has no
   `deny_unknown_fields`; https://developers.openai.com/codex/skills), so writing
   `disable-model-invocation` beside `openai.yaml` is safe. Codex itself still needs `openai.yaml`.
4. GPUI's macOS `application:openURLs:` forwards every URL, `file://` included, to
   `on_open_urls` (`patches/gpui-pre/gpui-pre-macos/src/platform.rs:1488-1510`), and windows
   accept file drops as `ExternalPaths` (`gpui-pre-macos/src/window.rs:3648-3703`).
5. Folder import keeps `evals/` in the Revision (`library-backend/src/tests/file_approvals.rs`).
6. An unmounted Project marks only its own sources Missing and removes nothing
   (`library-backend/src/tests/source_presence.rs`). Its receipt still reads InSync in a resource
   read; Phase 3 should not rely on that status.

**Phase 1 (built 2026-11-24):** `user_readers` in a spec's `[skill]` names the harnesses that
read its user skills folder (Codex: Cursor, DeepSeek, Pi; Claude Code's plugin folder: Cursor).
A spec test derives the real readers by running each harness's discovery over the others' folders
and requires the declared list to match. A Skill delivered there is rendered with every reader's
invocation fields, so a "don't use on its own" Skill carries `disable-model-invocation: true` in
`SKILL.md` and Codex's key in `agents/openai.yaml`; an allowed Skill renders byte for byte as
before. Inventory gives each user install folder to one available Target (a harness's primary
Target first, then built-in order), so DeepSeek's Shared Agents Target is unavailable while Codex
is set up. Settings › Harnesses shows "Still gets your skills from Codex’s folder
(~/.agents/skills)." on a reader that is installed but turned off. Not done: Project folders
declare no readers, and receipts left on a Shared Agents Target that became unavailable are not
cleaned up.

**Phase 2 (built 2026-11-24):** `DeletionArtifactPlan` carries `project_ids` and a
`reason: Option<DeletionBlock>`; the MCP DTO is unchanged. One Delete sheet
(`routes/resources/delete_sheet*.rs`) replaces both native prompts for single and Usage bulk
delete, as specified above, with one wording change: when every copy is in a Project the
sentence reads "…from your Library and Claude Code in comfy-app.", and one blocking copy shows no
reason line because the sentence already gives it. Scenarios `delete-locations`,
`delete-changed-copy` (renamed from `delete-blocked` once a changed copy could go to the
Trash), `delete-return-cancels` and `delete-escape` replace `delete-confirm`;
`resources/delete-locations-open` (seed `claude_code_and_codex`: Code Review in Claude Code's and
Codex's folders, "Show 2 folders" open) and `usage/delete-bulk` (seed
`claude_code_many_sessions`: twelve sessions, two Suggested to delete rows selected, "Delete 2
skills everywhere?") cover the rest. A deletion plan asked for at a version the Library no
longer holds (a Usage row read before its Resource changed) is now Stale, not a storage error;
the sheet reads the Resource's current version, shows that plan with "This changed since you
opened it.", and deletes only on a press.

**Phase 3 (built 2026-11-24):** an unreadable harness root used to scan as empty with no
diagnostic; `scan_user_harness` now lists the root first, so the failure names the harness and
folder, and a test proves its sources stay InSync. `SetupError::HarnessUnavailable` carries
{harness, folder} entries, and the refresh bar reads "Couldn’t read Codex’s folder (~/.codex).
Your skills there are unchanged." (several: a "Show folders" list). `ProjectSummary.folder` is
`Present | Missing | Unreadable`; Unreadable shows "Can’t read folder" with Open Privacy
settings (primary) and Check again, keeps Remove project in the ⋯ menu, is skipped by discovery
like a missing folder, and is not offered as an install Target. Scenarios
`resources/harness-unreadable` and `resources/project-folder-unreadable`. Not done: no
scenario shows the several-folders list (covered by a presenter test).

**Phase 4 (built 2026-11-24):** `harnesses::skill_archive` unpacks a zip (bundle limits; no
absolute paths, `..`, links, or case-only duplicate names; exec bits from the Unix mode; one top
folder or a root `SKILL.md`; Finder's `__MACOSX/` and `.DS_Store` skipped) into
`<support>/cache/opened-archives/<id>` (`runtime::opened_archives`), deleted when the sheet closes
and swept after an hour, then reuses `read_folder`. `SheetSource::Archive`; Import, a drop on the
window and `file://…zip` URLs (`OpenSharedSkill`, navigate only) open it; `Info.plist` registers
`public.zip-archive` as Viewer, rank Alternate. A name clash (folders too) offers Keep both (the
existing next-free-name import) and Replace yours (new app-only
`LibraryMutation::ReplaceWithFolder`, a new version with Undo). Export then open gives an
identical bundle digest, evals included. Add from Git splits pasted `/tree/` and `/blob/` links.
Changes from the spec: a refused source's button is Close, not Cancel, for folders too; a zip
opened at launch waits for the Library to attach. Choosing Keep both shows "Adds it as
code-review-2." (the slug the import assigns; the display name stays the same, so the Library
then lists two skills named Code Review). An unavailable Replace yours says why ("Your Code
Review was changed in Codex, so it can't be replaced here.").

**Phase 5 (built 2026-11-24):** `Selection` holds a `ManySelection { ids, anchor, cursor }`
beside the single selection (`selected_id()` is `None` while selecting). Toolbar Select, ⌘-click,
Shift-click, Space, Shift+↑/↓ and ⌘A enter it; Escape and Done leave it, reopening the details on
the anchor while it is shown. The bar's Delete opens the Phase 2 bulk sheet; a finished delete
ends selecting. `ResourceListEntry.head` (`ListedHead`) carries the head revision and bundle
digest from the list query. No row is ineligible: the engine refuses no Resource up front, only
copies its plan finds changed or blocked, which the sheet already reports. Selected rows hidden
by a filter stay selected and are counted. Scenarios `resources/select-many` and
`resources/select-many-delete`.

## Decisions

1. **Correctness before polish (proposed).** Phase 1 (what other harnesses read from
   `~/.agents/skills`) goes first: it may make a skill the user set to "don't use on its own"
   usable on its own in Cursor, DeepSeek or Pi.
2. **The delete confirmation names where it removes from (proposed).** One sheet, shown with the
   plan already fetched: one headline sentence naming harnesses and Projects, folders behind a
   disclosure, and a reason on anything that blocks it. Delete stays "everywhere" and permanent
   with no per-harness removal.
3. **Receiving a shared skill is opening its file (proposed).** Export a copy stays a plain
   `.zip` anyone can read. Kitling opens one, from Import, from Finder's Open With, or dropped on
   the window, into the existing Install sheet. Opening never installs; Install stays the user's
   click. No service, no links to a Kitling host (`vision.md:92`, `:103`).
4. **No new screens.** Everything here lives in an existing sheet, the Resources list, the
   Project header, Settings › Harnesses, or the refresh bar (no inbox or approval screens;
   one answer per screen).
5. **Not taken from the competitor:** cloud share links (a non-goal), a sources popover with
   per-folder counts (stats behind disclosure already cover it; revisit later), harness names on
   every row (competes with answer-first rows), and a version-matched guide command for
   Kitling's own agent instructions (the MCP instructions already ship in the binary,
   `apps/cli/src/mcp/server.rs:291-317`).

## Research basis

- **Competitor:** Orca at `54673497` (2026-11-24). Its delete dialog names host, folder and link
  counts, exact paths and blocked reasons from a dry run; its install-from-link review says
  "Opening a link never installs anything — you review it first."; its selection mode tags
  ineligible rows with a reason. Its own skills are ~3 KB stubs that load a guide from the binary.
- **Kitling, read 2026-11-24:** three code surveys plus direct checks, cited inline below. Facts
  marked [I] are inferred and are checked in Phase 0.

## Current state

### Shared folder

- Codex installs user Skills to `~/.agents/skills/{slug}` (`codex.toml` `[skill] paths`). When a
  Skill denies model invocation, Codex's render puts that only in `agents/openai.yaml`
  (`policy.allow_implicit_invocation`, `codex.toml` `[[skill.supplemental]]`), not in `SKILL.md`.
- Cursor, DeepSeek and Pi also read `~/.agents/skills` (their `shared_agents` roots) and express
  the same setting as `disable-model-invocation: true` in `SKILL.md`. [I] They would see Codex's
  copy without it, and may let the model invoke a Skill the user set not to.
- DeepSeek has a second user Target, `deepseek:user:shared-agents`, with install root `~/.agents`
  and skill path `skills/{slug}` (`deepseek.toml`), so it resolves to the same folder as Codex's
  user Target. [I] No code resolving that overlap was found; the rule is that two Targets never
  write one folder (`pi.toml:22-26`). Shared rendering (`inferred_shared_delivery`,
  `harnesses/src/shared_delivery.rs:562-594`) only applies to a Skill *discovered* there through
  two harnesses.

### Delete

- `ask_to_delete` shows a native `window.prompt` first; the plan is fetched only after the click
  (`routes/resources/resource_delete.rs:328-435`). A plan that isn't executable then opens a
  second prompt, "This item can't be deleted safely yet", listing up to 24 locations.
- `ResourceDeletionPlan` (`engine/src/usage/insights/deletion.rs:37-79`) already carries, per
  artifact, `display_path`, `harnesses`, `scopes` and `state` (Clean, Missing, Modified, Blocked),
  but no Project id and no reason text. Plans expire after 5 minutes
  (`library-backend/src/deletion.rs:20`).
- The desktop receives the engine type directly (`supervisor/library_handles.rs:428-440`), so no
  protocol change is needed. Bulk delete from Usage asks once, then plans and deletes each in
  turn (`resource_bulk_delete.rs`).
- A reusable custom sheet exists: `open_sheet_dialog` (`library_session_controller.rs:60-96`),
  used by Share.

### Receive

- Export a copy writes `<slug>.zip` with sorted `<slug>/<path>` entries, 0644/0755 modes, no
  manifest, and every Revision file including `evals/` (`runtime/src/marketplace_publish.rs:632-705`).
- Kitling cannot open it: Import sends any file to the single-Markdown importer, which refuses
  non-UTF-8 (`storage/src/authoring/resources.rs:494-506`); the Install sheet takes only
  `SheetSource::Folder | Resource` (`routes/library/install_sheet.rs:31-37`).
- `Info.plist` registers only the `kitling` URL scheme, with no document types
  (`apps/desktop/macos/Info.plist:25-35`); `on_open_urls` accepts only known `kitling://` links
  (`shell/approval_links.rs:49-71`, `:174-187`).
- The folder Install sheet computes a name clash (`library-backend/src/folder_install.rs:226-231`)
  but does not show it. Add from Git cannot parse a pasted `…/tree/<ref>/<folder>` URL.

### Unreadable folders

- An unreadable harness root becomes `SetupError::HarnessUnavailable`, shown as a generic
  "Couldn't refresh · Try again" bar (`desktop-app/src/setup.rs:435-473`,
  `library_collection_view.rs:657-670`). It names neither the harness nor the folder.
- Reconciliation treats permission errors as inconclusive and keeps sources present
  (`source_reconciliation.rs:631-653`), which is right. But `ProjectSummary.available` is
  `Path::is_dir()` (`storage/…/read_model.rs:73`), false on a permission error too, so a Project
  Kitling may not read (macOS Files and Folders privacy on `~/Documents`, `~/Desktop`) shows
  "Folder not found" with Remove project.

### Selection

- The Resources list has single selection (`routes/resources/selection.rs:10-16`). Usage has a
  checkbox set on one tab with no keyboard support (`usage_view.rs:208`, `:416-498`).
- `ResourceListEntry` (`read_models.rs:275-302`) has no precondition, which a `DeletionTarget`
  needs.

## Phase 0: prove it (tests and checks, no product code)

Each item is a failing (or passing) test or a written finding, added to this plan's Status.

1. **Codex copy read by another harness.** In `crates/harnesses/tests/integration/install.rs`
   style: deliver a Skill with model invocation denied to Codex's user Target; read
   `~/.agents/skills/<slug>/SKILL.md` as Pi's and Cursor's discovery do; assert the parsed
   invocation is denied. Expected to fail today.
2. **Codex and DeepSeek both active.** A home with `~/.codex`, `~/.dsh` and `~/.agents`: deliver
   one Skill; assert exactly one writer for `~/.agents/skills/<slug>` and that both Targets read
   InSync after a reconcile. Record what actually happens (double write, Modified loop, or
   handled somewhere not yet found).
3. **Codex ignores unknown `SKILL.md` frontmatter.** Check Codex's documented skill format: if
   it tolerates `disable-model-invocation`, Phase 1 can write it there. Record the source.
4. **Opening files in GPUI.** Check whether GPUI's macOS `application:openURLs:` delivers
   `file://` URLs for document opens and Dock drops into `on_open_urls`, and whether window
   drag-and-drop of a file is available (`gpui` skill).
5. **Folder import keeps `evals/`.** Import a folder with `evals/`; assert the Revision keeps it.
6. **Unmounted Project.** A Project whose folder disappears: assert what reconciliation and
   delivery do with its sources and receipts (expected: Missing, nothing removed elsewhere).

## Phase 1: one rendering for a folder several harnesses read

Fix direction, chosen after Phase 0 items 1–3:

- **Preferred:** declare in the specs that a user install folder has other readers. Codex's user
  skills folder (`~/.agents/skills`) is read by Cursor, DeepSeek and Pi. Delivery into a folder
  with declared readers renders like `inferred_shared_delivery` already does, with every reader's
  invocation fields (`catalog.rs:207-283`), so `SKILL.md` carries `disable-model-invocation` and
  `openai.yaml` carries Codex's key. Reuse `IncompatibleSharedSource` for conflicting values.
- **If Codex rejects unknown keys:** keep Codex's render as is and give DeepSeek/Pi/Cursor nothing
  new; instead make the listing honest (Compatibility for those readers: Lossy, "Ignores 'Don't
  use on its own'") and say so on the Resource.
- **DeepSeek's Shared Agents Target:** if item 2 shows a double write, drop that Target when
  Codex's user Target is active (Codex already writes the folder, and the declared readers cover
  DeepSeek). Keep it when Codex is absent.
- **Settings › Harnesses:** only where it changes a decision. When a harness the user turned off
  still reads a folder Kitling writes for another, its row adds one muted line: "Still gets your
  skills from Codex's folder (~/.agents/skills)." Without it, turning Cursor off looks like it
  stops delivery when it doesn't. Generated from the spec readers, never hand-written. No line on
  the writer, or when every reader is on: nothing there needs deciding.

Tests: Phase 0 items 1–2 pass; both Targets InSync; a spec validation test that a declared reader
exists and that no two active Targets resolve one install folder (closing the gap the Pi note
describes). Verify: `cargo xtask verify --changed`.

## Phase 2: a delete sheet that names where

- **Plan first.** `ask_to_delete` requests the plan, then opens the sheet. While it loads the
  sheet shows its title and a spinner in place of the body (no empty prompt).
- **Project ids.** Add `project_ids: Vec<ProjectId>` to `DeletionArtifactPlan`, filled from
  `source.project_id` and receipt Targets in `library-backend/src/deletion.rs`. The MCP
  `DeletionPlanDto` is unchanged.
- **Reasons.** Add `reason: Option<DeletionBlock>` beside `state` for Blocked and Modified
  artifacts (outside allowed roots, escapes the Project, bad link, can't inspect, changed in the
  harness), set where the state is decided (`deletion.rs:114-208`, `:662-686`).
- **Sheet.** A new `Sheet::Delete` through `open_sheet_dialog`, replacing both native prompts in
  single and bulk delete:
  - Title: "Delete Code Review everywhere?"
  - One sentence: "Removes it from your Library, Claude Code, Codex and 2 projects. This can't
    be undone." Harnesses in spec order, Projects counted; "Removes it from your Library." alone
    when it is installed nowhere.
  - Folders: one folder is shown inline under the sentence (`~`-shortened path); two or more sit
    behind "Show 4 folders", one row each with path, harness names and Project name. No folders,
    no disclosure.
  - Buttons: Cancel and "Delete skill" (the kind's noun; "Delete 3 skills" in bulk, "Delete 3
    resources" when kinds mix). Focus starts on Cancel.
  - Loading: title, a spinner in place of the sentence, and "Delete skill" disabled until the
    plan answers. A plan that fails to load says so in place of the sentence with "Try again".
  - Blocked: the sentence becomes "Can't delete it yet: 1 copy changed in Codex." The blocking
    rows sit first, each with its reason and "Show in Finder"; "Delete skill" is replaced (not
    disabled) by "Check again", which refetches. No second prompt.
  - Bulk (Usage now, Resources in Phase 5): "Delete 3 skills everywhere?" with the same sentence
    over their union. A blocked member gets one line, "Code Review can't be deleted yet: changed
    in Codex.", and the button counts only the rest ("Delete 2 skills"); the result notice stays
    today's "Deleted …/Didn't delete …".
- **Expiry.** On Delete, a plan older than 4 minutes is refetched. If it differs (precondition or
  artifacts), the sheet re-renders with "This changed since you opened it." above the sentence
  and waits for a second click.
- **Keyboard.** Return presses the focused button only; Escape cancels. The destructive button
  is never the default.

Tests: presenter tests for the sentence (none, one harness, harnesses plus Projects, blocked,
bulk); a controller test that the plan is fetched before the sheet and refetched when stale;
`deletion.rs` tests for project ids and reasons. Verify scenarios: replace `delete-confirm` with
`delete-locations`, `delete-locations-open`, `delete-changed-copy`, `delete-bulk`.

## Phase 3: say which folder couldn't be read

- **Harness roots.** Carry the harness and root of each `DiscoveryUnavailable` diagnostic
  through `SetupError::HarnessUnavailable` into the refresh bar: "Couldn't read Codex's folder
  (~/.codex). Your skills there are unchanged. · Try again". Several: "Couldn't read 2 AI harness
  folders" with the list behind Show.
- **Projects.** Replace `available: bool` with `folder: ProjectFolder { Present, Missing,
  Unreadable }` from `fs::metadata`'s error kind. Unreadable uses the same banner as "Folder not
  found" (`project_page_header.rs`): title "Can't read folder", body "Allow Kitling in System
  Settings › Privacy & Security › Files and Folders, then check again.", buttons "Open Privacy
  settings" and "Check again". Remove project stays in the ⋯ menu, not the banner, because the
  folder is still there. Missing keeps today's copy.

Tests: read-model test for each `ProjectFolder` state (a 000-mode folder for Unreadable);
presenter tests for the bar. Verify scenarios: `resources-harness-unreadable`,
`resources-project-folder-unreadable`.

## Phase 4: open a shared skill

- **Archive source.** `SheetSource::Archive { path }`. The backend unpacks into a private temp
  folder under the support directory, then calls the existing `read_folder`. Rules: the bundle
  limits (`harnesses/src/bundle_entries.rs:11-16`), no absolute paths, `..`, symlinks or
  duplicate case-folded names; exec bits from the entry's Unix mode; one top folder or a root
  `SKILL.md`. The temp folder is removed when the sheet closes. While unpacking, the sheet shows
  "Opening Code Review.zip" with a spinner; the source line then reads "From Code Review.zip",
  like a folder's.
- **Refused archives** say what was wrong and what to do, in the sheet, not a toast: "This zip
  holds 2 skill folders. Open a zip with one skill.", "This zip has a file outside its folder
  (../notes.md), so Kitling didn't open it.", "This zip is larger than 50 MB, Kitling's limit for
  one skill." One button, Close.
- **Ways in.** Import accepts `.zip` (to the sheet, not the Markdown importer). `Info.plist` adds
  `CFBundleDocumentTypes` for `public.zip-archive` with role Viewer and rank Alternate, so Kitling
  appears under Open With without claiming zips. File URLs from `on_open_urls` and a drop on the
  window open the sheet (per Phase 0 item 4). Like links, a file only opens the sheet.
- **Name clash shown.** When `name_taken`, the sheet says "You already have a skill named Code
  Review." with two choices, neither preselected: "Keep both" (installs as `code-review-2`, as
  upstream clashes do) and "Replace yours" (a new version of the existing Skill, with Undo).
  Install stays disabled until one is chosen, as the sheet already does for permission rows.
  Same files: "You already have this skill." with Close only; no Install button.
- **Add from Git.** Paste parsing: `github.com/<o>/<r>/tree/<ref>/<path>` and
  `…/blob/<ref>/<path>/SKILL.md` fill Repository URL, Branch or tag, and Folder.

Tests: archive unpack tests (traversal, symlink, limits, exec bits, two top folders, root
`SKILL.md`); an export-then-open round trip with an identical bundle digest; URL parsing tests.
Verify scenarios: `resources-open-archive`, `resources-open-archive-name-clash`,
`resources-open-archive-refused`.

## Phase 5: select several resources

- **Model.** `Selection` gains a mode: `Single(Option<ResourceId>)` or `Many { ids, anchor }`.
  Enter with a toolbar Select button or ⌘-click; Escape leaves (closing menus first).
- **Keys.** Space toggles; Shift+click and Shift+↑/↓ extend from the anchor (anchored to the
  resource, so filtering doesn't move it); ⌘A selects every visible row.
- **Bar.** Replaces the toolbar while selecting: "3 selected · Select all 11" on the left;
  "Delete 3 skills" (the Phase 2 bulk sheet) and "Done" (leaves selection) on the right. With
  nothing selected the left reads "Select resources" and Delete is disabled. Delete is the only
  bulk action in this phase. After a delete, selection mode ends and the result notice shows.
- **Details pane.** Closes while selecting (it shows one resource) and reopens on the anchor
  when selection ends.
- **Ineligible rows.** Dimmed, with a tag naming the state, not an instruction ("From a
  plugin"), and a tooltip with the fix ("Remove the plugin to delete it"). Reuses the rules the
  engine enforces, never a new list. The tag carries the meaning; dimming alone never does.
- **Precondition.** Add the head revision and bundle digest to `ResourceListEntry` so a
  `DeletionTarget` needs no per-row detail read.

Tests: selection model unit tests (range, toggle, ⌘A over a filter, anchor survives filtering);
a list keyboard test. Verify scenarios: `resources-select-many`, `resources-select-many-delete`.

## Found along the way (separate fixes)

- **Done 2026-11-24.** The eval runner's idle listing was `"{slug}: {description}"`
  (`eval-runner/src/arm.rs`); Usage counts the rendered name and description. `revision_facts`
  now counts `rendered_listing_text` over `harnesses::catalog::skill_document` (the `SKILL.md`
  delivery writes, `name` and `description` added when the entrypoint lacks them), as Usage does
  (tests `idle_tokens_*` in `eval-runner/src/tests.rs`).
- **Done.** The `DetailInReferences` comment said it runs on every save
  (`evals/scoring.rs:150`); it runs only for evals and the Evals overview. The comment was
  corrected.

## Ground rules

- Test first for every bug (Phase 0), exact outcomes, no real waits (`docs/testing.md`).
- One phase at a time in this tree; `cargo xtask verify --changed` at the end of each, reading
  every changed screenshot; `cargo build --workspace` as well.
- Copy follows `glossary.md` and DESIGN.md: "AI harness", sentence case, no ellipses in labels,
  plain verbs; run `ui-ux-review` on each phase's screens before calling it done.
- Never two Targets in one folder; nothing runs or gains permissions without the user; a file or
  link only opens a sheet.

## Order and size

| Phase | What | Size |
|---|---|---|
| 0 | Tests and checks | Small |
| 1 | Shared folder rendering | Medium (specs, delivery, validation) |
| 2 | Delete sheet | Medium (engine fields, new sheet, bulk) |
| 3 | Unreadable folders | Small |
| 4 | Open a shared skill | Medium (archive reader, plist, sheet) |
| 5 | Select several | Medium (selection model, keys, bar) |

## Open questions

1. Should Export a copy keep `evals/`? Proposed: yes; the evals are the skill's, and Phase 4
   brings them back in (Phase 0 item 5).
2. Name clash on open: is Replace yours (a new version) right for a file from someone else, or
   should only Keep both be offered?
3. Is Delete enough as the only bulk action, or should bulk Export a copy (one zip, one folder
   per skill) come in Phase 5, which Phase 4 would then need to open as several skills?

## Later

- Authoring several files in a Skill (editor file list, multi-file save, MCP `save` with files),
  then a "Move this section to a reference file" suggestion from the `DetailInReferences` check,
  labelled as cutting per-use cost, not idle cost.
- A Library sources disclosure listing the folders Kitling reads with counts.
- Custom harness specs loaded by the CLI and MCP server, not only the desktop app.
