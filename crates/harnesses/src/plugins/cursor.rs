//! Cursor loads Claude Code's plugins (checked 2026-12-07 against Cursor's
//! `extensions/cursor-agent-exec/dist/main.js`, `loadAllEnabledPlugins`).
//!
//! Cursor reads Claude Code's `~/.claude/plugins/installed_plugins.json` and `enabledPlugins` in
//! `~/.claude/settings.json`, and a Project's `.claude` settings: a user-scope plugin Claude Code
//! has on is loaded, and a Project's `false` turns it off in that Project only (the user Target
//! stays provided). Claude Code's managed settings
//! are not read. Each install is Claude Code's ([`RecordedInstall::owner`]), so uninstalling it
//! with Claude Code's command stops Cursor loading it too.
//!
//! Cursor's "third-party" setting (`thirdPartyExtensibilityEnabled`, on unless set) turns this
//! off. It lives in Cursor's own storage, `User/globalStorage/state.vscdb` (SQLite), in the JSON
//! value of [`APPLICATION_USER_KEY`]; Kitling reads that one key without writing or locking
//! (`immutable=1`). The file changes all the time, so it is never stamped: a changed setting is
//! seen at the next plugin observation.
//!
//! Cursor's own marketplace plugins (checked the same day, `loadFromMarketplaceSource`) are
//! different: at each start Cursor asks its account server which plugins are on
//! (`listEnabledPlugins`), downloads a missing version into
//! `~/.cursor/plugins/cache/<marketplace>/<plugin>/<version>/`, marks it [`CACHE_COMPLETE`], and
//! deletes the older versions of a plugin that is on. A plugin turned off or uninstalled keeps
//! its files, and nothing on disk says which plugins are on, so their members go to
//! [`super::ObservedPlugins::cached`]: Kitling only says Cursor may load a skill of that name,
//! and keeps delivering its own copy. Only Cursor's Plugins settings uninstall one: there is no
//! command.

use super::{
    HarnessPlugins, InstallScope, MAX_PLUGINS, MAX_VERSIONS, PluginId, PluginRecords,
    RecordedInstall, claude, is_real_folder, real_subfolders,
};
use domain::harness::HarnessId;
use domain::library::Project;
use std::path::{Path, PathBuf};

const APPLICATION_USER_KEY: &str = "src.vs.platform.reactivestorage.browser.reactiveStorageServiceImpl.persistentStorage.applicationUser";

/// The file Cursor writes into a plugin version it finished downloading.
pub(super) const CACHE_COMPLETE: &str = ".cache-complete";

pub(super) fn read(plugins: &HarnessPlugins, projects: &[Project]) -> Option<PluginRecords> {
    let claude = claude::read(plugins, projects).filter(|_| is_real_folder(&plugins.cache));
    let own = plugins
        .own_cache
        .as_deref()
        .filter(|cache| is_real_folder(cache))
        .map(own_installs);
    if claude.is_none() && own.is_none() {
        return None;
    }
    let mut records = claude.unwrap_or_default();
    let home = plugins.root.parent();
    if home.is_some_and(|home| !loads_claude_plugins(&state_database(home))) {
        records.installs.clear();
    }
    for install in &mut records.installs {
        install.owner = Some(HarnessId::ClaudeCode);
    }
    for install in own.into_iter().flatten() {
        records.user.insert(install.id.clone(), true);
        records.installs.push(install);
    }
    Some(records)
}

/// Every version of a plugin Cursor finished downloading into `cache`, whatever its account
/// server says about it.
fn own_installs(cache: &Path) -> Vec<RecordedInstall> {
    let mut installs = Vec::new();
    for marketplace_folder in real_subfolders(cache, MAX_PLUGINS) {
        for plugin_folder in real_subfolders(&marketplace_folder, MAX_PLUGINS) {
            let (Some(marketplace), Some(plugin)) = (
                marketplace_folder
                    .file_name()
                    .and_then(|name| name.to_str()),
                plugin_folder.file_name().and_then(|name| name.to_str()),
            ) else {
                continue;
            };
            let Some(id) = PluginId::parse(&format!("{plugin}@{marketplace}")) else {
                continue;
            };
            for version in real_subfolders(&plugin_folder, MAX_VERSIONS) {
                if !std::fs::symlink_metadata(version.join(CACHE_COMPLETE))
                    .is_ok_and(|metadata| metadata.is_file())
                {
                    continue;
                }
                installs.push(RecordedInstall {
                    id: id.clone(),
                    scope: InstallScope::User,
                    version: version
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned),
                    install_paths: vec![version],
                    commit: None,
                    owner: None,
                    unconfirmed_cache: Some(cache.to_path_buf()),
                });
            }
        }
    }
    installs
}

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
