//! Command-line syntax.

use clap::{Args, Parser, Subcommand, ValueEnum};
use domain::{
    harness::HarnessId,
    resource::{ResourceKind, Scope},
};
use std::path::{Path, PathBuf};

/// Manage a Kitling Library from the terminal or an agent.
#[derive(Debug, Parser)]
#[command(name = "kitling", version, about, propagate_version = true)]
pub struct Cli {
    /// Library root; defaults to the Library on this Mac.
    #[arg(long, global = true, value_name = "PATH")]
    pub library: Option<PathBuf>,
    /// Print the stable `kitling.cli/1` response envelope as JSON.
    #[arg(long, global = true)]
    pub json: bool,
    /// Who is asking: `cli:<name>` or `agent:<name>`.
    #[arg(
        long,
        global = true,
        env = "KITLING_ACTOR",
        default_value = "cli:terminal"
    )]
    pub actor: String,
    /// Fail with exit code 8 unless the Kitling app is running and serves the Library.
    #[arg(long, global = true)]
    pub require_app: bool,
    #[command(subcommand)]
    pub command: Verb,
}

#[derive(Debug, Subcommand)]
pub enum Verb {
    /// Library status summary.
    Status,
    /// Skills.
    Skill(ResourceArgs),
    /// Agents.
    Agent(ResourceArgs),
    /// Commands.
    Command(ResourceArgs),
    /// Instructions.
    Instruction(ResourceArgs),
    /// Install a Resource into a Harness target (plans first; `--dry-run` stops there).
    Install(InstallArgs),
    /// Apply a plan written earlier with `install --plan-out`.
    Apply {
        /// The plan document.
        #[arg(long, value_name = "FILE")]
        plan: PathBuf,
    },
    /// Remove one installed artifact of a Resource.
    Uninstall(UninstallArgs),
    /// Prompts.
    Prompt {
        #[command(subcommand)]
        action: PromptAction,
    },
    /// Context Collections and their documents.
    Context {
        #[command(subcommand)]
        action: ContextAction,
    },
    /// Projects.
    Project {
        #[command(subcommand)]
        action: ProjectAction,
    },
    /// Import one local Resource file, or one skill folder. A folder is previewed with
    /// `--dry-run` first; the import then carries the previewed `--digest` and an answer for
    /// every permission. Allowing any waits for your approval in Kitling.
    Import {
        /// The file or skill folder to import.
        file: PathBuf,
        /// Preview a folder install: files, Targets, flags, and the decisions it needs.
        #[arg(long)]
        dry_run: bool,
        /// The digest a folder preview returned; the import is refused if the folder changed.
        #[arg(long)]
        digest: Option<String>,
        /// Allow a file's permissions by its path, or as `PATH#permissions` (repeatable).
        #[arg(long = "allow", value_name = "PATH")]
        allow: Vec<String>,
        /// Don't allow a file's permissions by its path, or as `PATH#permissions` (repeatable).
        #[arg(long = "deny", value_name = "PATH")]
        deny: Vec<String>,
        /// Keep the Resource from one Target id (repeatable).
        #[arg(long = "skip-target", value_name = "TARGET")]
        skip_targets: Vec<String>,
    },
    /// Move the whole Library to another Mac: export it as one Library file, or import one
    /// into a new Library.
    Library {
        #[command(subcommand)]
        action: LibraryAction,
    },
    /// Upstream sources: add a git source, list sources, check one for updates.
    Source {
        #[command(subcommand)]
        action: SourceAction,
    },
    /// Proposals awaiting review.
    Proposals {
        #[command(subcommand)]
        action: ProposalsAction,
    },
    /// Show or change what agent callers may change.
    Policy {
        #[command(subcommand)]
        action: Option<PolicyAction>,
    },
    /// Serve the Model Context Protocol on stdin/stdout.
    Mcp(McpArgs),
    /// Run a skill folder's eval cases (`evals/`) in real harnesses and print its score.
    ///
    /// Each trial runs headless in a temporary home with only this skill delivered, using your
    /// own harness login. Exits 9 when Triggers or Task got worse than the baseline by its test.
    Eval(EvalArgs),
}

