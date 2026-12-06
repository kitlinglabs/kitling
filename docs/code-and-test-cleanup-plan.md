# Code and test cleanup plan

Drafted 2026-12-06. This plan removes duplicated code across the workspace, raises the quality of
the test suite against [testing.md](testing.md), and adds property-based tests. It changes no
product behaviour except where a step says so (accessibility announcements, one presenter bug).

It comes from a read-only review of every crate. Line and test counts are estimates from reading
code; nothing was measured. Each step names the check that proves it.

## Status (2026-12-06)

In progress. Its open decisions (D1–D4) were settled on 2026-12-06; see Decisions. Phases 0 and
1 built (2026-12-06), including `proptest` with the first properties on storage timestamps
(P0.2), the `cargo xtask refusals` gate (P0.3) and the shared test support every crate's tests
now use (P0.1, P1.1–P1.7). Every phase is built; the entries below say what each left as it was.

P7.2 built (2026-12-06). Route states are `route_state_tests.rs`; the four JSONL transcript
formats share `activity/format_contract_tests.rs` (OpenCode reads a database, so its tests stay
apart); the other listed groups are tables that keep every case. Cursor's window case pins that
its reader reports loads at the file's date even before the history start: the activity ledger
drops those. Mutation-checked: the Cursor, Pi and transcript-file readers, `configuration.rs`,
engine `marketplace.rs`, `errors.rs` and `project_trust.rs`, and retention. The other merges were
checked by reading.

Phase 2 built (2026-12-06). P2.1: bare refusals 343 → 0 (`KNOWN = 0`); library-backend actor
refusals go through `assert_actor_refused`; `cargo xtask refusals` skips its own file; desktop
deletions are checked with `TempLibrary::assert_deleted` (no head, store readable). P2.2: git
(`real_git` fails unless `KITLING_TESTS_ALLOW_MISSING_GIT=1`, see [testing.md](testing.md)), the
three unreadable-folder tests, storage's `lock_holder_child`, the version 31 upgrade values, the
`claude_tests` inode (the replacement is renamed over the original), the install dialog measured
around a real click after its animation, and `every_app_action_dispatches_to_the_shell` (plus
`refresh_status_and_retry_setup_reach_the_open_library`). P2.3: runtime, the storage writer lock,
eval-runner, the engine publication order and the `library-backend` `index.rs` reader (see
P2.3 below); hosted sign-in blocks on the runtime's notification, cancel mid-wait waits for the
listener's answer to a stray request, the fragmented callback drives `read_request_line`
directly, the account restore overlap uses a barrier, `watch_task_tests` sit 1 ms either side of
`OWN_WRITE_ECHO_WINDOW`, the native-watcher rearm test awaits a probe event instead of 200 ms,
and `session_folders` tests take a fixed present. P2.4: every listed rename or split
(`edits_respect_the_persisted_draft_generation_limit` keeps its name: it does check the limit,
now by its message), and the weak `events.len() == 1` counts name the surviving event.

Skipped in Phase 2: `trust_flags_corpus.rs`'s 50 ms timing test stays on wall time. An operation
budget needs a counting seam through every per-line check in `trust_flags`, which does not exist;
the test runs only in release builds (`ignore`d in debug), so it cannot flake the default suite.
The `watch_task_tests` own-harness-write cases keep `300ms`: their window,
`OWN_HARNESS_WRITE_ECHO_WINDOW`, lives in `library-backend`, which `desktop-app` does not depend
on. Real waits left: the native-watcher poll in `library_watch_tests`, `owner.rs` and
`verify_requires_feature.rs` cross-process polls.

Phase 3 built (2026-12-06). P3.1 built: 31 hand-built headings use `heading` at the D3
levels (Evals' loading, failed and empty pages get a hidden level 1; install questions move to
2/3; an edited Resource name keeps its level 2 through the new `hidden_heading`); about 20
hand-built lines use `muted_line`/`text_line`/`plain_status_line` (which now returns its
element, so callers keep their text size); Discover's `status_line` is gone; Sources' read and
check failures are `RefreshStatus::failed`; `Tone::text_color` is public. Each route's
scenarios end on a frame with exactly one level 1 heading and no skipped level
(checked with each scenario's expectations in `apps/desktop/src/verify_app_tests.rs`, from
`gpui_verify::outline`).

P3.2 built: the nine `settings_row_with_leading` rows and Evals' `drafting_row` are `SettingRow`
with `leading` (and the new `described`, a plain description that is also the accessible
one); one `settings_panel(title)` with `.description(..)` and `.action(..)`, and
`SettingsGroup::titled(id, title)` for the Harnesses groups that keep their ids;
`settings_panel_with_action` and `HarnessesView::group` are gone; the shared helpers live in
`features::settings_layout`. Intended visual change: led rows take `SettingRow`'s 20 px title
line, a few px tighter. P3.3 built: `Notice` (project page, follow and update-check banners;
the request banner stays a named group of stacked lines), `copy_button` with one
`CopiedFeedback` and `COPIED_DURATION` (Prompts, Contexts, the inspector; each copy or leaving
a Resource drops the earlier timer), `list_row_selection` (3 rows), `tab_moves_focus` (5
pairs), `sheet_footer` (14 footers) and `warning_line` (share and delete sheets; the
eval-setup problem line is a `status_line` and stays). No visual change.
Discover's own `COPIED`/`mark_copied` (no timer) and the Resource editor sheet's
space-between footer were left as they are.

