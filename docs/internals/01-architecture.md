# Architecture

Kitling is a native macOS app (Rust + GPUI) and companion `kitling` CLI / MCP server. It keeps one local Library of canonical Resources and compiles them into native files for each enabled AI harness.

Shared terminology lives in [00 · Glossary](./00-glossary.md). Subsystem invariants live beside this file:

- [02 · Storage and schema](./02-storage-and-schema.md)
- [03 · Delivery and harnesses](./03-delivery-and-harnesses.md)
- [04 · Sources and trust](./04-sources-and-trust.md)
- [05 · Evals](./05-evals.md)
- [Design system](./design-system.md)

## Product model

Kitling is a **canonical library plus a native compiler**, not a dotfile synchronizer.

```text
portable Resource intent (canonical bundle)
        ↓  HarnessSpec + FormatCodec
harness-specific Target artifact
        ↓
Installation receipt + runtime observation
```

Core ownership invariants:

- **Canonical bytes are the sole compile input.** Upstream capsules, rendered Target artifacts, and receipts are derived or machine-local data.
- **Discovery is strictly read-only.** Native source files are never modified by discovery, adoption, or refresh.
- **Receipts are the sole write/removal authority.** Kitling tracks a Target only when an Installation receipt records it. Native presence and Kitling management are separate facts.
- **Single source of truth for active non-excluded Targets.** Delivered copies mirror the Library's head version backed by Revision history; differing harness copies are saved into Version history before syncing rather than silently lost.
- **Machine-local state never crosses portability boundaries.** Generated artifacts, paths, approvals, secrets, usage sessions, eval transcripts, and runtime caches never enter portable exports or sync payloads.

## Crates and dependency direction

| Crate | Owns | Must not own |
| --- | --- | --- |
| `crates/domain` | Wire models, validated identifiers, revision/bundle digests, `Precondition`, and pure reconciliation rules | Filesystem, transactions, or GPUI |
| `crates/engine` | Declarative command table ([commands.rs](../../crates/engine/src/commands.rs)), `LibraryCoordinator`, generations, cancellation, ports, and domain policy | `storage`, `harnesses`, or GPUI |
| `crates/storage` | SQLite authority & FTS index, canonical & revision bundles, drafts, Prompts, Contexts, receipts, operation ledger, recovery, and portable packages | Harness I/O/rules, native compilation, UI state, or transport I/O |
| `crates/library-backend` | `SqliteLibraryBackend`: composes storage transactions with Harness delivery, deletion, adoption, and reconciliation | GPUI or transport framing |
| `crates/harnesses` | Built-in/user `HarnessSpec` TOMLs, `FormatCodec`s, discovery, capsules, rendering, fingerprints, confined atomic apply/removal, and trust flags | SQLite persistence or GPUI |
| `crates/eval-runner` | Headless trial execution for evals: allowlisted env, per-trial process groups, deadlines/cancellation, and logging stand-ins | SQLite persistence or GPUI |
| `crates/runtime` | GPUI-free `LibraryRuntime`: scheduler lanes, execution, automatic delivery, preferences, `RuntimeOwner` lock, IPC `Host`, and read APIs | GPUI or view logic |
| `crates/protocol` | `kitling.cli/1` NDJSON wire contract, handshake, DTOs, exit codes, and golden fixtures | Execution or persistence |
| `crates/desktop-ui` | Leaf UI: theme tokens (`theme.json`), measurements (`tokens.rs`), and reusable primitives ([README](../../crates/desktop-ui/README.md)) | App state, routes, shell, or product vocabulary |
| `crates/desktop-app` | Desktop application layer: sessions, query store, `ApplicationSupervisor`, pending changes, and `Host` ports | Rendering, presentation copy, or concrete adapters |
| `crates/desktop-features` | Desktop presentation: routes, shell, feature views, presenters (copy), keymap, and verify scenarios | `storage`, `harnesses`, or concrete infrastructure |
| `apps/desktop` | Composition roots (`main.rs`, `verify_app.rs`) and concrete adapters (FSEvents, Keychain, HTTP account client, files) | Domain or rendering policy |
| `apps/cli` | `kitling` CLI and `kitling mcp` stdio server | Library logic (builds protocol requests only) |
| `xtask` | macOS bundling/packaging, catalog signing, fixtures, arch/refusal/skill checks, perf, and visual verification | Runtime behavior |
| `crates/gpui-verify` | Development only: runs verify scenarios offscreen and captures screenshots, for any GPUI app ([README](../../crates/gpui-verify/README.md)) | Anything of Kitling's, or a place in a release build |
| `crates/gpui-verify-xtask` | Development only: the `cargo xtask verify` orchestrator (selection, sandbox, gates, report), configured by `xtask` | Anything of Kitling's |
| `crates/bombadil-gpui` | Development only: drives a GPUI app for `kitling-bombadil` sessions and property-based fuzzing | Anything of Kitling's, or a place in a release build |

