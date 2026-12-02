//! Copy for the Settings sections about agents: the agent access switches and eval budget, the
//! `kitling` command-line tool, MCP setup for `kitling mcp` per AI tool, and the CLI socket.

use desktop_app::agent_setup::{CliInstall, McpClient, McpConnection};
use desktop_app::supervisor::CliSocketStatus;
use desktop_ui::primitives::status::Tone;
use runtime::kitling_skill::KitlingSkillState;
use runtime::preferences::{AgentEvalBudget, AgentWritePolicy};
use std::path::Path;

/// The agent access switch's label: on, agents change content directly.
pub(crate) const AGENT_WRITES_LABEL: &str = "Agents can change skills";

/// What the switch keeps asking about when it is on.
pub(crate) const AGENT_WRITES_DESCRIPTION: &str =
    "Changes apply as versions you can undo. Adding tools or sources asks you first.";

/// The policy the switch shows as on.
pub(crate) fn agent_writes_on(policy: AgentWritePolicy) -> bool {
    policy == AgentWritePolicy::On
}

/// "Agents can run evals": off until the user turns it on (docs/mcp-agent-ux-plan.md, 5.4).
pub(crate) const AGENT_EVALS_LABEL: &str = "Agents can run evals";

/// Why running evals is its own switch: it spends.
pub(crate) const AGENT_EVALS_DESCRIPTION: &str =
    "Runs use your own harness logins and count against your budget.";

/// "Agents can read eval transcripts", shown while agents can run evals (5.5).
pub(crate) const AGENT_TRANSCRIPTS_LABEL: &str = "Agents can read eval transcripts";

/// What the transcript switch sends, and to whom.
pub(crate) const AGENT_TRANSCRIPTS_DESCRIPTION: &str =
    "Send the transcripts of failed trials to the agent that ran them.";

/// The Kitling skill switch (`runtime::kitling_skill`): off until the user turns it on.
pub(crate) const KITLING_SKILL_LABEL: &str = "Kitling skill";

/// What turning the Kitling skill on does.
pub(crate) const KITLING_SKILL_DESCRIPTION: &str = "Tells your agents when and how to use Kitling.";

/// Whether the Kitling skill switch shows as on: Kitling's copy is in the Library, edited or not.
pub(crate) const fn kitling_skill_on(state: KitlingSkillState) -> bool {
    state.is_on()
}

pub(crate) const BUDGET_PER_RUN_LABEL: &str = "Per run";
pub(crate) const BUDGET_PER_RUN_DESCRIPTION: &str = "Runs over this wait for you to start them.";
pub(crate) const BUDGET_PER_DAY_LABEL: &str = "Per day";
pub(crate) const BUDGET_PER_DAY_DESCRIPTION: &str = "All agents together. Resets at midnight.";

/// The budget fields' accessible names.
pub(crate) const TOKENS_PER_RUN: &str = "Tokens per run";
pub(crate) const DOLLARS_PER_RUN: &str = "Dollars per run";
pub(crate) const TOKENS_PER_DAY: &str = "Tokens per day";
pub(crate) const DOLLARS_PER_DAY: &str = "Dollars per day";

/// An empty dollar field: tokens alone limit the runs.
pub(crate) const NO_DOLLAR_LIMIT: &str = "No limit";

pub(crate) const TOKENS_PROBLEM: &str = "Enter a whole number of tokens, like 2,000,000.";
pub(crate) const DOLLARS_PROBLEM: &str = "Enter dollars, like 5 or 2.50, or leave it empty.";
pub(crate) const DAY_UNDER_RUN: &str = "The daily budget can’t be less than one run’s.";

/// The most a budget field accepts: far past any day's use, and well inside what the ledger
/// stores.
const MAX_BUDGET_TOKENS: u64 = 1_000_000_000_000;
const MAX_BUDGET_CENTS: u64 = 100_000 * 100;