P3.4 built: `features::page_header::PageHeader` (tag and project headers), `features::retry::`
`{load_failed, refresh_failed}` across all initial-load and refresh failure sites (literal
"Try again" replaced with `TRY_AGAIN`), `features::menu::{more_actions_button, view_item,
checked_items}`, `load_more_footer(id, noun, collection, ..)` replacing the 7-argument
`load_more_button`, and `collection_row` appending `", unsaved changes"` itself. P3.5 built:
shared Prompts and Contexts route frame in `features::collection_route` (`route_root`,
`first_read_loading`, `centered_state`, `pane_toolbar`, `with_back_header`, `centered_pane`,
`PaneWidths` + `split_or_stacked`, `render_list_column`); Contexts rows keep no divider (no
visual change). P3.6 built: `features::agent_facts::AgentActions` plus shared CLI/MCP render
helpers for Settings' `AgentSetupView` and Setup's `SetupAgentsView` (copy tooltip unified to
"Copy config" / "Copy command"), and `setup_view::setup_item_row` for Setup's three mark-tile
rows. P3.7 built: `presenters::{CANCEL, TRY_AGAIN, counted}`, shared `held_update` across the
evals callout and Library update banner, mixed straight apostrophes aligned in resources and
project headers, thin forwarders deleted (`settings_divider`, `settings_action_button`,
`back_to_list_button`, `library_search_field`), and `ClaimActivationKeys::claim_activation_keys`
drops its always-`true` argument (`crates/desktop-ui/README.md` updated). P3.8 built:
`used_recency_label` replaced by `relative_time::ago(AgoStyle::Short)` taking `now_ms`, with
a boundary test across 24–48 hours. All 1,112 verify scenarios and baselines pass.

Phase 4 built (2026-12-06). P4.1 built: `editor_open`, `open_resource`, `navigate`,
`navigate_held`, and `enter_route` in `shell/navigation_controller.rs` (replacing the 10
`open_global_search_target(LibraryResource(..))` sites and navigation wrappers), `on_library`
listener factory in `shell/desktop_render.rs`, and `wake_on` in `shell/editor_lifecycle.rs`. P4.2
built: `list_navigation(context)` (keeping `space` out of the shared group) and
`multi_select(context)` in `keymap.rs`, preserving each context's binding order. P4.3 built:
`UsageOpen::{View, Edit}` replaces `edit: bool` on `open_from_usage`, `SetupLifecycle` replaces
`first_run: bool` on `test_shell`, and `with_dot` reuses `attention_dot`. P4.4 built:
`publish_query` in `desktop-app`'s `subscriber_delivery.rs` for the prompt and context tails, and
the `has_global` guard moved into `ApplicationSupervisor::install_registry`. P4.5 built: `head`,
`loaded_eval`, `eval_case_files`, and `seeded_run` in `apps/desktop/src/verify_app.rs`. Verified
with `cargo xtask verify --changed=origin/main` (1,763 nextest tests across `desktop-app`,
`desktop-features`, and `kitling`; 1,112/1,112 verify scenarios and baselines matching).

Phase 5 built (2026-12-06). P5.1 built: `SqliteResultExt::context` and `query_vec` in `storage`
(leaving frozen migration steps untouched). P5.2 built: `source_from_row` deleted in favour of
`sources_from_rows`, `resource_authority` forwarders moved into `impl LibraryStore`,
`decode_required_resource_payload`, `string_enum!` for `SourceStatus`, unified `stored_harness` /
`stored_scope`, `OperationLedgerState::as_wire` deleted, and `hydrate: bool` removed from
`read_authoritative_resources`. P5.3 built: `SqliteLibraryBackendError::{conflict, invalid,
validation}` constructors replacing ~105 sites and `refused` deleted (`Index` and `Library` kept
separate per D1). P5.4 built: `current_with_precondition`, `read_verified_copy`, `name_taken`,
and `deliver_and_guard` in `taken_instruction.rs` (keeping `#[cfg(test)]` hook points). P5.5
built: `adopt_reviewed_edit` folded into `adopt_edit`, shared `target_of`, single
`source_deletion_view` build per source and imported `DeletionArtifactState` in `deletion.rs`,
and `copy_kept: bool` removed. P5.6 built: `UpdateResourceInput::of(&resource, content)` in
`domain` used across crates. P5.7 built: storage usage ledger takes and returns typed
`engine::insights::activity` and `engine::usage` records directly, deleting the string mirrors
and redundant re-validation. P5.8 built: `SqliteLibraryBackendError::Display` drops the
`"SQLite … failed: "` prefix for refusal `LibraryError` variants while keeping it on real
database failures, with updated assertions and doc example in `apps/cli/src/mcp/errors.rs`.
Verified with `cargo xtask verify --changed=origin/main` (4,134 nextest tests across 13 crates;
1,112/1,112 verify scenarios and baselines matching).

Phase 6 built (2026-12-06; P6.4 typed MCP `protocol::Request` construction held for P7.3 per
D2). P6.1 built: `#[serde(flatten)] TargetQuery` in `InstallPlan`/`InstallApply` (deleting
`install_target()`), `PageDto::of`, `ErrorBody::usage`, `From<ErrorBody> for Response`,
`ErrorCode::as_str`, `parse_content_etag` returning `ContentPrecondition`, and small
`into_engine` helpers (`crates/protocol/tests/wire.rs` goldens byte-identical). P6.2 built:
`invalid` and `app_only` in `engine::commands::execute_application`, dropped the four no-op
`map_err` calls in `LibraryCoordinator`, factored `AdmittedSlot::fail` for fail-and-settle,
added `EvalRanOn::of`, and replaced `map_or_else` defaults with `map_or_default`. P6.3 built:
folded `chosen_etag` into `etag_for_change`, added `required_name`/`required_body`, flattened
`TrialLimits` into both eval commands, and added `harness_prefixed`. P6.4 (part 1) built:
`required_kind`, `Calls::send_as_kind`, `From<Response> for Failure`, `fields`, and `kind_ops`
in `apps/cli/src/mcp/calls.rs`. P6.5 built: `LibraryRuntime::execute_current`, shared
`CommandFailure::unexpected`, shared `runtime::now_ms`, `save_setting` in `preferences`,
`Host::resolve_selector` and `HostError::unexpected`, `ReconcileRequest.sources:
Option<SourceRefreshRequest>` in `engine`, and `enqueue_refresh` / `enqueue_reconcile_sources` /
typed `enqueue_reconcile` in `LibraryScheduler`. P6.6 built: `AppendOutcome::merge`, default
`RecordInterpreter::replay_offset`, `EventSink::append_keyed` (event keys byte-identical),
shared `receipt_targets`, `ActivityDetectionMethod::wire_id`, and `Option::max` replacing
`clamped_since_ms`. P6.7 built: unified `git(root, args)` in `gpui-verify-xtask` capturing
stderr across all four git call sites. Verified with `cargo xtask verify --changed=origin/main`
(4,040 nextest tests across 13 crates; 1,112/1,112 verify scenarios and baselines matching).

