# Resource changes plan: one write per action, explicit change state, and fast feedback

Drafted 2026-12-05 after removing a 68-member plugin (`rust-skills`) failed part-way. The goal is
an app that answers a click within one frame and always shows the Library as it is, whoever
changed it. This plan covers how a change to Resources travels from a click to the Library and
back, the state that tracks it, and how each step is measured against a copy of a real Library.

## Status (2026-12-06): phases 0–4 complete

**Built before this plan (the `rust-skills` fix):**

- Remove › Delete N everywhere reads each member's version one at a time
  (`ResourceRoute::request_source_deletion`), so a source with more members than the
  revision-read queue holds (32) is offered whole. Test:
  `a_large_source_offers_every_member_for_deletion`. (Since phase 4: all members in one
  unbounded request, `ResourceHeadsRequest`.)
- `LibraryMutation::DeleteResources { plans }`: a bulk Delete (Usage's selection, Remove › Delete
  N everywhere) is one write. Each Resource keeps its own `delete-resource` operation record, so
  recovery reads it as one deletion; their Library metadata leaves in one publication
  (`LibraryWriteSession::remove_canonical_resources`); the run stops at the first Resource that
  can't go. Tests: `a_deletion_run_*` in `library-backend/src/tests/deletion.rs`.
- Both delete paths re-read the sources after a delete (`refresh_sources`), and the
  confirmation stacks three or more choices full width (`shell/prompt.rs`).
- Bench `source_removal` (`library-backend/benches/sqlite_library.rs`), 68 members of a
  250-Resource Library, release: one write per member 4.75 s, one run 1.94 s. The same removal
  through the whole app in a debug test: 7.6 s before, 0.49 s after.

**Phase 0 built (2026-12-05): measuring a copy of the real Library.**

- `cargo xtask verify --library-copy <library> --adhoc <scenario.json> [--runs N] [--release]
  [--fresh-snapshot]` (`xtask/src/commands/verify_library_copy.rs`). Snapshot once into
  `target/verify/library-snapshot/`: SQLite online backup from a read-only connection plus
  `cp -c` clones of the Library folder (other databases and locks left behind) and of the
  harness paths it names (receipts' artifact roots, Native sources, the links beside them and
  what those point into; Targets' install roots made empty; never a harness home; never
  writing through a copied link). Each run clones the snapshot, rewrites every text value and
  symlink (`storage::library_copy`: Library folder → copy, real home → sandbox home;
  triggers set aside and restored; length-prefixed usage keys re-encoded) and scans every
  text/blob value of every table plus every symlink; one hit, or any unscanned database,
  exits 2 before the runner starts. The runner rescans each frame's own copy before mounting.
  `Seed::LibraryCopy` is ad hoc only (test: no registered scenario uses it); no baselines,
  no `last-pass`, no CI.
- Timing frames: release runner (`--release`, `gpui_verify_xtask::build_runner_with`), the
  person's Harnesses turned on and the native `FSEvents` watcher on, confined to the sandbox
  (`install_sandboxed_watching`, `ConfinedWatcher`), the performance ledger per run, one frame
  (light, regular) per run; the report gives median and slowest per measure.
- New milestones and spans: `resource_mutation_submitted` now for every window mutation (it
  was journaled ones only, so bulk deletes had none), `sources_current`, `mutation_publication`
  (desktop-app), and `runtime::timing` steps `mutation_commit`, `attention_recount`,
  `source_references_after_commit` forwarded to the ledger (debug lines without one).
- Tests: `library_copy::tests::*` in `storage` (the scan refuses one unrewritten path; letter
  case and JSON escapes; paths outside and `..` climbs; the rewrite of receipts, targets,
  native sources, usage keys, harness home and the Library's own paths; symlinks retargeted and
  an escaping one refused; triggers kept; the snapshot leaves its source untouched),
  `a_ledger_gives_click_write_gap_and_sources_timings` and the flag tests in `xtask`,
  `no_registered_scenario_opens_a_library_copy`.

**Phase 0 measurements (2026-12-05, release runner, 3 runs each, copy of the person's Library:
197 Resources, 14 sources, 447 receipts; scenario files kept local under
`target/verify/library-copy-scenarios/`).** Median / slowest, ms:

| Scenario | Click → result | Click → committed | Write | Committed → Sources current |
|---|---|---|---|---|
| Remove `pg` (11 members, the largest source left) › Delete everywhere | not recorded (see below) | 502 / 564 | 1 write, 500 / 562 (commit 500) | 48 / 49 |
| Turn off tag `imported` (61: 42 Skills, 13 Commands, 6 Agents) | not recorded | 18 121 / 18 287 | 32 writes, 457 / 468 each, 15 183 total | — |
| Usage Delete 20 / Keep 40 | not measured | | | |
| `kitling` command deletes a source member | not measured | | | |

- `rust-skills` is no longer in the Library (it was removed after the fix), so Remove ran on
  `pg`, the largest source left.
- Turn off reproduces cause 1 on the real Library: 61 submitted, 32 written, the rest refused
  by the journal's limit.
- **The gap between per-Resource writes** (Turn off): median 97 ms / slowest 99 ms, and
  inside each write the commit itself is all but ~0.2 ms (`mutation_commit` 15 178 of 15 183 ms
  total). Publication costs 0.1 ms per write, `after_commit` nothing (Turn off isn't one of
  its outcomes; 0.0–0.1 ms after the delete), and the attention recount never ran (nothing
  awaiting delivery). So in this run the time between writes is not in those three spans: it
  is the window and supervisor work between one write's end and the next's start (re-reading
  pages and the published status: the open run logs ~500 page queries). The real app's
  ~425 ms gap was not reproduced here: the runner's scheduler runs everything on one thread,
  and its timers only move with the test clock, so watcher-debounced maintenance between
  writes doesn't fire in that window. [INFERENCE] the rest of the 425 ms in the real app is
  that maintenance and real-time debounces.
- Click → result is not recorded: `page_frame` is only emitted for an accepted first page,
  which a mutation's re-read doesn't produce in the runner. Phase 3 needs a milestone for the
  frame that shows a change's expected result.
- Usage was not measured: the copy's Usage page says "Usage isn't available" even with the
  person's Harnesses on. [INFERENCE] The harnesses' activity folders (`~/.claude/projects`, …)
  are deliberately not copied, so their usage sources read as unavailable; the plan's
  assumption that the activity tables alone keep the page working looks wrong. Next to try:
  those roots made empty in the sandbox.
- The `kitling` command scenario was not measured: the verify sandbox serves no
  `kitling.cli/1` socket and acts only drive the window. Today a CLI change never makes the
  window's Sources current (no `refresh_sources` call), which phase 2 fixes.
- Each copy frame takes ~80–100 s, almost all of it the copy's first open: the cloned harness
  folders' new inodes and paths make the first reconcile re-verify and redeliver (it also logs
  "Entrypoint must be included in the bundle" and "the source changed while it was being
  observed" warnings on a few Skills, worth a look).

**Phase 1 built (2026-12-05): one write per action.**

