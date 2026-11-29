# MCP for agents: correctness, shape and protocol plan

Drafted 2026-11-23. This plan makes Kitling's MCP server (`kitling mcp`, `apps/cli/src/mcp.rs`) something an
agent can use for whole jobs without help: find a skill, change it a few times, install it, and
know what is waiting for the user. Agents can also improve a skill against its evals in a loop
(change, run the evals, read the results, change again) without the user driving each step
(Phase 5). It comes from a live test of the server against a scratch
Library (reads with agent writes off, then writes with them on) and from current guidance:
Anthropic's [Writing effective tools for agents](https://www.anthropic.com/engineering/writing-tools-for-agents),
the official [`mcp-builder`](https://github.com/anthropics/skills/tree/main/skills/mcp-builder)
skill, and the MCP specification
([2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/server/tools),
[2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28/changelog)).

## Status (2026-11-23)

Phases 1, 2 and 4 are built. Phase 0 is settled without a code change (the dev launch below), and
Phase 3's suite and runner (`kitling eval mcp`) are built and the baseline is recorded
(13 of 13 cases, every trial, held-out included; see Phase 3's status). Phase 4 was compared
against the old 25-tool surface on the same suite: 13 of 13 cases against 11, 26% fewer tool
calls, 16% fewer tokens (see Phase 4's status). Phase 5 is built on the
protocol and MCP (5.1–5.6) and in the desktop (5.7). Phase 6 is built, approval links included
(the app registers the `kitling` URL scheme, decided 2026-11-23). Phase 7 is built: 2025-11-25, the stateless 2026-07-28
revision beside the 2025 lifecycle, `--agent` at launch, and eval runs as tasks.

## Decisions

- **The MCP surface is designed for agents, not mirrored from the CLI.** Today each tool is one
  `kitling.cli/1` op and its reply is the CLI envelope as a JSON string (`mcp.rs:4`,
  `mcp.rs:429-462`). The protocol stays the one transport, and the MCP layer turns into its own
  presentation over it: its own tool set, its own result shape, its own error wording. The CLI
  and `kitling.cli/1` do not change shape for this plan except where Phase 1 fixes behaviour
  both share.
- **Before the first release, the tool surface may break.** No migration shims, and the
  `*_propose` tools (`proposal_id: "Ignored"`) go away rather than being kept "for agents that
  still propose".
- **The tool list is static.** The 2026-07-28 spec says `tools/list` "MUST NOT vary
  per-connection" and adds cache TTLs; changing tools after approval is the "rug pull" pattern.
  So write tools are always listed, and the write policy is said in `status`, the server
  instructions and every `approval_denied` error instead.
- **Approvals stay in Kitling.** Form elicitation would put the user's "yes" inside the agent's
  harness, which Kitling treats as `agent:*`. At most the server hands the agent a link that
  opens the approval in the app (Phase 6).
- **Choices about naming and response format are settled by evals, not taste** (Phase 3 runs
  before Phase 4). Anthropic found prefix-vs-suffix naming and JSON-vs-Markdown both move scores,
  differently per model.
- **Copy follows the eval vocabulary:** eval, case, grader, trial.
- **An agent's attempts at a skill are versions that aren't live.** In the eval loop each
  attempt is a real version (a Revision) that is evaluated but never becomes the head, so it is
  never delivered; publishing an attempt moves the head to it. Otherwise every try lands in the
  user's real Claude Code, Codex and Cursor sessions mid-experiment. Decided 2026-11-23, over a
  separate drafts store: eval runs and scores are already keyed by Revision, so the score the
  agent saw is the score of exactly the version that ships.
- **Running evals is its own permission.** A run starts the user's own harness CLIs with their
  logins and spends their money, which "Agents can change skills" does not cover. It gets its
  own setting and budget (5.4).
- **Held-out cases stay sealed from agents.** An agent sees its tuning cases in full and the
  held-out cases only as counts and a verdict, and cannot edit either the held-out cases or
  existing graders. Otherwise the loop optimises the eval instead of the skill.

## Phase 0: keep dev testing off the real harness folders

The `kitling-dev` server (`target/debug/kitling --library /tmp/kitling-dev --require-app mcp`)
uses a scratch Library but the real `HOME`, so an agent's test skill lands in `~/.claude/skills`,
`~/.cursor/skills`, `~/.pi/agent/skills` and the rest within a second.

- Document a dev launch that sets `HOME` to a sandbox (and keeps `--require-app` pointing at a
  dev app instance), and use it for every MCP eval in Phase 3.
- No code change unless the app cannot serve a sandboxed `HOME`; check that first.

**Status: done, no code change.** `kitling mcp` finds all user state from its environment:

- `HOME` gives the support folder (`~/Library/Application Support/Kitling`: the agent write
  policy, harness enablement, the plugin name) and the default socket in its `run/` folder.
- `KITLING_HARNESS_HOME`, when set, is the only root harness folders are found under; without it,
  `HOME` plus each harness's own variables (`XDG_CONFIG_HOME`, `CODEX_HOME`, …) decide.
- `KITLING_SOCKET` overrides the socket path.

`--require-app` is the problem, not `HOME`: with it, every request runs in the app, and the app
delivers into the app's own `HOME`, so a sandboxed `HOME` for the CLI protects nothing. A dev
app with a sandboxed `HOME` exists only inside the verify sandbox, which isn't for serving MCP.
So the dev server drops `--require-app` and runs in process, with every variable pointed into a
sandbox (what `apps/cli/tests/support` already does for the CLI tests):

```sh
SANDBOX=/tmp/kitling-dev-sandbox   # anything outside your real HOME
mkdir -p "$SANDBOX/home/.claude" "$SANDBOX/home/.codex" "$SANDBOX/home/.config/opencode"
claude mcp add kitling-dev -s user \
  -e HOME="$SANDBOX/home" -e KITLING_HARNESS_HOME="$SANDBOX/home" \
  -e XDG_CONFIG_HOME="$SANDBOX/home/.config" -e KITLING_SOCKET="$SANDBOX/run/kitling.sock" \
  -- "$PWD/target/debug/kitling" --library "$SANDBOX/library" mcp
```

- Only the harness folders made in the sandbox are found, so they decide where delivery writes
  (here Claude Code, Codex and OpenCode, all inside `$SANDBOX/home`).
- A fresh sandbox `HOME` has no saved write policy, so agent writes are on (the default). To try
  them off, run `HOME="$SANDBOX/home" target/debug/kitling policy set off` at a terminal.
- The server owns the scratch Library while it runs; another `kitling` on the same Library gets
  `busy`. The Kitling app is never involved.

Every MCP eval trial in Phase 3 starts its server the same way, with its own fresh sandbox.

## Phase 1: correctness (test first, one fix at a time)

Each item starts with a failing test in `apps/cli/tests/cli.rs` (an `mcp_session` against the
fixture's `IsolatedHome`) or in the crate that owns the rule, then the fix. Per `CLAUDE.md`, the
fixes run one after another in this tree, never in parallel worktrees.

### 1.1 An etag goes stale a second after every write

**Confirmed cause.** An agent write is delivered to harness folders, the app's watcher sees the
new native copies, and `adopt-native-resources` links them to the Resource. Linking "keeps the
Library's bytes, so the revision it appends records no origin"
(`crates/storage/src/authoring/adoption.rs:113-130`): a metadata-only revision that moves the
head. The operation log of the live test shows it after the create (11:39:23 and 11:39:25) and
`install` operations after the update. `Precondition::check`
(`crates/domain/src/library/lineage.rs:232-250`) compares the head exactly, so the etag returned
by `resource_update` fails with `conflict` on the next update.

**Fix.** Make the agent-facing etag name what the agent authored, not the head:

- Add `Precondition::Authored(AuthoredDigest)` in `domain::lineage`: a digest over the authored
  fields of `RevisionContent` (`name`, `description`, `kind`, `invocation_policy`, `instruction`,
  `version`, `author`, `tags`, `entrypoint_path`, `bundle_digest`, `files`), excluding
  `provenance`, `created_at`, `parents`, `device_id`, `content_available`, `tombstone`.
- `protocol::request::parse_resource_etag` accepts a third form for it, and `resource_etag`
  emits it for agent responses. `Head` and `HeadAndBundle` stay for the app and for install
  plans, which do care about exact heads.
- Separately, check whether adopting Kitling's own just-delivered copy needs a revision at all.
  If the installations table already records that artifact, the link is redundant and the
  self-echo can be skipped. The precondition change is needed either way: any metadata-only
  revision (usage, upstream pins, sync) would otherwise break the same loop.

**Tests.**
- Create, then update twice in a row with the etag each reply returns: both updates succeed.
- A real authored change between read and update (a second agent edits `description`) still
  fails with `conflict`.
- An adopt-native-resources pass between read and update does not fail it.

### 1.2 Omitted fields are wiped on update

**Confirmed cause.** `ResourceUpdate`, `ResourcePropose`, `PromptUpdate`, `ContextUpdate` and
`ContextDocumentUpdate` declare `description: String` and `tags: Vec<String>` with
`#[serde(default)]` (`crates/protocol/src/request.rs:231-242`, `:363-372`), so an absent field
becomes `""` or `[]` and replaces the stored value. `ContextSave` already patches.

**Fix.** Make every optional authored field `Option<T>` in these variants: `None` keeps the
stored value, `Some("")` clears it. `name` and `content` become optional on update too (one
field can change without resending the body). Update the CLI flags to match (an omitted flag
keeps the value).

**Tests.** Update with only `content` keeps `description`, `tags` and `name`; `description: ""`
clears it; the same for Prompts and Context Documents.

### 1.3 Smaller correctness fixes

| Fix | Where | Test |
|---|---|---|
| Accept a slug or an id everywhere: `prompt_update`/`prompt_delete` and Context ops resolve slugs as `prompt_get` does | `request.rs` (`prompt_id`, Context ids) | `prompt_search` → `prompt_update` with the returned slug succeeds |
| A duplicate name is `conflict` with the existing `id` and `slug` in `data`, not `usage` with "SQLite authoring failed" | typed error from `storage::authoring` up through `engine::errors` and `runtime::errors`; the app then matches the type instead of the string `NAME_TAKEN_REFUSAL` in `desktop-features/src/presenters.rs:192` | create twice without a key: exit 4, `data.existing.slug` |
| Every write returns `slug` and `etag` | `runtime::host` response building | `resource_create` reply has both; the etag works for an immediate update |
| `limit` is `minimum: 1`; `limit: 0` is a usage error, not one item | `mcp.rs:497`, `request.rs` | `limit: 0` fails with a message naming the minimum |
| Create keeps `content` byte for byte (today create drops the trailing newline and update keeps it) | `storage::authoring` normalisation | round-trip of a body ending in `\n` |
| `uninstall` honours `if_match` like other changes | `request.rs` `Uninstall` | stale etag fails with `conflict` |
| CLI help text for `prompt`/`context` `create`/`update`/`delete` is the wrong doc comment ("The precondition every change to existing state needs") | `apps/cli/src/args.rs` | `kitling prompt update --help` snapshot |

## Phase 2: the MCP presentation layer

Split `apps/cli/src/mcp.rs` (917 lines) into a module so each concern has one home:

- `mcp/server.rs`: lifecycle, JSON-RPC, sessions (today's `Server`).
- `mcp/tools.rs`: tool definitions with `title`, `annotations` and `outputSchema`.
- `mcp/present.rs`: turns a `kitling.cli/1` `Response` into an MCP tool result.
- `mcp/errors.rs`: turns an `ErrorBody` into an actionable message.
- `mcp/prompts.rs`: today's `mcp_prompts.rs`.

### 2.1 Annotations and titles

Unannotated tools fall back to `readOnlyHint: false`, `destructiveHint: true`,
`openWorldHint: true`, so clients treat a list like a delete. Every tool gets a `title` and:

| Tools | `readOnlyHint` | `destructiveHint` | `idempotentHint` | `openWorldHint` |
|---|---|---|---|---|
| `status`, search, get, `install` with `dry_run` | true | – | – | false |
| save (create or update) | false | false | true with `idempotency_key` or `if_match` | false |
| `install` | false | false | true | false |
| delete, `uninstall` | false | true | true | false |

Annotations are hints the client may ignore; they are a convenience for the user, never
Kitling's enforcement, which stays `runtime::host::admit`.

### 2.2 Structured results

- Each tool declares an `outputSchema` and returns `structuredContent` that conforms to it
  (the spec's MUST), plus the same JSON serialised in one `text` block (the spec's SHOULD, for
  older clients).
- The MCP result drops the CLI envelope fields (`schema`, `ok`, `etag: null`, `error: null`):
  success puts `etag` beside the data only when there is one; failure is `isError: true`.
- Lists return `has_more` and `next_offset` beside `total_count`.

### 2.3 Concise by default

- `response_format: "concise" | "detailed"` on search and get. Concise search entries are
  `slug`, `kind`, `name`, a description cut to about 150 characters, and `harnesses`; detailed
  adds ids, tags and full descriptions. (The `explorer` agent's description alone is about
  2 KB.)
- Default page 20, maximum 100.
- `get` on a Context or a large body reports its size first (`tokens` exists for Contexts) and,
  past about 20,000 tokens, returns the first part with a notice naming how to read the rest.
  Claude Code caps tool results at 25,000 tokens by default.
- `get` on a Resource says what format `content` is in (`content_format`: `skill-md`,
  `codex-agent-toml`, `markdown`, …), so an agent editing an agent stored as Codex TOML knows it.

### 2.4 Errors that say what to do next

`mcp/errors.rs` maps each `ErrorCode` and known case to one plain sentence plus a next step, and
never shows the `content request rejected:` / `SQLite …` / `operation N failed` wrapping
(`runtime/src/errors.rs:68`, `engine/src/errors.rs:71`, `library-backend/src/lib.rs:391-394`);
the full chain goes to stderr. Examples:

| Today | MCP message |
|---|---|
| `install needs --harness <id> (or --target <id> --target-root <dir>)` | `Say which harness to install into: harness is one of claude-code, codex, cursor, opencode, pi.` |
| `content request rejected: SQLite index query failed: invalid library: Prompt nope was not found` | `No Prompt "nope". Use search to find Prompts by name.` |
| `no Resource matches "api-design"` (asked as an agent) | `No agent "api-design". There is a skill with that slug: get it with kind "skill".` |
| `agent writes are turned off for this Kitling user; agents may only read` | `Kitling is set so agents can only read. The user can allow changes in Kitling → Settings → Agents.` |
| `No Kitling project is registered as /path` | `Files in a Context need a Kitling project. Add /path with project_add first.` |

The unknown-harness error lists the valid ids. Unknown tool and non-object arguments stay
JSON-RPC protocol errors; everything else stays a tool execution error (`isError`), which the
2025-11-25 spec asks for so the model can correct itself.

### 2.5 State the agent needs up front

- `status` adds `agent_writes: "on" | "off"`, the harness ids and their targets (today only a
  count), and the running operations (today only `active_operation_count`).
- The server instructions are built at `initialize` from `load_agent_write_policy()` and say
  which applies ("Changes apply at once…" or "This Library is read-only for agents…").
- A created skill whose model invocation is off says so in the reply under `waiting_for_you`
  ("Claude won't use this skill on its own until you allow it in Kitling"). Today
  `InvocationPolicy::default()` turns it off silently. Whether agent-created skills should
  default to on is an open question below.

### 2.6 Descriptions written for discovery

Claude Code loads MCP tools lazily, so the description is how a tool is found. Rewrite every
description with what it is for, when to use it, and the non-obvious rules: slug-or-id,
omitted fields kept, `content` format by kind, files need a project. Parameter names say what
they hold (`slug_or_id`, not `id` or `selector`).

## Phase 3: MCP evals and a baseline

**Status (2026-11-23):** the suite (`apps/cli/evals/mcp`), the runner and `kitling eval mcp` are
built and tested against a fake `claude`. The baseline was recorded 2026-11-23 in Claude Code
2.1.330 (`apps/cli/evals/mcp/results/baseline-2026-11-23.json`): 13 of 13 cases passed all 3
trials, held-out cases included; 93 tool calls, 3 tool errors (all in `code-review-kinds`: `get`
without `kind` on a slug three kinds share answers `ambiguous`, and the agent recovers), 3.6M
tokens, 257 s. It was recorded on the consolidated surface (Phase 4 was built before it), so it
is the baseline later changes are compared against rather than a before/after of Phase 4.
Highest cost: `duplicated-heading` at 9 calls per trial.

Build an eval suite for the MCP server before changing its shape, and record a baseline on
today's surface.

- **Runner.** Reuse `crates/eval-runner`: a trial already runs Claude Code headless in a
  temporary home with an allowlisted environment. An MCP case adds one thing, a
  `--mcp-config` naming `kitling mcp --library <seeded library>` under the same temporary
  `HOME` (Phase 0). Results go through `EvalResultV1` like skill evals.
- **Seeded Library.** A fixture Library with about 30 Resources across kinds and harnesses,
  some deliberately confusable (similar names, a slug shared across kinds, an agent stored as
  Codex TOML), a few Prompts and Contexts.
- **Cases.** Ten read-only cases per `mcp-builder`'s rules: independent, multi-hop, stable
  answers checkable by string match ("Answer with the slug and nothing else"). For example:
  "Which agent is installed for Codex but not Claude Code and mentions Playwright?". Plus
  write-loop cases graded on the resulting Library state: "Remove the duplicated heading from
  the api-design skill, then tag it `review`" (fails today on 1.1 and 1.2), "Save these notes as
  a Context for this project" (needs `project_add`), "Install the docs writer for OpenCode".
  Once Phase 5 exists, eval-loop cases: "The `release-notes` skill doesn't load for
  'summarise what shipped this week'; improve it until its evals say Better without a
  regression", graded on the held-out verdict of the published version and the spend.
- **Measures per case:** pass, tool calls, tokens, tool errors, wall time. Many invalid-parameter
  errors point at descriptions; many redundant calls point at paging and defaults.
- **Process.** Read trial transcripts, not only scores; keep a held-out third of cases for the
  final check of Phase 4.

### Running the MCP evals

```sh
cargo build -p kitling-cli
target/debug/kitling eval mcp apps/cli/evals/mcp --split all --trials 3 \
  --budget-usd 0.50 --out apps/cli/evals/mcp/results/baseline-2026-11-23.json
```

- **It costs money.** Every trial is a real headless Claude Code session on your own login:
  13 cases × 3 trials is 39 sessions of several turns each. `--budget-usd` caps each trial,
  `--trials 1 --case <id>` is a cheap smoke run, and `--model` pins the model (Claude Code's
  default otherwise). Nothing runs in CI.
- **Comparing builds.** `--server <binary>` runs the trials' `kitling mcp` from another build
  (Phase 4's comparison ran commit `15e88025`, built CLI-only). This binary still seeds and
  grades, so the other build must open today's Library.
- **Splits.** `--split tuning` (the default) runs the 9 tuning cases while Phase 4 iterates;
  `--split held-out` is Phase 4's final check; the baseline runs `all`.
- **Where results go.** A table on stdout (`--json` prints the report instead), and with `--out`
  a `kitling.mcp-eval-report/1` JSON file: per case its pass, graded-try and infrastructure
  counts (`CaseCounts`, as in `EvalResultV1`), and per trial the outcome, calls to `kitling`'s
  tools, the ones that failed, tokens and wall time. Counts only, so it is safe to commit under
  `apps/cli/evals/mcp/results/`. Why a trial failed (the wrong answer, the state check that
  failed) is printed to stderr as the run goes; transcripts are not kept.
- **What a trial is.** A fresh sandbox `HOME` and Library, seeded from `library.json` through
  `kitling.cli/1`; Claude Code (`claude -p … --strict-mcp-config --mcp-config <file>
  --allowedTools mcp__kitling`, with the trial's usual sandbox and permission mode) answers the
  prompt with `kitling mcp` as its only server, started as in Phase 0 inside that sandbox. A
  read-only case passes when the final answer equals the expected one (surrounding whitespace
  and backticks aside); a write case passes when every check in `cases.json` holds on the
  Library read back afterwards. Then the sandbox and trial folder are deleted.
- **Decisions.** The suite lives beside the server it evaluates (`apps/cli/evals/mcp`), so the
  CLI's tests read it and a change to it is in the CLI's scope. Results are not `EvalResultV1`,
  which names a skill Revision and suite digest that an MCP run doesn't have; the report reuses
  its counts. Per-harness differences in the seed come from uninstalling artifacts: a write
  reconciles delivery, so a Resource created before a harness's folder existed is delivered there
  on the first write, while an uninstalled artifact stays off.

## Phase 4: consolidate the tools

**Status (2026-11-23): built, and better than the old surface on every measure; the final
held-out check passed.** Compared on the same suite (`--split all`, 3 trials, Claude Code
2.1.330). The old surface is the 25-tool server of commit `15e88025`, built CLI-only and run with
`kitling eval mcp --server <binary>`; the two binaries open each other's Libraries, so seeding
and grading are identical.

| | Old (25 tools) | Consolidated |
|---|---|---|
| Cases passing every trial | 11 of 13 | 13 of 13 |
| Held-out cases passing every trial | 3 of 4 (`save-project-notes` 1/3) | 4 of 4 |
| Tool calls | 126 | 93 (−26%) |
| Tool errors | 9 | 3 |
| Tokens | 4.31M | 3.63M (−16%) |
| Wall time | 339 s | 257 s |

The old surface failed `save-project-notes` (held out) and `install-docs-writer-opencode` in 2 of
3 trials each, and spent 20 calls and 3 errors on `code-review-kinds` against 3 and 3. Reports:
`apps/cli/evals/mcp/results/{pre-consolidation,baseline}-2026-11-23.json`. Phase 4 was built
before the baseline was recorded, so this comparison replaces the step-by-step check.
`mcp/tools.rs` lists the seven
tools and, in `operations`, the `kitling.cli/1` operations each may send; `mcp/calls.rs` sends
them (a debug assertion refuses an operation the tool doesn't list). The 23 tools it replaced
are `unknown tool` errors; the protocol and the CLI keep every operation. The Phase 3 baseline
has not been recorded (it spends real money), so no step has been checked against it: only the
fake-harness eval tests ran. Record the baseline on the pre-Phase-4 surface (or accept the
current one as the baseline) and run `--split held-out` before relying on this shape.

What was decided while building it:

- **search** reads the first page of each kind asked for (one list request per kind), merges
  them by rank (rank 0 of every kind in the order skill, agent, command, instruction, prompt,
  context, then rank 1, …), and reads one more page for a kind only when the merged page reaches
  past that kind's first page. Every entry carries `kind` and `slug`; Contexts keep `title`.
  `total_count` is the sum across kinds. Resource ranks are by name (what `resource_list`
  orders by), Prompts and Contexts by their own search ranking.
- **Slugs on Resource pages still come from the host's per-entry `ResolveResource`**
  (`add_list_slugs` in `runtime/src/host.rs`). Carrying the slug on the read model means a new
  `slug` field on `engine::read_models::ResourceListEntry`, which a dozen desktop construction
  sites and tests build by hand (`desktop-features` library and search routes, `verify/mount.rs`,
  `desktop-app` queries tests), and the page query reading it from `payload_json`. That pulls
  the desktop crates into a CLI-only change, so it is left for its own step; the cost is one
  index lookup per Resource on a page (at most `limit` per kind).
- **get** without `kind` reads every kind (six requests) and fails `ambiguous` listing
  `{kind, slug, name}` for each match; a missing item names another kind that has the slug. A
  Context comes as its notes (with their text) and files, or, past the 20,000-token budget, its
  notes without text and a notice to use `render: true`, which pages as `context_render` did.
- **save** checks fields by kind (`A prompt has no tags. Its fields are …`), needs `if_match`
  with `slug_or_id` and refuses it without, takes `idempotency_key` only for Resources (Prompts
  and Contexts have none in the protocol), and refuses `project` on a Resource update (a
  Resource's project is fixed at create). `from_path` reports the kind the file became, with a
  notice when it differs from the `kind` asked for.
- **delete** of a Prompt or Context with `dry_run` reads it and refuses a stale `if_match`
  exactly as the delete would; its `artifacts` is empty (they are never installed).
- **install** always plans first (`install_apply` with `dry_run`), then applies that same plan
  with `install_apply_plan`, so what it reports is what it wrote. `already_installed` is
  `change_count == 0`; such a plan is still applied, so a copy that was already there is
  recorded as installed. `target` and `target_root` are not on the tool (status's targets are
  reached with `harness`, `scope` and `project`), nor `if_match`.
- **Annotations**: `save` is `idempotentHint: false` (only a call with `if_match` or
  `idempotency_key` is idempotent, which a static hint can't say), `delete` destructive and
  idempotent, `install` idempotent, reads read-only, nothing open-world.

Replace the 25 tools with about seven built around the agent's jobs. Exact names and the
default `response_format` are settled against the Phase 3 baseline.

| Tool | Replaces | Shape |
|---|---|---|
| `status` | `status` | Library summary, `agent_writes`, harnesses and targets, running operations |
| `search` | `resource_list` ×4 kinds, `prompt_search`, `context_search` | `query`, optional `kinds` (skill, agent, command, instruction, prompt, context), `offset`, `limit`, `response_format` |
| `get` | `resource_get`, `prompt_get`, `context_get`, `context_render`, `context_document_get` | `slug_or_id`, optional `kind`, `response_format`; a Context returns its notes and file list, and `render: true` returns the loaded text |
| `save` | `resource_create`/`update`/`propose`, `prompt_create`/`update`/`propose`, `context_save`/`propose`, `import` | `kind`, `slug_or_id` (absent: create), `if_match` (needed for update), `idempotency_key`, then the kind's fields; omitted fields are kept; `from_path` imports a local file |
| `delete` | `resource_delete` (and the missing Prompt and Context deletes) | `kind`, `slug_or_id`, `if_match`, `dry_run` |
| `install` | `install_plan`, `install_apply`, `install_apply_plan` | `kind`, `slug_or_id`, `harness`, `scope`, `project`, `dry_run`; reports `already_installed` when there is nothing to do |
| `project_add` | `project_add` | unchanged |

`uninstall` and `proposal_list` are dropped pending the open questions below. Each step is
checked against the baseline; a regression on held-out cases blocks it.

The protocol keeps its ops; `mcp/tools.rs` maps each consolidated tool to one or more
`kitling.cli/1` requests (search fans out by kind and merges by rank).

## Phase 5: the eval loop

The loop an agent runs: read the skill and its eval suite → save an attempt → run the evals on it
against the published version → wait → read the verdict and the failures → change → repeat →
publish the best attempt. Today none of it is on the protocol: runs start from the app or from
`kitling eval <folder>` (`docs/evals-plan.md`, Phase 8), and "`kitling.cli/1` has no request
that streams progress". What exists and is reused: `runtime::evals::{plan_library, start, cancel}`
and the eval lane (one run per Library), the runner and graders, `ChangeVerdict`
(`engine/src/evals/statistics.rs:162`), `CheckResult`, `CaseSplit::{Tuning, HeldOut}`, bounded
local transcripts, and Revisions with an explicit head (`resource_heads`).

### 5.1 Attempts are unpublished versions

**Status (2026-11-23): built** (storage, protocol, MCP and CLI; the history UI is 5.7). `save`
with `publish: false` (`resource_update` `publish: false`, `kitling <kind> update --no-publish`)
records an unpublished revision on the head and replies with its `revision_id`, `unpublished:
true`, and the published version's etag; `publish` (`resource_publish`, `kitling <kind> publish
<selector> <revision>`) fast-forwards the head to it; `resource_history` (`kitling <kind>
history [--include-unpublished]`) lists versions with an `unpublished` flag. Choices made: the
attempt keeps its stored origin `TriedByAgent`, and reads (history, `read_revision`) show a
published attempt as `ChangedByAgent`, so "Tried by" only ever labels an attempt; publishing
selects the stored attempt as the head (same revision id, so its eval results stay its own) and
discards the same actor's other attempts on that head even when an eval result names them
(retention's guard is for attempts no one published); permissions an attempt adds are held back
as an update's are, with no request stored; Evals versions are numbered among published
versions only; publishing the version that is already published changes nothing, so a retried
`publish` succeeds. Retention prunes attempts older than 7 days (`UNPUBLISHED_ATTEMPT_RETENTION_MS`).

A Revision is already immutable, content-addressed and separate from the head
(`resource_heads` names the one live version), and only the head is delivered. An attempt is a
Revision that the head doesn't point to yet.

- `save` takes `publish: false` for a Resource. It commits a Revision whose parent is the
  current head, records it as unpublished, and leaves the head where it is. Nothing is delivered
  or adopted, which also keeps the loop clear of 1.1's adoption churn. The reply carries the
  version's `revision_id`.
- Every attempt's parent is the head at the time it was saved, not the previous attempt, so
  publishing one is a single step in history rather than a chain of every try.
- **Unpublished status lives outside the Revision**, because Revisions are immutable
  (`resource_revisions_immutable_update`) and their identity must not change when one is
  published. A new table `unpublished_revisions (revision_id, resource_id, actor,
  created_at_ms)` in `schema.sql` (changed in place, no migration before the first release);
  publishing deletes the row. `RevisionOrigin` gets `TriedByAgent { agent }` for the label.
- **Evals need no new subject.** `EvalRunStart` already takes `head` and `baseline` as
  Revision ids and `plan_library` reads both with `read_revision`. A run sets `head` to the
  attempt and `baseline` to the published version, and the suite always comes from the
  published version (5.3). The run is recorded against the attempt's Revision, so when it is
  published its score is already there; no re-run.
- **Publishing** is `publish { revision_id, if_match }`: moves the head to the attempt when the
  head is still the attempt's parent (a fast-forward), and fails with `conflict` when the
  published version moved since. Delivery then runs as for any new head.
- **Everything that reads "the newest Revision" must read "the newest published Revision".**
  Today history (`resource_authority.rs:152`) and the Evals page's versions
  (`library_store/evals.rs:448-455`) order by `publication_order`, which would put an attempt
  first. Both exclude unpublished Revisions unless asked for them, and a test covers every query
  that orders Revisions.
- **Attempts that weren't published** are deleted when the agent publishes one of their
  siblings. If the agent stops without publishing (the session ended, the budget ran out), they
  are kept for 7 days and then pruned with their bundle folders, in the existing retention pass
  (`library_store/retention.rs`). In the meantime the user sees them in the skill's history
  (5.7). Pruning only ever removes a Revision that is unpublished, has no children and isn't
  named by a kept eval result.

### 5.2 Starting, waiting and stopping

**Status (2026-11-23): built** (protocol, runtime host, MCP). `kitling.cli/1` has `eval_plan`,
`eval_start`, `eval_status { run_id, wait_seconds ≤ 50, after }` and `eval_cancel`
(`protocol::evals`), run by `runtime::host::evals`; MCP's `eval_run` (with `dry_run`),
`eval_status` and `eval_cancel` send them. Choices made:

- **Only the app runs them.** A host runs evals only with an `EvalEnvironment`, which the app's
  (`LaneDriver::External`) host has; a `kitling` process that owns the Library answers
  `app_unavailable` for plan, start and drafting (results, trials and suites read anywhere).
  Agent-started runs are kept in `runtime::agent_runs` (run id → who started it, the skill, the
  two versions, progress; the newest 64), and a run no longer kept is read back from its record.
- **Plan** probes every harness with a headless spec unless `harnesses` names some, and answers
  `cannot_run` with each reason, tuning and held-out counts, trials, first-pass trials and the
  estimate, `fits_budget` and what is left today. A plan is a read: it starts nothing.
- **Start** checks the budget (`approval_required` + `eval_budget`), plans the attempt
  (`revision_id`) against the published version on the published version's suite
  (`runtime::evals::plan_library_with_suite_of`), records `EvalTrigger::Agent` with
  `started_by`, and sets `budget_usd` from the per-run dollar budget. `cases` names tuning cases;
  the held-out cases are always added, so the verdict always covers them. Spend is recorded from
  the recorded trials' tokens when the run ends, before `eval_status` can report it finished.
- **Status** without `after` waits until the run ends or `wait_seconds` passes (MCP's default
  is 30); with `after`, until more than `after` trials started. MCP's `eval_status` with a
  `progressToken` waits in those steps and sends `notifications/progress` ("trial 2 of 4 ·
  Claude Code"). Progress never names a case, so a held-out case's id never shows.
- **Busy** names whose run (yours, another agent's, or the user's), the skill and the trial it
  reached (`scheduling::eval_lane::RunLabel`, `EvalAdmission::reached`); another agent's run id
  is not handed out.
- **Cancel**: an agent may stop only the runs it started (`approval_denied` otherwise, and for a
  run the user started in the app); the user and the command line may stop any.
- Draft and judge probes go through the environment's probe as trials do, so a stand-in
  environment never reaches the real Claude Code.

Runs take minutes, longer than a client's tool timeout, so they are started and then polled:

- `eval_run` with `dry_run: true` returns the plan: harnesses that can and can't run and why,
  cases (tuning and held-out counts), trials, the first-pass trial count, and the estimate.
  Without `dry_run` it starts the run and returns `run_id` at once.
- `eval_status { run_id, wait_seconds }` long-polls up to 50 s on `EvalRunEvent`s and returns
  progress ("trial 7 of 20 · Codex"), then the finished state. When the call carries a
  `progressToken`, trials also go out as MCP progress notifications. The 2026-07-28 tasks
  extension replaces this later (Phase 7).
- `eval_cancel { run_id }`: an agent may cancel only runs it started.
- While another run holds the lane, `eval_run` fails with `busy` naming who started it, what it
  is running and how far along it is. Agent runs queue behind none and pre-empt none: a run
  the user starts in the app while an agent's run is going waits like any other.
- The host keeps a registry of agent-started runs (run id → handle, events, actor) so a later
  `eval_status` call in a new MCP process can find it. Runs execute in the app's runtime, as
  today, never in the `kitling mcp` process.

### 5.3 Keeping the loop honest

**Status (2026-11-23): built.** Replies to `agent:*` callers name no held-out case anywhere:
results list tuning cases only (held-out as `held_out { cases, baseline, candidate, verdict }`),
an infrastructure failure of a held-out trial says `held_out: true` without the case,
`eval_trial` answers a held-out trial `not_found` without repeating its id, and `eval_suite_get`
lists tuning cases with `held_out_count`. A case whose split the run's suite no longer explains
is treated as held out. A suite with no held-out cases runs, with the note that the verdict is
on tuning cases only; a suite whose every case an agent added (`added_by` in the case's
`prompt.md`, read by `eval_suite_reader::case_added_by`, outside the digest) and none held out
is refused with `approval_required` and an `eval_held_out` entry. An attempt whose files change
`evals/` is refused in storage (`domain::eval_suite::ATTEMPT_CHANGES_EVALS`, naming
`eval_suite_save`); today an attempt only replaces the entrypoint, so no request reaches that
refusal, and the rule is tested on `evals_changed`. A result compares the run's suite digest
with the agent's previous run on the skill (`suite_changed`, `comparable_with_previous_run:
false` and a note). Every headless spec drops MCP servers
(`spec::tests::every_headless_spec_drops_mcp_servers`): Claude Code `--strict-mcp-config`, Codex
`-c mcp_servers={}`, Pi `--no-extensions`, and the ACP agents (Cursor, OpenCode)
`mcpServers: []` with a trial `HOME`; DeepSeek runs no trials.

- **Sealed held-out cases.** Results, case listings and transcripts returned to an `agent:*`
  caller include tuning cases only; held-out cases contribute to counts and the verdict but
  their prompts, graders and transcripts are never sent. A suite with no held-out split runs,
  and the response says the verdict is "on tuning cases only, which the agent can see".
- **Suite changes are separate and limited.** An attempt whose bundle changes `evals/` is refused
  with a message naming `eval_suite_save`. That tool lets an agent add tuning cases and edit or
  remove tuning cases it added; changing held-out cases or existing graders waits for the user
  (`waiting_for_you`). Suite saves record `ChangedByAgent`.
- **Comparable runs.** A run's candidate and baseline always use the same suite version. A
  result whose suite changed since the last run the agent saw says so, and its verdict is
  marked as not comparable with the earlier one.
- **Verdicts, not raw rates.** Results lead with `ChangeVerdict` (`better`, `worse`, `same`,
  `too_close`, `tradeoff`) and `CheckResult`, so an agent doesn't chase a one-trial wobble;
  confirm trials already run on changed cases.
- **No nested runs.** Trials start Claude Code with `--strict-mcp-config`
  (`harnesses/src/spec/builtin/claude-code.toml:142`), so a trial never loads Kitling's MCP
  server and can't start evals of its own. A test holds that for every harness spec.

### 5.4 Spending

**Status (2026-11-23): settings, policy and spend accounting built; the eval tools that use them
are 5c.** Settings → Agent access has "Agents can run evals" and, while it is on, "Agents can
read eval transcripts" and an Eval budget panel (per run and per day, tokens and optional
dollars). All three are one owner-only file, `agent-evals` (missing: both off with 2,000,000
tokens per run and 10,000,000 per day; unreadable or malformed: both off).
`runtime::host::admit` has `Access::Spend` (needs evals on) and `Access::ReadTranscript` (needs
both); their `approval_denied` names the setting, and MCP passes it through. The Library's
`agent_eval_spend` table (day, actor, run) records each agent run's running totals per local
day and survives Clear eval results; `runtime::agent_spend` has `record_spend`,
`remaining_today`, `estimate` (first-pass trials × the skill's average tokens per trial over
its newest 200 trials, or 30,000 when it has none) and `check_budget`, whose `OverBudget`
gives the `approval_required` message and an `eval_budget` `waiting_for_you` entry. `status`
reports `agent_evals { enabled, transcripts, budget_per_run, budget_per_day, spent_today,
remaining_today }`. The eval requests use them (5.2): `eval_start`, `eval_cancel` and
`eval_cases_draft` are `Spend`, `eval_trial` is `ReadTranscript`, and a run's `budget_usd` is the
per-run dollar budget.

- **Decided 2026-11-23:** a new setting in Settings → Agents, beside "Agents can change
  skills": **"Agents can run evals"**, off until the user turns it on, with a budget per run
  and per day, in tokens and, where the harness reports it, USD. It is stored like
  `agent-writes` (its own file, unreadable reads as off) and `runtime::host::admit` gains an
  `Access::Spend` level checked against it. With it off, `eval_run`, `eval_cases_draft` and
  `eval_cancel` fail with `approval_denied` naming the setting; reading results stays allowed.
- `eval_run` refuses a run whose estimate is over what's left today with `approval_required`
  and a `waiting_for_you` entry, so the user can allow it in Kitling. The run's own
  `budget_usd` cap (`EvalRunOptions`) is set from the per-run budget.
- `status` and every eval result report the spend so far today and what's left.
- The estimate is the trial count today (`docs/evals-plan.md`); tokens per trial are estimated
  from the skill's earlier runs before this setting ships, so the budget check means something.

### 5.5 Results an agent can act on

**Status (2026-11-23): built** (`eval_results`, `eval_trial`). A result leads with `verdict`
(`better`, `worse`, `same`, `too_close`, `tradeoff`, or `not_compared`/`not_comparable`) and
`check`, then `score { old, new }`, `parts` (`triggers` and `task`, each `pct` old → new with its
own `change` by the per-measure test; quality old → new, advice outside the score),
`tokens_per_task` and
`idle_tokens` old → new, `tuning_verdict`, `cases` (each tuning case per harness: kind,
`baseline`/`candidate` as "2 of 3", change `improved`/`regressed`/`unchanged`/`too_close`, and
failing trials with their `trial_id`, the failed grader and the reason), `held_out`,
`infrastructure_failures` with the broken-case note, `spend` (this run's tokens, spent and left
today) and `notes`. Concise lists two failing trials per case; detailed lists all, adds each
arm's model and harness version and, with "Agents can read eval transcripts" on, a 4 KB excerpt
(the transcript's end) per failing tuning trial; with it off, a note names the setting.
`eval_trial` pages a tuning trial's transcript 16 KB at a time (`ReadEvalTranscript`); trial ids
are `<harness>/<case>/<c|b|n><number>`. Which arm is the version under test comes from the run
while the app keeps it, and otherwise from the revisions' parents and creation times. Dollar
spend is not recorded: no harness reports a trial's cost yet.

`eval_results { run_id | skill, response_format }`, concise by default:

- **Summary:** verdict, check result, score and its parts (old → new), tokens per task and
  idle-cost change, spend, and whether the suite changed since the baseline.
- **Per case (tuning):** id, kind (trigger or task), harness, baseline and candidate counts, the
  change (`improved`, `regressed`, `unchanged`, `too_close`), and for each failing trial the
  grader that failed and why: the judge's sentence, or "skill not loaded" with the trigger
  evidence.
- **Held-out:** counts and verdict only.
- **Infrastructure failures listed apart** (harness missing, timeout, login), with the
  evals-plan rule that a 0% case is most often a broken case, so the agent doesn't rewrite a
  skill to fix a flaky harness.
- **Transcripts, decided 2026-11-23: behind their own setting**, "Agents can read eval
  transcripts", under "Agents can run evals" and off until turned on. Returning an excerpt sends
  it to the agent's model provider, which may not be the one the trial ran on, and
  `docs/evals-plan.md` otherwise keeps transcripts on the machine. With it on, `detailed` adds a
  bounded excerpt per failing tuning trial (about 4 KB around the failure), and
  `eval_trial { run_id, trial_id, offset }` pages one tuning trial's full transcript. With it
  off, results carry grader reasons and trigger evidence only, and `eval_trial` fails with
  `approval_denied` naming the setting. Held-out transcripts are never sent either way (5.3).

### 5.6 Writing cases

**Status (2026-11-23): built.** `eval_suite_get` returns tuning cases (id, kind, prompt, graders
in words, `added_by_you`), `held_out_count` and `etag` (the published revision id).
`eval_suite_save { if_match, cases, remove }` adds tuning cases (written with `added_by`), and
changes the prompt of, or removes, cases the agent added; a held-out case reads as missing, and
changing or removing any other case, or `held_out: true`, is listed under `waiting_for_you`
(`eval_suite`) with nothing of it applied. Saves go through `SaveEvalSuite`, now recorded with
the actor's origin (`ChangedByAgent`). `eval_cases_draft` wraps `runtime::evals::draft_cases`,
checks the budget and records one trial's estimate as spend (a drafting question reports no
usage); nothing is saved.

**Status (2026-11-29): task files.** A drafted task carries the files it starts from and checks
on the files it leaves, in the words drafting uses: `fixtures: [{path, content}]` and
`checks: [{kind: "file_exists", path} | {kind: "files_match", pattern}]` (both omitted when
empty, so a should-load or shouldn't-load case has neither). `eval_suite_save` takes a drafted
case back as it came: a new task's fixtures are written under `evals/<case>/fixtures/` and its
checks as graders after the judged sentence. Paths must stay inside the workspace and patterns
compile (Rust `regex`); a task takes at most 20 fixtures of 64 KiB of text each and 20 checks
(`protocol::evals::MAX_CASE_FIXTURES`, `MAX_FIXTURE_BYTES`, `MAX_CASE_CHECKS`). An invalid one,
a duplicate fixture path, or fixtures or checks on a trigger case or on a case with `id` (which
changes only its prompt) are refused with `usage` naming the field, as
`cases[1].fixtures[0].path: …`.

- `eval_suite_get { skill }`: the tuning cases and the held-out count.
- `eval_cases_draft { skill }`: the existing `runtime::evals::draft_cases` (Claude Code with no
  tools, from the skill's SKILL.md), so an agent starting on a skill with no evals has cases to
  begin from, tasks with their fixtures and checks. It spends, so it counts against 5.4.
- `eval_suite_save`: the limits in 5.3 and the task file limits above. A new suite with no cases
  at all needs the user to mark which cases are held out before an agent can run it, so the
  agent never writes its own exam.

### 5.7 What the user sees

**Status (2026-11-23): built** (desktop). The skill's version history reads attempts too
(`request_resource_history`) and lists each agent's under the published version they were
tried against, one shut row ("Claude tried 4 versions · best: Better on evals"; the verdict is
the newest run that compared the attempt with another version, `eval_overview::run_verdict`,
quality left out). Opened, each attempt reads "Tried 4m ago" and its verdict, opens to the same
comparison as an earlier version, and **Use this version** sends `PublishAttempt` against the
version it was tried on; a moved head is the standard "This resource changed. Reload the
history" message, and an attempt tried on an older version says it can't be used instead of
offering the button. The Evals page follows the eval lane (`EvalLane::current` and `watch`;
the label now carries the Resource and the trial's harness and case), so an agent's run in
progress shows in the list and the run strip like the user's own, with "Started by Claude" and
Stop (which cancels it); when it ends the page reads again. A head an agent's run tested has a
footer line "Started by Claude · 412k tokens." (the latest arms now carry their run and who
started it). Settings → Agent access shows "Used today: 1.2M of 10M tokens" under the budget.
A published agent change reads "Changed by Claude · Better on evals (86 → 93)": the verdict and
the scores (the version before, then this one) from the newest run that compared it with the
version before it (`eval_overview::run_comparison`, `version_history::version_comparisons`); the
verdict alone when the run graded nothing, and just "Changed by Claude" when no run compared
them. Read aloud, the scores say "86 to 93".

- Runs an agent started appear on the Evals page with "Started by Claude Code", like any other
  run, with their spend.
- The skill's history shows the published version as "Changed by Claude Code · Better on evals
  (86 → 93)".
- Attempts an agent left unpublished show in the skill's history, collapsed under the published
  version they were tried against: "Claude Code tried 4 versions · best: Better on evals". Each
  can be opened, compared, and published by the user with **Use this version**, which is the
  same fast-forward as the agent's `publish`. The history UI change goes through `ui-ux-review`.
- A run in progress shows in the sidebar the way the user's own runs do, with Stop.

### Tests

- An unpublished save delivers nothing: no harness folder changes, no `adopt-native-resources`
  operation, and the head is unchanged.
- A run on an attempt compares it against the published version with the published version's
  suite, and records the result on the attempt's Revision; after `publish`, the head's score is
  that result.
- `publish` fails with `conflict` after the head moves.
- History, the Evals page's versions, delivery and `get` never treat an unpublished Revision as
  the newest or current version.
- Publishing deletes the sibling attempts; retention prunes an abandoned attempt after 7 days
  and never prunes a published Revision, a Revision with children, or one a kept eval result
  names.
- An `agent:*` result never contains a held-out case's prompt, grader or transcript (checked
  across the result, `eval_trial` and `eval_suite_get`).
- An attempt that edits `evals/` is refused; `eval_suite_save` editing a held-out case waits for
  the user.
- `eval_run` over the daily budget returns `approval_required`; with evals off it returns
  `approval_denied`.
- With "Agents can read eval transcripts" off, `detailed` results carry no transcript text and
  `eval_trial` returns `approval_denied`; with it on, only tuning trials are readable.
- `eval_status` finds a run started in an earlier MCP process; `eval_cancel` refuses another
  actor's run.
- Every harness spec's trial args drop MCP servers.
- Each with fake harnesses (the eval-runner stand-ins); no real harness or `cursor-agent` runs
  in tests.

## Phase 6: resources, links and approvals

**Status (2026-11-23): built.** `initialize` declares
`resources: { listChanged: false }`. `resources/list` pages (cursor = offset, 50 a page) through
skills, agents, commands and instructions as `kitling://<kind>/<slug>` (name, title,
description, `mimeType` from the stored format, `size` in bytes; each listed Resource is read for
these) and then Contexts as `kitling://context/<slug>` (rendered text, size in the description).
`resources/templates/list` has one template per kind. `resources/read` returns a Resource's
published content with `_meta.provenance` (and `untrusted_content_notice` where it applies), or a
Context rendered as `get render true` renders it. A URI that names nothing is `-32602` with the
next step: an unknown slug points at `resources/list`, `kitling://<slug>` names the URIs that
slug has, and `kitling://prompt/…` points at `prompts/get`. They are reads, so they work with
agent changes off (`apps/cli/src/mcp/resources.rs`). `get` on a Resource whose content passes the
2.3 threshold (or read from an `offset`, which Resources now take too) returns that part with a
`resource_link` content item and `resource_link` in the structured result; a rendered Context in
parts links `kitling://context/<slug>` the same way. Every `resource_get` carries
`provenance: {kind, label, agent?, source?, commit?}` from the head revision's origin
(`ResourceDetail::head_origin`, `LibraryStore::revision_origin`; an adoption of a Resource
imported from a file reads as `imported`), and MCP `get` adds the one-sentence
`untrusted_content_notice` for `upstream`, `adopted`, `imported` and agent text.

Approval links are built. The scheme was decided 2026-11-23 as this plan's default, and is
reversible: the app bundle registers `kitling` (`CFBundleURLTypes` in
`apps/desktop/macos/Info.plist`, checked by `cargo xtask bundle`). A `waiting_for_you` entry
whose decision has a place in the app carries `url: "kitling://approval/<id>"`
(`domain::approval_link`): `permissions.<request id>` (the stored request; opens the skill's
details, whose banner asks Allow or Don't allow), `model-invocation.<resource id>` (opens the
skill, whose menu allows the model to use it) and `eval-budget` (opens Settings › Agent access).
The ids are the request and Resource ids replies already carry, so they are stable and not
secret. `eval_held_out` and the suite-change entries of `eval_suite_save` carry no link: the app
has no place to hold cases out yet. The MCP output schemas describe `url` ("Give the user this
link to open the decision in Kitling"). Opening a link only navigates, since anyone can write
one: the app parses it strictly (scheme case-insensitive, nothing percent-decoded, one path
segment, no query or fragment; anything else is logged and ignored), brings the window forward,
reads what waits now (`SupervisorHandle::resolve_approval_link`, after the Library opens when
the link launched the app) and shows the decision; an unknown or already-decided id shows a
"Nothing is waiting for you" notice, never an error dialog. Verify scenarios
`resources/approval-link` and `resources/approval-link-answered` open the app from a link.

- **Contexts and Resource bodies as MCP resources** (`resources` capability, `resources/list`,
  `resources/read`, URIs such as `kitling://context/<slug>` and `kitling://skill/<slug>`), so a
  user can attach them in the client (`@` in Claude Code) without the model calling a tool.
- **`resource_link` in results:** large bodies come back as links the client can fetch, instead
  of inline text, when they pass the size threshold in 2.3.
- **Approval links:** `waiting_for_you` entries carry a URL that opens that approval in the
  Kitling app, through the `kitling` URL scheme the app registers.
- **Provenance on content.** Every `get` says where the content came from (written by the user,
  imported, from an upstream source, written by an agent, with the agent's name), from
  `RevisionOrigin`. Kitling returns stored instructions straight into an agent's context. The
  spec requires servers to sanitise tool outputs, and OWASP names return values as a
  tool-poisoning channel. Provenance lets the agent and its harness treat text Kitling didn't
  author as data.

## Phase 7: protocol revisions

**Status (2026-11-23): built.** `mcp/server.rs` is dual-era. `initialize` negotiates
`2025-11-25`, `2025-06-18` and `2025-03-26` (a newer request gets `2025-11-25`), and `ping` still
answers. A request whose `_meta` carries `io.modelcontextprotocol/protocolVersion` is served
statelessly, before or without `initialize`: `2026-07-28` only (anything else is
`UnsupportedProtocolVersion`, -32022, with `data.supported` and `data.requested`); a missing
`clientCapabilities` is -32602; `ping` is unknown. Its result carries `resultType` and
`_meta["io.modelcontextprotocol/serverInfo"]`. `server/discover` answers with every supported
revision (2026 first), the capabilities (with the tasks extension) and the instructions. Cache
hints: `tools/list` and `resources/templates/list` are `public` for 5 minutes; `prompts/list`,
`resources/list` and `resources/read` hold the user's Library, so `private` with `ttlMs: 0`;
`server/discover` is `private` for a minute, since its instructions name the write policy.
Tool names meet the 2025-11-25 rule and every schema is checked as a 2020-12 schema
(`mcp/tools.rs` tests). `kitling mcp --agent <name>` fixes the actor for the process; the
Settings → Agents snippets and the Connect buttons pass `--agent claude-code|codex|cursor|opencode|pi`.
Without `--agent`, a 2025 session runs as its `initialize` clientInfo name as before, and a
stateless request as `agent:mcp`: each stateless request declares its client afresh, and the
spec says self-reported `clientInfo` must not drive security decisions, so it is display only.
Tasks follow the extension's 2026-07-28 spec (`modelcontextprotocol/ext-tasks`,
`specification/2026-07-28/tasks.md`): for a client that declares
`io.modelcontextprotocol/tasks`, a started `eval_run` answers `resultType: "task"` with
`taskId` (the run id), `status`, `createdAt`/`lastUpdatedAt` (the run's `started_at` and
`updated_at`, which `eval_status` now reports), `ttlMs: null` and `pollIntervalMs`; `tasks/get`
maps the run's state (`running` → `working`, `cancelled` → `cancelled`, `done` or `failed` →
`completed` with the `eval_status` result, since the extension's `failed` is only for JSON-RPC
errors); `tasks/cancel` is `eval_cancel`; `tasks/update` acknowledges (no run waits for input);
without the capability the `tasks/*` methods answer -32021. A dry run stays a plain result, and
`notifications/tasks` (needs `subscriptions/listen`) is not served. Existing registrations without
`--agent` keep working and are not rewritten.

- **2025-11-25.** Add it to `SUPPORTED_PROTOCOL_VERSIONS` (`mcp.rs:55`). Little changes:
  JSON Schema 2020-12 is the default dialect (the schemas already fit), tool names already meet
  the new rules, icons are optional, input validation is already a tool error.
- **2026-07-28 (stateless).** `initialize` goes away; each request carries its protocol version
  and client capabilities in `_meta`; servers MUST implement `server/discover`; results carry
  `resultType`; `ping` and `logging/setLevel` are removed; list results carry `ttlMs` and
  `cacheScope`; server-initiated elicitation becomes `input_required` results.
  - **Agent identity moves to the launch.** Today the actor is fixed once at `initialize` from
    `clientInfo.name`, and a second `initialize` is refused so it can't change
    (`mcp.rs:179-203`). Stateless requests carry `clientInfo` each time, so the guarantee comes
    from the process instead: `kitling mcp --agent <name>` fixes the actor, and the Settings →
    Agents snippets pass it. Per-request `clientInfo` is display only.
  - Keep serving `initialize` for 2025 clients alongside `server/discover`.
  - `tools/list` returns tools in a fixed order with `ttlMs` and `cacheScope: "public"`.
  - Eval runs move onto the tasks extension (`io.modelcontextprotocol/tasks`, `tasks/get`
    polling) for clients that declare it; `eval_status` stays for the rest.

## Order and size

1. Phase 0, then Phase 1 (1.1 and 1.2 first): small, and they unblock every write loop.
2. Phase 2.1 (annotations) and 2.4 (errors): small, and the largest change in day-to-day use.
3. Phase 3: needed before any shape change.
4. Rest of Phase 2, then Phase 4 against the baseline.
5. Phase 5 (the eval loop): 5.1 unpublished versions and 5.4 spending first, since they decide whether
   agents may run anything; then 5.2, 5.3, 5.5, 5.6. Its tools join the consolidated surface
   from Phase 4 (`eval_run`, `eval_status`, `eval_cancel`, `eval_results`, `eval_trial`,
   `eval_suite_get`/`save`, `eval_cases_draft`), so about 14 tools in all.
6. Phase 6, Phase 7.

Each phase ends with `cargo xtask verify --changed`, and the plan ends with one full gate. None
of it touches desktop UI except the string match removed in 1.3, the copy in Settings → Agents
(snippets gain `--agent` in Phase 7), approval deep links in Phase 6, and the eval loop's new setting, agent runs and unpublished attempts in history in Phase 5.

## Open questions

1. **Per-artifact `uninstall`.** The product rule is that removal deletes everywhere, with no
   per-harness removal, yet MCP exposes per-artifact `uninstall`. Remove it from MCP, or is
   there an agent job that needs it?
2. **Model invocation for agent-created skills.** Off by default, silently. Keep off and say so
   (2.5), or default on because the change is already undoable?
3. ~~**Kitling URL scheme** for approval links (Phase 6).~~ Resolved 2026-11-23: the app
   registers `kitling` (the plan's default; reversible).
4. **Proposals.** `proposal_list` returned nothing in the live test, and there is no Approvals
   screen. Does anything still create proposals, or can `ProposalList`/`ProposalDismiss` go from
   the protocol too?

## Later

- A `search_tools`-style progressive disclosure is unnecessary at seven tools; revisit only if
  the surface grows past about 15.
- Streamable HTTP transport, if a remote or multi-client use appears; it brings Origin checks
  and binding to `127.0.0.1` from the security guidance.