P7.1 built (2026-12-06): the listed tests are deleted or merged, `menu_actions_have_stable_ids`
is an `id` ↔ `from_menu_event` round trip, the revision ID is a golden
(`a_summary_seals_to_a_frozen_revision_id`), and constants compared with their own literals are
gone, as are repeated copy literals in view tests where the constant is reachable. Two gaps found
on the way are closed: nothing sent the session-token calls (guest sign-in, `get-session`,
`sign-out`) to a service (`session_sign_ins_start_renew_and_end_at_the_service`), and no test
noticed the installation history never being trimmed, because reads are capped too. The
code behind the deletions was checked with `cargo mutants`: no missed mutant is in anything the
deleted tests asserted. The two MCP patch tests were checked by reading instead (their code yields
no mutant that builds): `mcp_{resource,prompt}_update_changes_only_the_fields_it_names` assert the
same fields. `source_decisions_are_the_users_own` stays until P7.3's actor table replaces it.

P7.3 and P6.4 built (2026-12-06): one engine table says who may make the user's decisions; MCP
tools build typed `protocol::Request`s, with argument checks tested at unit level; single-route
shell checks live in their route's tests; busy retries are tested at unit level. Left as they
were: the runtime's `kitling_skill_tests.rs` and `host/eval_tests.rs`, where no lower test makes
the same claim (the drafted-task refusals are the only tests of their messages).

P7.4 built (2026-12-06): the slow route scenarios and serial matrices are generated tests with a
guard, and each scenario runs once for its expectations and its headings. The longest test fell
from 41 s to 12 s. Left whole because they are cheap: release-fixture migrations (up to 0.2 s),
the edited tree in `recovery_tests` (0.17 s), `responsive_layout_tests` (up to 0.1 s), the
spec-parity golden (0.09 s), and the stale-read tests in `execution/tests.rs` (no test there takes
2 s).

Phase 8 built (2026-12-06). Mutation runs over the code behind the properties found gaps, closed
with Phase 9's tests. The remaining missed mutants were judged equivalent, defensive or unrelated
by reading, and the mutants were not run again after the new tests.

Phase 9 built (2026-12-06). Applying into a read-only install folder was covered already
(`linked_group_failure_still_delivers_the_remaining_harnesses`,
`a_copy_still_outdated_after_its_delivery_needs_attention`). Setup has no state scenarios: it reads
no Library, only waits for harness detection. Search has no `refresh-failed`. The new scenarios found
two bugs, both fixed: Evals showed an error when the Library was only busy, and Resources stayed on
"Updating" when the list's re-read failed after Refresh Status. The `usage` `loading` and
`load-failed` scenarios checked for the absence of an ID nothing draws; they now name the real one.

P7.3 to Phase 9 were verified together with `cargo xtask verify --full` (2026-12-06): every gate
passed, 1,160/1,160 frames passed, and all 1,112 existing baselines matched; the 12 new scenarios'
48 baselines were recorded after reading them. In that run the test step took 85 s and the longest
test, a group of Resources scenarios, 14 s.

Follow-ups built (2026-12-06), each behaviour change agreed first: a failed first load of Evals
offers Try again; Settings → Sources retries a busy Library quietly (`sources-busy-recovers`); and
a skill inside another skill's folder is no longer listed as its own member when a sibling's name
sorts between them (`a`, `a-b`, `a/c`). Storage refuses members that nest.

The capability property later drew a case its first 1,024 had missed: leaving capabilities out of
a file could empty another field whose value YAML cannot read (`name: !!int abc`). Such a file is
now left as it is, or refused (`a_value_that_cannot_be_read_is_never_emptied`). Every `proptest!`
property then passed at 10,000 cases, and the activity scans at 5,000.

Starting point:

- About 470k lines of Rust and 4,227 tests (`#[test]` and `#[gpui::test]`).
- 343 bare `assert!(x.is_err())` (counted by `cargo xtask refusals`, multi-line asserts
  included), which [testing.md](testing.md) bans; 42 `thread::sleep` in tests.
- No property-based tests and no `proptest` dependency.
- The shared test-support modules are nearly empty: `runtime/src/test_support.rs` holds only
  `test_id`, `desktop-app/src/resource_test_support.rs` one fixture. Every test file defines its
  own `click`, `drawn`, `notice_count`, `TestResult` and struct-literal fixtures.
- `desktop-ui` primitives (`heading`, `muted_line`, `plain_status_line`, `RefreshStatus`,
  `SettingRow`) exist but routes rebuild them by hand in about 50 places.

Expected result: about 7–8k fewer lines (two-thirds in tests), about 50 fewer test functions net
(about 80 removed, 25–40 added by splitting serial matrices), every refusal assert matching its
error, no real waits outside native-watcher and cross-process tests, and property tests on the
parsers, round-trips and schedulers listed in Phase 7.

## Rules for every step

- One step is one reviewable change. Steps inside a phase are independent unless noted.
- Behaviour stays identical unless the step says otherwise: same wire bytes, stored strings,
  event keys, element IDs and accessible labels.
- Run code-changing steps one after another in this tree (see `AGENTS.md`); never give agents
  their own compiling worktrees.
- Checks per step: `cargo check -p <crate>`, then the filtered tests of the crates touched. Steps
  touching `apps/desktop/` or `crates/` finish with `cargo xtask verify --changed`.
- Before deleting a test, run `cargo xtask mutants <package>` on the code it covers. A test that
  uniquely catches a mutant stays.
- The "Keep these" list in [testing.md](testing.md) is never shrunk: crash and durability
  matrices, sandbox and confinement, goldens, the `trust_flags` corpus, stale-completion and
  reopen races, accessibility and Tab order. Those tests only get faster or stricter.
