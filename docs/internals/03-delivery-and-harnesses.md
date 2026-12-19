# Delivery and harnesses

How Kitling models AI harnesses, discovers existing setups, compiles and applies native files, watches for edits, and observes usage.

## Harness specs and lifecycle

All per-harness behavior—roots, discovery layouts, install paths, frontmatter/invocation rules, supported kinds, symlink policy, and headless eval config—is declarative data in a `HarnessSpec` ([crates/harnesses/src/spec/mod.rs](../../crates/harnesses/src/spec/mod.rs)). Built-in specs live as embedded TOMLs under [crates/harnesses/src/spec/builtin](../../crates/harnesses/src/spec/builtin).

Each harness has four distinct states ([configuration.rs](../../crates/harnesses/src/configuration.rs)):

1. **Supported:** Registered in `HarnessRegistry` (never persisted).
2. **Detected:** Passive, read-only observation that the harness is installed on this Mac: its command, app bundle, or editor extension is present (stat checks only, never running it). A configuration root counts only when an environment override points at it, or for a custom spec without `[detect]`.
3. **Enabled:** The person's confirmed choice. Until Setup is confirmed, no harness of any kind is enabled, so Kitling adopts nothing from and writes nothing to harness folders; detection only pre-ticks Setup's choices (skills-only built-ins excepted). After confirmation, built-ins follow the saved choice and custom harnesses their detection. A built-in detected later is never enabled silently: it is offered once, and the offer is remembered whether accepted or not.
4. **Active:** Supported, detected, and enabled. Only active harnesses receive deep discovery, filesystem watching, plugin reads, usage scans, and automatic delivery. Losing detection pauses delivery without erasing the user's preference.

Setup confirmed with no harness chosen is **Library only**: resources stay in the Library and nothing is delivered until a harness is turned on.

Shared machinery assembles Target artifacts but never hardcodes harness paths or formats. Compatibility is always explicit (`exact`, `mapped`, `lossy`, `unsupported`). Executable scripts, hooks, MCP server configs, permissions, model/tool settings, and secrets are never treated as portable across harnesses.

## Discovery and adoption invariants

- **Bounded, confined reads:** Every bundle reader applies shared entry checks ([bundle_entries.rs](../../crates/harnesses/src/bundle_entries.rs)): UTF-8 plain path components, case/normalization collision rejection, skipping/reporting symlinks and special files, and hard size/count bounds (1,000 files, 10 MiB/file, 50 MiB/bundle).
- **Never re-adopt Kitling's own output:** Discovery suppresses Kitling transaction sidecars, receipt-tracked targets, and linked aliases by both logical and physical paths (critical because Cursor, Pi, omp, and DeepSeek read Codex's `~/.agents/skills`, and Cursor reads Claude Code's plugin folder). Adoption also re-checks that files still exist on disk before committing so concurrent deletions cannot be resurrected.
- **Instructions are global only:** Discovery adopts global user instruction files (`~/.claude/CLAUDE.md`, `AGENTS.md`, etc.) and never project-scoped or nested instruction files, which belong to their repositories. Non-empty harness override files (e.g., Codex's `AGENTS.override.md`) are surfaced as status notices and never overwritten.
- **Same-name grouping:** First-start adoption groups same-kind, same-name copies into one Resource without overwriting canonical bytes; when formats carry different metadata richness, the fullest representation seeds the canonical metadata.
- **Vanished external copies:** If a user deletes a harness's sole user-scope copy outside Kitling, Kitling adds a delivery exclusion for that target rather than silently putting it back—unless a bulk wipe looks like the harness folder itself was cleared.

## Two-phase delivery, linked installs, and removal

### Plan and apply

Every Target write is two-phase:

1. **Plan:** Renders the verified canonical bundle, inspects the Target, and emits an `InstallPlan` with exact file operations, compatibility, and expected Target fingerprint.
2. **Apply:** Re-renders and re-checks the fingerprint. Any drift returns a conflict/stale error; otherwise files are staged beside the destination, verified, journaled, swapped atomically via `openat`/`O_NOFOLLOW` + `*at` syscalls, and recorded in an Installation receipt.

Create-time delivery runs inside the create mutation (both desktop and CLI) so newly authored resources appear in active harnesses immediately, while background reconciliation catches up anything paused or newly enabled.

### Linked installs

When both Codex and Claude Code are active at user scope for a Skill or Instruction, Kitling prefers writing the Codex Target as the owner and a verified symlink alias for Claude Code (`InstallLinkedGroup`), recording both receipts together. Planning and apply revalidate roots, owner bytes, and link text, reject ancestor/nested links, and remove aliases before their owner on deletion. For Skills at both user and project scope, harnesses that natively read another active or committed folder (`user_readers` / `project_readers`, such as `.agents/skills` and `.claude/skills`) step aside so Kitling writes the fewest folders possible (and lists project-scoped copies in `.git/info/exclude`).

### Safe removal and Turn off

- **Receipt-verified removal:** Removal checks every entry against the receipt's path, digest, and mode, quarantines the artifact, and deletes only after re-verification. Added or modified files block automatic hard deletion.
- **Changed harness copies:** When deleting a Resource whose delivered copy changed in a harness, Kitling stops (`ChangedInHarness`); if the user confirms in the app, changed copies are moved to the macOS Trash rather than hard-deleted. Tracked user symlinks into external folders are unlinked without touching their target.
- **Off state:** Turning a Skill, Agent, or Command off removes Kitling's delivered copies across every harness while retaining the Resource, its revision history, evals, and tags—and suppresses delivery to any harness or Project added later.

## Harness plugins and edited copies

- **Auto-adopted plugins:** Plugins installed at user scope in Claude Code or Codex are adopted into the Library once that harness is enabled (so never before Setup is confirmed), as pinned Upstream sources (read locally from the harness's files where possible), and delivered only to the user's *other* harnesses—never duplicating the plugin inside its originating harness. Hooks and MCP servers stay with the originating harness. A setting turns adoption off.
- **Edited in a harness:** After a ~30-second quiet window on a delivered copy (ignoring `.DS_Store`, `__pycache__/`, and line-ending-only diffs), a clean single-harness edit with agent writes enabled becomes a new Revision and propagates to other harnesses. Conflicting edits, unmanaged collisions, or edits while agent writes are off are preserved as saved copies in Version history before Kitling restores consistency.

## Watching, refresh, and usage observation

- **FSEvents boundaries (`notify`):** Watches the Library root (only `resources/<id>/canonical/` triggers invalidations; SQLite sidecars are ignored) and active harness roots derived by the supervisor. Because macOS FSEvents streams are always recursive, Kitling **never** watches `$HOME` or above; missing parent roots and missing single-file roots fall back to periodic presence polling and re-arm on system wake.
- **Stale-while-revalidate queries:** Refresh publishes indexed metadata without opening canonical bundles; failed refreshes keep the last good read model visible and preserve selection and open drafts.
- **Metadata-only usage observation:** Harness adapters parse native session transcripts and emit metadata only—never raw chat content—committed atomically with per-source checkpoints. Coverage states (`unsupported`, `unavailable`, `partial`, `complete`) remain distinct so failed scans never masquerade as zero usage. Idle and per-use token counts are local estimates computed from rendered footprints (`NULL` when unknown, never `0`).