/// A typed token budget: digits, with `,`, `_` or spaces between groups. At least 1.
pub(crate) fn parse_tokens(typed: &str) -> Result<u64, &'static str> {
    let digits: String = typed
        .trim()
        .chars()
        .filter(|character| !matches!(character, ',' | '_' | ' '))
        .collect();
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(TOKENS_PROBLEM);
    }
    digits
        .parse::<u64>()
        .ok()
        .filter(|tokens| (1..=MAX_BUDGET_TOKENS).contains(tokens))
        .ok_or(TOKENS_PROBLEM)
}

/// A typed dollar budget in cents: empty is no limit; otherwise dollars with up to two decimals
/// and an optional `$`, more than zero.
pub(crate) fn parse_dollars(typed: &str) -> Result<Option<u64>, &'static str> {
    let typed = typed.trim();
    let typed = typed.strip_prefix('$').unwrap_or(typed).trim();
    if typed.is_empty() {
        return Ok(None);
    }
    let (whole, fraction) = typed.split_once('.').unwrap_or((typed, ""));
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if (whole.is_empty() && fraction.is_empty())
        || !digits(whole)
        || !digits(fraction)
        || fraction.len() > 2
    {
        return Err(DOLLARS_PROBLEM);
    }
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse::<u64>().map_err(|_| DOLLARS_PROBLEM)?
    };
    let fraction = format!("{fraction:0<2}")
        .parse::<u64>()
        .map_err(|_| DOLLARS_PROBLEM)?;
    whole
        .checked_mul(100)
        .and_then(|cents| cents.checked_add(fraction))
        .filter(|cents| (1..=MAX_BUDGET_CENTS).contains(cents))
        .map(Some)
        .ok_or(DOLLARS_PROBLEM)
}

/// Whether a day can hold one run: the daily limits are at least the per-run ones.
pub(crate) const fn check_budget_order(budget: &AgentEvalBudget) -> Result<(), &'static str> {
    let dollars_under = matches!(
        (budget.per_day.usd_cents, budget.per_run.usd_cents),
        (Some(day), Some(run)) if day < run
    );
    if budget.per_day.tokens < budget.per_run.tokens || dollars_under {
        Err(DAY_UNDER_RUN)
    } else {
        Ok(())
    }
}