- Never edit `schema.sql`, `v31.sql`, frozen migrations or the fixture Libraries.

## Decisions

Settled by this plan:

- **Copy pinning.** Pin UI copy only where a function builds it (`format!`, presenters). Bare
  `assert_eq!(CONST, "literal")` lines are deleted. View and end-to-end tests compare against the
  constant or presenter output, never a repeated literal. [testing.md](testing.md) is updated to
  say this (P0.4).
- **Parameterised tests.** Cheap cases go in a table inside one test. Slow cases (windows, temp
  Libraries, processes, crash sweeps) are generated one test per case with `macro_rules!`, plus a
  guard test that the case list is complete.
- **Property tests** use `proptest` as a workspace dev-dependency. Default case counts stay low
  (`PROPTEST_CASES` 64 locally); CI may raise them. Each property states its invariant in its
  name.
- **Refusal asserts** match the error with `assert!(matches!(result, Err(..)), "{result:?}")`,
  as [testing.md](testing.md) already shows; no new macro. `cargo xtask refusals` keeps new bare
  `is_err()` asserts out (P0.3).
- **Backend error variants (D1, settled 2026-12-06).** `SqliteLibraryBackendError` gains
  `conflict`, `invalid` and `validation` constructors; `Index` and `Library` stay separate
  variants (P5.3). A merge would not fix the wording: `Index` wraps refusals such as "Prompt nope
  was not found" as "SQLite index query failed: …", and `Library` prints "SQLite refresh
  failed: …", so either prefix is wrong for the other's errors. The wording is fixed on its own
  in P5.8.
- **Typed MCP requests (D2, settled 2026-12-06).** MCP tools build `protocol::Request` values,
  and `tools::operations()` and its `debug_assert` are deleted (P6.4). It runs only after P7.3
  has put MCP `save` argument checking under unit tests, so every message change shows as a
  reviewed test diff. Error codes stay identical; message text may change.
- **Heading levels (D3, settled 2026-12-06).** Each route has exactly one level-1 heading: its
  visible title where it has one, otherwise `hidden_page_heading`, never both. Sections are
  level 2, subsections and cards level 3, with no skipped levels. Sheets and dialogs keep
  `Dialog::accessibility_label` as their name and start their own headings at level 2. A test
  per route enforces this (P3.1).
- **`ContextSave` stays apart from the wire (D4, settled 2026-12-06).** `ContextSaveFields`
  remains the protocol's type and `domain::ContextSave` keeps `project_id`; the wire name
  `project` does not move into the domain type.

## Phase 0: Guardrails and shared test support

Lays the ground every later phase uses. No production code changes.

- **P0.1 Shared test helpers, per crate.**
  - `desktop-features/src/test_harness.rs`: `redraw`, `drawn(id, cx)`, `rendered(id, cx)`,
    `label_of(id, cx)`, `click(id, cx)` (id first, no settle), `notice_count`, `TestResult` and
    `check`, `select(view, &ResourceId, cx)`, `take_built`, `install_faults`,
    `advance_past_every_retry`.
  - `desktop-app/src/resource_test_support.rs`: `test_list_entry(id)`,
    `test_resource_page(request, entries)`, `test_target(id, harness)`,
    `test_receipt(id, harness, root, status)`, one shared `provided_detail`.
  - `runtime/src/test_support.rs`: `TestLibrary` + `test_library(configuration, harness_dirs)`,
    `inline_host`, `TestResult`, `git::{real_git, hermetic_git}`, `fixture_or_fail!`.
  - `runtime/src/eval_test_support.rs`: the eval fixture now copied in `evals/tests.rs` and
    `host/eval_tests.rs` (`fake_claude`, `printing`, `pipe`, `eval_setup`, `haiku_library`).
  - `library-backend/src/tests.rs`: `TestCoordinator` trait (`mutate`, `outcome`, `observe`,
    `review`), `test_coordinator`, `user_target`, `install_on`, `entrypoint_text`,
    `deliver_automatically`.
  - `harnesses`: `test_fixtures.rs` (`resource`, `bundle`, `user_target`) and
    `activity/test_support.rs` (`temporary`, `write_jsonl`, `observe(format, …)`, `events`,
    `ActivityResource::skill_dir`).
  - `test_id`: runtime uses `storage::test_support::test_id` and the desktop binary
    `desktop_app::test_id`, deleting their copies. No `domain` `test-support` feature: enabling
    it in test builds would give `domain` and every crate above it a second build, against
    [testing.md](testing.md)'s one-build rule, to save about 30 lines.
  - `gpui-verify/src/query.rs`: `Query::id`, `with_id`, `Query::{status, button, heading}`;
    `Seed::fixture()` in `verify/scenario.rs`.

  Only the helpers land here; callers migrate in P1. Check: `cargo check --all-targets` on each
  crate.
- **P0.2 `proptest`.** Add to `[workspace.dependencies]`; each crate takes it as a
  dev-dependency with its first property (Phase 8). `PROPTEST_CASES` is 64 in
  `.cargo/config.toml`.
- **P0.3 Refusal gate.** `cargo xtask refusals`, a `cargo xtask verify` gate, counts bare
  `assert!(… .is_err())` in `crates/`, `apps/` and `xtask/` and ratchets the count (`KNOWN`):
  more fails, fewer fails until `KNOWN` is lowered. It reaches 0 by the end of P2.
- **P0.4 Update [testing.md](testing.md)** with the copy-pinning rule, the table-vs-macro rule,
  the property-test conventions, and "tests that need a tool (git, root) fail in CI when it is
  missing, never return `Ok(())`".

## Phase 1: Migrate tests onto shared support

Mechanical; deletes the per-file copies. About 3–3.5k lines. One step per crate.