```mermaid
flowchart TD
  desktop[apps/desktop] --> features[crates/desktop-features] & app[crates/desktop-app] & runtime
  features --> app & desktopui[crates/desktop-ui] & runtime & protocol & engine & domain
  app --> runtime & engine & domain
  cli[apps/cli] --> runtime & evalrunner[crates/eval-runner] & protocol & storage & harnesses & engine & domain
  xtask --> runtime & storage & harnesses & domain
  runtime --> protocol & backend[crates/library-backend] & evalrunner & storage & harnesses & engine & domain
  backend --> storage & harnesses & engine & domain
  evalrunner --> harnesses & engine & domain
  protocol --> engine & domain
  storage --> engine & domain
  harnesses --> engine & domain
  engine --> domain
```

`cargo xtask arch` enforces inward dependency rules across the workspace, and that production code does not name built-in harnesses outside a few files that do so by design (both ratcheted by [xtask/arch-allowlist.toml](../../xtask/arch-allowlist.toml)).

### Desktop four-layer rule

- `desktop-ui` depends on nothing of the app.
- `desktop-app` owns sessions, query cache, and `ApplicationSupervisor`; it never renders (`desktop-ui`) and never names presentation or concrete adapters.
- `desktop-features` reads `desktop-app` state and `engine`/`runtime` read models; it never imports `storage`, `harnesses`, or infrastructure adapters.
- `apps/desktop` wires concrete adapters (`main.rs` for production, `verify_app.rs` for the verify sandbox).

Inside `desktop-features`, a route's workflows are their own entities (`InstallFlow`, `DiscoverFlow`, `PublishFlow`). Each owns its sheets and state and reads the window's open Library through `shell::library_link::LibraryLink`, never through the Library session controller. Discover (`routes/discover`) never imports the Library route (`routes/library`); `cargo xtask arch` checks it outside tests.

GPUI and `gpui-component` are vendored under `patches/` with documented local patches ([gpui-pre](../../patches/gpui-pre/README.md), [gpui-component](../../patches/gpui-component/README.md)).

## Process, scheduler, and IPC model

```text
Kitling (desktop process)
├── MenuBarHost (status item, notifications, thermal gating)
├── ApplicationSupervisor
│   ├── HarnessConfiguration + HarnessRegistry (built-in + user TOML specs)
│   ├── LibraryRegistry (per open Library: OwnerGuard + LibraryRuntime + watch task)
│   └── IpcServer (<support>/run/kitling.sock) → Host per Library
├── AccountRuntime
└── On-demand GPUI windows (LibrarySession per window)

kitling (CLI / MCP process) → desktop socket when served, else in-process LibraryRuntime
```

- **Four execution lanes:** `LibraryRuntime` runs separate SQLite connections for **interactive reads**, **serialized writes** (single FIFO; bulk actions such as multi-delete or turn-off submit as one entry), and **background maintenance**, plus a dedicated **eval lane** (one active eval run per Library).
- **Non-blocking foreground:** Library, watcher, preference persistence, and harness filesystem I/O never run on GPUI's foreground executor. Generations and write epochs prevent stale maintenance reads from overwriting newer published writes.
- **Project folders open off the lanes:** macOS can hold the first open of a folder until the person answers its privacy prompt, so only `engine::folder_access` opens a Project's folder first, on a thread of its own. Until it opens the Project is *waiting*: anything that would open what lies in it calls `refuse_waiting`, and nothing is removed, untracked, or marked missing for it. A link in a harness folder or a git worktree can lead into `~/Documents`, `~/Desktop` or `~/Downloads` where no Project is: `refuse_waiting` then opens that one of the three first, the same way, and discovery skips the link quietly until it answers. Each `LibraryRuntime` refreshes when a folder answers, and scans the harness folders again when a link led there.
- **Single writer across processes:** `RuntimeOwner` holds an advisory exclusive lock (`<root>/.kitling-runtime.lock`) before creating or opening a database. If the desktop serves the Library, `kitling` routes through the private Unix socket (`0600` in a `0700` dir); otherwise the CLI acquires `RuntimeOwner` in process (or exits `5` if busy).
- **Actor enforcement:** Every ledger row records `app`, `cli:<name>`, or `agent:<name>`. Socket clients can never act as `app` and may only narrow their session actor. Trust grants (`Access::Trust`) are refused for `agent:*` callers under every write setting and routed to explicit user approval in the app for `cli:*` callers.
- **Optimistic UI state (`PendingChanges`):** Resource mutations (delete, turn off/on, keep, edit) are admitted atomically in `desktop-app` (`PendingChanges`), projected across every open window on the next frame, and settled once post-commit queries catch up—or rolled back cleanly on failure.

