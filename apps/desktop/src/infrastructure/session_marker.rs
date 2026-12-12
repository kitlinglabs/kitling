//! The session marker: written as Kitling starts and removed at the end of a clean shutdown, so
//! the next launch knows the session before it didn't quit cleanly (a crash, a force quit, a
//! power cut) and the Library can offer, once, to report it.
//!
//! Two sibling files live in Kitling's support folder, never in the Library:
//! - `session`: holds the session id the session's logs start with (`logging::initialize`).
//! - `session.panic`: written synchronously by the panic hook (location and thread name only,
//!   never the panic payload) so a panic that aborts before the async log thread flushes is still
//!   captured; removed on clean quit alongside `session`.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::panic::Location;
use std::path::{Path, PathBuf};

use desktop_app::help::UncleanExit;

use super::logging::LoggingGuard;
use super::signals::SignalGuard;

const SESSION_FILE: &str = "session";
const PANIC_FILE: &str = "session.panic";

#[derive(Clone)]
pub(crate) struct SessionMarker {
    path: PathBuf,
}

impl SessionMarker {
    pub(crate) fn in_support_folder() -> Option<Self> {
        runtime::preferences::support_directory().map(|folder| Self {
            path: folder.join(SESSION_FILE),
        })
    }

    pub(crate) fn panic_path(&self) -> PathBuf {
        self.path.with_file_name(PANIC_FILE)
    }

    /// Marks `session_id` as running, and returns the session that was still marked: one that
    /// never reached the end of its shutdown.
    pub(crate) fn begin(&self, session_id: &str) -> Option<UncleanExit> {
        let previous_id = fs::read_to_string(&self.path)
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty());
        let panic_path = self.panic_path();
        let recorded_panic = read_panic_record(&panic_path);
        remove_if_present(&panic_path, "the previous panic record couldn't be removed");

        let previous = previous_id.map(|previous_session| {
            let panic = recorded_panic
                .filter(|record| record.session_id == previous_session)
                .map(|record| record.summary());
            UncleanExit {
                session_id: previous_session,
                panic,
            }
        });
        if let Err(error) = write_private_regular_file(&self.path, session_id.as_bytes()) {
            tracing::warn!(%error, "the session marker couldn't be written");
        }
        if let Some(previous) = &previous {
            tracing::warn!(
                previous_session = %previous.session_id,
                panic = previous.panic.as_deref(),
                "the previous session didn't quit cleanly"
            );
        }
        previous
    }

    pub(crate) fn end(&self) {
        remove_if_present(&self.path, "the session marker couldn't be removed");
        remove_if_present(&self.panic_path(), "the panic record couldn't be removed");
    }
}

/// Owns the session marker, signal listener, and logging guard for the process lifetime.
///
/// Once [`Self::mark_clean_quit`] is called at the start of GPUI's `on_app_quit`, dropping this
/// guard removes the session marker unless the thread is actively panicking, then stops the signal
/// listener and drops [`LoggingGuard`] last so shutdown logs flush completely. Even if a slow
/// background drain hits `SHUTDOWN_TIMEOUT` and GPUI drops the quit future, the marker is still
/// cleared instead of triggering a false crash report on the next launch.
pub(crate) struct CleanShutdownGuard {
    marker: Option<SessionMarker>,
    signals: Option<SignalGuard>,
    logging: Option<LoggingGuard>,
    quitting_cleanly: bool,
}

impl CleanShutdownGuard {
    pub(crate) const fn new(
        marker: Option<SessionMarker>,
        logging: LoggingGuard,
        signals: Option<SignalGuard>,
    ) -> Self {
        Self {
            marker,
            signals,
            logging: Some(logging),
            quitting_cleanly: false,
        }
    }

    pub(crate) const fn mark_clean_quit(&mut self) {
        self.quitting_cleanly = true;
    }
}

impl Drop for CleanShutdownGuard {
    fn drop(&mut self) {
        if self.quitting_cleanly
            && !std::thread::panicking()
            && let Some(marker) = self.marker.take()
        {
            marker.end();
        }
        drop(self.signals.take());
        drop(self.logging.take());
    }
}

/// Synchronously records panic metadata (never the panic payload) from the panic hook.
///
/// Runs before the default panic hook so a panic that aborts or unwinds across FFI before the
/// non-blocking log worker flushes still leaves structured context for the next launch. Only a
/// session's first panic is kept: a follow-on panic (a poisoned lock, a panic while unwinding)
/// would otherwise hide the root cause.
pub(crate) fn record_panic(
    path: &Path,
    session_id: &str,
    location: Option<&Location<'_>>,
    thread_name: &str,
) {
    if read_panic_record(path).is_some_and(|record| record.session_id == session_id) {
        return;
    }
    let location = location.map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
    let record = serde_json::json!({
        "session_id": session_id,
        "location": location,
        "thread_name": thread_name,
    });
    let mut body = record.to_string();
    body.push('\n');
    let _ = write_private_regular_file(path, body.as_bytes());
}

struct PanicRecord {
    session_id: String,
    location: Option<String>,
    thread_name: Option<String>,
}

impl PanicRecord {
    fn summary(&self) -> String {
        match (
            self.location.as_deref(),
            self.thread_name
                .as_deref()
                .filter(|name| !name.is_empty() && *name != "unnamed"),
        ) {
            (Some(location), Some(thread)) => {
                format!("Rust panic observed at {location} (thread {thread})")
            }
            (Some(location), None) => format!("Rust panic observed at {location}"),
            (None, Some(thread)) => format!("Rust panic observed (thread {thread})"),
            (None, None) => "Rust panic observed".to_owned(),
        }
    }
}

