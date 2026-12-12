//! The production editors port (`desktop_app::editors::Editors`): which code editors are on this
//! Mac, and opening a file in one.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use desktop_app::editors::{Editors, EditorsFound, OpenWith};

/// Button labels read `found` on every render; an editor installed meanwhile shows up this soon.
const FOUND_FRESH_FOR: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(crate) struct SystemEditors {
    found: Mutex<Option<(Instant, EditorsFound)>>,
}

impl Editors for SystemEditors {
    fn found(&self) -> EditorsFound {
        let mut cached = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, found)) = cached.as_ref()
            && at.elapsed() < FOUND_FRESH_FOR
        {
            return found.clone();
        }
        let found = find();
        *cached = Some((Instant::now(), found.clone()));
        drop(cached);
        found
    }

    fn open(&self, path: &Path, with: OpenWith) {
        let attempts = attempts(path, with);
        // `open` is waited for, so this never runs on the foreground.
        std::thread::spawn(move || {
            for arguments in attempts {
                match Command::new("/usr/bin/open").args(&arguments).status() {
                    Ok(status) if status.success() => return,
                    Ok(status) => tracing::warn!(%status, "a file didn't open in its editor"),
                    Err(error) => tracing::warn!(%error, "couldn't run open"),
                }
            }
        });
    }
}

/// `open`'s arguments, each tried when the one before fails: the editor, the Mac's text editor,
/// then Finder, which can show anything (the text editor takes no folder).
fn attempts(path: &Path, with: OpenWith) -> Vec<Vec<OsString>> {
    let editor = match with {
        OpenWith::Editor(editor) => Some(vec!["-b", editor.bundle_id()]),
        OpenWith::TextEditor => None,
    };
    editor
        .into_iter()
        .chain([vec!["-t"], vec!["-R"]])
        .map(|flags| {
            flags
                .into_iter()
                .map(OsString::from)
                .chain(["--".into(), path.into()])
                .collect()
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn find() -> EditorsFound {
    use desktop_app::editors::Editor;
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSBundle, NSString};
    use objc2_uniform_type_identifiers::UTType;

    // Source files Xcode doesn't claim on install, so their default app was chosen by the person
    // or came with the editor they installed.
    const SOURCE_EXTENSIONS: [&str; 4] = ["toml", "rs", "go", "tsx"];

    let workspace = NSWorkspace::sharedWorkspace();
    let installed = Editor::ALL
        .into_iter()
        .filter(|editor| {
            workspace
                .URLForApplicationWithBundleIdentifier(&NSString::from_str(editor.bundle_id()))
                .is_some()
        })
        .collect();
    let source_default = SOURCE_EXTENSIONS.into_iter().find_map(|extension| {
        let kind = UTType::typeWithFilenameExtension(&NSString::from_str(extension))?;
        let app = workspace.URLForApplicationToOpenContentType(&kind)?;
        let id = NSBundle::bundleWithURL(&app)?
            .bundleIdentifier()?
            .to_string();
        Editor::ALL
            .into_iter()
            .find(|editor| *editor != Editor::Xcode && editor.bundle_id() == id)
    });
    EditorsFound {
        installed,
        source_default,
    }
}

#[cfg(not(target_os = "macos"))]
fn find() -> EditorsFound {
    EditorsFound::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_app::editors::Editor;

    #[test]
    fn a_file_opens_in_its_editor_then_the_text_editor_then_finder() {
        let path = Path::new("/Users/sam/-notes.md");
        assert_eq!(
            attempts(path, OpenWith::Editor(Editor::Zed)),
            [
                vec!["-b", "dev.zed.Zed", "--", "/Users/sam/-notes.md"],
                vec!["-t", "--", "/Users/sam/-notes.md"],
                vec!["-R", "--", "/Users/sam/-notes.md"],
            ]
        );
        assert_eq!(
            attempts(path, OpenWith::TextEditor),
            [
                vec!["-t", "--", "/Users/sam/-notes.md"],
                vec!["-R", "--", "/Users/sam/-notes.md"],
            ]
        );
    }
}
