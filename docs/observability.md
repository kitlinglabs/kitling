# Developer observability

A failed action must be traceable from trigger through admission, execution, persistence, and publication. This is developer infrastructure; no diagnostic panel or technical error details appear in the customer UI.

## Ownership

The supervisor owns workflow correlation, the engine owns operation lifecycle, Harness and storage adapters own failure context at the source, and application infrastructure owns log sinks. Do not add a second operation ledger.

## Error and level rules

- Keep typed errors and `Error::source()` chains across backend boundaries; convert to customer copy only in presentation. A temporary lock failure must not become an invalid-Library error. Storage wraps domain and contract validation in `LibraryError::Validation` with its source retained.
- Levels: unexpected result variants and integrity failures are `error`; expected operational failures (partial or failed checks, incomplete discovery, adoption failures, capacity `blocked`) are `warn`; success, cancellation, supersession, and discarded work are `debug`.
- Log failures while the operation span is still active, once, at the layer that owns the context. Do not repeat a warning at successive layers.
- Never log resource contents, prompts, credentials, response contents, or complete command payloads. Local technical logs may contain paths and identifiers.

## Spans and correlation

| Span | Fields and behavior |
| --- | --- |
| `library.operation` | Operation UUID, sequence, generation, kind, execution class, Library. Backend failures are emitted before it ends. Rejected admission has no operation UUID and relies on the enclosing request or work span. |
| `supervisor.work` | Batch identity, execution class, request count, queue age. Batches are root spans with a `follows_from` link to the admission context. Response publication records `delivered` or `receiver_closed` at debug. |
| `library.writer_lock` | Debug span for acquisition attempts and held lock lifetime, correlated with the parent operation. |

Observation requests carry UUIDs and trigger names (startup, refresh, source check, activity, filesystem change, automatic catch-up). Debug admission events join coalesced request IDs to the batch ID. The JSON file layer keeps span fields but does not serialize `follows_from` edges.

The performance ledger is for timing analysis only (see [performance.md](performance.md)); durable operation records are for mutation recovery. Neither is a troubleshooting log.

## Local capture

| Setting | Value |
| --- | --- |
| Filter | `RUST_LOG`, applied to both layers; defaults in [logging.rs](../apps/desktop/src/infrastructure/logging.rs) |
| Log directory | `~/Library/Logs/Kitling`, overridden by `KITLING_LOG_DIR` |
| Current file | `kitling.log`, with rotated `.1` to `.3` |
| Color | Terminal only, when `NO_COLOR` is unset or empty |

Rotation size, file count, record cap, and queue depth are constants in [logging.rs](../apps/desktop/src/infrastructure/logging.rs).

- Stderr shows UTC time, level, target, message and fields, and the nearest Harness target. The file layer writes JSON lines with typed fields, targets, thread IDs, and span context.
- Oversized records are replaced with valid JSON containing `truncated=true`, the original byte count, and a bounded preview.
- The background queue drops records rather than blocking; drop counts and write or flush failures are reported on stderr.
- A directory lock gives one process exclusive capture; a second writer falls back to stderr. Files are owner-only on Unix. The log directory never participates in Library watching or recovery.
- Each startup records a session UUID, process ID, package version, and build profile. The same UUID is written to the session marker (`session` in Kitling's support folder) at launch and removed on clean shutdown; a marker left behind means that session didn't quit cleanly, and the next launch offers once, in the Library, to report it with that session's lines (from its `Kitling logging initialized` record to the next one). The panic hook also synchronously writes panic location and thread name (never the panic payload) to a sibling `session.panic` file so panics that abort before the async log thread flushes still appear as `Last error:` on the next launch; clean quit removes both files.
- A shared `ShutdownDrain` barrier coordinates background quit drains (`ApplicationSupervisor`, `PreferenceWriter`, and `EvalRuns`) before the `CleanShutdownGuard` removes the session marker and flushes the logging guard. Even if a slow background drain hits GPUI's `SHUTDOWN_TIMEOUT`, the guard still clears the marker (unless panicking) and flushes logs so slow drains do not trigger false crash reports. `SIGINT` and `SIGTERM` route through GPUI's normal quit path (a second signal exits immediately); forced termination (`SIGKILL`) cannot guarantee capture.
- There is no automatic upload. About › Help › Save logs writes the files modified in the last 3 days to `~/Downloads/Kitling-logs-<date>.zip`, and Report a problem shows the last 200 lines before the person sends them; both pass every line through `desktop_app::help::redact` (home as `~`, URL userinfo, bearer and GitHub tokens, and `authorization`, `token`, `secret`, `password`, `api_key` values). Redaction is a safety net, not a licence: the rules above still hold, and raw logs are still worth reviewing before sharing.

## Reproducing an issue

    RUST_LOG=warn,kitling=debug,desktop_app=debug,desktop_features=debug,library_backend=debug,runtime=debug,engine=debug,storage=debug,harnesses=debug

Use a disposable Library, isolated Harness homes (`KITLING_HARNESS_HOME`), and a fresh `KITLING_LOG_DIR`. `--data-dir` alone does not isolate Harness discovery or delivery.

## Tests

    cargo test --locked -p kitling --bin kitling-desktop logging::tests::

These cover rotation, exclusive capture, private files, symlink rejection, background draining, span context retention, queue saturation, write-failure recovery, and initialization and shutdown fallback, all with temporary paths.

## Open work

- Terminal outcomes that distinguish success, partial completion, failure, blocked work, cancellation, and supersession, with persistent failures diagnosable without noise and recovery observable.
- An audit of error chains and structured fields across discovery, adoption, delivery, usage, storage, watchers, and startup.
- Capture-based tests proving default-level failures carry actionable context and operation identity for contention, incomplete discovery, failed adoption, plan limits, unavailable capture destinations, and privacy constraints.