/// Tokens with thousands separators: `2,000,000`.
pub(crate) fn format_tokens(tokens: u64) -> String {
    let digits = tokens.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// What every agent's eval runs spent today against the daily budget: "Used today: 1.2M of
/// 10M tokens".
pub(crate) fn spent_today_line(spent: u64, per_day: u64) -> String {
    use crate::routes::usage::usage_presenters::short_count;
    format!(
        "Used today: {} of {} tokens",
        short_count(spent),
        short_count(per_day)
    )
}

/// A dollar field's text: empty for no limit, else dollars and cents (`2.50`).
pub(crate) fn format_dollars(cents: Option<u64>) -> String {
    cents.map_or_else(String::new, |cents| {
        format!("{}.{:02}", cents / 100, cents % 100)
    })
}

/// The CLI socket's path: the one the `kitling` command reaches, or the verify sandbox's
/// [`crate::verify::mount::ShownSocketPath`] in its place.
pub(crate) fn socket_path(cx: &gpui::App) -> Option<std::path::PathBuf> {
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    if let Some(shown) = cx.try_global::<crate::verify::mount::ShownSocketPath>() {
        return Some(std::path::PathBuf::from(shown.0));
    }
    #[cfg(not(any(test, feature = "test-support", feature = "verify")))]
    let _ = cx;
    runtime::ipc::default_socket_path()
}

/// Where the CLI connects, for display, with the home folder as `~`; `None` when this user
/// has no support directory.
pub(crate) fn socket_path_label(socket: Option<&Path>) -> String {
    socket.map_or_else(|| "Unavailable".to_owned(), display_path)
}

/// The CLI socket's state in a few words, with its tone: whether it runs, and why not.
pub(crate) fn socket_state_label(status: &CliSocketStatus) -> (String, Tone) {
    match status {
        CliSocketStatus::Running => ("Running".to_owned(), Tone::Success),
        CliSocketStatus::Starting => ("Starting…".to_owned(), Tone::Neutral),
        CliSocketStatus::NotStarted => (
            "Not running: starts when a Library opens".to_owned(),
            Tone::Neutral,
        ),
        CliSocketStatus::Disabled => ("Not running in this session".to_owned(), Tone::Neutral),
        CliSocketStatus::Failed(reason) => (format!("Not running: {reason}"), Tone::Error),
    }
}

// Every snippet launches `kitling mcp --agent <harness>`: the launch, not the client's
// self-reported name, fixes who the server acts as for the whole process
// (docs/mcp-agent-ux-plan.md, Phase 7).

/// Claude Code command that registers Kitling's MCP server for every project. Without
/// `--scope user`, Claude Code registers it only for the folder the command runs in.
pub(crate) const CLAUDE_CODE_MCP_COMMAND: &str =
    "claude mcp add --scope user kitling -- kitling mcp --agent claude-code";

/// Codex `~/.codex/config.toml` entry for Kitling's MCP server.
pub(crate) const CODEX_MCP_CONFIG: &str =
    "[mcp_servers.kitling]\ncommand = \"kitling\"\nargs = [\"mcp\", \"--agent\", \"codex\"]";

/// The `mcpServers` entry for Kitling's MCP server in Cursor's `~/.cursor/mcp.json`.
pub(crate) const CURSOR_MCP_SERVERS_JSON: &str = "{\n  \"mcpServers\": {\n    \"kitling\": {\n      \"command\": \"kitling\",\n      \"args\": [\"mcp\", \"--agent\", \"cursor\"]\n    }\n  }\n}";

/// The `mcpServers` entry for Kitling's MCP server in Pi's `~/.pi/agent/mcp.json`.
pub(crate) const PI_MCP_SERVERS_JSON: &str = "{\n  \"mcpServers\": {\n    \"kitling\": {\n      \"command\": \"kitling\",\n      \"args\": [\"mcp\", \"--agent\", \"pi\"]\n    }\n  }\n}";

/// The `opencode` command that registers Kitling's MCP server for every project. It writes the
/// entry in whichever config shape the installed version reads.
pub(crate) const OPENCODE_MCP_COMMAND: &str =
    "opencode mcp add kitling --global -- kitling mcp --agent opencode";

/// What to copy to connect `client`.
pub(crate) const fn mcp_snippet(client: McpClient) -> &'static str {
    match client {
        McpClient::ClaudeCode => CLAUDE_CODE_MCP_COMMAND,
        McpClient::Codex => CODEX_MCP_CONFIG,
        McpClient::Cursor => CURSOR_MCP_SERVERS_JSON,
        McpClient::Pi => PI_MCP_SERVERS_JSON,
        McpClient::OpenCode => OPENCODE_MCP_COMMAND,
    }
}

/// Where the snippet goes: a terminal for a tool connected by its own command, else the tool's
/// settings file (at `settings_path`, when known).
pub(crate) fn mcp_instruction(client: McpClient, settings_path: Option<&Path>) -> String {
    let default_path = match client {
        McpClient::ClaudeCode | McpClient::OpenCode => return "Run this in Terminal:".to_owned(),
        McpClient::Codex => "~/.codex/config.toml",
        McpClient::Cursor => "~/.cursor/mcp.json",
        McpClient::Pi => "~/.pi/agent/mcp.json",
    };
    format!(
        "Add this to {}:",
        settings_path.map_or_else(|| default_path.to_owned(), display_path)
    )
}

/// The status line for `client`'s connection, read from its settings.
pub(crate) const fn mcp_connection_status(
    client: McpClient,
    connection: McpConnection,
) -> (&'static str, Tone) {
    match (client, connection) {
        (_, McpConnection::Connected) => ("Connected", Tone::Success),
        (McpClient::ClaudeCode, McpConnection::SomeProjects) => (
            "Connected for some projects only. Run the command to connect everywhere.",
            Tone::Warning,
        ),
        (_, McpConnection::SomeProjects | McpConnection::NotConnected) => {
            ("Not set up", Tone::Neutral)
        }
        (_, McpConnection::NeedsExtension) => (PI_NEEDS_ADAPTER, Tone::Warning),
        (_, McpConnection::Unknown) => ("Couldn’t read its settings", Tone::Warning),
    }
}