- **P1.1 desktop-features.** Delete about 25 local `click`/`drawn`/`rendered`/`label_of`
  copies, 10 `notice_count`, 5 `TestResult`/`check`, the duplicated `select`, the three inspector
  readers (`inspector_text`), `type_into_inspector`. Replace about 16 `ResourceListEntry`
  literals and 20 `ResourcePage::empty` calls. Collapse evals test ids (`case_id`, `utc`, `model`,
  `named`, `overview_of`, `revision(letter)`) into `evals_presenters::tests`. Verify-scenario
  files use the new `Query` builders and `Seed::fixture()` (about 150 lines).
  `notifications_tests::click` keeps its clock advance as a wrapper.
- **P1.2 desktop-app.** Supervisor tests: one module-level
  `#![allow(clippy::needless_pass_by_ref_mut)]` instead of about 40, `temp_root`, `registered`,
  `stop_watching`, use `command_line_host_for_test`.
- **P1.3 library-backend.** `TestCoordinator` at about 250 `Mutate` and 45 observe/read sites;
  delete the four local `mutate` and three `detail` helpers; `test_coordinator` at about 80
  sites; `user_target` at 12. About 1.4k lines.
- **P1.4 storage.** `NativeSourceRef { .., ..source_ref(..) }` at 17 literals (keep explicit
  `real_path` where it differs).
- **P1.5 runtime and eval-runner.** `test_library` at about 30 sites, the merged eval fixture,
  shared git helpers, `TestResult` at about 50 signatures, `usage_source`/`full_scan` helpers.
- **P1.6 harnesses.** Activity helpers (22 tempdir blocks, 22 `ActivityResource` literals, three
  `observe_codex_*` wrappers), `ResourceFields` and `HarnessTarget` builders.
- **P1.7 apps/cli.** One `mcp_call` behind `mcp_tool`/`mcp_tool_envelope`/`mcp_result`; every
  inline `initialize` uses `mcp_initialize`; `Fixture` forwarders removed. Coordinator tests get
  `generation()` and `FnBackend<F>` for the stateless test backends.

Check per step: the crate's tests pass with the same test count as before.

## Phase 2: Make every test able to fail for the right reason

No deletions; the biggest gain in trust. About 340 assert rewrites.

- **P2.1 Refusals match their error.** Security-relevant first:
  - git `ext::`/helper fetch (`runtime/src/git/tests.rs:1658, 1661`) and the 9 other git sites;
  - confinement: `harnesses/src/filesystem/tests.rs` (11), `linked_delivery.rs` (8),
    `engine/src/delivery/target_application.rs:1299, 1302`, `harnesses/src/usage.rs:1115`;
  - actor refusals in library-backend (about 65): one helper matching
    `CoordinatorError::InvalidCommand` with the actor reason;
  - race guards that claim `TargetChanged` (`edited_copies.rs:1251, 1324, 1394`,
    `taken_instruction.rs:342, 369, 386`);
  - domain parser tables assert `ValidationError.field` per row;
  - crash sweeps match the injected crash (`storage/src/authoring/tests/upstream.rs:133, 227, 472`);
  - `scheduling_tests.rs`: `try_recv()` asserts `Empty` or `Closed`;
  - the remainder in desktop-app, desktop-features (`library.head(..).is_err()` as proof of
    deletion), CLI exit codes (`cli.rs:198, 541` exact codes).

  `assert!(batch.validate().is_ok())` becomes `batch.validate()?`.
- **P2.2 Tests that pass without running.**
  - About 62 git-backed tests: fail when git is missing or too old unless
    `KITLING_TESTS_ALLOW_MISSING_GIT=1` is set locally.
  - 3 root-dependent unreadable-folder tests (`source_presence.rs:835`, `project_trust.rs:404`,
    `mutations.rs:235`): inject a read fault instead of relying on permissions.
  - Child-process entry points (`lock_holder_child`) get `#[ignore = "…"]` like the others.
  - `claude_tests.rs` inode-conditional assert: make the replacement observable another way.
  - `one_click_install_tests.rs:552`: replace `thread::sleep` with `advance_clock` and
    `simulate_click`; rename to what it then checks.
  - `every_app_action_dispatches_to_the_shell`: assert the effect of each dispatched action.
  - `migrations.rs:420-433`: assert the new values.
- **P2.3 Real waits and wall clock.**
  - storage writer lock: inject the foreign-holder wait (removes a real 2 s wait) and replace
    the 100 ms sleeps with a handshake;
  - IPC idle timeout, git fake-process sleeps, eval-runner 500 ms timeouts (cut to an injected
    50 ms, split per case), hosted sign-in polling, `account/service.rs` overlap via a barrier;
  - `host/tests.rs:1993` pins its clock with `.with_clock`;
  - `engine/src/coordinator.rs:1392-1409` signals from the backend instead of a 50 ms negative
    wait;
  - `session_folders.rs` injects `now`; `trust_flags_corpus.rs:336` uses an operation budget
    instead of 50 ms;
  - `watch_task_tests.rs` uses `OWN_WRITE_ECHO_WINDOW` ± 1 ms instead of literals.

  Left as is: `owner.rs` cross-process polls and the one native-watcher test.
- **P2.4 Names and messages that lie.** Rename or fix: `sidebar_icons_are_theme_aware…`,
  `resource_kind_svgs…`, `discovers_nested_skills_without_following_symlinks`,
  `cursor_transcripts_report_reads_of_skill_files`, `claude_code_skill_listings_become_offers…`,
  `pausing_one_skill_survives_reopening_the_library`,
  `edits_respect_the_persisted_draft_generation_limit`, and the contradicting message at
  `desktop-app/src/supervisor/sources.rs:973`. Weak counts (`events.len() == 1`) assert which
  event survived.

Check: `cargo xtask refusals` reports 0 left; the touched crates' tests pass.

## Phase 3: Use the UI primitives that exist, and add the missing ones

Production UI; every step ends with `cargo xtask verify --changed` and reading the changed shots.
Element IDs and accessible labels stay the same unless noted. About 900 lines.

