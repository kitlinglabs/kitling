use super::*;

#[test]
fn console_keeps_only_the_nearest_affected_target() -> io::Result<()> {
    let output = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .event_format(ConsoleFormat)
        .with_writer(std::sync::Mutex::new(output.reopen()?))
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let _old =
            tracing::info_span!("harness.reconcile_target", resource_id = "old-resource").entered();
        let _batch = tracing::info_span!("supervisor.batch", batch_id = 99).entered();
        let _target = tracing::info_span!(
            "harness.reconcile_target",
            resource_id = "current-resource",
            target_id = "codex"
        )
        .entered();
        tracing::warn!("delivery blocked");
    });
    let captured = fs::read_to_string(output.path())?;
    assert_eq!(captured.lines().count(), 2);
    assert!(captured.contains("delivery blocked"));
    assert!(captured.contains("current-resource"));
    assert!(captured.contains("codex"));
    assert!(!captured.contains("old-resource"));
    assert!(!captured.contains("supervisor.batch"));
    Ok(())
}

#[test]
fn the_default_filter_keeps_warnings_of_every_crate() {
    let subscriber = tracing_subscriber::registry().with(EnvFilter::new(DEFAULT_FILTER));
    tracing::subscriber::with_default(subscriber, || {
        assert!(tracing::enabled!(target: "desktop_app::supervisor", tracing::Level::WARN));
        assert!(tracing::enabled!(target: "desktop_features::shell", tracing::Level::WARN));
        assert!(tracing::enabled!(target: "library_backend::backend", tracing::Level::WARN));
        assert!(tracing::enabled!(target: "eval_runner::judge", tracing::Level::WARN));
        assert!(tracing::enabled!(target: "kitling_desktop", tracing::Level::INFO));
        assert!(!tracing::enabled!(target: "desktop_app::supervisor", tracing::Level::INFO));
    });
}

struct GatedWriter {
    started: Option<std::sync::mpsc::SyncSender<()>>,
    release: std::sync::mpsc::Receiver<()>,
}

impl Write for GatedWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if let Some(started) = self.started.take() {
            started.send(()).map_err(io::Error::other)?;
            self.release
                .recv_timeout(std::time::Duration::from_secs(5))
                .map_err(io::Error::other)?;
        }
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn saturated_queue_reports_drops_without_waiting_for_disk() -> io::Result<()> {
    let (started, waiting) = std::sync::mpsc::sync_channel(1);
    let (release, gate) = std::sync::mpsc::sync_channel(1);
    let (writer, guard) = NonBlockingBuilder::default()
        .buffered_lines_limit(1)
        .finish(GatedWriter {
            started: Some(started),
            release: gate,
        });
    let mut capture = CaptureWriter {
        dropped: writer.error_counter(),
        writer,
        reported: Arc::new(AtomicUsize::new(0)),
    };
    capture.write_all(b"first\n")?;
    waiting
        .recv_timeout(std::time::Duration::from_secs(5))
        .map_err(io::Error::other)?;
    capture.write_all(b"queued\n")?;
    for _ in 0..8 {
        capture.write_all(b"dropped\n")?;
    }
    let dropped = capture.dropped.dropped_lines();
    let reported = capture.reported.load(Ordering::Relaxed);
    release.send(()).map_err(io::Error::other)?;
    drop(guard);
    assert_eq!(dropped, 8);
    assert_eq!(reported, 8);
    Ok(())
}

#[test]
fn failed_rotation_recovers_after_destination_is_repaired() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut log = RotatingLog::open(directory.path(), 8)?;
    log.write_all(b"original")?;
    fs::create_dir(log.path(1))?;
    assert_refused(
        log.write_all(b"next"),
        io::ErrorKind::Other,
        Some("diagnostic rotation source is not a regular file"),
    );
    assert!(log.failed);
    assert_eq!(fs::read(log.path(0))?, b"original");
    fs::remove_dir(log.path(1))?;
    log.write_all(b"recovery")?;
    assert!(!log.failed);
    assert_eq!(fs::read(log.path(0))?, b"recovery");
    assert_eq!(fs::read(log.path(1))?, b"original");
    Ok(())
}

#[test]
fn oversized_records_preserve_utf8_and_fit_the_queue_bound() -> serde_json::Result<()> {
    let text = "界\u{0000}\"\\\n".repeat(RECORD_BYTES);
    let record = bounded_record(text.as_bytes());
    assert!(record.len() <= RECORD_BYTES);
    assert!(std::str::from_utf8(&record).is_ok());
    assert!(record.ends_with(b"\n"));
    let parsed: serde_json::Value = serde_json::from_slice(&record)?;
    assert_eq!(parsed["fields"]["truncated"], true);
    assert_eq!(parsed["fields"]["original_bytes"], text.len());
    assert!(
        parsed["fields"]["preview"]
            .as_str()
            .is_some_and(|preview| text.starts_with(preview))
    );
    Ok(())
}

