//! `kitling`: the agent-facing command line for a Kitling Library.
//!
//! Requests travel over the running app's socket when it serves the Library, so they share the
//! app's write queue and its windows refresh; otherwise the CLI takes exclusive ownership of the
//! Library and runs them in process. Data (with `--json`, the whole envelope) goes to stdout,
//! errors to stderr, and the exit code is the response's `ErrorCode::exit_code`.

mod args;
mod commands;
mod eval;
mod eval_words;
mod mcp;
mod mcp_eval;
mod output;
mod transport;

use args::{Cli, ContextAction, PolicyAction, PromptAction, Verb};
use clap::Parser;
use commands::Session;
use protocol::{
    request::parse_client_actor,
    response::{ErrorBody, ErrorCode, Response},
};
use runtime::preferences::{
    AgentWritePolicy, library_on_this_mac, load_agent_write_policy, save_agent_write_policy,
};
use transport::Target;

fn main() {
    let cli = Cli::parse();
    std::process::exit(run(cli));
}

/// Kills any `process_group(0)` children spawned by this CLI process (such as in-process git
/// fetches) before exiting on SIGINT/SIGTERM, so orphaned children cannot keep writing after
/// the process releases its file locks.
fn install_child_group_signal_cleanup() {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGINT, SIGTERM]) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("kitling-signal-cleanup".to_owned())
        .spawn(move || {
            if let Some(signal) = signals.forever().next() {
                harnesses::process::kill_active_process_groups();
                let code = if signal == SIGTERM { 143 } else { 130 };
                std::process::exit(code);
            }
        });
}

fn fail(code: ErrorCode, message: impl Into<String>, json: bool) -> i32 {
    output::print(
        &Response::failure(ErrorBody::new(code, message), None),
        json,
    )
}

fn run(cli: Cli) -> i32 {
    let json = cli.json;
    let actor = match parse_client_actor(Some(&cli.actor)) {
        Ok(actor) => actor,
        Err(error) => return output::print(&Response::failure(error, None), json),
    };
    if let Verb::Policy { action } = cli.command {
        return policy(action, &actor, json);
    }
    if let Verb::Eval(arguments) = cli.command {
        return match &arguments.suite {
            Some(args::EvalSuite::Mcp(mcp)) => mcp_eval::run(mcp, json),
            None => eval::run(&arguments, json),
        };
    }
    install_child_group_signal_cleanup();
    let explicit_library = cli.library.is_some();
    let Some(library) = cli.library.or_else(library_on_this_mac) else {
        return fail(
            ErrorCode::Usage,
            "no Library on this Mac: HOME is not set; pass --library <path>",
            json,
        );
    };
    let library = match commands::absolute(&library) {
        Ok(library) => library,
        Err(response) => return output::print(&response, json),
    };
    let target = Target {
        library,
        actor,
        require_app: cli.require_app,
        explicit_library,
    };
    if let Verb::Mcp(arguments) = &cli.command {
        // The launch, not the client, names the agent.
        let agent = match arguments.agent.as_deref() {
            None => None,
            Some(name) => match engine::operation::Actor::agent(name) {
                Ok(agent) => Some(agent),
                Err(_) => {
                    return fail(
                        ErrorCode::Usage,
                        format!(
                            "--agent needs a name without control characters, such as \
                             claude-code; got {name:?}"
                        ),
                        json,
                    );
                }
            },
        };
        return match mcp::server::serve(target, agent) {
            Ok(()) => 0,
            Err(error) => fail(
                ErrorCode::Internal,
                format!("MCP stdio failed: {error}"),
                false,
            ),
        };
    }
    // `--body` prints only a Prompt's content or a Context's rendered text, for scripts.
    let body_field = match &cli.command {
        _ if json => None,
        Verb::Prompt {
            action: PromptAction::Get { body: true, .. },
        } => Some("content"),
        Verb::Context {
            action: ContextAction::Get { body: true, .. },
        } => Some("text"),
        _ => None,
    };
    let mut session = Session::new(target);
    let response = commands::run(&mut session, cli.command);
    if let Some(field) = body_field
        && response.ok
        && let Some(content) = response
            .data
            .as_ref()
            .and_then(|data| data.get(field))
            .and_then(serde_json::Value::as_str)
    {
        output::stdout(content);
        return 0;
    }
    output::print(&response, json)
}

