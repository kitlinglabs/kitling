# Kitling glossary

The naming contract for Rust types, documentation, and product copy. How the pieces work is in [architecture.md](architecture.md).

## Library

- **Library**: one Kitling data root holding the SQLite authority, verified Resource files, Source capsules, Revisions, and operation records. Not a Project or a harness directory. Every Mac has one, **the Library on this Mac** (`~/Library/Application Support/Kitling/Library`), which Kitling creates on first launch; nobody chooses or moves its folder, and other Macs get it through sync, never a shared folder. Say "the Library on this Mac", never "the default Library".
- **Resource**: a Skill, Agent, Command, or Instruction owned by a Library. An **Instruction** is a standalone ambient file such as `CLAUDE.md` or `AGENTS.md`.
- **Canonical resource**: the Library-owned portable representation of a Resource, as opposed to any harness-native one.
- **Invocation policy**: whether the model may invoke a Resource on its own, and whether users may (inherit, allow, deny). A Skill the model may invoke on its own needs a description: harnesses read it to decide when to load the Skill.
- **Name** and **identifier** (slug): a Resource's name is free display text (two characters or more, on one line). The identifier is what harnesses invoke it by (the Skill's folder and `name:`). For a Resource Kitling creates or renames it is derived from the name (`ResourceSlug::for_invocation`): lowercase ASCII letters, digits and single hyphens, starting with a letter, at most 64 bytes. Adopted and installed Resources keep their folder's own. Say "Claude Code calls it /kitling:review"; never call the identifier the name.
- **Revision**: immutable metadata for one Resource version, with digest and provenance.
- **Resource draft**: recoverable local editor state. Never a Revision and never synchronized.
- **Prompt**: a reusable prompt, offered to harnesses as an MCP prompt named by its slug. Not installed into Harnesses.
- **Context collection** (a **Context** in product copy): the notes (**Context documents**) and **Context files** (references to files in its Project folder, read on every load) a task needs, loaded into a session as the MCP prompt `ctx-<slug>`. Not installed into Harnesses.
- **Portable package**: a whole Library as an export/import folder, never the runtime Library. **Export Library** packs one into a **Library file** (`.kitling-library`, a gzipped tar) and **Import Library** reads it into a new, empty Library (Settings › General, the first Setup step, `kitling library export|import`). Version 6 carries Resources, their Revisions and heads, followed sources at their Pins, and followed marketplaces; never Targets, receipts, Projects, approvals, usage, eval runs, paths or secrets. Version 5 (Resources only) still imports; a newer version is refused.
- **Project**: a registered folder with local Resource membership, used to derive project-scoped Targets.
- **Project trust**: the user's decision, recorded on this machine only, that a Project's harness files may be delivered to other harnesses. An untrusted Project's files are adopted but not delivered; a script gained after trust withholds its Resource until the Project is trusted again.
- **Trust grant**: an operation that lets third-party files reach harnesses or run with more power: trusting a Project, resolving source drift, approving a file, installing with a script or permission allowed, installing from an upstream source, or resolving an upstream update. Classified **`Access::Trust`**: only the user grants trust, in the app. Agents are refused under every write setting; a command-line grant waits as a **trust request** (a `trust` proposal), shown in Settings › Agents, until the user grants it in the sheet it opens, or declines it.
- **File approval**: the user's machine-local decision that one file of a Resource, at one digest, may be delivered executable, or with its capability fields (two separate approvals). Never in a revision, export, sync payload, or manifest; a changed file is not approved. Unapproved executables are delivered `0644` and unapproved capability fields are left out ("Without tool permissions").
- **Capability field**: a frontmatter field (or capability-file key) that lets an agent do more without asking, such as `allowed-tools` or `permissionMode`, listed in each Harness spec. Say a plain sentence in product copy ("Uses tools without asking").
- **Trust flag**: a heuristic that points a reviewer at something worth reading (a script, a hidden comment, a likely secret). A clean result means "no flags", never "safe".
- **Install preview**: what installing from a source would do: files, Targets, flags, licence, and what it leaves waiting. Discover's card shows its Fit, Without its hooks, Not imported and a pick's provenance; the Resource page shows the rest afterwards. An install binds to the previewed digest.
- **Install sheet**: the sheet for a folder import and for a command-line trust request. Installing from Discover, Add from Git, a Kitling pick, Move into Kitling or a team plugin is one click and opens no sheet; its scripts and permissions arrive not approved and wait on the Resource.
- **Actor**: who asked for an operation, recorded on every ledger row: `app`, `cli:<name>`, or `agent:<name>`.
- **Kitling skill**: the skill Kitling ships that tells agents when and how to use its MCP server and `kitling` command (`crates/runtime/kitling-skill/SKILL.md`), added to the Library by Settings › Agent access › Kitling skill. Kitling's copy carries `metadata.kitling-skill` in its frontmatter; a skill named `kitling` without it is the user's own and is never changed or deleted.
- **Agent write policy**: what `agent:*` actors may change: off (read only), or on (default), where a change applies at once as a version the user can undo, and adding tools or sources waits for the user.
- **Proposal**: a change an agent stored under propose-only for the user to accept: a Resource draft, or a Prompt or Context change. It changes nothing until accepted. There is no Approvals page; where proposals are shown is being reworked (see [mcp-agent-ux-plan.md](docs/mcp-agent-ux-plan.md)).

