# Glossary

Shared domain vocabulary for Rust types, documentation, and product copy. Architectural boundaries live in [01 · Architecture](./01-architecture.md).

## Library

| Term | Meaning |
| --- | --- |
| **Library** | One Kitling data root holding the SQLite authority (`workspace.db`), canonical files, capsules, revisions, and operation records. Every Mac has one: **the Library on this Mac** (`~/Library/Application Support/Kitling/Library`). Not a Project or harness folder. |
| **Resource** | A **Skill**, **Agent**, **Command**, or **Instruction** owned by a Library. An Instruction is a standalone ambient file such as `CLAUDE.md` or `AGENTS.md`. |
| **Canonical resource** | The Library-owned portable representation of a Resource, distinct from any harness-native rendering. |
| **Name / identifier (slug)** | Display name is free text; the identifier (slug) is the lowercase ASCII invocation key used in harness paths and frontmatter. Never call the identifier the name. |
| **Invocation policy** | Whether the model and/or user may invoke a Resource (`inherit`, `allow`, `deny`). |
| **Revision** | Immutable, content-addressed snapshot of one Resource version with digest and provenance. |
| **Resource draft** | Recoverable local editor state. Never a Revision and never synchronized. |
| **Prompt** | A reusable prompt exposed to harnesses as an MCP prompt by slug. Not installed as harness files. |
| **Context collection (Context)** | Task notes (**Context documents**) and live project file references (**Context files**) exposed as the MCP prompt `ctx-<slug>`. Not installed as harness files. |
| **Portable package** | An explicit Library export/import boundary packed into a `.kitling-library` archive. Carries Resources, Revisions, followed sources at their Pins, and followed marketplaces; never machine-local state (Targets, receipts, Projects, approvals, usage, evals, paths, or secrets). |
| **Project** | A registered local folder with Resource membership used to derive project-scoped Targets. |
| **Tag** | A Library-wide lowercase-hyphen label on a Resource. Tags are metadata, not content: changing tags creates no Revision and triggers no redelivery. |
| **Actor** | The caller recorded on every operation ledger row: `app`, `cli:<name>`, or `agent:<name>`. |
| **Agent write policy** | Controls whether `agent:*` callers may mutate the Library (`off` = read-only; `on` = applies changes as undoable revisions while still gating trust grants and new permissions). |
| **Kitling skill** | The bundled `SKILL.md` (`crates/runtime/kitling-skill/SKILL.md`) teaching coding agents how to use `kitling` and `kitling mcp`. |

## Harnesses and delivery