/// `kitling mcp`.
#[derive(Debug, Args)]
pub struct McpArgs {
    /// The agent this server acts as for its whole life, such as `claude-code`: every change is
    /// recorded as `agent:<name>`, whatever name the client reports. Without it, a 2025 client
    /// runs as the name its `initialize` reports and a 2026 (stateless) request as `mcp`.
    #[arg(long, value_name = "NAME")]
    pub agent: Option<String>,
}

/// `kitling eval`.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct EvalArgs {
    #[command(subcommand)]
    pub suite: Option<EvalSuite>,
    /// The skill folder (with `SKILL.md` and `evals/`).
    #[arg(required = true)]
    pub folder: Option<PathBuf>,
    /// An earlier version of the skill to compare with, as a folder.
    #[arg(long, value_name = "FOLDER")]
    pub baseline: Option<PathBuf>,
    /// A harness to run in (repeatable). Without it, the harnesses `--model` names, else Claude
    /// Code.
    #[arg(long = "harness", value_name = "HARNESS", value_parser = parse_harness)]
    pub harnesses: Vec<HarnessId>,
    /// The model a harness runs on when the eval names none for it in `evals/config.toml`
    /// (`[models]`), as `claude-code=sonnet`, or a bare `sonnet` when one harness runs
    /// (repeatable). A harness with neither isn't run: `kitling eval` refuses.
    #[arg(long = "model", value_name = "[HARNESS=]MODEL", value_parser = parse_model)]
    pub models: Vec<ModelChoice>,
    /// The reasoning effort a harness runs at with that model, as `claude-code=high`, or a bare
    /// `high` when one harness runs (repeatable). Like `--model`, it applies when the eval
    /// names no model or effort for the harness (`[models]`, `[efforts]`); without it the
    /// harness's own default.
    #[arg(long = "effort", value_name = "[HARNESS=]LEVEL", value_parser = parse_effort)]
    pub efforts: Vec<EffortChoice>,
    /// Trials per case per version. Without it a run is standard: 2 per case, and a third
    /// where those two disagree.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub trials: Option<u32>,
    /// Run only this case (repeatable).
    #[arg(long = "case", value_name = "CASE", value_parser = parse_case)]
    pub cases: Vec<domain::eval_suite::CaseId>,
    /// Also run every case with nothing delivered, to measure uplift.
    #[arg(long)]
    pub uplift: bool,
    /// Seconds before a trial is stopped.
    #[arg(
        long,
        default_value_t = eval_runner::runner::DEFAULT_TRIAL_TIMEOUT.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub timeout: u64,
    /// The most a trial may spend, in USD (such as `0.50`), for a harness with a spending cap.
    #[arg(long, value_name = "USD", value_parser = parse_usd)]
    pub budget_usd: Option<String>,
    /// Write the counts-only results to `evals/results/<revision>.json` in the folder.
    #[arg(long)]
    pub write_results: bool,
    /// Draft tests from the skill's description into `evals/` (for you to edit), and run
    /// nothing.
    #[arg(long)]
    pub draft_tests: bool,
}

impl EvalArgs {
    /// The skill folder; clap requires it whenever no suite subcommand is given.
    #[must_use]
    pub fn folder(&self) -> &Path {
        self.folder.as_deref().unwrap_or_else(|| Path::new("."))
    }
}

/// Suites other than a skill folder's.
#[derive(Debug, Subcommand)]
pub enum EvalSuite {
    /// Run the MCP eval suite: Claude Code answers each case headless with only `kitling mcp`
    /// on a freshly seeded Library in a sandbox HOME, graded by its answer or the Library it
    /// leaves. Each trial spends from your own Claude login.
    Mcp(McpEvalArgs),
}

