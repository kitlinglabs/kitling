//! Marketplace catalogs and plugin layouts (sources plan, Phase 7), read from fetched files.
//!
//! A Claude Code marketplace is `.claude-plugin/marketplace.json`; Codex reads
//! `.agents/plugins/marketplace.json` (and the Claude Code location). Each catalog entry names a
//! plugin and where its files are: a folder of the marketplace repository, or another git
//! repository ([`catalog`]). A plugin is a folder with `skills/`, `agents/`, and `commands/`
//! (Kitling imports these as members) and hooks, MCP and LSP servers, settings, and executables
//! (listed as **Not imported**) ([`plugin`]). Formats are recorded in
//! `harness-compatibility.md`.
//!
//! Everything here is untrusted input: a catalog is refused over [`MAX_CATALOG_BYTES`] before it
//! is parsed, every name and description is display text that goes through
//! [`domain::trust::remote_text`], and every location goes through the Phase 4 source rules
//! (`ProposedSource`). Only git-hosted plugins are fetched: package-manager, archive, and
//! command sources are Not imported. Nothing here reads a disk or a network.

pub mod catalog;
pub mod plugin;

use domain::trust::remote_text;
use domain::upstream::UpstreamPath;
use serde_json::Value;

/// Largest catalog or plugin manifest read, in bytes (sources plan, Performance: catalogs 1 MiB).
pub const MAX_CATALOG_BYTES: usize = 1024 * 1024;

/// Longest name, version, or category kept, in characters.
const MAX_NAME_CHARS: usize = 128;
/// Longest description kept, in characters.
const MAX_DESCRIPTION_CHARS: usize = 1_024;

/// Why a catalog or plugin manifest was not read.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CatalogError {
    /// Over [`MAX_CATALOG_BYTES`]; refused before parsing.
    #[error("the catalog is larger than {} MiB", MAX_CATALOG_BYTES / (1024 * 1024))]
    TooLarge,
    /// Not the expected JSON shape. The text is sanitised.
    #[error("the catalog could not be read: {0}")]
    Invalid(String),
    /// No catalog where one was looked for (a plugin with no marketplace).
    #[error("no marketplace catalog here")]
    Missing,
}

fn bounded(text: &str, chars: usize) -> String {
    remote_text(text).chars().take(chars).collect()
}

fn text(value: Option<&Value>, chars: usize) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(|text| bounded(text, chars))
        .filter(|text| !text.trim().is_empty())
}

fn parse_json(bytes: &[u8]) -> Result<Value, CatalogError> {
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err(CatalogError::TooLarge);
    }
    serde_json::from_slice(bytes)
        .map_err(|error| CatalogError::Invalid(remote_text(&error.to_string())))
}

/// A relative path from a catalog or manifest (`./x`, `x`, `.`), as a repository path; `Err`
/// with the reason for one that is absolute, escapes, or is otherwise unsafe.
fn relative_path(value: &str) -> Result<Option<UpstreamPath>, String> {
    let trimmed = value
        .strip_prefix("./")
        .unwrap_or(value)
        .trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return Ok(None);
    }
    UpstreamPath::parse(trimmed)
        .map(Some)
        .map_err(|_| format!("unsafe path “{}”", bounded(value, MAX_NAME_CHARS)))
}

#[cfg(test)]
mod tests;
