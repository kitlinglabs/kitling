//! Which app "Open in" hands a file to.
//!
//! macOS's own choice for a file type is no guide: installing Xcode makes it the default for
//! Markdown, JSON and Python, and a shell script's default is often a terminal, which would run
//! it.

use std::path::Path;

use gpui::App;

use crate::host::Host;
use crate::preference_writer;

/// In the order Automatic prefers them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Editor {
    Cursor,
    VsCode,
    Zed,
    Windsurf,
    Antigravity,
    SublimeText,
    Nova,
    BbEdit,
    /// Last: it claims source files on install, so being there or being the default says little.
    Xcode,
}

impl Editor {
    pub const ALL: [Self; 9] = [
        Self::Cursor,
        Self::VsCode,
        Self::Zed,
        Self::Windsurf,
        Self::Antigravity,
        Self::SublimeText,
        Self::Nova,
        Self::BbEdit,
        Self::Xcode,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cursor => "Cursor",
            Self::VsCode => "VS Code",
            Self::Zed => "Zed",
            Self::Windsurf => "Windsurf",
            Self::Antigravity => "Antigravity",
            Self::SublimeText => "Sublime Text",
            Self::Nova => "Nova",
            Self::BbEdit => "BBEdit",
            Self::Xcode => "Xcode",
        }
    }

    /// The value the preference file stores; never change one.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Cursor => "cursor",
            Self::VsCode => "vscode",
            Self::Zed => "zed",
            Self::Windsurf => "windsurf",
            Self::Antigravity => "antigravity",
            Self::SublimeText => "sublime-text",
            Self::Nova => "nova",
            Self::BbEdit => "bbedit",
            Self::Xcode => "xcode",
        }
    }

    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|editor| editor.key() == key)
    }

    #[must_use]
    pub const fn bundle_id(self) -> &'static str {
        match self {
            Self::Cursor => "com.todesktop.230313mzl4w4u92",
            Self::VsCode => "com.microsoft.VSCode",
            Self::Zed => "dev.zed.Zed",
            Self::Windsurf => "com.exafunction.windsurf",
            Self::Antigravity => "com.google.antigravity",
            Self::SublimeText => "com.sublimetext.4",
            Self::Nova => "com.panic.Nova",
            Self::BbEdit => "com.barebones.bbedit",
            Self::Xcode => "com.apple.dt.Xcode",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenWith {
    Editor(Editor),
    /// The Mac's default app for plain text.
    TextEditor,
}

impl OpenWith {
    /// Names the app, so where the file goes is never a surprise.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Editor(editor) => format!("Open in {}", editor.name()),
            Self::TextEditor => "Open in text editor".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EditorsFound {
    pub installed: Vec<Editor>,
    /// When it is one Kitling knows.
    pub source_default: Option<Editor>,
}

/// Called from the main thread.
pub trait Editors: Send + Sync {
    /// Read on every render, so it must not block: it answers from the last look and refreshes
    /// a stale one in the background.
    fn found(&self) -> EditorsFound;
    /// Off the calling thread.
    fn open(&self, path: &Path, with: OpenWith);
}

pub struct InertEditors;

impl Editors for InertEditors {
    fn found(&self) -> EditorsFound {
        EditorsFound::default()
    }

    fn open(&self, _: &Path, _: OpenWith) {
        tracing::info!("verify sandbox: not opening a file in an editor");
    }
}

/// `chosen: None` is Automatic.
#[must_use]
pub fn choose(path: &Path, chosen: Option<Editor>, found: &EditorsFound) -> OpenWith {
    if let Some(chosen) = chosen.filter(|editor| found.installed.contains(editor)) {
        return OpenWith::Editor(chosen);
    }
    if is_plain_text(path) {
        return OpenWith::TextEditor;
    }
    automatic_editor(found).map_or(OpenWith::TextEditor, OpenWith::Editor)
}

#[must_use]
pub fn automatic_editor(found: &EditorsFound) -> Option<Editor> {
    found
        .source_default
        .filter(|editor| *editor != Editor::Xcode)
        .or_else(|| {
            Editor::ALL
                .into_iter()
                .find(|editor| found.installed.contains(editor))
        })
}

fn is_plain_text(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        ["txt", "text", "log"]
            .iter()
            .any(|plain| extension.eq_ignore_ascii_case(plain))
    })
}

#[must_use]
pub fn open_with(path: &Path, cx: &App) -> OpenWith {
    choose(
        path,
        preference_writer::editor(cx),
        &Host::get(cx).editors.found(),
    )
}

pub fn open(path: &Path, cx: &App) {
    Host::get(cx).editors.open(path, open_with(path, cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(installed: &[Editor], source_default: Option<Editor>) -> EditorsFound {
        EditorsFound {
            installed: installed.to_vec(),
            source_default,
        }
    }

    fn automatic(path: &str, found: &EditorsFound) -> OpenWith {
        choose(Path::new(path), None, found)
    }

    #[test]
    fn automatic_opens_source_files_in_the_persons_editor_not_xcode() {
        let found = found(
            &[Editor::Cursor, Editor::Zed, Editor::Xcode],
            Some(Editor::Zed),
        );
        for path in [
            "AGENTS.md",
            "a.json",
            "a.yaml",
            "a.py",
            "run.sh",
            "a.toml",
            "skill",
            "LICENSE",
        ] {
            assert_eq!(
                automatic(path, &found),
                OpenWith::Editor(Editor::Zed),
                "{path}"
            );
        }
    }

    #[test]
    fn automatic_takes_xcode_only_when_it_is_the_only_editor() {
        let both = found(&[Editor::Zed, Editor::Xcode], Some(Editor::Xcode));
        assert_eq!(automatic("AGENTS.md", &both), OpenWith::Editor(Editor::Zed));
        let alone = found(&[Editor::Xcode], Some(Editor::Xcode));
        assert_eq!(
            automatic("AGENTS.md", &alone),
            OpenWith::Editor(Editor::Xcode)
        );
    }

    #[test]
    fn automatic_opens_plain_text_in_the_text_editor() {
        let found = found(&[Editor::Cursor], Some(Editor::Cursor));
        assert_eq!(automatic("notes.txt", &found), OpenWith::TextEditor);
        assert_eq!(automatic("NOTES.TXT", &found), OpenWith::TextEditor);
    }

    #[test]
    fn without_a_code_editor_every_file_opens_in_the_text_editor() {
        let none = EditorsFound::default();
        assert_eq!(automatic("AGENTS.md", &none), OpenWith::TextEditor);
        assert_eq!(automatic("run.sh", &none), OpenWith::TextEditor);
    }

    #[test]
    fn every_editor_reads_back_from_its_key() {
        for editor in Editor::ALL {
            assert_eq!(Editor::from_key(editor.key()), Some(editor));
        }
        assert_eq!(Editor::from_key("emacs"), None);
    }

    #[test]
    fn the_editor_chosen_in_settings_opens_every_file_while_it_is_installed() {
        let path = |name| Path::new(name);
        let both = found(&[Editor::Cursor, Editor::Xcode], Some(Editor::Cursor));
        let xcode = OpenWith::Editor(Editor::Xcode);
        assert_eq!(choose(path("a.md"), Some(Editor::Xcode), &both), xcode);
        assert_eq!(choose(path("a.txt"), Some(Editor::Xcode), &both), xcode);
        assert_eq!(
            choose(path("a.md"), Some(Editor::Nova), &both),
            OpenWith::Editor(Editor::Cursor)
        );
    }
}