/// `kitling eval mcp`.
#[derive(Debug, Args)]
pub struct McpEvalArgs {
    /// The suite folder (with `library.json` and `cases.json`), such as `apps/cli/evals/mcp`.
    pub suite: PathBuf,
    /// Trials per case.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    pub trials: u32,
    /// The model Claude Code runs; its default when left out.
    #[arg(long)]
    pub model: Option<String>,
    /// The reasoning effort Claude Code runs at (`low`, `high`, ...); its default when left
    /// out.
    #[arg(long, value_parser = parse_effort_level)]
    pub effort: Option<domain::eval_suite::EvalEffort>,
    /// Run only this case (repeatable).
    #[arg(long = "case", value_name = "CASE", value_parser = parse_case)]
    pub cases: Vec<domain::eval_suite::CaseId>,
    /// Which cases to run: the tuning cases, the held-out ones, or all.
    #[arg(long, value_enum, default_value = "tuning")]
    pub split: SplitChoice,
    /// Seconds before a trial is stopped.
    #[arg(
        long,
        default_value_t = eval_runner::runner::DEFAULT_TRIAL_TIMEOUT.as_secs(),
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub timeout: u64,
    /// The most a trial may spend, in USD (such as `0.50`).
    #[arg(long, value_name = "USD", value_parser = parse_usd)]
    pub budget_usd: Option<String>,
    /// Write the counts-only report as JSON to this file.
    #[arg(long, value_name = "FILE")]
    pub out: Option<PathBuf>,
    /// The `kitling` binary whose `mcp` the trials run, to compare builds; this binary when left
    /// out. This binary still seeds and grades, so the other one must open today's Library.
    #[arg(long, value_name = "BINARY")]
    pub server: Option<PathBuf>,
}

/// `--split`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum SplitChoice {
    Tuning,
    HeldOut,
    All,
}

/// The four Resource kinds as command-line values.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Kind {
    Skill,
    Agent,
    Command,
    Instruction,
}

impl From<Kind> for ResourceKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Skill => Self::Skill,
            Kind::Agent => Self::Agent,
            Kind::Command => Self::Command,
            Kind::Instruction => Self::Instruction,
        }
    }
}

#[derive(Debug, Args)]
pub struct ResourceArgs {
    #[command(subcommand)]
    pub action: ResourceAction,
}

/// Authored Resource fields; omitted fields keep their current value on update and propose.
#[derive(Debug, Default, Args)]
pub struct ResourceFields {
    /// Display name.
    #[arg(long)]
    pub name: Option<String>,
    /// Short description.
    #[arg(long)]
    pub description: Option<String>,
    /// A tag; repeat for several. Replaces the current tags when given.
    #[arg(long = "tag", value_name = "TAG")]
    pub tags: Vec<String>,
    /// The body; `-` reads stdin.
    #[arg(long, value_name = "FILE")]
    pub file: Option<PathBuf>,
}