#[test]
#[ignore = "subprocess entry point for logging initialization"]
fn capture_child() {
    if std::env::var_os("KITLING_LOG_TEST_CHILD").is_none() {
        return;
    }
    let panic_record_path = std::env::var_os("KITLING_PANIC_RECORD_PATH").map(PathBuf::from);
    let _guard = initialize("child-session", panic_record_path);
    assert!(
        std::env::var_os("KITLING_LOG_TEST_PANIC").is_none(),
        "private-panic-sentinel"
    );
    tracing::warn!(
        operation_id = "child-operation",
        "subprocess capture evidence"
    );
    let _span = tracing::info_span!("test.operation", resource_id = "child-resource").entered();
    tracing::info!(count = 3_u64, "structured capture evidence");
    tracing::debug!("filtered debug evidence");
    tracing::warn!(detail = %"界\n".repeat(RECORD_BYTES), "oversized capture evidence");
}

fn run_capture_child(directory: &Path) -> io::Result<std::process::Output> {
    std::process::Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "infrastructure::logging::tests::capture_child",
            "--nocapture",
        ])
        .env("KITLING_LOG_TEST_CHILD", "1")
        .env("KITLING_LOG_DIR", directory)
        .env("RUST_LOG", DEFAULT_FILTER)
        .output()
}

#[test]
fn process_startup_and_shutdown_are_captured() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let result = run_capture_child(directory.path())?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let captured = fs::read_to_string(directory.path().join("kitling.log"))?;
    let records = captured
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let structured = records
        .iter()
        .find(|record| record["fields"]["message"] == "structured capture evidence")
        .ok_or_else(|| io::Error::other("structured event must be captured"))?;
    assert_eq!(structured["fields"]["count"], 3);
    assert_eq!(structured["span"]["resource_id"], "child-resource");
    assert_eq!(structured["spans"][0]["resource_id"], "child-resource");
    assert!(
        records
            .iter()
            .any(|record| record["fields"]["truncated"] == true)
    );
    assert!(captured.lines().all(|line| line.len() < RECORD_BYTES));
    assert!(!captured.contains("filtered debug evidence"));
    assert!(!captured.contains('\u{1b}'));
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("subprocess capture evidence"));
    assert!(!stderr.contains("ThreadId("));
    assert!(!stderr.contains("    in "));
    assert!(!stderr.contains("    at "));
    assert!(!stderr.contains('\u{1b}'));
    for expected in [
        "session_id",
        "process_id",
        "version",
        "child-operation",
        "logging shutdown requested",
    ] {
        assert!(
            captured.contains(expected),
            "missing {expected}: {captured}"
        );
    }
    // The start record names the session, so a report finds that session's lines by it.
    let lines = captured.lines().map(str::to_owned).collect::<Vec<_>>();
    let session = desktop_app::help::session_lines(&lines, "child-session");
    assert!(
        session
            .iter()
            .any(|line| line.contains("structured capture evidence")),
        "{captured}"
    );
    Ok(())
}

#[test]
fn panicking_child_persists_sync_panic_record_without_payload() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let panic_path = directory.path().join("session.panic");
    let result = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "infrastructure::logging::tests::capture_child",
            "--nocapture",
        ])
        .env("KITLING_LOG_TEST_CHILD", "1")
        .env("KITLING_LOG_TEST_PANIC", "1")
        .env("KITLING_LOG_DIR", directory.path())
        .env("KITLING_PANIC_RECORD_PATH", &panic_path)
        .env("RUST_LOG", DEFAULT_FILTER)
        .output()?;
    assert!(!result.status.success(), "child should exit via panic");

    let panic_record = fs::read_to_string(&panic_path)?;
    let parsed: serde_json::Value = serde_json::from_str(panic_record.trim())?;
    assert_eq!(parsed["session_id"], "child-session");
    assert!(
        parsed["location"]
            .as_str()
            .is_some_and(|location| location.contains("logging_tests.rs")),
        "{panic_record}"
    );
    assert!(
        !panic_record.contains("private-panic-sentinel"),
        "panic payload must never be written to session.panic: {panic_record}"
    );
    let captured = fs::read_to_string(directory.path().join("kitling.log"))?;
    assert!(
        !captured.contains("private-panic-sentinel"),
        "panic payload must never be written to kitling.log: {captured}"
    );
    Ok(())
}

#[test]
fn failed_capture_keeps_process_and_stderr_logging_alive() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let file = directory.path().join("unavailable");
    fs::write(&file, b"untouched")?;
    let result = run_capture_child(&file)?;
    assert!(result.status.success());
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(stderr.contains("file logging unavailable"), "{stderr}");
    assert!(stderr.contains("subprocess capture evidence"), "{stderr}");
    assert_eq!(fs::read(file)?, b"untouched");
    Ok(())
}

#[test]
fn rotation_retains_bounded_recent_records() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut log = RotatingLog::open(directory.path(), 8)?;
    for value in 0..10 {
        writeln!(log, "{value:07}")?;
    }
    log.flush()?;
    assert_eq!(fs::read_to_string(log.path(0))?, "0000009\n");
    assert_eq!(fs::read_to_string(log.path(3))?, "0000006\n");
    assert!(!log.path(4).exists());
    Ok(())
}

