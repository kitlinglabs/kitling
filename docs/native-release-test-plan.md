# Native release test 2026-11-26: fix plan

Drafted 2026-11-26. The second test of a native release build (HEAD `7ffc0fb1`, ad-hoc
signed, `cargo xtask macos bundle`) ran on this Mac with a sandboxed `HOME` that held copies of
the real harness folders (`~/kitling-native-test-20261126/`; raw notes in its `findings.md`).
Every route was exercised through the macOS Accessibility tree. Each finding below was then
traced in the code; file:line references are from that investigation, and anything not proven
by code is marked [INFERENCE].

## Status (2026-11-26)

Nothing built. Investigation only. Phases are in fix order; each ends with
`cargo xtask verify --changed`. Bugs start with a failing test (the user rule), then the fix.

**2026-11-26, Phase 1 agent (P1 only; P2 and P3 not started).** Built **P1**:
- Specs declare harness-managed folders per root (`managed = [...]` in `RootSpec`, validated
  as relative paths): Claude Code `config` and Cursor `claude_home` → `skills/synced`; Codex
  `config` and Cursor `codex_home` → `skills/.system` (Cursor's `skip_system_skills` on
  `compat-agents` was dropped for this; DeepSeek keeps its own). `HarnessEnvironment::
  harness_managed_folders()` / `HarnessManagedFolders` (lexical and resolved spellings) and
  `is_harness_managed_source`.
- Discovery never walks a managed folder, so nothing in it is adopted (Codex no longer adopts
  its `.system` skills either). `native_source_removal_roots` returns no roots for a source in
  or linked into one, so every deletion view is Blocked (fail closed; this also blocks
  `native_copy_removal`, `retire_replaced_copies`/Replace via `copy_in_the_way` → OutOfReach).
  `source_matches_target` refuses managed and Missing sources, so neither is ever a delivery
  destination; `inferred_shared_delivery`/`validate_shared_sources` ignore Missing sources.