/// The precondition every change to existing state needs.
#[derive(Debug, Args)]
pub struct Precondition {
    /// The etag from an earlier read; a stale value fails with exit code 4.
    #[arg(long, value_name = "ETAG", conflicts_with = "force")]
    pub if_match: Option<String>,
    /// Apply to whatever is current instead of a known etag.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Subcommand)]
pub enum ResourceAction {
    /// List Resources of this kind.
    List(ListArgs),
    /// Show one Resource and its etag.
    Get {
        /// Id, slug, or display name.
        selector: String,
    },
    /// Create a Resource.
    Create {
        #[command(flatten)]
        fields: ResourceFields,
        /// Project to create it in.
        #[arg(long)]
        project: Option<String>,
        /// Makes a retried create return the first result instead of duplicating.
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// Replace a Resource's authored fields.
    Update {
        selector: String,
        #[command(flatten)]
        fields: ResourceFields,
        #[command(flatten)]
        precondition: Precondition,
        /// Keep the change as an unpublished version: nothing is delivered until `publish`.
        #[arg(long)]
        no_publish: bool,
    },
    /// Make an unpublished version (from `update --no-publish`) the published one.
    Publish {
        selector: String,
        /// The unpublished version's revision id.
        revision: String,
        #[command(flatten)]
        precondition: Precondition,
    },
    /// List a Resource's versions, newest first.
    History {
        selector: String,
        /// List unpublished versions too.
        #[arg(long)]
        include_unpublished: bool,
        #[arg(long, default_value_t = protocol::request::DEFAULT_HISTORY_LIMIT)]
        limit: usize,
    },
    /// Delete a Resource and its installed artifacts.
    Delete {
        selector: String,
        #[command(flatten)]
        precondition: Precondition,
        /// Show what would be removed.
        #[arg(long)]
        dry_run: bool,
    },
    /// Turn a Skill, Agent or Command off: it stays in the Library and no harness loads it.
    /// Copies Kitling wrote are removed; a changed copy and your own copy stay. Instructions
    /// can't be turned off.
    Off {
        /// Id, slug, or display name.
        selector: String,
    },
    /// Turn an Off Resource on again: Kitling puts its copies back in every harness.
    On {
        /// Id, slug, or display name.
        selector: String,
    },
    /// Apply a change to the Resource, like `update`, as a new version the user can undo.
    /// Kept for agents that still propose; changes no longer wait for review.
    Propose {
        selector: String,
        #[command(flatten)]
        fields: ResourceFields,
        /// Apply only while the Resource is still at this etag; by default its current head.
        #[arg(long, value_name = "ETAG")]
        if_match: Option<String>,
        /// Ignored; kept so earlier calls still parse.
        #[arg(long)]
        proposal_id: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Filter text.
    #[arg(long, default_value = "")]
    pub query: String,
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
    #[arg(long, default_value_t = protocol::request::DEFAULT_PAGE_LIMIT)]
    pub limit: usize,
}

#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Id, slug, or display name.
    pub selector: String,
    #[arg(long, value_enum, default_value = "skill")]
    pub kind: Kind,
    /// Harness id (e.g. claude-code, codex); finds its target for the Resource.
    #[arg(long, value_name = "ID", required_unless_present = "target", value_parser = parse_harness)]
    pub harness: Option<HarnessId>,
    /// Narrow `--harness` to user or project targets.
    #[arg(long, value_enum)]
    pub scope: Option<TargetScope>,
    /// Narrow `--harness` to one Project's target, by name or id.
    #[arg(long, value_name = "NAME")]
    pub project: Option<String>,
    /// Target id, as `kitling install --harness` reports it.
    #[arg(long)]
    pub target: Option<String>,
    /// The target's install root, as reviewed; overrides the discovered root.
    #[arg(long, value_name = "DIR", requires = "target")]
    pub target_root: Option<String>,
    /// Plan against this Resource etag.
    #[arg(long, value_name = "ETAG")]
    pub if_match: Option<String>,
    /// Only show the plan.
    #[arg(long, conflicts_with = "plan_out")]
    pub dry_run: bool,
    /// Write the plan for `kitling apply --plan` instead of installing. The file must not exist.
    #[arg(long, value_name = "FILE")]
    pub plan_out: Option<PathBuf>,
    /// Replace an existing `--plan-out` file.
    #[arg(long, requires = "plan_out")]
    pub force_overwrite: bool,
}

/// Which targets `--scope` keeps.
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum TargetScope {
    User,
    Project,
}

impl From<TargetScope> for Scope {
    fn from(scope: TargetScope) -> Self {
        match scope {
            TargetScope::User => Self::User,
            TargetScope::Project => Self::Project,
        }
    }
}

/// One `--model`: a model for a named harness, or for the only harness that runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelChoice {
    /// `None` for a bare model.
    pub harness: Option<HarnessId>,
    pub model: runtime::preferences::eval_setup::EvalModel,
}

fn parse_model(value: &str) -> Result<ModelChoice, String> {
    let (harness, model) = match value.split_once('=') {
        Some((harness, model)) => (
            Some(HarnessId::built_in(harness).ok_or_else(|| {
                format!("{harness} isn't a harness; use one such as claude-code=sonnet")
            })?),
            model,
        ),
        None => (None, value),
    };
    let model = runtime::preferences::eval_setup::EvalModel::new(model)
        .map_err(|error| error.to_string())?;
    Ok(ModelChoice { harness, model })
}

/// One `--effort`: an effort for a named harness, or for the only harness that runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffortChoice {
    /// `None` for a bare level.
    pub harness: Option<HarnessId>,
    pub effort: domain::eval_suite::EvalEffort,
}

fn parse_effort(value: &str) -> Result<EffortChoice, String> {
    let (harness, effort) = match value.split_once('=') {
        Some((harness, effort)) => (
            Some(HarnessId::built_in(harness).ok_or_else(|| {
                format!("{harness} isn't a harness; use one such as claude-code=high")
            })?),
            effort,
        ),
        None => (None, value),
    };
    Ok(EffortChoice {
        harness,
        effort: parse_effort_level(effort)?,
    })
}

fn parse_effort_level(value: &str) -> Result<domain::eval_suite::EvalEffort, String> {
    domain::eval_suite::EvalEffort::new(value).map_err(|error| error.message)
}

fn parse_harness(value: &str) -> Result<HarnessId, String> {
    HarnessId::parse(value).map_err(|error| error.to_string())
}

