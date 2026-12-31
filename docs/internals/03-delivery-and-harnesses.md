# Delivery and harnesses

How Kitling models AI harnesses, discovers existing setups, compiles and applies native files, watches for edits, and observes usage.

## Harness specs and lifecycle

All per-harness behavior—roots, discovery layouts, install paths, frontmatter/invocation rules, supported kinds, symlink policy, and headless eval config—is declarative data in a `HarnessSpec` ([crates/harnesses/src/spec/mod.rs](../../crates/harnesses/src/spec/mod.rs)). Built-in specs live as embedded TOMLs under [crates/harnesses/src/spec/builtin](../../crates/harnesses/src/spec/builtin).

Each harness has four distinct states ([configuration.rs](../../crates/harnesses/src/configuration.rs)):

1. **Supported:** Registered in `HarnessRegistry` (never persisted).
2. **Detected:** Passive, read-only observation that the harness is installed on this Mac: its command, app bundle, or editor extension is present (stat checks only, never running it). A configuration root counts only when an environment override points at it, or for a custom spec without `[detect]`.
3. **Enabled:** The person's confirmed choice. Until Setup is confirmed, no harness of any kind is enabled, so Kitling adopts nothing from and writes nothing to harness folders; detection only pre-ticks Setup's choices (skills-only built-ins excepted). After confirmation, built-ins follow the saved choice and custom harnesses their detection. A built-in detected later is never enabled silently: it is offered once, and the offer is remembered whether accepted or not.
4. **Active:** Supported, detected, and enabled. Only active harnesses receive deep discovery, filesystem watching, plugin reads, usage scans, and automatic delivery. Losing detection pauses delivery without erasing the user's preference.

**Changed folder:** when a harness's folder resolves differently from the one Kitling last delivered into (a changed `CODEX_HOME`, say), that harness is on hold: automatic delivery, including the delivery of a new Resource, writes nothing there until the person chooses a folder in the app. The CLI running with the app closed applies the same hold.

Setup confirmed with no harness chosen is **Library only**: resources stay in the Library and nothing is delivered until a harness is turned on.

Shared machinery assembles Target artifacts but never hardcodes harness paths or formats. Compatibility is always explicit (`exact`, `mapped`, `lossy`, `unsupported`). Executable scripts, hooks, MCP server configs, permissions, model/tool settings, and secrets are never treated as portable across harnesses.

## Discovery and adoption invariants

