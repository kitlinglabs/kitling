//! The appearance preference file in the per-user support directory.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use desktop_app::editors::Editor;
use desktop_app::preferences::{AppearancePreferences, LibraryLayout, ThemePreference};

const FILE_NAME: &str = "appearance-preferences";

const fn theme_name(theme: ThemePreference) -> &'static str {
    match theme {
        ThemePreference::System => "system",
        ThemePreference::Light => "light",
        ThemePreference::Dark => "dark",
    }
}

fn parse_theme(value: &str) -> Option<ThemePreference> {
    match value.trim() {
        "system" => Some(ThemePreference::System),
        "light" => Some(ThemePreference::Light),
        "dark" => Some(ThemePreference::Dark),
        _ => None,
    }
}

const fn layout_name(layout: LibraryLayout) -> &'static str {
    match layout {
        LibraryLayout::List => "list",
        LibraryLayout::Compact => "compact",
        LibraryLayout::Grid => "grid",
    }
}

fn parse_layout(value: &str) -> Option<LibraryLayout> {
    match value.trim() {
        "list" => Some(LibraryLayout::List),
        "compact" => Some(LibraryLayout::Compact),
        "grid" => Some(LibraryLayout::Grid),
        _ => None,
    }
}

pub fn load() -> (AppearancePreferences, Option<String>) {
    let Some(path) = file_path() else {
        return (AppearancePreferences::default(), None);
    };
    match load_from(&path) {
        Ok(preferences) => (preferences, None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            (AppearancePreferences::default(), None)
        }
        Err(error) => (
            AppearancePreferences::default(),
            Some(format!(
                "Kitling couldn't read the saved theme. Using the defaults instead: {error}"
            )),
        ),
    }
}

pub fn save(preferences: AppearancePreferences) -> Result<(), String> {
    let path = file_path().ok_or(
        "Theme changed for this session, but Kitling couldn't find a local settings folder.",
    )?;
    write(&path, preferences).map_err(|error| {
        format!("Theme changed for this session, but Kitling couldn't save it: {error}")
    })
}

fn load_from(path: &Path) -> io::Result<AppearancePreferences> {
    let invalid = |message| io::Error::new(io::ErrorKind::InvalidData, message);
    let mut preferences = AppearancePreferences::default();
    for line in fs::read_to_string(path)?.lines() {
        match line.split_once('=') {
            Some(("theme", value)) => {
                preferences.theme = parse_theme(value)
                    .ok_or_else(|| invalid("the theme must be system, light, or dark"))?;
            }
            Some(("library_layout", value)) => {
                preferences.library_layout = parse_layout(value)
                    .ok_or_else(|| invalid("the Library layout must be list, compact, or grid"))?;
            }
            // One this build doesn't know (written by a newer one) is Automatic.
            Some(("editor", value)) => preferences.editor = Editor::from_key(value.trim()),
            // Files written before the sidebar dropped its avatar, or the Usage page its
            // context window control, also hold those choices: the values are read past and
            // not written again.
            Some(("avatar" | "context_window", _)) => {}
            _ => {
                return Err(invalid(
                    "the appearance preferences contain an unknown line",
                ));
            }
        }
    }
    Ok(preferences)
}

fn write(path: &Path, preferences: AppearancePreferences) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut lines = format!(
        "theme={}\nlibrary_layout={}\n",
        theme_name(preferences.theme),
        layout_name(preferences.library_layout)
    );
    if let Some(editor) = preferences.editor {
        lines.push_str("editor=");
        lines.push_str(editor.key());
        lines.push('\n');
    }
    fs::write(path, lines)
}

/// The preference file in the per-user support directory. Desktop unit tests have none, so they
/// load defaults and never read or write the real user's appearance preferences.
fn file_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    runtime::preferences::support_directory().map(|directory| directory.join(FILE_NAME))
}

#[cfg(test)]
#[path = "appearance_preferences_tests.rs"]
mod tests;