## Harnesses and delivery

- **Harness**: a supported app or CLI that runs an AI agent, called an "AI harness" in the UI (never "AI tool": a tool is something an agent calls), described by a **Harness spec**: built-in (Claude Code, Codex, Cursor, OpenCode, DeepSeek, Pi) or user-defined with a `custom:` id.
- **Detected / Enabled / Active Harness**: detected means its configuration root is observed on this device; enabled means selected by the detected default or an explicit device preference, which survives temporary loss of detection; active means both, and gates discovery, usage observation, and delivery.
- **Scope**: `user` (the Harness configuration root) or `project` (a Project folder).
- **Target**: one Harness plus Scope, Project, and install roots: the destination for delivery.
- **Target artifact**: the harness-specific files rendered from a canonical Resource for one Target.
- **Installation receipt**: durable evidence of a completed Target write: identity, paths, digests, status. A receipt with a **linked alias** records a symlink to another verified owner install; the owner and its aliases form a **linked install group**.
- **Availability**: where a Resource is present in a Harness, via a tracked Native source or an Installation receipt. Not ownership.
- **Compatibility**: how faithfully a Resource is expressed for a Target: exact, mapped, lossy, or unsupported.
- **Installation status**: a Target's relationship to its receipt: in sync, outdated, modified, missing, blocked, or not installed.

## Sources

