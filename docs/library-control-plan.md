# Library control: turn off, tags, edits from harness folders, more harnesses, and reporting plan

Drafted 2026-11-29 from a review of a competitor (Skills Manager, a Tauri app that links skills
into 56 agents' folders). Kitling keeps its own model: every Resource goes to every active AI
harness on its own, and only exceptions are shown, in words. This plan takes the parts that fit.
Wireframes: [design/library-control/wireframes.html](../design/library-control/wireframes.html)
(frames L1–L12; read a frame's notes and States column before building it).

## Status (2026-11-30)

Phases run one after another in this tree (CLAUDE.md: never in parallel worktrees). Each phase
updates this section when it lands: what is built, what was cut, and the checks it ran.

**Phase 1 (buttons in the details panel): built.** Every underlined link in the Resource details
is a button. Versions is one borderless `quiet_button` ("1 version · added Jan 1 ›", id
`resource-versions-fact`, described "Version history") that opens Version history, which More
actions offers too (2026-12-02: this replaced the plain text beside a separate history
`icon_button`); its loading placeholder is the button's height. The Tags row's way to the tag
picker is the quiet "Add tag…" while a Resource has no tag, and a borderless `+` after its tags
(both named "Add tag"). Set up harnesses, Not sent to … · Send, Replace
/ Keep, Use <harness>'s version / Use Kitling's version / Open / Keep theirs, Take over these
copies (N), Remove copy / Try again, View change, and the body's "Title appears twice · Remove
one" are xsmall `ButtonRole::Neutral` buttons (the wireframes' bordered `.btn xs`). The detail
actions that were already borderless `toolbar_button`s (source-line Try again / Change source
folder / Open marketplace / Skip, Allow, a Marketplace row's action) moved to the same Neutral
role so the panel has one inline-action style; Update and Add stay Primary. Every action keeps
its event, id and accessible name. Not changed: the Library list's own "Set up harnesses" link
(outside the details). No See changes or Show in Finder action exists in the details today, so
no other icon button was added.

Checks run: `cargo fmt --all`; `cargo clippy -p desktop-features --all-targets -- -D warnings`
(pass); `cargo nextest run -p desktop-features -E 'test(/^routes::resources::/) |
test(/^shell::desktop_shell::/) | test(/^verify::/) | test(/^routes::library::/)'` (602 passed;
new assertions: the Versions fact is a label and Version history a named button, taken copy
choices are buttons); `cargo xtask verify --skip-gates --scenario 'resources/*'` (364 frames
passed; 166 baselines regressed, all from the details' taller Versions row and bordered
buttons, checked by eye, then re-recorded with `--update-baselines`). Scenarios now query these
actions as buttons (`detail-taken-copies`, `detail-edited-copy`, `detail-name-in-use`,
`select-no-harness*`, `select-every-harness`, `versions`, `history-attempts*`). Baselines of
other routes that show Resource details were not re-run here; the final `--changed` run covers
them.

**Phase 2 (Turn off): complete (back end, protocol, CLI and MCP, then the desktop UI).**
Built: `resource_off` (STRICT, WITHOUT ROWID, `ON DELETE CASCADE`) in `schema.sql`, edited in
place, portable; `LibraryStore::turn_off|turn_on|is_off|off_resources`
(`library_store/resource_off.rs`); an Instruction is refused with
`LibraryError::Validation(engine::mutations::InstructionStaysOn)`. Export/Import Library carry
it as an optional `off` list in the version-6 `state.json` (absent reads as none, so the version
stays and every earlier version-6 file still imports; an off id not in the package or naming an
Instruction makes the file damaged). It never touches a Revision or the authority. Engine:
`ResourceDetail::off`, `ResourceListEntry::off`, `ResourcePageRequest::only_off`
(`with_only_off`, echoed on `ResourcePage`, the storage filter `only_off`); `automatic_target_is_eligible`
returns false for an Off Resource. `LibraryMutation::TurnOff|TurnOn` (writes, neither trust
grants nor app-only) with `MutationOutcome::TurnedOff { removed, left: Vec<CopyLeft> }` /
`TurnedOn`; ledger kinds `turn-off`, `turn-on`. Backend (`library-backend/src/turn_off.rs`):
after the row commits, each receipt whose copy `ResourceDeletionPlan::receipt_removal` can
remove runs as its own journaled `RemoveAvailability`, linked aliases first; what stays (receipts
left = `Changed`, present native sources = `Own`) is reported. `TurnedOn` queues the Resource's
reconciliation (runtime `reconciliation_for_mutation`); the desktop invalidates both outcomes'
details. Usage: `HeldBack::Off` (checked right after Used), never a candidate nor likely unused;
the Usage presenter labels it "Off". Protocol: `resource_turn_off` / `resource_turn_on`,
`ResourceDto.off` and `ResourceSummaryDto.off`, `MutationDto.removed_copies` /
`copies_left`; goldens `request_resource_turn_off.json`, `response_resource_turn_off.json`, and
`response_resource_get.json` gained `off`. CLI: `kitling <kind> off|on <selector>` (README
updated; text output lists copies left). MCP: the existing `save` tool takes `off` with
`slug_or_id` and nothing else (not for instructions). architecture.md (Delivery › Turn off) and
glossary.md (Off) describe it.

Desktop (built 2026-11-29, second pass): details ⋯ Turn off / Turn on (`turn_off_label`) just
above Delete, never for an Instruction, disabled while the Resource's change is pending (the
Library route's new `pending_turn_offs`, which also holds Delete); no confirmation. The facts
lead with the Off line (`off_fact`: "Off · in your Library only", or "Off · Cursor still has
your own copy" from the receipts left and present native sources, plural "… still have your own
copies"), a power icon (new `apps/desktop/assets/ui/power.svg`, `power_icon()`) and an xsmall
Neutral Turn on; while off the delivery lines (needs attention, Not sent to, taken copies,
plugin lines, the exception) and the "Not installed anywhere" banner are hidden. List rows: "Off ·
<description>" (the plugin/origin-lead convention), ", Off" at the end of the accessible name,
kind icon (and grid card tile) at 0.4 opacity, never "Not installed anywhere". Filters › Off
(power icon, beside Needs attention) sets `LibraryViewState::only_off` → `with_only_off`, adds an
"Off filter" chip (attention and Off chips share `render_flag_filter`), is kept in navigation
history and cleared by Clear filters; the Off filter alone with nothing listed reads "Nothing is
off" with Clear filters. Selection bar: Turn off (power icon, Neutral) between Select all and
Delete; `selection_bar_labels` counts it ("Turn off 2") when the selection holds an Instruction,
hides it when only Instructions are selected, reads Turn on when every selected Skill/Agent/
Command is off; the selection now remembers each row's off state (`SelectedResource`) and is
refreshed when a page is accepted. Usage: a row's action line offers Turn off (Turn on for an
Off row) before Delete, not for an Instruction (`TrimRow::turn_off`), through
`UsageViewEvent::TurnOffResources` to the Resources route. One path for all of them:
`ResourceRoute::turn_off_resources` (`resource_turn_off.rs`) submits one mutation per Resource,
skips Instructions and pending ones, and reports a refusal as "Couldn’t turn off Code Review:
<reason>." (`turn_off_failed`); from the selection and Usage a success notice says "Turned off
Code Review and SQL Review" / "Turned off 3 resources" (`turned_off_notice`). Not done: no Undo
on those notices (Turn on is one click away), and the wireframe's Tag button (Phase 3).

Desktop checks run: `cargo fmt --all`; `cargo clippy -p desktop-features --all-targets -- -D
warnings` (pass); `cargo nextest run -p desktop-features` filtered to
`routes::{resources,library,usage}` and `verify::` plus off/turn tests (498 passed; new:
`the_off_fact_says_where_a_copy_was_left`, `a_failed_turn_off_says_what_and_why`,
`turning_off_several_names_them_or_counts_them`, `an_off_row_leads_its_description_with_off`,
`the_selection_bar_turns_off_all_but_instructions`,
`a_row_offers_turn_off_except_for_an_instruction`, the Off case of
`no_results_copy_names_only_the_active_criteria`); `cargo nextest run -p kitling -E
'test(/registry/)'`; `cargo xtask verify --skip-gates --scenario 'resources/*' --scenario
'usage/*'` (432 frames passed). New scenarios, baselines recorded: `resources/turn-off-menu`,
`off-details`, `off-own-copy` (Seed::EditedCopy: Cursor), `off-row-and-filter`,
`select-turn-off` (with Project Conventions selected: "Turn off 2"), `select-turned-off`
("Turn on 2"), `usage/turn-off-menu`. Re-recorded after checking by eye, since the new items
change them: `resources/filters-menu`, `add-eval-menu`, `marketplace-behind-menu`,
`select-many`, `select-many-delete`, `usage/row-menu`. `resources/library-couldnt-open-details`
(compact) regressed only in the run id printed in its error text, not from this phase; left as
it was.

Back-end checks run: `cargo fmt --all`; `cargo clippy -p storage -p engine -p library-backend -p
protocol -p runtime -p desktop-app -p desktop-features -p kitling --all-targets -- -D warnings`;
`cargo nextest run -p storage -p engine -p runtime -p protocol` filtered to off/turn/goldens/
transfer/portable/verdict tests (67 passed), including the new
`runtime execution::tests::turning_off_removes_kitlings_copies_and_turning_on_puts_them_back`
(Turn off removes Claude Code's copy, keeps a copy edited in Codex and reports it, an
all-harness pass delivers nothing, Turn on redelivers, an Instruction is refused),
`storage …::off_travels_with_the_library_and_makes_no_revision`,
`engine …::an_off_resource_is_eligible_for_no_target` (user Target and a Project added later),
the Usage verdict table's "off, though never used" row, and
`protocol golden_turn_off_request_and_reply`.

**Phase 3 (Tags): complete (back end 2026-11-29, desktop verified 2026-11-30).** Built:
`domain::identifiers::{typed_tag, tag_name}` (lowercase words and hyphens, "Code Review" →
"code-review"). Engine: `ResourcePageRequest::tag` / `with_tag(ResourceTagFilter::{Tag,
Untagged})`, echoed on `ResourcePage`; `LibraryStatusReadModel::{tags: Vec<TagSummary>,
untagged_count}` (`TagSummary { name, resource_count, switchable: Vec<TagMember>, idle_tokens }`:
its Skills/Agents/Commands with `off`, and the user-scope listing tokens of those on, summed per
harness, largest kept); `LibraryMutation::ChangeTags { change: TagChange::{Add, Remove, Rename,
Delete} }` → `MutationOutcome::Retagged { resource_ids }`. Storage: the tag filter in
`resource_index` (bound after the attention parameter), `LibraryStore::tag_summaries`
(`library_store/tags.rs`, counts cover what the Library lists, so global instructions count in
none), `ResourceAuthoring::change_tags` (`authoring/tags.rs`: one `commit_metadata` publication,
a new revision per changed Resource, recorded as the actor's origin; no bundle is rewritten and
no copy goes out of date, since tags are not delivered). Backend: ledger kind `tag-resources`
(evidence `untag-resources`, `rename-tag`, `remove-tag`); the desktop invalidates the changed
Resources and the status. Protocol: `MutationOutcomeName::Retagged` only; no request, CLI command
or MCP tool for bulk tagging (the CLI's `--tag` on create/update stays the way to tag from a
terminal).

Desktop: Details › Tags row of xsmall Neutral buttons (`resource-tag`, accessible "Open tag
review") → `ResourceRouteEvent::ShowTag` → shell `show_tag`; Filters › Tag submenu (each tag with
its count, divider, Untagged) and the "Tag is review" / "Untagged" chip
(`resource-tag-filter-chip`); sidebar Tags group under Projects (`primary-nav-tag`, counts, shown
once a tag exists; All resources is not active on a tag page); a tag's page
(`LibraryViewState::{tag_filter, tag_page}`, kept in navigation history; `tag_page_header.rs`: tag
icon `apps/desktop/assets/ui/tag.svg`, name, ⋯ Rename tag (dialog) / Remove tag (confirm prompt),
summary, Turn off these N / "2 of 4 are off" + Turn off the other 2 / "Off · costs nothing now" +
Turn on these N through Phase 2's `turn_off_resources`); the page leaves for All resources when a
status no longer lists its tag (`leave_vanished_tag_page`); selection bar Tag button and popover
(`selection_tag_popover.rs`: tri-state `gpui_base::Checkbox` with "2 of 3", New tag field
normalised as typed, Add; the list scrolls past 240 px). Copy is in
`routes/library/tag_presenters.rs`, pinned by its tests.

Back-end checks run (2026-11-29): `cargo fmt --all`; `cargo clippy -p domain -p engine -p
storage -p library-backend -p protocol -p runtime -p desktop-app -p desktop-features -p
kitling-cli --all-targets -- -D warnings` (pass); `cargo nextest run -p domain -p engine -p
storage -p library-backend -p protocol` filtered to tag/golden/operation-kind/page tests (47
passed), including `storage …::tags_count_their_resources_and_filter_the_list`, `storage
authoring::tags::tests::a_change_applies_to_one_resources_tags`, `library-backend
…::a_tag_change_is_one_operation_with_a_version_for_each_resource_it_changes` and `domain
…::a_typed_tag_becomes_lowercase_words_and_hyphens`.

Changed on 2026-11-30 after looking at the screens: **sidebar density.** The fixture Library has
12 tags, and listing them all pushed Usage and Evals under the sidebar's footer at the regular
size. The Tags group now lists the five tags with the most Resources (ties by name; the open tag's
page keeps its item even when it is not among them), then a muted "Show 7 more" row
(`primary-nav-tags-toggle`, chevron) that lists the rest in place and reads "Show fewer" once
open (`sidebar_tags`, `SIDEBAR_TAGS_SHOWN`). The group is ordered by count, then name, in both
states, so opening it only appends; this departs from the wireframe's "by name". Opened, the
12-tag group still overflows at the regular size (the sidebar's list scrolls; the last item draws
under the footer, a vendored `Sidebar` layout quirk left as it is). Copy: one of a tag's two
members off reads "1 of 2 is off" and "Turn off the other one" (not "the other 1").

Checks run (2026-11-30): `cargo fmt --all`; `cargo clippy -p desktop-features --all-targets -- -D
warnings` (pass); `cargo nextest run -p desktop-features -E 'test(/tag/) | test(/^verify::/) |
test(/sidebar/)'` (34 passed); `cargo nextest run -p kitling -E 'test(/registry/)'` (13 passed,
every scenario's expectations). The tests include the new view tests in
`routes/resources/resource_tags_tests.rs`:
`a_tag_leaves_the_sidebar_with_its_last_member` (the sidebar lists "review, 1 resource", its page
opens from it, and after the real `ChangeTags` Remove the item is gone and the page is back on All
resources), `a_tag_page_turns_off_only_its_tagged_skills_agents_and_commands` (a Skill and an Agent
tagged with an Instruction: the button reads "Turn off these 2" and turns off exactly those two,
not the Instruction nor an untagged Skill), `a_tag_in_the_details_opens_its_page`; and the
presenter tests `the_sidebar_lists_the_most_used_tags_then_shows_the_rest_on_request` and the
one-off case of `a_tag_page_turns_off_what_is_on_and_on_once_all_are_off`. `TempLibrary` gained
`create_tagged`. New scenarios, screenshots read in light/dark, regular/compact, baselines
recorded: `resources/tags-details`, `filters-tag`, `select-tag` (Code Review, SQL Review and Fix
Lint: "quality, 2 of 3", "database, 1 of 3", New tag focused), `tag-page` (Seed::ClaudeCodeSessions:
"2 resources · about 44 tokens at the start of every session"), `tag-page-some-off`,
`tag-rename-dialog`, `tag-rename` (renamed to code-review; the page and sidebar follow), and
`tags-show-more` (regular only, as the compact window hides the sidebar). The tag pages open from
the details' tag button so they run at both widths. `cargo xtask verify --skip-gates --scenario
'resources/*'` (418 frames passed; 270 baselines regressed, every one from the sidebar's Tags
group, the details' Tags row, the selection bar's Tag button, the Filters menu's Tag item, or the
pointer's resting row after the longer Filters menu; checked by eye from diffs and side-by-sides,
then re-recorded). `resources/library-start-new` (compact) regressed only in the date in its
text, not from this phase, and was left as it was. `cargo xtask verify --skip-gates` over
`prompts/*`, `contexts/*`, `discover/*`, `usage/*`, `evals/*`, `settings/*` (470 frames passed;
160 baselines regressed, each only inside the sidebar at the regular size, from the Tags group;
checked, then re-recorded). architecture.md (Delivery › Tags) and glossary.md (Tag, Tag page,
ChangeTags) describe what is built.

**Phase 4 (What an update changed): complete (2026-11-30).** Built: `similar` in the
workspace; `engine::revision_changes` (pure `compare_files`: per file added/removed/kept, +/−
counts over every line, binary, executable bit gained or lost, runs code, the description's
change first; listed lines bounded by a `ChangeBudget` of 5,000 lines / 512 KiB, a file cut
short says so); `LibraryCommand::ReadRevisionChanges` read by `LibraryStore::revision_changes`
(a Revision against its parent, from pinned bytes, nothing stored); `runtime::revision_changes`
for a waiting update (held for a paused or edited copy, or offered with Update automatically
off) against the current version. Desktop: the open version in Version history is headed
"Changed from the version before" with the changed-file list (`+N −M`, "new · runs code",
"not allowed yet" with Allow, "changed" for binaries, "image.png changed" in the diff), then the
diff: first 200 lines, then Show all. The history still opens on the newest earlier version
(Use this version); the current version now expands too. See changes (icon button, tooltip =
name) on the source line after an applied update and View change open the history on the
current version (`select: Some(head)`); See changes with an update available, and on the
follow banner beside Use update, opens an "Update waiting · not used yet" row headed "What the
update changes". The old `desktop_app::revision_diff` is deleted. Cut: none.

Checks run (2026-11-30): `cargo fmt --all`; `cargo clippy --all-targets -- -D warnings` for
engine, storage, library-backend, runtime, desktop-app, desktop-features and `kitling` (pass);
`cargo nextest` on the engine/library-backend/runtime diff tests (7 passed) and
`-p desktop-features -E 'test(/version|history|follow_banner|source|change|restore|use_this|verify/)'`
(pass). `cargo xtask verify --skip-gates --scenario 'resources/*'`: the four new scenarios
(`version-diff`, `version-diff-script`, `version-diff-long`, `update-waiting-see-changes`)
pass and their baselines are recorded after checking each shot; `version-diff-long` checks the
`+263 −0` count, since Show all sits below the fold (unit test
`long_changes_show_their_first_200_lines_then_show_all` pins it). `versions` and
`history-attempt*` regressed from the current version's new expand mark and the new diff
layout; checked by eye and re-recorded. `library-start-new` (compact) still differs only in its
date, as before, and was left. architecture.md (What a version changed) describes the read.

**Phase 5 (Edits in harness folders flow back): complete (2026-11-30; back end first, then the
second pass and the last mile below).** Built:

- Domain: `RevisionOrigin::EditedInHarness { harness, path }` (portable path; portable history
  rewrites an absolute one; `origin_for_change` drops it like `AdoptedFromSource` when bytes
  are unchanged). Storage: `CopyOrigin { Adopted, EditedInHarness }` on
  `ResourceAuthoring::record_copy_revision`; `RevisionOrigins::insert_edited_in_harness`; the
  list query adds `ResourceListEntry::edited_in: Option<EditedIn { harness, at_ms }>` (head
  origin) and `waiting_edit: Option<HarnessId>` (a `modified` installation). Protocol maps the
  origin to `ProvenanceKind::Adopted` "Edited in <harness-id> at <path>".
- Engine: `TakenCopyReason::{EditedDifferently { others }, ChangedOnBothSides { files, update },
  Unreadable(String), UntrustedProject { project_id, project }, AgentWritesOff}`;
  `SourceRefreshResult::settling_edits: Option<SettlingEdits { due_in, paths }>`.
- Library backend: `edit_flow.rs` (`EditFlow`: 30 s `EDIT_QUIET_PERIOD`, injected clock,
  agent-writes callback, shared settling map; `with_edit_flow`, `with_quiet_period`);
  `edit_review.rs` (per copy: untrusted Project, agent writes off, linked alias / own tracked
  copy, unreadable (`harnesses::capabilities::frontmatter_reads`), base = head render the
  receipt recorded or an earlier version delivered verbatim, lossy field-by-field merge
  (`merge_frontmatter`), three-way with a newer head (`domain::three_way`), copies compared;
  `.DS_Store`/`__pycache__`/CRLF are noise). `edited_copies.rs::adopt_edited_copies` settles newly
  edited receipts (receipt left `InSync`, not persisted `Modified`, while settling), re-reviews
  receipts already `Modified` every observation (trust, agent writes on, or a fix takes them
  in), and adopts via `adopt_delivered_copy` ("Edited in <harness>") then reinstalls. Tracked
  sources keep the old fast-forward. Scripts and capability fields no longer block: they arrive
  not approved. `review_delivered_copies` treats noise-only changes as in sync. Detail read:
  `taken_copies` carries the question per Modified receipt, Project-scope ones included. Use the
  copy's version records the merged edit; keeping one of copies edited differently takes over
  the others; Use Kitling's version on an unreadable copy moves it to the Trash.
- Runtime: `LibraryRuntime::open` wires `EditFlow` with the agent write policy (tests: quiet 0);
  `maintenance::settling_edits_observation`. Desktop app: `Publication::EditsSettleAfter`
  re-observes the copies off the lane after `due_in`. The headless runtime host
  (`runtime/src/library.rs::settle_maintenance`) schedules no follow-up (CLI).
- Desktop (minimal so it compiles): version history labels "Edited in Claude Code"; the taken
  copy line has copy for each new reason (`taken_copy_lines`); Use <harness>'s version is
  offered for the edit reasons.

Tests (written first; all pass): `library-backend tests::edited_copies` (22) and
`edit_review::tests` (3): quiet period then version + list fact, burst = one version, noise
ignored, capability field not allowed, script taken in, Codex prompt keeps the description,
same-file update asks / different files merge, copies edited differently ask + keep one,
unreadable asks + Trash, fixing it takes it in, agent writes off asks then takes in, Keep this
edit, untrusted Project asks until trusted. `cargo nextest run -p library-backend` 347 passed.
Clippy clean for domain, engine, storage, harnesses, library-backend, protocol, runtime,
desktop-app, desktop-features.

Second pass (2026-11-30, nearly complete): a copy at a Target a harness plugin provides is never
taken in (`ReviewContext::plugin_provided`, `edited_copies` skips it; `backend::plugin_targets_of`
shared with the detail read), so the two plugin runtime tests pass as before; the other two now
assert the edit becomes "Edited in Codex" (renamed
`an_outside_edit_to_a_delivered_copy_becomes_a_version_edited_in_its_harness`,
`plugin::a_later_reconciliation_keeps_an_edit_taken_in_from_a_harness`). Desktop list row lead
(`library_presenters::EditLead`, "Edited in Claude Code · just now" in the foreground colour,
"Needs you · Cursor's copy was changed" in warning with a warning icon, both in the accessible
name). Details ask card (`taken_copy_asks`, `CopyAsk`, `edit_ask_line`): warning icon + case
text, Show in Finder icon button (See changes with the copy's diff was not built: Phase 4's diff
reads revisions only, a copy on disk would need a new query), then Keep <Harness>'s / Keep this
edit / Use update / Use Kitling's version / Review project (opens the Project's page);
copies edited differently share one card; "Take over these copies" leaves ask cases out.
CLI/MCP: origin reads "Edited in claude-code at <path>" (protocol wire test) and MCP's notice
treats it as a file outside Kitling (present.rs test). Docs: architecture.md (Edited in a
harness), glossary.md. Verify: `Seed::HarnessEdit(HarnessEditSeed)`
(`apps/desktop/src/verify_app_harness_edit.rs`; the seed records the receipt modified since a
verify frame never waits the real 30 s quiet period) and scenarios `resources/edited-in-harness`,
`edit-conflict-two-harnesses`, `edit-conflict-update`, `edit-unreadable`,
`edit-agent-writes-off`; `detail-edited-copy` now expects the ask.

Last mile (2026-11-30, complete): `edit_review::delivered_version` now also recognises an earlier
version whose render for the receipt's Target (its files through
`harnesses::file_approvals::delivery_bundle` with the head's approvals, then the shared
`render_at`, also used by `delivered_head`) is what the receipt recorded, so an edit to an older
Cursor copy carrying its invocation key asks as both changed (test
`tests::edited_copies::an_edit_to_an_older_render_with_invocation_keys_asks_as_both_changed`,
checked to fail without the fix). `HarnessEditSeed::EditedDifferently` delivers to Cursor and Pi
(the seed creates `.pi/agent/skills`); `edit-conflict-two-harnesses` expects "Cursor's and Pi's
copies were changed differently." with Keep Cursor's / Keep Pi's. `off-own-copy` (seeded with an
edited copy) now clicks the row by its "Needs you, Cursor's copy was changed" name.

Checks run (2026-11-30): `cargo fmt --all`; `cargo clippy -p library-backend -p desktop-features
-p kitling --all-targets -- -D warnings` (pass); `cargo nextest run -p library-backend` (348
passed); `cargo nextest run -p runtime -E 'test(/execution/)'` (76 passed); `cargo nextest run
-p kitling-cli -E 'test(/notice/)'` (1 passed, the provenance notice test; `/provenance/` matches
none) and `-p desktop-features -E 'test(/^verify::/) | test(/routes::resources::/)'` (141
passed); `cargo xtask verify --skip-gates --scenario 'resources/*'` (before the fixes 446 passed,
with only `off-own-copy` failing and `edit-conflict-two-harnesses` erroring), then the edit
scenarios, `off-own-copy` and `detail-edited-copy` re-run (40 passed); `edited-in-harness`,
`edit-conflict-two-harnesses`, `edit-conflict-update`, `edit-unreadable`, `edit-agent-writes-off`
and `detail-edited-copy` checked by eye in light/dark, regular/compact against L6 and recorded;
`off-own-copy` regressed only by its row's new "Needs you" lead, checked and re-recorded.
`library-start-new` (compact) still differs only in its date, as before, and was left.

Superseded in part (2026-12-03, "Kitling as single source of truth, backed by Version history"
Phase 4): clean single-harness edits with agent writes on still adopt into head as above, while
conflicts (`EditedDifferently`, `ChangedOnBothSides`), `AgentWritesOff`, linked/own copies,
beside-plugin copies, unmanaged files, and user-owned global instruction files are now
automatically backed up into Version history (`saved_copy_revisions`, plan-first fingerprint
check, head unchanged) and synced to Kitling's head behind an in-memory per-`(Resource, Target)`
fight guard (3 automatic overwrites per hour). `ResourceDetail::taken_copies` is reduced to
residual reasons (`CouldntUpdate`, `NameInUse`, `Unreadable`, `UntrustedProject`),
`ResourceDetail::recent_saved_copies` exposes backups parented on the current head, and
`LibraryStatusReadModel::auto_sync_notice_count` tracks the one-time sync notice count. Untrusted
Project copies (never backed up), unreadable copies (Trash path removed), symlinks, committed
Project files, permission/I/O errors, `NameInUse`, another Instruction's file, plugin-provided
Targets, and excluded Targets are never overwritten. The 5 obsolete conflict/ask verify scenarios
and their 20 baselines were deleted.

**Phase 5 (Single source of truth UI & cleanup): complete (2026-12-03).** Deleted the own-copies
banner, `edit_ask_line`, `UseCopyVersion` / `CopyChoice::CopysVersion`, and dead
`TakenCopyReason::{OwnEdits, EditedDifferently, ChangedOnBothSides, AgentWritesOff}` variants
(renaming `TakeOverCopies` → `SyncCopies` and adding `DismissAutoSyncNotice`). Resource details
now show one calm saved-copy note per harness under `Versions` (`"<Harness>'s copy was saved in
Version history · View"`, opening Version history directly on that saved revision), reworded
residual `"Not synced: …"` lines (`Show in Finder` for `Unreadable`, `Review project` for
`UntrustedProject`, `Open` / `Keep theirs` for `NameInUse`), and the one-time Library sync notice
with persistent `Dismiss`. Added `resources/detail-saved-copy-note` and `resources/auto-sync-notice`
scenarios.

**Phase 6 (More AI harnesses, Add a harness): built (2026-11-30).** Built and tested (harness
side): skills-only built-in specs `gemini.toml` (Gemini CLI),
`copilot.toml` (GitHub Copilot), `cline.toml`, `kiro.toml`, `amp.toml` in
`crates/harnesses/src/spec/builtin`, each with `skills_only = true`, `kinds = ["skill"]`, an
`install_url` and a comment naming its vendor docs URL (each re-fetched 2026-11-30). Windsurf
was dropped: its skills page now redirects to Devin Desktop's docs, so its folder is not
confirmed. `HarnessId::{Gemini, Copilot, Cline, Kiro, Amp}` (wire `gemini`, `copilot`, `cline`,
`kiro`, `amp`) follow the six in `BUILT_IN`; `HarnessId::is_skills_only` mirrors the spec flag
(a spec test keeps them equal), and validation refuses `skills_only` with any kind but Skill.
Readers: Gemini, Copilot and Amp are `user_readers` of Codex's `~/.agents/skills`, and Amp also
of Claude Code's (`~/.claude/skills`, where Kitling's plugin is); the reader test derives them
from discovery. Choice: each still has its own user Target (`~/.gemini/skills`,
`~/.copilot/skills`, `~/.config/amp/skills`), as Pi does, because a spec needs one and
`served_through_a_reader` already makes that Target step aside while Codex (or Claude Code)
delivers the Skill, so there is no second copy then and a copy of its own once Codex is off.
Cline and Kiro read no shared folder. A spec's `skill.paths.project` is now optional and
`[project]` may list no layouts: Amp, whose Project folders are Codex's and Claude Code's, has
no Project Target (`discover_targets` skips a harness with no Project install roots).
Enablement: `enabled_for_detection` keeps a skills-only built-in off until it is explicitly
enabled, confirmed or not; the enabled mask is `u16` (preferences parse `u16`, old files read
the same). Settings' "Still gets your skills from Codex’s folder" line also says "Gets your
skills from Codex’s folder (~/.agents/skills)." for a skills-only reader that is on. Marks:
`apps/desktop/assets/harnesses/{gemini,copilot,cline,kiro,amp}.svg` (same LobeHub set as the
others). `runtime::custom_harness`: slug, folder check (`Found(n)`, `Missing`, `Taken`,
`OutsideHome`, `Unreadable`; another harness's folder via
`harnesses::inventory::skill_folder_owner`), `save` (builds a skills-only `custom:<slug>` spec,
validates it with `HarnessSpec::from_toml`, writes `harnesses/<slug>.toml` atomically; config
root = the skills folder's parent), `list`, `remove`, `spec_directory`.
`desktop_app::host::Host::harness_specs` is the folder port (production: the support folder;
inert: `None`). Copy for the grouped page and the sheet is in
`routes/settings/harness_presenters.rs`, pinned by its tests.

Desktop (second half, 2026-11-30): Settings › Harnesses (`harnesses_view.rs`) has three groups,
each a level 2 heading: "On this Mac" (the six full harnesses, rows and switches as before, the
"No AI harness on this Mac yet" note under the heading while none is detected), "More AI
harnesses · skills only" (`skills_only_rows`: detected first; a detected one that is off has
Turn on, `turn-on-harness-<id>`, which goes through `set_harness_enabled(…, true)`; one that is
on has its switch and its folder or "Also reads ~/.agents/skills (shared with Codex)" line; one not on
this Mac has Get it ↗; the first `SKILLS_ONLY_SHOWN` (3), then the "Show N more" link) and
"Your own" (the specs `custom_harness::list` reads off the foreground from
`Host::harness_specs`, each with "Yours · <folder>", ⋯ `harness-more-<id>` with Edit and
Remove; hand-written `custom:` specs keep the old row; then the Add a harness row). The Claude
Code plugins row moved under "On this Mac". Setup's no-harness step offers only the six
(`installable` skips skills-only ones). `add_harness_sheet.rs` is registered and opened with
`window.open_dialog` like the eval sheet (title "Add a harness" / "Edit <name>"): Name, Skills
folder with Choose (the existing `library_file::choose_folder` picker, spelled from `~`), In
each project with its hint; the folder is read 400 ms after typing pauses
(`custom_harness::check_folder`, off the foreground) and the line under it says what it found;
footer "Saved as harnesses/<slug>.toml" (a `note` node), Cancel, Add harness (never disabled:
pressed, each field's problem shows under it). Tests: `add_harness_sheet_tests.rs`, two new
`harnesses_view` tests, the presenters' tests, and Setup's install-list test.

Regrouped (2026-12-02): Settings › Harnesses groups the built-ins by installation
(`installation_groups`): "On this Mac" (subtitle "Toggle a harness on to sync your Library to
its config folder.") lists every detected one, full then skills-only in catalog order, each with
the same `enable-harness-<id>` switch (Turn on and Show N more are gone; a skills-only one still
starts off, through `enabled_for_detection`); its status is its folder while on, else "Off",
with " · Skills only" for a skills-only one (`installed_status`). "Not installed" lists every
undetected built-in with Get it ↗. A turned-off reader of Codex's folder reads "Reads
~/.agents/skills (shared with Codex) — toggle on to manage directly."

Decisions: (1) **No live reload.** The `HarnessRegistry` is a process-wide `&'static`
installed once at launch and read through `HarnessRegistry::current()` across the harnesses,
library-backend and runtime crates, so reloading it is not a contained change. A harness added,
edited or removed in this session says "Takes effect when Kitling restarts" on its row with
Restart now (`cx.restart()`); one removed shows "Removed · Takes effect when Kitling restarts"
until then. (2) **Remove deletes only the spec.** Removing the copies Kitling wrote needs an
app-only `LibraryMutation::RemoveHarnessCopies { harness }` looping `RemoveAvailability` over
that harness's receipts like `turn_off.rs`, plus holding delivery for a custom harness for the
rest of the session (`held_mask` covers built-ins only), or reconciliation would write them back
before the restart. Not built: the removal question says "Kitling stops sending skills there
once it restarts. The skills it already sent there stay." and the notice says the same. (3) A
custom harness has no switch of its own (it is on while its folder exists, as before), so its
row has ⋯ and no switch, unlike the wireframe's state. (4) Verification gained an act:
`{"scroll_to": <query>}` (`gpui_verify::scenario::Act::ScrollTo`) turns the wheel over the
largest painted scroll area until the control is wholly in view; the page is now longer than
the window, and scenarios could not otherwise reach the groups below the fold.

Verify: `Seed::MoreHarnesses` (Gemini CLI and GitHub Copilot detected, `~/.hermes/skills` with
four skills) and `Seed::CustomHarness` (that plus a saved `harnesses/hermes.toml`); every frame
points `Host::harness_specs` at the frame home's `Library/Application Support/Kitling/harnesses`
and clears it. `Seed::EveryHarness` chooses the six full harnesses only. Scenarios
`settings/harnesses-more`, `harnesses-turned-on`, `harnesses-show-more`, `add-harness`,
`add-harness-found`, `add-harness-taken-folder`, `harnesses-added`, `harnesses-custom`, and
`harnesses-plugin-name` (the plugin name, now below the fold, split from `harnesses`).

Checks run: `cargo fmt --all`; `cargo clippy -p domain -p engine -p harnesses -p runtime -p
desktop-app -p desktop-features -p protocol -p kitling --all-targets -- -D warnings` (pass);
`cargo nextest run -p domain -p engine -p harnesses` (954 passed; parity golden regenerated with
`KITLING_UPDATE_GOLDEN=1`: only the five new harnesses' cases and the three `env-*` digests
changed); runtime filtered to `custom_harness|preferences|harness_catalog|reconciliation_request`
(37 passed); desktop-features filtered to presenters, settings, setup, navigation and harness
icons (114 passed). Second half (desktop): `cargo fmt --all`; `cargo clippy -p gpui-verify -p
desktop-features -p kitling --all-targets -- -D warnings` (pass); `cargo nextest run -p
gpui-verify` (67 passed, including `scroll_to_brings_a_control_below_the_fold_into_view`);
`cargo nextest run -p desktop-features` filtered to `routes::settings::`, `routes::setup::`,
`verify::` and `a_harness_installed_during_setup` (175 passed); `cargo xtask verify
--skip-gates --scenario 'settings/*'` (150 frames passed; shots checked by eye; `harnesses`,
`harnesses-broken-links` and `move-summary` regressed only from the regrouped page, then every
settings baseline was recorded with `--update-baselines`). `setup/*` scenarios were not run
here: Setup's install list is back to the six, as its baselines show; the final `--changed` run
covers them.

**Phase 7 (Help): complete (2026-11-30).** Built:

- Ports: `Host::help` (`desktop_app::help::HelpFiles`: `log_lines(session, limit)`,
  `save_logs(today)`, `system_version`, `home`; `InertHelpFiles` in tests). Production
  `apps/desktop/src/infrastructure/help_files.rs` (`LogFolder::machine`: `KITLING_LOG_DIR` or
  `~/Library/Logs/Kitling`, `~/Downloads`; macOS version from `SystemVersion.plist`); the verify
  sandbox uses `LogFolder::under(<sandbox HOME>)`. `zip` is now a plain dependency of the app.
- `desktop_app::help`: `redact` (home as `~` only at a path boundary, URL userinfo through the
  now-public `domain::trust::redact_userinfo`, `Bearer …`, GitHub token prefixes, values of
  `authorization`/`password`/`api_key`/`apikey`/`secret`/`token` keys, `access_token=` and the
  like), `readable_log_line`, `last_problem`, `session_lines`, `CrashNotice` (global),
  `UncleanExit`, `whats_new_at_launch` (seen `None` → Record only: a first install; same
  version → Nothing; another version → Show when it has notes, else Record).
- Crash detection: `infrastructure/session_marker.rs` writes `session` (the session UUID) in the
  support folder at launch (off the main thread) and removes it in `AfterShutdown` just before
  the log guard drops; a marker left behind is installed as `CrashNotice`. `logging::initialize`
  takes the session id, so the marker and the first log record name the same session.
- What's new: notes table in `routes/settings/whats_new.rs` (0.1.0, five lines; at most
  `MOST_LINES`), `whats-new-seen` preference (`runtime::preferences`, `PreferenceStore`,
  `preference_writer::{whats_new_seen, set_whats_new_seen, reload_whats_new_seen}`);
  `show_after_update` runs (deferred) as each window opens (`app_window.rs`, and verify's
  `mount::app_root`), so a login launch that stays in the menu bar shows it with the next window.
- About: "What’s new in 0.1.0 · Released Nov 30. · Show", a Help group (Report a problem ·
  Report; Logs · Save logs → Saving (busy) → "Saved to Downloads." + Show in Finder, or the
  failure as an error line; reset when another page shows), Troubleshooting as before.
- Report a problem sheet (`report_problem_sheet.rs`): a quiet pill naming what opened it
  (`ReportTrigger`: "Unexpected quit" or "Delivery error"; none from Help), description textarea,
  the diagnostics collapsed to one row ("Diagnostics included · Kitling 0.2.0, macOS 26.1, last
  error, 200 log lines" with Preview/Hide; expanded, `help_presenters::diagnostics_lines`:
  Kitling version + arch, macOS, Library schema `runtime::library::LIBRARY_SCHEMA_VERSION`
  (storage's `DATABASE_SCHEMA_VERSION`, now public), resource and project counts, active
  harnesses with a version only when the status observed one, last error), "Include the last
  200 log lines" with Show/Hide, the public note, Copy report (says Copied until the report
  changes) / Cancel / Open GitHub issue (`issue_link`: title from the description's first line, body
  percent-encoded; over 7,500 bytes the body goes to the clipboard and the issue says to paste
  it). Lines are read off the foreground.
- Native Help menu: What’s New in Kitling (`ShowWhatsNew`) and Report a Problem… (`ReportProblem`:
  About, then the sheet), with tray-only fallbacks. The footer's Help icon opens About too.
- Problem toast (`shell/problem_toast.rs`, updated 2026-12-02): a warning toast in the window's
  notification layer, bottom-right, that stays until dismissed, with Report problem and an
  always-visible dismiss button side by side (`Notification::close_button_inline`, vendored).
  "Kitling quit unexpectedly last time." shows once per window outside Setup (Report problem
  opens the sheet with that session's lines; either ends the notice in every window), and a
  delivery choice that changed nothing says why in it. It replaced the Library's
  `library-crash-line` row, so nothing in the list moves.
- Docs: architecture.md (GPUI shell › Help), docs/observability.md (session marker, Save logs,
  redaction).

Tests written: `desktop_app::help::tests` (redaction table, session lines, What's new decision
table, readable lines and last problem, crash notice), `preference_writer`
`the_whats_new_version_seen_is_remembered_and_saved`, runtime
`the_whats_new_version_seen_reads_back`, app `help_files::tests` (zip of the last 3 days,
redacted, in Downloads; no recent logs; lines across files and sessions; plist version),
`session_marker::tests::an_unclean_exit_is_reported_once`, the logging child test now checks
`session_lines` finds the session, `help_presenters::tests` (diagnostics block, report text,
title, issue URL and clipboard fallback), `report_problem_sheet_tests` (redacted logs only while
included, a crash report reads that session, a long report opens a paste-it issue with the
report on the clipboard), `whats_new::tests`, `app_menu` Help items. Scenarios added (not yet
run): `settings/about-help`, `report-problem`, `report-problem-logs-shown`, `logs-saved`
(`Seed::Help(HelpSeed::Logs)`), `resources/crash-notice` (`HelpSeed::CrashedLastTime`),
`resources/whats-new` (`HelpSeed::UpdatedFromEarlier`).

Checks run (2026-11-30): `cargo fmt --all`; `cargo clippy -p domain -p storage -p runtime -p
desktop-app -p desktop-features -p kitling --all-targets -- -D warnings` (pass); `cargo nextest run
-p desktop-app -p runtime -p kitling -p desktop-features -E 'test(/help|whats_new|session_marker|
logging::tests::process_startup|report_problem|app_menu|settings_scenarios_meet/)'` (28 passed).
Save logs' Show in Finder goes through `HelpFiles::show_in_finder` (`open -R`; the sandbox's and
the tests' `LogFolder::under` only log it), since the test platform's `reveal_path` panics; the
registry bench now installs `LogFolder::under(<test home>)`. `cargo xtask verify --skip-gates
--scenario 'settings/*' --scenario 'resources/crash-notice' --scenario 'resources/whats-new'`:
172 frames passed, 2 failed (`settings/about` compact: Copy path is now below the fold; fixed
after that run with `Act::ScrollTo`, not re-run), 4 baselines regressed (the About page's new
rows), 24 missing (the six new scenarios). Shots read: `report-problem-logs-shown` (light,
regular: diagnostics, redacted `~/.codex/skills` and `token=***` lines, the public note, footer),
`logs-saved` (light, regular), `whats-new` (dark, regular), `crash-notice` (light, compact); all
as in L9–L11.

Verification finished (2026-11-30). Phase 5 regression fixed at its root: the
`HarnessEditSeed::AgentWritesOff` seed saved agent writes off through
`runtime::preferences::save_agent_write_policy`, which resolves the process `HOME`; under `cargo
nextest -p kitling` that is the real user's support folder, so the seed wrote the real
`agent-writes` file and every later edit scenario (and the person's own app) read "off": "Keep
this edit" showed where `detail-edited-copy`, `edit-conflict-two-harnesses` and
`edit-conflict-update` expect Keep Cursor's/Pi's and Use update. Now the seed writes
`runtime::preferences::save_agent_write_policy_in(<frame home>)` and the Library runtime's edit
flow reads `load_agent_write_policy_in(<harness environment home>)` (the process `HOME` in the
app, so nothing changes there). `seed_agent_history`'s one process-`HOME` preference write is
gated by `verify_app::process_preferences_in(home)` (the resolved support folder lies under the
frame's home) instead of the sandbox variable. Audit of preference writes from seeds and tests:
`verify_app_harness_edit.rs` (fixed above), `verify_app.rs` `seed_agent_history` (guarded),
`PreferenceFiles` (only the sandbox host outside `cfg(test)`), `plugin_name_settings::save_name`
(no-op under `test`/`test-support`), `apps/cli/tests` `save_agent_writes` (the fixture's own
home). Outside preferences, `install_controller::archives_directory` unpacks opened zips under
the process support folder, which the `resources` open-archive scenarios reach under `cargo
test` (not changed here). New tests: `verify_app::registry_tests::agent_writes_off_stays_in_its_frames_home`
(the guard says the test's support folder is not the frame's; agent writes off then the
two-harness conflict pass in one bench, whatever the real setting is), runtime
`agent_write_policy_in_a_home_stays_in_its_support_folder`. Report a problem: the log lines now
scroll inside the muted panel's padding (a cut line no longer met its edge).

Checks run: `cargo fmt --all`; `cargo clippy -p runtime -p desktop-features -p kitling
--all-targets -- -D warnings` (pass); `cargo nextest run -p desktop-features -E
'test(/^verify::|routes::resources::/)'` (141 passed); `cargo nextest run -p kitling -E
'test(/resources_scenarios_meet|agent_writes_off_stays|scenarios_never_see/)'` (4 passed);
`cargo nextest run -p kitling -p runtime -p desktop-features -E
'test(/settings_scenarios_meet|agent_write_policy|report_problem/)'` (7 passed);
`cargo xtask verify --skip-gates --scenario 'settings/*' --scenario 'resources/crash-notice'
--scenario 'resources/whats-new' --scenario 'resources/edit*' --scenario
'resources/detail-edited-copy' --scenario 'resources/edited-in-harness'`: 210 frames passed;
baselines recorded with `--update-baselines` after reading every new and regressed shot (About in
both themes and widths, compact scrolled to Copy path; about-help, report-problem,
report-problem-logs-shown, logs-saved, crash-notice, whats-new), all as in L9–L11. Not built:
none of the listed behaviour is cut; harness versions show only when the status read model
observed them (no version probe is started for a report).

Issue template for the separate `kitling/releases` repository (`.github/ISSUE_TEMPLATE/bug_report.md`;
not created here):

```markdown
---
name: Report a problem
about: Something in Kitling didn't work as you expected
labels: bug
---

<!-- Kitling's About › Report a problem fills this in for you. Issues are public: never paste
     tokens, and Kitling never includes your skills' names or contents. -->

**What happened, and what did you expect?**


**Steps to reproduce (if you know them)**

1.

### Sent with it

```
Kitling <version> (<arch>) · macOS <version>
Library schema <n> · <n> resources · <n> projects
AI harnesses: <names and versions>
Last error: <if any>
```

<details><summary>Last 200 log lines (optional)</summary>

```
(paste here)
```

</details>
```

**Phase 8 (owner/repo@skill): complete (2026-11-30).** Add from Git (title unchanged) reads
GitHub's short form as typed (`add_from_git::short_form`): owner and repository by GitHub's
naming rules (ASCII letters, digits, `-`, `_`, `.`; no leading `-`, never `.`, no `..`; a
trailing `.git` dropped) and an optional `@skill` named the same way. `owner/repo` becomes
`https://github.com/owner/repo` and goes through the ordinary URL rules and preview, so it lists
the repository's skills as a pasted repository does; anything else (a URL, `git@host:path`,
`./x`, `~/x`, `owner/repo@`) stays as typed and meets the URL rules as before. Under the field:
the hint "A git repository, owner/repo, or owner/repo@skill.", a muted resolution line as the
short form is typed ("Skill code-review in github.com/acme/skills" / "Repository
github.com/acme/skills", id `add-from-git-short-form`), and for a refused URL "Kitling can't add
from this link. Paste a git repository, owner/repo, or owner/repo@skill." in place of the hint
(the sheet's own wrapping alert, id `add-from-git-url-error`: the vendored field error keeps to
one line). `AddFromGitSheet::begin` returns `Begun { source, skill, token }`; the supervisor's
`preview_git` takes the `skill` and narrows the source first with
`runtime::sources::skill_source`: within the source's folder, the skill folder named `skill`
(any case; shallowest, then first by name) or the root of a one-skill repository named like it,
from tree names alone (`list_skill_folders`, so a repository over the bundle limits still
resolves); failing that, a fetch and the member whose `SKILL.md` declares the name. None:
`SourceError::SkillNotFound` (kind `SkillNotFound`, host code `not_found`), shown as "No skill
“<name>” here" with Change URL. Retry after install reads the resolved folder.

Checks run: `cargo fmt --all`; `cargo clippy -p runtime -p desktop-app -p desktop-features
--all-targets -- -D warnings` (pass); `cargo nextest run -p desktop-features -E
'test(/^verify::/) | test(/^routes::library::/)'` (269 passed; new
`the_short_form_names_a_github_repository_and_skill`, `continue_reads_the_short_form`);
`cargo nextest run -p runtime -E 'test(/^sources::|^host::/)'` (107 passed; new
`a_short_form_skill_resolves_to_its_folder` against a fixture repository); `cargo xtask verify
--skip-gates --scenario 'resources/add-from-git*'` (8 frames passed; new scenarios
`resources/add-from-git-short-form` and `resources/add-from-git-not-a-link`, checked by eye and
recorded). The verify app has no `git`, so the scenarios show the sheet before Continue fetches;
the fetched preview is covered by the runtime test.


## Decisions (2026-11-29)

1. **Off.** A Skill, Agent or Command can be turned off: it stays in the Library with its
   versions, evals and tags, and no harness loads it. Off is a Resource-level fact, not a list
   of Targets, so a harness or Project added later doesn't get it either. Turn on undoes it, so
   turning off asks nothing. There is no per-harness choice and no list of where a Resource is.
2. **No Off for Instructions.** Turning one off would empty a harness's global `CLAUDE.md` or
   `AGENTS.md`.
3. **Off syncs.** Off is the user's intent, not a fact about one Mac's folders: its table is
   classified portable (exported in the Library file, and carried by personal sync when that
   exists). It never makes a Revision. `delivery_exclusions` ("Not sent to …") stay
   machine-local.
4. **Tags stay Library-wide.** Tags are labels; acting on a tag acts once, on what is tagged now.
   No per-Project tags.
5. **Buttons, not links, in the details panel.** Every underlined link in the Resource details
   becomes a button (`desktop_ui` button or `icon_button`), as its own change before the feature
   work.
6. **Edits in harness folders flow back.** An edit to a copy Kitling wrote (its receipt's digest
   no longer matches) becomes a new version on its own after a quiet period and reaches every
   harness; Go back to this undoes it. Kitling asks only in five cases (Phase 5).
7. **Reports go to GitHub issues** on public `kitling/releases`, filled in; Copy is the private
   fallback. No Kitling server receives anything.
8. **Website skills are postponed.** Only `owner/repo` and `owner/repo@skill` ship.

## Ground rules

- Read the frame's notes in the wireframes and follow DESIGN.md (sentence case, buttons through
  `components::primitives::button`, harness marks only beside a name, never colour alone).
- Copy lives in presenters; pin copy once, in the presenter's test (docs/testing.md).
- Until the first release, change `crates/storage/src/library_store/schema.sql` in place and bump
  nothing (CLAUDE.md, Library database). Classify every new table portable or machine-local.
- Exported symbol changes: check references first. No shims, no dead code left behind.
- New behaviour gets a test that fails without it. New UI states get a `verify_scenarios.rs`
  scenario; record baselines only for scenarios this phase adds or changes.
- Iterate with `cargo test -p <crate> <filter>` and `cargo xtask verify --skip-gates --scenario
  '<route>/*'`; the full `cargo xtask verify --changed` runs once at the end of all phases.
- Don't touch files another phase owns unless the phase says so; never revert or "fix" work you
  didn't make.

## Phase 1: buttons in the details panel (L1 note 2, Decision 5)

Replace the underlined links in the Resource details with buttons, keeping every action and its
accessible name:

- Versions: "N versions · added/updated …" becomes plain text plus a Version history
  `icon_button` (tooltip and accessible name "Version history").
- "Cursor has its own copy · Use Kitling's version · Keep theirs", "Take over these copies (N)",
  "Not sent to … · Send", source-line actions and any other link-styled action in
  `routes/resources/resource_detail_*.rs`: small labelled buttons (an icon button only when the
  icon alone is unambiguous: See changes, Show in Finder, Version history).
- Update the affected `resources/*` scenario baselines.

## Phase 2: Turn off (L1, L2, L3 Turn off, Usage)

- Storage: `resource_off (resource_id TEXT PRIMARY KEY REFERENCES resources(id) ON DELETE
  CASCADE)` (STRICT, WITHOUT ROWID), portable: included in the portable package (export and
  import) and never in a Revision or the authority digest. Refuse Instructions.
- Engine: `ResourceDetail` (and the list entry) carry `off: bool`; `automatic_target_is_eligible`
  returns false for an Off Resource, so every Target, present and future, skips it.
- Mutations `TurnOff { resource_id }` and `TurnOn { resource_id }` (app, CLI and agents; Turn on
  undoes it, so no trust grant). Turn off records the row and removes every copy Kitling wrote
  through the existing receipt-checked removal (`RemoveAvailability` rules: only files matching
  their receipt; linked aliases before owners). A changed copy or the user's own copy is left in
  place and reported. Turn on deletes the row; automatic delivery puts the copies back.
- Usage: an Off Resource is never a deletion candidate; a Usage row's ⋯ offers Turn off above
  Delete (Skills, Agents, Commands only).
- Protocol/CLI/MCP: `resource_turn_off` / `resource_turn_on` requests, goldens, `kitling
  <kind> off|on <selector>`; MCP exposes it through its existing tools (no new tool unless the
  MCP plan's shape requires one).
- Desktop: ⋯ menu Turn off / Turn on above Delete (not for Instructions); details line "Off · in
  your Library only · [Turn on]" and "Off · <Harness> still has your own copy"; list row "Off · …"
  with the kind icon dimmed; Filters › Off; selection bar Turn off (counts and acts on non-
  Instructions; hidden when only Instructions are selected; reads Turn on when all selected are
  off).

## Phase 3: Tags (L1 tags, L2 Tag filter, L3 Tag several, L4 tag page)

- Tags already live on each Resource (`resources.tags_json`). Add: Filters › Tag (each tag with
  its count, and Untagged), a filter chip "Tag is review".
- Details: a Tags fact row of chips (hidden when empty); a chip opens the tag's page.
- Sidebar: a Tags group under Projects, by name with counts, shown once any tag exists.
- Tag page: the Library filtered by the tag, with a header like a Project's: name, "N resources ·
  about X tokens at the start of every session" (Usage's listing tokens, in the harness where it
  is largest; hidden when unknown), and Turn off these N / Turn on these N / "2 of 4 are off ·
  Turn off the other 2" (Instructions left out). ⋯: Rename tag, Remove tag (removes the tag from
  every member, never deletes them). The tag leaves the sidebar when its last member is untagged.
- Selection bar: Tag opens a popover of tag checkboxes (tri-state "2 of 3"), a New tag field
  (lowercase words and hyphens, as typed), each click applying at once. Tags are not content
  (2026-12-06): a tag change makes no Revision, and Going back keeps the current tags. One
  mutation for a bulk tag change so it is one ledger operation.

## Phase 4: What an update changed (L5)

- Version history: the open version shows what changed from the version before it: a file list
  with +/− line counts, then a unified text diff (words and +/− margins; colour only backs them
  up), first 200 lines then Show all; binary files read "image.png changed"; a new script or
  capability file says "runs code · not allowed yet" with its existing Allow button.
- The source line after an applied update gains a See changes icon button that opens it; with
  Update automatically off, See changes shows the waiting update before it applies; "You edited
  it · Use update / Keep mine" gains See changes.
- Diffs are computed from pinned revision bytes in a read (no new storage). Reuse a diff crate
  already in the workspace if there is one; otherwise add one small, well-maintained crate.

## Phase 5: Edits in harness folders flow back (L6)

- Only copies Kitling wrote: a receipt whose Target files no longer match its digest (status
  modified). Ignore `.DS_Store`, `__pycache__/`, and line-ending-only changes.
- After about 30 s with no further change to that copy (one version per burst), the copy becomes
  a new Revision with origin "Edited in <Harness>" through the existing copy-adoption path
  (`UseCopyVersion` / `TakeOverCopies` machinery), and automatic delivery sends it everywhere. A
  copy that holds less than the Library (a lossy render, such as a Codex prompt without a
  description) is merged: edited parts taken, fields the copy can't hold kept.
- Ask instead (row reads "Needs you", Needs attention lists it) when: two harnesses' copies
  changed differently; an update changed the same file (different files merge via
  `domain::three_way`); the copy can't be read; the copy is in an untrusted Project (existing
  rule); agent writes are off in Settings › Agent access. The card offers See changes, then Keep
  <Harness>'s / Keep this edit / Use update / Use Kitling's version (moves the edited copy to the
  Trash).
- Permissions don't spread: an added script or capability field arrives not approved
  (file approvals already key on digests).
- List row: "Edited in Claude Code · just now", no warning colour; Version history names the
  version "Edited in Claude Code".
- Test first: each ask case and the automatic case get a failing test before the fix.

## Phase 6: More AI harnesses (L7, L8)

- Skills-only built-in specs for harnesses that read plain Agent Skills folders. Add only those
  whose user (and, if any, project) skills folder is confirmed from the vendor's own docs or
  source; record the URL in the spec. Candidates: Gemini CLI, GitHub Copilot, Windsurf, Cline,
  Roo Code, Kiro, Amp, Goose. A detected one is never enabled silently (it waits for Turn on).
- Settings › Harnesses: groups "On this Mac", "More AI harnesses · skills only" (Turn on / Get
  it, Show N more), "Your own" with Add harness. No per-harness counts.
- Add a harness sheet: Name, Skills folder (Choose), In each project (optional); reads the folder
  as you type and says what it found; writes `harnesses/<slug>.toml` (`custom:<slug>`) through
  the existing spec parser and validator; refuses another harness's folder or a folder outside
  home; ⋯ on a custom harness has Edit and Remove (removes only copies Kitling wrote).

## Phase 7: Help (L9–L11)

- About: What's new in <version> (Show), Help group with Report a problem (Report) and Logs (Save
  logs: last 3 days as `Kitling-logs-<date>.zip` in Downloads, `~` for home, tokens removed, then
  shown in Finder), Troubleshooting as today. The native Help menu gains What's New in Kitling
  and Report a Problem.
- Report a problem sheet: optional description, the diagnostics block on screen (versions, schema,
  counts, harness versions, last error; never Resource names or contents), "Include the last 200
  log lines" with Show, "GitHub issues are public. …", Copy, Cancel, Open GitHub issue (prefilled
  new-issue URL on `kitling/releases`; too long for a URL → text to the clipboard and the issue
  body says to paste).
- Crash notice: after an abnormal exit, a toast bottom-right, "Kitling quit unexpectedly last
  time." with Report problem (opens the sheet with that session's log lines) and dismiss.
- What's new: shown once on the first launch after an update (never on a first install), at most
  five lines from bundled notes for that version; no notes for the version, no sheet.
- Add `.github/ISSUE_TEMPLATE` text to this plan for `kitling/releases` (the repo is separate;
  don't create it here).

## Phase 8: owner/repo@skill (L12)

- Add from Git (name unchanged) also accepts `owner/repo` and `owner/repo@skill` (skills.sh's
  form): resolved to `https://github.com/owner/repo` and that skill's folder, then the existing
  URL rules, preview and one-click install. `owner/repo` lists the repository's skills. Hint "A
  git repository, owner/repo, or owner/repo@skill."; refusal "Kitling can't add from this link.
  Paste a git repository, owner/repo, or owner/repo@skill."