- **P3.1 Existing primitives.** About 30 hand-built headings → `heading(id, label, level)` at
  the levels in Decisions (D3); about 20 hand-built `muted_line`/`text_line`/
  `plain_status_line`; Discover's local `status_line` deleted;
  `sources_settings::{read_failed, check_failed}` → `RefreshStatus::failed`; `Tone::text_color`
  made public. These add live-region announcements and heading levels where missing: an
  intended accessibility change, checked in the scenarios. Add an accessibility test per route,
  generated from the per-route table, asserting exactly one level-1 heading and no skipped
  levels in the drawn frame.
- **P3.2 Settings layout.** One `settings_panel(title, description, action)`; delete
  `settings_panel_with_action` and `HarnessesView::group`; `SettingRow::leading` replaces
  `settings_row_with_leading` (9 sites) and `drafting_row`. Move the settings layout helpers that
  Evals and Setup use into a shared `features` module.
- **P3.3 New primitives in `desktop-ui`.** `Notice` (4 banners in library and resources),
  `copy_button` with one `CopiedFeedback` and one duration (3 mechanisms today),
  `list_row_selection` (3 copies), `tab_moves_focus` (5 copies), `sheet_footer` and
  `warning_line`. Each with a `desktop-ui` test of role, name and keyboard contract.
- **P3.4 Feature helpers.** `features/page_header.rs` (tag and project headers);
  `load_failed`/`refresh_failed` retry builders (about 11 sites; literal "Try again" →
  `TRY_AGAIN`); `view_item`, `more_actions_button`, `checked_items` menu helpers;
  `load_more_footer(collection)` replacing the 7-argument `load_more_button`;
  `collection_row` adds the ", unsaved changes" suffix itself.
- **P3.5 Prompts and Contexts route frame.** Move the shared frame into
  `features/collection_route.rs`: route root, first-read loading, centred state, pane toolbar,
  back header, `PaneWidths` + `split_or_stacked`, one generic list column. About 200 lines. The
  Contexts-only error alert and searching status stay as optional slots. Whether Contexts rows
  get Prompts' divider is a visible change: decide in review.
- **P3.6 Agent setup.** One `AgentActions` state machine and shared render helpers for Settings'
  `AgentSetupView` and Setup's `SetupAgentsView` (about 140 lines); unify the copy tooltip; one
  `setup_item_row` for Setup's three mark-tile rows.
- **P3.7 Shared copy and helpers.** One `counted(count, one, many)` in `crate::presenters`
  (about 10 copies); one `CANCEL`, `TRY_AGAIN`; consistent apostrophes; one `held_update` for the
  evals callout and update banner; delete thin forwarders (`settings_divider`,
  `settings_action_button`, `back_to_list_button`, `library_search_field`).
  `claim_activation_keys` loses its always-`true` argument (update `desktop-ui/README.md`).
- **P3.8 Bug fix.** `library_presenters::used_recency_label` reads `SystemTime::now()` and
  disagrees with `relative_time::ago` ("1d ago" vs "24h ago" between 24 and 48 hours). Replace it
  with `ago(Short)` taking `now`, with a test.

## Phase 4: Shell and desktop-app

- **P4.1** `navigate`/`navigate_held`/`enter_route` wrappers in `navigation_controller.rs`
  (about 30 handlers); `open_resource(id)` (about 10 sites); `editor_open(cx)`; `on_library`
  listener factory in `desktop_render.rs`; `wake_on` in `editor_lifecycle.rs`.
- **P4.2** Keymap: `list_navigation(context)` and `multi_select(context)` binding groups,
  keeping each context's order and keeping `space` out of the shared group.
- **P4.3** `open_from_usage(.., edit: bool)` and `test_shell(.., first_run: bool)` lose their
  `bool`s; `with_dot` uses `attention_dot`.
- **P4.4** desktop-app: `publish_query` for the prompt and context tails; the `install*` guard
  moves into `install_registry`.
- **P4.5** `apps/desktop/src/verify_app.rs` seeding helpers (`seeded_run`, `loaded_eval`,
  `eval_case_files`, `head`).

Check: shell and supervisor tests, keymap tests, `every_app_action_dispatches_to_the_shell`,
`cargo xtask verify --changed`.

## Phase 5: Storage, library-backend, domain

- **P5.1** Storage `query_vec` and a `.context("…")` extension replacing
  `.map_err(|source| sqlite_error(c, source))` (about 80 sites, about 280 lines). Context strings
  stay as they are.
- **P5.2** Storage cleanups: delete `source_from_row` in favour of `sources_from_rows`; move the
  `resource_authority` forwarders into `impl LibraryStore`; `decode_required_resource_payload`;
  `string_enum!` for `SourceStatus`; one `stored_harness`/`stored_scope`; delete
  `OperationLedgerState::as_wire`; `read_authoritative_resources` loses `hydrate: bool`.
- **P5.3** `SqliteLibraryBackendError::{conflict, invalid, validation}` constructors at about 70
  sites; delete `refused`. `Index` and `Library` stay separate variants (D1). No message changes.
- **P5.4** `taken_instruction.rs`: `current_with_precondition`, `read_verified_copy`,
  `name_taken`, `deliver_and_guard`. `#[cfg(test)]` hook points stay where they are.
- **P5.5** `edited_copies.rs`: delete `adopt_reviewed_edit` (call `adopt_edit`), share
  `target_of` (12 lookups). `deletion.rs`: build each source view once in `remove_availability`;
  import `DeletionArtifactState`. `copy_kept: bool` removed if every caller passes `true`
  (check with `rg 'install_current\('` first), otherwise an enum.
- **P5.6** `UpdateResourceInput::of(&resource, content)` in `domain` (about 40 sites across
  crates).
- **P5.7** Typed usage records: storage takes and returns the `engine::usage` types; delete the
  string mirrors and their re-validation. Persisted strings and free-text limits stay the same.
- **P5.8 Refusal wording.** After P5.3, the `conflict` and `invalid` constructors produce errors
  with no "SQLite …" prefix, since a conflict or invalid input is not a database failure. Real
  database failures keep their prefix. This changes text CLI users see; update the two
  assertions in `apps/cli/src/mcp/errors.rs` (`:341`, `:383`) and the module doc example.

