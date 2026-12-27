# kitling CLI

`kitling` manages a Kitling Library from a terminal or an agent, and serves the same
operations to MCP clients with `kitling mcp`. It speaks the `kitling.cli/1` protocol
(`crates/protocol`).

## Install

```sh
cargo install --path apps/cli --locked   # installs the `kitling` binary
```

The app bundle also ships it as `Kitling.app/Contents/Helpers/kitling`. Settings > General >
Command-line tool links it at `/usr/local/bin/kitling`, asking for an administrator password when
that folder needs one.

The desktop app's Cargo binary is `kitling-desktop` (bundled as `Kitling.app/Contents/MacOS/Kitling`),
so the two never collide.

## Transport

Each invocation first tries the running app's socket
(`~/Library/Application Support/Kitling/run/kitling.sock`, or `$TMPDIR/kitling-<hash>.sock` when
that path is 104 bytes or longer; override with `KITLING_SOCKET`). When
the app serves the Library, requests run through the app's own write queue and its windows
refresh. Otherwise the CLI takes exclusive ownership of the Library and runs in process. If
another process owns the Library but no socket answers, the command exits 5.

## Global flags

| flag | meaning |
|------|---------|
| `--library <path>` | Library root; default: the Library last selected in the app |
| `--json` | print the response envelope as JSON on stdout |
| `--actor <cli:name\|agent:name>` | who is asking (default `cli:terminal`, env `KITLING_ACTOR`); `app` is refused |
| `--require-app` | exit 8 unless the running app serves the Library |

## Commands

```sh
kitling status
kitling skill|agent|command|instruction list [--query q] [--offset n] [--limit n]
kitling skill get <selector>                       # id, slug, or name; prints etag
kitling skill create --name N [--description D] [--tag T]... --file <path|-> [--project <name|id>] [--idempotency-key K]
kitling skill update <selector> [--name ...] [--file ...] --if-match <etag> | --force
kitling skill delete <selector> --if-match <etag> | --force [--dry-run]
kitling skill off <selector>   # skills, agents, commands: no harness loads it; Kitling's copies are removed, a changed or your own copy stays
kitling skill on <selector>    # back on: Kitling puts its copies back
kitling skill propose <selector> [--name ...] --file <path|-> [--if-match <etag>] [--proposal-id id]   # applies, like update (kept for compatibility)
kitling install <selector> [--kind skill] --harness <id> [--scope user|project] [--project <name|id>] [--if-match <etag>] [--dry-run | --expected-target-fingerprint <fp>]
kitling install <selector> [--kind skill] --target <id> [--target-root <dir>] [--if-match <etag>] [--dry-run | --expected-target-fingerprint <fp>]
kitling uninstall <selector> [--kind skill] [--artifact id] [--if-match <etag>] [--dry-run]
kitling prompt list|get|create|update|delete ...
kitling context list|get|create|update|delete ...;  kitling context doc list|get|create|update|delete ...
kitling project add <name> <path>
kitling import <file>
kitling library export <file>                      # the whole Library as one .kitling-library file
kitling library import <file>                      # into a new, empty Library only
kitling proposals list [--kind k --selector s] [--limit n]
kitling policy [show | set on|off]
kitling mcp [--agent <name>]
```

Omitted fields on `update`/`propose` keep their current values. `--file -` reads stdin. Run
`kitling <command> --help` for every flag.

`install --harness` picks the Resource's target for that Harness among the targets the app shows
(available ones that support the kind). When several match, it exits 2 and lists them; narrow
with `--scope`/`--project` or pass `--target`. `--target-root` overrides the discovered root.

`--dry-run` shows the changes and the target's fingerprint. Passing that fingerprint back with
`--expected-target-fingerprint` installs only while the target is still as previewed. An install
never replaces files Kitling did not write: replace or keep them in the app.

A create reports its create-time Harness delivery: where the Resource was installed, which
Harnesses failed, and which were skipped because an unmanaged file is in the way.

`library export` writes every Resource with its version history, the sources they follow at
their Pins, and the followed marketplaces; nothing tied to this Mac (Targets, Projects, receipts,
approvals, usage, eval runs, paths, secrets). `library import` refuses a Library that already has
skills or sources (exit 4) and a file from a newer Kitling. Imported sources are checked
for updates again by the app.

A stale `--if-match` exits 4 with `the resource changed since <etag>`; re-read the Resource for
its new etag and retry.

## JSON envelope

```json
{"schema":"kitling.cli/1","ok":true,"data":{...},"etag":"rev-1@sha256:...","error":null}
```

Failures set `ok: false` and `error: {"code", "message"}`; the message also goes to stderr.

## Exit codes

