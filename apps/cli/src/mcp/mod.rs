//! `kitling mcp`: a Model Context Protocol server over stdio (JSON-RPC 2.0, one message per
//! line), designed for agents rather than mirrored from the CLI.
//!
//! The `kitling.cli/1` protocol stays the one transport: each tool call becomes one or more
//! protocol requests and runs through the same transport and host as the CLI. This module is the
//! presentation over it.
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