## Durability and safety invariants

- **One writer at a time:** Process-level `.kitling-runtime.lock` plus internal `.kitling-library.lock`; target apply/removal holds the same `LibraryWriteSession` as its receipt write.
- **No silent clobbers:** Canonical writes use a journaled bundle transaction bound to an expected bundle digest (`Precondition::Head` or `HeadAndBundle`).
- **Explicit durability boundaries:** Staged files and directories are `fsync`ed. The journal and the staged bundle share one barrier (`F_BARRIERFSYNC`), and the swapped bundle and pinned revision bytes each get their own before the next phase, so a crash always recovers to a whole phase (a staged folder whose journal never landed is swept by maintenance); the backup rename before the swap and the cleanup after a commit rely on the filesystem keeping renames in one folder in order (recovery finishes either). The authority commit and a harness artifact's commit end with a barrier too, not a full device flush: a power loss or kernel panic may undo the newest commits, each whole, never part of one; an app or system crash loses nothing. Each commit syncs the write-ahead log first, since a barrier orders only what was synced. Only export and a database checkpoint use a full device flush (`F_FULLFSYNC`).
- **Cross-boundary operation ledger:** Because SQLite and native harness files cannot share an atomic transaction, the operation ledger records checkpoints (`planned` → `applying` → `target-written` → `receipt-recorded` → `complete` / `failed` / `cancelled` / `recovery-required`). A refresh closes an interrupted operation whose inspection proves it finished or changed nothing, and one that changes only the Library. The rest wait in Settings → General → Interrupted changes, where the user ends each one; they do not block other changes, and native deletion never resumes automatically.
- **Confined Unix I/O:** Native writes walk from a canonicalized approved root via `openat` + `O_NOFOLLOW` and finish with `*at` syscalls (`renameat`, `unlinkat`, `linkat`, `mkdirat`, `symlinkat`). The only symlink Kitling creates or accepts is a verified final-path linked alias.
- **Inert data:** Capsules and bundled skill scripts are treated strictly as data and never executed by Kitling.

## Local and cloud invariants

Only optional account sign-in (`kitling.app`) is built today. Personal sync and future organisation libraries ([vision.md](../../vision.md)) rely on invariants kept true now:

- **Desktop ships independently:** No release depends on a cloud service; the local Library works offline with neither git nor an account.
- **Only the canonical library crosses the network:** Compilation into harness directories always stays local.
- **Globally unique, content-addressed identity:** Resource IDs and `LibraryId` are UUID v4; revisions and bundles are content digests computed in `crates/domain`.
- **Explicit portability classification:** Every new Library field is classified as portable or machine-local when added.
- **Transport-neutral protocol:** `kitling.cli/1` stays independent of Unix sockets so operations can later be served over HTTPS.

## Extending Kitling

### Adding a built-in harness

1. Add a TOML spec under [crates/harnesses/src/spec/builtin](../../crates/harnesses/src/spec/builtin) and register it in `BUILTIN_SOURCES` ([crates/harnesses/src/spec/mod.rs](../../crates/harnesses/src/spec/mod.rs)). For skills-only apps, set `skills_only = true`, `kinds = ["skill"]`, and `install_url`.
2. Add a `HarnessId` variant in [crates/domain/src/delivery/harness.rs](../../crates/domain/src/delivery/harness.rs) (`BUILT_IN` and `is_skills_only` if applicable). Exhaustive `match`es will guide adding its icon ([harness_icons.rs](../../crates/desktop-features/src/features/harness_icons.rs)). To let Kitling connect it as an MCP client, add an `[mcp_client]` table to the spec ([mcp_client.rs](../../crates/harnesses/src/spec/mcp_client.rs)); no Rust change is needed.
3. If the harness requires custom file compilation beyond declarative TOML rules, add a `FormatCodec` in [crates/harnesses/src/spec/codec.rs](../../crates/harnesses/src/spec/codec.rs).

Users can also define custom skills-only harnesses in **Settings › Harnesses › Custom harness** or by placing `~/Library/Application Support/Kitling/harnesses/<name>.toml` (`id = "custom:<name>"`).

### Adding an engine command

Follow the module doc in [crates/engine/src/commands.rs](../../crates/engine/src/commands.rs): add one row to `library_commands!` (which generates the command variant, `OperationKind`, execution class, and result family), wire its execution arm, and add a `Request` variant in [crates/protocol/src/request.rs](../../crates/protocol/src/request.rs) if exposing it to the CLI or MCP server.