| exit | code |
|------|------|
| 0 | success |
| 1 | `internal`; `kitling eval`: no try could finish, such as in a signed-out harness, or a harness refused its model |
| 2 | `usage`, `ambiguous` |
| 3 | `not_found` |
| 4 | `conflict` (stale `--if-match`) |
| 5 | `busy` (Library owned elsewhere, queue full) |
| 6 | `recovery_required` |
| 7 | `approval_required`, `approval_denied`, `setup_required` (Set up evals in the app first) |
| 8 | `app_unavailable` |
| 9 | `kitling eval --baseline`: Triggers or Task got worse |
| 129, 143 | stopped by a closed terminal, by SIGTERM |
| 130 | stopped by Ctrl-C; `kitling eval`: also by a closed terminal or SIGTERM |

`kitling eval --json` also says how the run ended as `runStatus` (`done`, `failed` or
`cancelled`). `--write-results` writes only after a run that is `done`.

## Agent write policy

The policy (stored in the Kitling support directory) controls `agent:*` actors; `app` and
`cli:*` are never restricted. Change it in the Kitling app settings. `kitling policy set <value>`
also works, but only at an interactive terminal (stdin and stderr are terminals), after you type
the new value again to confirm; it is refused for `--actor agent:*` or `KITLING_ACTOR=agent:*`.

- `off`: agents may only read (writes exit 7, `approval_denied`).
- `on` (default): agents may change Resources, Prompts and Contexts. Each change applies at once;
  a Resource change is a new version named for the agent, which the user can undo in the app.
  What gives agents more power still waits for the user: tools a change lets run without asking
  (the rest of the change applies; the response lists them under `waiting_for_you`), proposed
  sources, and trust grants (exit 7, `approval_required`). `propose` requests apply like
  `update`.

Earlier settings still read: `allow` and `propose_only` mean `on`.

### Threat model

The policy protects against well-behaved agents and MCP clients: they identify as `agent:*`
(MCP sessions always do) and run `kitling` without a terminal, so they cannot relabel requests
(a request may only narrow its session actor; socket clients can never act as `app`) or change
the policy. It is not a sandbox. Any code running as your user can read and write the Library,
the Harness folders, and the policy file directly; only OS-level isolation defends against that.

## MCP

`kitling mcp` serves MCP over stdio: the stateless revision `2026-07-28` (each request carries
its revision and client capabilities in `_meta`; `server/discover` answers what the server
supports) beside the `initialize` revisions `2025-11-25`, `2025-06-18` and `2025-03-26`. Its tools
are built around an agent's jobs: `status`, `search` (every kind at once: skills, agents,
commands, instructions, prompts, contexts), `get`, `save` (create, change, or add a local file;
`publish false` keeps a change unpublished; `off true|false` with `slug_or_id` turns a skill,
agent or command off or on), `publish`, `delete`, `install`, `project_add`, and `send_feedback`
(drafts a public issue: its repo, title and body for the agent to submit with `gh` when the user
asks, and a prefilled link for the user to submit; it sends nothing itself);
and the eval loop's `eval_run` (with `dry_run`), `eval_status`, `eval_cancel`, `eval_results`,
`eval_trial`, `eval_suite_get`, `eval_suite_save` and `eval_cases_draft`. Eval runs happen in the
Kitling app, which must have the Library open, and need "Agents can run evals" in Settings →
Agents. Each tool sends one or more protocol operations (`src/mcp/tools.rs` lists them), and
results are `structuredContent` plus the same JSON as text. A drafted task carries its `fixtures`
(`[{path, content}]`) and `checks` (`file_exists` with a `path`, `files_match` with a `pattern`),
and `eval_suite_save` takes a drafted case back as it came.
A 2026 client that declares the `io.modelcontextprotocol/tasks` extension gets a started eval run
back as a task (its id is the run id) and polls it with `tasks/get`; other clients use
`eval_status`.

Who the server acts as is set at launch: `kitling mcp --agent <name>` runs every request as
`agent:<name>`, and the client's `clientInfo` is display only. Without `--agent`, a 2025 client
runs as `agent:<clientInfo.name>` from `initialize` (`agent:mcp` when the name is missing or
invalid; tools refuse to run before `initialize`, and a second `initialize` is refused), and a
2026 request as `agent:mcp`, since a name each request declares for itself could change between
calls. `--actor` does not apply. `eval_status` and `eval_cases_draft` can take minutes, so other
messages are answered meanwhile, and `notifications/cancelled` stops them, a draft's harness
included. The process keeps its route to the Library between calls and
releases it after 30 seconds without a message.

Claude Code:

```sh
claude mcp add --scope user kitling -- kitling mcp --agent claude-code
```

Without `--scope user`, Claude Code registers the server only for the folder the command runs in.
Settings > General > Connect AI tools shows these snippets and whether each tool is connected.

Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.kitling]
command = "kitling"
args = ["mcp", "--agent", "codex"]
```

Add `--library <path>` before `mcp` to pin a Library.