#[test]
fn second_writer_fails_without_disturbing_capture() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let mut first = RotatingLog::open(directory.path(), FILE_BYTES)?;
    assert_refused(
        RotatingLog::open(directory.path(), FILE_BYTES),
        io::ErrorKind::WouldBlock,
        None,
    );
    first.write_all(b"still writing\n")?;
    drop(first);
    assert!(RotatingLog::open(directory.path(), FILE_BYTES).is_ok());
    Ok(())
}

#[test]
fn background_queue_flushes_before_guard_returns() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let sink = RotatingLog::open(directory.path(), FILE_BYTES)?;
    let (mut writer, guard) = NonBlockingBuilder::default().finish(sink);
    writer.write_all(b"queued evidence\n")?;
    drop(guard);
    assert_eq!(
        fs::read_to_string(directory.path().join("kitling.log"))?,
        "queued evidence\n"
    );
    Ok(())
}

#[test]
fn captured_warning_retains_operation_context_at_info_level() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let sink = RotatingLog::open(directory.path(), FILE_BYTES)?;
    let (writer, guard) = NonBlockingBuilder::default().finish(sink);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(writer)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let _operation =
            tracing::info_span!("library.operation", operation_id = "test-operation").entered();
        tracing::warn!(candidate_id = "candidate-42", "adoption failed");
        tracing::debug!("debug-only evidence");
    });
    drop(guard);
    let captured = fs::read_to_string(directory.path().join("kitling.log"))?;
    assert!(captured.contains("test-operation"));
    assert!(captured.contains("candidate-42"));
    assert!(captured.contains("adoption failed"));
    assert!(!captured.contains("debug-only evidence"));
    Ok(())
}

#[test]
fn unavailable_destination_is_reported_as_an_error() -> io::Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("file");
    fs::write(&path, b"existing data")?;
    assert_refused(
        RotatingLog::open(&path, FILE_BYTES),
        io::ErrorKind::AlreadyExists,
        None,
    );
    assert_eq!(fs::read(path)?, b"existing data");
    Ok(())
}

#[cfg(unix)]
#[test]
fn capture_rejects_symlinks_and_creates_private_files() -> io::Result<()> {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let directory = tempfile::tempdir()?;
    let target = directory.path().join("untouched");
    fs::write(&target, b"original")?;
    let path = directory.path().join("kitling.log");
    symlink(&target, &path)?;
    assert_refused(
        RotatingLog::open(directory.path(), FILE_BYTES),
        io::ErrorKind::Other,
        Some("diagnostic destination is not a regular file"),
    );
    assert_eq!(fs::read(&target)?, b"original");
    fs::remove_file(&path)?;
    let _log = RotatingLog::open(directory.path(), FILE_BYTES)?;
    assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
    Ok(())
}

#[derive(Clone, Default)]
struct SharedRecords(Arc<std::sync::Mutex<Vec<u8>>>);

impl Write for SharedRecords {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("records poisoned"))?
            .extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for SharedRecords {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl SharedRecords {
    fn lines(&self) -> Vec<String> {
        self.0.lock().map_or_default(|records| {
            String::from_utf8_lossy(&records)
                .lines()
                .map(str::to_owned)
                .collect()
        })
    }
}

#[test]
fn a_repeating_record_is_written_at_most_the_limit_and_then_summarised() {
    let records = SharedRecords::default();
    let start = std::time::Instant::now();
    let elapsed = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let clock = {
        let elapsed = Arc::clone(&elapsed);
        move || start + std::time::Duration::from_secs(elapsed.load(Ordering::Relaxed))
    };
    let subscriber = tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .json()
            .with_writer(records.clone())
            .with_filter(RepeatLimit::with_clock(records.clone(), clock)),
    );
    let warn = |path: &str| tracing::warn!(path, "harness discovery skipped an entry");
    let mut burst = Vec::new();
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..25 {
            warn("/home/.claude/skills/gone");
        }
        warn("/home/.claude/skills/other");
        burst = records.lines();
        elapsed.store(REPEAT_WINDOW.as_secs(), Ordering::Relaxed);
        warn("/home/.claude/skills/gone");
    });
    assert_eq!(burst.len(), REPEAT_LIMIT + 1, "{burst:#?}");
    assert!(burst.iter().all(|line| !line.contains("suppressed")));

    let after = records.lines()[burst.len()..].to_vec();
    assert_eq!(after.len(), 2, "{after:#?}");
    assert!(
        after[0].contains("suppressed 15 similar records"),
        "{after:#?}"
    );
    assert!(after[1].contains("/home/.claude/skills/gone"), "{after:#?}");
}

#[track_caller]
fn assert_refused<T>(result: io::Result<T>, kind: io::ErrorKind, message: Option<&str>) {
    let Err(error) = result else {
        panic!("expected a {kind:?} error, but it succeeded");
    };
    assert_eq!(error.kind(), kind, "{error}");
    if let Some(message) = message {
        assert_eq!(error.to_string(), message);
    }
}
