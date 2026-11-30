//! The session marker: written as Kitling starts and removed at the end of a clean shutdown, so
//! the next launch knows the session before it didn't quit cleanly (a crash, a force quit, a
//! power cut) and the Library can offer, once, to report it.
//!
//! It is the file `session` in Kitling's support folder, never in the Library, and holds the id
//! the session's logs start with (`logging::initialize`).

use std::fs;
use std::io;
use std::path::PathBuf;

use desktop_app::help::UncleanExit;

pub(crate) struct SessionMarker {
    path: PathBuf,
}

impl SessionMarker {
    /// The marker in Kitling's support folder; `None` when there is none (no `HOME`).
    pub(crate) fn in_support_folder() -> Option<Self> {
        runtime::preferences::support_directory().map(|folder| Self {
            path: folder.join("session"),
        })
    }

    /// Marks `session_id` as running, and returns the session that was still marked: one that
    /// never reached the end of its shutdown.
    pub(crate) fn begin(&self, session_id: &str) -> Option<UncleanExit> {
        let previous = fs::read_to_string(&self.path)
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
            .map(|session_id| UncleanExit { session_id });
        let written = self
            .path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::write(&self.path, session_id));
        if let Err(error) = written {
            tracing::warn!(%error, "the session marker couldn't be written");
        }
        if let Some(previous) = &previous {
            tracing::warn!(
                previous_session = %previous.session_id,
                "the previous session didn't quit cleanly"
            );
        }
        previous
    }

    /// The session quit cleanly: the next launch has nothing to report.
    pub(crate) fn end(&self) {
        match fs::remove_file(&self.path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                tracing::warn!(%error, "the session marker couldn't be removed");
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(folder: &tempfile::TempDir) -> SessionMarker {
        SessionMarker {
            path: folder.path().join("Kitling/session"),
        }
    }

    /// A session that ended cleanly leaves nothing; one that didn't is reported by the next
    /// launch, and only by that one.
    #[test]
    fn an_unclean_exit_is_reported_once() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        assert_eq!(marker(&folder).begin("first"), None, "a first launch");
        marker(&folder).end();
        assert_eq!(marker(&folder).begin("second"), None, "after a clean quit");
        // "second" never ends: it crashed.
        assert_eq!(
            marker(&folder).begin("third"),
            Some(UncleanExit {
                session_id: "second".to_owned()
            })
        );
        marker(&folder).end();
        assert_eq!(
            marker(&folder).begin("fourth"),
            None,
            "the crash is told once"
        );
        Ok(())
    }
}