Check: `cargo test -p storage -p library-backend -p domain`; for P5.8, also `-p kitling-cli`
(`apps/cli/src/mcp/errors.rs` and `tests/cli.rs` message tests).

## Phase 6: Engine, protocol, CLI, runtime, harnesses

- **P6.1 Protocol.** `#[serde(flatten)] TargetQuery` in `InstallPlan`/`InstallApply`, delete
  `install_target()`; `PageDto::of`; `ErrorBody::usage` and `From<ErrorBody> for Response`;
  `ErrorCode::as_str`; `parse_content_etag` returns `ContentPrecondition`; small
  `into_engine` helpers. Check: `crates/protocol/tests/wire.rs` goldens byte-identical.
- **P6.2 Engine.** `invalid` and `app_only` helpers in `execute_application`; drop the four
  no-op `map_err` calls in the coordinator; factor (not remove) the fail-and-settle sequence;
  `EvalRanOn::of`; `map_or_default`.
- **P6.3 CLI commands.** `etag_for_change` folds `chosen_etag`; `required_name`,
  `required_body`; `TrialLimits` flattened into both eval commands; `harness_prefixed` parser.
- **P6.4 MCP.** `required_kind`, `send_as_kind`, `From<Response> for Failure`, `fields`, one
  operation lookup per kind. Then typed `protocol::Request` construction (D2), deleting
  `tools::operations()`, its `debug_assert` and `every_tool_maps_to_protocol_operations`; the
  `no_tool_or_command_discovers_outside_the_library` guard is re-expressed over the typed
  requests. Runs after P7.3's MCP unit tables. Error codes unchanged; review each message diff.
- **P6.5 Runtime.** `LibraryRuntime::execute_current` replacing three wrappers and about seven
  inline copies; one `unexpected`; one `now_ms` (5 copies across crates); `save_setting`;
  `Host::resolve_selector` and `HostError::unexpected`; scheduler `enqueue_refresh` and
  `enqueue_reconcile_sources(request)` instead of the `bool` pairs, and
  `ReconcileRequest.sources: Option<SourceRefreshRequest>` in engine.
- **P6.6 Harnesses.** `AppendOutcome::merge`, a default `replay_offset`,
  `EventSink::append_keyed` (event-key formats unchanged); `receipt_targets` at the four sites
  that compare target, harness and scope; `ActivityDetectionMethod::wire_id`;
  `clamped_since_ms` → `Option::max`.
- **P6.7 gpui-verify-xtask.** One `git(root, args)` runner for the four git call sites, capturing
  stderr.

Check: `cargo test -p protocol -p engine -p kitling-cli -p runtime -p harnesses -p gpui-verify-xtask`
for the crates each step touches.

## Phase 7: Test levels, deletions and tables

Runs after Phase 2, so every remaining test is trustworthy before any is removed. Mutation-check
each deletion first.

