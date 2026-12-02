# Evals: per-version skill checks across harnesses plan

Drafted 2026-11-20. Add an **Evals** item to the sidebar, below Usage. It lets a person check that
a change to a skill didn't make it worse, and see how each version of a skill did, in every
harness they use. The wireframe is the Kitling Evals wireframe artifact, page "Simpler (proposed)"
(the Evals list, the Skill page, and the Skill page's states).

Usage answers what a skill costs. Evals answers whether it still works. The two meet at the trim
flow: an eval is how a person proves that a shorter description still triggers.

## Status (2026-11-29)

Built and tested: Phases 0 to 5, model judges from Phase 7, the `kitling eval <folder>` command
and `EvalResultV1` results files of Phase 8, and all of
[Faster, cheaper runs people can trust](#next-faster-cheaper-runs-people-can-trust-built-2026-11-29)
(wireframes E1-E13). The desktop has `Route::Evals` (⌘6, View > Evals, sidebar): Set up evals
before anything is drafted or run; the picker with Suggested skills; the Add eval sheet, which
drafts cases from the skill's `SKILL.md` and invocation policy in one list (Should load the skill /
Shouldn't load it / Tasks with their files and checks) and saves them, with the eval's models, as
a new version; the Run popover (⌘R) with quick check or standard, cases, harnesses and models, the
estimate, Up to date and Queue; live runs across harnesses in parallel with time left; pauses on
usage limits, sign-out and the token budget; stopped runs with Finish run; quick-check and
standard results (Triggers and Task, score half each); automatic runs after each save and before
updates apply; and Settings › Evals.

Changed from the plan:

- The inspector was simplified on 2026-12-02 (same capabilities): one state-driven headline (a run
  going is the headline, with the last result in one muted line), what a result ran on (models by
  name) and took said once beside its version, a four-item stat bar (Triggers, Task, Quality,
  Security) with Quality's checks inline, How the score works as an ⓘ popover, a versions line
  ("v1 68 → v2 68 · Same") whose disclosure holds the comparison, and What failed grouped by
  reason beside All, each case named by its prompt and opening its trials. Automatic runs moved
  from the page footer into Edit eval ("Run automatically", with an "Auto: after save" pill on the
  result); the page's "Next run" estimate moved to the Run popover alone; a running skill lists
  under Running.
- Storage changed `schema.sql` in place (no migration before the first release).
- Claude Code trials keep the user's configuration folder and isolate by flags, because its
  Keychain login is keyed by that folder. The no-skill arm runs task cases only.
- The run strip's trial count runs across the whole run, confirm and tie-break trials included
  ("Confirming 2 changed cases · 15 of 18 trials"); it never restarts at 1.
- Each measure is decided with an exact two-sided sign test over cases paired by case (alpha
  0.05), so a measure needs at least 6 compared cases before it can read Worse or Better. Checks
  therefore also hold an update when a measure moved down but is too close to call (see
  [Checks](#checks-on-save-and-before-an-update)).
- Checks on save and before an update run their regression cases as a quick check and keep the
  baseline (normally reused), so they can still find a regression.
- An unknown model is found on the first trial, not before the run: a typed Other model ID… isn't
  checked against the harness's catalog. Claude Code's message was observed; Codex's wasn't (its
  login was revoked on the build machine), so a Codex unknown model reads as a harness error on
  each trial.
- Usage limits: Claude Code's message and reset time (`rate_limit_event`) and Codex's "try again
  at" time come from the harness binaries' strings; neither was hit live. The phrases are spec data
  (`limit_errors`). Codex reports tokens only when its turn completes, so a Codex trigger trial
  stopped early records none.
- The trigger turn cap of 2 (`turn_args`) is not yet measured against a real Claude Code.
- Model catalogs come from Claude Code (its stream-json `initialize` answer) and Codex (`codex
  debug models`). Pi's `--list-models` needs a login and Cursor's needs auth, so they list none.

Not built yet: Import CSV or evals.json in the sheet, the held-out split in the sheet, Pi and ACP
harnesses (Phase 6), the description-improvement assistant (Phase 7), committed `Repository`
results in the app (Phase 8), and the `vision.md` sentence, which is the product decision named
under Open questions.

## Decisions

- **An eval informs one person's decision about one Revision.** It never ranks skills, never
  feeds Discover or the directory, and never promotes or applies anything by itself. This needs
  one sentence in [vision.md](../vision.md) before Phase 2 ships, because "Automated quality
  scoring of resources" is a non-goal there. Proposed wording, under Non-goals:

  > Evals score the user's own skills on the user's machine, so they can compare versions of a
  > skill and choose. A score is never published, never used to rank Discover or the directory,
  > and never a reason Kitling changes a Resource without the user.

  The score also replaces "Automated quality scoring of resources" in Non-goals with "Scoring
  resources the user doesn't have, for now".

  **Decided 2026-11-22:** Discover listings are not evaluated or scored in this plan. Running
  evals on Discover listings may come later (see [Later](#later)).

- **A score out of 100, built from parts the user can open** (inspired by Tessl's skill cards;
  see [Scoring](#scoring)). Score = 50% Triggers + 50% Task (changed 2026-11-28 from 70% Impact +
  30% Quality, which is now advice). Security sits beside it as
  None / Low / Medium / High and is never averaged in. Each version gets a score, so "did it get
  worse" reads as "v6 scores 86. v5 scored 97." The measures below feed the score, and a failure is
  always named by its measure ("Claude Code didn't use the skill in 7 of 8 tries"):

  | Measure | Question | Grader |
  |---|---|---|
  | **Trigger** | Does the harness load the skill when it should, and only then? | Deterministic: skill-load evidence in the transcript |
  | **Task** | Did the work succeed? | Deterministic: files, commands, regex, stand-in tool calls |
  | **Efficiency** | Tokens, commands and time per trial | Measured, not graded |
  | **Style** | Does it follow the conventions the skill encodes? | Model judge, binary, one criterion each (Phase 7) |
  | **Uplift** | Is it better than no skill? | The Task measure with and without the skill |

  Trigger is shown on its own because, when a skill fails, it usually never loaded at all.
  Vercel's suite had no load in 56% of cases, and pass rate equalled the no-skill baseline.

- **A result belongs to `(Revision, harness, model, harness version, suite digest)`.** If any of
  the five differs, the results can't be compared, and the page says so instead of showing a
  difference.
- **Evaluating a Revision never moves the Library head.** The runner delivers any Revision, the
  head, an earlier one or an incoming update, into a temporary home. Comparing v5 with v6, or
  checking an update before it applies, needs no change to the Library.
- **Runs are local and use the user's own harness CLIs and credentials.** There's no Kitling
  service and no account. A run starts only when:
  - the user presses Run, or
  - a check the user turned on for that skill fires (see [Checks](#checks-on-save-and-before-an-update)).

  The estimate is shown before anything runs. Nothing runs on a timer.
- **Regressions are judged case by case with intervals, never by averages.** See
  [Statistics](#statistics).
- **Cases live with the skill, in `evals/`.** They come with git and marketplace sources, pinned
  with everything else. The folder is left out of delivery to harnesses and is part of the
  Revision's identity: changing a case is a new Revision. That's deliberate, because the cases are
  part of what was reviewed.
- **One case layout, three importers.** Kitling's native layout is `claude plugin eval`'s:
  - `evals/<case>/prompt.md` (frontmatter and prompt)
  - `graders/*.md`
  - an optional `case.yaml`

  It's the richest format and authors may already have it. Kitling also reads skill-creator's
  `evals/evals.json` and OpenAI's `id,should_trigger,prompt` CSV. Imported cases are converted
  once, and the user saves them as a new Revision.
- **Transcripts of eval trials are kept, bounded and local.** They're needed to read why a case
  failed. This is a deliberate exception to Usage's metadata-only rule, which protects the user's
  *own* sessions. Eval trials are synthetic runs the user started. Kept: the last run's
  transcripts per case and arm, under the Library's private data folder, capped by
  `MAX_EVAL_TRANSCRIPT_BYTES`. They're never logged, exported or synced, and are deleted with the
  results. One exception, decided 2026-11-23: with "Agents can read eval transcripts" on, an
  agent running the eval loop may read tuning-case transcripts over MCP
  ([mcp-agent-ux-plan.md](mcp-agent-ux-plan.md), 5.5). Held-out transcripts never leave.
- **Route and shortcut.** `Route::Evals`, shown after Usage, with a bundled flask SVG (as in the
  Usage wireframe's sidebar), shortcut ⌘6 (free; ⌘5 is Usage, `apps/desktop/src/main.rs:134`) and
  a View menu item.

## Research basis

The sources agree on a method: realistic prompts, several trials each in a clean environment,
deterministic graders first, and comparison against a baseline. For Kitling, the baseline is the
previous Revision.

| Source | What this plan takes from it |
|---|---|
| [Anthropic: Demystifying evals for AI agents](https://www.anthropic.com/engineering/demystifying-evals-for-ai-agents) | Task / trial / grader / transcript vocabulary. Capability vs regression suites. pass^k. Grade outcomes, not paths. Balanced should / shouldn't sets. Clean state per trial. "A 0% pass rate is most often a broken task" |
| [OpenAI: Testing Agent Skills Systematically with Evals](https://developers.openai.com/blog/eval-skills) | Outcome / process / style / efficiency goals. Explicit, implicit, contextual and negative trigger prompts. Checks on the JSONL trace. 10–20 prompts per skill, growing from real failures |
| [Anthropic: Improving skill-creator](https://claude.com/blog/improving-skill-creator-test-measure-and-refine-agent-skills) | With-skill / without-skill / old-skill arms. 20 trigger queries (half near-miss negatives), 3 runs each, 60/40 held-out split |
| [Claude Code: plugin evals](https://code.claude.com/docs/en/plugin-evals.md) | Case layout. Grader kinds (`regex`, `tool_used`, `tool_order`, `file_exists`, `llm`, `baseline`). Temp-home isolation. Trigger graders reported as indicators in two-arm runs |
| [SkillsBench](https://arxiv.org/abs/2602.12670) | Skills help on average (+16.2pp) but hurt on 16 of 84 tasks. Comprehensive skills scored below no skill. Harnesses differ in whether they use a skill at all. Report normalized gain beside the absolute difference |
| [Vercel: AGENTS.md outperforms skills](https://vercel.com/blog/agents-md-outperforms-skills-in-our-agent-evals) | No load in 56% of cases. Wording of instructions changes trigger rate |
| [Hamel Husain: AI Evals FAQ](https://hamel.dev/blog/posts/evals-faq/) | Binary pass/fail. Code checks where a rule exists. One failure mode per judge. Validate judges against human labels, not raw accuracy |
| [Braintrust: compare experiments](https://braintrust.dev/docs/evaluate/compare-experiments) | Comparison against a chosen baseline. Per-case changes in green and red. Regression and improvement counts that filter when clicked. An overall verdict of **Improvement / Regression / Tradeoff / Tie**. Inline or side-by-side diff |
| [LangSmith: compare experiment results](https://docs.langchain.com/langsmith/compare-experiment-results) | Better/worse counts per column, "Set as source" to pick the baseline, diff mode |
| [W&B Weave: compare evaluations](https://docs.wandb.ai/weave/guides/evaluation/compare_evals) | Baseline chosen from the compared runs. Each example side by side. Cost, latency and tokens next to quality |
| [Promptfoo web viewer](https://promptfoo.dev/docs/usage/web-ui/) | Tests × providers grid with pass/fail per cell. Pass rate as "% of tests where every check passed". A failures-only filter |
| [Anthropic Console evaluation tool](https://docs.anthropic.com/en/docs/test-and-evaluate/eval-tool) | Test cases added by hand, imported from CSV, or generated by Claude. Outputs side by side |
| Orca (`stablyai/orca`, read at `78fa9d39`) | How to drive each harness (see [Runner](#runner)). Its own evals: real CLIs, stand-in tools on `PATH`, deterministic graders, infrastructure failures kept apart, 95% Wilson intervals, held-out cases |

## Current state

| Exists | Where |
|---|---|
| Immutable, content-hashed Revisions and a revision list read | `crates/domain/src/revision.rs`, `ResourceRevisionRequest` (`crates/engine/src/library_runtime.rs:138`) |
| Delivery into any home folder | `HarnessEnvironment::for_home` (`crates/harnesses/src/inventory.rs:134`) |
| Data-driven harness specs with config-dir env vars | `crates/harnesses/src/spec/builtin/*.toml` (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `DSH_HOME`, …) |
| Skill-load evidence from transcripts | `observe_activity_page` (`crates/harnesses/src/activity.rs:299`), `ActivityConfidence::{Confirmed, Inferred}` |
| Finding and running the `claude` binary | `find_claude`, `uninstall_plugin` (`crates/runtime/src/harness_cli.rs`); the lookup itself is `harnesses::command_path::find_command` |
| Scheduler lanes that keep long work off interactive reads | `crates/runtime/src/scheduling.rs` |
| Pausing a followed Resource's updates, and going back to a version | `PauseReason`, `FollowUpdates` (`crates/engine/src/upstream.rs:253`) |
| Machine-local tables | `crates/storage/src/library_store/schema.sql` (schema **v31**, `schema.rs:12`; edited in place until the first release) |

| Missing | Effect |
|---|---|
| No way to run a harness headless with a prompt | Nothing can be evaluated |
| No suite model, case parser or suite digest | Cases can't be read or compared |
| Activity collectors read only metadata and match registered paths | A trial needs richer events (commands, files, tokens) from a transcript Kitling started |
| No per-harness headless facts (flags, sandbox, auth, transcript format) | Each harness would be hard-coded |
| No result storage or statistics | Versions can't be compared |
| `evals/` would be delivered as part of the skill | Cases would show up in every harness's skill folder |

## Model

The domain types, in `crates/domain/src/eval.rs`:

```rust
/// One skill's cases, read from its Revision's `evals/` folder.
pub struct EvalSuite {
    pub cases: Vec<EvalCase>,
    /// Hash of the cases' canonical encoding; results are comparable only with the same digest.
    pub digest: SuiteDigest,
}

pub struct EvalCase {
    pub id: CaseId,                 // folder name, stable across Revisions
    pub prompt: String,
    pub kind: CaseKind,
    pub fixtures: Vec<CaseFixture>, // files copied into the trial workspace
    pub split: CaseSplit,           // Tuning or HeldOut
}

pub enum CaseKind {
    /// Graded only on whether the skill loaded; the trial stops once that's known.
    Trigger { expect: TriggerExpectation },    // ShouldLoad | ShouldNotLoad
    /// Graded on what the trial did and left behind.
    Task { graders: Vec<Grader> },
}

pub enum Grader {
    SkillLoaded { expect: TriggerExpectation },
    CommandRan { pattern: CommandPattern },
    FileExists { path: RelativePath },
    Regex { target: RegexTarget, pattern: String, expect: Match },  // last message, files, trace
    StandInCalled { tool: String, pattern: Option<String> },        // see Stand-in tools
    Judge { criterion: String },                                    // Phase 7
}

/// What is delivered into the trial's home.
pub enum Arm {
    Revision(RevisionId),
    NoSkill,
}

pub enum TrialOutcome {
    Pass,
    Fail { failed: Vec<GraderFailure> },
    /// The harness, its login or Kitling broke; counts neither for nor against the skill.
    Infrastructure { reason: InfrastructureReason },
}

pub struct TrialMetrics {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub commands: u32,
    pub duration_ms: u64,
}
```

- All types derive `Clone, Debug, Eq, PartialEq`. There are no `bool` fields; expectations and
  splits are enums.
- `CaseId` is the folder name, so a case keeps its history when its text changes. The suite
  digest still changes, which marks the old results as not comparable.

## Runner

The runner is borrowed from how Orca drives each harness:
- Each harness gets its own programmatic transport.
- Every transport feeds one normalized event stream.
- Isolation comes from the harness's own config-dir variables and sandbox, never from a sandbox
  Kitling builds.

### Transports

Orca keeps long-lived sessions (Claude Agent SDK, `codex app-server`, `pi --mode rpc`) because its
chats are interactive. An eval trial is one prompt, so the print modes are enough for the first
three harnesses. ACP, as Orca uses it, covers the rest with one client.

| Harness | Command (flags checked on this machine, 2026-11-20) | Events | Phase |
|---|---|---|---|
| Claude Code | `claude -p --output-format stream-json --verbose --model M --strict-mcp-config --max-budget-usd X` | stream-json | 2 |
| Codex | `codex exec --json -s workspace-write -m M -C <ws> --skip-git-repo-check -c mcp_servers={}` | JSONL (`item.*`, `turn.completed.usage`) | 2 |
| Pi | `pi -p --mode json --no-session --no-skills --skill <path> --model M` | JSON | 6 |
| Cursor | `cursor-agent --disable-auto-update acp` | ACP | 6 |
| OpenCode | `opencode acp` (not installed here; verify) | ACP | 6 |
| DeepSeek | No documented headless mode | — | Later |

Versions checked on this machine: Claude Code 2.1.329, codex-cli 0.144.5, cursor-agent
2026.07.13, pi 0.78.1.

The Codex flags `--json`, `--output-schema`, `--ephemeral` and `-s` are confirmed by
`codex exec --help`. Don't use `--ephemeral`: the rollout file is a useful second source.

### Spec section

Each built-in spec gets a `[headless]` section, so a harness is described by data rather than
code. Orca spreads the same facts across about five registries keyed by one agent id; Kitling's
TOML specs keep them in one place. Codex as an example:

```toml
[headless]
command = "codex"
version_args = ["--version"]
# kind = "print" with format = claude-stream-json | codex-exec-jsonl | pi-json and
# prompt = argument (default) | bare-argument | stdin; or kind = "acp" with an optional auth_method
transport = { kind = "print", format = "codex-exec-jsonl" }
args = ["exec", "--json", "--skip-git-repo-check", "-c", "mcp_servers={}"]
model_args = ["-m", "{model}"]
workspace_args = ["-C", "{workspace}"]
sandbox = ["-s", "workspace-write"]
isolate_env = { CODEX_HOME = "config", HOME = "home" }   # home | config | xdg-config
# kind = "inherit" | "link-file" with files | "env-key" with vars
auth = { kind = "link-file", files = ["auth.json"] }
min_version = "0.140.0"
```

- `transport` picks the transport (`harnesses::trial::transport`) that turns output into
  `TrialEvent`s. Its fields are tagged by `kind`, so a prompt placement on an ACP transport, or
  login files on an `inherit` login, fails to parse rather than being ignored.
- `isolate_env` names every variable that must point into the trial home, and where: `home`
  (the trial home), `config` (the harness's configuration root there) or `xdg-config`
  (`<home>/.config`). Codex and Cursor also read `~/.agents`, so `HOME` is always on the list.
  Otherwise the user's whole skill set would load into an "isolated" trial.
- `sandbox` is the harness's workspace-write mode; every trial uses it. An ACP agent may leave it
  empty, since Kitling answers its permission requests.
- `helper_args` (Claude Code only) are the arguments of a read-only, tool-less question whose
  answer follows a JSON schema (`{model}`, `{schema}`), used by model judges and drafted tests
  (`eval_runner::helper::ClaudeHelper`).
- The `{model}` and `{workspace}` placeholders are filled by the runner. Nothing from a case is
  ever placed in an argument other than the prompt, which is passed as the last argument or on
  stdin (as the transport says).

### One trial

```
Revision R (or NoSkill) + case C + harness H
 1. mkdtemp: trial home and empty workspace; copy C's fixtures in
 2. deliver R into the home: HarnessEnvironment::for_home(home), the normal delivery code,
    so the trial tests Kitling's per-harness translation too
 3. link or inherit auth per the spec; put stand-in tools first on PATH
 4. spawn H headless: cwd = workspace, env scrubbed to an allowlist plus isolate_env,
    stdin closed, timeout, budget flag where the harness has one
 5. stream events -> TrialEvent; for a Trigger case, stop as soon as the skill loads or the
    first reply ends without it
 6. grade (Rust, deterministic); record metrics, harness version and model
 7. keep the transcript (bounded); delete the home and workspace
```

- **Environment allowlist.** Following Orca's `scrubEnvironment`, the child gets `PATH` (with the
  stand-ins prepended), `LANG`, `TERM`, `TMPDIR`, the `isolate_env` variables and the harness's
  auth variables. It gets nothing else from the app's environment.
- **Sandbox.** Every trial uses the harness's workspace-write mode, or Claude Code's tool
  allowlist with the OS sandbox for Bash. **Never** `--dangerously-bypass-approvals-and-sandbox`
  or `bypassPermissions`. Orca's own evals use them, but only on Orca's own code with fakes.
  Kitling runs third-party skills on a person's machine.
- **Trust flags.** A skill with trust flags (`crates/domain/src/trust.rs`) shows them in the run
  confirmation. Network access stays off unless the case asks for it and the user allows it.
- **Processes.** Each trial is one child process. Cancel kills it, and app quit kills every child.

### TrialEvent

One normalized stream, modelled on Orca's `ProviderTimelineEvent`, so graders never know which
harness ran:

```rust
pub enum TrialEvent {
    SkillLoaded { name: String, confidence: ActivityConfidence },
    ToolCall { tool: String, input_summary: String },
    CommandFinished { command: String, exit_code: Option<i32> },
    FileWritten { path: RelativePath },
    AssistantText { text: String },
    Usage { input_tokens: u64, output_tokens: u64 },
    TurnEnded,
    HarnessError { message: String },
}
```

- `SkillLoaded` reuses the matching rules of the activity collectors (`path_matcher`, the Codex
  skill-link and injected-block evidence, and Claude's session evidence). The two paths share one
  matcher, so "used" means the same thing on Usage and on Evals.
- `HarnessError`, a non-zero exit before any turn, a timeout before the first event, or an auth
  failure gives `TrialOutcome::Infrastructure`, following Orca's `infrastructureFailure`.

### Stand-in tools

A skill that runs `gh`, `vercel` or another CLI is checked against logging stand-ins put first on
the trial's `PATH`, as Orca's evals do. A case lists them in `case.yaml`:

```yaml
stand_ins:
  - tool: gh
    reply: fixtures/gh-pr-create.json   # printed to stdout
```

Every call is appended to `stand-ins.jsonl` in the trial home, and `Grader::StandInCalled` reads
it. Grading stays deterministic, and the eval never reaches a real service.

## Grading

- **Deterministic first.** Trigger, command, file, regex and stand-in graders run in Rust over
  the `TrialEvent`s and the final workspace.
- **Grade outcomes, not paths.** There's no grader for step order in v1. Anthropic calls
  fixed-order checks "overly brittle".
- **Trigger graders in a two-arm run are indicators.** As in `claude plugin eval`, they're shown
  beside the Task score, not inside it, because the no-skill arm can't load the skill.
- **Judges come last (Phase 7).** A judge is a separate, read-only headless run, using the
  harness's structured-output flag (`--output-schema` for Codex, `--json-schema` for Claude) with
  a `pass | fail | unknown` schema. There's one criterion per judge. Its results are labelled
  "model-judged". A judge isn't used to block a check until the user has labelled at least 20 of
  its verdicts and its agreement on the failures is shown.

## Statistics

- **Trials:** 3 per case per arm by default (`DEFAULT_TRIALS = 3`), the same as skill-creator and
  `claude plugin eval`.
- **Pass rate is shown as counts with a 95% Wilson interval:** "2 of 3 (21–94%)". The interval
  is shown on hover, not in the row.
- **Infrastructure failures are left out of the denominator** and listed on their own.
- **A case regressed** when its Wilson intervals for old and new don't overlap. With 3 trials they
  always overlap (3/3 is 44–100%, 0/3 is 0–56%), so:
  - **Run more automatically for changed cases.** A case whose count changed gets
    `CONFIRM_TRIALS = 5` more trials in both arms, and only that case. Changed cases are
    confirmed cheaply instead of running the whole suite more times.
  - **After confirming:** non-overlapping is **Regressed** or **Improved**. Overlapping is
    **Changed, not certain**, with a "Run more" action.
- **Suite level:** total passes across cases, with its own Wilson interval. This is shown, but
  never used alone to call a regression.
- **Regression cases also show pass^k:** "passed every time" or "failed 1 of 8". A regression
  case is one the earlier Revision passed every time.
- **Uplift** is shown as the difference in percentage points, plus normalized gain
  `(with − without) / (1 − without)`, as in SkillsBench.
- **One verdict per comparison**, after Braintrust's four outcomes:

  ```rust
  pub enum ChangeVerdict {
      Better,
      Worse,
      Same,
      /// Counts moved but the intervals still overlap ("Too close to call").
      TooClose,
      /// Worse but much cheaper, or better but much dearer.
      Tradeoff { score_delta: i8, tokens_per_task_change_pct: i16, idle_tokens_delta: i32 },
  }
  ```

  - **When it's a Tradeoff:** the score moved by at most `TRADEOFF_MAX_SCORE_DROP = 5`, the
    new version stays in the same or the next band down, and tokens per task or idle cost fell
    by at least `TRADEOFF_MIN_SAVING_PCT = 20`. The mirror case (better, but much more
    expensive) is also a Tradeoff.
  - **It never hides a failure.** A Tradeoff still lists the tests that got worse. Copy: "Scores
    3 lower, uses 27% fewer tokens per task and 170 fewer every session."
- **The baseline is the version before, unless the user picks another.** A "Compare with" menu
  on the Versions row lists earlier Revisions with their scores (LangSmith's "Set as source"). A
  Revision whose results came from a different suite digest shows "older tests, run again", and
  choosing it re-runs that Revision against the current tests.
- **Stale:** a result is stale when the harness version or default model has changed since the
  run. Stale results stay visible, with "Ran on Claude Code 2.1.329", and are never compared with
  fresh ones without saying so.

## Scoring

Modelled on Tessl's skill card (Quality, Impact with uplift, Security, versioned), with the
score taken from the two things an eval measures: whether the skill loads when it should, and
whether it does the task once loaded (decided 2026-11-28; see
[Engine: results](#engine-results) 6). It's built from parts Kitling already has or measures
itself, and it runs locally.

| Part | What it measures | Source | Cost |
|---|---|---|---|
| **Triggers** (0–100%) | Share of trigger trials that were right (loaded when it should, stayed out when it shouldn't), pooled over trigger cases and harnesses: "27 of 30 right" | Eval runs | Tokens |
| **Task** (0–100%) | Share of task trials that passed, pooled over task cases and harnesses: "8 of 9 trials" | Eval runs | Tokens |
| **Uplift** (×) | Task ÷ Task of the same cases with nothing delivered (the `NoSkill` arm) | Eval runs | Tokens, run once per suite digest |
| **Quality** (0–100%) | Share of 10 file checks passed: advice beside the score, never in it | Deterministic, from the Revision's files | None; runs on every save |
| **Security** | None / Low / Medium / High | Trust flags (`crates/domain/src/trust.rs`) | None |
| **Score** (0–100) | `round(0.5 × Triggers + 0.5 × Task)`, from the exact shares (27 of 30 and 8 of 9 make 89) | Triggers and Task | — |

- **One kind of case scores on that kind.** An eval with only trigger cases (or only tasks)
  scores on that measure alone and says so: "Score from triggers only."
- **Quality is advice.** The page shows "8 of 10 checks" with See checks beside the score;
  following best practice no longer moves the number.
- **The 10 Quality checks** (`crates/engine/src/insights/skill_quality.rs`, a pure function over
  the Revision):
  1. The name is lowercase words joined by hyphens.
  2. The description says what the skill does.
  3. The description says when to use it.
  4. The description fits what every harness loads (reuses `TrustFlagKind::LongDescription`).
  5. The description is written in the third person.
  6. `SKILL.md` is under 500 lines.
  7. Long detail lives in linked reference files.
  8. Every linked file exists.
  9. There's at least one worked example (SkillsBench: concise guidance with a working example
     did best).
  10. Idle cost is under 150 tokens (the Usage footprint).

  Each check has a fix hint.
- **Security levels from Trust flags:**
  - **High:** `FetchAndRun`, `ShellInjection`, `ReadsPrivateFiles`, `UploadsData`,
    `EditsAgentSettings`, `ConcealmentPhrase`, `InvisibleCharacters`, `LikelySecret`.
  - **Medium:** `Permission`, `SuspiciousUrl`, `LookalikeName`.
  - **Low:** `Executable`, `Script`, `HtmlComment`, `EncodedText`, `LongLine`.
  - **None:** no flags.

  The highest flag wins. Security is never averaged into the score, because good results don't
  make a risky skill safe.
- **Score bands give the number a meaning.** Every score shows its band word, so color never
  carries the meaning alone:

  | Band | Range | Meaning | Tint |
  |---|---|---|---|
  | Great | 90+ | Loads when it should and passes almost every task | strong `success` |
  | Good | 75–89 | Works most of the time; a case to fix | light `success` |
  | Needs work | 50–74 | Fails often | `warning` |
  | Poor | under 50 | Rarely helps | `danger` |

  - **Constants.** The thresholds are named constants (`SCORE_BAND_GREAT = 90`,
    `SCORE_BAND_GOOD = 75`, `SCORE_BAND_NEEDS_WORK = 50`) in `insights/evals.rs`.
  - **Where bands show.** The list header carries a one-line key (and a "How scores work"
    link). The band appears in each row's score tile and under the inspector's ring, and the
    headline names it when a change crosses a band ("Still Good, down from Great").
  - **Override.** An uplift below 1× overrides the band with "Makes results worse".
  - **Level vs change.** A band describes the level, and the status ("Worse than v5")
    describes the change. Both can show at once: a Good skill that got worse.
- **Without tests,** a skill shows Quality only and no score: "Quality 80%. Run the 14 tests for
  a score."
- **Uplift edge cases:**
  - Without-skill Task of 0 shows "New ability" instead of a ratio.
  - Below 1× reads "Makes results worse" (SkillsBench found 16 of 84 tasks got worse with a
    skill).
- **The score keeps the statistics.** "Down 11 from v5" appears only when a measure's test
  finds it worse: Triggers and Task are each compared with the baseline over all their cases,
  paired by case, with an exact sign test ([Engine: results](#engine-results) 5). Otherwise the
  change reads "Same" or "Too close to call" even if the number moved. The score is a summary;
  the measures' tests decide, and per-case changes only explain them.
- **Weights are named constants** (`TRIGGERS_WEIGHT = 50`, `TASK_WEIGHT = 50`) with their
  rationale: a skill that never loads helps no one, and neither does one that loads and fails.
  Changing them changes every stored score, so scores are computed when read, never stored.

## Teams: decided now, built later

Teams share skills through git repositories and their own marketplaces
([vision.md](../vision.md), Teams). Kitling only reads what a team owns
([ownership-model-plan.md](./ownership-model-plan.md)). Evals ship for one person first, but six
decisions are taken now so team support needs no data migration and no second engine.

1. **The tests belong to the skill, so a team shares one suite.**
   - `evals/` travels with the skill's repository and is pinned with it.
   - The suite digest makes every teammate's results comparable.
   - Editing a team skill's tests is a pull request to the team's repository, like any other
     change to a team file.
2. **A result is a portable, immutable record.** Even while only local, it's stored as
   `EvalResultV1`, which contains:
   - `revision_id`, `suite_digest`
   - `harness` and `harness_version`
   - `model`, `kitling_version`
   - per-test pass counts and tries
   - token totals
   - `ran_at`
   - `provenance`

   It's content-addressed like a Revision. It holds **counts only**: no transcripts, outputs or
   paths. Transcripts stay on the machine that ran them.
3. **Every result says where it came from.** `Provenance` is one of:
   - `ThisMac`
   - `Repository { path }`: a committed results file
   - later, `Vault`

   The inspector always shows it ("Tested on this Mac, today" / "Tested by acme/skills CI,
   2 days ago"). Results from different provenances are never blended or averaged. Where both
   exist for the same Revision, Repository results win and This Mac's show as "Your run".
4. **Models are pinned in the suite.** `evals/config.toml` names a model per harness (for
   example `claude-code = "sonnet"`). Without a pin, results run on the default model, and they
   are only comparable with runs on the same machine and harness version. With a pin, teammates'
   results line up. Kitling warns before running a pinned suite on a different model.
5. **Don't run what's already been tested.** Before running, Kitling looks for a result with
   the same `(revision_id, suite_digest, harness, harness_version, model)`. If one exists, the
   inspector shows it with "Run on this Mac anyway". Ten teammates shouldn't each spend tokens
   on the same test run.
6. **What you can do depends on who owns the skill.**
   - **Your own skill:** Go back to v5 / Keep v6, as now.
   - **A team skill** (tracked project file, followed team marketplace): the user can't change
     the team's version. The callout offers:
     - **Use v5 for me**, which pauses the update locally with the existing `PauseReason`.
     - **Tell the owners**, which opens the repository's issue page with the counts summary
       filled in.
   - **A publisher's skill:** as a team skill, with "Tell the publisher".

**Running evals for a team.** `kitling eval` in the CLI (see Later) is the same engine as the
app. It:
- writes `EvalResultV1` files to `evals/results/<revision>.json` in the team's repository, and
- exits non-zero when a regression case regressed.

The team's CI decides what to do with that. Kitling stores no team policy (a non-goal in
vision.md); a team that wants a minimum band writes it in its own CI. Teammates' apps read the
committed results as `Repository` provenance. For a followed team marketplace, the update
banner shows the publisher's committed result: "v3 tested by acme CI: 92, Great". A person still
chooses to take it; evals inform promotion, people decide it.

**Later, with a Vault.** The same `EvalResultV1` records travel with approved Revisions. The
glossary's reserved terms (Evaluation suite, Promotion decision) map onto suite digests and the
existing Go back / Keep choice.

**UI that changes for teams (all deferred):**
- **Inspector:** a provenance line under the skill name.
- **List:** a Source filter in the list toolbar (Yours / team marketplaces / Projects) using the
  existing Filters menu.
- **Callout actions:** chosen by ownership (rule 6).
- **Run button:** "Run on this Mac anyway" when a matching result exists.

## Storage

Machine-local tables, added to `crates/storage/src/library_store/schema.sql` in place. Until the
first release there are no migrations and the version isn't bumped (project CLAUDE.md, Library
database). If evals ship after the first release, this becomes a numbered migration in
`schema.rs`.

```sql
eval_runs(run_id PK, resource_id, started_at_ms, finished_at_ms, trigger, status)
  -- trigger: manual | on_save | before_update; status: running | done | cancelled | failed
eval_arm_runs(run_id, arm, revision_id NULL, harness, model, harness_version, suite_digest)
eval_trials(run_id, arm, case_id, trial_no, outcome, failure_json NULL,
            input_tokens NULL, output_tokens NULL, commands, duration_ms, transcript_path NULL)
eval_checks(resource_id PK, on_save, before_update, kept_revision_id)   -- the user's choices
```

- Every table cascades on Resource delete.
- **Usage's Clear history doesn't touch evals.** Evals have their own **Clear eval results** in
  Settings. `eval_checks` are decisions and survive it.
- Transcripts live under the Library's private data folder (`private_fs.rs`), one file per trial.
  The oldest are pruned past `MAX_EVAL_TRANSCRIPT_BYTES`.

## Engine

- **Reads** (interactive lane):
  - `ReadEvalOverview`: every skill with a suite, its latest result per harness, and what needs
    attention.
  - `ReadSkillEvals { resource_id }`: the version timeline, cases and latest trials.
  - `ReadEvalComparison { resource_id, old, new, harness }`: per-case results for two arms.
- **Plan, then command** (the delete pattern, `PrepareResourceDeletion` then `DeleteResource`):
  - `PlanEvalRun { resource_id, arms, harnesses, cases }` returns an `EvalRunPlan`: trials,
    harnesses that aren't installed or are too old, trust flags, and the estimate.
  - `StartEvalRun(EvalRunPlan)`.
  - `CancelEvalRun { run_id }`.
  - **Built** as the runtime's eval service (`runtime::evals`: `plan_library`, `start`, `cancel`),
    not as rows of the engine's command table: a command runs inside the coordinator against the
    storage Adapter, which can't reach the headless runner, and a run of minutes would hold a
    coordinator admission. Its reads and its one record (`RecordEvalRun`) are ordinary commands.
    Not on the protocol: `kitling.cli/1` has no request that streams progress. The plan's estimate
    is the first pass's trial count; tokens per trial are not estimated yet.
- **Estimate.** Trials, plus tokens per trial from earlier runs of this suite, or a per-harness
  default. The estimate is in tokens, plus USD only where the harness reports a list-price cost
  (Claude Code). For subscription logins the line reads "Uses your Claude plan's limits".
- **Pure functions.** Wilson intervals, regression classification, the trial plan, checks and
  the overview's cards live in the engine's evals context (`crates/engine/src/evals/`), as
  Usage's verdicts live in its insights. Storage supplies rows, and the desktop only renders.

## Runtime

- **A new eval lane in the scheduler.** A run takes minutes and must never block reconciliation,
  writes or reads. The lane holds at most one run per Library and runs `EVAL_CONCURRENCY = 1`
  trial at a time by default (Settings allows up to 4). Every trial shares the user's one rate
  limit, which is also why `claude plugin eval` defaults to 1.
  - **Built:** `runtime::scheduling::eval_lane`. A second start while a run goes is refused
    (`EvalLaneRefusal::Busy`); the desktop waits for the run to end before it starts a due check.
    The run itself is a thread of its own, never an executor worker, and closing the Library
    cancels it. The Settings choice of up to 4 is not built.
- **Progress events:** "Case 7 of 20 · Codex" (`runtime::evals::EvalRunEvent`, in order, ending
  with `Finished`). The desktop's `desktop_app::eval_runs::EvalRuns`, one per open Library,
  owns the run and the checks; the Evals page subscribes and renders. The desktop shows them in the run strip on the
  Evals page. The sidebar item shows a spinner while a run is going, on other pages only, since
  the strip already shows it on Evals.
- **Headless harness code.** Spawning lives in the `eval-runner` crate (`crates/eval-runner/`),
  which only `runtime` and `kitling eval` depend on; what a harness says lives with the harness
  formats in `harnesses::trial`:
  - `eval_runner::process`: one `run(command, Stdin::{Null, Once, Conversation}, deadline,
    cancel, on_line)` for every child (trials, judges, version probes), lines capped at 4 MiB.
  - `eval_runner::environment` (allowlist and isolation), `stand_ins`, `trial`, `runner`,
    and `helper` (Claude Code questions for judges and drafted tests).
  - `harnesses::trial::TrialTransport` (`start`, `on_line` → events, lines to send, continue or
    stop), built by `harnesses::trial::transport` from the spec: `events::PrintParser` for
    Claude Code, Codex and Pi, `acp::AcpClient` for ACP agents. Every transport reports through
    `events::EventSink` (one load per trial, bounded text, workspace-relative paths).
  - `harnesses::trial::delivery`: the Revision delivered into the trial home.

  `harness_cli.rs` keeps the uninstall command; the binary lookup is
  `harnesses::command_path::find_command`.

## Checks on save and before an update

The user turns on two checks per skill from its Evals page. Both run only the **regression
cases**, the ones the previous Revision passed every time, so they're cheaper than a full run.

- **On save.** A save in the resource editor already makes a new Revision. Kitling then runs the
  regression cases on the new head against the previous Revision.
  - A **Regressed** result shows on the skill: "v6 fails 2 cases v5 passed".
  - The actions are **Go back to v5** (the existing Use this version, which pauses a followed
    skill with `PauseReason::WentBack`) and **Keep v6**.
- **Before an update applies.** For a followed skill with this check on, the incoming Revision is
  evaluated *before* it becomes the head. The runner doesn't need it to be the head.
  - While the check runs, the update waits as **Checking**.
  - **Pass, or a measure that only moved up:** the update applies as it does today. A measure
    that moved down but is too close to call keeps it waiting for the person
    (`PauseReason::TooClose`, with See cases / Use the update anyway; on save, Go back / Keep),
    because updates stay safe (decided 2026-11-29).
  - **Regressed:** the update doesn't apply. The skill pauses with a new
    `PauseReason::Regressed`, and the Revision is kept so the user can open the comparison and
    choose **Use the update anyway**.

  This fits the undo model: nothing is applied behind the user's back, and the decision stays on
  the skill.

## Desktop

- **Layout (wireframe page "Desktop (proposed)", supersedes the page layout below):**
  - **Shell:** `Route::Evals` uses the Library's shell. The list pane (Library list width,
    two-line rows) is grouped *Needs you* / *Tested* / *Not tested yet*. Each row shows the
    score at its right edge and a status line under the name.
  - **Inspector:** the selected skill shows in the inspector. Its toolbar has *Run tests*
    (opens a popover with the estimate, never a modal) and ⋯. Below that:
    - one tinted callout, only when there is a decision
    - label/value rows for Quality, Impact, Security and Versions (with a sparkline)
    - *Why it went down*
    - disclosure rows for Tests, Quality checks and How the score works
  - **Navigation:** no breadcrumbs or page navigation. ↑↓ move the selection.
  - **Shortcuts and menus:** ⌘R run tests, ⌘. stop. Right-click a row for Run tests, Go back,
    Edit tests, Open in Library and the two check toggles.
  - **Sidebar badge:** the sidebar item shows the *Needs you* count.
  - **Library:** the Library inspector gains a "Score" row linking here.
  - **Running:** a run updates the row and the inspector in place and never blocks the window.
- **`Route::Evals`: two screens, one question each** (wireframe page "Simpler").
  The first draft's four boards are kept on the "First draft" page for reference.
  - **Evals list: "Which skills need me?"**
    - Two groups, *Needs you* and *Other skills with tests*.
    - One row per skill: a score tile, a sparkline of the score per version (latest point in
      the accent), and one status ("Down 11 from v5").
  - **Skill page: "How is it doing, and did my change make it worse?"** In story order:
    1. A score ring, the status ("Down 11 from v5") and a one-sentence headline.
    2. At most two actions (Go back to v5 / Keep v6).
    3. The score breakdown as a meter list:
       - Quality, with "See checks".
       - Impact, with the uplift chip and a thin "without the skill" bar.
       - Security, as a three-step meter with a word.
    4. One line chart of the score by version.
    5. *Why it went down*: the failing tests and failed Quality checks, each with its reason,
       then the likely cause (what changed in the Revision).
    6. *All tests* and *How this was measured* collapsed. *How the score works* opens the
       formula, the 10 checks and the security levels.
    7. The run button and the checks settings in a footer line.
  - Compare and the versions table are not separate places. Hovering a version on the chart
    shows its change, and the skill page always compares the latest Revision with the one
    before.
- **Status words:**
  - Worse than vN / Better than vN / Same as vN
  - Too close to call (the engine's "changed, not certain")
  - Tradeoff with vN
  - Update would be worse
  - Running / Not run yet / Couldn't finish

  Each has an icon and a word, never color alone. Ranges, try counts and harness versions appear
  only under *How this was measured*.
- **Add tests sheet** (Desktop board "Add tests"). A sheet attached to the window, opened from
  *Add tests* or *Edit tests*:
  - Three tabs: *Should use it*, *Shouldn't use it* and *Tasks*.
  - Each prompt is an editable field with remove (−), plus *+ Add a prompt*. Each task lists its
    "Passes when" checks in plain words.
  - Opening it on a skill without tests drafts about 5 / 5 / 3 from the description, following
    Anthropic Console's generated test cases. Shouldn't-use prompts are near misses that share
    words with the skill.
  - Below the tabs: the pinned models (with Change), and how many tests are kept aside (held
    out).
  - Footer: *Import CSV or evals.json…*, a note ("Saving tests makes v7. Tests are part of the
    skill."), Cancel, and *Save 13 tests* as the default button.
  - For a team skill, Save becomes *Propose to acme/skills*, which opens a pull request through
    the existing share flow.
- **Try viewer** (Desktop board "See a try"):
  - Opens with Space or *See a try* from any failing test, as a Quick Look–style panel.
  - Shows the test prompt over two columns, the compared version beside the current one, each
    with its result.
  - Each column lists the steps from `TrialEvent`s: whether the skill loaded, the files read,
    the files changed, the commands run and their outcomes, and the first line of the reply.
  - ← → moves between tries, and the footer says "Transcripts stay on this Mac". This follows
    Weave's and Braintrust's side-by-side views.
- **By harness:** a tests × harness grid, after Promptfoo's matrix. It opens from the Impact row
  and is offered automatically when harnesses disagree. Each cell reads "1 of 8" in its status
  color with the word beside it.
- **Counts that filter:** the Tests row reads "2 worse · 12 same". Clicking a count opens Tests
  filtered to it (Braintrust's and LangSmith's clickable regression counts).
- **Rows without a score** show no score chip. Their status line gives the next step instead
  ("5 tests to run", "add tests for a score").
- **Finish notification:** a run that ends while Kitling isn't frontmost posts one macOS
  notification ("frontend-design: 86, Good. Worse than v5."). Clicking it selects the skill.
  There's one notification per run, never one per test.
- **Library detail:** one line under the selected skill when a suite exists, for example
  "Evals: triggers 9 of 10 in Claude Code · Open". This follows the rule of showing only
  exceptions: nothing is shown when there's no suite.
- **Usage:** in What you can trim, a trimmed skill with a suite offers "Check it still triggers".
  The later "Similar to" work links two skills to a trigger comparison (`docs/usage-plan.md`,
  Later).
- **Copy:**
  - The score is a whole number out of 100. Its parts are Triggers and Task as counts ("27 of 30
    right", "8 of 9 trials"), Uplift as "2.4× with the skill", Quality as checks, and Security as
    a word.
  - Use the AI labs' eval vocabulary, as `claude plugin eval` and Anthropic's eval guides do: a
    skill has an **eval**, made of **cases**, each checked by **graders**; a run is made of
    **trials**. Never "test" or "try" for these (decided 2026-11-23; earlier sections of this
    plan still say "tests").
  - The score is never a "grade" or "rating". Never "verified" or "safe". Security says
    "Low risk", never "Safe".
  - Harness marks always sit beside the harness name (DESIGN.md, Harness marks).
  - The accent is used only for what to act on.

## Next: faster, cheaper runs people can trust (built 2026-11-29)

Proposed 2026-11-28 and built 2026-11-29; [Status](#status-2026-11-29) lists where the build
differs. Where this section and an earlier one disagree, this one describes what is built. Code
references in "Why" are as of 2026-11-28, before the change.
Wireframes: [design/evals/wireframes.html](../design/evals/wireframes.html) (screens E1–E13); the
mockups below name the screen each one became.

### Why

Take a first eval of 13 drafted cases (5 should load, 5 shouldn't, 3 tasks) with Claude Code and
Codex installed. Run plans 174 trials and 54 judge calls, and up to 464 trials and 144 judge
calls once confirm trials are added. The page says "78 trials". Trials run one at a time, so
that's hours (estimate: 15 s to 2 min per trial). The causes, largest first:

- **The previous version runs again every time,** even when its delivered files are the head's
  (an eval-only save; `evals/` is never delivered). Stored results are never reused, though
  `EvalArmRecord` (`engine/src/evals/records.rs`) holds enough to key them.
- **Two identical versions differ by chance,** which triggers confirm trials: 5 per arm, on every
  harness, the no-skill arm included (`eval-runner/src/runner.rs`, `engine/src/evals/run.rs`).
- **Every case runs in both harnesses, one after the other** (`EVAL_HARNESSES`,
  `EVAL_CONCURRENCY = 1`).
- **Shouldn't-load trials run the whole turn in Claude Code:** its turn-end event comes only with
  the final result (`engine/src/evals/ending.rs`, `harnesses/src/trial/events.rs`).
- **The judge runs on trials that already failed** (`eval-runner/src/trial.rs`).

The results mislead too:

- A task passes only when the skill loaded, except in the no-skill arm
  (`engine/src/evals/trial.rs:278-283`), so uplift is biased low.
- A timeout or crash leaves the pass rate instead of failing it, so an update that hangs can
  pass its before-update check (`engine/src/evals/checks.rs` `follow_up`).
- An update is checked against its own `evals/` (`runtime/src/evals.rs`).
- The judge never sees the prompt, and its "unknown" verdicts leave the pass rate.
- Interval overlap at 3 to 8 trials detects only a collapse: 8 of 8 down to 3 of 8 is "too close
  to call", and one flaky case makes the whole verdict "Too close to call".

### Engine: cost

1. **Reuse results by content.** A trial's result depends only on the arm's delivered files
   (`evals/` excluded), the case's own digest, the harness and its version, and the model.
   Planning looks up the newest stored result for each (arm, case, harness) cell under that key
   and runs only the missing cells. The no-skill arm is reused across Revisions.
2. **Compare only versions that differ.** When the head delivers the same files as the previous
   Revision, there's no baseline arm, no comparison and no confirm trials.
3. **Only the chosen harnesses:** a run uses the AI harnesses in the eval's models (set in Set up
   evals), and Set up evals suggests one. Others are a choice in the Run popover and in each
   automatic check.
4. **Judge last:** a judge runs only when every other grader passed. Its model is a Settings
   choice, Haiku by default (decided 2026-11-28), and never follows the trials' model.
5. **A token budget per run** from Settings, passed to harnesses that take one (`budget_args`).
   Trials that stop early record their tokens too.

### Engine: time

1. **Stop trigger trials once decided:** a turn cap and a 60 s timeout for trigger cases. A
   trigger trial that ends without loading counts as "didn't load". Measure first, as Phase 0's
   early-stop question asks.
2. **One worker per harness, in parallel:** separate vendors, separate rate limits. Up to 4 per
   harness stays the Settings choice in [Runtime](#runtime).
3. **Interleave** case, then arm, then harness, so partial results compare like with like.
4. **Record each trial when it ends.** A stopped, crashed or quit run keeps its finished trials,
   and the next run reuses them.
5. **A usage or rate limit pauses the run** until the reset time the harness gives (else 15 min)
   instead of filling it with infrastructure failures.

### Engine: results

1. **The same grading in every arm.** "Skill loaded" never decides a task; it's shown beside it
   ("loaded in 2 of 3"). Drafted and imported tasks no longer get that grader.
2. **A trial that started and didn't finish fails.** Only setup, login, cancel and limits stay
   infrastructure. Judge "unknown" verdicts are shown as a count.
3. **A before-update check runs the head's regression cases** on the incoming Revision. The
   update's own cases are shown separately.
4. **The judge sees the prompt,** a summary of commands and file changes, and which files were
   fixtures. Trial output is fenced as untrusted.
5. **Decide per measure, paired by case.** Head and baseline are compared over all trigger cases
   together and all task cases together, with an exact test on the paired difference. Per-case
   changes explain the verdict; they no longer decide it.
6. **The score is Triggers and Task, half each (decided 2026-11-28).** `round(0.5 × Triggers +
   0.5 × Task)`, each a pass rate. The tile stays for scanning the list, and the page shows both
   numbers under it, with uplift beside Task. Quality leaves the score and is shown as advice with
   its checks. An eval with only one kind of case scores on that kind and says so. This replaced
   `0.7 × Impact + 0.3 × Quality` in [Scoring](#scoring).
7. **Adaptive trials, fixed in advance:** a quick check is 1 trial per case of the head only, with
   no baseline and no no-skill arm. Standard is 2 trials, plus a third where the two disagree.
   Confirm trials run only where the measure's decision can still flip. A first eval starts with
   a quick check (decided 2026-11-28): the review sheet's main button is **Save and run quick
   check**, with **Save** beside it.
8. **Drafting reads SKILL.md and the invocation policy,** gives tasks fixtures and file graders,
   refuses an empty "Passes when", and drops duplicates and should-load prompts that name the
   skill.

### What the person chooses (decided 2026-11-28)

Nothing is drafted or run until the person has chosen the AI harnesses and a model for each. Every
run spends their own plan, and a result means something only for the model it ran on.

- **Set up evals, once.** The first visit to Evals starts with Set up evals (mockup below), and so
  does every other way in: Add eval in the Library, switching on an automatic check, an agent
  asking over MCP. It holds:
  - **AI harnesses:** every detected harness that can run headless, with its version. Which one
    is ticked (decided 2026-11-28): the one Usage shows in use most; with no usage data, the only
    one installed, or none when there are several, so the person picks. Pi, Cursor and OpenCode
    join with Phase 6. Copy says "AI harness" (glossary), never "agent".
  - **A model for each ticked harness,** with no default, chosen with the harness's **model
    picker** (decided 2026-11-29, Orca style): one button labelled with what it holds ("Opus 5.5 ·
    High", just the model at Default, "Choose a model" before one is chosen) opens a popover with
    a search field ("Search Claude Code models"), the harness's own model catalog (each its name
    over a muted description, the current one checked; about six rows show, the rest scroll),
    then **Other model ID…** under a rule, then an **Effort** row: Default plus only the levels
    the chosen model takes. The catalog is read from the harness without spending tokens: Claude
    Code's stream-json `initialize` answer, `codex debug models` (listed models, by priority); a
    harness with no catalog lists none. Picking a model keeps the popover open for its effort and
    resets an effort the new model doesn't take to Default; Escape or a click outside closes it.
    The search takes focus, arrows move through the models, Enter picks, Tab reaches the effort
    row. Usage's sessions supply no models. The same picker chooses in Settings › Evals, the
    review sheet's "This eval runs on", and the Run popover's Run in rows (there without Other
    model ID…).
  - **Drafting and judging:** Claude Code with Haiku (decided 2026-11-28), with **Change**.
  - Settings › Evals holds the same choices afterwards, plus trials at once per harness (1 to 4)
    and a token budget per run. Changing them there never changes an existing eval.
- **Every eval names its models.** Saving an eval writes the setup's choices into
  `evals/config.toml` (`[models]`, decision 4 in [Teams](#teams-decided-now-built-later)). The
  review sheet shows them beside the estimate, and its **Change** changes this eval only, as a
  new version. The app never saves an eval without a model. An imported eval that has no model for
  a harness runs on the setup's model, and its next save writes that in.
- **Kitling records the model a trial actually ran on,** because an alias such as sonnet moves to
  newer models. Claude Code reports it when it starts. Codex reports none, and `runner.rs` records
  "default" today, so Kitling reads Codex's configured model instead. When the recorded model
  changes, earlier results are stale.
- **This run only:** the Run popover's model picker runs one time on another model or effort
  ("Try on Opus 5.5 · High"); changing only the effort pins the model shown with it.
  The result is labelled with the model and compared only with results on that model (Ground
  rules: never compare across models without saying so).
- **A model the harness refuses** fails at the start-up check, before any trial runs, with **Change
  model** beside the error.
- **Reasoning effort goes with the model (decided 2026-11-29).** Each harness's model choice
  carries an optional effort ("Opus 5.5 · High"); none means the harness's or model's default. It
  is chosen in Set up evals and Settings › Evals (`effort.<harness>=<level>` in the setup file,
  version 2), pinned per eval under `[efforts]` in `evals/config.toml` (keyed by harness like
  `[models]`; it joins the suite digest only when present, so evals without it keep theirs), and
  overridden for one run in the Run popover. The layer that supplies a harness's model supplies
  its effort too: this run, else the eval, else Set up evals, else the harness's default. It
  reaches the harness through the spec's `effort_args` (`--effort` for Claude Code,
  `-c model_reasoning_effort=` for Codex, `--thinking` for Pi), which are left out without an
  effort; Cursor and OpenCode take none. Trials and arms record the effort asked for, results are
  reused and compared only at the same effort, and a change of effort makes earlier results
  stale. `kitling eval --effort [HARNESS=]LEVEL` reads like `--model`. Drafting and judging stay
  model-only.
- **The judge's model** is part of a judged result's key, so changing it reruns the judged cases.
  The popover says so before the run.
- **Agents over MCP and the CLI:** an MCP request to draft or run before setup is refused with "Set
  up evals in Kitling first". `kitling eval` runs on its `--harness` and `--model` flags or the
  eval's models, and refuses to run with neither (today it uses every detected harness).
- **The estimate follows every choice:** time and tokens per harness and model come from earlier
  trials. A model with none yet says "No trials on opus yet: estimated from sonnet".

### How long runs take

The UI follows from the duration. These are estimates until Kitling has measured trials
(assumed: should-load 15 s, shouldn't-load 20 s after early stop, task 2 min, judge 15 s, one
harness). For the 13-case eval:

| Run | Trials | Time | Treated as |
|---|---|---|---|
| Every cell already ran | 0 | none | No run: "Up to date" |
| One edited case | 1 to 3 | under 1 min | Progress in place |
| Quick check | 13 | about 10 min | Background run |
| Standard, first time | about 33, plus 8 without the skill | about 45 min | Background run |
| Standard after an edit | about 33 for the head; baseline reused | about 25 min | Background run |
| Standard in both harnesses | twice the trials | about the same, one worker each | Chosen in the popover |

- **Under 10 s:** the button shows it's busy.
- **10 s to 2 min:** progress shows in place and the page stays usable.
- **Over 2 min:** a background run. Leaving the page, quitting or sleeping the Mac loses no
  finished trial, and a notification says when it ends (Kitling not frontmost).
- **Over 30 min:** never the default. The popover leads with the time.

### Estimating time and tokens

- From this skill's stored trial durations and tokens per harness and case kind
  (`TrialMetrics`), else the Library's averages, else the defaults above.
- A rounded range until 10 trials are measured ("about 10–15 min"), then one figure.
- Recomputed as trials end. Past 1.5 times the estimate the strip says "Taking longer than
  usual" once, instead of showing a wrong time left.
- Tokens as a count, never money: most people pay through a plan. What a limit does is said
  where the run starts.

### Desktop: every state of a run

Each mockup was checked against the `ui-ux-review` skill, then drawn and checked again in light
and dark in the wireframes: one fact in one place, a verb and an object on every button, status
in words and a glyph (never colour alone), and nothing that can't act shown as if it could.

**Set up evals (E1; before anything is drafted or run):**

```
Set up evals
Evals run your skills in an AI harness, on your own login and plan. Choose what they run on.

AI harnesses   ☑ Claude Code 2.1.330    [Choose a model ▾]
               ☐ Codex 0.98
Drafting and judging    Claude Code · haiku                         [Change]
                                                         [Save and continue]
```

- **A ticked harness with no model:** Save and continue shows "Choose a model for Claude Code"
  under its menu. The button stays enabled, so the reason is always visible. An unticked harness
  shows no model menu.
- **No harness that can run evals:** "No AI harness that can run evals is installed. Evals run in
  Claude Code or Codex." with **Check again**.
- **No Claude Code:** the Drafting and judging line reads "Drafting and judging need Claude Code.
  You can still write cases yourself."
- **Entered from Add eval in the Library:** Save and continue opens that skill's sheet.

**No skill has an eval (E2, the page):**

```
No skills have evals yet
Pick a skill. Kitling drafts its cases, you check them, and a quick check gives a first
result in about 10 minutes.
[Search skills]
Suggested
  commit-message   Used 41 times this week · Doesn't say when to use it      ›
All skills
  agents-sdk       Used 3 times this week                                    ›
```

Suggested holds up to 3 skills: the most used ones that fail a Quality check, else the most used.

**Drafting (E3, the sheet; the selection moves to its skill):**

```
Eval for commit-message
⠋ Drafting cases from SKILL.md · 0:24
Usually under a minute, on your Claude Code login.
[Write your own cases]
                                                            [Cancel]
```

The elapsed time appears after 5 s. Cases written meanwhile stay when the draft arrives.

**Reviewing (E4, one scrolling list; fields grow to fit):**

```
Should load the skill (5)
  Write a commit message for my staged changes in this repo…                −
Shouldn't load it (5)
  Explain what this git log shows                                           −
Tasks (3)
  Write the commit message for the diff in changes.patch                    −
  Passes when: [The message has a type prefix and a summary under 72 chars]
──────────────────────────────────────────────────────────────────────────
13 trials · about 10 min · Claude Code (Sonnet 5.5 · High)                [Change]
                                    [Cancel] [Save] [Save and run quick check]
```

**Run popover (E5; Run eval and ⌘R open it; it never starts a run alone):**

```
Run eval on v3
Trials      ● Quick check · 1 per case   ○ Standard · 2 to 3 per case
Cases       ● All 13   ○ 2 that failed   ○ 4 changed since v2
Run in      ☑ Claude Code   [Sonnet 5.5 · High ▾]  the eval's model
            ☐ Codex         (ticking it shows its model menu)
Compare     v2 · results reused
──────────────────────────────────────────
About 10 min · about 120k tokens
If Claude Code hits its usage limit, the run pauses until it resets.
                                              [Cancel] [Run 13 trials]
```

- "2 that failed" and "4 changed since v2" show only when there are any.
- Compare shows only when two versions deliver different files.
- The button names the number of trials it will start, never just "Run".
- Picking a model other than the eval's runs this one time on it. The result is labelled "On opus"
  and compared only with results on opus.
- The estimate changes as soon as a harness or model changes.
- With nothing to run, the popover says "Up to date: every case ran on v3 in Claude Code
  2.1.330", with **Done** as the default and **Run again · 13 trials** beside it.

**Running (E6 on the skill page, E8 elsewhere in the app):**

```
commit-message                                                 [Stop run]
⠋ Quick check · 7 of 13 trials · about 4 min left
  ✓ 5 passed   ✗ 1 failed   · 46k tokens so far
  ✗ "Write a commit message for…" didn't load the skill         [See trial]
Last result · v2, 2 days ago                                    (dimmed)
```

- The list row says "Running · 4 min left". The trial count is only in the strip.
- On other pages the sidebar item shows a spinner. Its accessible name is "Evals, a run is
  going, about 4 minutes left".
- A failure is listed when it lands, so you can open its trial before the run ends.
- Screen readers hear the start, a pause and the end, never each trial.

**Paused by a limit (E7):**

```
⏸ Paused at 7 of 13 trials: Claude Code usage limit. Resumes at 15:00.
                                                               [Stop run]
```

**Stopped, quit or interrupted (E7 state):**

```
Stopped at 7 of 13 trials.                                [Finish run · 6 trials]
Triggers 5 of 6 so far · Task 1 of 1 so far
```

Quitting asks nothing: finished trials are already saved. The next launch shows this state.
There's no score until the run finishes.

**Finished (E9 quick check, E10 standard):**

- The notice under the result says what it took: "Took 9 min · 130k tokens". "Run finished." is
  gone: the result already says it.
- A quick check is labelled as one: "Quick check: triggers 9 of 10, task 2 of 3. One trial per
  case, so this can change." with **Run standard · about 35 min** (the quick check's trials are
  reused).
- When Kitling isn't frontmost, one notification: "commit-message: triggers 9 of 10, task 2 of
  3".

**Stale (E10 state):** "Ran on Claude Code 2.1.329, now 2.1.331." with **Run again · about 10 min**.

**Another run is going (E5 state):** Run stays available. The popover's button reads **Queue 13 trials**,
with "Starts after api-design, in about 6 min". This replaces the disabled Run with no reason.

**Automatic runs** (E11, E12; today's footer label "Checks" becomes "Automatic runs", so it no
longer collides with Quality checks):

- Switching one on says what it costs each time: "Run after each save · regression cases, quick
  check, Claude Code · about 3 min and 40k tokens each time".
- While a check on save runs, the row says "Checking v6 · 2 min left". Nothing else interrupts.
- While a before-update check runs, the Library and Evals rows say "Update waits: checking ·
  about 4 min". A limit pause says why it waits.
- Only a regression notifies. A pass applies the update as an update would.

### Order of work

Each step ships its UI with its engine change, and adds verify scenarios for the states it
creates.

1. **Setup and honest numbers.** Set up evals before anything is drafted or run, and the MCP
   and CLI refusals; an estimate that counts the probed harnesses, the no-skill arm, judges and "up
   to N confirm trials"; "Took 9 min · 130k tokens"; each trial recorded when it ends, with the
   stopped state and Finish run. Scenarios: `evals/setup`, `evals/setup-no-harness`,
   `evals/stopped`, `evals/finished-took`.
2. **Cost cuts and choices.** Reuse by content and the Up to date state; no baseline when the
   files match; one harness by default; judge last; trigger early stop. The Run popover lands
   here with harness, model and depth as choices, the sheet's Change for the eval's models, and
   Settings › Evals for the same setup choices, workers and budget. Scenarios:
   `evals/run-popover`, `evals/up-to-date`, `evals/settings`.
3. **Time to a first result.** Quick check and Save and run quick check; trials as they land;
   time left from history; one worker per harness; pause on limits; queueing. Scenarios:
   `evals/running`, `evals/paused`, `evals/queued`, `evals/finished-quick`.
4. **Results to trust.** The engine results list above, the review sheet as one list, the
   picker's Suggested group, and the drafting changes. Scenarios: `evals/sheet-review`,
   `evals/picker-suggested`, `evals/check-running`.

## Phase 0: spike (one trigger case per harness)

A throwaway binary in `xtask/` runs one should-load and one should-not-load case per installed
harness from a temporary home and prints the verdicts and events. It answers:

- **Auth:** does each harness log in from a temporary config dir?
  - Claude Code on macOS: the Keychain is expected to work. Verify.
  - Codex: `auth.json` in `CODEX_HOME`. Link it, or use an API key?
  - Cursor: `CURSOR_CONFIG_DIR`, with the login stored elsewhere (Orca's comment).
- **Isolation:** with `HOME` overridden, does anything from `~/.agents`, user MCP servers or the
  user's settings leak in? The test plants a decoy skill in the real home and checks it never
  loads.
- **Early stop:** does stopping at the first `SkillLoaded` or the first turn end leave the
  harness in a good state, and how many tokens does a trigger trial cost?
- **Activity scan:** are the trial transcripts invisible to the Usage scan? They should be,
  because they live under the temporary home.

**Result:** the `auth`, `isolate_env` and `min_version` values for each harness's `[headless]`
section.

## Phase 1: suite model and reading

- `crates/domain/src/eval.rs` types; `SuiteDigest` over the canonical encoding
  (`canonical_json.rs`).
- A parser for the native layout, and importers for `evals.json` and the CSV, with fixtures from
  each format.
- `evals/` is excluded from delivery in every spec layout. Test: a skill with `evals/` delivers
  byte-identical files to one without.
- Tests:
  - A case with no grader fails to load, as in `claude plugin eval`.
  - Renaming a case folder keeps its `CaseId` history only through an explicit rename.
  - The digest changes when a prompt changes.

## Phase 2: runner for Claude Code and Codex, trigger cases

- `[headless]` sections for `claude-code.toml` and `codex.toml` from Phase 0.
- The headless runner (now the `eval-runner` crate) with the `claude-stream-json` and `codex-exec-jsonl` transports,
  the environment allowlist, the sandbox mapping, timeouts and cancel.
- The `SkillLoaded` matcher shared with the activity collectors.
- Eval tables in `schema.sql`, the eval lane, and `PlanEvalRun` / `StartEvalRun` / `CancelEvalRun`.
- Team-ready from the start ([Teams](#teams-decided-now-built-later), decisions 2–4):
  - every run also produces an `EvalResultV1` record with `Provenance::ThisMac`
  - `evals/config.toml` model pins are read
- Tests:
  - An `EvalResultV1` round-trips through canonical JSON with a stable id and holds no prompt
    output or path.
  - Fake harness binaries (shell scripts that print recorded stream-json and JSONL; the existing
    `fake_claude` test pattern in `harness_cli.rs`) cover load, no load, crash, timeout and an
    auth error. The last three must be `Infrastructure`.
  - The child environment holds no variable outside the allowlist.
  - The sandbox argument is always present.
  - Cancel kills the child.
- Docs: the `vision.md` sentence, `glossary.md` (eval suite, case, trial, arm, regression case,
  infrastructure failure), `architecture.md`.

## Phase 3: reads, statistics and the route

- `insights/evals.rs`: Wilson intervals, confirm trials, regression classification, staleness and
  "not comparable". Every classification is unit-tested from tables of counts.
- `ReadEvalOverview`, `ReadSkillEvals`, `ReadEvalComparison`.
- `Route::Evals`, ⌘6: the list and inspector, the Run popover, and the sidebar badge.
- `ChangeVerdict`, including Tradeoff, and the Compare with menu.
- **The Add tests sheet:** manual entry, import of CSV and `evals.json`, and drafting from the
  description. Drafting moved here from Phase 7, because without tests nothing else on the page
  works.
- **The try viewer** over the stored transcripts, with Space and ← →.
- Verify scenarios for each Desktop board state (`routes/evals/verify_scenarios.rs`), and a
  `ui-ux-review` pass in light and dark at compact and regular widths.

## Phase 4: task cases and uplift

- `CommandRan`, `FileExists`, `Regex` and `StandInCalled` graders.
- Fixtures copied into the workspace, and stand-ins with `stand-ins.jsonl`.
- The `NoSkill` arm and the Uplift column. Normalized gain is shown on hover.
- The By harness grid, and the finish notification.
- Tests: a recorded Codex trial with `npm install` passes `CommandRan`, and a stand-in call is
  graded from its log.

## Phase 5: checks on save and before an update

- `eval_checks` choices in the Skill board.
- The on-save check, with Go back / Keep.
- `PauseReason::Regressed` and the **Checking** state for updates. The update waits; it isn't
  applied and then rolled back.
- Tests:
  - A regressed incoming Revision never becomes the head.
  - A changed-not-certain result applies.
  - Cancelling a check applies nothing and leaves the update waiting.

## Phase 6: Pi and ACP harnesses

- The `pi-json` transport: `--no-skills --skill <path>` isolates without a temporary home.
- One ACP client with per-harness dialects, following Orca's `acp-dialects/`, for Cursor and
  OpenCode.
- Each harness's `[headless]` section and a Phase 0 spike run.

## Phase 7: judges and better triggering

- **Drafting moved to Phase 3.** Model-written tests remain a draft the user edits, never a
  suite saved without review (SkillsBench: model-written skills averaged −1.3pp).
- **Judge graders,** with the label-before-gating rule in [Grading](#grading).
- **Improve triggering,** as an optional assistant following skill-creator's loop: train on 60%,
  pick by the held-out 40%, at most 5 rounds. Every proposed description is a draft the user
  saves.

## Phase 8: teams

Builds on the records and provenance shipped in Phase 2
([Teams](#teams-decided-now-built-later)). The Desktop board "Team skills" shows the UI.

- **`kitling eval` CLI:** the same engine, writing `evals/results/<revision>.json` and exiting
  non-zero when a regression case regressed.
- **Reading committed results:** `Provenance::Repository`. The inspector shows "Tested by
  acme/skills CI · 2 days ago". Your own run is shown beside it, never averaged in.
- **"Already tested":** when a matching record exists, the Run popover leads with it, and *Done*
  is the default button over *Run on this Mac anyway*.
- **Ownership-aware callouts:**
  - *Use v7 for me* pauses this skill's updates locally (`PauseReason::Chosen`).
  - *Tell the owners* opens the source repository's new-issue URL with a counts-only summary.
  - The Add tests sheet's Save becomes *Propose to …*.
- **Source filter** in the list's Filters menu: Yours, each followed team marketplace, each
  Project, Other publishers.
- **Update banners** for followed marketplaces show the publisher's committed result ("Update
  to v5 tested by acme CI: 90").
- **Tests:**
  - A Repository record whose `suite_digest` differs from the local suite reads as not
    comparable.
  - A team skill never offers Go back.
  - A record carrying any field outside the schema is rejected.

## Ground rules

- **Never call a change a regression without enough trials.** Overlapping intervals are
  "Changed, not certain", never "Regressed".
- **Never hide an infrastructure failure inside a pass rate.**
- **Never compare results with different suite digests, models or harness versions** without
  saying so in the row.
- **Never bypass a harness's sandbox or approvals,** and never pass the user's MCP servers,
  settings or other skills into a trial.
- **Engine, storage and desktop stay separate.** The engine classifies, storage counts, and GPUI
  renders.
- **Each phase ships green:** `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test --locked`, `cargo build --workspace`, plus the `ui-ux-review` pass for Phases 3
  to 5.

## Later

- **DeepSeek,** once it has a headless mode.
- **Running across Projects:** cases that need a real repository as fixture (a git worktree,
  Orca-style) instead of copied files.
- **"In your setup" mode:** deliver the whole Library, not just the skill under test, to find
  skills that compete for the same prompts.
- **An organisation Vault** carrying `EvalResultV1` records with approved Revisions (vision.md,
  longer term).
- **Evals for Discover listings** (not now, decided 2026-11-22):
  - **What it would do:** run a listing's own `evals/`, or Kitling-written tests, before
    install, so a listing could show "Tested on this Mac: 88, Good" or a publisher's committed
    `EvalResultV1`.
  - **What it needs first:**
    - an amendment to the vision.md non-goal on scoring resources the user doesn't have
    - a rule on who pays for the tokens
    - a running listing that is never delivered to the user's harnesses, which the runner's
      temporary home already gives
    - a decision on whether scores may rank or filter Discover, or only show on a listing
  - **What it builds on:** the runner and records in this plan already fit. A listing is
    delivered into a trial home like any other Revision.

## Open questions

- **The `vision.md` sentence:** this is a product decision, so it's proposed above and not made
  here.
- **How Codex and Cursor log in from a temporary home** (Phase 0).
- **Whether `claude plugin eval` should be an optional second runner for Claude Code** (its
  target accepts skills-dir plugins). It's useful for cross-checking Phase 2, but its manifest key
  is marked experimental.