/// Why a terminal policy change is refused, or `None` when it may ask for confirmation.
///
/// The agent write policy guards against well-behaved agents and MCP clients, which run
/// `kitling` without a terminal or declare themselves `agent:*`. It cannot stop arbitrary code
/// running as the user, so changes belong in the Kitling app; the CLI only accepts one typed at
/// an interactive terminal.
fn policy_change_refusal(
    actor: &engine::operation::Actor,
    environment_actor: Option<&str>,
    interactive: bool,
) -> Option<&'static str> {
    use engine::operation::{Actor, ActorKind};
    if actor.kind() == ActorKind::Agent
        || environment_actor.is_some_and(|actor| {
            Actor::parse(actor.trim()).is_ok_and(|actor| actor.kind() == ActorKind::Agent)
        })
    {
        return Some(AGENT_POLICY_REFUSAL);
    }
    (!interactive).then_some(NON_INTERACTIVE_POLICY_REFUSAL)
}

const AGENT_POLICY_REFUSAL: &str =
    "agents cannot change the agent write policy; change it in the Kitling app settings";

const NON_INTERACTIVE_POLICY_REFUSAL: &str = "changing the agent write policy needs an \
     interactive terminal and a typed confirmation; change it in the Kitling app settings instead";

fn confirmed_at_terminal(policy: AgentWritePolicy) -> bool {
    use std::io::{BufRead as _, Write as _};
    let mut stderr = std::io::stderr();
    let _ = write!(
        stderr,
        "Agents will be able to {}. Type {} to confirm: ",
        match policy {
            AgentWritePolicy::Off => "only read",
            AgentWritePolicy::On => {
                "change your skills, Prompts and Contexts (each change is a version you can undo; \
                 adding tools or sources still asks you)"
            }
        },
        policy.as_str()
    );
    let _ = stderr.flush();
    let mut typed = String::new();
    std::io::stdin().lock().read_line(&mut typed).is_ok() && typed.trim() == policy.as_str()
}

fn policy(action: Option<PolicyAction>, actor: &engine::operation::Actor, json: bool) -> i32 {
    use std::io::IsTerminal as _;
    let report = |policy: AgentWritePolicy| {
        output::print(
            &Response::success(serde_json::json!({ "agent_writes": policy.as_str() }), None),
            json,
        )
    };
    match action {
        None | Some(PolicyAction::Show) => report(load_agent_write_policy()),
        Some(PolicyAction::Set { policy }) => {
            let interactive = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
            let environment_actor = std::env::var("KITLING_ACTOR").ok();
            if let Some(refusal) =
                policy_change_refusal(actor, environment_actor.as_deref(), interactive)
            {
                return fail(ErrorCode::ApprovalDenied, refusal, json);
            }
            let Some(parsed) = AgentWritePolicy::parse(&policy) else {
                return fail(
                    ErrorCode::Usage,
                    format!("unknown policy {policy:?}; use on or off"),
                    json,
                );
            };
            if !confirmed_at_terminal(parsed) {
                return fail(
                    ErrorCode::ApprovalDenied,
                    "the policy change was not confirmed; nothing changed",
                    json,
                );
            }
            match save_agent_write_policy(parsed) {
                Ok(()) => report(parsed),
                Err(error) => fail(ErrorCode::Internal, error.to_string(), json),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AGENT_POLICY_REFUSAL, NON_INTERACTIVE_POLICY_REFUSAL, policy_change_refusal};
    use engine::operation::Actor;

    #[test]
    fn only_an_interactive_non_agent_may_ask_to_change_the_policy()
    -> Result<(), Box<dyn std::error::Error>> {
        let cli = Actor::cli("terminal")?;
        let agent = Actor::agent("codex")?;
        assert_eq!(policy_change_refusal(&cli, None, true), None);
        assert_eq!(
            policy_change_refusal(&cli, None, false),
            Some(NON_INTERACTIVE_POLICY_REFUSAL)
        );
        assert_eq!(
            policy_change_refusal(&agent, None, true),
            Some(AGENT_POLICY_REFUSAL)
        );
        assert_eq!(
            policy_change_refusal(&cli, Some("agent:codex"), true),
            Some(AGENT_POLICY_REFUSAL)
        );
        assert_eq!(policy_change_refusal(&cli, Some("cli:me"), true), None);
        Ok(())
    }
}