/// Pi runs MCP servers only through the `pi-mcp-adapter` extension.
pub(crate) const PI_NEEDS_ADAPTER: &str =
    "Needs the pi-mcp-adapter extension: run pi install npm:pi-mcp-adapter, then restart Pi.";

/// The command-line tool row's status line.
pub(crate) fn cli_install_status(install: &CliInstall) -> (String, Tone) {
    match install {
        CliInstall::Installed(path) => (
            format!("Installed at {}", display_path(path)),
            Tone::Success,
        ),
        CliInstall::OtherCopy(path) => (
            format!("Links to another copy of Kitling ({})", display_path(path)),
            Tone::Warning,
        ),
        CliInstall::Foreign(path) => (
            format!("A different `kitling` is at {}", display_path(path)),
            Tone::Warning,
        ),
        CliInstall::NotInstalled => ("Not installed".to_owned(), Tone::Neutral),
        CliInstall::Unavailable => (
            "Not included in this build of Kitling".to_owned(),
            Tone::Warning,
        ),
    }
}

/// The command-line tool row's button: Install while it isn't, Reinstall over another copy of
/// Kitling. A file Kitling didn't put there is never replaced.
pub(crate) const fn cli_install_action(install: &CliInstall) -> Option<&'static str> {
    match install {
        CliInstall::NotInstalled => Some("Install"),
        CliInstall::OtherCopy(_) => Some("Reinstall"),
        CliInstall::Installed(_) | CliInstall::Foreign(_) | CliInstall::Unavailable => None,
    }
}

/// Whether the `kitling` a terminal finds runs Kitling's MCP server: this app's copy, or
/// another copy of Kitling.
pub(crate) const fn cli_runs_kitling(install: &CliInstall) -> bool {
    matches!(install, CliInstall::Installed(_) | CliInstall::OtherCopy(_))
}

/// Says connecting a harness cannot happen in a build without the command-line tool.
pub(crate) const CLI_NOT_INCLUDED: &str = "Connecting harnesses needs the command-line tool, which this build of Kitling doesn’t include.";

/// The line under the connection steps while the command-line tool is missing: install it
/// first, or (a build without it) that connecting cannot happen here.
pub(crate) const fn cli_missing_note(install: &CliInstall) -> Option<&'static str> {
    match install {
        CliInstall::Installed(_) | CliInstall::OtherCopy(_) => None,
        CliInstall::NotInstalled => {
            Some("Install the command-line tool above first: the server runs through it.")
        }
        CliInstall::Foreign(_) => Some(
            "The server runs through the kitling command, and the one on your PATH isn’t Kitling’s. Remove it, then install the command-line tool above.",
        ),
        CliInstall::Unavailable => Some(CLI_NOT_INCLUDED),
    }
}

/// Whether the card shows how to connect (the command to run or the config to paste, with
/// its copy button): not in a build without the command-line tool, where both could only fail.
/// Still checking counts as having it, so a build that has it never flickers.
pub(crate) const fn shows_connection_steps(install: Option<&CliInstall>) -> bool {
    !matches!(install, Some(CliInstall::Unavailable))
}