- **P7.1 Delete (about 25 tests).**
  - Covered by the spec-parity golden or a stronger twin: `pi_refuses_agents`,
    `deepseek_maps_commands_to_skill_directories_and_has_no_agents`,
    `codex_declares_its_user_instruction_override_file`,
    `registered_project_folder_does_not_activate_deepseek`,
    `every_harness_has_a_stable_brand_asset_path`, `identical_shots_build_no_diff`,
    `an_entry_is_found_until_it_rolls_off`,
    `a_sign_in_cancelled_in_the_browser_stores_nothing`.
  - `cli.rs`: `mcp_resource_update_keeps_omitted_description_and_tags`,
    `mcp_prompt_update_keeps_an_omitted_description`,
    `mcp_resource_create_replies_with_a_slug_and_an_etag_an_update_accepts`,
    `mcp_resource_create_keeps_content_byte_for_byte`; merge `an_import_replies_with_the_slug_and_etag`
    into `import_creates_a_resource_from_a_local_file` and `mcp_negotiates_2025_11_25` into the
    `:1783` session.
  - Constants or match arms restated: `done_states_are_words_without_glyphs`,
    `initial_navigation_location_has_a_stable_shell_default`, `protocol_paths_and_client_remain_stable`
    (put literal paths into the stub tests instead), `menu_actions_have_stable_ids` (replace with
    an `id` ↔ `from_menu_event` round trip), `source_decisions_are_the_users_own` (replaced by
    P7.3's table), `builtin_specs_back_every_supported_harness_in_order`'s arm-by-arm part.
  - APFS-vacuous: `folder_import.rs:609, 634, 659`.
  - `revision_identity_serialization_and_hash_are_stable` becomes a golden of the exact ID.
  - About 25 `assert_eq!(CONST, "literal")` lines and about 40 repeated copy literals in view and
    end-to-end tests (per the copy-pinning decision).
- **P7.2 Merge into tables (about 55 fewer functions).** Route-state transitions as
  `route_state_tests!` (Prompts, Contexts, Library list; then item-open fail/busy); activity
  transcript formats as a generated contract suite (format × behaviour, adding Cursor's missing
  window case); `configuration.rs` selection matrix; `lookalike_owner` and
  `maker_name_in_repository` (moved to engine); bundle limits; usage gateway wiring;
  `engine/errors.rs` classification; project-trust withholding (every case kept); retention
  `plan()`; menu-bar transitions; watch-task "processed in full"; startup route; sidebar item →
  route; `timestamps.rs` round-trips; the runtime pairs (stale reconcile, closed coordinator,
  plugin delivery, `idle_tokens`, write policy); CLI per-kind patch tests; theme JSON parse;
  dropdown Enter into the keyboard-contract test.
- **P7.3 Move tests to the right level.**
  - Actor gating: one engine table over every app-only and trust-grant mutation × `agent:`/
    `cli:`, replacing about 9 backend blocks; one backend wiring test kept.
  - CLI: unit tables for `*Patch::into_mutation` and MCP `save` argument checking using the
    in-process `Library` fake in `mcp/resources.rs`; the end-to-end layer keeps one smoke test
    per transport and one create/patch/conflict test per kind. The `mcp_tool` helpers drive one
    session per test instead of one process per call.
  - `the_socket_refuses_a_client_without_a_common_protocol_version` moves to runtime IPC tests.
  - About 19 single-route checks in `desktop_shell_tests.rs` move into the resources and library
    route view tests.
  - `BusyRetry` and `PagedQueryCollection` busy/error handling get unit tests; route view tests
    keep one busy-recovers and one busy-past-retries test each.
  - `apps/desktop/src/main_tests.rs` tests of `parse_tags`, `display_scan_timestamp` and
    `library_data_error_kind` move to their own crates.
  - `kitling_skill_tests.rs` and `host/eval_tests.rs` trims where a lower test pins the claim.
- **P7.4 Split serial matrices** into generated tests with a guard: storage upstream crash
  matrix (14 tests), removal recovery, release-fixture migrations, `taken_instruction.rs:357`
  race + crash, `every_harness_compiles_previews_applies_and_reports_drift`, the spec-parity
  golden by section, `recovery_tests.rs:365`, the shell `COLLECTION_VIEWS` loops,
  `responsive_layout_tests`, eval-runner infrastructure cases, the stale-read trio in
  `execution/tests.rs`. Race sweeps stop at reachable points
  (`paged_query_collection_tests.rs:178`).

Check per step: the crate's tests; `cargo xtask mutants <package>` on the code behind each
deletion; libtest-json timings before and after P7.4 ([testing.md](testing.md), Measuring).

## Phase 8: Property-based tests

Each property replaces the example tests it subsumes; examples that document a specific bug stay.

| Property | Function under test | Replaces |
|---|---|---|
| Incremental scan equals full scan for any split point | `harnesses` `observe_activity_changes` | about 8 example tests in `activity/*` |
| Model-based: lanes FIFO, user writes overtake without starving automatic ones, harness reconciles deduplicated, nothing admitted after `close` | `runtime` `LibraryScheduler` | much of `scheduling_tests.rs:533-1118` |
| Each output field equals the patch value or the current value | `protocol` `PromptPatch`/`ContextPatch`/`ContextDocumentPatch::into_mutation` | (no tests today) |
| Parse is idempotent; spellings sharing a source key agree; refs match git's `check-ref-format` rules | `domain` `SourceUrl::parse`, `GitReference::parse` | parts of the URL/reference tables (hostile-URL corpus stays) |
| Stripped output reads as `None`, a refusal means `Unreadable`, the body is kept | `harnesses` `strip_capabilities`/`read_capabilities` | hand lists at `capabilities.rs:844, 935, 1012` |
| No two admitted names fold equal; limits monotonic | `harnesses` `EntryChecks::admit` | — |
| Text ↔ milliseconds round-trip | `storage` `timestamp_ms`/`timestamp_text` | `timestamps.rs` examples |
| Pages concatenate to the full list; ranks ascending; length bounded | `apps/cli` `calls::window` | paging loops in `cli.rs` |
| Frame, etag and id round-trips | `protocol` frames, etags, `LibraryId` | single examples in `wire.rs`, `ids.rs` |
| Identity, associativity, stronger acceptance wins | `desktop-features` `PageUpdate::then` | `paged_query_collection_tests.rs:99` |
| Result in bounds, `None` exactly when out of range | `ListMove::target`, `roving_focus::next_index` | two example tests |
| Monotonic in elapsed time; future reads as now | `relative_time::ago` | — |
| Any one-byte or mode flip is refused | `UpstreamSnapshot::verify` | — |
| Parse ∘ render is identity | `spec_parity_tests/golden.rs` `parse_golden`/`render_golden` | (no tests today) |
| `0 ≤ low ≤ p ≤ high ≤ 100`; sign test symmetric | `engine` `statistics::wilson`, sign test | — |
| Full scan wins; merge order irrelevant | `ActivityScanRequest::merge` | — |
| A larger estimate is never allowed where a smaller one was refused | `runtime` `check_budget` | — |
| Round-trip for any tokens | `Credential::to_stored`/`from_stored` | — |

Check: each property passes at 1,024 cases once locally before landing at the default count.

## Phase 9: Coverage gaps

New tests for behaviour nothing checks today, each matching its error exactly:

- MCP `save`: the `off` refusals, `if_match` without a slug, `project` on an update, `from_path`
  with a slug or for a non-resource kind (unit level, P7.3's fake).
- `apps/cli` `commands.rs`/`transport.rs`: missing or unreadable `--file`, `format()` parsing.
- OpenCode database held locked → `SourceUnreadable` (injectable busy timeout).
- Unreadable transcript during an activity scan; apply into a read-only install folder.
- IPC oversized frame and `max_connections` refusal.
- Source member cap in library-backend (`upstream.rs:269, 989`).
- `committed_results` with one bad element, a truncated file, duplicate records.
- Concurrent `HeadCache::loaded` and `record_spend`.
- `debounce` `cancel`.
- Usage view: first-load failure is never the empty state; retry clicks `usage-retry`.
- Verify scenarios for the four states on search, setup, settings and evals; `refresh-failed`
  on Resources.
- A golden for revision IDs (P7.1).

## Order and size

| Phase | Depends on | Production change | Lines | Test fns |
|---|---|---|---|---|
| P0 | — | none | +600 | 0 |
| P1 | P0 | none | −3,300 | 0 |
| P2 | P0 | injectable waits only | ±0 | +5 (splits) |
| P3 | — | UI, accessibility | −900 | 0 |
| P4 | P1.1 | shell | −450 | 0 |
| P5 | P1.3, P1.4 | backend, storage | −1,100 | 0 |
| P6 | P1.5–P1.7 | engine, protocol, CLI, runtime | −800 | 0 |
| P7 | P2 | none | −1,000 | −80, +30 (splits) |
| P8 | P0.2, P7 | none | +500 | +18 properties, −20 examples |
| P9 | P7.3 | none | +600 | +25 |

P3 to P6 can run in any order after their P1 dependency, except P6.4's typed requests, which
wait for P7.3. Run `cargo xtask verify --full` once at the end of each phase.
