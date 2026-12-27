# Sources and trust

How Kitling fetches external repositories and marketplaces, ranks discovery locally, and enforces user trust gates.

## Upstream sources and pinning

Every external Resource belongs to at most one Upstream source (a git repository path, marketplace plugin, or Kitling catalog entry) and cannot simultaneously be a native source. Each Upstream source holds:

- A validated canonical URL, ref, and path (no embedded credentials, unsupported transports, queries, or fragments).
- A **Pin** `{ commit, upstream_digest }` plus preserved member baseline bytes (Source capsules).
- Hard bounds (e.g., max 200 member Resources per source).

When an upstream check sees a new commit, Kitling computes a three-way comparison `(baseline, canonical, observed)` per member file (including executable-bit changes). Unedited members update automatically; locally edited members hold for explicit reconciliation without losing user edits.

## Git fetch security boundary

[crates/runtime/src/git.rs](../../crates/runtime/src/git.rs) is the single boundary for reading git repositories:

- `git` (minimum `2.48.1`) and `ssh` are resolved once on `PATH` by absolute path on first fetch (never at Library open, avoiding unsolicited macOS developer-tool prompts).
- Every child starts from a scrubbed environment (`HOME`, `PATH`, `SSH_AUTH_SOCK`, and proxy vars only; zero inherited `GIT_*`), with `LANG=C`, prompts disabled, `GIT_NO_LAZY_FETCH=1`, `GIT_LITERAL_PATHSPECS=1`, and **`GIT_ALLOW_PROTOCOL=https:ssh`** (blocking `file://`, `ext::`, and custom remote helpers).
- Stdin is `/dev/null`, each fetch runs in its own cancellable process group, and repository reads are strictly read-only.

## Marketplaces and publishing

- **Reading marketplaces:** Add-from-Git reads `.claude-plugin/marketplace.json` or `.agents/plugins/marketplace.json` as a bounded fetch (refused over 1 MiB before parsing) and surfaces plugins in Discover.
- **Publishing (`Share → Add to a marketplace`):** Writes a Skill's head into a user's local clone of a marketplace repository (preserving existing layout or initializing a cross-harness bundle layout for Claude Code, Codex, Cursor, and Pi) and records machine-local publication metadata so the author's own skill is recognized as the origin when following that marketplace. Kitling **never** runs git write commands (`add`, `commit`, `push`).

## Kitling catalog and directory

- **Kitling catalog (picks):** Bundled signed JSON envelope (`kitling-catalog/1`) verified with Ed25519 against built-in public keys. An unconfigured or invalidly signed catalog yields zero picks rather than failing open.
- **Kitling directory:** Bundled public index searched strictly locally in memory on Discover—nothing typed in Discover search leaves the Mac. Entries are unpinned and unreviewed; public signals (installs, stars, active weeks) are displayed with their source and never combined into a synthetic quality score.

## Trust gates and approvals

All trust state is strictly **machine-local** (`project_trust`, `project_trust_files`, `file_approvals`, `file_declines`, `delivery_exclusions`) and never enters revisions, portable exports, or sync payloads.

- **One-click install, deferred privilege:** Installing from Discover, Git, picks, or team plugins requires one click; any capability fields that request broader agent permissions stay withheld until explicitly approved on the Resource.
- **Harness plugins brought in automatically:** A plugin the user already installed in a harness keeps the permissions it has there. Kitling allows them without asking when it reads the plugin from the harness's installed copy. When an update check reads it from the marketplace instead (the harness records no commit), only permissions that installed copy already has are allowed. New ones are declined, and so are all of them when the installed copy cannot be read.
- **Capability fields vs. executable scripts:** Canonical files preserve source modes and frontmatter verbatim. Delivery gates **capability fields** (e.g., `allowed-tools`, `permissionMode`) per `(resource, path, file_digest)` because those fields can bypass a harness's own confirmation prompts. Regular executable scripts are delivered inertly without a separate Kitling gate because the harness's own Bash/execution permission controls running them.
- **Project trust:** Clean Projects added in the desktop app (no scripts, capability fields, or unreadable files) are trusted and synced automatically. Projects with scripts, capability fields, or unreadable files—and any Project added outside the app—start untrusted, with their files adopted for inspection and withheld from automatic delivery and `cli:*`/`agent:*` installs until explicitly approved in the app. Adding a new script after trust re-withholds the affected Resource until re-trusted.
- **`Access::Trust` enforcement:** Only the user in the desktop app can grant trust. `agent:*` actors are refused under every write setting (`approval_required`); `cli:*` trust operations create a pending trust proposal shown in Settings › Agents that opens the confirmation sheet in the app.
- **Trust flags:** Heuristic static checks (scripts, concealed instructions, bidi overrides, leaked secrets, lookalike names) flag items for review (`crates/harnesses/tests/fixtures/trust_flags/`). "No flags" never asserts safety.
