# Testing

How tests are written here, so the suite stays fast and every test can fail for a reason.

## What a test is for

- Test behaviour through the public API of the module or crate. A test that breaks when the code
  is refactored without changing behaviour is a cost, not protection.
- Assert the outcome exactly. A refusal names its error: match the variant or code
  (`assert!(matches!(result, Err(Error::Refused { .. })), "{result:?}")`), never `is_err()`
  alone, which also passes when the call fails for the wrong reason. Likewise `is_ok()` /
  `is_some()` / `!is_empty()` only when the value itself does not matter.
- Don't test what cannot fail usefully: a constant compared with its own literal, a match arm
  restated arm by arm, a one-line setter, a derived trait, or std and third-party behaviour.
- Pin UI copy once, where a function builds it: the presenter's test, or the test of the
  function that formats it. View and end-to-end tests check roles, presence, and wiring, and
  compare a label with the constant or presenter output rather than repeating the literal. A
  constant compared with its own literal is not a test.
- Copy-pasted tests that differ only in input become one table. Keep every case. Cheap cases
  share one test; slow cases (windows, temporary Libraries, processes, crash sweeps) are generated
  one test per case (see Speed).
- Invariants over many inputs (round-trips, parsers, ordering, bounds, model-based state
  machines) are property tests with `proptest`. Name each property after its invariant, keep the
  default case count low (`PROPTEST_CASES`), and keep example tests only for cases that document
  a specific bug.
- A test that needs a tool (git) or a privilege (an unreadable folder) fails when the tool is
  missing; it never returns `Ok(())` early. Inject the fault instead of relying on the
  environment where you can. Locally, `KITLING_TESTS_ALLOW_MISSING_GIT=1` lets the runtime tests
  that need a real git (2.48.1 or later) pass without running when it is missing or too old
  (each prints why); CI never sets it.
- A test named for a claim checks that claim. "Deduplicates shared parents" asserts no path is
  watched twice; a test that ends in `Ok(())` without an assertion proves only that nothing
  panicked.

## Routes that read data

Every route view that reads data has a test for each of these transitions, asserting on the rendered
nodes, not only on the view's fields:

- **A failed refresh keeps the content.** Content shown, a re-read fails: the content is still
  drawn, with an inline refresh-failed status and its retry, and no full-page error.
- **Retrying clears the error.** A first load fails, then a new read begins: the error is gone
  and the loading state is drawn.
- **A first-load failure is never an empty state.** Nothing loaded and the read fails: the
  error state with its retry, never "No … yet".
- **Busy does not surface.** Busy answers are retried quietly (advance the test clock past the
  backoff, never sleep): no error or retry is drawn after any step while it recovers, and only a
  read still busy past the backoff becomes an error.

The route's `verify_scenarios.rs` covers canonical visual states end to end; put new behavioral
and edge-case coverage in fast `#[gpui::test]` route/presenter tests rather than adding one-off
`Seed` variants to `apps/desktop/src/verify_app.rs` (see [agent-verification.md](agent-verification.md#faults)).

## Keep these, even when they look repetitive

Crash and durability matrices, sandbox and confinement tests, golden wire formats
(`crates/protocol/tests/golden`), the `trust_flags` corpus, stale-completion and reopen races,
and accessibility and Tab-order tests. Make them faster, never smaller in coverage.

## Speed

The suite runs under `cargo nextest`, one process per test, so total work divided by cores is
the floor for wall time.

- **Durability.** On macOS, `File::sync_all` is a full device flush (`F_FULLFSYNC`), which
  serialises every parallel test on the drive. Debug builds started by cargo
  (`KITLING_TEST_RELAXED_DURABILITY=1` in `.cargo/config.toml`) use a plain `fsync` at those
  sites and at the phase barriers (`F_BARRIERFSYNC`) instead (`storage::durability`, harnesses
  `filesystem::confinement`). Crash tests inject
  crashes as panics, so none of them depend on the device flush. New code that flushes the
  device goes through those helpers. Release builds always flush.
- **No real waiting.** Use GPUI's test clock (`advance_clock`, `run_until_parked`), an injected
  `now`, or an injected limit or budget instead of `thread::sleep` and wall-clock polling. A limit
  test injects a small limit (`GitLimits`, `BundleLimits`, `UpdateCheckLimiter`) instead of writing
  thousands of files or making dozens of requests.
- **Split serial matrices.** A loop over cases inside one test can't be scheduled in parallel.
  Generate one test per case with a small `macro_rules!`, as the harnesses crash sweeps and the
  per-route scenario tests do, and add a guard test so no case silently drops out.
- **Sweep only reachable points.** A step sweep stops once the operation completes within the
  swept ticks; a crash sweep crashes only at points the run actually reached
  (`crash::REACHED`).
- **Native watchers** (`Watching::Native`) only in the tests that need real FSEvents; they run in
  nextest's `native-watch` group (`.config/nextest.toml`). Everything else uses
  `Watching::Inert`.
- **One integration-test binary per crate** (`tests/integration/main.rs` with modules). Each
  extra `tests/*.rs` file is another crate to compile and link.
- **No debug info in workspace crates** (`[profile.dev]` in `Cargo.toml`). With it, macOS runs
  `dsymutil` on every test-binary link: 60 s of a 100 s `desktop-features` test build. Without
  it, an edit to one `desktop-features` file rebuilds that test binary in about 12 s.
- **One build of `desktop-features` for every build that runs code.** Its `verify` feature
  includes `test-support`; `kitling`'s tests turn `verify` on, and its own need
  `--features verify` when run alone (`cargo nextest run -p desktop-features --features verify`);
  and its dev-dependencies switch on the `gpui_platform`, `storage`, and `tracing-subscriber` features
  `kitling` does, so no dependency differs either. An agent's filtered test run, the verify
  runner, and the gate's tests then reuse one library and one test binary: one route edit across
  those three builds went from 43.5 s to 8.9 s of `desktop-features` compiling (measured
  2026-11-30). Only the gate's plain-build clippy still compiles it without features, to catch
  test-only code leaking in. `cargo tree -e normal,dev -f '{p}|{f}'` shows a feature drift.
- `.config/nextest.toml` flags a test as slow after 30 s and fails tests that leak child
  processes.

## Measuring

```sh
# Summed vs wall time, and the slowest tests
NEXTEST_EXPERIMENTAL_LIBTEST_JSON=1 cargo nextest run -p <crate> --message-format libtest-json \
  > tests.jsonl
jq -s '[.[]|select(.type=="test" and .event=="ok")]|sort_by(-.exec_time)[0:10]' tests.jsonl

# Which tests actually catch bugs (on demand, never a gate; needs cargo-mutants)
cargo xtask mutants <package>          # code changed against HEAD
cargo xtask mutants <package> --all    # the whole package
```

A "missed" mutant in non-trivial code is a missing test. A test that never uniquely catches a
mutant is a deletion candidate. `cargo xtask mutants` mutates in place (a copy of the tree would
be a cold build), so run it while no other session edits the tree.
