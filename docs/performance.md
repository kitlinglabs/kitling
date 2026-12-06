# Performance workflow

`cargo xtask perf` produces typed, fixture-only evidence. It never accepts a live Library root, and every result records scenario, cache state, fixture dimensions, and machine provenance so incompatible measurements cannot be compared as regressions.

## Scenarios

| Question | Scenario | Evidence | Rule |
| --- | --- | --- | --- |
| Did native discovery change? | `discovery` | `performance.json` plus fixture digest | Compare only the same fixture, cache state, and environment. |
| What does an unprimed source observation cost? | `first-observation` | `performance.json` plus fixture digest | Includes the first sample; not proof of OS-cache coldness. |
| What does one invalidated bundle recheck cost? | `source-recheck` | Primed observations, fixture digest, 30 samples | Measures the source observation path only (no watcher delay, adoption, delivery, or rendering). Use `warm_app`. |
| Can a native profiler record startup? | `native-startup` | `performance.json` with preflight | `tool_unavailable` is retained, never promoted as timing. |
| Did the packaged binary grow? | `size` | `size.json` | Compare only the same machine, toolchain, and profile. |

    cargo xtask perf list
    cargo xtask perf recommend --scenario discovery --json

`discovery` and `source-recheck` record 30 samples after one excluded warm-up; `first-observation` records 30 samples with no warm-up. Setup is outside the measured operation. Native interaction timing is reported separately from these headless scenarios.

Criterion benches measure isolated operations and do not replace a scenario result:

    cargo bench --locked -p harnesses --bench discovery -- --noplot
    cargo bench --locked -p library-backend --bench sqlite_library -- --noplot
    cargo bench --locked -p library-backend --bench sqlite_library receipt_publication -- \
      --sample-size 30 --warm-up-time 1 --measurement-time 2 --noplot
    cargo test --locked -p runtime scheduling::