- Engine (`engine/src/mutations.rs`): `TurnOff { resource_ids }` and `TurnOn { resource_ids }`
  (one variant per action, still open to every actor: a command and MCP send one Resource, so
  their requests and replies are unchanged), `KeepResources { resources: Vec<KeptResource> }`
  and `UnkeepResources { resource_ids }` (app-only, replacing `KeepResource` /
  `UnkeepResource`). Outcomes list a result per Resource and don't stop at a refusal:
  `TurnedOff { turned_off: Vec<TurnedOffResource>, refused: Vec<RefusedResource> }`,
  `TurnedOn { turned_on, refused }`, `ResourcesKept { kept, refused }`, `ResourcesUnkept`. With
  none done the first refusal is the mutation's error, so a lone Resource fails exactly as
  before (the CLI's Instruction refusal is unchanged). `MAX_RESOURCES_PER_DELETION` became
  `MAX_RESOURCES_PER_ACTION` (1024) and bounds all five; the engine refuses an empty or
  repeated set (`resource_set_is_bounded` in `commands.rs`).
- Storage: `turn_off`, `turn_on`, `keep_resources`, `unkeep_resources` take the whole set in
  one transaction and return each Resource's result.
- Backend (`library-backend/src/turn_off.rs`, `lib.rs`): Turn off records every Off row as one
  `turn-off` operation, then removes each Resource's copies, each removal still its own
  journaled `RemoveAvailability` operation, through `commit_step` (applied and recorded
  complete without reading the status); the status is read once at the end
  (`committed_read_model`). `execute_admitted_mutation` is split into
  `apply_admitted_mutation` + the read, so both paths share admission, ledger and failure
  handling. Recovery is unchanged: the same operation kinds, each removal's record as before.
- Supervisor: `ResourceMutationJournal::admit(Vec<ResourceId>)` admits one entry per action,
  all or nothing (`ResourceBusy` when any overlaps); `complete` returns the set.
  `journaled_resources` (`library_requests.rs`) journals `DeleteResources`, `TurnOff`,
  `TurnOn`, `KeepResources` and `UnkeepResources` besides the four single-Resource kinds.
  Settling records an own write for every Resource of the set and re-reads each one's
  details; `DeleteResources`' special case in `invalidate_mutation_queries` is gone.
- Routes: `turn_off_resources` (details, selection bar, a row's menu, tag page, Usage) submits
  one mutation and gives one notice (`Switch`, `Announce` replace its two `bool`s; a reply for
  another Library ends without a word). A partial result says both sides in one notice
  (`turn_off_report`). Usage's Keep and its Undo submit one mutation
  (`submit_usage_mutation`); a row that changed since it was shown is named under the Kept
  notice (`not_kept_line`). `resource_tags.rs`' tag-page Turn off goes through the same path.
- Tests: `turning_off_many_skills_turns_off_every_one_with_one_notice` and
  `keep_of_many_rows_keeps_every_one` (40 each; both failed first: 32 turned off, 32 kept),
  `a_set_of_resources_is_admitted_all_or_nothing`,
  `an_instruction_beside_a_skill_stays_on_and_the_skill_turns_off`,
  `a_partial_turn_off_names_both_sides_once`; existing turn off, Keep, wire and journal tests
  updated to the set shapes.

**Phase 1 measurements (2026-12-05, same snapshot and scenario as phase 0, release, 3 runs).**
Turn off tag `imported` (61): median / slowest, ms.

| | Turned off | Writes | Click → committed |
|---|---|---|---|
| Phase 0 | 32 of 61, the rest refused | 32 | 18 121 / 18 287 |
| Phase 1 | 61 of 61 (scenario expects "Turn on these 61") | 1 | 27 150 / 32 144 |

- Per Resource it is 445 ms against 566 ms (write plus gap) before; the total is longer only
  because all 61 now go. One run with temporary timers (removed) splits the write: the 61 Off
  rows 0.7 ms; 257 copy removals 25.3 s, 98.6 ms each and almost constant (97% of the write);
  finding the next removal 318 × 2.1 ms; what stayed 61 × 0.3 ms. [INFERENCE] each removal's
  cost is its device flushes (ledger checkpoints and the folder flushes), not CPU: the same
  removal takes 5 ms in a debug test on a temporary folder. That is phase 4's "one flush per
  parent folder" and fewer ledger checkpoints per removal, now the whole cost of Turn off.
- Click → result is still not recorded (no milestone yet; phase 3).
- Checks: filtered nextest runs in each changed crate, then one `cargo xtask verify --changed`:
  fmt, arch, clippy (changed packages all targets, workspace) and tests passed; 1092 frames
  passed; exit 4 only for the known baseline regressions (`resources/add-eval-menu`,
  `resources/turn-off-menu` (its More actions menu lists items an earlier session changed),
  `settings/sources-harness-plugin`, `settings/sources-new-skills`,
  `settings/sources-new-skills-skipped`) and the missing `settings/sources-remove`,
  `settings/sources-show-members`. No baselines updated.

**Phase 2 built (2026-12-05): effects drive refresh.**

- Engine (`engine/src/mutation_effects.rs`): `MutationOutcome::effects() -> MutationEffects
  { resources: ChangedResources, footprints, approvals, sources_changed, reconcile:
  Option<Reconcile>, rewrite_source_references }`, `LibraryMutation::planned_folders() ->
  PlannedFolders` and `LibraryMutation::settled_approvals() -> SettledApprovals`, each matching
  every variant by name. New outcome `UpstreamUpdatesSet { resource_id }` (Pause / Resume /
  held for check, was `Completed`; the wire still says `completed`); `Installed` and
  `LinkedGroupInstalled` carry their `resource_id` (wire unchanged).
- The six matches read them: `SourceReferences::after_commit`, `reconciliation_for_mutation`,
  `invalidate_mutation_queries` (its `resource_query_families` helper and `_ =>` arm gone),
  `settle_file_approvals`, `refresh_mutation_token_footprints`, `harness_folders_written_by`
  (now also used by the `DeleteResources` run, and the "delivery records its own ledger"
  check reads `planned_folders`). Behaviour is the same except: the sources (and harness
  plugins and Library Skills) go stale on `sources_changed` (upstream install/resolve/stop/
  remove/set, package import, recovery, Project removal) and on any commit whose changed
  Resources include a member of the sources the store holds.
- Supervisor: `LibraryQueryKey::{Sources, HarnessPlugins, LibrarySkills}` families
  (`HarnessPluginsRead`), read by `SupervisorHandle::request_sources` /
  `request_harness_plugins` / `request_library_skills` (and `read_harness_plugins_again` when
  Settings opens). Library Skills go stale with every Resource-list invalidation. The daily
  check and `record_update_check` invalidate them (`proposals::sources_changed` no longer wakes
  proposal watchers); Check sources publishes the list it read (`publish_sources`); a plugin
  observation that changed anything invalidates them. `read_sources`, `read_harness_plugins`,
  `read_harness_plugin_sources`, `read_library_skills` are gone.
- Window: `SourcesState` holds the store's `Arc` (epoch, read tasks and the proposal-driven
  watch loop gone; `show`, `show_skills`; `finish_check` takes `Result<(), String>`),
  `HarnessPlugins` holds `Arc<HarnessPluginsRead>`. Every `refresh_sources`,
  `refresh_library_skills` and the window's `read_harness_plugins` call went (12 sites);
  Retry on "Couldn't read sources" is `retry_sources`; opening Settings is `settings_opened`.
- Tests (all three failed first): `a_member_the_command_line_deletes_leaves_the_windows_source`
  (a `cli:test` delete through the app's `Host`, `command_line_host_for_test`),
  `a_check_holding_a_members_updates_shows_in_its_source` (Evals' `SetUpstreamUpdates`),
  `a_renamed_member_shows_its_new_name_in_its_source`. Updated: the `sources_state` check and
  switch tests, a Discover skills test, `token_footprint_mutation_refresh_only_verifies_the_affected_resource`,
  `opening_a_library_looks_for_no_git`; removed the helper test of `resource_query_families`.
- Checks: `cargo nextest run -p desktop-features -E 'test(/sources/) | test(/discover/) |
  test(/harness_plugins/) | test(/resource_delete/) | test(/one_click/)'` 358 passed;
  `cargo nextest run -p desktop-app -p library-backend -p runtime -p engine -p protocol` 1437
  passed; `cargo xtask verify --changed`: fmt, arch, clippy (changed packages all targets,
  workspace) and tests passed, 1092 frames passed, exit 4 only for the known baseline
  regressions (`resources/add-eval-menu`, `resources/turn-off-menu`,
  `settings/sources-harness-plugin`, `settings/sources-new-skills`,
  `settings/sources-new-skills-skipped`) and the missing `settings/sources-remove`,
  `settings/sources-show-members`. No baselines updated.
- **Phase 2 measurements (2026-12-05, same snapshot and `remove-pg` scenario as phase 0,
  release, 3 runs).** Median / slowest, ms:

  | | Click → committed | Write (commit) | Committed → Sources current | Committed → page accepted |
  |---|---|---|---|---|
  | Phase 0 | 502 / 564 | 500 / 562 | 48 / 49 | ~150 (ledger: 151, 152, 144) |
  | Phase 2 | 493 / 494 | 490 / 491 | 131.5 / 138.2 | ~130 (ledger: 132, 128, 138) |

  The measure is the same (the first `sources_current` after the last `resource_mutation_end`,
  emitted when the window shows a sources read that succeeded), but what starts the read moved.
  In phase 0 the deleting window's own answer handler called `refresh_sources` about 40 ms after
  the commit, before the window's other work; the read landed at 48 ms, and the page landed
  ~100 ms later. Now the read starts when the window drains the `Sources` key from its mailbox,
  and the ledgers show ~120 ms of foreground work after publication before either the page
  query or the sources read starts (publication itself is 0.1 ms); the sources and the page
  then land together at ~130 ms. So the window is current sooner as a whole (page and sources
  ~130 ms against ~150 ms), and every window and actor now gets the read, but the sources line
  alone is ~80 ms later than phase 0's. Still under the provisional 1 s target; no code was
  changed for it. [INFERENCE] the ~120 ms is the window handling the status delivery (it was
  the ~100 ms between page query and page accepted in phase 0); phase 3 should time it, and the
  supervisor could start the sources read itself at invalidation rather than wait for a window
  to drain its mailbox.

**Phase 3 complete (2026-12-05): pending changes. Built, tested, shot and measured on the copied
Library.**

- Measurement first: `Milestone::ChangeShown` (`change_shown`) records when a window's views
  first hold the expected result of the change it last submitted (`change_watch.rs`: its
  Resources gone from the Library list and Settings › Sources, or every listed one off/on).
  It fires as the views take the result in, not on a frame callback: the verify runner draws
  without frame callbacks, which is also why `page_frame` never fired there. The library-copy
  report's `click_to_frame` became `click_to_result`.
- Before (release, 3 runs, same snapshot), median / slowest ms:

  | Scenario | Click → result | Click → committed | Committed → Sources current |
  |---|---|---|---|
  | Remove `pg` › Delete everywhere | 633.8 / 667.4 | 498.0 / 536.2 | 132.0 / 145.6 |
  | Turn off tag `imported` (61) | 27 672 / 28 621 | 27 474 / 28 239 | — |

- desktop-app: `pending_changes.rs` (`PendingChanges`, `PendingChange`, `ChangeState`,
  `Expected` {Deleted, Off, Kept, Written}, `ChangeEnd`, `PendingChangeError`, snapshot
  `PendingResources`) replaces `resource_mutations.rs`' journal (own-write echo moved with
  it). Ids never repeat in the process. Committed changes settle when the page each window
  shows (`SubscriberMailbox::shown_page`, set by `LibrarySession::bind_resource_query`), the
  details a window shows of one of its Resources, and the sources are no longer stale or in
  flight (`settle_caught_up_changes`, run from `deliver_query_update`); settled Resources stay
  in the snapshot with their commit generation (1024 kept) so data read before the commit
  (pages, status, the Usage overview) still shows the result. `PartlyApplied → Abandoned` is
  allowed (the diagram didn't draw it; a switch must end it too).
- Supervisor: `submit_mutation` admits a pending change (`pending_change`: also
  `RemoveAvailability`, as `Written`) and posts the snapshot to every window
  (`SubscriberDelivery::pending_changes`); `settle_resource_change` moves it on the answer
  (`done_resources`: a stopped run keeps what went, refusals are released). Page/status
  publication no longer pauses while any change runs (`has_pending` gates gone; details of a
  Resource still being written are still retired); submission no longer invalidates reads;
  `admit_read_beside_waiting` and `retain_key` went. Phase 2 follow-up: the controller starts a
  stale sources read itself after each publication (`read_stale_sources`; only `Stale`, so a
  failed read is never retried).
- Window: `LibraryRoute::{resource_deletions, pending_turn_offs, pending_copy_removals}` and
  `ResourceDeletions` went; the route holds the snapshot (`accept_pending_changes`, taken
  synchronously by `LibrarySessionController::submit_resource_change` and from each delivery
  after its query keys). Projections in `routes/library/pending_projection.rs` (replaces
  `optimistic_projection.rs`): `project_page`, `project_usage`, `project_detail`,
  `project_sources`, `project_tags` (sidebar, Tag page header, Filters › Tag). Delete, bulk
  Delete, Turn off/on, Usage Keep/Unkeep and Remove copy take no `MutationState` ticket; the
  progress bar also shows while a change is being written. `MutationState` stays for: editor
  save, version restore, Add project, Clear history, Library file import/export, Evals' check
  toggle.
- Tests: `pending_changes::tests::*` (transition table, disallowed moves, a switch at every
  state, all-or-nothing admission, overlay fencing), `supervisor::pending_change_tests::*`
  (a Turn off in flight holds back neither reads nor other Resources; settles only once the
  shown page is read again, in the same delivery; failed write; stopped run; late answer after
  abandon), `pending_projection::tests::*` (one per view). Updated: the supervisor page test
  (renamed `a_page_requested_while_a_resource_change_runs_is_read_at_once`), the route memo
  test; removed the `ResourceDeletions` state tests and the journal's own tests (ported).
  `cargo nextest run -p desktop-app`: 315 passed.
- Finished (second session): the 8 failing desktop-features tests triaged. Updated to the new
  behaviour (busy from submission, not a window-wide `MutationState`):
  `a_delete_refused_after_a_reopen_says_so`, `a_delete_answered_after_a_reopen_ends`,
  `a_copy_removal_answered_after_a_reopen_shows_how_it_ended` (assert the Resource pending,
  not the shell busy); `a_copy_removal_{answered,planned}_across/after_a_switch…` (the old
  Library's removal must not hold the Resource in the new one); the two shell tests became
  `a_refused_remove_copy_keeps_the_running_one` and
  `a_remove_copy_line_ends_with_its_answer_or_a_library_switch` (the line, not the hold; a
  second Remove copy is refused while one runs: `copy_removal_running`). Real bug fixed for
  `an_edit_typed_during_a_save_is_saved_after_moving_on`: a save queued behind its own save was
  refused `ResourceBusy` because the first save's change stays pending until it settles; a
  `Written` change may now take a Resource over from a committed `Written` one
  (`PendingChanges::request`, test `a_write_follows_a_committed_write_of_the_same_resource`).
- Real bug found by the new app-level test: a deleted row came back between the commit and the
  page re-read, because Library generations don't move with writes (data read before and after
  a commit carry the same one). Overlays are now shown until a change settles, whatever the
  data; once settled, a deletion still shows everywhere, and other results only on data dated
  before the commit by a commit count (`Commits`, Usage stamps its reads with it). Settling no
  longer compares page generations. `abandon_all` now runs when a registration retires.
- Also: the selection bar shows Turn on for rows being turned off (`Selection::many_members`
  overlays the snapshot); a bulk Delete ends selecting at submission; Usage drops rows being
  deleted from its selection; verify `mutate` faults (hold/fail a window's change,
  `ControllerLane::fault_work`).
- New tests: `the_list_hides_a_deleted_row_before_the_write_commits`,
  `a_refused_delete_restores_its_row_with_one_notice`,
  `the_list_marks_a_turn_off_before_the_write_commits`,
  `a_deleted_row_leaves_usage_before_the_write_commits`, `a_settled_deletion_shows_everywhere`.
  Scenarios `resources/{pending-off,pending-delete,failed-off-restores}`, `usage/pending-delete`.
- `architecture.md` "Changes to Resources" written.
- **Phase 3 measurements (2026-12-05, same snapshot and scenarios as phase 0, release, 3 runs
  each, nothing else building).** Median / slowest, ms:

  | Scenario | | Click → result | Click → committed | Committed → Sources current |
  |---|---|---|---|---|
  | Remove `pg` › Delete everywhere | Phase 2 | — | 493 / 494 | 131.5 / 138.2 |
  | | Phase 3 before | 633.8 / 667.4 | 498.0 / 536.2 | 132.0 / 145.6 |
  | | Phase 3 after | 1.0 / 1.0 | 491.6 / 503.2 | 152.5 / 194.1 |
  | Turn off tag `imported` (61) | Phase 1 | — | 27 150 / 32 144 | — |
  | | Phase 3 before | 27 672 / 28 621 | 27 474 / 28 239 | 197.7 / 382.3 |
  | | Phase 3 after | 0.6 / 0.6 | 27 534 / 29 914 | 157.2 / 187.1 |

  Click → result meets the < 50 ms target: `change_shown` lands 1 ms after
  `resource_mutation_submitted`, before the write lane starts the write. The write itself is
  unchanged (Remove 489 ms commit, Turn off 27.5 s, still phase 4's copy removals).
  Committed → Sources current is within run-to-run spread of before (the per-run ledgers for
  Remove: 129, 152, 194). The ledgers show the same shape as phase 2: publication at +0, then
  123–187 ms before the next page query starts, and the sources and the page land together
  ~7 ms later, so the controller's `read_stale_sources` didn't make the sources line sooner.
  [INFERENCE] that gap is still the window's foreground work handling the delivery; not
  pursued here (it doesn't affect click → result).
- Closing checks: `pending_change` matches every `LibraryMutation` variant by name (no `_`
  arm). `cargo clippy -p desktop-app -p desktop-features --all-targets --locked -- -D warnings`
  is clean after fixing phase 3's findings (long first doc paragraphs in `pending_changes.rs`,
  `map_or_default`, a binding named like `state`, redundant clones left by removed uses, the
  Usage scenario list split so `pending-delete` is its own function; `read_stale_sources`'
  doc had taken `sync_project_source_roots`' first lines). The architecture diagrams render
  with `@mermaid-js/mermaid-cli` (a `;` in the state diagram's Failed label split it). One
  `cargo xtask verify --changed`: fmt, arch, clippy (changed packages all targets, workspace)
  and tests (3991) passed, 1108 frames passed; exit 4 only for the known baseline regressions
  (`resources/add-eval-menu`, `resources/turn-off-menu`, `settings/sources-harness-plugin`,
  `settings/sources-new-skills`, `settings/sources-new-skills-skipped`) and the missing
  `settings/sources-remove`, `settings/sources-show-members` and phase 3's new shots. No
  baselines updated.
- Left: per-view frame tests for the Tag page, details, Settings › Sources and the sidebar
  (projections are unit-tested only).

**Phase 4 partly built (2026-12-06): cheaper harness-copy removal.** Item 1 (Turn off's
removals) is done; deletion plans in one request, the window work after a publication and
batching a Delete run's flushes followed in the next two sessions (below).

- Cause confirmed before optimising (release bench + macOS `sample`, new bench
  `turn_off/resources_20/copies_80/library_200`): phase 1's guess (device flushes) was only part
  of it. 73% of a Turn off was each removal's metadata publication, which published the whole
  Library snapshot and so re-verified every Resource's files (`resource_head`'s pinned
  manifest checks, `verify_resource_files_cached`) once per copy: O(Library) per removal, which
  is why the real Library (197 Resources) paid ~98 ms per copy and a 5 ms debug test didn't.
  The quarantine rename's `F_FULLFSYNC` was 9%, then 29% once publication was narrow; each
  removal also re-planned its whole Resource (~12%).
- Storage: `LibraryStore::publish_authoritative_resource` (one Resource's row and files, the
  snapshot's Projects, Targets, receipts and history) and `publish_authoritative_receipts` (no
  Resource row at all); `MAX_HISTORY_ROWS` is public. `RemoveAvailability`
  (`deletion.rs::remove_availability`) publishes through the first, so every lone copy removal
  (Remove copy, Replace's retire, numbered copies, aliases) no longer re-verifies the Library.
  Same transaction, same checks; no flush changed.
- Harnesses: the reviewed removal splits in two for a run (`filesystem::QuarantinedArtifact`,
  `quarantine_reviewed_artifact`, `flush_quarantines` → `FlushedQuarantine::remove`;
  `workflow::quarantine_installation` / `remove_quarantined_installation`;
  `confinement::confined_rename_unflushed`). The lone `remove_reviewed_artifact` is unchanged
  (it now shares `remove_quarantined` and `reviewed_installation`).
- Backend (`turn_off.rs`): linked aliases still go one `RemoveAvailability` at a time, first.
  Every other copy goes in runs of at most 64 (`MAX_REMOVALS_PER_RUN`, asserted below
  `MAX_HISTORY_ROWS`) under one admission and write session: each copy planned once per
  Resource under the session, journaled as its own `remove-availability` operation with the
  same evidence, its external-effect checkpoint recorded, checked and renamed into quarantine
  unflushed; then each folder flushed once; then each quarantine checked again and unlinked
  (one that changed goes back); then one `publish_authoritative_receipts` removing the run's
  receipts with one `availability-removal-<operation>` history entry per removal; then each
  removal's receipt-recorded checkpoint and complete. Footprints refresh once per Turn off.
- **Durability argument** (also in `turn_off.rs`' module docs and `QuarantinedArtifact`'s):
  a lone removal flushes its folder right after its quarantine rename so that the rename is
  durable before any unlink and before the publication. In a run every rename of a folder
  happens before that folder's one flush, and nothing is unlinked or published until every
  folder of the run is flushed, so the same order holds for every copy: intent journaled →
  rename durable → unlinks → publication. A crash before the flush leaves each copy whole
  under its own or its quarantine name (as a crash around a lone rename does); between the
  flush and the publication each removal is at its external-effect checkpoint with its copy
  quarantined or gone, exactly the window a lone removal has (now several at once); after the
  publication each removal's own history entry proves it to recovery. A failed flush restores
  every quarantine of the run. The run is capped below the history's 100 rows so no entry of
  it rolls off before its checkpoint. SQLite's commits stay as they were (WAL,
  `synchronous = NORMAL`).
- Tests: `tests::turn_off::a_turn_off_removes_every_copy_each_as_its_own_removal` (one
  completed operation and one history entry per copy) and
  `a_turn_off_run_stopped_part_way_leaves_each_removal_recoverable` (stopped after the run's
  copies left but before its publication: every removal `recovery-required`, copies gone,
  receipts kept, inspection says Review as for a lone removal; stopped after the publication
  (`FailurePoint::RunPublished`): every receipt gone, inspection says Complete for each).
  Existing removal/recovery tests unchanged and passing.
- Measurements (release). Bench `turn_off` (20 Skills, 80 copies, 200-Resource Library):
  3.31 s before → 0.90 s with the narrow publication → 0.27 s with runs (41 → 3.4 ms per
  copy). Copied Library, Turn off tag `imported` (61, 257 copies), 3 runs, click → committed
  median / slowest: 27 534 / 29 914 ms (phase 3 after, same committed code) → 1 441 / 1 503 ms;
  click → result 0.5 ms; committed → Sources current 182.5 / 190.8 ms. Remove `pg` › Delete
  everywhere (a Delete run, not changed here), 3 runs: click → committed 491.6 / 503.2 →
  472.5 / 491.0 ms (within spread), committed → Sources current 194.6 / 195.2 ms.
- Checks: `cargo nextest run -p library-backend -p harnesses -p storage` 1200 passed;
  `cargo nextest run -p runtime -E 'test(/turn_off|turn_on|off/)'` 25 passed. One
  `cargo xtask verify --changed` after a clippy fix (`type_complexity` in the new test; the first
  run stopped at that gate): fmt, arch, clippy (changed packages all targets, workspace) and
  tests passed, 1108 frames passed; exit 4 only for the known baseline regressions
  (`resources/add-eval-menu`, `resources/turn-off-menu`, `settings/sources-harness-plugin`,
  `settings/sources-new-skills`, `settings/sources-new-skills-skipped`) and the missing
  `settings/sources-remove`, `settings/sources-show-members` and phase 3's new shots. No
  baselines updated.
- Not done in that session: a Delete run still flushed once per copy, and deletion plans were
  read one request per member. Both are built below (2026-12-06, second session).

**Phase 4 continued (2026-12-06): deletion plans in one request, and Delete runs that skip a
changed Resource with one flush per folder.** Built, tested and measured. The window work after
a publication and the Delete sheet's version reads followed (below).

- Plans in one request: `engine::library_runtime::ResourceDeletionPlansRequest` (members =
  Resource + precondition, answered `DeletionPlanReplies`, a plan or `RequestError` per member
  in order) replaces the one-Resource request; one interactive-lane job
  (`runtime::execution::reads::execute_resource_deletion_plans`), still one latest-wins slot
  (`PendingLibraryWork::deletion_plans`; since the fix below, one read per member list that an
  identical request joins). `LibrarySubscription::request_resource_deletion_plans`
  (test-only counter `deletion_plan_requests`). The Delete sheet (`read_member_plans`) asks for
  every member at once; members whose version changed are read again one at a time and then
  followed up together in one extra request (`follow_member_changes`); per-member review states
  and the stale-plan recheck before Delete are unchanged; Remove copy and the single Delete go
  through the same request with one member. Milestones `delete_sheet_requested` /
  `delete_sheet_ready` and the library-copy measure `click_to_sheet_ready`
  (`docs/performance.md`). Test (failed first: 40 requests): `a_large_sheet_reads_every_plan_in_one_request`.
- Delete runs, exactly as "Deleting a run (decided 2026-12-06)": `deletion.rs` module docs hold
  the failure table, the five steps and the durability argument (Turn off's, extended to the
  put-back: `TargetWritten → Failed` only after the renames back are flushed, aliases untouched
  until step 5). `delete_resources` → `delete_in_run` (steps 1–5), `take_run_member`,
  `check_linked_aliases` (an alias must be in sync or gone; it stays in place), `put_back`
  (rename back unflushed, one flush per folder, `Failed` or `RecoveryRequired`),
  `RunMember::finish` (aliases unlinked, then copies deleted). Trash Resources go after the run
  via `remove_deletion_step`, sharing the one publication. Classification `deletion_skip`
  (exhaustive: stale/validation/conflict/changed target skip; I/O, storage, recovery stop). A
  stop before step 5 puts every copy still aside back and deletes nothing; a failure in step 5
  leaves that Resource `RecoveryRequired` and puts the rest back. Harnesses:
  `workflow::quarantine_copy` (native sources), `FlushedQuarantine::check`,
  `filesystem::rename_back` → `RenamedBack::flush` (`PutBackError`), shared
  `atomic_replace::check_quarantined`.
- Engine: `MutationOutcome::ResourcesDeleted { deleted, skipped: Vec<SkippedDeletion>, stopped }`,
  `DeletionSkip { Changed, PlanExpired }`; effects read the skipped Resources again; pending
  changes restore them (`done_resources` keeps only `deleted`). Window: one notice grouped by
  why (`usage_presenters::deletion_report`: "Didn’t delete review, deploy and lint: they changed
  since you confirmed."); a single Delete still uses `DeleteResource` and fails as before.
- Tests (the behaviour ones failed first against the stop-at-first run):
  `tests::deletion_run::{a_deletion_run_skips_a_resource_that_changed_after_its_plan,
  a_copy_changed_in_quarantine_is_put_back_whole_and_the_rest_deleted,
  an_io_failure_stops_the_run_and_leaves_later_resources_untouched,
  a_deletion_run_that_crashes_leaves_every_resource_recoverable}` (simulated crashes, a panic at
  `FailurePoint::{RunQuarantined, RunFlushed, RunRenamedBack, RunDeleted}`; at each, every
  Resource is still listed, `TargetWritten`, and recovery inspection says Review for each, the
  copies aside, back, or gone as the point implies), plus the moved
  `a_deletion_run_deletes_each_resource_as_its_own_operation` and
  `a_deletion_run_that_deletes_nothing_fails_as_one_deletion` (now every plan expired);
  `a_bulk_delete_skips_a_member_that_changed_and_deletes_the_rest` (window),
  `a_run_of_deletes_groups_what_it_skipped_by_why`, the pending-change run test (now skip +
  stop), the scheduler slot test.
- Measurements (release, nothing else building). Bench `source_removal/members_68/library_250/one_run`
  (plans + run): 1.98 s (re-measured before; 1.90 s in the earlier Status) → 0.744 s. Copied
  Library, Remove `pg` › Delete 11 everywhere, 3 runs, median / slowest ms:

  | | Click → sheet ready | Click → committed | Committed → Sources current |
  |---|---|---|---|
  | Before | 38.4 / 38.7 | 501.0 / 527.9 | 138.7 / 140.7 |
  | After | 36.5 / 37.0 | 339.0 / 339.6 | 141.7 / 143.2 |

  Sheet-ready barely moved: the 11 plan requests were not its cost. [INFERENCE] most of the
  ~37 ms is `request_source_deletion` reading each member's version one revision read at a
  time before the sheet opens (11 round trips); a batched version read (or planning without
  a precondition read first) is the next step there.
- Checks: `cargo clippy -p harnesses -p library-backend -p engine -p runtime -p desktop-app
  -p desktop-features -p xtask -p kitling --all-targets --locked -- -D warnings` clean;
  `cargo nextest run -p library-backend -p harnesses -p engine` 1172 passed;
  `-p desktop-app -p runtime -p protocol` 809 passed; desktop-features delete/usage/resources
  filters 233 passed. One `cargo xtask verify --changed`: fmt, arch, clippy (changed packages
  all targets, workspace) and tests passed, 1108 frames passed; exit 4 only for the known
  baseline regressions (`resources/add-eval-menu`, `resources/turn-off-menu`,
  `settings/sources-harness-plugin`, `settings/sources-new-skills`,
  `settings/sources-new-skills-skipped`) and the expected missing baselines. No baselines
  updated.

**Phase 4 complete (2026-12-06, third session): the sheet's version reads, the work after a
publication, and the status rebuild.** Click → committed beats phase 0 on the bench
(`source_removal`, 68 members: 4.75 s one write per member → 0.744 s, second session) and on
the copied Library (Remove `pg` 502 / 564 → 332 / 340 ms; Turn off tag `imported` 18 121 ms
for 32 of 61 → 1 313 / 1 333 ms for all 61), so phase 4 is done.

- Measurement first. New ledger spans (`docs/performance.md`): every lane job
  (`resource_read`, `revisions_read`, `deletion_plans_read`, `harness_reconciliation`,
  `automatic_harness_mutation`, `lane_work` for the rest; `work_milestone` now matches every
  job by name), the query-store reads (`sources_read`, `harness_plugins_read`,
  `library_skills_read`), `waiting_approvals_read`, and the window's mailbox handling
  (`library_delivery` around each drained delivery and what its events run, `status_delivery`
  inside it). The library-copy report gained `committed_to_page` (last write's end → the next
  `page_accepted`). Two release `sample` profiles of the runner (mid-frame, 5 s at 1 ms) back
  the spans.
- **Sheet ready (item 1): the cause was not the version reads.** The ledger splits Remove `pg`'s
  click → sheet ready (37 ms) into 11 one-at-a-time version reads, 3–4 ms all told, and the one
  `deletion_plans_read`, 33–37 ms: planning inspects every harness copy of every member
  (`source_deletion_view` → `harnesses::filesystem::inspect_artifact`, confined directory
  listings and opens, ~3 ms per member), which is the review the sheet shows and was left as
  it is. The version reads were batched anyway, since they were sequential round trips:
  `engine::library_runtime::ResourceHeadsRequest` (Resources → `HeadReplies`, a head, none for a
  gone one, or a failure each, in order; unbounded, so a source larger than any queue is read
  whole), one interactive-lane job (`execute_resource_heads`), one latest-wins slot
  (`PendingLibraryWork::heads`; since the fix below, joined like the plans),
  `LibrarySubscription::request_resource_heads` (test counter
  `head_requests`). Remove (`request_source_deletion`) and the sheet's follow-up of changed
  members (`follow_member_changes`) each send one; `CurrentVersion` went. Test (failed first:
  0 requests): `a_large_source_reads_its_members_versions_in_one_request`;
  `a_large_source_offers_every_member_for_deletion` still passes. The reads went from 11 jobs
  (~3.5 ms) to one (0.8 ms); click → sheet ready 37.0 / 76.9 → 36.8 / 38.7 ms (3 runs each,
  within spread).
- **Work after a publication (item 2): it was not window foreground work.** With the spans,
  the window's delivery takes 1–2 ms (`status_delivery` 0.1 ms). The gap was
  `ReadWaitingApprovals`, which `LibraryRequests::refresh_waiting` starts on every status
  update: `LibraryStore::waiting_approvals` read and verified every file of every Resource
  (`resource_with_files` → `verify_canonical_files`: realpath, open, SHA-256 per file) to ask
  `needs_approvals`, which needs only the metadata and the entrypoint. 54% of the runner's
  main thread in the mid-frame profile; 81 ms median per read (511 reads in one frame, slowest
  248 ms). The runner runs it on its one thread between the sources read and the deleting
  window's answer, so the page re-read waited for it. [INFERENCE] In the app it runs on a
  background thread beside the page and sources reads, so a window didn't wait on it there,
  but it took a core for ~80 ms on every status update (hundreds during a first open).
  Fix: `waiting_approvals` reads each Resource's metadata and verifies only its entrypoint
  (`asks_for_approvals`), and reads and verifies the whole bundle only for a Resource whose
  entrypoint or file paths ask for approvals; same answer (a Resource that asks for nothing
  has no waiting decisions), and one whose files can't be verified is still left out. Existing
  approval tests pass unchanged (`file_approvals`, `file_declines`, `name_clashes`, upstream).
  Release, 3 runs each, median / slowest ms:

  | Scenario | | Committed → Sources current | Committed → page accepted | Click → committed |
  |---|---|---|---|---|
  | Remove `pg` › Delete 11 everywhere | Before | 140.2 / 145.3 | 141.5 / 146.5 | 362.0 / 365.2 |
  | | After | 83.5 / 89.5 | 84.7 / 90.6 | 332.4 / 339.6 |
  | Turn off tag `imported` (61) | Before | 129.6 / 136.8 | 130.8 / 138.1 | 1 312.3 / 1 350.3 |
  | | After | 79.4 / 80.3 | 80.5 / 81.5 | 1 312.6 / 1 333.0 |

  `waiting_approvals_read` 81.4 → 38.6 ms median per read, and each copy frame ~80 s → ~55 s
  (the first open's ~510 status updates each paid it). What is left after a commit in the
  runner, serialized: the sources read (~33 ms), the approvals read (~38 ms, now mostly
  verifying 197 entrypoints), the page read (~6 ms).
- **Status rebuild (item 3): not worth it.** `indexed_read_model` is ~2.6 ms per rebuild (122
  of 3 616 main-thread samples over ~47 writes; most of it `tag_summaries`' query): under 1% of
  Remove `pg`'s 330 ms commit and 0.2% of Turn off's 1.31 s. Nothing changed.
- Found, not changed (outside phase 4's actions):
  - The approvals read still runs on every status update. Reading it again only when a change
    can move it (content, approvals, Resources added or removed), e.g. as a query-store
    family invalidated by `MutationEffects`, would remove the remaining ~38 ms per update.
  - The copy's first open is mostly automatic install plans: `taken_instruction::
    other_holder_for_paths` builds `authoritative_snapshot`, verifying every Resource's files,
    per plan and per `sync_copies` (~35% of the runner's main thread after the fix).
  - The scenarios act while that first open still runs (517 automatic harness mutations per
    frame), so their timings include its contention.
- Checks: `cargo clippy -p storage -p engine -p runtime -p desktop-app -p desktop-features -p
  kitling -p xtask --all-targets --locked -- -D warnings` clean (after shortening one doc
  paragraph); `cargo nextest run -p desktop-app -p runtime -p engine -p xtask` 1091 passed;
  `-p storage -p library-backend -p kitling -E 'test(/approv|declin|clash|upstream|performance|infrastructure/)'`
  231 passed; desktop-features delete/usage/sources/library/requests filters 433 passed. One
  `cargo xtask verify --changed`: fmt, arch, clippy (changed packages all targets, workspace)
  and tests (3922) passed, 1108 frames passed; exit 4 only for the known baseline regressions
  (`resources/add-eval-menu`, `resources/turn-off-menu`, `settings/sources-harness-plugin`,
  `settings/sources-new-skills`, `settings/sources-new-skills-skipped`) and the expected missing
  `settings/sources-remove`, `settings/sources-show-members` and phase 3's shots. No baselines
  updated.

**Fix (2026-12-06, fourth session): a window never loses a read to another's request.** Phase
4's heads and plan reads were each one slot per Library, shared by every window, where the
newest request replaced the waiting one and the replaced caller was answered `Superseded`.
Confirmed with tests through the real supervisor, every one failing first.

- How it showed (tests in brackets):
  - Two windows press Remove › Delete N everywhere at once, or one window presses it twice
    before the Library answers: the earlier press says "Couldn't read what it brought"; the
    other opens its sheet (`two_windows_removing_a_source_at_once_each_open_a_ready_sheet`,
    `pressing_remove_twice_at_once_opens_one_ready_sheet`; supervisor:
    `two_windows_reading_heads_and_deletion_plans_at_once_each_get_them`).
  - Two windows open a Delete sheet at once, on any Resources (the Library's Delete, Usage's,
    Remove's): the earlier sheet shows each member "Couldn’t check where it’s installed."
    (`two_windows_deleting_at_once_each_read_their_own_plan`). By the code, a Remove copy
    planned in one window while another opens a sheet ended "Couldn't remove copy" the same
    way (not tested separately: same request, same slot).
  - Not inside one sheet: its reads never overlap (changed members are followed only after
    the first answer; Check again and Try again show only once every member answered), and a
    sheet closed and opened again before its plan answers drops the old answer by its
    generation (`a_sheet_opened_again_before_its_plan_answers_shows_the_new_plan`, which
    passed before the fix too).
- Audit of every newest-wins slot in the scheduler (`pending.rs`, `scheduling.rs`). The
  supervisor test `two_windows_reading_one_resource_at_once_each_get_their_answer` failed first
  (its versions read was answered `Superseded`); what a replaced read showed is read from the
  callers' code:

  | Slot | Waits per | Who asks | Superseding was |
  |---|---|---|---|
  | `heads` (`Option`) | Library | every window's Remove, every sheet's follow-up | wrong: different callers |
  | `deletion_plans` (`Option`) | Library | every window's Delete sheet, Usage's Delete, Remove copy | wrong: different callers |
  | `revision_reads` | Resource | the detail's Versions fact (`request_head_origin`) and Version history (with attempts), in every window | wrong: two windows, and in one window the history and the Versions fact of one Resource, which ask for different reads (a replaced history shows its load error; a replaced Versions fact waits for the next detail) |
  | `revision_file_reads` | Resource + revision | the instruction editor's reload, in every window | wrong: two windows on one instruction, and the replaced one doesn't reload |
  | `draft_reads` | Resource | draft recovery in the inspector and the editor sheet, in every window | wrong: the replaced editor shows "A newer request replaced this one." instead of offering recovery |
  | `draft_writes` | Resource + draft | one editor (a draft id is a UUID per edit session) | right: the same editor's newer write; kept |
  | `pages`, `resources` (details) | request / Resource | nobody waits on a reply: the result goes to the query store every window reads | right: coalescing; kept |
  | content reads (Prompts, Contexts) | window + query family | one window | right: keyed by subscriber; kept |
  | reconcile, activity, adoption, Harness reconciliations, automatic slots | merged | no reply per caller | right: merged; kept |
  | mutations | FIFO | | never superseded |

- Fix: the five wrong slots are `KeyedQueue`s (the old `LatestByKey`, whose collision rule is
  now chosen per queue: pages and details coalesce, draft writes replace, reads join). A read
  waits per what it reads: heads per Resource list, plans per member list (Resource and
  precondition), versions per Resource, page size and attempts (`RevisionReadKey`), files per
  revision, drafts per Resource. An identical request joins the waiting read
  (`engine::library_runtime::JoinedRead`, `engine::responder::Responders`), and the one
  execution answers every caller (`OneShotResponse::to_all`). Bounds: at most
  `MAX_PENDING_KEYED_READS` (32) distinct reads per queue and `MAX_CALLERS_PER_READ` (16)
  callers per read; one more is refused like a full queue (a Delete says the Library is busy;
  every other caller handles a refusal as it already did). Superseding is left only for draft
  writes. The verify faults answer every joined caller. "Couldn't read what it brought" now
  shows only when the read itself failed or every member is gone.
- Tests: those named above, plus `pending.rs`' `identical_revision_reads_share_one_read_*`,
  `draft_reads_share_one_read_*`, `deletion_plan_requests_join_the_same_read_*`,
  `a_read_answers_a_bounded_number_of_callers_and_reads` (they replace the latest-wins tests
  of these reads) and `responder::tests::every_joined_caller_gets_the_one_answer`.
- Checks. Before the fix: `cargo nextest run -p desktop-app -E 'test(/two_windows_reading/)'`
  2 failed (both reads answered `Superseded`); `-p desktop-features -E
  'test(/two_windows_|pressing_remove_twice/)'` 3 failed (a "Couldn't read what it brought"
  notice in the first window, the same after a double press, and the first sheet without its
  plan); the reopen test passed. After: `cargo clippy -p engine -p runtime -p desktop-app -p
  desktop-features --all-targets --locked -- -D warnings` clean; nextest `-p engine` responder
  and library_runtime 7 passed, `-p runtime` scheduling and execution 144, `-p desktop-app`
  supervisor, history, revision, restore, fault and draft filters 85, `-p desktop-features`
  delete, usage, delete sheet, version history, draft, instruction history, sources and editor
  filters 363, all passed. One `cargo xtask verify --changed`: fmt, arch, clippy (changed
  packages all targets, workspace) and tests (3930) passed, 1108 frames passed; exit 4 only for
  the known baseline regressions (`resources/add-eval-menu`, `resources/turn-off-menu`,
  `settings/sources-harness-plugin`, `settings/sources-new-skills`,
  `settings/sources-new-skills-skipped`) and the expected missing `settings/sources-remove`,
  `settings/sources-show-members` and phase 3's shots. No baselines updated.

Nothing below is built yet beyond what phases 3 and 4 list above.

## Why this plan

Three causes sat under the failed removal. Each one shows up elsewhere today.

1. **One click became many writes through bounded queues.** Requests past a queue's limit were
   refused or dropped, and the run carried on with the rest. True for Turn off and Turn on
   (`resource_turn_off.rs`: 40 Skills turned off 32 and showed 8 error notices, reproduced) and
   for Keep and Unkeep in Usage (`usage_view.rs`, `submit_usage_mutations`: past 32 it kept 32
   and said it kept nothing) until phase 1.
2. **Sources in a window are refreshed by hand.** `SourcesState` is read again only where a call
   site remembers `refresh_sources` (about 12 places), or on a proposal change. A change from the
   `kitling` command, an agent, or Evals (`SetUpstreamUpdates` in `evals_view.rs`) leaves
   Settings › Sources and a Resource's source line stale.
3. **What follows a commit is decided in many separate matches with `_ =>` fallbacks:**
   `SourceReferences::after_commit`, `invalidate_mutation_queries`,
   `reconciliation_for_mutation`, `settle_file_approvals`, `refresh_mutation_token_footprints`,
   `harness_folders_written_by`. A new mutation compiles with wrong defaults; adding
   `DeleteResources` needed two of them found by reading.

And the click itself waits for the disk. Except a deletion in the Library list, a change shows
only once its write commits; in the real Library each per-Resource delete was about 185 ms in
the write and about 425 ms between writes, and the write is mostly device flushes, which a
release build does not remove (bench: debug 4.9 s, release 4.8 s).

## How a change travels today

```mermaid
flowchart TD
  subgraph W["Window (desktop-features)"]
    A["Route action<br/>Delete sheet · Turn off · Keep · Remove · tags"]
    P["In-flight sets in LibraryRoute<br/>resource_deletions · pending_turn_offs · pending_copy_removals<br/>+ MutationState ticket (window busy)"]
    V["Views draw the published read model<br/>(deletions hidden early by hide_pending_deletions)"]
    SS["SourcesState / HarnessPlugins<br/>read again by refresh_sources calls"]
  end
  subgraph S["Supervisor (desktop-app)"]
    J["ResourceMutationJournal<br/>one Resource per entry, 32 at most"]
    QS["Query store (cached reads)"]
    PUB["publish_mutation: settle journal,<br/>invalidate_mutation_queries, publish status"]
  end
  subgraph R["Runtime"]
    WL["Write lane: user writes in order, 32 waiting at most"]
    EX["execute_submitted_mutation<br/>create-time delivery · attention recount ·<br/>SourceReferences::after_commit"]
    REC["reconciliation_for_mutation<br/>(automatic delivery)"]
  end
  subgraph C["Engine → library-backend → storage, harnesses"]
    CO["LibraryCoordinator<br/>generation · Actor · app-only checks"]
    BE["SqliteLibraryBackend::execute_admitted_mutation<br/>operation record · Target artifact removal ·<br/>approvals · token footprints"]
    PUBL["LibraryWriteSession: one journaled publication"]
    RM["Status read model rebuilt"]
  end
  CLI["kitling command / MCP<br/>(cli:*, agent:*)"] --> WL
  A --> P --> J --> WL --> EX --> CO --> BE --> PUBL --> RM
  EX --> REC
  RM --> PUB --> QS --> V
  A -. "remembered call sites" .-> SS
  PUB -. "never reaches" .-> SS
```

## How a change travels after this plan

```mermaid
flowchart TD
  subgraph W["Window"]
    A["Route action (one per click)"]
    V["Views draw published + pending<br/>(pure projection functions)"]
  end
  subgraph S["Supervisor"]
    CH["Pending changes<br/>(one owner, state machine below)"]
    QS["Query store: the only cache<br/>Resources · pages · status · sources · harness plugins"]
    PUB["Publication driven by MutationEffects"]
  end
  subgraph R["Runtime"]
    WL["Write lane: one entry per action"]
    EX["After commit: reads MutationEffects<br/>(delivery, git sources cache, attention)"]
  end
  subgraph C["Engine → backend → storage"]
    MU["Multi-Resource mutation<br/>DeleteResources · TurnOff/TurnOn · Keep/Unkeep · ChangeTags"]
    EF["MutationEffects<br/>(exhaustive, no fallback)"]
    BE["One write session, one operation record per Resource,<br/>one publication, one status rebuild"]
  end
  CLI["kitling command / MCP"] --> WL
  A -->|"Requested"| CH
  CH --> V
  CH -->|"submit"| WL --> MU --> BE --> EF
  EF --> EX
  EF --> PUB --> QS --> V
  PUB -->|"Committed, then Settled"| CH
```

A click records a pending change, and every view of the affected Resources shows its expected
result in the next frame. The write runs in the background. Its effects say which cached reads
to read again, for every window and whoever made the change. The pending change ends when those
reads have caught up, or rolls back with one notice.

## Explicit change state

### Ownership

| State | One owner | Who reads it | Replaces |
|---|---|---|---|
| Published Library data (pages, details, status, sources, harness plugins) | Supervisor query store | Every window | `SourcesState`'s own reads, `HarnessPlugins`' own reads, the `refresh_*` calls |
| Pending changes | Supervisor `PendingChanges` | Every window's views; routes, to tell when a Resource is busy | `LibraryRoute::{resource_deletions, pending_turn_offs, pending_copy_removals}`, `ResourceMutationJournal`'s per-Resource entries, the window-wide `MutationState` busy |
| What a commit touched | Engine `MutationEffects` | Runtime, supervisor, pending changes | The six `_ =>` matches listed above |
| What a view shows | Nobody: computed | — | Per-route copies of Library facts |

Every window sees the same pending changes: a Delete in one window hides the rows in another.

### A pending change

```rust
struct PendingChange {
    id: ChangeId,
    library: LibraryId,
    generation_seen: Generation,
    resources: BTreeSet<ResourceId>,
    expected: Expected,      // Deleted · Off(bool) · Kept(bool) · Tags(TagChange) · SourceRemoved
    state: ChangeState,
}
```

```mermaid
stateDiagram-v2
  [*] --> Requested: user confirmed (the view shows the expected result from here)
  Requested --> Submitted: write lane accepted it
  Requested --> Failed: refused (Library busy or closing)
  Submitted --> Committed: write committed at generation g
  Submitted --> PartlyApplied: run stopped part-way (some Resources done)
  Submitted --> Failed: nothing applied
  Committed --> Settled: every read in its effects is at generation ≥ g
  PartlyApplied --> Settled: done Resources' reads at ≥ g, the rest shown as they are
  Requested --> Abandoned: the window's Library changed
  Submitted --> Abandoned: the window's Library changed
  Committed --> Abandoned: the window's Library changed
  Failed --> [*]: one notice, and the view shows the Library as published
  Settled --> [*]
  Abandoned --> [*]: no notice (an answer for another Library)
```

Rules:

- **Moves go through methods that return `Result`.** A move not drawn above is an error that is
  logged, never ignored; `ResourceMutationJournalError::Unknown` is the precedent.
- **Admission is all or nothing.** A change whose Resources overlap a change still pending is
  refused as a whole (today's `ResourceBusy`), and the route disables the action for busy rows
  instead of submitting.
- **The expected result is shown from `Requested` until `Settled`.** Settling waits for the
  re-read cached reads, not for the commit alone, so a row never comes back for one frame
  between the commit and the re-read. This is what `ResourceDeletions::settle` already does for
  deletions.
- **Only the expected field is overlaid.** A change from another actor to the same Resource
  (an agent, automatic delivery) still shows, because a pending Off hides nothing else.
- **`PartlyApplied` keeps what went.** A run that left some of its Resources as they were
  settles the ones that went and restores the rest, with one notice naming both. Every bulk
  action handles a failure that belongs to one Resource and carries on with the rest: Turn off,
  Keep, and (from phase 4) Delete. Only a failure that affects the whole run stops it; see
  Phase 4's "Deleting a run" for which is which.
- **Generations fence answers.** A change belongs to the generation it was requested at;
  switching Library abandons it, and a late answer for an abandoned change does nothing.
- **Busy is per Resource.** The window-wide `MutationState` busy goes: another action on other
  Resources is never blocked by a run in flight.

### Views

Each view gets one pure function from the published read model and the pending changes to its
rows, testable without GPUI:

| View | Projection |
|---|---|
| Library list and Tag page | Hide `Deleted`; mark `Off(_)` |
| Usage | Hide `Deleted`; drop `Kept(true)` rows from the suggestions |
| Resource details | Off line and actions from `Off(_)`; closed when `Deleted` |
| Settings › Sources | Member counts less `Deleted` members; a source whose members are all pending `Deleted` shows as leaving |
| Sidebar counts | Counts less `Deleted` |

`hide_pending_deletions` (`routes/library/library_route_paging.rs`) is the first of these,
generalised.

### MutationEffects

```rust
pub struct MutationEffects {
    pub resources: Vec<ResourceId>,            // details and pages to read again
    pub sources_changed: bool,                 // sources and harness plugins to read again
    pub reconcile: Option<HarnessReconciliationRequest>,
    pub rewrite_source_references: bool,
}
impl MutationOutcome { pub fn effects(&self) -> MutationEffects }   // exhaustive match
```

The harness folders a mutation writes are known only before it applies (a delete's receipts are
gone after), so they stay a separate `LibraryMutation::planned_folders`, also matched
exhaustively. A new mutation or outcome then fails to compile until its effects are declared.

## Verifying against a copy of a real Library

Every phase is measured on a copy of the person's own Library inside the verify sandbox. Unit
tests and the bench stay; this adds the realistic case.

### The danger, and the rule

The Library stores absolute paths into the person's home: Installation receipts
(`artifact_root`, a linked alias's `owner_path`), Targets' install roots, Native sources,
Projects, and symlinks in harness folders (a link-only source into
`~/.claude/plugins/...`). The verify sandbox redirects `HOME` and the harness variables, but
not paths already in the database. A plain folder copy would delete the person's real harness
files. **No frame may start while the copied Library names any path outside the sandbox.**

### `cargo xtask verify --library-copy <library>`

1. **Snapshot without disturbing the running app.** SQLite's online backup of `workspace.db`
   (consistent while the app writes; never opened for writing) and an APFS clone (`cp -c`) of
   the Library folder, once, into `target/verify/library-snapshot/` (git-ignored). Every run
   clones the snapshot again, so numbers compare.
2. **Clone the harness folders the Library names, and only those:** the roots of its receipts,
   Native sources and Targets (for example `~/.claude/skills`, `~/.agents/skills`,
   `~/.cursor/skills`, the plugin folders link-only sources point into), into the sandbox's
   home. Never whole harness homes: `~/.claude/projects` alone is gigabytes of transcripts.
   Usage is read from the Library's own activity tables, so its page still has data.
3. **Point every path at the sandbox.** Rewrite each absolute path under the real home, in every
   text and JSON column, and every symlink target in the cloned folders, to the sandbox's home.
   Artifact ids are digests of their paths, so plans are read after the rewrite, never reused.
4. **Fail closed.** Scan every text column of every table, and every symlink, for the real home
   and for any absolute path outside the sandbox; one hit refuses the frame with exit 2 before
   the app starts. The scan doesn't trust the rewrite's list of columns.
5. **Keep it local.** Shots and reports of this seed show the person's Resource names: the seed
   never records baselines, never runs in CI, and nothing from it is committed.

Export Library → Import is the fallback when a rewrite can't be made safe: safe by
construction, but the Library file carries no receipts, so removing harness copies (about 20% of
a delete) goes unmeasured until sandbox delivery writes them again.

### What runs, and what it records

- **A release runner.** Timing frames run a release build of the runner (`--release`); debug
  timings mislead. The first release build is a cold build of its own (`cargo xtask verify`
  refuses one with too little disk); later runs are incremental.
- **The native watcher on, inside the sandbox.** Verify frames start no native watcher today
  (`verify_app.rs`), and the real Library's 425 ms between deletes likely includes watcher-driven
  maintenance. Timing frames start the FSEvents watcher on the sandbox's roots only; without it,
  phase 0 would measure a different app.
- **Timings from the app's own ledger** (`--performance-output`, `docs/performance.md`), not from
  act durations (acts wait to settle). The report adds, per scenario and run:
  `resource_mutation_submitted` → next `page_frame` (click to result),
  `resource_mutation_start` → `resource_mutation_end` (write), and commit → sources current.
  Phase 0 adds the milestones missing for the last one, and debug spans timing publication,
  `after_commit` and the attention recount, to explain the gap before any phase claims to fix
  it.
- **Several runs per scenario**, each on a fresh clone, reported as median and slowest.

| Scenario on the copied Library | Click → result | Click → committed | Committed → Sources current |
|---|---|---|---|
| Remove `rust-skills` › Delete everywhere | < 50 ms | measured | < 1 s (provisional) |
| Turn off a tag with more than 32 Skills | < 50 ms | measured | — |
| Usage: Delete 20, Keep 40 | < 50 ms | measured | — |
| A `kitling` command deletes a source member | — | measured | < 1 s (provisional) |

The Sources targets are provisional: a sources read builds a three-way plan for every member
(`upstream_status`), so its cost on the real Library is measured in phase 0 before a target is
set.

## Phases

Phases run one after another in this tree, never in parallel worktrees. Each updates Status.

### Phase 0: measure the real Library

- `--library-copy`: snapshot, harness-folder clone, rewrite, fail-closed scan, local-only seed.
- Release runner and in-sandbox native watcher for timing frames; timing rows in the report.
- Missing milestones and debug spans (publication, `after_commit`, attention recount).
- Done when: the scan refuses a copy with one unrewritten path (test); the four scenarios run on
  the person's Library; today's numbers are recorded here, including what the 425 ms gap is.

### Phase 1: one write per action

- `TurnOff`/`TurnOn { resource_ids }` and `KeepResources`/`UnkeepResources`, app-only like
  `DeleteResources`, with per-Resource results (they don't stop at a refusal).
- The journal admits a set of Resources, all or nothing; `DeleteResources` becomes journaled and
  its special case in `invalidate_mutation_queries` goes.
- Routes submit one mutation per action: `resource_turn_off.rs`, `usage_view.rs`
  (`submit_usage_mutations`), `resource_tags.rs`.
- Done when: turning off 40 Skills turns off 40 with one notice (test, the case reproduced
  above); Keep 40 likewise; the Turn off scenario on the copied Library.

### Phase 2: effects drive refresh

- `MutationOutcome::effects` and `LibraryMutation::planned_folders`, exhaustive; the six matches
  read them.
- Sources and harness plugins become query-store families, read again when
  `sources_changed`; every `refresh_sources` call goes.
- Done when: Settings › Sources is current after a delete from the app, the `kitling` command,
  and Evals' check toggle (tests); the sources column of the scenarios.

### Phase 3: pending changes

- `PendingChanges` in the supervisor with the state machine above; the projections; per-Resource
  busy; the three `LibraryRoute` sets and `MutationState` busy go.
- Tests: the transition table, including that every change ends `Settled`, `Failed` or
  `Abandoned`; one per view that the expected result shows the frame after the click; a failed
  write restores rows with one notice; a Library switch abandons silently.
- Done when: click → result under 50 ms in every scenario on the copied Library.

### Phase 4: cheaper commits, where phase 0 points

- Deletion plans read in one request (the Delete sheet reads 68 plans one after another today).
- One flush per parent folder for a run's harness removals (about 20% of a run).
- Only what a change touched rebuilt in the status, if profiling still shows it after batching.
- Done when: click → committed beats phase 0's numbers in the bench and on the copied Library.

#### Deleting a run (decided 2026-12-06)

A Delete run handles a failure that belongs to one Resource and carries on with the rest, as Turn
off and Keep do since phase 1, and as the Delete sheet already does at review (`member_changed`
in `resource_delete.rs`: "a bulk Delete keeps going without it"). Remove › Delete 68 everywhere is
one decision about a set: one member edited in a harness after the sheet opened doesn't keep the
other 67 in the Library. A skipped Resource is left exactly as it was, its source stays (it still
has a member), and its operation record ends `Failed`. Only a failure that affects the whole run
stops it.

| Failure | Kind | What the run does |
|---|---|---|
| Plan too old, or the Resource changed since the plan (version or digest) | That Resource | Skips it; nothing was touched |
| A copy changed in a harness at the first check | That Resource | Skips it; nothing was touched |
| A copy changed between its quarantine rename and the second check | That Resource | Puts its copies back, flushes, records `Failed`, skips it |
| A rename, flush or delete fails with an I/O error | The run | Stops: what is still in quarantine goes back; Resources after it are untouched |
| Putting a copy back fails | The run | That Resource is `RecoveryRequired`; the run stops |
| The publication fails, or the Library is closing | The run | Stops, as today |

The kinds follow the existing errors: stale preconditions, plan validation and changed targets
skip; I/O, storage and recovery errors stop.

Order of a run, so that nothing irreversible happens before every Resource is decided:

1. For each Resource in order: check its plan, record its intent (`TargetWritten`), and move its
   copies to their quarantine names without flushing (`quarantine_unflushed`). A linked alias
   stays in place for now: while its owner is in quarantine it points at nothing, and it points
   at the owner again if the owner goes back. A Resource with a changed copy the person confirmed
   (it goes to the Trash) is deleted on its own after the run, as today, so a Trash move never
   has to be undone.
2. Flush each folder once.
3. Check every quarantined copy again, before anything is deleted or unlinked.
4. Put back the copies of every Resource that failed step 1 or 3 (rename back, one flush), and
   record each `Failed`. `TargetWritten → Failed` is an allowed move
   (`valid_operation_transition`); writing it directly instead of `RecoveryRequired` is safe only
   because the flushed rename back proves the copies whole under their own names.
5. For the rest: unlink their linked aliases first (aliases leave before their owners), then
   delete their quarantined copies, then record their removal in one publication
   (`remove_canonical_resources`).

Outcome: `ResourcesDeleted { deleted, skipped: Vec<(ResourceId, reason)>, stopped }`, the same
shape as Turn off's; `stopped` only for a whole-run failure. Pending changes restore the skipped
Resources (`PartlyApplied`). One notice names what went and what didn't, grouped by reason:
"Deleted 65 skills. Didn't delete 3 that changed since you confirmed: review, deploy, lint." A
single Delete that is skipped still fails as today ("This changed since you opened it").

Durability: the argument Turn off's runs use (`library-backend/src/turn_off.rs` module docs),
extended to the put-back in step 4, written in `deletion.rs`. Tests stop a run before the flush,
between the flush and the second checks, during the put-back, and after the deletes, and check
what recovery inspection says for every Resource at each point. The doc comments on
`delete_resources` and `resource_bulk_delete.rs`, this plan's Status, and `architecture.md`
(Removal; Changes to Resources) change from stop-at-first to this.

## Docs to update as phases land

- `architecture.md`: a "Changes to Resources" section with the second flow diagram and the state
  machine (phase 3), and the write lane's admission by action (phase 1).
- `docs/performance.md`: the library-copy timing run (phase 0).
- `docs/agent-verification.md` and the `kitling-verify` skill: `--library-copy` and its rules
  (phase 0).
- `glossary.md`: none planned; "pending change" is internal and never product copy.
