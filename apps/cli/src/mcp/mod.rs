//! `kitling mcp`: a Model Context Protocol server over stdio (JSON-RPC 2.0, one message per
//! line), designed for agents rather than mirrored from the CLI.
//!
//! The `kitling.cli/1` protocol stays the one transport: each tool call becomes one or more
//! protocol requests and runs through the same transport and host as the CLI. This module is the
//! presentation over it, one concern per file:
//!
//! - [`server`]: both protocol eras, JSON-RPC, the session (who the caller is, the open
//!   transport), and eval runs as tasks-extension tasks;
//! - [`tools`]: the tools (eight for the Library, eight for the eval loop), with titles,
//!   annotations, input and output schemas, and the protocol operations each may send;
//! - [`calls`]: a tool call as its protocol requests, and their replies as one result;
//! - [`present`]: how a result looks: concise or detailed entries, content formats, long
//!   Contexts in parts;
//! - [`errors`]: a failed `Response` into one plain sentence that says what to do next;
//! - [`prompts`]: Kitling's own MCP prompts, `save-context` and `save-prompt`;
//! - [`resources`]: skills, agents, commands, instructions and Contexts as MCP resources
//!   (`kitling://<kind>/<slug>`), read-only.
//!
//! The caller is an agent from the first message. `kitling mcp --agent <name>` fixes it for the
//! process, whatever `clientInfo` says. Without it, a 2025 session is `agent:<clientInfo.name>`
//! after `initialize` (`agent:mcp` when the name is missing or unusable), its tools refuse to
//! run before `initialize`, and a second `initialize` is refused, so the caller cannot change
//! mid-session; a stateless 2026 request runs as `agent:mcp` (see [`server`]).
//! The agent write policy restricts it (by default agents change content directly, each change a
//! version the user can undo; tools a change adds and proposed sources wait for the user in the
//! Kitling app).
//!
//! MCP prompts share one namespace, so a harness can offer them without the model seeing them
//! until one is used: Kitling's own prompts, each Library Prompt named by its slug, and each
//! Context as `ctx-<slug>`, which returns the Context rendered for loading. Prompt slugs never
//! take a built-in name or the `ctx-` prefix.

pub mod calls;
pub mod errors;
pub mod present;
pub mod prompts;
pub mod resources;
pub mod server;
pub mod tools;