fn parse_case(value: &str) -> Result<domain::eval_suite::CaseId, String> {
    domain::eval_suite::CaseId::try_new(value).map_err(|error| error.to_string())
}

/// A non-negative decimal amount, such as `2` or `0.50`, passed to the harness as written.
fn parse_usd(value: &str) -> Result<String, String> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, "0"));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if digits(whole) && digits(fraction) {
        Ok(value.to_owned())
    } else {
        Err("expected an amount in USD, such as 0.50".to_owned())
    }
}

#[derive(Debug, Args)]
pub struct UninstallArgs {
    pub selector: String,
    #[arg(long, value_enum, default_value = "skill")]
    pub kind: Kind,
    /// The artifact to remove; optional when the Resource has exactly one.
    #[arg(long)]
    pub artifact: Option<String>,
    #[arg(long, value_name = "ETAG")]
    pub if_match: Option<String>,
    /// List the installed artifacts only.
    #[arg(long)]
    pub dry_run: bool,
}

/// Prompt and Context Document fields.
#[derive(Debug, Default, Args)]
pub struct DocumentFields {
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long)]
    pub description: Option<String>,
    /// Content format such as `markdown` or `text`.
    #[arg(long)]
    pub format: Option<String>,
    /// The body; `-` reads stdin.
    #[arg(long, value_name = "FILE")]
    pub file: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum PromptAction {
    /// List Prompts.
    List(ListArgs),
    /// Show one Prompt.
    Get {
        /// Id or slug.
        id: String,
        /// Print only the Prompt's content, for scripts.
        #[arg(long)]
        body: bool,
    },
    /// Create a Prompt.
    Create {
        #[command(flatten)]
        fields: DocumentFields,
    },
    /// Change a Prompt; a field left out keeps its value.
    Update {
        /// Id or slug.
        id: String,
        #[command(flatten)]
        fields: DocumentFields,
        #[command(flatten)]
        precondition: Precondition,
    },
    /// Delete a Prompt.
    Delete {
        /// Id or slug.
        id: String,
        #[command(flatten)]
        precondition: Precondition,
    },
}