/// Shows `path` with the home folder as `~`.
pub(crate) fn display_path(path: &Path) -> String {
    std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf))
        .map_or_else(
            || path.display().to_string(),
            |relative| format!("~/{}", relative.display()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn the_switch_is_on_by_default_and_names_what_still_asks() {
        assert!(agent_writes_on(AgentWritePolicy::default()));
        assert!(!agent_writes_on(AgentWritePolicy::Off));
        assert_eq!(AGENT_WRITES_LABEL, "Agents can change skills");
        assert_eq!(
            AGENT_WRITES_DESCRIPTION,
            "Changes apply as versions you can undo. Adding tools or sources asks you first."
        );
    }

    /// Today's spend reads in short numbers against the daily budget.
    #[test]
    fn todays_spend_reads_against_the_daily_budget() {
        assert_eq!(
            spent_today_line(1_200_000, 10_000_000),
            "Used today: 1.2M of 10M tokens"
        );
        assert_eq!(
            spent_today_line(0, 10_000_000),
            "Used today: 0 of 10M tokens"
        );
        assert_eq!(
            spent_today_line(412_300, 2_000_000),
            "Used today: 412k of 2M tokens"
        );
    }

    #[test]
    fn the_eval_switches_and_budget_say_what_they_cost() {
        assert_eq!(AGENT_EVALS_LABEL, "Agents can run evals");
        assert_eq!(
            AGENT_EVALS_DESCRIPTION,
            "Runs use your own harness logins and count against your budget."
        );
        assert_eq!(AGENT_TRANSCRIPTS_LABEL, "Agents can read eval transcripts");
        assert_eq!(
            AGENT_TRANSCRIPTS_DESCRIPTION,
            "Send the transcripts of failed trials to the agent that ran them."
        );
        // Under the "Eval budget" heading, the rows don't say "budget" again.
        assert_eq!(
            (BUDGET_PER_RUN_LABEL, BUDGET_PER_DAY_LABEL),
            ("Per run", "Per day")
        );
        assert_eq!(
            BUDGET_PER_RUN_DESCRIPTION,
            "Runs over this wait for you to start them."
        );
        assert_eq!(
            BUDGET_PER_DAY_DESCRIPTION,
            "All agents together. Resets at midnight."
        );
    }

    /// The switch is on while Kitling's copy is in the Library, even one the user edited, and
    /// off for no skill or the user's own skill of the same name.
    #[test]
    fn the_kitling_skill_switch_shows_whether_kitlings_copy_is_in_the_library() {
        assert_eq!(KITLING_SKILL_LABEL, "Kitling skill");
        assert_eq!(
            KITLING_SKILL_DESCRIPTION,
            "Tells your agents when and how to use Kitling."
        );
        for (state, on) in [
            (KitlingSkillState::Off, false),
            (KitlingSkillState::NameTaken, false),
            (KitlingSkillState::Current, true),
            (KitlingSkillState::Outdated, true),
            (KitlingSkillState::Edited, true),
        ] {
            assert_eq!(kitling_skill_on(state), on, "{state:?}");
        }
    }

    #[test]
    fn token_budgets_take_whole_numbers_with_separators() {
        for (typed, expected) in [
            ("2000000", Ok(2_000_000)),
            (" 2,000,000 ", Ok(2_000_000)),
            ("1_500 000", Ok(1_500_000)),
            ("1", Ok(1)),
            ("", Err(TOKENS_PROBLEM)),
            ("0", Err(TOKENS_PROBLEM)),
            ("-5", Err(TOKENS_PROBLEM)),
            ("2.5", Err(TOKENS_PROBLEM)),
            ("2m", Err(TOKENS_PROBLEM)),
            ("1000000000001", Err(TOKENS_PROBLEM)),
            ("99999999999999999999999", Err(TOKENS_PROBLEM)),
        ] {
            assert_eq!(parse_tokens(typed), expected, "{typed:?}");
        }
    }

    #[test]
    fn dollar_budgets_are_optional_and_take_cents() {
        for (typed, expected) in [
            ("", Ok(None)),
            ("  ", Ok(None)),
            ("5", Ok(Some(500))),
            ("$5", Ok(Some(500))),
            ("2.5", Ok(Some(250))),
            ("2.50", Ok(Some(250))),
            (".75", Ok(Some(75))),
            ("3.", Ok(Some(300))),
            ("100000", Ok(Some(10_000_000))),
            ("0", Err(DOLLARS_PROBLEM)),
            ("0.00", Err(DOLLARS_PROBLEM)),
            ("2.505", Err(DOLLARS_PROBLEM)),
            ("1,000", Err(DOLLARS_PROBLEM)),
            ("-1", Err(DOLLARS_PROBLEM)),
            (".", Err(DOLLARS_PROBLEM)),
            ("100000.01", Err(DOLLARS_PROBLEM)),
            ("five", Err(DOLLARS_PROBLEM)),
        ] {
            assert_eq!(parse_dollars(typed), expected, "{typed:?}");
        }
    }

    #[test]
    fn budget_fields_show_what_they_parse() {
        for tokens in [1, 999, 1_000, 2_000_000, 1_234_567_890] {
            assert_eq!(parse_tokens(&format_tokens(tokens)), Ok(tokens));
        }
        assert_eq!(format_tokens(2_000_000), "2,000,000");
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_dollars(None), "");
        assert_eq!(format_dollars(Some(250)), "2.50");
        assert_eq!(parse_dollars(&format_dollars(Some(1_205))), Ok(Some(1_205)));
    }

    #[test]
    fn a_day_must_hold_one_run() {
        use runtime::preferences::SpendLimit;
        let budget = |run: (u64, Option<u64>), day: (u64, Option<u64>)| AgentEvalBudget {
            per_run: SpendLimit {
                tokens: run.0,
                usd_cents: run.1,
            },
            per_day: SpendLimit {
                tokens: day.0,
                usd_cents: day.1,
            },
        };
        assert_eq!(check_budget_order(&AgentEvalBudget::DEFAULT), Ok(()));
        assert_eq!(check_budget_order(&budget((10, None), (10, None))), Ok(()));
        assert_eq!(
            check_budget_order(&budget((10, Some(500)), (10, None))),
            Ok(())
        );
        assert_eq!(
            check_budget_order(&budget((10, None), (10, Some(100)))),
            Ok(())
        );
        assert_eq!(
            check_budget_order(&budget((11, None), (10, None))),
            Err(DAY_UNDER_RUN)
        );
        assert_eq!(
            check_budget_order(&budget((10, Some(500)), (10, Some(499)))),
            Err(DAY_UNDER_RUN)
        );
    }

    /// A build without the command-line tool says so instead of pointing at an install that
    /// cannot happen; a build that includes it asks for the install first.
    #[test]
    fn connecting_names_the_missing_command_line_tool_accurately() {
        assert_eq!(
            cli_missing_note(&CliInstall::NotInstalled),
            Some("Install the command-line tool above first: the server runs through it.")
        );
        assert_eq!(
            cli_missing_note(&CliInstall::Unavailable),
            Some(CLI_NOT_INCLUDED)
        );
        assert_eq!(
            CLI_NOT_INCLUDED,
            "Connecting harnesses needs the command-line tool, which this build of Kitling doesn’t include."
        );
        assert_eq!(
            cli_missing_note(&CliInstall::Installed("/usr/local/bin/kitling".into())),
            None
        );
    }

    /// Another copy of Kitling offers Reinstall; a file Kitling didn't put there is named and
    /// never replaced, and connecting asks for it to go first.
    #[test]
    fn a_kitling_that_isnt_this_apps_says_whose_it_is() {
        let other = CliInstall::OtherCopy("/usr/local/bin/kitling".into());
        let foreign = CliInstall::Foreign("/usr/local/bin/kitling".into());
        assert_eq!(
            cli_install_status(&other),
            (
                "Links to another copy of Kitling (/usr/local/bin/kitling)".to_owned(),
                Tone::Warning
            )
        );
        assert_eq!(
            cli_install_status(&foreign),
            (
                "A different `kitling` is at /usr/local/bin/kitling".to_owned(),
                Tone::Warning
            )
        );
        assert_eq!(cli_install_action(&other), Some("Reinstall"));
        assert_eq!(cli_install_action(&foreign), None);
        assert_eq!(
            cli_install_action(&CliInstall::NotInstalled),
            Some("Install")
        );
        assert!(cli_runs_kitling(&other));
        assert!(!cli_runs_kitling(&foreign));
        assert_eq!(cli_missing_note(&other), None);
        assert!(cli_missing_note(&foreign).is_some());
    }

    /// A build without the command-line tool shows no command or config to copy: it could
    /// only fail. A build that has or can install the tool shows them, and so does one still
    /// checking.
    #[test]
    fn the_connection_steps_show_only_where_the_tool_can_exist() {
        let cases = [
            (None, true),
            (
                Some(CliInstall::Installed("/usr/local/bin/kitling".into())),
                true,
            ),
            (Some(CliInstall::NotInstalled), true),
            (Some(CliInstall::Unavailable), false),
        ];
        for (install, shown) in cases {
            assert_eq!(
                shows_connection_steps(install.as_ref()),
                shown,
                "{install:?}"
            );
        }
    }

    /// Each snippet launches `kitling mcp --agent <harness>` for its own harness, so the
    /// server acts as that agent whatever the client reports about itself.
    #[test]
    fn mcp_snippets_launch_kitling_mcp_as_their_agent() {
        let mcp_servers = |agent: &str| {
            Some(serde_json::json!({
                "mcpServers": { "kitling": { "command": "kitling", "args": ["mcp", "--agent", agent] } }
            }))
        };
        let parsed = |client| serde_json::from_str::<serde_json::Value>(mcp_snippet(client)).ok();
        assert_eq!(
            mcp_snippet(McpClient::ClaudeCode),
            "claude mcp add --scope user kitling -- kitling mcp --agent claude-code",
            "registered for every project, not just the current folder"
        );
        assert_eq!(
            mcp_snippet(McpClient::Codex),
            "[mcp_servers.kitling]\ncommand = \"kitling\"\nargs = [\"mcp\", \"--agent\", \"codex\"]"
        );
        assert_eq!(parsed(McpClient::Cursor), mcp_servers("cursor"));
        assert_eq!(parsed(McpClient::Pi), mcp_servers("pi"));
        assert_eq!(
            mcp_snippet(McpClient::OpenCode),
            "opencode mcp add kitling --global -- kitling mcp --agent opencode",
            "registered for every project, not just the current folder"
        );
    }

    /// Tools connected by their own command say to run it; the others name their settings file.
    #[test]
    fn each_snippet_says_where_it_goes() {
        assert_eq!(
            mcp_instruction(McpClient::ClaudeCode, None),
            "Run this in Terminal:"
        );
        assert_eq!(
            mcp_instruction(McpClient::OpenCode, None),
            "Run this in Terminal:"
        );
        assert_eq!(
            mcp_instruction(McpClient::Codex, None),
            "Add this to ~/.codex/config.toml:"
        );
        assert_eq!(
            mcp_instruction(McpClient::Cursor, None),
            "Add this to ~/.cursor/mcp.json:"
        );
        assert_eq!(
            mcp_instruction(McpClient::Pi, None),
            "Add this to ~/.pi/agent/mcp.json:"
        );
        assert_eq!(
            mcp_connection_status(McpClient::Pi, McpConnection::NeedsExtension),
            (PI_NEEDS_ADAPTER, Tone::Warning)
        );
        assert_eq!(
            mcp_instruction(McpClient::Cursor, Some(Path::new("/elsewhere/mcp.json"))),
            "Add this to /elsewhere/mcp.json:"
        );
    }

    #[test]
    fn socket_label_shows_the_path_or_unavailable() {
        let path = PathBuf::from("/tmp/kitling/run/kitling.sock");
        assert_eq!(
            socket_path_label(Some(&path)),
            "/tmp/kitling/run/kitling.sock"
        );
        assert_eq!(socket_path_label(None), "Unavailable");
    }

    #[test]
    fn the_socket_state_says_whether_it_runs_and_why_not() {
        assert_eq!(
            socket_state_label(&CliSocketStatus::Running),
            ("Running".to_owned(), Tone::Success)
        );
        assert_eq!(
            socket_state_label(&CliSocketStatus::Failed(
                "Address already in use".to_owned()
            )),
            (
                "Not running: Address already in use".to_owned(),
                Tone::Error
            )
        );
        assert_eq!(
            socket_state_label(&CliSocketStatus::NotStarted).0,
            "Not running: starts when a Library opens"
        );
        assert_eq!(
            socket_state_label(&CliSocketStatus::Disabled).0,
            "Not running in this session"
        );
    }

    /// Under the home folder the socket shows as `~/…`, as installed paths and the Library's
    /// location do, so the label never spells out the home folder.
    #[test]
    fn socket_label_shows_the_home_folder_as_a_tilde() {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return;
        };
        let path = home.join("Library/Application Support/Kitling/run/kitling.sock");
        assert_eq!(
            socket_path_label(Some(&path)),
            "~/Library/Application Support/Kitling/run/kitling.sock"
        );
    }
}
