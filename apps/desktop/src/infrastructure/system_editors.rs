//! The production editors port (`desktop_app::editors::Editors`): which code editors are on this
//! Mac, and opening a file in one.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use desktop_app::editors::{Editors, EditorsFound, OpenWith};

/// Button labels read `found` on every render; an editor installed meanwhile shows up this soon.
const FOUND_FRESH_FOR: Duration = Duration::from_secs(10);

/// Looks for editors; asks `LaunchServices`, so it never runs on the main thread after the first
/// look.
type Find = Arc<dyn Fn() -> EditorsFound + Send + Sync>;
/// Runs a refresh off the calling thread.
type Spawn = Box<dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()> + Send + Sync>;

pub(crate) struct SystemEditors {
    cache: Arc<Mutex<FoundCache>>,
    find: Find,
    spawn: Spawn,
}

#[derive(Default)]
struct FoundCache {
    /// The last look and when it finished; `None` before the first.
    found: Option<(Instant, EditorsFound)>,
    refresh: Refresh,
}

/// Whether a background look is under way, so stale reads start at most one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Refresh {
    #[default]
    Idle,
    Running,
}

impl Default for SystemEditors {
    fn default() -> Self {
        Self {
            cache: Arc::default(),
            find: Arc::new(find),
            spawn: Box::new(|refresh| {
                std::thread::Builder::new()
                    .name("kitling-editors".into())
                    .spawn(refresh)
                    .map(drop)
            }),
        }
    }
}

impl SystemEditors {
    /// Looks again off the calling thread, unless a look is already running.
    fn refresh(&self, cache: &mut FoundCache) {
        if cache.refresh == Refresh::Running {
            return;
        }
        let shared = Arc::clone(&self.cache);
        let find = Arc::clone(&self.find);
        let spawned = (self.spawn)(Box::new(move || {
            let found = find();
            let mut cache = lock(&shared);
            cache.found = Some((Instant::now(), found));
            cache.refresh = Refresh::Idle;
        }));
        match spawned {
            Ok(()) => cache.refresh = Refresh::Running,
            Err(error) => {
                tracing::warn!(%error, "couldn't start looking for editors");
                // Keep the last look for another while rather than retrying on every render.
                if let Some((at, _)) = cache.found.as_mut() {
                    *at = Instant::now();
                }
            }
        }
    }
}

fn lock(cache: &Mutex<FoundCache>) -> MutexGuard<'_, FoundCache> {
    cache.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Editors for SystemEditors {
    fn found(&self) -> EditorsFound {
        let mut cache = lock(&self.cache);
        let found = if let Some((at, found)) = cache.found.as_ref() {
            let stale = at.elapsed() >= FOUND_FRESH_FOR;
            let found = found.clone();
            if stale {
                self.refresh(&mut cache);
            }
            found
        } else {
            // The first look runs here, once, so the first labels already name the editor.
            let found = (self.find)();
            cache.found = Some((Instant::now(), found.clone()));
            found
        };
        drop(cache);
        found
    }

    fn open(&self, path: &Path, with: OpenWith) {
        let attempts = attempts(path, with);
        // `open` is waited for, so this never runs on the foreground.
        let spawned = std::thread::Builder::new()
            .name("kitling-open-in-editor".into())
            .spawn(move || {
                for arguments in attempts {
                    match Command::new("/usr/bin/open").args(&arguments).status() {
                        Ok(status) if status.success() => return,
                        Ok(status) => tracing::debug!(%status, "open failed; trying the next app"),
                        Err(error) => tracing::debug!(%error, "couldn't run open"),
                    }
                }
                tracing::warn!("a file didn't open in its editor, the text editor, or Finder");
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "couldn't start opening a file in its editor");
        }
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Refreshes = Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>;

    fn only(editor: Editor) -> EditorsFound {
        EditorsFound {
            installed: vec![editor],
            source_default: None,
        }
    }

    /// Only the first look runs on the calling thread; a stale read answers at once with the
    /// last look and starts one refresh however often it is read meanwhile.
    #[test]
    fn a_stale_read_answers_with_the_last_look_and_starts_one_refresh() {
        let looks = Arc::new(AtomicUsize::new(0));
        let refreshes = Refreshes::default();
        let editors = SystemEditors {
            cache: Arc::default(),
            find: {
                let looks = Arc::clone(&looks);
                Arc::new(move || match looks.fetch_add(1, Ordering::SeqCst) {
                    0 => only(Editor::Cursor),
                    _ => only(Editor::Zed),
                })
            },
            spawn: {
                let refreshes = Arc::clone(&refreshes);
                Box::new(move |refresh| {
                    refreshes
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(refresh);
                    Ok(())
                })
            },
        };

        assert_eq!(editors.found(), only(Editor::Cursor));
        assert_eq!(looks.load(Ordering::SeqCst), 1);
        let Some(stale) = Instant::now().checked_sub(FOUND_FRESH_FOR) else {
            panic!("the clock is past the freshness window");
        };
        if let Some((at, _)) = lock(&editors.cache).found.as_mut() {
            *at = stale;
        }

        assert_eq!(editors.found(), only(Editor::Cursor));
        assert_eq!(editors.found(), only(Editor::Cursor));
        assert_eq!(looks.load(Ordering::SeqCst), 1);
        let mut started =
            std::mem::take(&mut *refreshes.lock().unwrap_or_else(PoisonError::into_inner));
        assert_eq!(started.len(), 1);

        started.remove(0)();
        assert_eq!(editors.found(), only(Editor::Zed));
        assert_eq!(looks.load(Ordering::SeqCst), 2);
        assert_eq!(
            refreshes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len(),
            0
        );
    }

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