fn read_panic_record(path: &Path) -> Option<PanicRecord> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    let session_id = value.get("session_id")?.as_str()?.trim().to_owned();
    if session_id.is_empty() {
        return None;
    }
    let location = value
        .get("location")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let thread_name = value
        .get("thread_name")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Some(PanicRecord {
        session_id,
        location,
        thread_name,
    })
}

fn remove_if_present(path: &Path, message: &'static str) {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            tracing::warn!(%error, "{message}");
        }
        _ => {}
    }
}

fn write_private_regular_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(io::Error::other(
                "session marker destination is not a regular file",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(folder: &tempfile::TempDir) -> SessionMarker {
        SessionMarker {
            path: folder.path().join("Kitling/session"),
        }
    }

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
                session_id: "second".to_owned(),
                panic: None,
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

    #[test]
    fn sync_panic_record_attaches_only_to_its_unclean_session_and_clears_on_clean_quit()
    -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let current = marker(&folder);
        assert_eq!(current.begin("s-1"), None);
        record_panic(
            &current.panic_path(),
            "s-1",
            Some(Location::caller()),
            "main",
        );
        assert!(current.panic_path().exists());

        // Clean quit clears both the session marker and any caught-panic record.
        current.end();
        assert!(!current.path.exists());
        assert!(!current.panic_path().exists());
        assert_eq!(current.begin("s-2"), None);

        // Unclean exit with matching panic record surfaces location and thread.
        let location = Location::caller();
        record_panic(&current.panic_path(), "s-2", Some(location), "worker-1");
        let exit = current.begin("s-3");
        assert_eq!(
            exit,
            Some(UncleanExit {
                session_id: "s-2".to_owned(),
                panic: Some(format!(
                    "Rust panic observed at {}:{}:{} (thread worker-1)",
                    location.file(),
                    location.line(),
                    location.column()
                )),
            })
        );
        assert!(
            !current.panic_path().exists(),
            "panic record is cleared after reading"
        );

        // A panic record from a mismatched session is ignored and removed.
        record_panic(&current.panic_path(), "other", Some(location), "main");
        assert_eq!(
            current.begin("s-4"),
            Some(UncleanExit {
                session_id: "s-3".to_owned(),
                panic: None,
            })
        );
        assert!(!current.panic_path().exists());
        Ok(())
    }

    /// A panic that follows another in the same session (a poisoned lock, an abort while
    /// unwinding) never hides the first, which is the root cause.
    #[test]
    fn a_follow_on_panic_keeps_the_first_record() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let current = marker(&folder);
        assert_eq!(current.begin("s-1"), None);
        let first = Location::caller();
        record_panic(&current.panic_path(), "s-1", Some(first), "worker-1");
        record_panic(
            &current.panic_path(),
            "s-1",
            Some(Location::caller()),
            "main",
        );
        assert_eq!(
            current.begin("s-2").and_then(|exit| exit.panic),
            Some(format!(
                "Rust panic observed at {}:{}:{} (thread worker-1)",
                first.file(),
                first.line(),
                first.column()
            ))
        );
        Ok(())
    }

    #[test]
    fn clean_shutdown_guard_removes_marker_only_when_armed_and_not_panicking() -> io::Result<()> {
        let folder = tempfile::tempdir()?;

        // Unarmed drop (e.g. dropped before on_app_quit): marker stays.
        assert_eq!(marker(&folder).begin("unarmed"), None);
        drop(CleanShutdownGuard::new(
            Some(marker(&folder)),
            LoggingGuard::inert(),
            None,
        ));
        assert!(marker(&folder).path.exists());

        // Armed normal drop (even after a shutdown timeout): marker is removed.
        let mut guard = CleanShutdownGuard::new(Some(marker(&folder)), LoggingGuard::inert(), None);
        guard.mark_clean_quit();
        drop(guard);
        assert!(!marker(&folder).path.exists());

        // Armed drop while panicking: marker stays so the next launch reports the crash.
        assert_eq!(marker(&folder).begin("panicking"), None);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut guard =
                CleanShutdownGuard::new(Some(marker(&folder)), LoggingGuard::inert(), None);
            guard.mark_clean_quit();
            panic!("simulated shutdown panic");
        }));
        let Err(payload) = panicked;
        assert_eq!(
            payload.downcast_ref::<&str>(),
            Some(&"simulated shutdown panic")
        );
        assert!(marker(&folder).path.exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn record_panic_refuses_symlinks_and_creates_private_file() -> io::Result<()> {
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        let folder = tempfile::tempdir()?;
        let current = marker(&folder);
        let target = folder.path().join("untouched");
        fs::write(&target, b"original")?;
        fs::create_dir_all(current.path.parent().unwrap_or_else(|| panic!("parent")))?;
        symlink(&target, current.panic_path())?;

        record_panic(
            &current.panic_path(),
            "s-1",
            Some(Location::caller()),
            "main",
        );
        assert_eq!(fs::read(&target)?, b"original");

        fs::remove_file(current.panic_path())?;
        record_panic(
            &current.panic_path(),
            "s-1",
            Some(Location::caller()),
            "main",
        );
        assert_eq!(
            fs::metadata(current.panic_path())?.permissions().mode() & 0o777,
            0o600
        );
        Ok(())
    }
}