- **Native source**: an existing harness location Kitling discovered. Evidence, not a write destination.
- **Upstream source**: what the user added from outside their disk (a git repository path, a marketplace plugin, or a Kitling catalog entry), shown by its URL identity, never a self-declared name. It owns a Pin and its member Resources and is updated as a unit. Say "source" in product copy. Not a "subscription".
- **Pin**: where an Upstream source is fixed: `{ commit, upstream_digest }`. The commit locates the bytes; the digest identifies them. The baseline of each member is the upstream bundle at the pin, kept as a Source capsule. Never say "pin" in product copy.
- **Git cache**: the machine-local bare repositories Kitling fetches git sources into (one per URL under `<support>/cache/git`, private to the user). Never trusted: every read recomputes the Pin's digest. Machine-local; never syncs or exports.
- **Marketplace**: a catalog of plugins in a git repository, in Claude Code's (`.claude-plugin/`), Codex's (`.agents/plugins/`) or Cursor's (`.cursor-plugin/`) format (Kitling reads all three), browsed in Discover after Add from Git finds it. Each plugin installed from it is one Upstream source whose skills, agents, and commands are members; the marketplace itself can be a **Followed marketplace**. Say **Won't come across** for the plugin parts Kitling does not bring (hooks, MCP servers, settings, executables), and **Needs Claude Code** (or the harness it needs) for a plugin with nothing Kitling can bring, such as one from a package manager. "Can't be installed" is for a source that breaks the source rules.
- **Update check**: asking an Upstream source for its newest Pin (daily, or on demand) and recording the answer machine-locally. A newer digest is applied on its own while **Update automatically** is on, unless a member has the user's edits; otherwise it waits on the Resource. Not a "source check", which names native observation.
- **Update automatically**: the setting in Settings › Sources (once "Check daily for updates") under which the daily check applies a source's newer Pin, Kitling picks included. A member with the user's own edits is not updated and waits on the Resource (Use update / Keep mine). With it off, updates are still checked and wait as "Update available · Update". An applied update never grants an approval.
- **Kitling catalog**: the list of Kitling picks, signed by Kitling with Ed25519 (a primary or an offline backup key) and bundled with every release as the floor; a newer signed catalog replaces it, an older one is ignored. Its updates move a pick's Pin only after Kitling reviewed them.
- **Kitling pick**: one entry of the Kitling catalog, installed from an HTTPS archive of its pinned commit without `git`. Say "Kitling pick", never "verified", "official", or "safe".
- **Followed marketplace**: a marketplace the Library watches for new plugins. Installing one of its plugins follows it, and Discover's marketplace header has Follow and Unfollow. New plugins are offered (a notification, a **New** badge in Discover), never installed. Machine-local today; planned to sync with the follow list ([personal-sync-plan.md](docs/personal-sync-plan.md)). Not a "subscription".
- **Publish** (**Share → Add to a marketplace** in product copy): writing a Skill's files into the user's local clone of a marketplace repository, in the layout it has; publishing again updates the Skill there. The user commits and pushes; Kitling never runs a git command that writes, and never hosts the result. Not **Export a copy**, which saves the Skill's folder as one `.zip` file.
- **Publication** ([marketplace-publishing-plan.md](docs/marketplace-publishing-plan.md)): the machine-local record that a Skill was published to a marketplace clone: where, which Revision, and the folder's digest. It gives the Skill's Marketplace row its state (waiting for you to commit, published, an older version, changes made outside Kitling, can't find) and marks the Library Resource as the origin, so following that marketplace never installs the author's own skill again.
- **Bundle layout**: what Start a new marketplace and Make it a marketplace write: a marketplace repository that is one plugin, with Skills in `skills/<name>/` and one small manifest per harness (Claude Code, Codex, Cursor, and a `package.json` for Pi). Not the Kitling directory's **bundle**, which is a repository listing several skills.
- **Move into Kitling**: taking a plugin a harness installed into the Library in one click, then letting the harness uninstall its own copy, so Kitling delivers it to every harness. Say "Move", not "import" or "migrate".
- **Plugin name**: the name of Kitling's one plugin in Claude Code, `kitling` unless set in Settings; the model sees `<name>:<skill>`. Not a per-source prefix.
- **Plugin**: a bundle of skills, agents, commands, and parts that run code (hooks, MCP servers), in a Claude Code or Codex format, listed as one item by a Marketplace. Kitling brings the first three as one Upstream source. **Fit** is what one plugin gives this user's active harnesses, shown on its card only when something is missing.
- **Kitling directory**: a list of public skills, marketplaces, and skill repositories Kitling can install from, shipped with each release, shown as **Popular** in Discover, one row per repository, and sorted by skills.sh install count, GitHub stars, or active weeks (how many of the last 26 weeks had a commit), with **From the makers** listing a hand-kept set of publishers. A repository with several listed skills is a **bundle** (a **collection** in product copy: "Collection · 7 skills"), whose row opens them. Entries are unpinned and unreviewed. Not a "marketplace", which is a catalog in a git repository, and not a "Kitling pick". Never say "verified", "official", or "safe".
- **Discovery**: finding resources that are not in the Library yet, on the Discover page only: a local search of Kitling picks, source members, marketplaces read this session, and the Kitling directory. Nothing typed leaves the Mac. Agents and the CLI never discover; they search the Library. Kitling shows a score only when the source publishes one, with its origin, and never blends numbers into its own score.
- **Lookalike**: a flag on a name or owner spelled like a known one (a known marketplace, an owner the user follows, or a harness maker's) once case, separators, and ASCII confusables are folded. Say "⚑ Lookalike"; never "fake" or "malicious".
- **Source capsule**: the preserved bytes kept as a baseline: an upstream member's bundle at its Pin. Capsules for Native sources were retired on 2026-11-16.
- **Source tracking**: whether a discovered source has a Kitling-tracked copy: tracked or untracked. Serialized as `managed` / `external` for compatibility; never say "managed" in product copy.
- **Source drift**: retired on 2026-11-16. Its replacement is **Edits made outside Kitling**.
- **Edits made outside Kitling**: a change to a harness copy that held the Resource's current version is adopted as its new version and delivered everywhere. Any other changed copy is one of the user's own copies and waits on the Resource with **Use Cursor's version** (their copy becomes the version; "Use their version" when several harnesses read it), **Use Kitling's version** (their copy is kept as a version, then written over), or **Keep theirs** (Kitling stops sending it there). Never offer "Review" for a copy.
- **Approvals**: removed on 2026-11-18. There is no Approvals page or menu item. A Resource's own requests (permissions left waiting, tools an agent's change asked for) show on its row ("Wants more tools") and as a banner in its details; a proposed source shows in Settings › Sources, and a command-line trust request in Settings › Agents. Only the user answers them, in the app.
- **Name clash**: an install whose member has the same name and kind as a Library Resource but different files. The member installs under a derived name (`review-acme`, then `review-2`) and waits on the Resource: Keep yours, Use theirs, or Keep both. Same files link automatically. Machine-local; the Resource that was there first is never renamed.
- **Source review**: removed. It was the pane that showed an update's three-way plan file by file, with Skip this update. Updates now apply on their own, and an edited member waits on the Resource.
- **Three-way plan**: the comparison of a baseline, the canonical files, and the observed files, with one row per changed path (and a separate row for an executable-bit change). A row changed on one side defaults to that side. The engine uses it to decide whether an update can apply; it is not shown, and there are no per-file choices.
- **Representation format**: the format of a Resource or source (Agent Skills, Claude Markdown, Codex TOML, portable Markdown, and so on). Say this, not "native format".

## Accounts, sync and organisations

- **Kitling account**: the sign-in in Settings › Account. Optional: the Library, delivery, edits and undo never need one, nor does Export Library, nor will the planned Export a copy. Planned: it turns on **Personal sync**.
- **Personal sync** (planned, [personal-sync-plan.md](docs/personal-sync-plan.md)): copying the user's own Revisions, follow list, pins, and each device's Usage sessions and eval results (never transcripts) between their own devices through the Kitling service, end-to-end encrypted. Followed and organisation content is fetched again on each device, never synced. Not "backup" alone and not sharing: it never reaches another person. The sync tables of schema v11–v19 were removed on 2026-11-21; only `RevisionOrigin::ReceivedFromSync` remains.
- **Device** (planned): one Mac signed in to an account and approved, from another device or with the **Recovery key**. Each device keeps its own complete Library.
- **Recovery key** (planned): the key shown once when sync is turned on, which lets a new device read the encrypted Library when no other device can approve it. Lost with every device, the synced Library cannot be recovered.
- **Work account** (later): an account signed in through a company's single sign-on, with its own Library, whose sync follows the organisation's policy.
- **Control plane** (later): the part of the Kitling service that decides who gets which versions, policy, approval, revocation and audit. It never needs a skill's content to do so.
- **Content store** (later): where an organisation's skills live when it chooses the Kitling-hosted option. The other options are its own git hosting (**bring your own git**) and a **self-hosted** Kitling service.

## Usage

- **Idle cost**: the tokens a harness loads at the start of every session, used or not: a Skill's, Agent's or Command's listing (rendered name and description), or an Instruction's whole file. A local estimate, never billing.
- **Per-use cost**: the tokens a Resource's rendered primary file adds each time it is used. A local estimate, never billing.
- **Session (usage)**: one top-level harness transcript Kitling observed (a Claude Code `<project>/<session>.jsonl`, a Codex rollout; never a subagent transcript), counted whether or not it loaded a Resource. The denominator behind "not used in 140 sessions". Machine-local; Clear history removes it.
- **Keep (usage)**: the user's decision that Usage stops suggesting a Resource for deletion while its content stays as it was. Tied to the bundle digest; a content change makes it a candidate again. Machine-local, and a decision, not history, so Clear history leaves it.

## Evals

- **Eval setup** ("Set up evals" in product copy): the AI harnesses evals run in, each with its model, plus the drafting-and-judging model, trials at once per harness and a token budget per run. Nothing is drafted or run without it. Say "AI harness" in its copy, never "agent".
- **Eval suite** (an **eval** in product copy): a skill's cases, in its Revision's `evals/` folder (`claude plugin eval`'s layout; skill-creator's `evals.json` and OpenAI's CSV are read too), with its models in `evals/config.toml`. Never delivered to a harness, and part of the Revision: changing a case or a model is a new Revision. Results are matched per case by the case's digest and by what the arm delivers.
- **Case** (also a **case** in product copy, never a "test"): one prompt and its **graders**. A **trigger case** grades only whether the skill loaded (should, or should not); a **task case** grades what the trial did and left behind, never whether the skill loaded ("loaded in 2 of 3" is shown beside it).
- **Trial** (also a **trial** in product copy, never a "try"): one run of one case, in one harness, from a temporary home with only one **arm** delivered: a Revision, or nothing (**no-skill**, the uplift baseline). A stored trial is **reused** when the arm delivers the same files and the case, harness version, model and judging model are the same.
- **Quick check**: a run of one trial per case of the current version, with no comparison and no no-skill arm. It shows counts and never a score. **Standard** is two trials per case, a third where they disagree, compared with the version before.
- **Measure**: Triggers (all trigger cases) or Task (all task cases). A comparison decides each measure with an exact sign test over cases paired by case; a measure is **worse** or **better** only when that test says so, otherwise "too close to call" or the same.
- **Regression case**: a case the earlier Revision passed every time. A check holds an update when a measure is worse, or moved down too close to call.
- **Infrastructure failure**: a trial that never really ran: setup, login, an unknown model, a usage limit, cancel, or a harness that stopped before doing anything. Counts neither for nor against the skill and is left out of every pass rate. A trial that started and didn't finish fails instead.
- **Score**: `round(0.5 × Triggers + 0.5 × Task)` out of 100, each a pass rate, with a band word (Great, Good, Needs work, Poor); one kind only when the eval has one. Quality is advice beside it; Security sits beside it and is never averaged in. Computed when read, never stored.

## Where each context lives in code

Modules are grouped by context on disk; their Rust paths do not name it.

| Context | `crates/domain/src/` | `crates/engine/src/` | `crates/desktop-features/src/routes/` |
|---|---|---|---|
| Library | `library/` (Resources, Revisions, lineage, drafts, Prompts and Contexts, portable packages) | `library/` (Prompts, Contexts, content pages) | `library/`, `resources/`, `resource_editor/`, `prompts/`, `contexts/`, `search/` |
| Harnesses and delivery | `delivery/` (Harness identity, Installations, discovery, reconciliation, trust) | `delivery/` (Harness catalog, install previews, Target work, plugins, Project trust) | `setup/`, `settings/harnesses_view.rs` |
| Sources | `sources/` (upstream sources, the Kitling catalog, three-way merges) | `sources/` (upstream review, marketplaces) | `discover/` |
| Usage | `usage/` (token counts) | `usage/` (usage observation, insights) | `usage/` |
| Evals | `evals/` (suites, their reader, counts-only results) | `evals/` (trial grading, statistics, score, records) | `evals/` |

Identifiers, errors and digests (`domain`), and the coordinator, commands and ports (`engine`),
are the shared kernel at each crate's root.

## Naming rules

- Say **Library**, not workspace, even though the SQLite file is still `workspace.db`.
- Say **Target artifact** for generated output and **Installation receipt** for evidence of a write; do not use "installation" for both.
- Say **Source tracking**, not ownership.
- Organisation, shared Collection, Evaluation suite, and Promotion decision are reserved for the direction in [vision.md](vision.md) and are not implemented.