- **Bounded, confined reads:** Every bundle reader applies shared entry checks ([bundle_entries.rs](../../crates/harnesses/src/bundle_entries.rs)): UTF-8 plain path components, case/normalization collision rejection, skipping/reporting symlinks and special files, and hard size/count bounds (1,000 files, 10 MiB/file, 50 MiB/bundle).
- **Never re-adopt Kitling's own output:** Discovery suppresses Kitling transaction sidecars, receipt-tracked targets, and linked aliases by both logical and physical paths (critical because Cursor, Pi, omp, and DeepSeek read Codex's `~/.agents/skills`, and Cursor and Amp read Claude Code's `~/.claude/skills`). Adoption also re-checks that files still exist on disk before committing so concurrent deletions cannot be resurrected.
- **Instructions are global only:** Discovery adopts global user instruction files (`~/.claude/CLAUDE.md`, `AGENTS.md`, etc.) and never project-scoped or nested instruction files, which belong to their repositories. Non-empty harness override files (e.g., Codex's `AGENTS.override.md`) are surfaced as status notices and never overwritten.
- **Same-name grouping:** First-start adoption groups same-kind, same-name copies into one Resource without overwriting canonical bytes; when formats carry different metadata richness, the fullest representation seeds the canonical metadata.
- **Vanished external copies:** If a user deletes a harness's sole user-scope copy outside Kitling, Kitling adds a delivery exclusion for that target rather than silently putting it back—unless a bulk wipe looks like the harness folder itself was cleared.

## Two-phase delivery, linked installs, and removal

### Plan and apply

Every Target write is two-phase:

1. **Plan:** Renders the verified canonical bundle, inspects the Target, and emits an `InstallPlan` with exact file operations, compatibility, and expected Target fingerprint.
2. **Apply:** Re-renders and re-checks the fingerprint. Any drift returns a conflict/stale error; otherwise files are staged beside the destination, verified, journaled, swapped atomically via `openat`/`O_NOFOLLOW` + `*at` syscalls, and recorded in an Installation receipt.

Create-time delivery runs inside the create mutation (both desktop and CLI) so newly authored resources appear in active harnesses immediately, while background reconciliation catches up anything paused or newly enabled.

### Names

An item keeps one name in every user Target ([delivered_name.rs](../../crates/harnesses/src/delivered_name.rs)). The person's own items, written in Kitling or adopted, are delivered as their slug; a marketplace plugin's as `<plugin>-<slug>`; other upstream items as their slug, or `<repo>-<slug>` when the slug is taken at install. The newcomer takes the longer name, so nothing already there is renamed, and when that one is taken too the install asks for a name.

- **Name taken in a harness:** a path that holds something Kitling has no receipt for and the Library has no version of, or a Command and a Skill of one name where the harness runs both alike, holds that Target only (`DeliveryHold`). The Resource says the harness has a different version, and Review shows both: Use Library version saves what is there to Version history and replaces it; Use version from the harness makes its content the Library's next version, which the other harnesses then get (`UseHarnessCopy`); Keep both stops delivering to that Target. One rule decides which harnesses have another version (`SqliteLibraryBackend::names_taken`), so the lists, the details and Review always name the same ones, and folders that hold the same version share one line.
- **The person's own copy elsewhere:** a harness may also load an item from a folder Kitling never delivers into (`~/.codex/skills`). That copy serves the harness and automatic delivery never touches it. When it holds another version, it is reported and reviewed like a taken name, and Use Library version moves the folder to the Trash so the harness never loads both ([own_copies.rs](../../crates/library-backend/src/own_copies.rs)).
- **Headings:** a Skill whose Library text has no frontmatter gets its name as a heading only when its first line is no top-level heading. Copies an earlier Kitling gave a second one count as Kitling's own and unedited (`catalog::with_former_heading`), and the next delivery rewrites them.
- **In-place items are never normalised.** An item adopted where it is stays byte for byte until the Library's version changes.
- **Former names:** copies an earlier Kitling delivered under a prefix or into its Claude Code plugin folder are replaced by the plain-named copy: the new one is written and verified before the old one leaves through its receipt ([former_copies.rs](../../crates/library-backend/src/former_copies.rs)). One edited meanwhile stays until its edit is taken in. Usage still counts the former names.
- **The Claude Code plugin is for eval trials only** (`[headless] plugin` in the spec): a trial ignores user skills and loads the Revision with `--plugin-dir`.

### Setup's preview, choices and undo

- **Preview:** Setup's Review step runs the real adoption and the real install plans on a throwaway copy of the Library ([setup_preview.rs](../../crates/runtime/src/setup_preview.rs)). That backend refuses every mutation that writes harness folders, and the real Library is only read.
- **Choices:** one name with different content in two harnesses is one Resource. The version chosen in Review becomes its head and replaces the others; Keep both makes the other an item of its own, in place, under `<slug>-<harness>`. Answers are recorded before any harness is on and kept until they are carried out or a later Setup replaces them ([setup_choices.rs](../../crates/library-backend/src/setup_choices.rs)).
- **Undo:** before the first write at a user path that holds something of the person's, an exact copy goes to `setup-undo/` in the Library folder and the path is recorded ([setup_undo.rs](../../crates/library-backend/src/setup_undo.rs)). Undo setup turns every harness off, takes away unedited copies through their receipts, puts the saved originals back (content, mode and links), removes the folders Kitling made, and forgets the user folders the Library knew. Copies edited since stay and are listed, even when the Library already has the edit. The original such a copy had replaced moves to `originals/` in the Library folder under a free name and is listed with it; nothing deletes or replaces it. A Library from the build that moved folders to the Trash has no saved original, so undoing only takes Kitling's copies away. Project copies are not part of Setup and stay.

### Linked installs

When both Codex and Claude Code are active at user scope for a Skill or Instruction, Kitling prefers writing the Codex Target as the owner and a verified symlink alias for Claude Code (`InstallLinkedGroup`), recording both receipts together. A link is only ever made where nothing is: a folder of the person's own is never replaced by one. Planning and apply revalidate roots, owner bytes, and link text, reject ancestor/nested links, and remove aliases before their owner on deletion. For Skills at both user and project scope, harnesses that natively read another active or committed folder (`user_readers` / `project_readers`, such as `.agents/skills` and `.claude/skills`) step aside so Kitling writes the fewest folders possible (and lists project-scoped copies in `.git/info/exclude`).

### Safe removal and Turn off

- **Receipt-verified removal:** Removal checks every entry against the receipt's path, digest, and mode, quarantines the artifact, and deletes only after re-verification. Added or modified files block automatic hard deletion.
- **Changed harness copies:** When deleting a Resource whose delivered copy changed in a harness, Kitling stops (`ChangedInHarness`); if the user confirms in the app, changed copies are moved to the macOS Trash rather than hard-deleted. Tracked user symlinks into external folders are unlinked without touching their target.
- **Off state:** Turning a Skill, Agent, or Command off removes Kitling's delivered copies across every harness while retaining the Resource, its revision history, evals, and tags—and suppresses delivery to any harness or Project added later. Removing a Project turns off the Resources that belonged to it alone, such as a source installed into it, because without the Project they would go to every harness.

## Harness plugins and edited copies

- **Auto-adopted plugins:** Plugins installed at user scope in Claude Code or Codex are adopted into the Library once that harness is enabled (so never before Setup is confirmed), as pinned Upstream sources (read locally from the harness's files where possible), and delivered only to the user's *other* harnesses—never duplicating the plugin inside its originating harness. Hooks and MCP servers stay with the originating harness. A setting turns adoption off.
- **Edited in a harness:** After a ~30-second quiet window on a delivered copy (ignoring `.DS_Store`, `__pycache__/`, and line-ending-only diffs), a clean single-harness edit with agent writes enabled becomes a new Revision and propagates to other harnesses. Conflicting edits, unmanaged collisions, or edits while agent writes are off are preserved as saved copies in Version history before Kitling restores consistency.

## Watching, refresh, and usage observation

- **FSEvents boundaries (`notify`):** Watches the Library root (only `resources/<id>/canonical/` triggers invalidations; SQLite sidecars are ignored) and active harness roots derived by the supervisor. Because macOS FSEvents streams are always recursive, Kitling **never** watches `$HOME` or above; missing parent roots and missing single-file roots fall back to periodic presence polling and re-arm on system wake.
- **Stale-while-revalidate queries:** Refresh publishes indexed metadata without opening canonical bundles; failed refreshes keep the last good read model visible and preserve selection and open drafts.
- **Changes to commit:** The app asks git off the lanes, after Kitling writes into a Project, when the watcher reports a change there, and when a window becomes active. Statuses use the last answer and never wait for git. A one-shot command asks git as it answers.
- **Metadata-only usage observation:** Harness adapters parse native session transcripts and emit metadata only—never raw chat content—committed atomically with per-source checkpoints. Coverage states (`unsupported`, `unavailable`, `partial`, `complete`) remain distinct so failed scans never masquerade as zero usage. Idle and per-use token counts are local estimates computed from rendered footprints (`NULL` when unknown, never `0`).