| Term | Meaning |
| --- | --- |
| **Harness** | A supported AI coding app or CLI (called an "AI harness" in UI copy, never "AI tool"), defined by a TOML **Harness spec**. |
| **Skills-only harness** | A harness whose spec sets `skills_only = true` (`kinds = ["skill"]`). Never enabled automatically by detection alone. |
| **Detected / Enabled / Active** | **Detected**: installed on this Mac (command, app, or extension found). **Enabled**: chosen by the person in a confirmed Setup or Settings; nothing is enabled before Setup is confirmed. **Active**: supported, detected, and enabled; receives discovery, watching, usage scans, and automatic delivery. |
| **Setup stage** | Where the person is with Setup: **Not set up** (Setup not confirmed, including skipped with "Skip for now"), **Library only** (confirmed with no harness chosen; nothing is delivered), or **Delivering** (at least one harness chosen). |
| **Setup review** | The Setup step that lists what turning the chosen harnesses on would keep, add and ask about, before anything is written. |
| **Undo setup** | Giving the user harness folders back as they were before Kitling: added copies leave, replaced files return, edited copies stay. The Library keeps every item. |
| **Scope** | `user` (the harness's global config root) or `project` (a registered Project folder). |
| **Target** | One `(Harness, Scope, Project, install roots)` delivery destination. |
| **Target artifact** | Harness-native files compiled from a canonical Resource for one Target. |
| **Installation receipt** | Durable record of a completed Target write (identity, paths, digests, status, optional **linked alias**). The sole authority for Kitling-owned updates or removals. |
| **Delivered name** | The one name a Resource has in every user Target: its slug, or `<plugin>-<slug>` / `<repo>-<slug>` for an item from elsewhere. |
| **Name taken** | Something Kitling did not deliver already has the delivered name at a Target. Only that Target waits, until the person renames or replaces. |
| **Availability** | Whether a Resource is present in a Harness via a tracked Native source or an Installation receipt (distinct from ownership). |
| **Compatibility** | How faithfully a Resource renders for a Target: `exact`, `mapped`, `lossy`, or `unsupported`. |
| **Installation status** | Relationship between a Target and its receipt: `in sync`, `outdated`, `modified`, `missing`, `blocked`, or `not installed`. |
| **Off** | A Skill, Agent, or Command turned off by the user. Stays in the Library with its history, evals, and tags, while Kitling's delivered copies are removed from every harness. |
| **Representation format** | The file format of a Resource or source (Agent Skills, Claude Markdown, Codex TOML, etc.). Prefer this over "native format". |

## Sources and trust

| Term | Meaning |
| --- | --- |
| **Native source** | An existing harness location discovered on disk. Evidence for adoption, not a write target. |
| **Source tracking** | Whether a discovered source has a Kitling-tracked copy (`tracked` vs `untracked`; serialized as `managed` / `external`, never "managed" in UI copy). |
| **Upstream source** | An external source added to the Library: git repository path, marketplace plugin, or Kitling catalog entry. Identified by URL, never a self-declared name. |
| **Pin** | `{ commit, upstream_digest }` anchoring an Upstream source. Avoid saying "pin" in customer copy. |
| **Source capsule** | Preserved upstream bytes kept as the three-way merge baseline for an upstream member at its Pin. |
| **Plugin** | A bundle of skills, agents, commands, and code-running extensions (hooks, MCP servers) in Claude Code or Codex format. Kitling adopts the portable resource kinds and leaves hooks/servers in the originating harness. |
| **Publish / Publication** | Writing a Skill into a local clone of a git marketplace repository (**Share → Add to a marketplace**) and tracking its local publication state. The user commits and pushes. |
| **Kitling catalog (picks)** | A small, human-reviewed, Ed25519-signed collection of pinned upstream entries bundled with Kitling. |
| **Kitling directory** | Public index of skills and repositories shown under Discover, sorted by public signals (installs, stars, recent commits). Unpinned and unreviewed; never call entries "verified" or "safe". |
| **Project trust** | Machine-local decision permitting a Project's adopted harness files to be delivered to other harnesses. |
| **Trust grant (`Access::Trust`)** | An operation allowing third-party files to reach harnesses or run with broader permissions (project trust, file capability approvals, upstream installs). Only granted by the user in the app. |
| **Capability field** | A frontmatter field or key that grants an agent extra autonomy (such as `allowed-tools` or `permissionMode`), gated by per-file digest approvals. |
| **Trust flag** | Heuristic warning highlighting scripts, hidden instructions, secrets, or **Lookalike** names for human review. "No flags" never means "safe". |
| **Name clash** | Installing an upstream member whose name and kind collide with an existing Resource holding different bytes. Installed under a derived name until resolved. |

## Usage and evals

| Term | Meaning |
| --- | --- |
| **Idle cost** | Estimated tokens a harness loads at every session start (rendered listing metadata for Skills/Agents/Commands, or full file for Instructions). Local estimate, never billing. |
| **Per-use cost** | Estimated tokens added when a Resource's primary file is loaded in a session. |
| **Session (usage)** | One top-level observed harness transcript (excluding subagent transcripts). Machine-local. |
| **Keep (usage)** | Machine-local decision hiding a Resource from unused-deletion suggestions until its bundle digest changes. |
| **Eval suite** | A Skill's cases stored in its Revision's `evals/` folder (excluded from harness delivery, included in Revision identity). |
| **Case / Trial** | A **case** is one prompt plus graders (**trigger case** = did the skill load; **task case** = did the output satisfy checks). A **trial** is one isolated headless run of one case for one **arm** (a Revision or `no-skill` baseline). |
| **Quick check / Standard** | **Quick check**: 1 trial/case of the current version, counts only, no score. **Standard**: 2 trials/case (+ a 3rd tiebreaker) compared against the prior version with an exact sign test. |
| **Infrastructure failure** | A trial aborted by environment/auth/limit/cancel issues before execution. Excluded from pass rates. |
| **Score** | `round(0.5 × Triggers + 0.5 × Task)` out of 100, computed on read. Quality advice and Security checks sit beside it and are never averaged in. |

## Accounts, sync, and organisations

| Term | Meaning |
| --- | --- |
| **Kitling account** | Optional sign-in in Settings › Account; never required for local use or exports. |
| **Personal sync (planned)** | End-to-end encrypted sync of revisions, follow list, pins, usage sessions, and eval totals across one person's own Macs. |
| **Recovery key (planned)** | One-time key enabling a new Mac to decrypt a synced Library when no existing device can approve it. |
| **Control plane / Content store (later)** | Future organisation service handling policy, approvals, revocation, and optional hosted storage. |

## Where each context lives in code

Modules are grouped by bounded context on disk (their Rust module paths omit the folder grouping):

| Context | `crates/domain/src/` | `crates/engine/src/` | `crates/desktop-features/src/routes/` |
| --- | --- | --- | --- |
| Library | `library/` | `library/` | `library/`, `resources/`, `resource_editor/`, `prompts/`, `contexts/`, `search/` |
| Harnesses & delivery | `delivery/` | `delivery/` | `setup/`, `settings/harnesses_view.rs` |
| Sources | `sources/` | `sources/` | `discover/` |
| Usage | `usage/` | `usage/` | `usage/` |
| Evals | `evals/` | `evals/` | `evals/` |

## Naming rules

- Say **Library**, not "workspace", even though the SQLite file is `workspace.db`.
- Say **Target artifact** for compiled files and **Installation receipt** for write evidence; do not use "installation" for both.
- Say **AI harness** in customer copy, never "AI tool".
- Say **Source tracking**, not "ownership", for native sources.
- Reserve **Organisation**, **shared Collection**, **Evaluation suite**, and **Promotion decision** for the longer-term direction in [vision.md](../../vision.md).
