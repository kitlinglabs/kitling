# Evals

How Kitling stores skill evaluation suites, runs isolated headless trials across harnesses, and computes comparison verdicts.

## Suite layout and content identity

- A skill's eval cases live inside its Revision's `evals/` folder (native `claude plugin eval` layout, with import support for `evals.json` and OpenAI CSV).
- **Excluded from delivery, included in identity:** Harness rendering strips `evals/` so eval cases are never delivered to user/project harness folders, while editing a case or eval model config creates a new Revision.
- **Granular reuse keys:** Each case has a content digest (`EvalCase::digest`), and each arm has a digest of its delivered files plus rendering fields (excluding `evals/`). Stored trials are reused whenever `(arm delivered digest, case digest, harness version, model, judge model)` match—so unrelated edits to another case do not invalidate prior trials.

## Isolated headless execution

`crates/eval-runner` and `runtime::evals` are the sole orchestrators of eval trials (neither desktop views nor the CLI drive harness processes directly):

- **Per-trial sandbox:** Each trial runs from a fresh temporary home with only a single **arm** delivered (the target Revision, or nothing for the `no-skill` uplift baseline) through the normal harness delivery pipeline.
- **Process isolation:** Every child runs with an allowlisted environment, the harness's own sandbox flags, logging stand-ins first on `PATH` (also in the login shells of a harness whose `HOME` is the trial home), and its own process group, killed immediately on timeout, cancellation, or app quit, and once the harness exits, whatever it left running.
- **Admission:** One eval run per Library executes at a time on the runtime's dedicated eval lane, gated by user-configured `EvalSetup` (harnesses, models, judge model, concurrency, and per-run token budget). Agent-triggered eval runs via MCP require the app to have the Library open and **"Agents can run evals"** enabled.
- **Agent budgets:** Settings › Agents limits agents' runs per run and per day. A run whose estimated tokens go over a limit waits for the person. Dollars can't be estimated, so they are counted from the cost a harness reports with its result (Claude Code and Pi do): each Claude Code trial is capped at its share of what the run has left, the run stops once its dollars are spent, and no run starts on a day with none left. A harness that reports no cost is limited by tokens alone.

## Storage, statistics, and scoring invariants

- **Machine-local runs vs. portable summaries:** `eval_runs` and trial transcripts stay machine-local (never synced). `EvalResultV1` is a counts-only, content-addressed summary with no transcripts or prompts.
- **Infrastructure failures excluded:** Trials that fail before execution (missing login, unknown model, rate/usage limit, cancellation, or harness startup failure) count neither as passes nor failures and are excluded from pass rates. A trial that starts and fails to complete counts as a failure.
- **Pure policy in `crates/engine`:**
  - **Quick check:** 1 trial per case of the current version; reports raw counts only and never computes a score.
  - **Standard comparison:** 2 trials per case (+ a 3rd tiebreaker on disagreement) compared against the previous version with an exact two-sided sign test over paired cases per measure (**Triggers** and **Task**). A measure is only marked *better* or *worse* when the sign test supports it; otherwise it is *same* or *too close to call*. When no case was graded in both versions nothing was compared, and a before-update check keeps its update waiting.
  - **Uplift:** the same task cases with and without the skill, shown as a ratio, or as passing only with the skill when nothing passed without it. Nothing is shown when nothing passed either way. A skill *makes results worse* only when the same sign test supports it.
  - **Score:** `round(0.5 × Triggers + 0.5 × Task)` out of 100 (or the single present measure), computed on read and never stored. Quality advice and Security checks sit beside the score and are never averaged into it.
