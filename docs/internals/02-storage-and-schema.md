# Storage and schema

How the local Library stores authoritative state, enforces migrations, and defines portable boundaries.

## On-disk layout

```text
<data-root>/
  workspace.db                                 SQLite authority, FTS, revisions, receipts, ledger
  .kitling-runtime.lock                        process-lifetime ownership (RuntimeOwner)
  .kitling-library.lock                        advisory writer lock
  .kitling-operations.lock                     operation admission lock
  .kitling-authoring-transaction.json          in-flight canonical authoring journal
  resources/<resource-id>/canonical/...        verified canonical bundle
  native-capsules/<id>/{manifest.json,files/}  upstream baseline capsule (historical dir name)
  revisions/<resource>/<revision>/files/       immutable pinned revision bytes
```

- **Authoritative vs. derived:** `workspace.db` is the single authority for metadata, FTS, Project membership, native source references, Targets, receipts, revisions/heads, drafts, Prompts, Contexts, and the operation ledger. It is never copied directly between devices.
- **Plain-file canonical bundles:** Keeping canonical bundles as regular files allows metadata reads without loading full contents and independent SHA-256 verification against manifests. Hydration enforces confinement, bounds, UTF-8 entrypoints, and digest equality, rebuilding entrypoint content from disk bytes rather than cached metadata.
- **Verification cache:** Unchanged files skip rehashing only while `(path, size, mtime_ns, inode)` matches the last verified record; materialization always rehashes.
- **Per-user preferences live outside the Library:** Harness enablement, agent write policy, theme, and eval setup live in `~/Library/Application Support/Kitling/` via `runtime::preferences`, never inside `workspace.db` or portable exports.

## Schema freeze and migrations

The SQLite schema is frozen from `FIRST_RELEASED_SCHEMA_VERSION` (`v31`, frozen at [crates/storage/tests/fixtures/schemas/v31.sql](../../crates/storage/tests/fixtures/schemas/v31.sql)). Check `DATABASE_SCHEMA_VERSION` in [crates/storage/src/library_store/schema.rs](../../crates/storage/src/library_store/schema.rs) for the current version.

Rules enforced by tests and compile-time checks:

1. Never modify [schema.sql](../../crates/storage/src/library_store/schema.sql) in place without bumping `DATABASE_SCHEMA_VERSION` and adding a matching step to `MIGRATIONS` in [migrations.rs](../../crates/storage/src/library_store/migrations.rs).
2. Each migration step runs in a single `IMMEDIATE` transaction with foreign keys disabled and finishes with `PRAGMA foreign_key_check` before committing.
3. Never edit already-shipped migration steps, frozen schema snapshots (`v31.sql`), or fixture Libraries under [crates/storage/tests/fixtures/libraries/](../../crates/storage/tests/fixtures/libraries/).
4. Opening a Library written by a newer Kitling version fails closed (`newer version`) and prompts the user to update; partial or corrupt Libraries fail closed. Two exceptions: an empty database in a folder with no stored files (a first launch cut short) is set up as a new Library, and usage history is checked by the daily maintenance, which reports a damaged row, rather than at open.

## Content identity, revisions, and preconditions

- **Revision IDs:** V1 is `sha256:` over canonical JSON ([revision.rs](../../crates/domain/src/library/revision.rs)). Legacy unprefixed V0 IDs remain verifiable but are never generated for new revisions.
- **Bundle digests:** V1 is `sha256:` over a length-prefixed, path-sorted manifest ([bundle_digest.rs](../../crates/domain/src/bundle_digest.rs)). Legacy digests are never rewritten in place.
- **What makes a Revision:** Only content changes (name, description, kind, invocation, instruction placement, version, author, entrypoint, files/bundle digest, or origin). Tags, delivery receipts, and source bookkeeping are not content and leave the head Revision untouched. Revision bytes are pinned under `revisions/` before committing the database row.
- **Preconditions:** Every Resource-mutating command requires a `Precondition` (`Head` or `HeadAndBundle` when reviewed bytes matter). Timestamps are never used as concurrency guards.
- **Drafts:** Bounded local working state with monotonic generations; never revisions, sync payloads, or installation authority.

## Opening a Library

Every window and the CLI open `~/Library/Application Support/Kitling/Library` unless `--data-dir` or `--library` overrides it.

- **Cloud-synced folder refusal:** Any path mirrored by a file-sync service (iCloud Drive, `~/Library/CloudStorage`, `~/Dropbox`) is refused before writing, because file sync uploads SQLite databases and their WAL files separately and corrupts them.
- **Index-first open:** Acquire `RuntimeOwner` → open/validate SQLite and Library UUID (refusing copied duplicates of an already-registered Library) → promote interrupted ledger operations to `recovery-required` once → finish only unambiguous authoring/delivery transactions, and close the ledger operations with nothing left to decide → publish a lightweight status projection while bundles load lazily.
- **Failure UI:** An unopenable Library replaces the window with a cause-specific recovery screen; **Start a new Library** moves the old folder aside rather than deleting it.

## Portable packages

Portable packages (`.kitling-library` gzipped tar archives) are an explicit import/export boundary ([crates/storage](../../crates/storage/src/lib.rs)):

- **Carried:** Resources, full revision history and heads, followed upstream sources at their Pins with baseline capsules, and followed marketplaces (`state.json` exists only inside a package).
- **Excluded:** Targets, receipts, Projects, machine-local trust/approvals/declines, delivery exclusions, usage history, eval runs, local paths, and secrets.
- **Compatibility:** Importing supports current and older supported package versions (e.g. v5 Resources-only packages), refuses packages from newer Kitling versions, and imports only into a fresh, empty Library.