- A source in a managed folder that is gone or already Missing is forgotten (removed from the
  Resource, files untouched) at source observation instead of being flagged, so it never
  counts toward attention; a live one adopted by an older Library stays tracked read-only
  (Blocked, so its Claude Code Target is listed as the user's own copy).
- Background move ("also reconsider"): it was a documented (architecture.md ownership model)
  and tested feature, so it is kept but restricted to copies Kitling itself delivered: copies
  inside a plugin folder Kitling wrote under a former name (`kitling_plugin::
  is_in_kitling_folder`). A user's own copy beside the plugin never moves on its own and is now
  always listed in `own_copy_targets` (automatic delivery skips that Target) until an explicit
  take-over, which is P3's "Use Kitling's version". `architecture.md`'s ownership-model line
  still says an adopted user copy moves on its own and needs updating with P3.
- Tests: `plugin_move::synced_skills_are_never_moved_or_removed`, `discovery::tests::
  harness_managed_skill_folders_are_never_discovered` (replaces the Codex `.system` test),
  `inventory::tests::harness_managed_copies_have_no_removal_roots_and_take_no_delivery`;
  plugin-move tests rewritten to the new contract (`a_users_own_copy_never_moves_on_its_own`,
  `a_copy_of_an_older_revision_stays_the_users_own`, `a_linked_copy_and_an_ordinary_copy_both_stay`);
  spec parity golden updated. Not written: a separate `tests/upstream.rs` Replace test.
- Left: **P2** and **P3** in full (design notes: P3 needs adoption to record the copy's own
  digest plus a "Kitling's to update" marker, a plan-admission check in `prepare_install_plan`,
  `ResourceDetail::taken_copies`, a `TakeOverCopies` mutation that records the copy with
  `record_copy_revision` and restores the prior head, the detail UI and the
  `resources/detail-taken-copies` scenario; P2 needs the frontmatter helpers moved from
  `harnesses::spec::policy::shared` into `domain` so storage can rebuild name/description).

**2026-11-26, P2 agent.** Built **P2**: the frontmatter helpers (`split_skill_frontmatter`,
`frontmatter_field_present`, `set_frontmatter_field`, `yaml_scalar`) moved to
`domain::skill_frontmatter` (harnesses callers import them there; no re-exports), plus
`with_skill_identity` (sets `name` = slug and `description` from the fields, drops a replaced
key's indented continuation lines, keeps every other key/order/quoting, returns content whose
two keys already match unchanged, takes the previous entrypoint's frontmatter when given a body
alone, leaves frontmatter-less content as is), `skill_body` and `editable_entrypoint`. Storage
`plan_create`/`plan_update` rebuild a Skill's frontmatter this way, so a description or name
edit changes the files and delivery rewrites `SKILL.md`. The inline inspector editor, its edit
session snapshot and the sheet editor hold only the body. Tests: storage
`editing_the_description_rewrites_skill_frontmatter`, shell
`description_field_edit_reaches_frontmatter_and_harness_copy`, domain `skill_frontmatter::tests`.
Not changed: restore, folder import, adoption and upstream paths write entrypoints as before.
Left: **P3**.

**2026-11-26, P3 agent.** Built **P3**:
- Adoption: `harnesses::invocation_keys::same_apart_from_invocation_keys` compares two copies
  without every spec's invocation frontmatter keys (`disable-model-invocation`, `autoinvoke`,
  `user-invocable`) and supplemental model-invocation keys (`agents/openai.yaml`
  `policy.allow_implicit_invocation`; a file left empty counts as absent). Storage takes it as
  `ResourceAuthoring::with_copy_equivalence` (the backend's adoption passes it); a new copy that
  joins a Resource and equals the Library files (on disk, or written earlier in the same batch)
  apart from those keys keeps its own digest as `adopted_digest`, so `validate_shared_baseline`
  admits it and delivery updates it while it stays as adopted. Anything else keeps the Library
  digest as baseline and stays the user's. No new field or schema change.
- `harness_reconciliation.rs` logs Backend planning failures at info (others still warn).
- Read model: `ResourceDetail::taken_copies: Vec<TakenCopy { target_ids, path, reason:
  OwnEdits | CouldntUpdate(String) }>` (one entry per folder, so Codex and Cursor reading
  `~/.agents/skills` share one), derived in `library-backend/src/taken_instruction.rs` from
  `own_copy_targets`, `replaces_unverified_files`, `SourceChanged` and other plan failures.
- `LibraryMutation::TakeOverCopies { resource_id, target_ids }` (app-only): reads the copy,
  `record_copy_revision` + `RestoreRevision` of the prior head unless the Library already holds
  its digest, then either moves a copy beside the plugin into it (`native_copy_removal`) or
  rebaselines the shared sources (`LibraryWriteSession::record_source_take_over`), then
  installs each Target. Keep theirs is `ExcludeTarget` per Target.
- UI: detail facts list "Codex has its own copy · Use Kitling's version · Keep theirs" (or
  "Couldn't update the copy X reads", reason as tooltip) and "Take over these copies (N)" when
  N > 1; new verify seed `Seed::TakenCopies` and scenario `resources/detail-taken-copies`.
- `architecture.md` ownership line updated.
- Tests: library-backend `differing_copies` (`a_copy_differing_only_by_invocation_keys_is_updated_after_an_edit`,
  `a_copy_with_body_edits_is_listed_as_taken_and_left_alone`, `using_kitlings_version_keeps_the_copy_as_a_version_and_updates_it`,
  `using_kitlings_version_moves_a_copy_beside_the_plugin_into_it`, `keeping_theirs_stops_listing_the_copy`;
  the existing test's fixture now gives the Skill a description, which P2's frontmatter rebuild
  needs), harnesses `invocation_keys::tests`, desktop-features presenter tests
  `taken_copies_are_one_line_each_naming_their_harnesses`, `taken_copy_choices_submit_their_own_mutations`.
- Left: existing Libraries keep the Library digest baseline for copies adopted before this
  (they show as taken until Use Kitling's version); `TakenInstructionFile` was not folded into
  `TakenCopy`; a taken copy with no tracked source whose plan replaces unverified files is
  refused by Use Kitling's version rather than saved.

**2026-11-26, P4/P5 agent.** Built **P4** and **P5 a–d**:
- P4: the Claude collector parses `input.skill`; a `Skill` tool call resolves by name (with or
  without a plugin prefix, unambiguous only, the same `named_skill` lookup the skill listings
  use) to `ActivityDetectionMethod::ClaudeSkillTool` (`claude-skill-tool-v1`). The meta
  `Base directory` record is keyed by its `sourceToolUseID` (uuid when absent), so a call and
  its record share one event key. `TranscriptFormat::observer_version()` (Claude Code 3, others
  2): an older checkpoint rematches the history, and storage `record_activity_batch` drops a
  source's events when its cursor's observer version rises (old Base-directory events were
  keyed by uuid and would double-count). An unavailable batch keeps the stored version. Cost:
  on the upgrade, Claude Code loads from transcripts Claude Code has since deleted are lost.
- P5a: `prepare_folder_alias_plan` decides applicability from `resource_metadata` and the
  metadata snapshot and reads the bundle only when it applies; both `prepare_install_plan`
  linked branches use `authoritative_metadata_snapshot` and the plan's own bundle via the new
  `TargetApplication::prepare_install_plan_with_delivery`. P5b: `refuse_plugin_target` reads
  `resource_metadata`. P5c: `TargetContext::bundle` holds the bytes `load_target_context`
  verified; `read_verified` only applies approvals (port docs and the engine fake updated).
  P5d: `verify_canonical_files` / `verify_resource_files_cached` resolve the root once
  (`confined_file_in`).
- Tests: harnesses `each_skill_tool_call_is_one_confirmed_load`,
  `a_skill_call_and_its_base_directory_record_are_one_load`,
  `a_skill_loaded_from_a_plugin_cache_counts_by_name`,
  `a_skill_call_naming_two_resources_counts_for_neither`,
  `older_claude_rules_read_the_history_again`; storage
  `a_newer_observer_version_replaces_the_sources_events`; library-backend
  `a_skill_loaded_through_a_claude_plugin_is_used`,
  `prepare_install_plan_reads_only_its_own_canonical_files`,
  `one_install_plan_verifies_at_most_one_bundle` (counts with the new
  `storage::test_support::take_verified_bundles`).
- Left: P5's M/L follow-ups (stat-cache skip of SHA-256 in `load_resource_files`, one
  `apply_harness_inventory` per step, no backend deep copy per plan, skipping in-sync targets by
  fingerprint) and the `cargo xtask perf run --scenario native-startup` check. Each plan still
  decodes every Resource's metadata for the metadata snapshot.

**2026-11-26, S1 agent (all of S1 but the one-dialog refactor).** Built:
- Replace over Kitling's own delivery: `native_copy_removal` now accepts an artifact whose
  receipts are all this Resource's and InSync (state Clean) and retires them with the copy;
  `RetiredCopy` keeps those receipts and `put_back_retired_copies` (now a backend method)
  republishes them with the files. `copy_changed` carries `engine::install_preview::CopyChange`
  (`Edited` for EditedIn/Linked/changed while moving, `Managed` for OutOfReach); the app names
  the skill from the preview's replaceable members (`Submitted::names`) and says "Claude Code
  manages its copy of X, so it can't move" for Managed. P1's managed-folder block is kept.
- Counts: `QueueSummary` holds `moved: Vec<QueueMoved { plugin, whole }>` and `kept`
  ("Moved 13 of 19 (3 in part) · 2 kept yours · 4 couldn't move"); `PluginQueue::retrying`
  carries the earlier queue's moved/kept and total; the uninstall prompt's detail says how many
  moved only in part and stay in Claude Code; Show details (Setup row and summary sheet) lists
  each plugin that came over ("x: Moved" / "x: Moved in part").
- Unlisted plugin: a marketplace read without the plugin now says "Its marketplace no longer
  lists it" (`unread_plugin_line`).
- Ready step: `LibraryReadModel::resource_count` counts what the Library lists (global
  instructions excluded); a warning line names plugins that couldn't move (`ready_move_line`).
- Plugin name: Continue is disabled while the name is refused (`footer_primary`); the "Appears
  as" row stays with an empty preview (`plugin_preview_row`).
- Missing repository: git's "unable to get password from user" is `RepositoryNotFound`, said
  everywhere (Setup included) as "Repository not found or private".
- Tests: library-backend `a_replace_retires_a_copy_kitling_also_delivered`,
  `a_replace_that_does_not_install_puts_a_delivered_copy_and_its_receipt_back`; storage
  `the_ready_line_counts_what_the_library_lists`; runtime
  `a_refused_password_prompt_is_a_missing_or_private_repository`; desktop-features
  `counts_say_kept_and_partial_moves`, `a_retry_keeps_earlier_successes_in_its_summary`,
  `the_removal_prompt_explains_partial_moves`,
  `a_plugin_its_marketplace_dropped_says_it_is_no_longer_listed`,
  `the_ready_step_says_plugins_that_couldnt_move`, `an_invalid_plugin_name_disables_continue`,
  `the_preview_row_keeps_its_place`; existing summary/copy-changed tests updated.
- Left: the one-dialog refactor; the fallback that installs an unlisted plugin from
  `~/.claude/plugins/cache/<marketplace>/<plugin>` (needs the installed folder carried from
  `PluginInventory` through `InstalledPlugin`/`PluginOffer` and a one-click install of a local
  plugin folder, which does not exist yet).

**2026-11-26, S1 one-dialog agent.** Built **S1 "One dialog for a multi-plugin move"**
(decision 5):
- `PluginQueue` (`harness_plugins_controller.rs`) now runs Read all → Review once → Install:
  `QueueStep::{Waiting, Reading, Reviewing, Installing}` each hold a `QueueTurn` (cancel flag;
  only the step the queue waits on moves it). Items are `QueuePlugin::Offered` (marketplace read
  first) or `Listed` (Setup's already-read marketplace); `QueueReport::{Summary, Setup}` says how
  it ended. Reads go through the new `read_plugin` (split out of `install_plugin`, which keeps
  Discover/team installs as they were); read failures go straight to the summary. After the
  review each plugin installs with `install_with_choices`; a stale answer fails into the summary
  (the existing conflict path), nothing is asked twice. A queue started while another runs waits
  (`later_plugin_queues`) instead of ending it. Setup's `install_setup_plugins` builds
  `PluginQueue::setup` (the old `install_next_setup_plugin` is gone). The plugin move row on
  Settings › Harnesses showed "Reading 19 plugins…" / "Moving 12 plugins…" while it ran
  (`HarnessPlugins::progress`; the move flow was removed on 2026-12-02, see below).
- One sheet: `review_installs` builds `BatchQuestions` (presenters) from every `ReadInstall`;
  `install_read` (single installs everywhere) goes through it with one section and renders as
  before. `BatchInstallQuestionsView` (replaces `InstallQuestionsView`): per-plugin sections
  under a level-3 heading with subtitle, Tool access and names, Keep all mine / Replace all when
  a plugin asks about 2+ replaceable names; names brought by 2+ plugins of the batch (same kind
  and name) are asked once ("From a" / "From b", plus Keep yours when the Library has it; the
  others leave the member out via `ReadInstall::leaving_out` → `MemberChoice::Skip`); plugins
  that ask nothing are one collapsed line with Show all. Footer (Cancel/Add) stays pinned.
  Undo replace aggregates across the batch through the existing summary.
- Picker copy says the review happens once.
- Tests: `a_queue_asks_every_plugins_questions_in_one_sheet`,
  `a_clash_between_two_plugins_in_a_batch_is_asked_once`,
  `cancel_in_the_batch_sheet_installs_nothing`, `the_sample_move_opens_one_review`,
  `install_questions_view::a_batch_heads_each_plugin_and_collapses_the_quiet_ones`; existing
  queue tests moved to the new queue (`queue_with` reads previews in). They are written against
  the new queue API, so they did not compile before rather than fail. Verify: new seed
  `Seed::MoveBatchedReview` (sample plugins, no git) and scenario `setup/move-batched-review`.
- Verified: `cargo xtask verify --skip-gates --scenario 'setup/*'` (new scenario passes in all
  four frames, no baseline yet; `setup/plugin-name-invalid` shows a baseline regression from
  the earlier S1 agent's "Appears as" row change, not this one) and `'resources/*'` (328 pass).
- Left: a plugin whose only member went to another plugin of the batch ends as "kept yours"
  in the counts; a left-out member's permissions still show in its plugin's Tool access; the
  collapsed "N more plugins ask nothing" line sits below the fold in the verify shot (covered by
  `the_sample_move_opens_one_review`, since verify has no scroll act).

**2026-11-26, N1/N2/E2 agent.** Built **N1** (part), **N2**, **E2**, and a clippy clean-up:
- **N1**: `sparse_notification` (`menu_bar.rs`) fires only on a rise after launch; the first
  status sets the baseline, and the registration's empty placeholder no longer counts as one
  (it used to make every launch with attention "rise"). Copy comes from the read model: "N
  Library item(s) need a fix" / "N interrupted change(s) need review" (`attention_copy`,
  recoveries from `recovery_operations`). A status notification raised while Setup shows is
  held (`HeldNotice::Status`, `editor_lifecycle::announce_unless_setup`) and shown when Setup
  ends. `MenuBarHost::show_in_window` dispatches through the shell's focus handle, deferred
  (`editor_lifecycle::dispatch_to_shell`), so Open (and links) reach `kitling-root`; the old
  path failed the new test. Toasts were already `Role::Alert` (gpui-base `Toast`). Tests:
  `notifications_tests.rs` now mounts the real shell (`an_undeliverable_status_notification_
  shows_a_toast_whose_open_shows_resources`, `a_status_notification_waits_while_setup_shows`),
  `the_first_status_after_launch_raises_nothing`, `the_attention_notification_says_what_needs_
  a_fix_and_how_many`. Left: the read model has only counts, so the copy can't name the items
  and Open shows Resources rather than the affected items (needs an attention breakdown in
  `LibraryStatusReadModel` and a Resources attention filter); no verify scenario
  `attention-toast-opens-the-problem` (the rise needs a live status delivery after mount).
- **N2**: launch never creates a guest (`restore_credential` → `RestoredSession::NoAccount`;
  `create_anonymous_session` removed). The runtime loads the credential separately
  (`load_credential`) and races it with `KEYCHAIN_WAIT` (5 s); past it Settings → Account shows
  "Waiting for Keychain…" with Continue without account and Try again
  (`AccountRuntime::continue_without_account` / `retry_restore`). A guest whose rotated token
  can't be stored keeps its session and raises no `auth_error`. Tests: `startup_without_a_
  credential_stays_local_and_creates_no_guest` (replaces `startup_anonymous_session_is_
  persisted_for_reuse`), `launch_without_a_stored_credential_stays_local_and_creates_no_guest`,
  `a_slow_keychain_read_can_be_left_for_a_local_session`, `a_slow_keychain_read_can_be_tried_
  again`, `a_guest_credential_failure_never_asks_for_attention`, `a_keychain_wait_offers_to_
  continue_without_account`. `AccountClient::sign_in_anonymous` is now unused in production,
  kept for a feature that needs an account.
- **E2**: real keystrokes then Escape already asked in tests; text the edit was not told about
  (an input set without a change event) did not. `cancel_resource_editing` now re-reads all
  three fields into the edit before deciding. Test: `escape_while_editing_cancels_typing_in_
  description_and_body` (fails before at the unrecorded-text step).
- `persist_source_statuses` split (`apply_source_membership_changes`); library-backend's test
  clippy errors fixed. `cargo clippy -p library-backend --no-deps` passes; without `--no-deps`
  it stops on `domain/src/library/skill_frontmatter.rs` (another session's file).

Test-setup artifacts, not product bugs (do not fix): the first run's writes into
`~/.omp/agent` (the test shell's `PI_CODING_AGENT_DIR` leaked through `open`); "the claude
command could not be found" in Setup and Agent access (the sandbox `HOME` has no
`~/.local/bin`); the Keychain "not found" dialog itself (the sandbox has no login keychain);
zero usage *path* matches (copied transcripts name the real home); the socket path being too
long (only with the long sandbox `HOME`). Their product angles are kept below where real.

**2026-11-26, D3/D4/E1 agent.** Built **D3** and **E1**; **D4** in part.
- **D3**: `engine::target_application::served_through_a_reader` (a user Skill Target steps aside
  while another active, eligible Target whose folder its harness reads delivers it; Cursor never
  steps aside). Runtime reconciliation filters on it and removes Kitling's InSync copy at such a
  Target via `PrepareResourceDeletion` → `receipt_removal` → `RemoveAvailability` (after the
  delivery loop). `harnesses::inventory::skill_folder_readers`; turning a harness on/off also
  reconciles the active readers of its folder (`reconciliation_request::readers_to_recheck`).
  Tests: engine `a_reader_of_codex_folder_steps_aside_for_a_skill_codex_delivers`,
  `cursor_alone_keeps_its_own_copy`, `turning_codex_off_delivers_pis_own_copy_again`; runtime
  `turning_codex_on_or_off_rechecks_the_readers_of_its_folder`. Not written: an end-to-end
  runtime test of the redundant-copy removal.
- **E1**: `resolve_root` returns `ResolvedRoot { path, from_env }`; `HarnessEnvironment::
  configuration_root_variable`, `spelled_from_home`; `DeviceHarnessState.folder`/
  `folder_from_env`; Settings → Harnesses shows a muted folder line per detected harness
  (`~/.codex (default)` / `… (from CODEX_HOME)`). At open, `HarnessHost::
  hold_changed_target_roots` compares stored user Targets' `root_path` with the current ones
  (`changed_user_target_roots`), holds those harnesses (`HarnessConfiguration::hold_delivery`;
  reconciliation uses `delivery_harnesses`) and publishes `HarnessAvailability::root_changes`;
  Settings → Harnesses shows a warning per change with Use new folder
  (`SupervisorHandle::use_new_harness_folder`, releases and reconciles) / Keep previous (hold
  stays this session). `agent_connections::settings_path` derives from the harness
  environment. Tests: `resolve_root_reports_the_variable_it_used`,
  `a_changed_target_root_raises_a_notice_before_delivery`,
  `a_harness_folder_line_names_where_it_came_from`, `settings_paths_follow_the_harness_environment`.
  Left: the notice shows only in Settings → Harnesses (no main-window banner); no verify
  scenario/screenshot was rendered.
- **D4 (part)**: shared delivery prefers the source whose folder equals the slug
  (`inferred_shared_delivery`). Backend `numbered_copies.rs` (detection: live `<slug>-<n>`
  source, frontmatter name = slug, digest = current or recoverable bundle, slug folder live;
  removal via `native_copy_removal`; decision recorded in `workspace_meta`
  `numbered_copies_reviewed`), engine commands `ReadNumberedCopies` / `ResolveNumberedCopies`,
  `NumberedCopy` read model; compiles. Left: the acceptance tests
  `a_fresh_library_offers_to_remove_identical_numbered_copies` /
  `a_numbered_copy_with_other_content_is_not_offered` (not written; a fixture must first show
  how adoption groups `impact`/`impact-2` into one Resource), runtime/supervisor wrappers, the
  'Copies Kitling made by mistake' sheet and its
  `settings/*` scenario.

**2026-11-26, Phase 2 leftovers agent (D4, E1, N1).** Finished **D4** and **E1**; **N1** copy.
- **D4**: adoption groups byte-equal `impact`/`impact-2`/`impact-3` into one Skill (several
  harnesses that read `~/.codex/skills` each add a source per folder). Detection now reads the
  copy's bytes on disk (`harnesses::marketplace_publish::folder_digest`) and offers it only
  when they equal the Skill's current bundle: a hand-edited `impact-2` is grouped too, with its
  bytes kept as a recoverable revision, so the earlier "current or recoverable" rule offered it.
  A folder several harnesses read is listed once; only Skills with a numbered source folder
  have their `SKILL.md` read; the list is sorted. Supervisor `read_numbered_copies` /
  `resolve_numbered_copies` (`supervisor/numbered_copies.rs`, through `execute_direct`). Shell
  `shell/numbered_copies.rs`: read once per Library on its first status or when Setup ends
  (never during Setup; an answer arriving during Setup is held as `HeldNotice::NumberedCopies`),
  sheet "Copies Kitling made by mistake" (`Sheet::NumberedCopies`) listing "impact —
  ~/.codex/skills/impact-2" with Keep / "Remove N extra copies"; Escape decides nothing (asked
  again next launch). Tests: `a_fresh_library_offers_to_remove_identical_numbered_copies`
  (also removes them and is not offered again), `a_numbered_copy_with_other_content_is_not_
  offered`, `the_remove_button_counts_the_copies`. Seed `NumberedCopies` and scenario
  `resources/numbered-copies` (4 frames pass, no baseline yet; shots read).
- **E1**: a harness folder change also shows in the main window: `announce_root_changes`
  (`shell/change_notices.rs`) raises one warning per change (title/message from
  `root_change_notice`), not over Setup (told when Setup ends), keyed by harness, with Choose
  folder opening Settings → Harnesses, where the change's question sits at the top of the page.
  `settings_paths_follow_the_harness_environment` runs and passes. Fixed the `harnesses`
  configuration tests that the new `DeviceHarnessState` fields broke.
- **N1 (copy)**: `LibraryStatusReadModel::attention_names` (first `MAX_ATTENTION_NAMES` = 2 by
  name) and `attention_resource_count` (each Resource once), from
  `authority_metadata::attention_resources`. The toast says "pdf needs a fix", "pdf and xlsx
  need a fix", "pdf, xlsx and 3 more need a fix", falling back to the count. Tests:
  `the_status_names_the_first_resources_that_need_a_fix`, `the_attention_notification_names_
  the_first_items` (failed before).
- Left: N1's Resources "Needs attention" filter that Open applies (an engine
  `ResourcePageRequest` field, the storage page SQL, the query key, a Filters entry and Open's
  wiring); no shell test or verify scenario for the E1 window notice (`HarnessAvailability`'s
  root changes can only be set by a registered Library whose stored Target roots differ);
  clippy errors in files of earlier slices (`engine/src/delivery/target_application.rs`
  doc backticks, `desktop-features` `harness_plugins_controller.rs`, `one_click_install.rs`,
  `setup_sources_controller.rs`, `resource_detail_facts.rs`) and their rustfmt diffs.

**2026-11-26, Phase 3 agent (performance and noise).** Built:
- **Scan storm**: `dirty_harnesses` matches each reported path against
  `discovery_watch_roots_for_harnesses` with `starts_with` (lexical or canonical); a path under
  no root still falls back to a full scan. Two tests now pass `~/.cursor/skills`. Test
  `source_inventory_localizes_layout_root_changes`. The source watcher
  (`watch_invalidation.rs`) now passes create/remove/rename paths as hints, not only content
  edits.
- **Own harness writes**: `library_backend::own_writes::OwnHarnessWrites`, shared by backend
  lanes and `LibraryScheduler::own_harness_writes()`. Install/linked-group/remove/delete
  mutations record their receipts' artifact roots and plan source paths (before and after) with
  a post-write fingerprint; `drop_own_write_echo` drops a source part whose changed paths all
  lie in such a root, still unchanged, within 2 s. Tests `an_own_harness_write_echo_drops_the_
  source_part`, `own_writes` unit tests.
- **Coalescing**: `ActivityDebounce<R>` is generic (`DebouncedRequest`; sources 2 s quiet,
  30 s max). The scheduler tracks a running reconciliation (`harness_reconciliation_busy`,
  `settle_harness_reconciliation` after publication); the watch loop holds source refreshes
  meanwhile and releases one trailing observation. Test `source_changes_during_a_
  reconciliation_release_one_trailing_observation`.
- **Log noise**: scan-time link/unreadable lines are debug; `SourceInventory` warns once per
  new (harness, kind, path) with the path ("skipped an entry", "incomplete" only for incomplete
  observations), else debug (test `two_scans_of_a_broken_link_log_one_warning`); `setup.rs`
  uses `is_incomplete_observation`; the file layer keeps only the current span unless
  `RUST_LOG`/debug; one info line per reconciliation pass ("N delivered, M left alone, K
  failed", `ReconciliationTally`), per-target lines at debug (test `a_reconciliation_pass_is_
  summarised_once_when_it_ends`); `RepeatLimit` file-layer filter, 10/min per callsite+fields,
  then "suppressed N similar records" when the next one arrives after the window (test
  `a_repeating_record_is_written_at_most_the_limit_and_then_summarised`).
- **Measurement**: `resident_memory` ledger event (`resident_bytes`, from `ps`, off-thread after
  `after_content_frame`), kept by xtask's `AppMilestone`; milestones `window_renderer_ready`,
  `window_ordered_front`, `window_display_link_started` via a new vendored-gpui hook
  (`set_window_creation_observer`; patch and PATCHED.md updated).
- Left: the memory and window-creation measurements themselves (need a release bundle and
  `cargo xtask perf`); no verify run (no UI change).

**2026-11-26, Phase 4a agent (A1, A2, A6; partial).** Built:
- **A1**: the AccessKit adapter attaches to `GPUIView` (`SubclassingAdapter::new(native_view)`)
  instead of the content view. The no-node focus log prints the element path (Focusable
  records carry a `GlobalElementId`; `A11y::set_focus` returns whether a node took it).
  `ToastStack` is a `Role::Region` named "Notifications"; `sheet-host` is a `Role::Dialog`.
  No unit test for the adapter: `accesskit_macos` asserts the main thread and libtest never runs
  there; A7's native walk must cover it.
- **A2**: `accesskit_macos` 0.26.3 vendored at `patches/accesskit_macos/accesskit_macos`
  (`[patch.crates-io]`): `Heading` → `AXHeading`; Alert/Status nodes with no value announce
  their label (`live_region_text`). Tests `a_heading_is_an_ax_heading`,
  `an_added_labelled_alert_queues_an_announcement`, `a_labelled_node_outside_a_live_region_is_not_announced`.
  gpui-pre: `aria_live`, `gpui::Live`, Alert defaults to Assertive (test
  `an_alert_is_an_assertive_live_region_and_others_opt_in`). desktop-ui status lines are Polite
  live; `badge` is a `Role::Label`; new `icon_badge`.
- **A6**: "Added"/"Copied" with a check icon; dropdown menus named from their trigger
  (`PopupMenu::accessibility_label`, test `a_dropdown_menu_is_named_after_its_trigger`);
  install-question groups no longer repeat their heading; "New resource" dialog title is plain
  text (DialogTitle supplies the heading); `resource_list_label` ("Library, 1 item"). Setup's
  first harness: `Checkbox::track_focus` and a deferred focus on arrival are in, but test
  `the_tools_step_focuses_the_first_harness` **still fails** (focus does not land on the
  checkbox; cause not found, possibly the shell refocusing the route after the defer).
- Left: README/PATCHED.md for `patches/accesskit_macos`, and the gpui-pre / gpui-component
  PATCHED.md entries and `.patch` regeneration for this slice's changes; the Discover "added"
  verify scenario (no seed has a Library following a pick's repository); verify runs for
  discover/* and setup/*.

**2026-11-26, Phase 4b agent (A1/A2/A6 gaps, A5).** Built:
- **A6 Setup focus**: `the_tools_step_focuses_the_first_harness` passes. The deferred focus was
  right; the test never let detection land (it skipped `configure_harnesses`, so the step showed
  "Looking for your AI harnesses" with no checkbox). Install-question section headings register
  with `test_support` (the heading lost its group's name in A6, so verify could no longer see
  "More than one plugin brings this name").
- **Docs**: `patches/accesskit_macos/README.md`, `PATCHED.md` and `0001-voiceover-fixes.patch`;
  gpui-pre and gpui-component `PATCHED.md` entries and both `.patch` files regenerated from the
  pristine crates (each re-applies to an identical tree; Phase 3's window-creation hook is in the
  gpui-pre patch). Vendored tests run: accesskit_macos 3/3, gpui-base/gpui-component toast,
  sheet, table, dropdown and checkbox tests pass. Resources verify scenarios that expected the
  "Not installed in any AI harness" badge as a Status now expect a Label; gpui-verify had no such
  rule.
- **A6 Discover added**: seed `PicksFollowed` (the fixture Library installs the pick Release
  notes through `install_from_upstream`, picks catalog on) and scenario `discover/added`
  (Label "Added", no "Install Release notes", "Install Meeting notes" kept).
- **A5**: `TableHead`/`TableCell::accessibility_label` in gpui-base and gpui-component (test
  `head_and_cell_project_their_label`). Usage's trim table names every header (Name, Type, the
  detail column, Every session, Tokens each use, Actions) and the Type, detail, Every session and
  Each use cells (`TrimRow::detail_label`, `listing_label`, `each_use_label`); the name cell's
  group is the name and its note only. `usage/unavailable-rows` and `usage/row-menu` query the
  shorter group, a cell and a column header.
- Verify: discover/* 48 pass (new `discover/added` has no baseline yet); setup/* pass
  (`move-batched-review` has no baseline; `plugin-name-invalid` differs from its baseline by the
  earlier Setup copy slice); usage/* 40 pass, `usage/sessions` and `usage/delete-bulk` differ
  from their baselines in the rows listed (Phase 1's usage matching, `crates/harnesses/src/usage.rs`),
  not in this slice's labels. Baselines are not updated.
- Left: A4, A7.

**2026-11-26, Phase 4c agent (A4, A7; verify fixes partly left).** Built:
- **A4**: `desktop_ui::primitives::status::text_line(id, text)` (id, `Role::Label`, named by its
  text, registered with `test_support`); `muted_line(id, text, cx)` is a styled `text_line` (a line
  that is itself a status or alert overrides the role). Every `muted_line` caller passes an id;
  wrappers that only named their text fold into the line. Roles added on Setup `source_line`
  (ListItem), Setup/Library "Couldn't move" lines, install-question `muted()`, the description
  summary, Contexts Notes/Files empty states, Evals details/footer/started-by, version-history
  lines, request title/asks/note, crumbs, project path/lead, usage change, instruction length,
  Setup detail/saved note/plugin preview/try-it card, source folders. gpui-pre: a `Div` with an
  id and a label but no role panics under `test-support`, warns once in debug (`div.rs`
  `report_label_without_role`). Tests `text_and_muted_lines_are_named_labels`,
  `a_labelled_element_with_no_role_fails_a_test_build` (desktop-ui). Earlier slices' stale unit
  tests fixed (install-question headings, not-installed badge is a Label); the Resources
  "Not installed in any AI harness" line is a Label; `every-harness-folders` expects
  "Show 4 folders" (Decision 1's fewer copies).
- **A7**: `ax::tree_rule_failures(.., window_focused)` adds: tree focus not the root while the
  window has a focused handle; cells/column/row headers named or holding a name; alerts live;
  `labelled_without_role`/`unroled_label_failures`. `gpui-verify/src/ax_native.rs` (macOS) checks
  `Window::native_a11y_snapshot` (new gpui-pre hook; macOS walks `NSAccessibility` on `GPUIView`,
  answering as the key window): focus not the window and named as the tree focus, `AX` roles,
  named menus; wired in the pixel runner. `ax::activate` wakes the platform adapter. 9 new
  gpui-verify tests. gpui-pre PATCHED.md and patch regenerated. gpui-verify README updated.
- Tests: gpui-verify 65 pass; desktop-ui 24 pass; desktop-features 1100 pass (before the last
  two small edits).
- Left (last full verify: 628 pass, 98 fail): (1) `native rule: the focused element is not the
  window` fires on dialogs: accesskit_macos maps `Dialog` to `AXWindow` (subrole `AXDialog`), so
  add `subrole` to `NativeA11yElement` and treat only a non-dialog `AXWindow` as the window (most
  of the 98: evals sheets, share, marketplace-replace, move-summary, numbered-copies, add-eval,
  setup/move-batched-review). (2) `prompts/escape-draft` and `settings/clear-history`: tree focus
  falls to the root when a confirmation opens (`resource_editor/controller.rs:80` "Discard unsaved
  changes?", `settings_controller.rs:39` Clear history prompt): focus stays on hidden or removed
  content; move focus into the dialog. (3) Re-run `cargo xtask verify --skip-gates --scenario '*'`
  after both, and read changed shots; 20 baselines regressed (not yet inspected).

**2026-11-26, Phase 4d agent (verify green after A7).** Built:
- **Native rule on dialogs**: `NativeA11yElement::subrole` (gpui-pre; macOS reads
  `accessibilitySubrole`); `ax_native` treats only an `AXWindow` without subrole `AXDialog` as
  the window. Test `a_focused_dialog_is_not_the_window` (failed before). gpui-pre PATCHED.md and
  `0001-sidebar-background.patch` regenerated from the pristine 0.3.6 crates (re-applies to an
  identical tree); gpui-verify README.
- **Confirmation focus**: the shared prompt builder (`shell/prompt.rs`) tracked focus on the
  role-less `prompt-layer`, so every `window.prompt` (Discard unsaved changes, Clear history and
  the rest) left tree focus on the root. Focus now sits on the `AlertDialog` itself; the layer
  keeps the Enter/Escape handler. Test `an_open_confirmation_holds_accessibility_focus` (failed
  before: focus on the Window node).
- gpui-verify clippy: `tree_rule_failures` split (`misplaced_focus`), `activate` doc paragraph.
- **Usage**: `usage/sessions` and `usage/delete-bulk` differ from their baselines because P4 now
  counts the seed's `Skill` calls (`kitling:code-review` in two sessions, `kitling:sql-review` in
  one); the baselines predate P4, when nothing in the seed counted as a use. The fixture Library
  holds no activity events or observer cursors, so the observer-version wipe removes nothing
  there. `usage/sessions` now expects the cells "Used 2 times" and "Used once". The P4 upgrade
  cost (loads from transcripts Claude Code has since deleted are dropped once) stays: events do
  not record their transcript, so keeping only those needs a stored transcript path.
- Verify `--skip-gates --scenario '*'`: 726 frames pass. Baselines: 690 match, 16 missing (new
  scenarios `resources/detail-taken-copies` and `discover/added`, shots read here, no fault;
  `resources/numbered-copies` and `setup/move-batched-review`, read by their slices), 20
  regressed, all intended: `usage/sessions` and `usage/delete-bulk` (P4, above);
  `settings/move-summary` (the Claude Code row, under the sheet, is one line taller: E1's folder
  line, [INFERENCE] since the sheet covers it; and the baseline's Try again was drawn hovered,
  under the pointer the picker's Add left, which S1's picker copy moved);
  `settings/move-summary-undo` (S1's "deslop: Moved" detail line);
  `setup/plugin-name-invalid` (S1: Continue disabled, "Appears as" row kept). Baselines not
  updated.
- Tests: gpui-verify 66 pass; desktop-features 1101 pass. Left: `cargo clippy -p
  desktop-features` still fails on earlier slices' files (`one_click_install.rs`,
  `setup_sources_controller.rs`, `resource_detail_facts.rs`, `setup_sources_view.rs`,
  `setup_view.rs`, `usage_render.rs`, `harness_plugins_controller.rs`).

**2026-11-26, Phase 5a agent (Library and editor).** Built:
- Search relevance: a query in Name order ranks the exact name, then name prefixes, then
  `bm25` (weights from `text_relevance`), and skips the name-cursor seek
  (`resource_index.rs` `page_ctes`). Test `search_lists_exact_and_prefix_name_matches_first`.
- Created item revealed: `ResourceRoute::reconcile_selection` opens details and calls the new
  `ResourceCollectionView::reveal` once the awaited Resource is listed. Test
  `a_created_resource_is_selected_shown_and_in_view` (failed before). Scenario
  `resources/create-reveals` NOT added.
- Default sort Name; `resources/sort-menu` rewritten, `sort-name` replaced by `sort-recent`.
- Description cap 640 → 960 pt; the usage meter shows "N uses" (none at 0;
  `resource_usage_caption`, test `the_usage_meter_carries_a_short_count`).
- Window frame: `runtime::preferences::WindowFrame` (file `window-frame`), `PreferenceStore`
  load/save, `preference_writer::{window_frame, save_window_frame}`; restored when the title
  strip's middle is on a current display; saved 500 ms after a move/resize, on close and on
  quit. Tests `window_state_round_trips_and_rejects_garbage`,
  `a_saved_offscreen_frame_falls_back_to_centered`, `a_saved_frame_on_a_current_display_is_restored`.
- Menus: status item "Open Kitling" first (`STATUS_MENU`); Help → Check for Updates (toast says
  "Help → Check for Updates"); View "All Resources"; Save/Cancel global no-ops removed, root
  handlers registered only with an editor (`editor_commands`). Tests
  `the_status_menu_opens_kitling_first`, `save_is_unavailable_without_an_editor`, menu items.
- Version history: "Restored the version added from outside Kitling on …" for an adopted source.
- fmt clean; clippy clean for every listed crate except desktop-features.
- Left: duplicate-title hint (optional) not done; scenario `resources/create-reveals` not added
  and `cargo xtask verify --scenario 'resources/*'` not run (shots unread; default sort Name
  changes many Library shots); clippy desktop-features still fails: `too_many_lines` in
  `setup_sources_view.rs:782`, `setup_view.rs:486` (also needless `&mut`), `usage_render.rs:562`,
  and a `const fn` in `install_questions_view.rs:93`.

**2026-11-26, Phase 5b agent (Library leftovers, Discover, Usage, Setup copy).** Built:
- Scenario `resources/create-reveals` (regular width; compact, the details take the list's
  place): New resource → name and description → Create skill; the row is selected and its
  details open.
- Clippy desktop-features clean by extraction: `SetupSourcesView::move_failures`,
  `SetupView::render_tool_cards` (`render_tools` takes `&Window`), `UsageView::trim_detail_cell`;
  `install_questions_view` `level` is `const`.
- Discover: Show more reads "Show 12 more · 28 left" (`show_more_page_label`); `MAX_CARDS` 12
  (four rows of three, whole rows at two or one). `UpstreamMemberStatus.description` (from the
  member Resource; `resource_summary_for_upstream` now returns the Resource), shown on and
  searched in member results. A plugin missing parts says "Skills only · no hooks or MCP
  servers" on its card; its page (and the search detail) adds the reason as a muted line
  (`fit_reason`). `discover-body` is a `Role::ScrollView`, so a Show more cut by the window's
  bottom passes the viewport rule. Tests `show_more_says_how_many_are_left`,
  `a_source_member_result_shows_its_description`, `fit_says_only_what_is_known` (updated); page
  tests count from `MAX_CARDS`.
- Usage: `TrimGroup.show_all` ("Show all 19", or "Show 200 of 234" when the engine capped the
  list; `show_all_label(shown, total)`); "Showing … of …" is a `Role::Status`. Too early to tell
  lists its reasons (`TrimGroup.reasons`, one line each, bulleted when several) instead of a
  sentence. Tests `show_all_names_every_row_it_can_show`, updated
  `rows_without_a_verdict_say_how_much_evidence_they_have`; scenario `usage/too-early-reasons`.
- Setup notes ("Change any time in Settings → …") are one muted line.
- Verify (`resources/*`, `discover/*`, `usage/*`, `setup/*`): all rules pass. Baseline
  differences, all intended: default sort Name, relevance order, 960 pt description cap
  (Phase 5a); Discover search shows 12 cards and the new Show more label; Usage sessions and
  delete-bulk count the seed's uses (Phase 4: a Used group, fewer suggested); Setup notes muted;
  `setup/plugin-name-invalid` shows the empty "Appears as" preview and disabled Continue (earlier
  slice). Baselines not updated.
- Left: the optional duplicate-title hint (`duplicate_leading_title`, "Title appears twice ·
  Remove one") not built: Remove one needs a save through the edit controller.

**2026-11-26, Phase 5c agent (Routes: Contexts, Prompts, Evals, Settings).** Built:
- Contexts: New note → Save focuses the new note's editor (test `a_new_note_takes_the_keyboard`);
  size badges read "18 tokens" (`token_count_short` removed); the load chip reads "In Claude
  Code: /mcp__kitling__ctx-…", tooltip "Copy the Claude Code command"; "⋯" → "Copy for other AI
  harnesses" copies `load_words` ("Load my Kitling context ‘…’").
- Prompts: a saved prompt shows "In Claude Code: /mcp__kitling__<slug>" and "In other AI
  harnesses: Use my Kitling prompt ‘<name>’"; with no MCP client connected
  (`AgentFacts::any_connected`, re-read on each visit) a link opens Settings → Agent access
  (`PromptViewEvent::OpenAgentAccess`). Empty state says "the AI harnesses connected to
  Kitling". Test `a_saved_prompt_says_how_to_use_it`.
- Evals: `EvalSkill.from_source` (storage: an upstream member) and `EvalSkillCard.from_source`;
  `LoadedHead.suite_error` split from the facts (`eval_runner::arm::revision_arm_and_suite`), so
  Quality/Security stay when only the suite fails; a sourced skill's unreadable eval is "Not a
  Kitling eval", neutral, not Needs you, no callout. Suite errors name the case ("The case “x”
  under evals/ isn't in a form Kitling reads."); raw text only under Details (`Role::Note`).
  Checks disabled while the suite can't be read (`Checks.enabled`). Tests
  `an_unreadable_eval_from_a_source_is_not_needs_you` (engine), `an_unreadable_eval_disables_its_checks`.
- Settings: Agent access has Connect (shared `agent_facts::connect_client`, Setup uses it too),
  test `settings_offers_connect_while_not_connected`. Sources rows: up-to-date rows are the name
  alone (no ✓ / "Up to date"), status in the accessible name (`settings_row_text`, test
  `an_up_to_date_row_shows_only_its_name`), one page line "Checked … ago". Harnesses rows show
  "N broken links in <folder>" + Show in Finder from the last scan's `BrokenSymlink` diagnostics
  (`LibrarySessionController::broken_link_folders`, `presenters::broken_link_lines`, test
  `broken_links_are_counted_under_their_harness`).
- Left (not started): About's CLI-socket state (`AgentServer::Failed`), the `$TMPDIR` socket
  fallback in `runtime::ipc::default_socket_path` and its test, the release-feed 404 copy; Setup
  plugin-name dimmed preview; the duplicate-title hint; an `evals/unreadable-eval` scenario (the
  fixture has no file-based evals; needs a seed writing a bad `evals/` file); `cargo xtask verify`
  for contexts/prompts/evals/settings/setup not run and shots unread; clippy not run.

**2026-11-26, Phase 5d agent (Phase 5 leftovers).** Built:
- About: the CLI socket row shows Running / Starting… / Not running with the reason
  (`AgentServer::Failed(String)`, retried on the next registration; `ApplicationSupervisor::
  cli_socket_status` → `CliSocketStatus`; `agents_settings::socket_state_label`, test
  `the_socket_state_says_whether_it_runs_and_why_not`). `runtime::ipc::default_socket_path`
  falls back to `$TMPDIR/kitling-<FNV-1a of support dir>.sock` when `<support>/run/kitling.sock`
  is ≥104 bytes (`socket_path_for`, test `a_too_long_support_path_falls_back_to_a_short_private_path`;
  module doc and `apps/cli/README.md` updated). Release feed 404: "Kitling’s release feed isn’t
  available yet. Check again after the first release.", in the calm neutral tone rather than
  the error one (`UpdateProblem::FeedNotPublished`; scenario
  `settings/about-release-feed-not-published`).
- Setup name step: an invalid name previews the last plain one (typed, else in use) dimmed, or
  "—" (`PluginPreview`, tests `the_preview_row_keeps_its_place`,
  `an_invalid_name_previews_the_last_plain_one`).
- "Title appears twice · Remove one" beside the Instructions label when a clean body opens with
  the same `# Title` twice (`resource_presenters::duplicate_leading_title`, test
  `duplicate_leading_title_removes_only_the_repeat`); Remove one is an ordinary inspector edit
  committed through `ResourceRoute::remove_duplicate_title` (test
  `removing_a_duplicated_title_saves_an_edit`).
- Evals: seed `UnreadableEvals` (sourced Release notes + own Standup notes with a non-JSON
  `evals/evals.json`); scenarios `evals/not-a-kitling-eval`, `evals/unreadable-own-eval`. They
  exposed a real a11y bug: a disabled gpui-base `Checkbox` wasn't `aria_disabled` (fixed in
  `patches/gpui-component/gpui-base/src/checkbox.rs` with a test, patch regenerated — it also
  picks up an earlier slice's `table.rs` drift — and PATCHED.md updated).
- Harnesses broken links: `broken_link_folders` read `SetupSession::scan()`, which is
  `test-support` only, so `cargo check -p desktop-features` failed; moved to
  `SetupSession::broken_link_folders` (test `broken_links_are_counted_by_folder`). Seed
  `BrokenLinks` + scenario `settings/harnesses-broken-links` pass end to end.
- Verify (`evals/*`, `settings/*`): all rules pass. Baseline differences: about (socket fallback
  path + status line, this slice), setup-again-sources (muted note, Phase 5b), sources-new-skills
  (-skipped) (Sources rows, Phase 5c), move-summary(-undo) (the Claude Code row behind the sheet
  is one line taller, an earlier slice's harness row change); new scenarios have no baselines.
- Left: verify for `contexts/*`, `prompts/*`, `setup/*` not run; clippy for the eight crates not
  run (out of request budget).

**2026-11-26, leftovers agent (N1 filter, S1 local fallback, P5 follow-ups).** Built:
- **N1 filter**: `ResourcePageRequest::needs_attention` (`with_needs_attention`, echoed on
  `ResourcePage`, part of `matches_request` and `ResourceCollectionKey`). Storage's page SQL adds
  `resource.id IN (NEEDING_ATTENTION)`, the one definition `authority_metadata` also uses for the
  attention names (a receipt not in sync; since 2026-11-27 no longer a missing source); part of the page-cache `FilterKey`
  (whose two operator bools became the operators, for clippy). Library route model/navigation
  state carry it; Filters menu has a checked "Needs attention" entry, the toolbar a chip with
  "Remove Needs attention filter"; Clear filters lifts it; empty-state copy treats it as a filter.
  New action `ShowResourcesNeedingAttention`: the `kitling-attention` notification's Open (and
  its toast) dispatches it; the shell shows Resources with kind/harness/search cleared and only
  the attention filter set. Tests: storage `the_needs_attention_page_lists_only_resources_needing_attention`,
  shell `open_on_the_attention_toast_lists_only_what_needs_attention`; engine identity test extended.
- **S1 local fallback**: `PluginSkill::folder` (the validated `installPath` folder of a one-folder
  install), `InstalledPlugin::claude_folder`, `PluginOffer::installed_copy`.
  `harnesses::folder_import::read_plugin_folder`, `runtime::sources::preview_installed_plugin`
  (snapshot of the cache copy pinned to the catalog's commit, recorded as `Marketplace { catalog,
  plugin, location: catalog root at that commit, definition: None }`, so checks ask the
  marketplace), supervisor `preview_installed_plugin`, `read_installed_plugin` in
  `one_click_install.rs`; the move queue uses it when the marketplace read lacks the plugin and a
  Claude Code copy is known (otherwise "Its marketplace no longer lists it" as before). Test:
  runtime `an_unlisted_plugin_moves_from_its_cache_copy`.
- **P5**: `TargetApplication` borrows the backend (`repository::TargetRepository`) instead of
  cloning it per plan (also preview and Replace's plain plan). `PrepareInstallPlan` /
  `TargetInstallPlanInput` carry `targets: Option<Arc<[HarnessTarget]>>`; reconciliation passes
  the detail's Targets, and refuse-plugin, folder-alias, target-context and linked branches use
  them (`plan_inventory`); every backend discovery goes through `apply_inventory` (counted by
  `test_hooks::take_target_discoveries`). Test: runtime `a_reconciliation_step_discovers_targets_once`.
- Left: the stat-cache skip of SHA-256 in `load_resource_files` for reads (not started: needs a
  read/write split of its ~15 callers and a connection at each read site); no verify scenario for
  the attention filter chip; the queue's local fallback has no desktop-level test (the runtime
  test covers read and install); `a_reconciliation_step_discovers_targets_once` was written after
  the change, not seen failing first. Clippy `-D warnings` is clean for engine, storage, harnesses,
  library-backend, runtime (fixed three earlier-slice lints in `evals.rs`, `ipc.rs`,
  `ipc/tests.rs`), desktop-app and protocol; desktop-features still fails only on earlier slices'
  `prompt_view.rs` (unused `self`, :450/:462), `agent_setup_view.rs` (long fn, redundant closure)
  and `harnesses_view.rs` (`render_harness_settings_row` too long).

**2026-11-26, semantic verify agent (scenario state leak).** `cargo test -p kitling verify` is
green again (`settings/harnesses-broken-links` and 11 `resources/*` scenarios failed there while
the pixel runner passed):
- Cause: outside the runner every seed wrote into `seed_home(library)`, the frame's Library copy's
  parent plus `seed-home`. The semantic executor's copy was a temporary folder straight in
  `$TMPDIR`, so that was one `$TMPDIR/seed-home` shared by every scenario, every parallel route
  test and every run, never removed, and not the home the app (the sandboxed supervisor) reads.
  `seed_project`'s full scan of every harness there adopted the `impact-2`/`impact-3` that
  `Seed::NumberedCopies` left, so project and delete scenarios opened on "Copies Kitling made by
  mistake"; numbered-copies listed absolute paths; the broken link sat where the app never looked.
- Fix: `gpui_verify::semantic::run_scenario` takes a `pristine::Pristine` and starts each frame as
  the runner does (home put back, its own Library copy under `frames/<frame>/library`; the name is
  `ScenarioId::frame_name`, shared with the runner). `verify_app_tests.rs` builds a `Bench` (home
  and fixture Library in one temporary folder) per test. Every seed writes into the supervisor's
  harness home (`confined_home`); `seed_home` is gone, with the shared-home clean-ups (old link,
  `.git`, Library file, marketplace folder, other frames' session). gpui-verify's `tempfile` is a
  dev-dependency now.
- Product bug the same scenario showed: Settings → Harnesses spelled broken-link folders from
  `$HOME` (`agents_settings::display_path`) but the harness's folder from the harness home, so
  with `KITLING_HARNESS_HOME` set the line vanished. It now uses `resource_presenters::
  display_home`/`home_shortened`, as the other panes do (seen failing first only through
  `settings_scenarios_meet_their_expectations`; no unit test).
- Tests: new `scenarios_never_see_each_others_home` (failed before on the `~` path);
  `cargo test -p kitling verify` 15 + 1 pass; `cargo test -p gpui-verify` 66; desktop-features
  `settings::` 56 and `presenters` 181 pass. Verify `--skip-gates`: `settings/*` 106 pass,
  baselines 80 match, 22 regressed (earlier slices: about's socket path and "Not running in this
  session", move-summary(-undo), sources-new-skills(-skipped), setup-again-sources), 4 missing
  (harnesses-broken-links); `resources/*` 334 pass, baselines 166 match, 154 regressed (the diffs
  opened show the toolbar's sort label, "Recently used · 30 days" → "Name", an earlier slice), 14
  missing (numbered-copies, detail-taken-copies, sort-recent, create-reveals).
- Left: `$TMPDIR/seed-home` (23 MB) from earlier runs is no longer written and can be deleted.

**2026-11-27, last-failures agent.** The workspace tests pass: `cargo nextest run --workspace
--locked --no-fail-fast` ran 3805 tests, 3805 passed and 5 were skipped.
- **P2**: an empty Description field no longer clears a description that the Skill's own
  frontmatter already declares (`domain::skill_frontmatter::frontmatter_description`, used by
  storage `description_or_declared`). `with_skill_identity` now keeps the body's exact bytes
  (`split_frontmatter_verbatim`), so no blank line is added. Tests: domain
  `rebuilding_keeps_the_body_where_it_was` and `the_declared_description_is_read_as_discovery_reads_it`,
  plus storage `a_skill_without_a_description_takes_its_frontmatters`. Runtime
  `marketplace_publish` publication/export tests pass without changes.
- **P5 contract**: in `every_app_action_dispatches_to_the_shell`, Save and Cancel Editing are
  unavailable when no editor is open and available when one is (opened with New, closed with
  Cancel Editing). It now runs in `root_shell_window`.
- **P1 contract** (not P2, D3 or P3, as a probe showed): `an_adopted_claude_skill_plans_cleanly_after_codex_receives_the_shared_copy`.
  The adopted Claude Code folder now appears in `own_copy_targets`, and an explicit plan installs
  into the plugin, so `needs_automatic_delivery` is true. The test now asserts the P1 behaviour:
  it is the person's own copy, Kitling delivered nothing there, and the plan never touches or
  links the folder.
- **D4 flake** (product): `a_numbered_copy_with_other_content_is_not_offered` failed about half
  the time. Adoption could take `impact-2`'s bytes as the Skill's, which made `impact-2` look
  current. `numbered_copy_sources` now also requires a live slug-named folder whose bytes match
  the current bytes. It passed 8 runs in a row.

**2026-11-27, final gate.** `cargo xtask verify --changed --update-baselines` passed: fmt, arch,
both clippy runs and the workspace tests (3,805), and all 744 scenario frames; `last-pass` is
recorded. Baselines were recorded after reading the changed shots: every difference comes from
a plan item (the Name default sort and wider descriptions, relevance-ordered search, prompt and
context usage lines, token units, the socket status in About, the dimmed plugin-name preview,
the Sources rows, the Discover page size, Usage counting `Skill` calls) or is a new scenario.
`resources/usage-meter-unreported` now switches to "Recently used" first, since the meter no
longer shows under the default Name order and the check had become vacuous.
Still open: the stat-cache SHA-256 skip for reads in `load_resource_files`; the memory and
window-creation measurements (need a release bundle); a verify scenario for the
"Needs attention" chip and for the E1 main-window folder notice; a desktop-level test of the
plugin queue's local-cache fallback; the repeat native release test described below; and the
Ops items.

**2026-12-02, accesskit_macos unpatched.** `patches/accesskit_macos` (A2's vendored crate,
whose one remaining change mapped `Role::Heading` to `AXHeading` for VoiceOver's heading rotor) is
removed with its `[patch.crates-io]` entry; Kitling builds upstream `accesskit_macos` 0.27.2 from
crates.io, where a heading is an `AXGroup`. The A2 and Phase 4b notes above describe the
vendored crate as it was.

**2026-12-02, plugin move removed.** Kitling now brings the plugins Claude Code and Codex load
at user scope into the Library on its own and leaves them installed in their harness
(PRs #11–#14; architecture.md, Harness plugins). The S1 plugin move is gone: Setup's and
Settings › Harnesses' move rows, the harness-added picker, the uninstall prompt and the
runtime's `claude plugin uninstall` call, `QueuePlugin::Offered`, and the `settings/move-*` and
`setup/move-*` scenarios. `PluginQueue` (Read all → Review once → Install,
one batch sheet, Undo replace) stays for Setup's marketplace sources step and a Project's team
plugins. The S1 notes above and below describe the move as it was built.

**2026-11-27, missing-copies agent.** The "Needs attention" list held Skills whose only fault
was a Missing source left behind by the D4 review's own removal of `<slug>-2` copies, and the
detail pane hid Missing sources, so nothing explained or cleared them. Built:
- `RemoveAvailability` forgets the sources of copies it took away (state Clean or Missing)
  instead of marking them Missing; a Project's last source still becomes Missing, since it keeps
  the Resource that Project's.
- Source observation settles every gone copy (`settle_vanished_copies`): one beside a live copy
  of the same harness and place is forgotten (this also clears Missing sources older Libraries
  hold); a harness's only user copy just deleted outside Kitling excludes that harness's user
  Targets for the Resource; a harness losing at least 5 and half of its user copies in one look
  keeps being sent them; a Project's stays Missing and recovers.
- Missing sources leave every attention count: `NEEDING_ATTENTION`, `attention_count`, the
  harness summaries' attention, and Setup's review count (`receive_scan` lost its missing
  sources argument; `into_discovery_scan` replaces `into_discovery_scan_with_missing_sources`).
- Tests: backend `a_copy_gone_beside_another_live_copy_is_forgotten`,
  `deleting_a_harness_only_copy_stops_sending_it_there`,
  `a_harness_losing_most_copies_at_once_keeps_getting_them`, the D4 removal test and the
  unmounted-Project test now assert no attention; the attention-name and notification tests use
  a changed delivered copy instead of a Missing source.
- Known gap: an automatic exclusion is not lifted if the deleted copy comes back; the CLI
  `uninstall` (a `RemoveAvailability` with sources) still has its copy put back by the next
  delivery, as before.

## Decisions (all taken 2026-11-26)

1. **Several copies for one harness (Phase 2, D3).** A harness's own copy is skipped only when
   another active Kitling target that the harness already reads delivers the same skill. A
   person with only Cursor gets exactly one copy, in `~/.cursor/skills`; turning a harness on
   or off re-runs the check. Cursor keeps its own `~/.cursor` copy even when Claude Code or
   Codex is on (it is the folder Cursor Cloud Agents sync). Pi steps aside for Codex's
   `~/.agents` copy.
2. **Anonymous hosted session at launch (Phase 2, N2).** A launch never creates a hosted
   guest. It restores an existing session if there is one; a person with no account, or signed
   out, stays local until a feature needs an account.
3. **Harness folders set by environment variables (Phase 2, E1).** Settings → Harnesses shows
   each harness's folder and where it came from, and Kitling asks before delivering when a
   folder differs from the last launch. Reading the login shell's variables (as VS Code does)
   is deferred.
4. **Library row role.** Dropped.
5. **Plugin-move questions (Phase 2, S1).** A move of several plugins asks everything in one
   dialog, not one per plugin.

## Phase 1: data safety and correctness (P0)

**P1. Kitling deletes Claude's synced skills automatically.** During the test it removed 8
folders (pdf, deep-research, chrome-browser, pptx, morning, docs, xlsx, built-in-browser) from
`~/.claude/skills/synced/<org>_<user>/`, a folder Claude manages (its `manifest.json` and
`.last-complete-round` were left claiming they exist). No user action: it ran on background
refreshes.
- Cause: `claude-code.toml:53` + `scan_skill_tree` (`harnesses/src/discovery/scan.rs:293-389`,
  depth 6) adopt `synced/**/SKILL.md` as Claude Code (and, through `claude_home`, Cursor)
  user skills. `move_copies_into_plugins` (`library-backend/src/plugin_move.rs:31-157`), run
  from every `LibraryBackend::refresh` (`backend.rs:139`), treats any Clean user copy beside an
  in-sync plugin copy as movable (`is_movable_copy`, `:196-209`) and issues
  `RemoveAvailability`. `retire_replaced_copies` (`upstream.rs:651-743`) has the same hole on
  Replace. Afterwards delivery keeps targeting the Missing folders
  (`inferred_shared_delivery`, `shared_delivery.rs:567-596`) and the 16 Missing sources drive
  the attention toast (N1).
- Fix: declare harness-managed subtrees in the specs (`managed = ["skills/synced"]` for Claude
  Code and Cursor's `claude_home`; Codex `skills/.system`). Simplest and safest: don't adopt
  them, like `.system`. Fail closed at the removal choke point
  (`native_source_removal_roots`, `inventory.rs:317`) so no plan can be Clean for them; skip
  them in `is_movable_copy`, `native_copy_removal`, `retire_replaced_copies`; never deliver into
  them or into Missing sources; don't count them toward attention
  (`authority_metadata.rs:36-48`).
- Also reconsider the automatic move itself: it deletes user copies with no consent on any
  refresh. Proposed: only as part of an explicit plugin move (that flow was removed on
  2026-12-02; see Status).
- Tests: `library-backend/src/tests/plugin_move.rs` `synced_skills_are_never_moved_or_removed`
  (synced copy + manifest unchanged after `install_into_plugin()` + `refresh()`, attention 0);
  `tests/upstream.rs` Replace sibling; harness test that the deletion view is Blocked for
  `synced/**`. Size M. Severity: high, real for any claude.ai skill-sync user.

**P2. Editing a skill's description (or name) never reaches the harnesses.** The Library shows
"changed just now" but every delivered `SKILL.md` keeps the old text.
- Cause: the fields are stored as metadata only (`storage/src/authoring/plans.rs:120-176`); the
  body's frontmatter is unchanged, and `framed_skill_document` (`harnesses/src/catalog.rs:59-76`)
  delivers the body as-is when it already has `name:` and `description:`. The detail editor
  also shows the raw frontmatter under the Name/Description fields: two sources of truth.
- Fix: one source of truth. Hide the frontmatter in the body editor and rebuild it from
  Name/Description plus the other keys preserved (`set_frontmatter_field`, `yaml_scalar`); a
  description change then changes the files and makes a real version.
- Tests: storage `editing_the_description_rewrites_skill_frontmatter`;
  `desktop_library_tests.rs` `description_field_edit_reaches_frontmatter_and_harness_copy`.
  Size M.

**P3. Adopted copies are never updated, and the UI doesn't say so.** After a body edit, copies
Kitling adopted (including its own plugin folder) are refused ("left files Kitling holds no
receipt for alone", `runtime/.../harness_reconciliation.rs:289-296`) or fail
("source changed while it was being observed", `shared_delivery.rs:529-537`). Adoption records
the Library's digest, not the copy's (`storage/src/authoring/adoption.rs:318-331`), and backend
planning failures are dropped silently (`harness_reconciliation.rs:279-283`).
`delivery_exception` (`resource_presenters.rs:394-436`) shows neither.
- Fix: record each source's own digest at adoption; let Kitling update a copy that is
  unchanged since adoption and equals the Library files apart from per-harness invocation keys
  (`disable-model-invocation`, `autoinvoke`, `agents/openai.yaml` policy); leave anything else
  alone and list it on the detail page ("Claude Code has its own copy · Use Kitling's version /
  Keep theirs", plus "Take over these copies (N)"), generalising
  `library-backend/src/taken_instruction.rs`. Use Kitling's version first saves the copy as a
  version (`record_copy_revision`).
- Tests: `library-backend/tests/differing_copies.rs`
  `a_copy_differing_only_by_invocation_keys_is_updated_after_an_edit`,
  `a_copy_with_body_edits_is_listed_as_taken_and_left_alone`; verify scenario
  `resources/detail-taken-copies`. Size L.

**P4. Usage never counts skills loaded through Claude Code plugins.** "What you can trim" can
recommend deleting skills in constant use (e.g. `rust-best-practices`, 43 loads in 10 days).
- Cause: loads are matched only by the exact `Base directory for this skill:` path
  (`harnesses/src/activity/claude_collector.rs:211,406`); the `Skill` tool call is ignored
  (`:116`, `:306-331`). Plugin-cache paths are never Library paths. Offers are matched by name,
  so a used skill looks offered-but-unused.
- Fix: add a `Skill` arm matching `input.skill` by name (strip `plugin:` like
  `record_skill_listing`, `:198-201`; reuse `trial/events.rs:354-372`), new
  `ActivityDetectionMethod::ClaudeSkillTool`; key both events by `sourceToolUseID` so one load
  counts once; bump the observer version so existing Libraries re-read history.
- Tests: `harnesses/src/activity/claude_tests.rs` (one event per call, dedupe with the meta
  record, plugin-cache skill counted, ambiguous name ignored); `library-backend`
  `usage_footprints` trim verdict `Used`. Size M.

**P5. Every launch keeps one core busy for 60–130 s.** The startup pass plans 236 resources × 5
targets and each plan re-reads and SHA-256s the whole Library (1,588 files) one to two times,
plus the resource itself 4–5 times.
- Cause: `prepare_folder_alias_plan` and the shared-delivery branch call
  `authoritative_snapshot()` (`storage/.../authority.rs:82-90`) but use only targets and
  receipts; `refuse_plugin_target`, `load_target_context`, `read_verified` each re-hash the
  resource (`library-backend/src/backend.rs:1130-1222`, `repository.rs:26-107`);
  `confined_file` re-resolves the root per file (`storage/src/lib.rs:629-660`). Correctness side
  effect: one damaged canonical file anywhere fails planning for every resource.
- Fix (S each): metadata snapshot instead of `authoritative_snapshot`; `resource_metadata()` in
  `refuse_plugin_target`; reuse the bundle `load_target_context` verified; resolve the root once
  per resource. Then (M): stat-cache skip of SHA-256, one `apply_harness_inventory` per step,
  no backend deep copy per plan. Later (M–L): skip in-sync targets by fingerprint.
- Tests: `library-backend/src/tests/installation.rs`
  `prepare_install_plan_reads_only_its_own_canonical_files` (damage B, plan A succeeds); read-hook
  count test; `cargo xtask perf run --scenario native-startup` idle within ~10 s.

## Phase 2: flows that fail or mislead (P1)

**S1. Setup's plugin move** (removed on 2026-12-02 with the whole move flow; see Status).
- *Replace refused for Kitling's own deliveries* ("A copy of a skill in OpenCode changed while
  moving", deterministic): `native_copy_removal` (`plugin_move.rs:126-157`) rejects any artifact
  with receipts, and `upstream.rs:715` reports it as `copy_changed`. Fix: accept artifacts whose
  receipts all belong to this resource and are InSync/Clean, retire the receipts too; split the
  message into Edited vs Managed and name the skill from the preview. Test
  `a_replace_retires_a_copy_kitling_also_delivered`. M.
- *Counts*: "Moved 13 of 19 · 4 couldn't move" omits kept and partial plugins; "Remove 5
  plugins" counts only whole moves; retry forgets earlier successes
  (`harness_plugins_controller.rs:106-166,359-384`, `harness_plugins.rs:169-185`). Fix:
  `kept`/`partial` counts ("Moved 13 of 19 · 2 kept yours · 4 couldn't move"), carry earlier
  ends into a retry, list moved plugins in Show details. S–M.
- *"Couldn't find this plugin"*: the marketplace renamed the plugins upstream; Kitling reads only
  the live remote catalog (`runtime/src/sources.rs:359-475`). Fix: fall back to the installed
  files in `~/.claude/plugins/cache/<marketplace>/<plugin>`; at least say "the marketplace no
  longer lists it". M.
- *One dialog for a multi-plugin move* (decision 5). Today 19 plugins produced 10 sequential
  "Add <plugin>" dialogs, arriving 2–9 s apart, because the queue reads, asks and installs one
  plugin before reading the next (`harness_plugins_controller.rs:425-512` → `install_plugin`
  → `install_read` → `ask_install_questions`, `one_click_install.rs:332-569`; Setup's
  `install_next_setup_plugin`, `setup_sources_controller.rs:108-143`, has the same shape).
  Refactor `PluginQueue` into three phases:
  1. **Read all.** `read_marketplace` + `preview_plugin` for every chosen plugin, keeping one
     `ReadInstall` each, with a progress line ("Reading 19 plugins…"). Read failures go
     straight into the summary's "couldn't move" list.
  2. **Review once.** One `BatchInstallQuestionsView` built from the existing
     `InstallQuestionsView` sections: a section per plugin that asks something (name clashes
     with Keep yours / Replace per skill and "Keep all mine / Replace all" per plugin; tool
     access), plus a collapsed line for the plugins that ask nothing. One Add for everything,
     one Cancel. Clashes *between* plugins in the batch (two plugins shipping the same skill)
     are found across `ReadInstall.preview.members` and asked once.
  3. **Install.** `install_with_choices` for each plugin in order with its answers. If the
     Library changed under an answer since the read, that plugin fails into the summary rather
     than asking again.
  - Setup's marketplace install moves onto the same queue. A single-plugin install keeps its
    current sheet (the batch view with one section).
  - Undo replace aggregates across the batch, as it does today across retries.
  - Layout: the sections scroll inside the dialog with Add and Cancel pinned below them (the
    current plugin list already clips at ~11 of 19 rows in a 900 pt window); each plugin
    section is a heading so VoiceOver can jump between them.
  - Shared code: `InstallQuestionsView`/`InstallAnswers`, `PluginQueue`/`QueueStep` (new
    `Reading` and `Reviewing` steps).
  - Tests: `harness_plugins_controller.rs`, beside `the_queue_asks_once_then_offers_the_uninstall`:
    `a_queue_asks_every_plugins_questions_in_one_sheet` (two plugins with clashes → exactly one
    `Sheet::InstallQuestions`), `a_clash_between_two_plugins_in_a_batch_is_asked_once`,
    `cancel_in_the_batch_sheet_installs_nothing`; verify scenario `setup/move-batched-review`.
  - L.
- *Ready step*: counts instructions (235 vs the Library's 233; `read_model.rs:29-33`) and never
  mentions failed moves (`setup_view.rs:782-845`). S.
- *Plugin name*: Continue looks enabled and silently does nothing for an invalid name; the
  "Appears as" row disappears (`setup_view.rs:115-120,354-367,~858`). S.
- *Missing repository* shows "Couldn't get files": git dies with "unable to get password from
  user" under `credential.interactive=false`, unclassified (`runtime/src/git/process.rs:518-571`).
  Fix: classify it as not found or private. S.
- Size of S1 overall: L (the one-dialog refactor), M for the rest.

**N1. "Kitling needs your attention" toast.** Fires on every launch, names nothing, and its Open
does nothing.
- Cause: `sparse_notification` (`shell/menu_bar.rs:85-108,439-458`) notifies when `previous` is
  None; Open dispatches `ShowResources` from the window root, which never reaches the
  `kitling-root` handler (`menu_bar.rs:173-188`; gpui `window.rs:2457-2469`); the test hides it
  with a global sink (`notifications_tests.rs:44-50`). Not held during Setup.
- Fix: notify only on rising transitions; hold while Setup shows; specific copy from the read
  model; Open goes to the affected items (dispatch through the shell's focus handle); toast
  `Role::Alert` with a live announcement (A5). Test with the real `KitlingDesktop` mounted. M.

**N2. Account page hangs on a Keychain prompt** ("Checking your account" for 12+ minutes, no
hint), and a new run flags "account needs attention".
- Cause: launch-time `restore_session` creates an anonymous hosted session and stores its token
  (`account/service.rs:309-321`); Keychain calls have no timeout (`keychain_credentials.rs:56-63`);
  a failed guest save sets `auth_error`, which drives the sidebar dot (`account_view.rs:334-340`).
- Fix: launch never creates a guest (decision 2): restore an existing session only, otherwise
  stay local. Keychain reads get a ~5 s wait after which the page says "Waiting for Keychain…
  answer the macOS dialog" with Continue without account and Try again. Update the test
  `startup_anonymous_session_is_persisted_for_reuse` and add tests in
  `desktop-app/src/account_session_tests.rs`. M.

**D3. One harness gets the same skill from several folders.** Cursor up to 3 copies, Pi 2.
`user_readers` only adds fields to the rendered copy; a reader's own target still delivers
(`claude-code.toml:56`, `codex.toml:71`, `inventory.rs:549`, `pi.toml:21-27`). Fix: a Skill target
steps aside when an active target it reads delivers the same resource
(`automatic_target_is_eligible`), and the extra copies Kitling wrote are removed through the
deletion plan. With Cursor alone nothing steps aside, so it keeps its one copy; enabling or
disabling another harness re-runs the check. Test both directions. Decision 1. M.

**D4. Legacy `-2`/`-3` folders.** Byte-identical `impact-2`, `impact-3`, `diff-files-2`, … are
extra *sources* of one resource, and Kitling keeps delivering into them. The recent clean-up
(`own_delivery.rs`) only handles echo resources with receipts. Fix: one-time review "Copies
Kitling made by mistake" (`<slug>-<n>`, same frontmatter name, same bytes) with Remove / Keep;
meanwhile shared delivery prefers the source whose folder equals the slug. M.

**E1. Harness folders set by environment variables.** Some tools let a person move their
folder with a variable set in `~/.zshrc` (`CODEX_HOME`, `CLAUDE_CONFIG_DIR`,
`PI_CODING_AGENT_DIR`, `OPENCODE_CONFIG_DIR`, `XDG_CONFIG_HOME`). The tool, started from a
terminal, sees it; Kitling opened from the Dock or Finder doesn't, so it delivers to the default
folder the tool never reads. Opened with `open` from a terminal, Kitling does see it, so the
folder can change between launches (this is how the first test run wrote into `~/.omp/agent`).
Roots resolve from the process environment only (`harnesses/src/inventory.rs:100-112`,
`spec/resolve.rs`), and target ids don't include the root, so a changed root silently moves
deliveries. The CLI's in-process fallback uses its own shell env on the same Library
(`apps/cli/src/transport.rs:99`). Fix per decision 3: show resolved roots and their source
(`ResolvedRoot { path, from_env }`), ask before delivering when a target's `root_path` changed;
make `agent_connections::settings_path` derive from the harness environment instead of
re-reading variables. M.

**E2. Escape in the inline detail editor discarded typed text without asking** (the ⌘Q prompt
had just said the edit was unsaved). The handler asks when Dirty
(`resource_edit_controller.rs:334-363`); [INFERENCE] the description textarea's typing didn't
mark the edit Dirty. Reproduce with real keystrokes, compare inputs against the snapshot instead
of trusting the status, extend `escape_while_editing_cancels` to description and body. S–M.

## Phase 3: performance and noise

- **Scan storm after Setup** (~55 full scans a minute for ~7 minutes, all
  `full_scan_reason=unknown_scope`): `dirty_harnesses` compares reported layout folders
  (`~/.claude/skills`) for equality with top-level roots (`~/.claude`), so no watcher scan is
  ever localised (`library-backend/src/source_reconciliation.rs:301-328`); own writes in harness
  folders are not suppressed (`watch_task.rs:463-494`). Fix: match against
  `discovery_watch_roots_for_harnesses` with `starts_with` (S); journal own harness writes and
  drop their echoes (M); coalesce source refreshes while a reconciliation runs (S–M). Test
  `source_inventory_localizes_layout_root_changes`.
- **Log noise**: a dangling link warns twice per scan (`discovery/scan.rs:479-494`,
  `source_reconciliation.rs:153-157`) and is mislabelled "incomplete"; records carry the whole
  span list (`apps/desktop/src/infrastructure/logging.rs:142-150`). Fix: warn once per new
  diagnostic with its path; current span only; one summary line per pass for expected
  outcomes; a repeat limiter. Also `setup.rs:447` should use `is_incomplete_observation`. S.
- **Memory** (410–430 MB idle, 236 items): measure first (`footprint`, `vmmap`, Allocations);
  [INFERENCE] `SourceInventory` keeps every discovered file's bytes (`domain/src/delivery/discovery.rs:90-97`).
  Add a resident-memory sample to the `native-startup` perf scenario. S to measure.
- **Window creation** (245–306 ms): add milestones around `initWithContentRect`, renderer
  creation, `makeKeyAndOrderFront`, the sidebar effect view and display link; capture with
  xctrace. S to measure.

## Phase 4: accessibility (macOS)

- **A1. Focus.** The app reports the window as the focused element: the AccessKit adapter is
  attached to `contentView` (`SubclassingAdapter::for_window`,
  `patches/gpui-pre/gpui-pre-macos/src/window.rs:2476`) while `GPUIView` is first responder
  (`:1275-1276`). Fix: `SubclassingAdapter::new(native_view)`. Also name the element behind
  "a11y: focused element … has no accessibility node" (`window/a11y.rs:370`; likely the toast
  stack or `sheet-host`) and log its element path. S.
- **A2. Vendor accesskit_macos 0.26.3** under `patches/`: `Role::Heading` → `"AXHeading"`
  (`node.rs:125`); announce Alert/Status nodes by label (`event.rs:236-305`); add `aria_live` to
  gpui-pre with Assertive for alerts, Polite opt-in for status lines; badges become labels, not
  status regions. M.
- **A4. Text with no node.** An element needs an id *and* a role (`element.rs:115-122`); about 25
  call sites set a label without a role (Setup source cards and "Couldn't move" lines, detail
  description, Contexts empty states, Evals details, install-question notes, …). Fix: a
  `desktop_ui` `text_line(id, text)` primitive, `muted_line` takes an id, roles on the listed
  sites, and a debug assertion for a label without a role. M.
- **A5. Tables**: Usage header and data cells are unnamed (`patches/gpui-component/gpui-base/src/table.rs:210-281`);
  add `accessibility_label` to `TableHead`/`TableCell` and label each cell. M.
- **A6. Smaller**: "✓ Added"/"✓ Copied" glyphs in names (`discover_presenters.rs:50,232`);
  unnamed More actions menus; group named the same as its heading; "New resource" heading
  nested twice; "Library, 1 items"; Setup step 1 focuses nothing. S each.
- **A7. Verify coverage.** gpui-verify reads the AccessKit tree before the macOS mapping, so
  neither A1 nor A2 could fail it. Add a macOS-only native walk (`gpui-verify/src/ax_native.rs`):
  focused element is not the window, role strings start with `AX`, menus are named. Add
  consumer rules: tree focus is not the root while the window
  has focus; cells are named; a labelled snapshot has a role; alerts are live. Add a Discover
  "added" scenario and a toast scenario. M.

## Phase 5: UX polish

Library and editor:
- Search ignores relevance (`storage/src/library_store.rs:555-561`,
  `resource_index.rs:568-634`): order by `bm25` when a query is set (pattern:
  `prompt_context.rs:52-61`) and skip the name-cursor seek. S–M.
- A created item isn't revealed: open details and scroll to it (`route_events.rs:152-176`,
  `resource_route.rs:742-781`; new `ResourceCollectionView::reveal`). S.
- Default sort "Recently used · 30 days" on a fresh Library: default to Name
  (`library_route.rs:13`). S.
- Description cap 640 pt in full-width rows (`resource_collection_rows.rs:59`) and an
  unexplained usage meter: raise the cap, give the meter a visible count or caption. S.
- Window size and position not restored (`app_window.rs:157`): persist `WindowBounds` through
  `PreferenceStore`, restore if on a current display. M.
- Menus: "Open Kitling" in the status item; Help gets Check for Updates (the update toast says
  "Install it from Help"); View "All Resources"; Save/Cancel Editing enabled with no editor
  (global no-ops in `app_menu.rs:45-46`). S.
- Version history says "Restored your version" for an adopted version
  (`version_history.rs:84-87`). S.
- Legacy duplicate `# Title` in bodies: no migration; optional "Title appears twice · Remove
  one" hint. S.

Routes:
- Contexts: focus the new note's editor (`context_view_mutations.rs:262-269`); "18 tokens", not
  "18"; label the Claude-only `/mcp__kitling__ctx-…` chip as Claude Code and add plain words
  for other harnesses. S.
- Prompts: show how to use a saved prompt (Claude command + plain words; link to Agent access
  when no harness is connected); fix the empty-state promise. S–M.
- Evals: an unreadable eval in a skill from a source is "Not a Kitling eval", not Needs you;
  keep Quality/Security when the suite fails; humanise the parser error; disable the checks
  while it can't be read (`runtime/src/evals.rs:977`, `engine/src/evals/overview.rs:118-124`,
  `evals_presenters.rs:1028-1034`, `evals_render.rs:800-815`). M.
- Discover: "Show 6 more of 8" wording and a 6-card page (`discover_presenters.rs:146-152`,
  `discover_picks.rs:53`); source members without descriptions (`discover_search.rs:251`);
  "Without its language servers" explained inline. S–M.
- Usage: "Show all 200" vs 234 (`MAX_LISTED`, `usage_overview.rs:67`); the five-clause reasons
  sentence as a short list. S.
- Settings: Connect buttons in Agent access, as in Setup (`agent_setup_view.rs:276-385`); Sources
  rows without "✓" and repeated "Up to date", one "Checked N min ago" line, status in AX;
  Harnesses shows "N broken links in ~/.pi/agent/skills" with Show in Finder; About shows
  whether the CLI socket is running; socket path falls back to a short private path when too
  long (`runtime/src/ipc.rs:66-76`). S each.
- Setup copy: "Settings → …" notes look like links; render them muted. S.

## Ops

- Create the public `kitling/releases` repository, add `RELEASES_TOKEN`, publish one release
  (the updater 404s until then; its URL is correct). Change "Try again later" to say the feed
  isn't available yet.
- Ask the user about the ~35 entries in `~/.omp/agent/skills` and `prompts` dated 2026-11-25
  14:19–14:28, left by the first release test.

## Testing the fixes natively

Repeat the sandboxed native test after Phases 1–2, with three changes to the harness: launch
through `env -i` (as `launch.sh` does), rewrite copied transcripts' home prefix to the sandbox
`HOME` so usage paths can match, and seed a `~/.claude/skills/synced/<org>_<user>/` folder with
its manifest to confirm P1 stays fixed.