For correlated debug output, use the `RUST_LOG` recipe in [observability.md](observability.md#reproducing-an-issue). Raw logs contain paths and identifiers; publish only sanitized aggregates.

## Fixtures

Manifests live in `xtask/performance/manifests/`. Generation is deterministic from manifest and seed. Create fixtures only under a disposable root:

    cargo xtask perf fixture create \
      --manifest xtask/performance/manifests/small.json \
      --output /private/tmp/kitling-perf/small
    cargo xtask perf fixture validate \
      --manifest xtask/performance/manifests/small.json \
      --root /private/tmp/kitling-perf/small

For incremental runs, mutate a regular file inside the fixture. The emitted digest identifies the comparison:

    cargo xtask perf fixture mutate \
      --manifest xtask/performance/manifests/small.json \
      --root /private/tmp/kitling-perf/small \
      --path .cursor/skills/fanout-0000/performance-fixture-0000/SKILL.md \
      --mutation-id edit-1

Validation checks counts, dimensions, byte sizes, digest, and symlink and regular-file boundaries without printing names or contents. The runner rejects `workspace.db`, `.kitling-library.lock`, and other live-library roots.

## Run, compare, promote

Declare the cache state on every run:

    cargo xtask perf run \
      --scenario discovery \
      --fixture /private/tmp/kitling-perf/small \
      --output /private/tmp/kitling-perf/results/b1-discovery \
      --cache-state warm_fs \
      --json

Artifacts are immutable. An `ok` artifact must contain its scenario's metric; a `tool_unavailable` artifact must contain none. A missing metric is invalid evidence, never a pass.

    cargo xtask perf verify \
      --artifact /private/tmp/kitling-perf/results/b1-discovery/result.json \
      --baseline /private/tmp/kitling-perf/results/baselines/b0-discovery.json \
      --json
    cargo xtask perf diagnose --artifact <result.json>
    cargo xtask perf explain --artifact <result.json>

Comparison outcomes: `incompatible`, `environment_mismatch`, `missing_metric`, `regression`, `improvement`, `pass`. A p95 increase above the provisional 5% noise band is a regression.

    cargo xtask perf baseline promote \
      --artifact /private/tmp/kitling-perf/results/b0-discovery/result.json \
      --name b0-discovery

Promotion is explicit and one-way. Never promote `tool_unavailable`, runtime-error, missing-metric, or environment-mismatched artifacts. If a regression is accepted, record that beside the package and keep the prior baseline.

## Cache states

Cache state is part of the comparison key; never mix states in one series.

| State | Setup | Allowed claim |
| --- | --- | --- |
| `cold` | New fixture root, cleared app and library state; record what could not be cleared | Cold-fixture only; not OS-cache cold unless the OS cache was controlled |
| `warm_fs` | Same validated fixture, one explicit warm-up | Filesystem-warm, same digest |
| `warm_app` | App warmed without changing fixture contents; record launch arguments | App-warm native evidence |
| `incremental` | Documented mutation of a prior fixture, new digest recorded | Incremental only; never against a full scan |

The runner does not flush macOS caches. If a state cannot be established, note `unknown` and do not promote.

## Native macOS profiling

    cargo xtask perf run \
      --scenario native-startup \
      --fixture /private/tmp/kitling-perf/small \
      --output /private/tmp/kitling-perf/results/native \
      --app target/Kitling.app \
      --duration-ms 10000 \
      --cache-state warm_app \
      --json

- The runner preflights xctrace and the template, resolves `CFBundleExecutable` for `.app` targets, passes `--data-dir <fixture>`, and gives the launched app `KITLING_HARNESS_HOME=<fixture>` through xctrace's own `--env` (before `--launch`, which must come last), with a runner-owned fixture copy so the profiled app cannot touch a real Library or Harness home.
- The native-startup scenario runs headless; there is no GUI-assisted mode.
- A recording that outlives its time limit plus the runner's grace fails as `native_record_timeout`. The runner first interrupts xctrace (SIGINT) so it finalizes the trace, and kills it only if it is still running 15 seconds later.
- xctrace does not stop the app it launched, and the app never quits on its own. Once the recording ends, however it ended (and on any early error), the runner finds the app by the run's unique ledger path in its argv, sends SIGTERM, and SIGKILL if it is still running 5 seconds later, before the fixture copy is deleted. The `native_app_terminated` event records how: `completed` on SIGTERM, `timed_out` when it needed SIGKILL, `unavailable` when the app had already exited, `failed` when it could not be stopped.
- Profiler output is suppressed and raw traces stay local. Results carry privacy-safe diagnostic events only.
- App lifecycle timings come from an opt-in JSONL ledger imported as `app_milestones`. `window_requested` → `window_platform_ready` is the platform window and its renderer; `window_platform_ready` → `window_root_created` is the shell's construction. `after_content_frame` is the first promotable content-frame milestone; `after_setup_ready_frame` measures fresh-Library setup through the ready screen. An absent ledger is incomplete evidence, not zero.
- The app emits no native signposts; the ledger is the only source of app milestones.

Setup budget: the ignored storage test `real_home_automatic_adoption_smoke` adopts native folders into a temporary Library. `KITLING_SETUP_MAX_SECONDS=5` enforces the discovery-and-import budget; `KITLING_ADOPTION_PROBE_BATCH_SIZE` overrides the batch size. It does not measure rendering. Measure budgets with optimized release builds only.

## Interaction timing

The ledger also records what a person does in the Library, so the delay between an action and the frame that shows it can be read by hand. Run a release build against an empty disposable Library and its own Harness home, then use the app:

    mkdir -p /private/tmp/kitling-perf/home /private/tmp/kitling-perf/library
    KITLING_HARNESS_HOME=/private/tmp/kitling-perf/home \
    RUST_LOG=runtime=debug \
    target/release/kitling-desktop \
      --data-dir /private/tmp/kitling-perf/library \
      --performance-output /private/tmp/kitling-perf/interactions.jsonl

| Interaction | From | To |
| --- | --- | --- |
| Add or remove a Resource | `resource_mutation_submitted` | the next `page_frame` |
| Time in the write lane | `resource_mutation_start` | `resource_mutation_end` |
| Type in the Library's search field | `query_edited` | the next `page_frame` |

`elapsed_ns` on each line is the time since launch. `page_frame` is recorded at the start of the frame after the page was drawn, so these delays can read up to one frame high. A `created Resource delivery finished` debug log gives the Harness delivery part of a create, in `elapsed_us`; the rest of the write lane's time is the commit. These are local readings, not comparable evidence: the runner's scenarios do not drive the UI.

The `dev-fps` feature adds a frame-rate overlay for watching dropped frames during the same run.

## Library-copy timing runs

`cargo xtask verify --library-copy <library> --adhoc <scenario.json> --runs 5 --release` runs
one scenario on fresh copies of a real Library inside the verify sandbox (how the copy is
made safe: [agent-verification.md](agent-verification.md#library-copies---library-copy)). Each
run writes the app's ledger to `<run>/performance.jsonl`, with the native watcher on the
sandbox's folders, and the report (`target/verify/library-copy-<time>/report.json`) reads it
per run and gives each measure's median and slowest across the runs:

| Measure | From | To |
| --- | --- | --- |
| `click_to_sheet_ready` | first `delete_sheet_requested` (Delete, a bulk Delete, or Remove › Delete N everywhere asked for its sheet) | the next `delete_sheet_ready`: every member of the sheet has its first plan answer, so Delete can be pressed |
| `click_to_result` | first `resource_mutation_submitted` (any mutation a window submits) | the next `change_shown`: the window's views first hold the change's expected result, drawn by the frame that follows (its Resources gone from the Library list and Settings › Sources, or every listed one off or on) |
| `click_to_committed` | first `resource_mutation_submitted` | the last `resource_mutation_end` |
| `committed_to_sources` | the last `resource_mutation_end` | the next `sources_current` (a window's sources read again) |
| `committed_to_page` | the last `resource_mutation_end` | the next `page_accepted` (a window took in the Library page read again) |
| `writes_total`, `write_median` | each `resource_mutation_start` | its `resource_mutation_end` |
| `gap_between_writes_median` | one write's `resource_mutation_end` | the next write's `resource_mutation_start` |
| `mutation_commit_total` | `mutation_commit_start` (the coordinator's command) | `mutation_commit_end` |
| `attention_recount_total` | `attention_recount_start` | `attention_recount_end` |
| `source_references_after_commit_total` | `source_references_after_commit_start` (the git sources cache rewritten) | its end |
| `mutation_publication_total` | `mutation_publication_start` (the supervisor publishing a commit) | its end |

`mutation_commit`, `attention_recount`, and `source_references_after_commit` are
`runtime::timing` steps, which the app's Diagnostics port forwards to the ledger; without a
ledger they are debug lines under `kitling.performance`. The ledger also times every lane job
(`page_query`, `resource_read`, `revisions_read`, `deletion_plans_read`,
`harness_reconciliation`, `automatic_harness_mutation`, `resource_mutation`, `lane_work` for
the rest), the query-store reads (`sources_read`, `harness_plugins_read`,
`library_skills_read`), `waiting_approvals_read`, and each mailbox delivery a window applies
(`library_delivery`, with its `status_delivery`), so a gap between two milestones can be
read as the work that filled it. The runner schedules tasks deterministically on one thread
(GPUI's test dispatcher), so a write, the reads it starts and the frames around it run in
turn rather than at once: background work the app runs beside the foreground delays the
next milestone here, and `click_to_result` includes the work queued before that frame was
drawn, an upper bound of what a person waits. The copy's snapshot, its shots, and its
report name the person's Resources: they stay local.

## Size reports

    KITLING_PERF_PROFILE=release cargo xtask size report \
      --binary target/Kitling.app/Contents/MacOS/Kitling \
      --package target/Kitling.app \
      --output /private/tmp/kitling-perf/size-release
    cargo xtask size verify \
      --report /private/tmp/kitling-perf/size-release/size.json \
      --baseline /private/tmp/kitling-perf/size-baseline/size.json
    cargo xtask size explain --report /private/tmp/kitling-perf/size-release/size.json

Reports split the executable, bundle, `Contents/MacOS`, `Contents/Resources` (children labelled by opaque ordinal), `Info.plist`, and optional `_CodeSignature` and dSYM, with dSYM UUID match status. Compare only reports with matching schema, OS, hardware, toolchain, GPUI revision (`gpui-pre-<version>+gpui-component-<rev>`, or `KITLING_GPUI_REVISION` when set; perf reports record the same value), profile, and architecture. Growth above 256 KiB or 3% is a regression; missing or new components are incompatible.

## B0, B1, B2 evidence packages

`B0` is the pre-change checkpoint, `B1` follows approved performance changes, `B2` follows architecture changes. Package each stage into the same output root:

    cargo xtask size evidence \
      --stage B1 \
      --scenario discovery \
      --cache-state warm_fs \
      --size-report /private/tmp/kitling-perf/size-release/size.json \
      --performance-artifact /private/tmp/kitling-perf/results/b1-discovery/result.json \
      --output /private/tmp/kitling-perf/evidence

This writes `evidence/b1/discovery/warm_fs/<comparison-key>/{evidence.json,size.json,performance.json}`. The generated `evidence.json` is the authoritative index; do not reconstruct it from terminal output. Packaging refuses mismatched scenario or cache state, missing fields, or an existing destination. A `tool_unavailable` native package is valid but has `promotion_eligible: false`.

Retention: non-promoted packages 90 days; promoted baselines for the release branch lifetime plus 180 days; raw native traces 14 days, or 90 days when attached to an incident or baseline. Never retain a live Library, workspace database, prompt text, account ID, or unredacted fixture path.

## Exit codes and gates

`0` success, `2` invalid arguments or fixture, `3` incompatible comparison, `4` measured regression, `5` required native tool unavailable, `6` artifact validation or provenance failure, `7` runtime failure.

    cargo test --locked -p xtask
    cargo clippy --locked -p xtask --all-targets -- -D warnings
    cargo fmt --all -- --check
    git diff --check

Timing claims require release-like binaries, repeatable samples, complete provenance, and compatible B0/B1/B2 packages.
