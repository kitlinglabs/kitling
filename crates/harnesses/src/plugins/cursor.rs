//! Cursor loads Claude Code's plugins (checked 2026-12-07 against Cursor's
//! `extensions/cursor-agent-exec/dist/main.js`, `loadAllEnabledPlugins`).
//!
//! Cursor reads Claude Code's `~/.claude/plugins/installed_plugins.json` and `enabledPlugins` in
//! `~/.claude/settings.json`, and a Project's `.claude` settings: a user-scope plugin Claude Code
//! has on is loaded, and a Project's `false` turns it off there. Claude Code's managed settings
//! are not read. Each install is Claude Code's ([`RecordedInstall::owner`]), so uninstalling it
//! with Claude Code's command stops Cursor loading it too.
//!
//! Cursor's "third-party" setting (`thirdPartyExtensibilityEnabled`, on unless set) turns this
//! off. It lives in Cursor's own storage, `User/globalStorage/state.vscdb` (SQLite), in the JSON
//! value of [`APPLICATION_USER_KEY`]; Kitling reads that one key without writing or locking
//! (`immutable=1`). The file changes all the time, so it is never stamped: a changed setting is
//! seen at the next plugin observation.

use super::{HarnessPlugins, PluginRecords, claude};
use domain::harness::HarnessId;
use domain::library::Project;
use std::path::{Path, PathBuf};

const APPLICATION_USER_KEY: &str = "src.vs.platform.reactivestorage.browser.reactiveStorageServiceImpl.persistentStorage.applicationUser";

pub(super) fn read(plugins: &HarnessPlugins, projects: &[Project]) -> Option<PluginRecords> {
    let mut records = claude::read(plugins, projects)?;
    let home = plugins.root.parent();
    if home.is_some_and(|home| !loads_claude_plugins(&state_database(home))) {
        records.installs.clear();
    }
    for install in &mut records.installs {
        install.owner = Some(HarnessId::ClaudeCode);
    }
    Some(records)
}

/// Cursor's storage database below `home`.
fn state_database(home: &Path) -> PathBuf {
    let folder = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Cursor")
    } else {
        home.join(".config/Cursor")
    };
    folder.join("User/globalStorage/state.vscdb")
}

/// Whether Cursor's third-party setting leaves Claude Code's plugins on: on when unset, or when
/// the database or its value cannot be read.
fn loads_claude_plugins(database: &Path) -> bool {
    third_party_setting(database) != Some(false)
}

fn third_party_setting(database: &Path) -> Option<bool> {
    if !database.is_file() {
        return None;
    }
    let mut uri = String::from("file:");
    uri.push_str(
        &database
            .to_string_lossy()
            .replace('?', "%3F")
            .replace('#', "%23"),
    );
    uri.push_str("?immutable=1");
    let connection = rusqlite::Connection::open_with_flags(
        uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_URI
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let value: String = connection
        .query_row(
            "SELECT value FROM ItemTable WHERE key = ?1",
            [APPLICATION_USER_KEY],
            |row| row.get(0),
        )
        .ok()?;
    serde_json::from_str::<serde_json::Value>(&value)
        .ok()?
        .get("thirdPartyExtensibilityEnabled")?
        .as_bool()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database(folder: &Path, value: Option<&str>) -> PathBuf {
        let path = folder.join("state.vscdb");
        let connection =
            rusqlite::Connection::open(&path).unwrap_or_else(|error| panic!("{error}"));
        connection
            .execute_batch(
                "CREATE TABLE ItemTable (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB)",
            )
            .unwrap_or_else(|error| panic!("{error}"));
        if let Some(value) = value {
            connection
                .execute(
                    "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
                    [APPLICATION_USER_KEY, value],
                )
                .unwrap_or_else(|error| panic!("{error}"));
        }
        path
    }

    #[test]
    fn only_an_explicit_false_turns_claude_code_plugins_off_in_cursor() {
        let folder = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        assert!(loads_claude_plugins(&folder.path().join("absent.vscdb")));
        for (value, on) in [
            (None, true),
            (Some(r#"{"thirdPartyExtensibilityEnabled": null}"#), true),
            (Some(r#"{"thirdPartyExtensibilityEnabled": true}"#), true),
            (Some(r#"{"thirdPartyExtensibilityEnabled": false}"#), false),
            (Some("not json"), true),
        ] {
            let case = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(
                loads_claude_plugins(&database(case.path(), value)),
                on,
                "{value:?}"
            );
        }
    }
}