#[derive(Debug, Subcommand)]
pub enum ContextAction {
    /// List Contexts.
    List(ListArgs),
    /// Show one Context.
    Get {
        /// Id or slug.
        id: String,
        /// Print only the text that loads the Context into a session, for scripts.
        #[arg(long)]
        body: bool,
    },
    /// Create a Context.
    Create {
        #[arg(long)]
        title: String,
        #[arg(long, default_value = "")]
        description: String,
        /// The Project whose folder file references are relative to.
        #[arg(long, value_name = "PROJECT_ID")]
        project: Option<String>,
    },
    /// Change a Context; a field left out keeps its value.
    Update {
        /// Id or slug.
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Move the Context to this Project; an empty value removes its Project.
        #[arg(long, value_name = "PROJECT_ID")]
        project: Option<String>,
        #[command(flatten)]
        precondition: Precondition,
    },
    /// Delete a Context and its notes.
    Delete {
        /// Id or slug.
        id: String,
        #[command(flatten)]
        precondition: Precondition,
    },
    /// Documents inside a Context Collection.
    Doc {
        #[command(subcommand)]
        action: ContextDocAction,
    },
    /// Files a Context points at in its Project folder.
    File {
        #[command(subcommand)]
        action: ContextFileAction,
    },
    /// Create a Context from a folder: each text file becomes a note, or with `--reference` a
    /// file reference read fresh on every load. Hidden, ignored, and binary files are skipped.
    Import {
        folder: PathBuf,
        /// Defaults to the folder's name.
        #[arg(long)]
        title: Option<String>,
        /// The Project (id, name, or folder) the Context belongs to.
        #[arg(long)]
        project: Option<String>,
        /// Reference the files in place instead of copying them; needs `--project` as the project
        /// folder.
        #[arg(long, requires = "project")]
        reference: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ContextFileAction {
    /// Reference a file, by its path inside the Context's Project folder.
    Add { collection: String, path: String },
    /// Stop referencing a file.
    Remove { id: String },
    /// Record a referenced file's current contents, so it reads as current again.
    Refresh { id: String },
}

#[derive(Debug, Subcommand)]
pub enum ContextDocAction {
    /// List the notes in a Context.
    List {
        /// The Context's id or slug.
        collection: String,
        #[command(flatten)]
        list: ListArgs,
    },
    /// Show one note.
    Get { id: String },
    /// Create a note in a Context.
    Create {
        /// The Context's id or slug.
        collection: String,
        /// Path of the document inside the collection.
        #[arg(long)]
        path: String,
        #[command(flatten)]
        fields: DocumentFields,
    },
    /// Change a note; a field left out keeps its value.
    Update {
        id: String,
        #[arg(long)]
        path: Option<String>,
        #[command(flatten)]
        fields: DocumentFields,
        #[command(flatten)]
        precondition: Precondition,
    },
    /// Delete a note.
    Delete {
        id: String,
        #[command(flatten)]
        precondition: Precondition,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProjectAction {
    /// Register a local Project.
    Add { name: String, path: PathBuf },
}

#[derive(Debug, Subcommand)]
pub enum ProposalsAction {
    /// List proposals newest first.
    List {
        /// Only proposals for this Resource (needs `--kind`).
        #[arg(long, requires = "kind")]
        selector: Option<String>,
        #[arg(long, value_enum, requires = "selector")]
        kind: Option<Kind>,
        #[arg(long, default_value_t = protocol::request::DEFAULT_PAGE_LIMIT)]
        limit: usize,
    },
}

#[derive(Debug, Subcommand)]
pub enum PolicyAction {
    /// Print the current agent write policy.
    Show,
    /// Change the agent write policy: `on` (agents change content; adding tools or sources asks
    /// you) or `off` (agents only read). `allow` and `propose_only` mean `on`.
    Set { policy: String },
}

#[derive(Debug, Subcommand)]
pub enum LibraryAction {
    /// Write the Library as one Library file (`.kitling-library`): every skill, agent, command
    /// and instruction with its history, and the sources they follow at their pinned versions.
    /// Nothing tied to this Mac is included.
    Export {
        /// Where to save the file; replaced if it exists.
        file: PathBuf,
    },
    /// Import a Library file into this Library, which must be new (no skills yet). Followed
    /// sources are checked again at their pinned versions.
    Import {
        /// The `.kitling-library` file.
        file: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub enum SourceAction {
    /// Add a git source. With `--dry-run`, fetch it and preview what it would install (the
    /// commit its reference resolves to, and every file, script, and permission). Without it,
    /// ask to add it: you review and install it in Kitling (Review).
    Add {
        /// The repository: `https://`, `ssh://`, or `git@host:owner/repo`.
        url: String,
        /// A branch, tag, or full commit; the default branch when absent.
        #[arg(long = "ref", value_name = "REF")]
        reference: Option<String>,
        /// The folder in the repository; the repository root when absent.
        #[arg(long)]
        path: Option<String>,
        /// Fetch and preview only; nothing is added.
        #[arg(long)]
        dry_run: bool,
    },
    /// List the sources, their pins, members, and last update checks.
    List {
        #[arg(long, default_value_t = protocol::request::DEFAULT_PAGE_LIMIT)]
        limit: usize,
    },
    /// Check one source for an update now. An update waits for your review in Kitling.
    Check {
        /// The source id from `kitling source list`.
        source: String,
    },
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::Parser as _;

    /// Each Prompt and Context change names what it does, not a flattened field group's doc.
    #[test]
    fn prompt_and_context_changes_have_their_own_help() {
        for (args, about) in [
            (&["prompt", "create"][..], "Create a Prompt"),
            (&["prompt", "update"], "Change a Prompt"),
            (&["prompt", "delete"], "Delete a Prompt"),
            (&["context", "create"], "Create a Context"),
            (&["context", "update"], "Change a Context"),
            (&["context", "delete"], "Delete a Context"),
            (&["context", "doc", "create"], "Create a note in a Context"),
            (&["context", "doc", "update"], "Change a note"),
            (&["context", "doc", "delete"], "Delete a note"),
        ] {
            let mut argv = vec!["kitling"];
            argv.extend_from_slice(args);
            argv.push("--help");
            let help = Cli::try_parse_from(argv)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(help.starts_with(about), "{args:?}: {help}");
            for wrong in [
                "precondition every change",
                "Prompt and Context Document fields",
            ] {
                assert!(!help.contains(wrong), "{args:?}: {help}");
            }
        }
    }
}
